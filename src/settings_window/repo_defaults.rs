//! Remote and base branch, the Allele-wide defaults every project inherits
//! (DEV-1510, frame S2's "Defaults for every project" card), plus the
//! resolved value for the project picked in the Projects pane.
//!
//! Kept in its own module so the Projects pane only places its rows; scopes
//! (DEV-1512) will move them without untangling them from the project list.

use gpui::*;

use super::row::{SettingRow, Source};
use super::search::SettingSpec;
use super::widgets::input_frame;
use super::SettingsWindowState;
use crate::repo_prefs::{RepoPrefs, Resolved};
use crate::text_input::{TextInput, TextInputEvent};
use crate::AppState;

pub(super) const DEFAULT_REMOTE: SettingSpec = SettingSpec {
    id: "default-remote",
    group: "Defaults for every project",
    label: "Remote",
    help: "Used for fetch, rebase and sync. Empty detects the repo's only remote; a repo with \
           several asks you to choose one.",
    key: Some("git_remote"),
    keywords: &["remote", "origin", "upstream", "fetch", "git"],
};
pub(super) const DEFAULT_BASE_BRANCH: SettingSpec = SettingSpec {
    id: "default-base-branch",
    group: "Defaults for every project",
    label: "Base branch",
    help: "Empty detects it from the remote's HEAD, and leaves it unset if that is missing. A \
           project can name its own.",
    key: Some("git_base_branch"),
    keywords: &[
        "base branch",
        "default branch",
        "main",
        "master",
        "trunk",
        "git",
    ],
};

/// Placeholder for an empty field: empty means "detect", never `origin`.
const DETECT: &str = "Detect";

/// What the selected project's remote and base branch resolve to. Detection
/// runs git, so it is computed off the foreground and cached here.
enum ResolvedState {
    Idle,
    Loading(usize),
    Ready(usize, Resolved),
}

pub(super) struct RepoDefaultsSection {
    remote_input: Entity<TextInput>,
    base_input: Entity<TextInput>,
    resolved: ResolvedState,
}

/// Blank is unset: it detects, or inherits from a wider scope.
fn non_blank(text: &str) -> Option<String> {
    let t = text.trim();
    (!t.is_empty()).then(|| t.to_string())
}

impl RepoDefaultsSection {
    pub(super) fn new(
        cx: &mut Context<SettingsWindowState>,
        remote: Option<&str>,
        base_branch: Option<&str>,
    ) -> Self {
        let remote = remote.unwrap_or_default().to_string();
        let base_branch = base_branch.unwrap_or_default().to_string();
        let remote_input = cx.new(|cx| TextInput::new(cx, remote, DETECT));
        let base_input = cx.new(|cx| TextInput::new(cx, base_branch, DETECT));
        for input in [&remote_input, &base_input] {
            cx.subscribe(input, |this, _, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                    this.repo_defaults.push(&this.app, cx);
                    let selected = this.projects.selected_project();
                    this.repo_defaults.refresh(selected, &this.app, cx);
                }
            })
            .detach();
        }
        Self {
            remote_input,
            base_input,
            resolved: ResolvedState::Idle,
        }
    }

    fn push(&self, app: &WeakEntity<AppState>, cx: &mut Context<SettingsWindowState>) {
        let remote = non_blank(self.remote_input.read(cx).text());
        let base_branch = non_blank(self.base_input.read(cx).text());
        app.update(cx, |state: &mut AppState, cx| {
            // Applied now, not on the next action tick, so the refresh that
            // follows resolves against the value just typed.
            state.user_settings.git_remote = remote.clone();
            state.user_settings.git_base_branch = base_branch.clone();
            state.pending_action = Some(
                crate::SettingsAction::UpdateRepoDefaults {
                    remote,
                    base_branch,
                }
                .into(),
            );
            cx.notify();
        })
        .ok();
    }

    /// Re-resolve the selected project's remote and base branch in the
    /// background. A no-op without a selection.
    pub(super) fn refresh(
        &mut self,
        selected: Option<usize>,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let Some(idx) = selected else {
            self.resolved = ResolvedState::Idle;
            return;
        };
        let Some((prefs, source)) = app.upgrade().and_then(|app| {
            let state = app.read(cx);
            state.projects.get(idx).map(|p| {
                (
                    RepoPrefs::for_project(&state.user_settings, &p.settings),
                    p.source_path.clone(),
                )
            })
        }) else {
            return;
        };
        self.resolved = ResolvedState::Loading(idx);
        cx.spawn(async move |this, cx| {
            let resolved = cx
                .background_executor()
                .spawn(async move { prefs.resolve(&source) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // A later selection supersedes this answer.
                if matches!(this.repo_defaults.resolved, ResolvedState::Loading(i) if i == idx) {
                    this.repo_defaults.resolved = ResolvedState::Ready(idx, resolved);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The selected project's resolved values, as one line for its detail
    /// column. Says "Detected" for a detected value, so a guess never reads
    /// like a choice.
    pub(super) fn resolved_line(&self, idx: usize) -> String {
        match &self.resolved {
            ResolvedState::Ready(i, r) if *i == idx => r.to_string(),
            _ => "Remote and base branch: checking…".to_string(),
        }
    }

    /// The row `id` names, built as the pane shows it. Empty is the default:
    /// it detects, so the chip says what Reset goes back to.
    pub(super) fn setting(
        &self,
        id: &str,
        cx: &mut Context<SettingsWindowState>,
    ) -> Option<SettingRow> {
        let (spec, input) = match id {
            id if id == DEFAULT_REMOTE.id => (&DEFAULT_REMOTE, self.remote_input.clone()),
            id if id == DEFAULT_BASE_BRANCH.id => (&DEFAULT_BASE_BRANCH, self.base_input.clone()),
            _ => return None,
        };
        let source = Source::of(&non_blank(input.read(cx).text()), &None, |_| {
            DETECT.to_string()
        });
        let for_reset = input.clone();
        Some(
            SettingRow::of(spec)
                .control(div().w(px(180.0)).flex().child(input_frame(input)))
                .source(source)
                .on_reset(cx.listener(move |this, _, _, cx| {
                    for_reset.update(cx, |i, cx| i.set_text_silent("", cx));
                    this.repo_defaults.push(&this.app, cx);
                    let selected = this.projects.selected_project();
                    this.repo_defaults.refresh(selected, &this.app, cx);
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::non_blank;

    #[test]
    fn blank_means_detect() {
        assert_eq!(non_blank("   "), None);
        assert_eq!(non_blank(" upstream "), Some("upstream".to_string()));
    }
}
