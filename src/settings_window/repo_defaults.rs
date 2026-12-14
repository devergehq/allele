//! Remote and base branch (DEV-1510): Allele's defaults in the Projects pane,
//! a workspace's in the same rows at workspace scope, and a project's own on
//! its page at project scope (DEV-1512), with what its repo resolves them to.

use gpui::*;

use super::row::{SettingRow, Source};
use super::search::SettingSpec;
use super::widgets::input_frame;
use super::SettingsWindowState;
use std::path::{Path, PathBuf};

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

/// What the shown project's remote and base branch resolve to. Detection
/// runs git, so it is computed off the foreground and cached here.
enum ResolvedState {
    Idle,
    Loading(PathBuf),
    Ready(PathBuf, Resolved),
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

    /// Save both fields at the scope being shown.
    fn push(&self, app: &WeakEntity<AppState>, cx: &mut Context<SettingsWindowState>) {
        let remote = non_blank(self.remote_input.read(cx).text());
        let base_branch = non_blank(self.base_input.read(cx).text());
        super::push(
            crate::SettingsAction::UpdateRepoDefaults {
                remote,
                base_branch,
            },
            app,
            cx,
        );
    }

    /// Work out in the background what `prefs` resolve to in the repo at
    /// `source`.
    pub(super) fn resolve(
        &mut self,
        prefs: RepoPrefs,
        source: PathBuf,
        cx: &mut Context<SettingsWindowState>,
    ) {
        self.resolved = ResolvedState::Loading(source.clone());
        cx.spawn(async move |this, cx| {
            let repo = source.clone();
            let resolved = cx
                .background_executor()
                .spawn(async move { prefs.resolve(&repo) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // A later project supersedes this answer.
                if matches!(&this.repo_defaults.resolved, ResolvedState::Loading(p) if *p == source)
                {
                    this.repo_defaults.resolved = ResolvedState::Ready(source, resolved);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// What the project at `source` resolves to, as one line. Says
    /// "Detected" for a detected value, so a guess never reads like a choice.
    pub(super) fn resolved_line(&self, source: &Path) -> String {
        match &self.resolved {
            ResolvedState::Ready(p, r) if p == source => r.to_string(),
            ResolvedState::Idle => String::new(),
            _ => "Remote and base branch: checking\u{2026}".to_string(),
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
