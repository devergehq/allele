//! Settings at project scope (DEV-1512, frame S6): everything one project
//! sets, on one page. The startup and shutdown commands, drawer terminals,
//! environment and PATH, which were the Projects pane's detail column, live
//! here now, beside the rows of other panes a project overrides most: its
//! remote and base branch, pulling, fading, cleanup paths, archives and the
//! default agent.
//!
//! Every row is a [`SettingRow`] with a key, so the row says where its value
//! comes from like any other: "From LightHouse", "Set here · 2", or "From
//! allele.json", teal and locked, when the repo's versioned file sets it.

use std::collections::BTreeMap;

use gpui::*;
use serde_json::Value;

use super::row::{group, SettingRow};
use super::search::SettingSpec;
use super::widgets::input_frame;
use super::{Section, SettingsWindowState};
use crate::config::TerminalCfg;
use crate::icon::{icon, name as icons};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::{theme, with_alpha, FONT_MONO, TEXT_SM};
use crate::workspace::resolve::Scope;

const STARTUP: SettingSpec = SettingSpec {
    id: "project-startup",
    group: "Run commands",
    label: "Startup command",
    help: "Runs once before the drawer terminals open. {{unique_port}} and {{folder}} are \
           filled in.",
    key: Some("startup"),
    keywords: &["startup", "setup", "script"],
};
const SHUTDOWN: SettingSpec = SettingSpec {
    id: "project-shutdown",
    group: "Run commands",
    label: "Shutdown command",
    help: "Runs once when a session is discarded.",
    key: Some("shutdown"),
    keywords: &["shutdown", "teardown", "script"],
};
const READY: SettingSpec = SettingSpec {
    id: "project-ready",
    group: "Run commands",
    label: "Ready check",
    help: "Says whether this Mac can work on the project. Exit code 0 means ready; otherwise \
           the last line it prints is the reason, which paired Macs see too. Runs in the \
           project's own folder, for at most 60 seconds.",
    key: Some("ready"),
    keywords: &["ready", "check", "doctor", "runner"],
};
const TERMINALS: SettingSpec = SettingSpec {
    id: "project-terminals",
    group: "Run commands",
    label: "Drawer terminals",
    help: "One drawer tab per entry, opened with each new session.",
    key: Some("terminals"),
    keywords: &["terminal", "drawer", "dev server"],
};
const ENV: SettingSpec = SettingSpec {
    id: "project-env",
    group: "Environment",
    label: "Environment variables",
    help: "Exported to the agent, drawer terminals and run commands. Values support \
           {{unique_port}} and {{folder}}.",
    key: Some("env"),
    keywords: &["env", "variable"],
};
const PATH: SettingSpec = SettingSpec {
    id: "project-path",
    group: "Environment",
    label: "PATH prepend",
    help: "First entry wins. Drawer terminals run your shell rc afterwards, so an rc that \
           prepends to PATH still outranks it.",
    key: Some("path_prepend"),
    keywords: &["path", "toolchain"],
};

/// The rows of other panes this page shows, as (pane, row id), by heading.
const BORROWED: &[(&str, &[(Section, &str)])] = &[
    (
        "Repository",
        &[
            (Section::Projects, "default-base-branch"),
            (Section::Projects, "default-remote"),
        ],
    ),
    (
        "New sessions",
        &[
            (Section::Sessions, "pull-before-creating"),
            (Section::Sessions, "rest-after"),
            (Section::Sessions, "cleanup-paths"),
            (Section::Sessions, "archive-retention"),
        ],
    ),
    ("Agent", &[(Section::Agents, "default-agent")]),
    (
        "Alerts",
        &[
            (Section::Alerts, "alert-own-sessions"),
            (Section::Alerts, "alert-dispatched-sessions"),
            (Section::Alerts, "notifications-enabled"),
        ],
    ),
];

/// Every key on this page, for the nav's "N set here".
pub(super) const ROW_KEYS: &[&str] = &[
    "git_base_branch",
    "git_remote",
    "git_pull_before_new_session",
    "rest_after_hours",
    "session_cleanup_paths",
    "archive_retention_days",
    "default_agent",
    "alert_own_sessions",
    "alert_dispatched_sessions",
    "notifications_enabled",
    "startup",
    "shutdown",
    "ready",
    "terminals",
    "env",
    "path_prepend",
];

/// This project's own values and the fields that add to them.
pub(super) struct ProjectScopeSection {
    startup_input: Entity<TextInput>,
    shutdown_input: Entity<TextInput>,
    ready_input: Entity<TextInput>,
    terminal_label_input: Entity<TextInput>,
    terminal_command_input: Entity<TextInput>,
    env_key_input: Entity<TextInput>,
    env_value_input: Entity<TextInput>,
    path_input: Entity<TextInput>,
    /// The lists as this scope sees them; edits start from these.
    terminals: Vec<TerminalCfg>,
    env: BTreeMap<String, String>,
    path_prepend: Vec<String>,
}

/// A value read through serde, or its default.
fn typed<T: serde::de::DeserializeOwned + Default>(value: Option<Value>) -> T {
    value
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

impl ProjectScopeSection {
    /// `value` reads a key as this scope sees it.
    pub(super) fn new(
        cx: &mut Context<SettingsWindowState>,
        value: impl Fn(&str) -> Option<Value>,
    ) -> Self {
        let startup: Option<String> = typed(value("startup"));
        let shutdown: Option<String> = typed(value("shutdown"));
        let startup_input = cx.new(|cx| {
            TextInput::new(
                cx,
                startup.unwrap_or_default(),
                "e.g. scripts/setup.sh {{unique_port}}",
            )
        });
        let shutdown_input = cx.new(|cx| TextInput::new(cx, shutdown.unwrap_or_default(), "None"));
        let ready: Option<String> = typed(value("ready"));
        let ready_input = cx.new(|cx| TextInput::new(cx, ready.unwrap_or_default(), "None"));
        for (input, key) in [
            (&startup_input, "startup"),
            (&shutdown_input, "shutdown"),
            (&ready_input, "ready"),
        ] {
            cx.subscribe(input, move |this, input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                    let text = input.read(cx).text().trim().to_string();
                    this.set_project_value(key, Value::String(text), cx);
                }
            })
            .detach();
        }
        Self {
            startup_input,
            shutdown_input,
            ready_input,
            terminal_label_input: cx.new(|cx| TextInput::new(cx, "", "Label")),
            terminal_command_input: cx.new(|cx| TextInput::new(cx, "", "Command")),
            env_key_input: cx.new(|cx| TextInput::new(cx, "", "NAME")),
            env_value_input: cx.new(|cx| TextInput::new(cx, "", "value")),
            path_input: cx.new(|cx| TextInput::new(cx, "", "e.g. /opt/homebrew/opt/php@8.3/bin")),
            terminals: typed(value("terminals")),
            env: typed(value("env")),
            path_prepend: typed(value("path_prepend")),
        }
    }

    /// One of this page's own rows.
    pub(super) fn setting(
        &self,
        id: &str,
        cx: &mut Context<SettingsWindowState>,
    ) -> Option<SettingRow> {
        Some(match id {
            id if id == STARTUP.id => {
                SettingRow::of(&STARTUP).control(field(self.startup_input.clone()))
            }
            id if id == SHUTDOWN.id => {
                SettingRow::of(&SHUTDOWN).control(field(self.shutdown_input.clone()))
            }
            id if id == READY.id => SettingRow::of(&READY).control(field(self.ready_input.clone())),
            id if id == TERMINALS.id => SettingRow::of(&TERMINALS).body(self.terminals_body(cx)),
            id if id == ENV.id => SettingRow::of(&ENV).body(self.env_body(cx)),
            id if id == PATH.id => SettingRow::of(&PATH).body(self.path_body(cx)),
            _ => return None,
        })
    }

    fn terminals_body(&self, cx: &mut Context<SettingsWindowState>) -> Div {
        let mut list = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for (i, term) in self.terminals.iter().enumerate() {
            let command = if term.command.is_empty() {
                "(shell)".to_string()
            } else {
                term.command.clone()
            };
            list = list.child(item(
                format!("term-remove-{i}"),
                format!("{} \u{b7} {command}", term.label),
                cx.listener(move |this, _, _, cx| {
                    let mut next = this.project_scope.terminals.clone();
                    if i < next.len() {
                        next.remove(i);
                    }
                    this.project_scope.terminals = next.clone();
                    this.set_project_value("terminals", to_value(&next), cx);
                }),
            ));
        }
        let add = add_row(
            "add-terminal",
            vec![
                (80.0, self.terminal_label_input.clone()),
                (0.0, self.terminal_command_input.clone()),
            ],
            cx.listener(|this, _, _, cx| {
                let s = &this.project_scope;
                let label = s.terminal_label_input.read(cx).text().trim().to_string();
                let command = s.terminal_command_input.read(cx).text().trim().to_string();
                if label.is_empty() {
                    return;
                }
                let mut next = s.terminals.clone();
                next.push(TerminalCfg { label, command });
                clear(&this.project_scope.terminal_label_input, cx);
                clear(&this.project_scope.terminal_command_input, cx);
                this.project_scope.terminals = next.clone();
                this.set_project_value("terminals", to_value(&next), cx);
            }),
        );
        div().flex().flex_col().gap(px(6.0)).child(list).child(add)
    }

    fn env_body(&self, cx: &mut Context<SettingsWindowState>) -> Div {
        let mut list = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for (key, value) in &self.env {
            // By key: `env` is a map, so a position in the list means nothing.
            let remove = key.clone();
            list = list.child(item(
                format!("env-remove-{key}"),
                format!("{key}={value}"),
                cx.listener(move |this, _, _, cx| {
                    let mut next = this.project_scope.env.clone();
                    next.remove(&remove);
                    this.project_scope.env = next.clone();
                    this.set_project_value("env", to_value(&next), cx);
                }),
            ));
        }
        let add = add_row(
            "add-env",
            vec![
                (120.0, self.env_key_input.clone()),
                (0.0, self.env_value_input.clone()),
            ],
            cx.listener(|this, _, _, cx| {
                let s = &this.project_scope;
                let key = s.env_key_input.read(cx).text().to_string();
                let value = s.env_value_input.read(cx).text().to_string();
                let mut next = s.env.clone();
                if !add_env_var(&mut next, &key, &value) {
                    return;
                }
                clear(&this.project_scope.env_key_input, cx);
                clear(&this.project_scope.env_value_input, cx);
                this.project_scope.env = next.clone();
                this.set_project_value("env", to_value(&next), cx);
            }),
        );
        div().flex().flex_col().gap(px(6.0)).child(list).child(add)
    }

    fn path_body(&self, cx: &mut Context<SettingsWindowState>) -> Div {
        let mut list = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for (i, dir) in self.path_prepend.iter().enumerate() {
            // Order matters, the first entry wins, so it is shown.
            list = list.child(item(
                format!("path-remove-{i}"),
                format!("{}. {dir}", i + 1),
                cx.listener(move |this, _, _, cx| {
                    let mut next = this.project_scope.path_prepend.clone();
                    remove_path_prepend(&mut next, i);
                    this.project_scope.path_prepend = next.clone();
                    this.set_project_value("path_prepend", to_value(&next), cx);
                }),
            ));
        }
        let add = add_row(
            "add-path-prepend",
            vec![(0.0, self.path_input.clone())],
            cx.listener(|this, _, _, cx| {
                let dir = this.project_scope.path_input.read(cx).text().to_string();
                let mut next = this.project_scope.path_prepend.clone();
                if !add_path_prepend(&mut next, &dir) {
                    return;
                }
                clear(&this.project_scope.path_input, cx);
                this.project_scope.path_prepend = next.clone();
                this.set_project_value("path_prepend", to_value(&next), cx);
            }),
        );
        div().flex().flex_col().gap(px(6.0)).child(list).child(add)
    }
}

impl SettingsWindowState {
    /// Set `key` for the project being shown, writing only a change.
    fn set_project_value(&mut self, key: &str, value: Value, cx: &mut Context<Self>) {
        if self.scope.scope() != Scope::Project {
            return;
        }
        let edits = super::scope::edits_for(
            &self.scope.resolution,
            Scope::Project,
            vec![(key.to_string(), value)],
        );
        self.write_scoped(edits, false, cx);
    }
}

fn to_value<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn clear(input: &Entity<TextInput>, cx: &mut Context<SettingsWindowState>) {
    input.update(cx, |i, cx| i.set_text_silent("", cx));
}

/// A text field sized for a command.
fn field(input: Entity<TextInput>) -> Div {
    div().w(px(260.0)).flex().child(input_frame(input))
}

/// One entry of a list, with × to remove it.
fn item(
    id: String,
    text: String,
    on_remove: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .pl(px(8.0))
        .pr(px(4.0))
        .py(px(2.0))
        .rounded(px(5.0))
        .bg(with_alpha(theme().accent, 0.12))
        .border_1()
        .border_color(with_alpha(theme().accent, 0.3))
        .child(
            div()
                .text_size(px(11.0))
                .font_family(FONT_MONO)
                .text_color(theme().text_primary)
                .child(text),
        )
        .child(
            div()
                .id(SharedString::from(id))
                .cursor_pointer()
                .rounded(px(4.0))
                .p(px(2.0))
                .hover(|s| s.bg(theme().bg_raised))
                .child(icon(icons::X, 10.0, theme().text_faint))
                .on_mouse_down(MouseButton::Left, move |e, w, cx| {
                    cx.stop_propagation();
                    on_remove(e, w, cx);
                }),
        )
}

/// Fields (width, or 0 to fill) and "+ Add".
fn add_row(
    id: &'static str,
    fields: Vec<(f32, Entity<TextInput>)>,
    on_add: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let mut row = div().flex().flex_row().items_center().gap(px(6.0));
    for (width, input) in fields {
        let slot = if width > 0.0 {
            div().w(px(width))
        } else {
            div().flex_1().min_w(px(0.0))
        };
        row = row.child(slot.flex().child(input_frame(input)));
    }
    row.child(super::row::button(id, "+ Add", on_add))
}

/// Settings → (a project): what it sets, on one page.
pub(super) fn render(
    this: &mut SettingsWindowState,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    let name = this.scope.name(Scope::Project);
    let workspace = this.scope.name(Scope::Workspace);
    let path = match &this.scope.target {
        super::scope::Target::Project { path, .. } => path.clone(),
        _ => Default::default(),
    };
    let place = if this.scope.target.is_legacy_project() {
        "In settings.json".to_string()
    } else {
        format!("In {workspace}")
    };
    let description = format!("{place} \u{b7} {}", super::projects::tilde(&path));
    let mut pane = super::row::pane(
        "project-scope-pane",
        name,
        description,
        super::settings_file_link(cx),
    );

    let locked = this.scope.resolution.set_at(Scope::Repo).len();
    if locked > 0 {
        pane = pane.child(repo_banner(locked, cx));
    }
    let resolved = this.repo_defaults.resolved_line(&path);
    for (heading, rows) in BORROWED {
        let mut built: Vec<AnyElement> = Vec::new();
        for (section, id) in rows.iter() {
            if let Some(row) = this.setting_row(*section, id, cx) {
                if row.shown() {
                    built.push(row.into_any_element());
                }
            }
        }
        if *heading == "Repository" && !built.is_empty() && !resolved.is_empty() {
            built.push(
                SettingRow::new("project-repo-resolved", "Resolves to")
                    .help(resolved.clone())
                    .into_any_element(),
            );
        }
        if !built.is_empty() {
            pane = pane.child(group(heading, built));
        }
    }
    for (heading, specs) in super::search::grouped(SETTINGS) {
        let mut rows: Vec<AnyElement> = Vec::new();
        for spec in specs {
            let Some(row) = this.project_scope.setting(spec.id, cx) else {
                continue;
            };
            if !row.shown() {
                continue;
            }
            rows.push(row.into_any_element());
            if spec.id == READY.id {
                rows.extend(last_check_row(&path, cx));
            }
        }
        if !rows.is_empty() {
            pane = pane.child(group(heading, rows));
        }
    }
    pane.into_any_element()
}

/// What the ready check last found, and "Check Now".
fn last_check_row(
    path: &std::path::Path,
    cx: &mut Context<SettingsWindowState>,
) -> Option<AnyElement> {
    let (id, found) = crate::ready::app::at_path(path, cx)?;
    let mut help = match &found {
        None => "Not checked since Allele started.".to_string(),
        Some(found) => match found.problem() {
            None => format!("Ready, checked {}.", found.when()),
            Some(why) => format!("Not ready: {why} (checked {}).", found.when()),
        },
    };
    if let Some(file) = crate::paths::ready_output_dir()
        .and_then(|folder| crate::ready::output_file(&folder, &id))
        .filter(|file| found.is_some() && file.exists())
    {
        let file = super::projects::tilde(&file);
        help.push_str(&format!(" Its output stays on this Mac, in {file}."));
    }
    let check = super::row::button(
        "project-check-now",
        "Check Now",
        cx.listener(move |_, _, _, cx| {
            let Some(asked) = crate::ready::app::ask(&id, cx) else {
                return;
            };
            cx.spawn(async move |this, cx| {
                // The result is on the project, where this row reads it.
                let _ = asked.answer().await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }),
    );
    let row = SettingRow::new("project-last-check", "Last check")
        .help(help)
        .control(div().child(check));
    Some(row.into_any_element())
}

/// This page's own rows.
pub(super) const SETTINGS: &[SettingSpec] = &[STARTUP, SHUTDOWN, READY, TERMINALS, ENV, PATH];

/// "This repo has an allele.json…", with Open allele.json.
fn repo_banner(locked: usize, cx: &mut Context<SettingsWindowState>) -> Div {
    let values = super::scope::count(locked, "value", "values");
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(with_alpha(theme().teal, 0.5))
        .bg(with_alpha(theme().teal, 0.08))
        .child(
            div()
                .text_size(px(TEXT_SM))
                .text_color(theme().text_secondary)
                .child(format!(
                    "This repo's allele.json sets {values}. allele.json wins over every \
                     scope, so {} locked here.",
                    if locked == 1 { "it is" } else { "they are" }
                )),
        )
        .child(
            div()
                .id("open-allele-json")
                .cursor_pointer()
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_color(theme().teal)
                .child("Open allele.json")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.open_repo_file(cx)),
                ),
        )
}

/// Add an environment pair. A blank key adds nothing and returns `false`, so
/// the caller keeps the draft. Keys are trimmed; values are kept verbatim,
/// since a trailing space can matter in a value and never does in a name.
fn add_env_var(env: &mut BTreeMap<String, String>, key: &str, value: &str) -> bool {
    if key.trim().is_empty() {
        return false;
    }
    env.insert(key.trim().to_string(), value.to_string());
    true
}

/// Append a PATH entry, keeping declaration order. Duplicates go through:
/// `ProjectEnv::materialise` collapses them, and refusing one would ignore a
/// click the user meant.
fn add_path_prepend(paths: &mut Vec<String>, dir: &str) -> bool {
    if dir.trim().is_empty() {
        return false;
    }
    paths.push(dir.trim().to_string());
    true
}

/// Remove a PATH entry by position, tolerating a stale index: the list is
/// drawn from a snapshot.
fn remove_path_prepend(paths: &mut Vec<String>, idx: usize) {
    if idx < paths.len() {
        paths.remove(idx);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{add_env_var, add_path_prepend, remove_path_prepend, ROW_KEYS, SETTINGS};

    #[test]
    fn add_env_var_stores_a_trimmed_key_and_a_verbatim_value() {
        let mut env = BTreeMap::new();
        assert!(add_env_var(&mut env, "  APP_ENV  ", " local "));
        assert_eq!(env.get("APP_ENV").map(String::as_str), Some(" local "));
    }

    #[test]
    fn add_env_var_rejects_a_blank_key() {
        let mut env = BTreeMap::new();
        assert!(!add_env_var(&mut env, "   ", "orphan"));
        assert!(env.is_empty());
    }

    #[test]
    fn add_env_var_overwrites_an_existing_key() {
        let mut env = BTreeMap::new();
        add_env_var(&mut env, "APP_ENV", "local");
        add_env_var(&mut env, "APP_ENV", "testing");
        assert_eq!(env.len(), 1);
        assert_eq!(env.get("APP_ENV").map(String::as_str), Some("testing"));
    }

    #[test]
    fn path_entries_keep_their_order() {
        let mut paths = Vec::new();
        add_path_prepend(&mut paths, "/first");
        add_path_prepend(&mut paths, "/second");
        assert!(!add_path_prepend(&mut paths, "  "));
        assert_eq!(paths, ["/first", "/second"]);
    }

    #[test]
    fn removing_a_path_entry_tolerates_a_stale_index() {
        let mut paths = vec!["/a".to_string(), "/b".to_string(), "/c".to_string()];
        remove_path_prepend(&mut paths, 1);
        assert_eq!(paths, ["/a", "/c"]);
        remove_path_prepend(&mut paths, 7);
        assert_eq!(paths, ["/a", "/c"]);
    }

    #[test]
    fn every_own_row_is_counted_in_the_nav() {
        for spec in SETTINGS {
            assert!(ROW_KEYS.contains(&spec.key.unwrap()), "{}", spec.id);
        }
    }
}
