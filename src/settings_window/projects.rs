//! Settings → Projects (frame S2): the defaults every project inherits, then
//! every project with what it sets itself (blue), whether a versioned
//! allele.json in its repo sets values (teal), and filters. *Edit* opens the
//! project's own settings under its row; they move to project scope in
//! DEV-1512.

use gpui::*;

use super::repo_defaults::{RepoDefaultsSection, DEFAULT_BASE_BRANCH, DEFAULT_REMOTE};
use super::row::{group, rows_card, ChipTone, SettingRow};
use super::search::SettingSpec;
use super::widgets::input_frame;
use super::SettingsWindowState;
use crate::icon::{icon, name as icons};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::theme;
use crate::AppState;

/// Add an environment pair. A blank key is a no-op — the same way the terminals
/// editor treats a blank label — and returns `false` so the caller knows not to
/// clear the draft inputs. Keys are trimmed; values are stored verbatim, since
/// a trailing space can be meaningful in a value and never is in a name.
fn add_env_var(settings: &mut crate::settings::ProjectSettings, key: &str, value: &str) -> bool {
    if key.trim().is_empty() {
        return false;
    }
    settings
        .env
        .insert(key.trim().to_string(), value.to_string());
    true
}

/// Append a PATH prepend entry, preserving declaration order. Duplicates are
/// allowed through: `ProjectEnv::materialise` collapses them, and rejecting one
/// here would mean silently ignoring a click the user meant.
fn add_path_prepend(settings: &mut crate::settings::ProjectSettings, dir: &str) -> bool {
    if dir.trim().is_empty() {
        return false;
    }
    settings.path_prepend.push(dir.trim().to_string());
    true
}

/// Remove a PATH entry by its position in the rendered list, tolerating an
/// index that no longer exists — the list is built from a snapshot, so a
/// concurrent edit can leave a stale row on screen.
fn remove_path_prepend(settings: &mut crate::settings::ProjectSettings, idx: usize) {
    if idx < settings.path_prepend.len() {
        settings.path_prepend.remove(idx);
    }
}

/// What a project can set for itself. Not a row of its own: each project's
/// values open under its *Edit*. It stands for them in search, so "startup"
/// or "env" still finds this pane.
const PROJECT_OWN: SettingSpec = SettingSpec {
    id: "project-own-settings",
    group: "Projects",
    label: "Each project's own settings",
    help: "Startup and shutdown commands, drawer terminals, environment and PATH. Edit a \
           project to set them; allele.json in its repo wins where it sets a value.",
    key: None,
    keywords: &[
        "project",
        "repository",
        "repo",
        "per-project",
        "orchestration",
        "precedence",
        "source",
        "terminal",
        "env",
        "variable",
        "config",
        "allele.json",
    ],
};

/// Every Projects row search knows, in pane order (DEV-1513). The projects
/// themselves are data, listed under [`PROJECT_OWN`]'s heading.
pub(super) const SETTINGS: &[SettingSpec] = &[DEFAULT_REMOTE, DEFAULT_BASE_BRANCH, PROJECT_OWN];

/// Owns the project selection + the startup/shutdown/terminal draft inputs.
pub(super) struct ProjectsSection {
    /// The project whose settings are open under its row.
    selected: Option<usize>,
    filter: Filter,
    /// Each project's allele.json, read once per window rather than per frame.
    repo_configs: std::cell::RefCell<std::collections::HashMap<std::path::PathBuf, RepoConfig>>,
    startup_input: Entity<TextInput>,
    shutdown_input: Entity<TextInput>,
    terminal_label_input: Entity<TextInput>,
    terminal_command_input: Entity<TextInput>,
    env_key_input: Entity<TextInput>,
    env_value_input: Entity<TextInput>,
    path_prepend_input: Entity<TextInput>,
}

impl ProjectsSection {
    pub(super) fn new(cx: &mut Context<SettingsWindowState>) -> Self {
        let startup_input =
            cx.new(|cx| TextInput::new(cx, "", "e.g. session-start.sh {{unique_port}} {{folder}}"));
        cx.subscribe(&startup_input, |this, input, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                let value = input.read(cx).text().to_string();
                this.projects.push_startup(value, &this.app, cx);
            }
        })
        .detach();

        let shutdown_input = cx.new(|cx| TextInput::new(cx, "", "e.g. session-stop.sh {{folder}}"));
        cx.subscribe(
            &shutdown_input,
            |this, input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                    let value = input.read(cx).text().to_string();
                    this.projects.push_shutdown(value, &this.app, cx);
                }
            },
        )
        .detach();

        let terminal_label_input = cx.new(|cx| TextInput::new(cx, "", "Label"));
        let terminal_command_input = cx.new(|cx| TextInput::new(cx, "", "Command"));

        let env_key_input = cx.new(|cx| TextInput::new(cx, "", "NAME"));
        let env_value_input = cx.new(|cx| TextInput::new(cx, "", "value"));
        let path_prepend_input =
            cx.new(|cx| TextInput::new(cx, "", "e.g. /opt/homebrew/opt/php@8.3/bin"));

        Self {
            selected: None,
            filter: Filter::All,
            repo_configs: Default::default(),
            startup_input,
            shutdown_input,
            terminal_label_input,
            terminal_command_input,
            env_key_input,
            env_value_input,
            path_prepend_input,
        }
    }

    fn push_settings(&self, app: &WeakEntity<AppState>, cx: &mut Context<SettingsWindowState>) {
        let Some(project_idx) = self.selected else {
            return;
        };
        let Some(app_entity) = app.upgrade() else {
            return;
        };
        let settings = app_entity
            .read(cx)
            .projects
            .get(project_idx)
            .map(|p| p.settings.clone());
        if let Some(settings) = settings {
            app.update(cx, |state: &mut AppState, cx| {
                state.pending_action = Some(
                    crate::SettingsAction::UpdateProjectSettings {
                        project_idx,
                        settings,
                    }
                    .into(),
                );
                cx.notify();
            })
            .ok();
        }
    }

    fn push_startup(
        &self,
        value: String,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let Some(project_idx) = self.selected else {
            return;
        };
        let startup = if value.trim().is_empty() {
            None
        } else {
            Some(value)
        };
        app.update(cx, |state: &mut AppState, cx| {
            if let Some(project) = state.projects.get_mut(project_idx) {
                project.settings.startup = startup;
            }
            state.pending_action = Some(
                crate::SettingsAction::UpdateProjectSettings {
                    project_idx,
                    settings: state
                        .projects
                        .get(project_idx)
                        .map(|p| p.settings.clone())
                        .unwrap_or_default(),
                }
                .into(),
            );
            cx.notify();
        })
        .ok();
    }

    fn push_shutdown(
        &self,
        value: String,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let Some(project_idx) = self.selected else {
            return;
        };
        let shutdown = if value.trim().is_empty() {
            None
        } else {
            Some(value)
        };
        app.update(cx, |state: &mut AppState, cx| {
            if let Some(project) = state.projects.get_mut(project_idx) {
                project.settings.shutdown = shutdown;
            }
            state.pending_action = Some(
                crate::SettingsAction::UpdateProjectSettings {
                    project_idx,
                    settings: state
                        .projects
                        .get(project_idx)
                        .map(|p| p.settings.clone())
                        .unwrap_or_default(),
                }
                .into(),
            );
            cx.notify();
        })
        .ok();
    }

    /// The project picked in the list, if any.
    pub(super) fn selected_project(&self) -> Option<usize> {
        self.selected
    }

    fn select(
        &mut self,
        idx: usize,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        self.selected = Some(idx);
        let (startup, shutdown) = app
            .upgrade()
            .and_then(|app| {
                let state = app.read(cx);
                state.projects.get(idx).map(|p| {
                    (
                        p.settings.startup.clone().unwrap_or_default(),
                        p.settings.shutdown.clone().unwrap_or_default(),
                    )
                })
            })
            .unwrap_or_default();
        self.startup_input
            .update(cx, |i, cx| i.set_text_silent(&startup, cx));
        self.shutdown_input
            .update(cx, |i, cx| i.set_text_silent(&shutdown, cx));
        cx.notify();
    }

    pub(super) fn render(
        &self,
        app: &WeakEntity<AppState>,
        repo_defaults: &RepoDefaultsSection,
        cx: &mut Context<SettingsWindowState>,
    ) -> impl IntoElement {
        let projects: Vec<ProjectSummary> = app
            .upgrade()
            .map(|app| {
                app.read(cx)
                    .projects
                    .iter()
                    .enumerate()
                    .map(|(idx, p)| ProjectSummary {
                        idx,
                        name: p.name.clone(),
                        path: tilde(&p.source_path),
                        own: own_settings_count(&p.settings),
                        repo: self.repo_config(&p.source_path),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let filter = self.filter;
        let mut rows: Vec<AnyElement> = Vec::new();
        for project in projects.iter().filter(|p| filter.admits(p)) {
            rows.push(self.project_row(project, repo_defaults, app, cx));
        }
        if rows.is_empty() {
            rows.push(
                SettingRow::new("no-projects", "No projects match")
                    .help("Choose All to see every project.")
                    .into_any_element(),
            );
        }

        let count = projects.len();
        let description: SharedString = match count {
            1 => "1 project. Its own settings are saved in settings.json; allele.json in its \
                  repo wins where it sets a value."
                .into(),
            n => format!(
                "{n} projects. Each one's own settings are saved in settings.json; \
                 allele.json in its repo wins where it sets a value."
            )
            .into(),
        };

        super::row::pane("projects-pane", "Projects", description, None)
            .child(self.filters(&projects, cx))
            .child(group(
                DEFAULT_REMOTE.group,
                [&DEFAULT_REMOTE, &DEFAULT_BASE_BRANCH]
                    .iter()
                    .filter_map(|spec| repo_defaults.setting(spec.id, cx))
                    .map(IntoElement::into_any_element)
                    .collect(),
            ))
            .child(group(PROJECT_OWN.group, rows))
    }

    /// What `source`'s allele.json does, read once per window.
    fn repo_config(&self, source: &std::path::Path) -> RepoConfig {
        self.repo_configs
            .borrow_mut()
            .entry(source.to_path_buf())
            .or_insert_with(|| RepoConfig::read(source))
            .clone()
    }

    /// All / Set their own / Have allele.json, each with its count.
    fn filters(&self, projects: &[ProjectSummary], cx: &mut Context<SettingsWindowState>) -> Div {
        let mut bar = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for filter in [Filter::All, Filter::OwnSettings, Filter::AlleleJson] {
            let n = projects.iter().filter(|p| filter.admits(p)).count();
            let on = self.filter == filter;
            bar = bar.child(
                div()
                    .id(SharedString::from(format!(
                        "project-filter-{}",
                        filter.label()
                    )))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(3.0))
                    .rounded_full()
                    .border_1()
                    .border_color(theme().border_default)
                    .bg(if on {
                        theme().bg_raised
                    } else {
                        theme().bg_base
                    })
                    .text_size(px(11.0))
                    .text_color(if on {
                        theme().text_primary
                    } else {
                        theme().text_secondary
                    })
                    .hover(|s| s.bg(theme().bg_raised))
                    .child(format!("{} \u{b7} {n}", filter.label()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.projects.filter = filter;
                            cx.notify();
                        }),
                    ),
            );
        }
        bar
    }

    /// One project: name and folder, Edit, and what it sets itself. Open,
    /// it carries the project's own settings underneath.
    fn project_row(
        &self,
        project: &ProjectSummary,
        repo_defaults: &RepoDefaultsSection,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) -> AnyElement {
        let idx = project.idx;
        let open = self.selected == Some(idx);
        let (chip_text, tone) = project.chip();
        let edit = div()
            .id(SharedString::from(format!("project-edit-{idx}")))
            .cursor_pointer()
            .text_size(px(11.0))
            .text_color(theme().accent)
            .hover(|s| s.text_color(theme().lavender))
            .child(if open { "Done" } else { "Edit \u{203a}" })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    if this.projects.selected == Some(idx) {
                        this.projects.selected = None;
                        this.repo_defaults.refresh(None, &this.app, cx);
                        cx.notify();
                    } else {
                        this.projects.select(idx, &this.app, cx);
                        this.repo_defaults.refresh(Some(idx), &this.app, cx);
                    }
                }),
            );
        let mut row = SettingRow::new(
            SharedString::from(format!("project-{idx}")),
            project.name.clone(),
        )
        .help(project.path.clone())
        .control(edit)
        .chip(chip_text, tone);
        if open {
            row = row.body(self.editor(idx, &project.repo, repo_defaults, app, cx));
        }
        row.into_any_element()
    }

    /// The project's own settings, as rows. Startup, shutdown, terminals,
    /// environment and PATH stay here until project scope (DEV-1512).
    fn editor(
        &self,
        sel_idx: usize,
        repo: &RepoConfig,
        repo_defaults: &RepoDefaultsSection,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) -> Div {
        let terminals: Vec<crate::config::TerminalCfg> = app
            .upgrade()
            .and_then(|app| {
                app.read(cx)
                    .projects
                    .get(sel_idx)
                    .map(|p| p.settings.terminals.clone())
            })
            .unwrap_or_default();

        let mut terminal_list = div().flex().flex_col().gap(px(4.0));
        for (t_idx, term) in terminals.iter().enumerate() {
            terminal_list = terminal_list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(theme().bg_surface)
                    .child(
                        div()
                            .w(px(80.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme().accent)
                            .child(term.label.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(11.0))
                            .text_color(theme().text_secondary)
                            .child(if term.command.is_empty() {
                                "(shell)".to_string()
                            } else {
                                term.command.clone()
                            }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("term-remove-{t_idx}")))
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(theme().bg_raised))
                            .child(icon(icons::X, 12.0, theme().text_faint))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    let Some(sel) = this.projects.selected else {
                                        return;
                                    };
                                    this.app
                                        .update(cx, |state: &mut AppState, _cx| {
                                            if let Some(project) = state.projects.get_mut(sel) {
                                                if t_idx < project.settings.terminals.len() {
                                                    project.settings.terminals.remove(t_idx);
                                                }
                                            }
                                        })
                                        .ok();
                                    this.projects.push_settings(&this.app, cx);
                                    cx.notify();
                                }),
                            ),
                    ),
            );
        }

        // Add terminal row
        let add_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .w(px(80.0))
                    .child(input_frame(self.terminal_label_input.clone())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(input_frame(self.terminal_command_input.clone())),
            )
            .child(
                div()
                    .id("add-terminal")
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(theme().bg_raised)
                    .hover(|s| s.bg(theme().bg_hover))
                    .text_size(px(11.0))
                    .text_color(theme().success)
                    .child("+ Add")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            let label = this
                                .projects
                                .terminal_label_input
                                .read(cx)
                                .text()
                                .to_string();
                            let command = this
                                .projects
                                .terminal_command_input
                                .read(cx)
                                .text()
                                .to_string();
                            if label.trim().is_empty() {
                                return;
                            }
                            let Some(sel) = this.projects.selected else {
                                return;
                            };
                            this.app
                                .update(cx, |state: &mut AppState, _cx| {
                                    if let Some(project) = state.projects.get_mut(sel) {
                                        project.settings.terminals.push(
                                            crate::config::TerminalCfg {
                                                label: label.trim().to_string(),
                                                command: command.trim().to_string(),
                                            },
                                        );
                                    }
                                })
                                .ok();
                            this.projects
                                .terminal_label_input
                                .update(cx, |i, cx| i.set_text_silent("", cx));
                            this.projects
                                .terminal_command_input
                                .update(cx, |i, cx| i.set_text_silent("", cx));
                            this.projects.push_settings(&this.app, cx);
                            cx.notify();
                        }),
                    ),
            );

        // --- Session environment (DEV-486) --------------------------------
        let (env_vars, path_prepend): (Vec<(String, String)>, Vec<String>) = app
            .upgrade()
            .and_then(|app| {
                app.read(cx).projects.get(sel_idx).map(|p| {
                    (
                        p.settings
                            .env
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect(),
                        p.settings.path_prepend.clone(),
                    )
                })
            })
            .unwrap_or_default();

        let mut env_list = div().flex().flex_col().gap(px(4.0));
        for (key, value) in &env_vars {
            // Removal is by key, not index: `env` is a BTreeMap, so an
            // index into the rendered list means nothing to the model.
            let remove_key = key.clone();
            env_list = env_list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(theme().bg_surface)
                    .child(
                        div()
                            .w(px(120.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme().accent)
                            .child(key.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(11.0))
                            .text_color(theme().text_secondary)
                            .child(value.clone()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("env-remove-{key}")))
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(theme().bg_raised))
                            .child(icon(icons::X, 12.0, theme().text_faint))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    let Some(sel) = this.projects.selected else {
                                        return;
                                    };
                                    this.app
                                        .update(cx, |state: &mut AppState, _cx| {
                                            if let Some(project) = state.projects.get_mut(sel) {
                                                project.settings.env.remove(&remove_key);
                                            }
                                        })
                                        .ok();
                                    this.projects.push_settings(&this.app, cx);
                                    cx.notify();
                                }),
                            ),
                    ),
            );
        }

        let env_add_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .w(px(120.0))
                    .child(input_frame(self.env_key_input.clone())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(input_frame(self.env_value_input.clone())),
            )
            .child(
                div()
                    .id("add-env")
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(theme().bg_raised)
                    .hover(|s| s.bg(theme().bg_hover))
                    .text_size(px(11.0))
                    .text_color(theme().success)
                    .child("+ Add")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            let key = this.projects.env_key_input.read(cx).text().to_string();
                            let value = this.projects.env_value_input.read(cx).text().to_string();
                            // Blank key is a no-op add, matching the
                            // blank-label behaviour of the terminals editor.
                            let Some(sel) = this.projects.selected else {
                                return;
                            };
                            let mut added = false;
                            this.app
                                .update(cx, |state: &mut AppState, _cx| {
                                    if let Some(project) = state.projects.get_mut(sel) {
                                        added = add_env_var(&mut project.settings, &key, &value);
                                    }
                                })
                                .ok();
                            if !added {
                                return;
                            }
                            this.projects
                                .env_key_input
                                .update(cx, |i, cx| i.set_text_silent("", cx));
                            this.projects
                                .env_value_input
                                .update(cx, |i, cx| i.set_text_silent("", cx));
                            this.projects.push_settings(&this.app, cx);
                            cx.notify();
                        }),
                    ),
            );

        let mut path_list = div().flex().flex_col().gap(px(4.0));
        for (p_idx, dir) in path_prepend.iter().enumerate() {
            path_list = path_list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(theme().bg_surface)
                    // Order is meaningful — the first entry wins — so the
                    // position is shown rather than left to be inferred.
                    .child(
                        div()
                            .w(px(20.0))
                            .text_size(px(11.0))
                            .text_color(theme().text_faint)
                            .child(format!("{}", p_idx + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(11.0))
                            .text_color(theme().text_secondary)
                            .child(dir.clone()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("path-remove-{p_idx}")))
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(theme().bg_raised))
                            .child(icon(icons::X, 12.0, theme().text_faint))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    let Some(sel) = this.projects.selected else {
                                        return;
                                    };
                                    this.app
                                        .update(cx, |state: &mut AppState, _cx| {
                                            if let Some(project) = state.projects.get_mut(sel) {
                                                remove_path_prepend(&mut project.settings, p_idx);
                                            }
                                        })
                                        .ok();
                                    this.projects.push_settings(&this.app, cx);
                                    cx.notify();
                                }),
                            ),
                    ),
            );
        }

        let path_add_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(input_frame(self.path_prepend_input.clone())),
            )
            .child(
                div()
                    .id("add-path-prepend")
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(theme().bg_raised)
                    .hover(|s| s.bg(theme().bg_hover))
                    .text_size(px(11.0))
                    .text_color(theme().success)
                    .child("+ Add")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            let dir = this.projects.path_prepend_input.read(cx).text().to_string();
                            let Some(sel) = this.projects.selected else {
                                return;
                            };
                            let mut added = false;
                            this.app
                                .update(cx, |state: &mut AppState, _cx| {
                                    if let Some(project) = state.projects.get_mut(sel) {
                                        added = add_path_prepend(&mut project.settings, &dir);
                                    }
                                })
                                .ok();
                            if !added {
                                return;
                            }
                            this.projects
                                .path_prepend_input
                                .update(cx, |i, cx| i.set_text_silent("", cx));
                            this.projects.push_settings(&this.app, cx);
                            cx.notify();
                        }),
                    ),
            );

        let repo_line = repo_defaults.resolved_line(sel_idx);
        let mut sources = SettingRow::new("project-sources", "Where values come from")
            .help(format!("{repo_line}. {}", repo.describe()));
        if let RepoConfig::Invalid = repo {
            sources = sources.chip("allele.json invalid", ChipTone::Danger);
        }
        rows_card(vec![
            sources.into_any_element(),
            SettingRow::new("project-startup", "Startup command")
                .help("Runs once before the drawer terminals start. {{unique_port}} and {{folder}} are filled in.")
                .key("startup")
                .body(input_frame(self.startup_input.clone()))
                .into_any_element(),
            SettingRow::new("project-shutdown", "Shutdown command")
                .help("Runs once when a session is discarded.")
                .key("shutdown")
                .body(input_frame(self.shutdown_input.clone()))
                .into_any_element(),
            SettingRow::new("project-terminals", "Drawer terminals")
                .help("A tab in the drawer for each, started with every new session.")
                .key("terminals")
                .body(div().flex().flex_col().gap(px(6.0)).child(terminal_list).child(add_row))
                .into_any_element(),
            SettingRow::new("project-env", "Environment")
                .help("Exported into every process this project's sessions spawn: the agent, drawer terminals, and the startup and shutdown commands. Values support {{unique_port}} and {{folder}}.")
                .key("env")
                .body(div().flex().flex_col().gap(px(6.0)).child(env_list).child(env_add_row))
                .into_any_element(),
            SettingRow::new("project-path", "PATH prepend")
                .help("Directories added to the front of PATH, first entry winning, to pin a toolchain per project. Drawer terminals run your shell's rc files after this, so an rc line that prepends to PATH still outranks it.")
                .key("path_prepend")
                .body(div().flex().flex_col().gap(px(6.0)).child(path_list).child(path_add_row))
                .into_any_element(),
        ])
    }
}

/// What the project list shows for one project.
struct ProjectSummary {
    idx: usize,
    name: String,
    path: String,
    /// How many of its settings it sets itself.
    own: usize,
    repo: RepoConfig,
}

impl ProjectSummary {
    /// The chip: allele.json first (teal), then its own settings (blue), else
    /// it uses Allele's.
    fn chip(&self) -> (String, ChipTone) {
        match (&self.repo, self.own) {
            (RepoConfig::Invalid, _) => ("allele.json invalid".into(), ChipTone::Danger),
            (RepoConfig::Locks(n), _) => (format!("allele.json \u{b7} {n} locked"), ChipTone::Teal),
            (RepoConfig::Absent, 0) => ("Uses Allele's".into(), ChipTone::Plain),
            (RepoConfig::Absent, n) => (format!("{n} of its own"), ChipTone::Accent),
        }
    }
}

/// The project list's filters (frame S2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    OwnSettings,
    AlleleJson,
}

impl Filter {
    fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::OwnSettings => "Set their own",
            Filter::AlleleJson => "Have allele.json",
        }
    }

    fn admits(self, project: &ProjectSummary) -> bool {
        match self {
            Filter::All => true,
            Filter::OwnSettings => project.own > 0,
            Filter::AlleleJson => !matches!(project.repo, RepoConfig::Absent),
        }
    }
}

/// What a repo's versioned allele.json does to a project.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RepoConfig {
    Absent,
    /// It parses and sets this many values, which win over the UI's.
    Locks(usize),
    Invalid,
}

impl RepoConfig {
    fn read(source: &std::path::Path) -> Self {
        if !source.join("allele.json").exists() {
            return RepoConfig::Absent;
        }
        match crate::config::ProjectConfig::load(source) {
            Some(config) => RepoConfig::Locks(locked_count(&config)),
            None => RepoConfig::Invalid,
        }
    }

    fn describe(&self) -> String {
        match self {
            RepoConfig::Absent => "No allele.json in the repo.".into(),
            RepoConfig::Locks(n) => format!(
                "allele.json in the repo sets {n} value{} and wins over these.",
                if *n == 1 { "" } else { "s" }
            ),
            RepoConfig::Invalid => {
                "allele.json in the repo does not parse; fix it or see the log.".into()
            }
        }
    }
}

/// How many of a project's settings it sets itself, rather than using
/// Allele's.
fn own_settings_count(s: &crate::settings::ProjectSettings) -> usize {
    [
        s.default_branch.is_some(),
        s.remote.is_some(),
        !s.terminals.is_empty(),
        s.startup.is_some(),
        s.shutdown.is_some(),
        !s.env.is_empty(),
        !s.path_prepend.is_empty(),
        !s.session_cleanup_paths.is_empty(),
    ]
    .into_iter()
    .filter(|set| *set)
    .count()
}

/// How many values a repo's allele.json sets.
fn locked_count(c: &crate::config::ProjectConfig) -> usize {
    [
        !c.terminals.is_empty(),
        c.preview.is_some(),
        c.agent.is_some(),
        c.startup.is_some(),
        c.shutdown.is_some(),
        !c.env.is_empty(),
        !c.path_prepend.is_empty(),
    ]
    .into_iter()
    .filter(|set| *set)
    .count()
}

/// `~/Sites/app` for a path under home.
fn tilde(path: &std::path::Path) -> String {
    match dirs::home_dir().and_then(|home| {
        path.strip_prefix(home)
            .ok()
            .map(|r| r.display().to_string())
    }) {
        Some(rest) => format!("~/{rest}"),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    // Named imports, not a glob: this module does `use gpui::*`, and gpui
    // exports its own `test` attribute macro. Re-exporting it through
    // `super::*` shadows the built-in one and blows the macro recursion limit.
    use super::{
        add_env_var, add_path_prepend, own_settings_count, remove_path_prepend, ChipTone, Filter,
        ProjectSummary, RepoConfig,
    };
    use crate::settings::ProjectSettings;

    fn summary(own: usize, repo: RepoConfig) -> ProjectSummary {
        ProjectSummary {
            idx: 0,
            name: "app".into(),
            path: "~/Sites/app".into(),
            own,
            repo,
        }
    }

    #[test]
    fn a_fresh_project_sets_nothing_of_its_own() {
        assert_eq!(own_settings_count(&ProjectSettings::default()), 0);
    }

    #[test]
    fn each_set_value_counts_once() {
        let mut s = ProjectSettings {
            remote: Some("upstream".into()),
            startup: Some("start.sh".into()),
            ..ProjectSettings::default()
        };
        add_env_var(&mut s, "A", "1");
        add_env_var(&mut s, "B", "2");
        // Two env vars are one setting: the project's environment.
        assert_eq!(own_settings_count(&s), 3);
    }

    #[test]
    fn the_chip_says_what_a_project_does() {
        assert_eq!(
            summary(0, RepoConfig::Absent).chip(),
            ("Uses Allele's".to_string(), ChipTone::Plain)
        );
        assert_eq!(
            summary(3, RepoConfig::Absent).chip(),
            ("3 of its own".to_string(), ChipTone::Accent)
        );
        assert_eq!(
            summary(3, RepoConfig::Locks(2)).chip(),
            ("allele.json \u{b7} 2 locked".to_string(), ChipTone::Teal)
        );
        assert_eq!(summary(0, RepoConfig::Invalid).chip().1, ChipTone::Danger);
    }

    #[test]
    fn the_filters_pick_their_projects() {
        let plain = summary(0, RepoConfig::Absent);
        let own = summary(2, RepoConfig::Absent);
        let locked = summary(0, RepoConfig::Locks(1));
        assert!([&plain, &own, &locked]
            .iter()
            .all(|p| Filter::All.admits(p)));
        assert!(!Filter::OwnSettings.admits(&plain));
        assert!(Filter::OwnSettings.admits(&own));
        assert!(!Filter::AlleleJson.admits(&own));
        assert!(Filter::AlleleJson.admits(&locked));
        assert!(Filter::AlleleJson.admits(&summary(0, RepoConfig::Invalid)));
    }

    #[test]
    fn allele_json_is_read_from_the_repo() {
        let dir = std::env::temp_dir().join(format!("allele-repo-config-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(RepoConfig::read(&dir), RepoConfig::Absent);
        std::fs::write(dir.join("allele.json"), "{ not json").unwrap();
        assert_eq!(RepoConfig::read(&dir), RepoConfig::Invalid);
        std::fs::write(
            dir.join("allele.json"),
            r#"{"startup": "start.sh", "terminals": [{"label": "web", "command": "npm run dev"}]}"#,
        )
        .unwrap();
        let read = RepoConfig::read(&dir);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(read, RepoConfig::Locks(2));
    }

    #[test]
    fn add_env_var_stores_a_trimmed_key() {
        let mut s = ProjectSettings::default();
        assert!(add_env_var(&mut s, "  APP_ENV  ", "local"));
        assert_eq!(s.env.get("APP_ENV").map(String::as_str), Some("local"));
    }

    #[test]
    fn add_env_var_keeps_the_value_verbatim() {
        // Trailing space is never meaningful in a name and sometimes is in a
        // value, so only the key gets trimmed.
        let mut s = ProjectSettings::default();
        add_env_var(&mut s, "GREETING", " hello ");
        assert_eq!(s.env.get("GREETING").map(String::as_str), Some(" hello "));
    }

    #[test]
    fn add_env_var_rejects_a_blank_key() {
        let mut s = ProjectSettings::default();
        assert!(!add_env_var(&mut s, "   ", "orphan"));
        assert!(s.env.is_empty());
    }

    #[test]
    fn add_env_var_overwrites_an_existing_key() {
        let mut s = ProjectSettings::default();
        add_env_var(&mut s, "APP_ENV", "local");
        add_env_var(&mut s, "APP_ENV", "testing");
        assert_eq!(s.env.len(), 1);
        assert_eq!(s.env.get("APP_ENV").map(String::as_str), Some("testing"));
    }

    #[test]
    fn add_path_prepend_preserves_declaration_order() {
        let mut s = ProjectSettings::default();
        add_path_prepend(&mut s, "/first");
        add_path_prepend(&mut s, "/second");
        assert_eq!(
            s.path_prepend,
            vec!["/first".to_string(), "/second".to_string()]
        );
    }

    #[test]
    fn add_path_prepend_rejects_blank() {
        let mut s = ProjectSettings::default();
        assert!(!add_path_prepend(&mut s, "  "));
        assert!(s.path_prepend.is_empty());
    }

    #[test]
    fn remove_path_prepend_removes_the_right_entry() {
        let mut s = ProjectSettings::default();
        for dir in ["/a", "/b", "/c"] {
            add_path_prepend(&mut s, dir);
        }
        remove_path_prepend(&mut s, 1);
        assert_eq!(s.path_prepend, vec!["/a".to_string(), "/c".to_string()]);
    }

    #[test]
    fn remove_path_prepend_ignores_a_stale_index() {
        // The list is rendered from a snapshot, so a row can outlive its entry.
        let mut s = ProjectSettings::default();
        add_path_prepend(&mut s, "/only");
        remove_path_prepend(&mut s, 7);
        assert_eq!(s.path_prepend, vec!["/only".to_string()]);
    }
}
