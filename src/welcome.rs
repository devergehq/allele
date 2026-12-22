//! The welcome window (DEV-1506, W1).
//!
//! Shown at launch, on ⌘N, and when the last workspace window closes. It
//! opens workspaces; it holds no sessions of its own.
//!
//! ```text
//! ┌──────────────────────────┬───────────────────────────────┐
//! │ Allele                   │ RECENT                        │
//! │ v0.12.2                  │ [P] PropertyNow   3 projects  │
//! │                          │     now · open                │
//! │ Bring in your 38 projects…│ [T] Trilogy       5 projects  │
//! │ Open workspace…          │     2h ago                    │
//! │ New workspace…           │                               │
//! │ All projects             │                               │
//! │                          │                               │
//! │ Quit Allele              │                               │
//! └──────────────────────────┴───────────────────────────────┘
//! ```
//!
//! **Where later work plugs in.**
//! - Opening goes through `startup::window::open_workspace`, which focuses a
//!   workspace that is already open. The picker and the header menu
//!   (DEV-1507, `crate::workspace_ui`) call the same function.
//! - *Open workspace…* and *New workspace…* dispatch [`OpenWorkspace`] and
//!   [`NewWorkspace`]; `crate::workspace_ui` handles both, showing its
//!   picker or its setup over this window ([`present`]) when it is in front.
//! - *Bring in your N projects…* (DEV-1508, W5) is offered while
//!   `settings.json` lists projects that have not been brought in. It swaps
//!   this window's content for [`crate::import_grid::ImportGrid`], and back.
//! - *All projects* opens the window that shows every project in
//!   `settings.json`, as Allele did before workspaces. It shows until the
//!   projects are brought in, and after that only while a project left out
//!   of the grid still has sessions or archives in `state.json`, so they stay
//!   reachable until Add project… (DEV-1507) brings that project in too.

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use tracing::{info, warn};

use crate::import_grid::{ImportEvent, ImportGrid};
use crate::state::damaged;
use crate::theme::theme;
use crate::workspace::bring_in;
use crate::workspace::recent::Recent;
use crate::workspace::{Loaded, WorkspaceFile};

actions!(allele, [NewWindow, OpenWorkspace, NewWorkspace]);

/// One workspace as a welcome-window row.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    pub(crate) file: PathBuf,
    pub(crate) name: String,
    pub(crate) colour: Option<u32>,
    pub(crate) projects: usize,
    /// When it was last opened, from Recent; `None` if it never was.
    pub(crate) opened_at: Option<u64>,
    /// Open in a window now.
    pub(crate) open: bool,
}

fn row(ws: &WorkspaceFile, opened_at: Option<u64>, open: &[PathBuf]) -> Row {
    Row {
        file: ws.path.clone(),
        name: ws.workspace.name.clone(),
        colour: ws.workspace.colour_rgb(),
        projects: ws.workspace.projects.len(),
        opened_at,
        open: open.contains(&ws.path),
    }
}

/// Recent's rows: the workspaces opened last, most recent first, at most
/// [`crate::workspace::recent::MAX`]. A workspace whose file is gone or no
/// longer loads is left out.
pub(crate) fn recent_rows(loaded: &Loaded, recent: &Recent, open: &[PathBuf]) -> Vec<Row> {
    recent
        .workspaces
        .iter()
        .filter_map(|entry| {
            let ws = loaded.workspaces.iter().find(|w| w.path == entry.path)?;
            Some(row(ws, Some(entry.opened_at), open))
        })
        .take(crate::workspace::recent::MAX)
        .collect()
}

/// Every workspace, for the Open workspace picker (DEV-1507) and the header
/// menu's Open Recent: the most recently opened first, then the rest by name.
pub(crate) fn all_rows(loaded: &Loaded, recent: &Recent, open: &[PathBuf]) -> Vec<Row> {
    let opened = |p: &Path| {
        recent
            .workspaces
            .iter()
            .find(|e| e.path == p)
            .map(|e| e.opened_at)
    };
    let mut rows: Vec<Row> = loaded
        .workspaces
        .iter()
        .map(|ws| row(ws, opened(&ws.path), open))
        .collect();
    rows.sort_by(|a, b| {
        b.opened_at
            .cmp(&a.opened_at)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    rows
}

/// "now · open", "2h ago", or nothing for a workspace never opened.
fn when(row: &Row) -> Option<String> {
    if row.open {
        return Some("now · open".into());
    }
    let at = UNIX_EPOCH + Duration::from_secs(row.opened_at?);
    Some(crate::conversations::relative_time(at))
}

/// The open welcome window, if any, so ⌘N brings it forward rather than
/// opening a second.
#[derive(Default)]
struct WelcomeWindow(Option<WindowHandle<WelcomeView>>);

impl Global for WelcomeWindow {}

/// Show the welcome window: bring it forward, re-read, if it is open, else
/// open it.
pub(crate) fn show(cx: &mut App) {
    if let Some(handle) = cx.default_global::<WelcomeWindow>().0 {
        let shown = handle
            .update(cx, |view, window, cx| {
                view.reload(cx);
                window.activate_window();
                cx.notify();
            })
            .is_ok();
        if shown {
            return;
        }
    }
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(if crate::paths::is_redirected() {
                "Welcome to Allele — SANDBOX".into()
            } else {
                "Welcome to Allele".into()
            }),
            ..Default::default()
        }),
        window_bounds: Some(WindowBounds::centered(WELCOME_SIZE.into_size(), cx)),
        window_min_size: Some(size(px(620.0), px(380.0))),
        is_resizable: true,
        ..Default::default()
    };
    match cx.open_window(options, |window, cx| {
        window.on_window_should_close(cx, |_, cx| {
            cx.set_global(WelcomeWindow(None));
            true
        });
        cx.new(|cx| {
            // Re-read whenever it comes forward: a workspace may have been
            // opened, closed or created since.
            cx.observe_window_activation(window, |view: &mut WelcomeView, window, cx| {
                if window.is_window_active() {
                    view.reload(cx);
                    cx.notify();
                }
            })
            .detach();
            let mut view = WelcomeView::default();
            view.reload(cx);
            view
        })
    }) {
        Ok(handle) => {
            cx.set_global(WelcomeWindow(Some(handle)));
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            cx.activate(true);
        }
        Err(e) => warn!("could not open the welcome window: {e}"),
    }
}

/// Close the welcome window, if open: it gives way to a workspace that has
/// just opened. DEV-1507's picker calls this after it opens one.
pub(crate) fn give_way(cx: &mut App) {
    if let Some(handle) = cx.default_global::<WelcomeWindow>().0 {
        cx.set_global(WelcomeWindow(None));
        // Deferred: a window opened in this same tick still has work queued.
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }
}

/// The welcome window's own action, ⌘N. Registered once, at launch.
/// Deferred, as `crate::workspace_ui`'s are: ⌘N pressed in this window runs
/// inside its update, where `show` could not bring it forward.
pub(crate) fn register_actions(cx: &mut App) {
    cx.on_action(|_: &NewWindow, cx| cx.defer(show));
}

/// Show the dialog `build` makes over the welcome window, opening the
/// window first if it is closed (DEV-1507's picker and setup). Call from
/// outside any window's update.
pub(crate) fn present<V>(cx: &mut App, build: impl FnOnce(&mut Window, &mut App) -> Entity<V>)
where
    V: Render + EventEmitter<crate::workspace_ui::Dismiss> + Focusable,
{
    show(cx);
    let Some(handle) = cx.default_global::<WelcomeWindow>().0 else {
        return;
    };
    let _ = handle.update(cx, |view, window, cx| {
        let dialog = build(window, cx);
        cx.subscribe(
            &dialog,
            |this: &mut WelcomeView, _, _: &crate::workspace_ui::Dismiss, cx| {
                this.dialog = None;
                cx.notify();
            },
        )
        .detach();
        dialog.focus_handle(cx).focus(window, cx);
        view.dialog = Some(dialog.into());
        cx.notify();
    });
}

/// The welcome window's size, in points.
const WELCOME_SIZE: (f32, f32) = (760.0, 460.0);

trait IntoSize {
    fn into_size(self) -> Size<Pixels>;
}

impl IntoSize for (f32, f32) {
    fn into_size(self) -> Size<Pixels> {
        size(px(self.0), px(self.1))
    }
}

/// Debug builds only: `show` opens the bring-in grid at launch, as if
/// *Bring in your N projects…* were clicked; `save` also saves the grid as
/// suggested. How the grid is tested in a sandbox without driving the UI,
/// like [`crate::startup::window::TEST_OPEN_ENV`].
pub(crate) const TEST_BRING_IN_ENV: &str = "ALLELE_TEST_BRING_IN";

/// See [`TEST_BRING_IN_ENV`]. Does nothing in a release build.
pub(crate) fn test_bring_in_from_env(cx: &mut App) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Ok(mode) = std::env::var(TEST_BRING_IN_ENV) else {
        return;
    };
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(1500))
            .await;
        cx.update(|cx| {
            let Some(handle) = cx.default_global::<WelcomeWindow>().0 else {
                warn!("{TEST_BRING_IN_ENV}: no welcome window");
                return;
            };
            let _ = handle.update(cx, |view, window, cx| {
                if view.offer.is_none() {
                    warn!("{TEST_BRING_IN_ENV}: nothing to bring in");
                    return;
                }
                view.start_import(window, cx);
                if mode == "save" {
                    if let Some((grid, _)) = &view.import {
                        grid.update(cx, |grid, cx| grid.save(cx));
                    }
                }
                info!("{TEST_BRING_IN_ENV}: {mode}");
            });
        });
    })
    .detach();
}

/// The welcome window's view.
#[derive(Default)]
pub(crate) struct WelcomeView {
    recent: Vec<Row>,
    all: Vec<Row>,
    /// The picker or the setup, over this window (DEV-1507).
    dialog: Option<AnyView>,
    /// *All projects* is shown: see the module comment for when.
    show_all_projects: bool,
    /// `settings.json`'s projects not yet brought in: how many, while the
    /// offer stands (DEV-1508).
    offer: Option<usize>,
    /// The bring-in grid, while it shows in place of this window's content.
    import: Option<(Entity<ImportGrid>, Subscription)>,
    /// What the last bring-in made, in words.
    notice: Option<String>,
    /// The last open that failed, in words.
    error: Option<String>,
    /// One line per damaged state file not yet resolved (DEV-1635).
    damaged: Vec<String>,
}

impl WelcomeView {
    /// Read the workspaces, Recent and what is open again.
    pub(crate) fn reload(&mut self, cx: &mut App) {
        let loaded = crate::workspace::load_installed();
        let recent = Recent::load();
        let open = crate::open_windows::open_workspaces(cx);
        self.recent = recent_rows(&loaded, &recent, &open);
        self.all = all_rows(&loaded, &recent, &open);
        let projects = crate::settings::Settings::load().projects;
        self.offer = crate::paths::brought_in_file()
            .filter(|marker| bring_in::offered(&projects, marker))
            .map(|_| projects.len());
        // Before the bring-in, every project's sessions are in state.json;
        // after it, only those of projects left out of the grid.
        // Also when that cannot be told, because the file is damaged.
        let unresolved = damaged::unresolved_installed().unwrap_or_default();
        let state_json = crate::paths::state_file().unwrap_or_default();
        let folder = |f: &PathBuf| damaged::workspace_folder(f, &state_json);
        self.show_all_projects = !projects.is_empty()
            && (self.offer.is_some()
                || unresolved.iter().any(|f| folder(f).is_none())
                || bring_in::holds_sessions_of(&crate::state::PersistedState::load(), &projects));
        self.damaged = unresolved
            .iter()
            .map(|file| {
                let who = folder(file).map_or("All projects".to_string(), |folder| {
                    loaded
                        .workspaces
                        .iter()
                        .find(|w| {
                            crate::open_workspace::folder_of(&w.path).as_ref() == Some(&folder)
                        })
                        .map_or(folder, |w| w.workspace.name.clone())
                });
                damaged::notice(&who, file)
            })
            .collect();
    }

    /// Show the bring-in grid in place of the welcome content, in a window
    /// big enough for it.
    fn start_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let grid = cx.new(ImportGrid::new);
        let sub = cx.subscribe_in(&grid, window, |this, _, event: &ImportEvent, window, cx| {
            this.import = None;
            window.resize(WELCOME_SIZE.into_size());
            this.reload(cx);
            if let ImportEvent::Saved(outcome) = event {
                this.finish_import(outcome, window, cx);
            }
            cx.notify();
        });
        self.import = Some((grid, sub));
        self.error = None;
        window.resize(crate::import_grid::GRID_WINDOW.into_size());
        cx.notify();
    }

    /// After saving: one workspace opens straight away; for several, the
    /// Open workspace picker (DEV-1507) comes up over this window to pick
    /// from, since opening every one at once would bury the screen in
    /// windows.
    fn finish_import(
        &mut self,
        outcome: &bring_in::Outcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let [only] = outcome.files.as_slice() {
            self.open(only.clone(), window, cx);
            return;
        }
        cx.defer(|cx| {
            present(cx, |window, cx| {
                cx.new(|cx| crate::workspace_ui::picker::Picker::new(window, cx))
            })
        });
        self.notice = Some(format!(
            "Made {}. Pick one to open.",
            bring_in::plural(outcome.files.len(), "workspace", "workspaces")
        ));
    }

    /// Open `file`; on success this welcome window gives way to it.
    fn open(&mut self, file: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        match crate::startup::window::open_workspace(cx, &file) {
            Ok(_) => close_self(window, cx),
            Err(e) => {
                warn!("could not open workspace {}: {e}", file.display());
                self.error = Some(format!("Could not open {}: {e}", file.display()));
                cx.notify();
            }
        }
    }
}

/// Close this welcome window once a workspace has opened in its place.
fn close_self(window: &mut Window, cx: &mut App) {
    cx.set_global(WelcomeWindow(None));
    window.remove_window();
}

/// A row in the left column.
fn action_row(id: &'static str, label: &'static str, enabled: bool) -> Stateful<Div> {
    let t = theme();
    div()
        .id(id)
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(6.0))
        .text_size(px(13.0))
        .text_color(if enabled {
            t.text_primary
        } else {
            t.text_faint
        })
        .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(t.bg_hover)))
        .child(label)
}

/// [`action_row`] for a label built at run time.
fn action_row_owned(id: &'static str, label: String) -> Stateful<Div> {
    let t = theme();
    div()
        .id(id)
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(6.0))
        .text_size(px(13.0))
        .text_color(t.text_primary)
        .cursor_pointer()
        .hover(|s| s.bg(t.bg_hover))
        .child(label)
}

/// A workspace's letter on its colour.
fn avatar(row: &Row) -> Div {
    let t = theme();
    let letter = row
        .name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    div()
        .size(px(28.0))
        .flex_shrink_0()
        .rounded(px(7.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(row.colour.map_or(t.bg_raised, |c| rgb(c).into()))
        .text_size(px(13.0))
        .font_weight(FontWeight::BOLD)
        .text_color(if row.colour.is_some() {
            t.bg_base
        } else {
            t.text_secondary
        })
        .child(letter)
}

impl Render for WelcomeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        if let Some((grid, _)) = &self.import {
            return div().size_full().child(grid.clone());
        }
        let t = theme();
        let no_workspace_window = crate::open_windows::count(cx) == 0;
        let (title, rows) = ("RECENT", self.recent.clone());

        let left = div()
            .w(px(260.0))
            .flex_shrink_0()
            .h_full()
            .p(px(24.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .border_r_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .text_size(px(22.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.text_primary)
                    .child("Allele"),
            )
            .child(
                div()
                    .mb(px(20.0))
                    .text_size(px(12.0))
                    .text_color(t.text_muted)
                    .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
            )
            .when_some(self.offer, |d, n| {
                d.child(
                    action_row_owned(
                        "welcome-bring-in",
                        format!(
                            "Bring in your {}…",
                            bring_in::plural(n, "project", "projects")
                        ),
                    )
                    .bg(t.bg_raised)
                    .mb(px(4.0))
                    .on_click(cx.listener(|this, _, window, cx| this.start_import(window, cx))),
                )
            })
            .child(
                action_row("welcome-open", "Open workspace…", true)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenWorkspace), cx)),
            )
            .child(
                action_row("welcome-new", "New workspace…", true)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(NewWorkspace), cx)),
            )
            .when(self.show_all_projects, |d| {
                d.child(
                    action_row("welcome-all-projects", "All projects", true).on_click(cx.listener(
                        |this, _, window, cx| match crate::startup::window::open_legacy(cx) {
                            Ok(_) => close_self(window, cx),
                            Err(e) => {
                                warn!("could not open all projects: {e}");
                                this.error = Some(format!("Could not open all projects: {e}"));
                                cx.notify();
                            }
                        },
                    )),
                )
            })
            .child(div().flex_1())
            .when(no_workspace_window, |d| {
                d.child(
                    action_row("welcome-quit", "Quit Allele", true)
                        .on_click(|_, _, cx| crate::startup::actions::quit(cx)),
                )
            });

        let list = if rows.is_empty() {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(t.text_secondary)
                        .child(if self.all.is_empty() {
                            "No workspaces yet"
                        } else {
                            "Nothing opened recently"
                        }),
                )
                .child(
                    div()
                        .max_w(px(320.0))
                        .text_center()
                        .text_size(px(12.0))
                        .text_color(t.text_faint)
                        .child(match (self.all.is_empty(), self.offer) {
                            (true, Some(n)) => format!(
                                "Your {} are kept, and none of their sessions are lost. \
                                 \u{201c}Bring in your {}\u{201d} sorts them into workspaces.",
                                bring_in::plural(n, "project", "projects"),
                                bring_in::plural(n, "project", "projects"),
                            ),
                            (true, None) => "A workspace you create shows here.".into(),
                            (false, _) => "Open workspace… lists every workspace.".into(),
                        }),
                )
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .children(rows.into_iter().enumerate().map(|(i, row)| {
                    let file = row.file.clone();
                    let detail = match row.projects {
                        1 => "1 project".to_string(),
                        n => format!("{n} projects"),
                    };
                    div()
                        .id(("welcome-row", i))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.bg_hover))
                        .child(avatar(&row))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(t.text_primary)
                                        .child(row.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(t.text_muted)
                                        .child(detail),
                                ),
                        )
                        .children(when(&row).map(|w| {
                            div()
                                .text_size(px(11.0))
                                .text_color(if row.open { t.accent } else { t.text_faint })
                                .child(w)
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open(file.clone(), window, cx)
                        }))
                }))
        };

        let right = div()
            .flex_1()
            .h_full()
            .p(px(24.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.text_muted)
                    .child(title),
            )
            .children(
                self.notice
                    .clone()
                    .map(|n| div().text_size(px(12.0)).text_color(t.accent).child(n)),
            )
            .children(
                self.error
                    .clone()
                    .map(|e| div().text_size(px(12.0)).text_color(t.danger).child(e)),
            )
            .children(self.damaged.iter().map(|n| {
                div()
                    .text_size(px(12.0))
                    .text_color(t.danger)
                    .child(n.clone())
            }))
            .child(list);

        div()
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .bg(t.bg_base)
            .font_family(crate::theme::FONT_UI)
            .child(left)
            .child(right)
            .children(self.dialog.clone())
    }
}

/// Seconds since the epoch of `t`, for tests.
#[cfg(test)]
fn secs(t: std::time::SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap().as_secs()
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in `gpui::test`, which shadows `#[test]`.
    use super::{all_rows, recent_rows, row, secs, when};
    use crate::workspace::recent::Recent;
    use crate::workspace::{Loaded, Workspace, WorkspaceFile};
    use std::path::{Path, PathBuf};

    fn ws(name: &str, projects: usize) -> WorkspaceFile {
        let mut workspace = Workspace::new(name);
        for i in 0..projects {
            workspace
                .projects
                .push(crate::workspace::ProjectEntry::new(format!(
                    "/src/{name}{i}"
                )));
        }
        WorkspaceFile {
            path: PathBuf::from(format!("/w/{name}/workspace.toml")),
            workspace,
        }
    }

    fn loaded(list: Vec<WorkspaceFile>) -> Loaded {
        Loaded {
            workspaces: list,
            problems: Vec::new(),
        }
    }

    #[test]
    fn with_no_workspaces_both_lists_are_empty() {
        let l = loaded(vec![]);
        let r = Recent::default();
        assert!(recent_rows(&l, &r, &[]).is_empty());
        assert!(all_rows(&l, &r, &[]).is_empty());
    }

    #[test]
    fn recent_is_newest_first_and_skips_workspaces_that_are_gone() {
        let l = loaded(vec![ws("a", 1), ws("b", 2), ws("c", 0)]);
        let mut r = Recent::default();
        r.record(Path::new("/w/a/workspace.toml"), 1);
        r.record(Path::new("/w/gone/workspace.toml"), 2);
        r.record(Path::new("/w/b/workspace.toml"), 3);
        let open = vec![PathBuf::from("/w/b/workspace.toml")];
        let rows = recent_rows(&l, &r, &open);
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["b", "a"]);
        assert_eq!(rows[0].projects, 2);
        assert!(rows[0].open);
        assert_eq!(when(&rows[0]).as_deref(), Some("now · open"));
        assert!(!rows[1].open);
    }

    #[test]
    fn every_workspace_lists_the_opened_first_then_by_name() {
        let l = loaded(vec![ws("zeta", 0), ws("Alpha", 0), ws("mid", 0)]);
        let mut r = Recent::default();
        r.record(
            Path::new("/w/mid/workspace.toml"),
            secs(std::time::SystemTime::now()),
        );
        let names: Vec<_> = all_rows(&l, &r, &[]).into_iter().map(|r| r.name).collect();
        assert_eq!(names, ["mid", "Alpha", "zeta"]);
    }

    #[test]
    fn a_workspace_never_opened_shows_no_time() {
        let row = row(&ws("a", 0), None, &[]);
        assert_eq!(when(&row), None);
    }
}
