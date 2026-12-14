//! The header menu (W2): hung off the workspace's name in the sidebar
//! header, it mirrors the File menu. Drawn in the window's top layer
//! (`deferred`), so neither it nor its Open Recent submenu can end up behind
//! the session pane, which an early draft did.

use std::path::PathBuf;

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::chrome;
use crate::app_state::AppState;
use crate::icon::{icon, name as icons};
use crate::theme::theme;
use crate::welcome::Row;
use crate::workspace::recent::Recent;

/// Where the menu hangs: just under the name, which sits right of the
/// traffic lights in the 38px header.
const ANCHOR: (f32, f32) = (72.0, 34.0);
const MENU_W: f32 = 320.0;
const SUBMENU_W: f32 = 260.0;
/// From the menu's top to the Open Recent row's: the padding, the header,
/// a divider and two items with a second line, as drawn below. The submenu's
/// first row lines up with it.
const RECENT_ROW_TOP: f32 = 149.0;

/// Open Recent's rows: workspaces opened before, the most recent first, not
/// counting `this` one, at most five.
pub(crate) fn recent_rows(all: Vec<Row>, this: Option<&PathBuf>) -> Vec<Row> {
    all.into_iter()
        .filter(|r| r.opened_at.is_some() && Some(&r.file) != this)
        .take(crate::workspace::recent::MAX)
        .collect()
}

impl AppState {
    /// Open the header menu, reading Recent as it stands now.
    pub(crate) fn open_workspace_menu(&mut self, cx: &mut Context<Self>) {
        let loaded = crate::workspace::load_installed();
        let open = crate::open_windows::open_workspaces(cx);
        let all = crate::welcome::all_rows(&loaded, &Recent::load(), &open);
        let this = self.workspace.as_ref().map(|o| &o.file);
        self.workspace_ui.recent = recent_rows(all, this);
        self.workspace_ui.menu_open = true;
        self.workspace_ui.recent_open = false;
        cx.notify();
    }

    fn close_workspace_menu(&mut self, cx: &mut Context<Self>) {
        self.workspace_ui.menu_open = false;
        self.workspace_ui.recent_open = false;
        cx.notify();
    }

    /// The workspace's name in the header, on its pill: its colour, its
    /// name, a chevron. A click opens the menu.
    pub(crate) fn render_workspace_pill(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = theme();
        let (name, colour) = match &self.workspace {
            Some(o) => (o.workspace.name.clone(), o.workspace.colour_rgb()),
            None => ("All projects".to_string(), None),
        };
        let open = self.workspace_ui.menu_open;
        div()
            .id("workspace-pill")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(if open { t.bg_hover } else { t.bg_raised })
            .hover(|s| s.bg(t.bg_hover))
            .when(colour.is_some() || self.workspace.is_some(), |d| {
                d.child(chrome::dot(colour, 8.0))
            })
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::BOLD)
                    .child(name),
            )
            .child(icon(icons::CHEVRON_DOWN, 12.0, t.text_muted))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this: &mut Self, _, _, cx| {
                    cx.stop_propagation();
                    if this.workspace_ui.menu_open {
                        this.close_workspace_menu(cx);
                    } else {
                        this.open_workspace_menu(cx);
                    }
                }),
            )
    }

    /// The menu and its submenu, in the top layer, or nothing when closed.
    pub(crate) fn render_workspace_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.workspace_ui.menu_open {
            return div().into_any_element();
        }
        let t = theme();
        let (name, projects) = match &self.workspace {
            Some(o) => (o.workspace.name.clone(), self.projects.len()),
            None => ("All projects".to_string(), self.projects.len()),
        };
        let sessions: usize = self.projects.iter().map(|p| p.sessions.len()).sum();
        let tally = super::closing::Tally::of(self);
        let running = tally.running + tally.waiting;

        // One row: icon, name (and a second line), shortcut.
        let item = |id: &'static str,
                    glyph: &'static str,
                    label: &'static str,
                    sub: Option<String>,
                    keys: &'static str| {
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(|s| s.bg(t.bg_hover))
                .child(icon(glyph, 13.0, t.text_muted))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(div().text_size(px(13.0)).child(label))
                        .children(
                            sub.map(|s| div().text_size(px(11.0)).text_color(t.text_dim).child(s)),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(t.text_faint)
                        .child(keys),
                )
        };
        let divider = || div().h(px(1.0)).mx(px(2.0)).my(px(2.0)).bg(t.border_subtle);
        // Each item closes the menu, then acts once this window's update is
        // over (see the module note in `workspace_ui`).
        let run = |f: fn(&mut App)| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                this.close_workspace_menu(cx);
                cx.defer(f);
            })
        };
        let leave_recent = cx.listener(|this: &mut Self, hovered: &bool, _, cx| {
            if *hovered && this.workspace_ui.recent_open {
                this.workspace_ui.recent_open = false;
                cx.notify();
            }
        });
        let leave_recent = std::rc::Rc::new(leave_recent);
        let leave = |d: Stateful<Div>| {
            let f = leave_recent.clone();
            d.on_hover(move |h, w, cx| f(h, w, cx))
        };

        let menu = div()
            .w(px(MENU_W))
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .bg(t.bg_raised)
            .border_1()
            .border_color(t.border_default)
            .rounded(px(10.0))
            .shadow_lg()
            .font_family(crate::theme::FONT_UI)
            .text_color(t.text_primary)
            .child(
                div()
                    .px(px(8.0))
                    .pt(px(6.0))
                    .pb(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::BOLD)
                            .child(name),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_family(crate::theme::FONT_MONO)
                            .text_color(t.text_faint)
                            .child(format!(
                                "{} · {}",
                                chrome::count(projects, "project"),
                                chrome::count(sessions, "session")
                            )),
                    ),
            )
            .child(divider())
            .child(leave(
                item(
                    "wsmenu-new-window",
                    icons::APP_WINDOW,
                    "New window",
                    Some("Opens the welcome window".into()),
                    "⌘N",
                )
                .on_click(run(crate::welcome::show)),
            ))
            .child(leave(
                item(
                    "wsmenu-open",
                    icons::FOLDER_OPEN,
                    "Open workspace…",
                    Some("Pick from all your workspaces".into()),
                    "⌘O",
                )
                .on_click(run(super::open_picker)),
            ))
            .child(
                item("wsmenu-recent", icons::HISTORY, "Open Recent", None, "▸")
                    .when(self.workspace_ui.recent_open, |d| d.bg(t.bg_hover))
                    .on_hover(cx.listener(|this: &mut Self, hovered: &bool, _, cx| {
                        if *hovered && !this.workspace_ui.recent_open {
                            this.workspace_ui.recent_open = true;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(|this: &mut Self, _, _, cx| {
                        this.workspace_ui.recent_open = !this.workspace_ui.recent_open;
                        cx.notify();
                    })),
            )
            .child(leave(
                item("wsmenu-new", icons::PLUS, "New workspace…", None, "⇧⌘N")
                    .on_click(run(super::open_setup)),
            ))
            .child(divider())
            .child(leave(
                item("wsmenu-add", icons::FOLDER_PLUS, "Add project…", None, "")
                    .on_click(run(super::open_add_project)),
            ))
            .child(leave(
                item(
                    "wsmenu-settings",
                    icons::SETTINGS,
                    "Workspace settings…",
                    None,
                    "⌘,",
                )
                .on_click(run(crate::startup::actions::open_workspace_settings)),
            ))
            .child(divider())
            .child(leave(
                item(
                    "wsmenu-close",
                    icons::X,
                    "Close workspace",
                    (running > 0).then(|| {
                        format!("Suspends its {}", chrome::count(running, "running session"))
                    }),
                    "⇧⌘W",
                )
                .on_click(run(super::close_front)),
            ));

        let submenu = self.workspace_ui.recent_open.then(|| {
            let rows = self.workspace_ui.recent.clone();
            div()
                .absolute()
                .left(px(MENU_W - 6.0))
                .top(px(RECENT_ROW_TOP - 6.0))
                .w(px(SUBMENU_W))
                .p(px(6.0))
                .flex()
                .flex_col()
                .gap(px(1.0))
                .bg(t.bg_raised)
                .border_1()
                .border_color(t.border_default)
                .rounded(px(10.0))
                .shadow_lg()
                .font_family(crate::theme::FONT_UI)
                .text_color(t.text_primary)
                .when(rows.is_empty(), |d| {
                    d.child(
                        div()
                            .px(px(8.0))
                            .py(px(6.0))
                            .text_size(px(12.0))
                            .text_color(t.text_muted)
                            .child("No other workspace opened yet"),
                    )
                })
                .children(rows.into_iter().enumerate().map(|(i, row)| {
                    let file = row.file.clone();
                    let meta = if row.open {
                        "open · bring forward".to_string()
                    } else {
                        chrome::count(row.projects, "project")
                    };
                    div()
                        .id(("wsmenu-recent-row", i))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.bg_hover))
                        .child(chrome::dot(row.colour, 8.0))
                        .child(div().flex_1().text_size(px(13.0)).child(row.name.clone()))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(if row.open { t.success } else { t.text_faint })
                                .child(meta),
                        )
                        .on_click(cx.listener(move |this: &mut Self, _, _, cx| {
                            this.close_workspace_menu(cx);
                            let file = file.clone();
                            cx.defer(move |cx| {
                                if let Err(e) = crate::startup::window::open_workspace(cx, &file) {
                                    tracing::warn!("could not open {}: {e}", file.display());
                                }
                            });
                        }))
                }))
                .child(div().h(px(1.0)).mx(px(2.0)).my(px(2.0)).bg(t.border_subtle))
                .child(
                    div()
                        .id("wsmenu-recent-all")
                        .flex()
                        .flex_row()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.bg_hover))
                        .text_size(px(12.0))
                        .text_color(t.text_muted)
                        .child(div().flex_1().child("All workspaces…"))
                        .child("⌘O")
                        .on_click(run(super::open_picker)),
                )
        });

        let popover = div()
            .relative()
            .child(menu)
            .children(submenu)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        self.dismissable_popover(
            point(px(ANCHOR.0), px(ANCHOR.1)),
            popover,
            |this: &mut Self, cx| this.close_workspace_menu(cx),
            cx,
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::recent_rows;
    use crate::welcome::Row;
    use std::path::PathBuf;

    fn row(name: &str, opened_at: Option<u64>) -> Row {
        Row {
            file: PathBuf::from(format!("/w/{name}/workspace.toml")),
            name: name.into(),
            colour: None,
            projects: 0,
            opened_at,
            open: false,
        }
    }

    /// ISC-3: Open Recent leaves out this workspace and ones never opened,
    /// and holds five at most.
    #[test]
    fn open_recent_is_the_last_five_others() {
        let all: Vec<Row> = (0..8)
            .map(|i| row(&format!("w{i}"), Some(100 - i)))
            .chain([row("never", None)])
            .collect();
        let this = PathBuf::from("/w/w0/workspace.toml");
        let names: Vec<_> = recent_rows(all, Some(&this))
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, ["w1", "w2", "w3", "w4", "w5"]);
    }
}
