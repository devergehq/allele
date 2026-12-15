//! Add project… (W3): add a project to the workspace in front, either one
//! that is already in another workspace or a folder from anywhere on disk.
//!
//! Adding a project that another workspace has makes a second entry for the
//! same folder: a copy of the other entry's settings, or a fresh start, and
//! the two never sync. The other workspace's file is only read.
//!
//! ```text
//! ┌ Add a project to ● PropertyNow ───────────────────┐
//! │ From another workspace   Choose a folder…          │
//! │ 🔍 shared                                          │
//! │ shared-libs   ~/Sites/…/shared-libs     ● Deverge  │ ← selected
//! │ pn-shared-ui  ~/Sites/…   ● PropertyNow  already here
//! │ Settings for shared-libs in PropertyNow            │
//! │ (•) Copy Deverge's settings   remote: upstream …   │
//! │ ( ) Start fresh                                    │
//! ├────────────────────────────────────────────────────┤
//! │                         Cancel   Add shared-libs   │
//! └────────────────────────────────────────────────────┘
//! ```

use std::path::{Path, PathBuf};

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::{chrome, Dismiss};
use crate::app_state::AppState;
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::theme;
use crate::workspace::{Loaded, ProjectEntry};

/// One project another workspace has, as a row.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Candidate {
    /// The other workspace's entry, as it is in its file.
    pub(crate) entry: ProjectEntry,
    /// The workspace it is in, and its colour.
    pub(crate) from: String,
    pub(crate) from_colour: Option<u32>,
    /// This workspace already has the folder.
    pub(crate) here: bool,
}

/// Every entry of every workspace other than the one in `this_file`, by
/// name; `here` lists the folders this workspace already has.
pub(crate) fn candidates(loaded: &Loaded, this_file: &Path, here: &[PathBuf]) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = loaded
        .workspaces
        .iter()
        .filter(|ws| ws.path != this_file)
        .flat_map(|ws| {
            ws.workspace.projects.iter().map(|entry| Candidate {
                entry: entry.clone(),
                from: ws.workspace.name.clone(),
                from_colour: ws.workspace.colour_rgb(),
                here: here.contains(&entry.path),
            })
        })
        .collect();
    // Ones that can be added first, then by name.
    out.sort_by(|a, b| {
        a.here.cmp(&b.here).then_with(|| {
            a.entry
                .display_name()
                .to_lowercase()
                .cmp(&b.entry.display_name().to_lowercase())
        })
    });
    out
}

/// The candidates whose name, folder or workspace contains `query`,
/// ignoring case.
pub(crate) fn filter(all: &[Candidate], query: &str) -> Vec<Candidate> {
    let q = query.trim().to_lowercase();
    all.iter()
        .filter(|c| {
            q.is_empty()
                || c.entry.display_name().to_lowercase().contains(&q)
                || c.entry.path.to_string_lossy().to_lowercase().contains(&q)
                || c.from.to_lowercase().contains(&q)
        })
        .cloned()
        .collect()
}

/// The entry this workspace gets for `c`: a one-off copy of the other
/// entry, name and settings, or a fresh one that sets nothing. The id is
/// left for [`AppState::add_workspace_entry`] to mint.
pub(crate) fn entry_for(c: &Candidate, copy: bool) -> ProjectEntry {
    let mut entry = if copy {
        c.entry.clone()
    } else {
        ProjectEntry::new(c.entry.path.clone())
    };
    entry.id = None;
    entry
}

/// One line on what an entry's settings set: "default_branch: develop ·
/// terminals: 2 items", at most three keys.
pub(crate) fn summary(settings: &toml::Table) -> String {
    if settings.is_empty() {
        return "Sets nothing of its own; follows its workspace".into();
    }
    let mut keys: Vec<&String> = settings.keys().collect();
    keys.sort();
    let mut parts: Vec<String> = keys
        .iter()
        .take(3)
        .map(|k| {
            let value = match &settings[k.as_str()] {
                toml::Value::String(s) => s.clone(),
                toml::Value::Array(a) => chrome::count(a.len(), "item"),
                toml::Value::Table(_) => "set".into(),
                other => other.to_string(),
            };
            format!("{k}: {value}")
        })
        .collect();
    if keys.len() > 3 {
        parts.push(format!("+{} more", keys.len() - 3));
    }
    parts.join(" · ")
}

/// The dialog.
pub(crate) struct AddProjectDialog {
    state: WeakEntity<AppState>,
    workspace_name: String,
    colour: Option<u32>,
    query: Entity<TextInput>,
    all: Vec<Candidate>,
    /// Index into the filtered rows.
    selected: Option<usize>,
    /// Copy the other entry's settings (the default), or start fresh.
    copy: bool,
    error: Option<String>,
}

impl EventEmitter<Dismiss> for AddProjectDialog {}

impl Focusable for AddProjectDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.query.focus_handle(cx)
    }
}

impl AddProjectDialog {
    /// For the workspace window whose state is `state`.
    pub(crate) fn new(
        state: &AppState,
        weak: WeakEntity<AppState>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (name, colour, file) = state.workspace.as_ref().map_or_else(
            || (String::new(), None, PathBuf::new()),
            |o| {
                (
                    o.workspace.name.clone(),
                    o.workspace.colour_rgb(),
                    o.file.clone(),
                )
            },
        );
        let here: Vec<PathBuf> = state
            .projects
            .iter()
            .map(|p| p.source_path.clone())
            .collect();
        let all = candidates(&crate::workspace::load_installed(), &file, &here);
        let query = cx.new(|cx| TextInput::new(cx, "", "Search other workspaces' projects"));
        cx.subscribe(&query, |this: &mut Self, _, event: &TextInputEvent, cx| {
            match event {
                TextInputEvent::Changed => this.selected = None,
                TextInputEvent::Submitted => this.add_selected(cx),
            }
            cx.notify();
        })
        .detach();
        let selected = all.iter().position(|c| !c.here);
        Self {
            state: weak,
            workspace_name: name,
            colour,
            query,
            all,
            selected,
            copy: true,
            error: None,
        }
    }

    fn shown(&self, cx: &App) -> Vec<Candidate> {
        filter(&self.all, self.query.read(cx).text())
    }

    fn chosen(&self, cx: &App) -> Option<Candidate> {
        let shown = self.shown(cx);
        let i = self
            .selected
            .or_else(|| shown.iter().position(|c| !c.here))?;
        shown.get(i).filter(|c| !c.here).cloned()
    }

    fn add(&mut self, entry: ProjectEntry, cx: &mut Context<Self>) {
        let result = self
            .state
            .update(cx, |state, cx| state.add_workspace_entry(entry, cx))
            .unwrap_or_else(|_| Err("The window has closed.".into()));
        match result {
            Ok(_) => cx.emit(Dismiss),
            Err(e) => {
                self.error = Some(e);
                cx.notify();
            }
        }
    }

    fn add_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = self.chosen(cx) {
            self.add(entry_for(&c, self.copy), cx);
        }
    }

    /// "Choose a folder…": the folder dialog, then add what was picked as a
    /// fresh entry.
    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(format!("Add to {}", self.workspace_name).into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                if let Some(path) = paths.into_iter().next() {
                    // Session folders are copies of a git repository, so the
                    // folder becomes one, as the sidebar's + always did.
                    if let Err(e) = crate::git::git_init(&path) {
                        tracing::warn!("git_init: {} failed: {e}", path.display());
                    }
                    let _ = this.update(cx, |this: &mut Self, cx| {
                        this.add(ProjectEntry::new(path), cx);
                    });
                }
            }
        })
        .detach();
    }
}

impl Render for AddProjectDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        let shown = self.shown(cx);
        let chosen = self.chosen(cx);
        let chosen_index = chosen
            .as_ref()
            .and_then(|c| shown.iter().position(|s| s == c));
        let focused = self.query.focus_handle(cx).is_focused(window);

        let tabs = div()
            .flex()
            .flex_row()
            .gap(px(18.0))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .pb(px(6.0))
                    .border_b_2()
                    .border_color(t.accent)
                    .text_size(px(12.0))
                    .text_color(t.text_primary)
                    .child("From another workspace"),
            )
            .child(
                div()
                    .id("add-project-folder")
                    .pb(px(6.0))
                    .text_size(px(12.0))
                    .text_color(t.text_muted)
                    .cursor_pointer()
                    .hover(|s| s.text_color(t.text_primary))
                    .child("Choose a folder…")
                    .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx))),
            );

        let list = div()
            .id("add-project-list")
            .overflow_y_scroll()
            .max_h(px(220.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .when(shown.is_empty(), |d| {
                d.child(
                    div()
                        .py(px(16.0))
                        .flex()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(t.text_muted)
                        .child(if self.all.is_empty() {
                            "No other workspace has projects yet. Choose a folder… instead."
                        } else {
                            "No project matches."
                        }),
                )
            })
            .children(shown.iter().enumerate().map(|(i, c)| {
                let is_chosen = Some(i) == chosen_index;
                let here = c.here;
                div()
                    .id(("add-project-row", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(if is_chosen {
                        t.accent
                    } else {
                        transparent_black()
                    })
                    .when(is_chosen, |d| d.bg(t.bg_raised))
                    .when(here, |d| d.opacity(0.5))
                    .when(!here, |d| d.cursor_pointer().hover(|s| s.bg(t.bg_hover)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().text_size(px(13.0)).child(c.entry.display_name()))
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .font_family(crate::theme::FONT_MONO)
                                    .text_color(t.text_faint)
                                    .child(chrome::tilde(&c.entry.path)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(8.0))
                            .bg(t.bg_raised)
                            .text_size(px(10.0))
                            .text_color(t.text_secondary)
                            .child(chrome::dot(c.from_colour, 6.0))
                            .child(c.from.clone()),
                    )
                    .when(here, |d| {
                        d.child(
                            div()
                                .text_size(px(10.0))
                                .text_color(t.text_faint)
                                .child("already here"),
                        )
                    })
                    .when(!here, |d| {
                        d.on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                            this.selected = Some(i);
                            if e.click_count() >= 2 {
                                this.add_selected(cx);
                            }
                            cx.notify();
                        }))
                    })
            }));

        let radio = |id: &'static str, on: bool, label: String, detail: String| {
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .cursor_pointer()
                .child(
                    div()
                        .mt(px(2.0))
                        .size(px(12.0))
                        .rounded_full()
                        .border_1()
                        .border_color(if on { t.accent } else { t.border_strong })
                        .when(on, |d| d.bg(t.accent)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(div().text_size(px(12.0)).child(label))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(t.text_faint)
                                .child(detail),
                        ),
                )
        };
        let choice = chosen.as_ref().map(|c| {
            div()
                .px(px(18.0))
                .py(px(12.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .border_t_1()
                .border_color(t.border_subtle)
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(t.text_muted)
                        .child(format!(
                            "Settings for {} in {}",
                            c.entry.display_name(),
                            self.workspace_name
                        )),
                )
                .child(
                    radio(
                        "add-project-copy",
                        self.copy,
                        format!("Copy {}'s settings", c.from),
                        format!(
                            "{} — a one-off copy: editing either later leaves the other alone",
                            summary(&c.entry.settings)
                        ),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.copy = true;
                        cx.notify();
                    })),
                )
                .child(
                    radio(
                        "add-project-fresh",
                        !self.copy,
                        "Start fresh".into(),
                        format!("{}'s defaults", self.workspace_name),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.copy = false;
                        cx.notify();
                    })),
                )
        });

        let add_button = match &chosen {
            Some(c) => chrome::button(
                "add-project-add",
                format!("Add {}", c.entry.display_name()),
                true,
            )
            .on_click(cx.listener(|this, _, _, cx| this.add_selected(cx)))
            .into_any_element(),
            None => chrome::button_disabled("add-project-add", "Add").into_any_element(),
        };

        let heading = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(chrome::title("Add a project to"))
            .child(chrome::dot(self.colour, 8.0))
            .child(
                div()
                    .text_size(px(15.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(self.colour.map_or(t.text_primary, |c| rgb(c).into()))
                    .child(self.workspace_name.clone()),
            );

        chrome::backdrop("add-project-backdrop")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(Dismiss)),
            )
            .child(
                chrome::card("add-project-card", 560.0)
                    .on_key_down(cx.listener(|_, e: &KeyDownEvent, _, cx| {
                        if e.keystroke.key == "escape" {
                            cx.emit(Dismiss);
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        div()
                            .p(px(18.0))
                            .pb(px(10.0))
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(heading)
                            .child(tabs)
                            .child(chrome::field(self.query.clone().into(), true, focused))
                            .child(list)
                            .children(self.error.clone().map(chrome::error)),
                    )
                    .children(choice)
                    .child(
                        chrome::footer()
                            .child(div().flex_1())
                            .child(
                                chrome::button("add-project-cancel", "Cancel", false)
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Dismiss))),
                            )
                            .child(add_button),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{candidates, entry_for, filter, summary};
    use crate::workspace::{Loaded, ProjectEntry, Workspace, WorkspaceFile};
    use std::path::{Path, PathBuf};

    fn ws(name: &str, paths: &[&str]) -> WorkspaceFile {
        let mut workspace = Workspace::new(name);
        for p in paths {
            let mut e = ProjectEntry::new(*p);
            e.id = Some(format!("{name}-{p}"));
            workspace.projects.push(e);
        }
        WorkspaceFile {
            path: PathBuf::from(format!("/w/{name}/workspace.toml")),
            workspace,
        }
    }

    fn loaded() -> Loaded {
        let mut deverge = ws("Deverge", &["/src/shared-libs", "/src/locus"]);
        deverge.workspace.projects[0].settings.insert(
            "default_branch".into(),
            toml::Value::String("develop".into()),
        );
        deverge.workspace.projects[0]
            .settings
            .insert("rest_after_hours".into(), toml::Value::Integer(2));
        Loaded {
            workspaces: vec![ws("PropertyNow", &["/src/pn-ui"]), deverge],
            problems: Vec::new(),
        }
    }

    /// ISC-18, ISC-19: every other workspace's entry is offered; the one this
    /// workspace already has is marked and listed last.
    #[test]
    fn other_workspaces_entries_are_offered_and_ones_here_are_marked() {
        let here = [PathBuf::from("/src/locus")];
        let list = candidates(&loaded(), Path::new("/w/PropertyNow/workspace.toml"), &here);
        let rows: Vec<_> = list
            .iter()
            .map(|c| (c.entry.display_name(), c.from.as_str(), c.here))
            .collect();
        assert_eq!(
            rows,
            [
                ("shared-libs".to_string(), "Deverge", false),
                ("locus".to_string(), "Deverge", true)
            ],
            "this workspace's own pn-ui is not offered"
        );
        let names: Vec<_> = filter(&list, "SHARED")
            .iter()
            .map(|c| c.entry.display_name())
            .collect();
        assert_eq!(names, ["shared-libs"]);
        assert_eq!(
            filter(&list, "deverge").len(),
            2,
            "matches the workspace name too"
        );
    }

    /// ISC-20: a copy takes the whole table, unknown keys included; fresh
    /// takes nothing. Neither carries the other entry's id.
    #[test]
    fn copy_takes_the_whole_entry_and_fresh_takes_nothing() {
        let list = candidates(&loaded(), Path::new("/w/PropertyNow/workspace.toml"), &[]);
        let shared = list
            .iter()
            .find(|c| c.entry.display_name() == "shared-libs")
            .unwrap();
        let copy = entry_for(shared, true);
        assert_eq!(copy.settings, shared.entry.settings);
        assert_eq!(copy.id, None);
        let fresh = entry_for(shared, false);
        assert!(fresh.settings.is_empty());
        assert_eq!(fresh.path, shared.entry.path);
        assert_eq!(fresh.id, None);
    }

    #[test]
    fn the_summary_names_what_an_entry_sets() {
        let list = candidates(&loaded(), Path::new("/w/PropertyNow/workspace.toml"), &[]);
        let shared = list
            .iter()
            .find(|c| c.entry.display_name() == "shared-libs")
            .unwrap();
        assert_eq!(
            summary(&shared.entry.settings),
            "default_branch: develop · rest_after_hours: 2"
        );
        assert!(summary(&toml::Table::new()).starts_with("Sets nothing"));
    }

    /// ISC-20, ISC-21: adding another workspace's project copies its entry
    /// into this workspace, unknown keys and all, with an id of its own, and
    /// leaves the other workspace's file byte for byte as it was.
    #[gpui::test]
    fn adding_leaves_the_other_workspace_untouched(cx: &mut gpui::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let mut deverge = Workspace::new("Deverge");
        let mut shared = ProjectEntry::new("/src/shared-libs");
        shared.id = Some("deverge-shared".into());
        shared
            .settings
            .insert("remote".into(), toml::Value::String("upstream".into()));
        shared
            .settings
            .insert("future_key".into(), toml::Value::Boolean(true));
        deverge.projects.push(shared);
        let deverge_file = deverge.save_in(root.path()).unwrap();
        let before = std::fs::read(&deverge_file).unwrap();
        let pn = Workspace::new("PropertyNow");
        let pn_file = pn.save_in(root.path()).unwrap();

        let fx = crate::app_state::fixture::Fixture::new(cx);
        fx.update(cx, |state, _, _| {
            state.workspace = Some(crate::open_workspace::OpenWorkspace {
                file: pn_file.clone(),
                workspace: pn.clone(),
            })
        });
        let list = candidates(&crate::workspace::load_all(root.path()), &pn_file, &[]);
        assert_eq!(list.len(), 1);
        let entry = entry_for(&list[0], true);
        let (added, again, snapshot) = fx.update(cx, |state, _, cx| {
            let added = state.add_workspace_entry(entry.clone(), cx);
            let again = state.add_workspace_entry(entry.clone(), cx);
            (added, again, state.workspace_snapshot().unwrap())
        });
        assert_eq!(added, Ok(0));
        assert!(again.is_err(), "a folder is in a workspace once");
        let mine = &snapshot.workspace.projects[0];
        assert_eq!(mine.path, PathBuf::from("/src/shared-libs"));
        assert_eq!(
            mine.settings.get("future_key"),
            Some(&toml::Value::Boolean(true))
        );
        assert_eq!(
            mine.settings.get("remote"),
            Some(&toml::Value::String("upstream".into()))
        );
        assert!(mine.id.is_some());
        assert_ne!(mine.id.as_deref(), Some("deverge-shared"));
        // This workspace's file gets it, the other's does not change.
        crate::open_workspace::save_workspace(&snapshot);
        assert_eq!(
            Workspace::load(&pn_file).unwrap().projects[0].settings,
            mine.settings
        );
        assert_eq!(std::fs::read(&deverge_file).unwrap(), before);
    }
}
