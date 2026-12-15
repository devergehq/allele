//! Open workspace… (⌘O, W6): every workspace in `~/.allele/workspaces/`,
//! the most recently opened first, with search. Picking one opens it in a
//! window of its own, or brings forward the window it is already open in.
//!
//! ```text
//! ┌ Open workspace ─────────────────────────────┐
//! │ 🔍 Search 7 workspaces                       │
//! │ [P] PropertyNow  18 projects        2h ago   │ ← selected
//! │ [D] Deverge      15 projects  open · bring forward
//! ├──────────────────────────────────────────────┤
//! │ Show ~/.allele/workspaces in Finder  Cancel  Open PropertyNow │
//! └──────────────────────────────────────────────┘
//! ```

use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::{chrome, Dismiss};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::theme;
use crate::welcome::Row;
use crate::workspace::recent::Recent;

/// The rows whose name contains `query`, ignoring case. An empty query
/// keeps every row.
pub(crate) fn filter(rows: &[Row], query: &str) -> Vec<Row> {
    let q = query.trim().to_lowercase();
    rows.iter()
        .filter(|r| q.is_empty() || r.name.to_lowercase().contains(&q))
        .cloned()
        .collect()
}

/// The right-hand note on a row: "open · bring forward", "2h ago", or
/// nothing for a workspace never opened.
pub(crate) fn meta(row: &Row) -> Option<String> {
    if row.open {
        return Some("open · bring forward".into());
    }
    let at = UNIX_EPOCH + Duration::from_secs(row.opened_at?);
    Some(crate::conversations::relative_time(at))
}

/// The picker.
pub(crate) struct Picker {
    focus: FocusHandle,
    query: Entity<TextInput>,
    /// Every workspace, in the order shown.
    rows: Vec<Row>,
    /// Index into the filtered rows.
    selected: usize,
    error: Option<String>,
    scroll: ScrollHandle,
}

impl EventEmitter<Dismiss> for Picker {}

impl Focusable for Picker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        // The search field takes the keys; the card still sees arrows and
        // escape as they bubble up.
        self.query.focus_handle(cx)
    }
}

impl Picker {
    pub(crate) fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let loaded = crate::workspace::load_installed();
        let open = crate::open_windows::open_workspaces(cx);
        let rows = crate::welcome::all_rows(&loaded, &Recent::load(), &open);
        let placeholder = format!("Search {}", chrome::count(rows.len(), "workspace"));
        let query = cx.new(|cx| TextInput::new(cx, "", placeholder));
        cx.subscribe(&query, |this: &mut Self, _, event: &TextInputEvent, cx| {
            match event {
                TextInputEvent::Changed => this.selected = 0,
                TextInputEvent::Submitted => this.open_selected(cx),
            }
            cx.notify();
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            query,
            rows,
            selected: 0,
            error: None,
            scroll: ScrollHandle::new(),
        }
    }

    fn shown(&self, cx: &App) -> Vec<Row> {
        filter(&self.rows, self.query.read(cx).text())
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let n = self.shown(cx).len();
        if n == 0 {
            return;
        }
        self.selected = (self.selected as isize + by).rem_euclid(n as isize) as usize;
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.shown(cx).get(self.selected).cloned() else {
            return;
        };
        self.open(row.file, cx);
    }

    /// Open `file` once the picker's own update is over: a new window opens,
    /// or the open one comes forward, and the welcome window gives way.
    fn open(&mut self, file: PathBuf, cx: &mut Context<Self>) {
        let me = cx.weak_entity();
        cx.defer(
            move |cx| match crate::startup::window::open_workspace(cx, &file) {
                Ok(_) => {
                    let _ = me.update(cx, |_, cx| cx.emit(Dismiss));
                    crate::welcome::give_way(cx);
                }
                Err(e) => {
                    let _ = me.update(cx, |this, cx| {
                        this.error = Some(format!("Could not open {}: {e}", file.display()));
                        cx.notify();
                    });
                }
            },
        );
    }
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        let rows = self.shown(cx);
        if self.selected >= rows.len() {
            self.selected = rows.len().saturating_sub(1);
        }
        let selected = rows.get(self.selected).cloned();
        let focused = self.query.focus_handle(cx).is_focused(window);

        let list = div()
            .id("picker-list")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            // Fits the welcome window at its 460px default height.
            .max_h(px(240.0))
            .px(px(10.0))
            .pb(px(10.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .when(rows.is_empty(), |d| {
                d.child(
                    div()
                        .py(px(24.0))
                        .flex()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(t.text_muted)
                        .child(if self.rows.is_empty() {
                            "No workspaces yet. New workspace… makes one."
                        } else {
                            "No workspace matches."
                        }),
                )
            })
            .children(rows.iter().enumerate().map(|(i, row)| {
                let is_selected = i == self.selected;
                let file = row.file.clone();
                div()
                    .id(("picker-row", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .border_1()
                    .cursor_pointer()
                    .border_color(if is_selected {
                        t.accent
                    } else {
                        transparent_black()
                    })
                    .when(is_selected, |d| d.bg(t.bg_raised))
                    .hover(|s| s.bg(t.bg_hover))
                    .child(chrome::avatar(&row.name, row.colour, 26.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().text_size(px(13.0)).child(row.name.clone()))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(t.text_muted)
                                    .child(chrome::count(row.projects, "project")),
                            ),
                    )
                    .children(meta(row).map(|m| {
                        div()
                            .text_size(px(11.0))
                            .text_color(if row.open { t.success } else { t.text_faint })
                            .child(m)
                    }))
                    .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                        this.selected = i;
                        if e.click_count() >= 2 {
                            this.open(file.clone(), cx);
                        }
                        cx.notify();
                    }))
            }));

        let open_button = match &selected {
            Some(row) => chrome::button("picker-open", format!("Open {}", row.name), true)
                .on_click(cx.listener(|this, _, _, cx| this.open_selected(cx)))
                .into_any_element(),
            None => chrome::button_disabled("picker-open", "Open").into_any_element(),
        };

        let card = chrome::card("picker-card", 540.0)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                match e.keystroke.key.as_str() {
                    "escape" => cx.emit(Dismiss),
                    "down" => this.step(1, cx),
                    "up" => this.step(-1, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(
                div()
                    .p(px(18.0))
                    .pb(px(10.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(chrome::title("Open workspace"))
                    .child(chrome::field(self.query.clone().into(), true, focused))
                    .children(self.error.clone().map(chrome::error)),
            )
            .child(list)
            .child(
                chrome::footer()
                    .child(
                        div()
                            .id("picker-reveal")
                            .flex_1()
                            .text_size(px(11.0))
                            .text_color(t.text_muted)
                            .cursor_pointer()
                            .hover(|s| s.text_color(t.text_primary))
                            .child("Show ~/.allele/workspaces in Finder")
                            .on_click(|_, _, cx| {
                                if let Some(root) = crate::paths::workspaces_root() {
                                    let _ = std::fs::create_dir_all(&root);
                                    cx.reveal_path(&root);
                                }
                            }),
                    )
                    .child(
                        chrome::button("picker-cancel", "Cancel", false)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Dismiss))),
                    )
                    .child(open_button),
            );

        chrome::backdrop("picker-backdrop")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(Dismiss)),
            )
            .child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::{filter, meta};
    use crate::welcome::Row;
    use std::path::PathBuf;

    fn row(name: &str, open: bool, opened_at: Option<u64>) -> Row {
        Row {
            file: PathBuf::from(format!("/w/{name}/workspace.toml")),
            name: name.into(),
            colour: None,
            projects: 1,
            opened_at,
            open,
        }
    }

    /// ISC-10: search narrows the list by name, ignoring case.
    #[test]
    fn search_keeps_the_names_that_match() {
        let rows = vec![row("PropertyNow", false, None), row("Deverge", false, None)];
        let names =
            |q: &str| -> Vec<String> { filter(&rows, q).into_iter().map(|r| r.name).collect() };
        assert_eq!(names(""), ["PropertyNow", "Deverge"]);
        assert_eq!(names("  prop "), ["PropertyNow"]);
        assert_eq!(names("VER"), ["Deverge"]);
        assert!(names("zzz").is_empty());
    }

    #[test]
    fn an_open_workspace_says_it_comes_forward() {
        assert_eq!(
            meta(&row("a", true, Some(1))).as_deref(),
            Some("open · bring forward")
        );
        assert_eq!(meta(&row("a", false, None)), None);
        assert!(meta(&row("a", false, Some(1))).is_some());
    }
}
