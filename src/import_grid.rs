//! The tick grid that brings `settings.json`'s projects into workspaces
//! (DEV-1508, W5). Shown inside the welcome window; the rules live in
//! [`crate::workspace::bring_in`], this is only the view.
//!
//! ```text
//! Bring in 38 projects
//! Ticks are a suggestion from each project's folder. …
//! ┌────────────────────────────┬─────────────┬──────────┬─────────────┐
//! │ PROJECT                    │ ● Propertyn │ ● Deverge│ + Workspace │
//! │ ~/Sites/clients/propertynow · 18                                  │
//! │ propertynow-api 2 sessions │     [✓]     │   [ ]    │             │
//! │ shared-libs  in two …      │     [✓]     │   [✓]    │             │
//! └────────────────────────────┴─────────────┴──────────┴─────────────┘
//! 5 workspaces · 39 entries from 38 projects · every …  [Not now] [Create 5 workspaces]
//! ```

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use tracing::{info, warn};

use crate::open_windows::Shows;
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::theme;
use crate::workspace::bring_in::{self, plural, Existing, Grid, Outcome, Targets};

/// The welcome window's size while the grid shows.
pub(crate) const GRID_WINDOW: (f32, f32) = (1000.0, 680.0);

const PROJECT_W: f32 = 320.0;
const COLUMN_W: f32 = 112.0;
const ADD_W: f32 = 120.0;
const ROW_H: f32 = 28.0;

/// What the grid tells the welcome window.
pub(crate) enum ImportEvent {
    /// *Not now*: nothing was written; the offer stays.
    Cancelled,
    /// Saved: the workspaces are on disk.
    Saved(Outcome),
}

pub(crate) struct ImportGrid {
    grid: Grid,
    /// One name field per column, in column order.
    names: Vec<Entity<TextInput>>,
    /// Why the last save was refused.
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ImportEvent> for ImportGrid {}

/// The workspaces already on disk, as the grid sees them.
fn existing() -> Vec<Existing> {
    crate::workspace::load_installed()
        .workspaces
        .into_iter()
        .filter_map(|w| {
            Some(Existing {
                folder: crate::open_workspace::folder_of(&w.path)?,
                name: w.workspace.name.clone(),
                colour: w.workspace.colour.clone(),
                file: w.path,
            })
        })
        .collect()
}

/// `path` with the home folder shown as `~`.
fn tilde(path: &std::path::Path) -> String {
    match dirs::home_dir().and_then(|h| path.strip_prefix(h).ok().map(|p| p.to_path_buf())) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// "two", "three", … for the "in two workspaces" note.
fn count_word(n: usize) -> String {
    match n {
        2 => "two".into(),
        3 => "three".into(),
        4 => "four".into(),
        5 => "five".into(),
        n => n.to_string(),
    }
}

impl ImportGrid {
    /// The grid as suggested from `settings.json`, `state.json` and the
    /// workspaces on disk now.
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let projects = crate::settings::Settings::load().projects;
        let state = crate::state::PersistedState::load();
        let grid = Grid::suggest(&projects, &state, existing());
        let mut this = Self {
            grid,
            names: Vec::new(),
            error: None,
            _subscriptions: Vec::new(),
        };
        for i in 0..this.grid.columns.len() {
            this.push_name_field(i, cx);
        }
        this
    }

    fn push_name_field(&mut self, column: usize, cx: &mut Context<Self>) -> Entity<TextInput> {
        let name = self
            .grid
            .columns
            .get(column)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let input = cx.new(|cx| TextInput::new(cx, name, "Name"));
        let sub = cx.subscribe(
            &input,
            move |this: &mut Self, input, event: &TextInputEvent, cx| match event {
                // Renaming a column renames the workspace it makes.
                TextInputEvent::Changed => {
                    let text = input.read(cx).text().to_string();
                    if let Some(c) = this.grid.columns.get_mut(column) {
                        c.name = text;
                    }
                    this.error = None;
                    cx.notify();
                }
                TextInputEvent::Submitted => {}
            },
        );
        self._subscriptions.push(sub);
        self.names.push(input.clone());
        input
    }

    fn add_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let column = self.grid.add_column();
        let input = self.push_name_field(column, cx);
        input.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Why saving cannot go ahead now, beyond the grid's own rules: a window
    /// whose next save would write over what is moved.
    fn blocked_by_windows(&self, cx: &mut App) -> Option<String> {
        if crate::open_windows::showing(cx, &Shows::AllProjects).is_some() {
            return Some(
                "Close the All projects window first, so its sessions are saved before they move."
                    .into(),
            );
        }
        // Every file saving writes to, worked out now: a workspace made and
        // opened after the grid did is not among the grid's existing ones.
        let root = crate::paths::workspaces_root()?;
        let open = crate::open_windows::open_workspaces(cx);
        self.grid
            .target_files(&root)
            .into_iter()
            .find(|f| open.contains(f))
            .map(|f| {
                let name = crate::workspace::Workspace::load(&f)
                    .map(|w| w.name)
                    .unwrap_or_else(|_| f.display().to_string());
                format!("Close {name} first: projects are being added to it.")
            })
    }

    pub(crate) fn save(&mut self, cx: &mut Context<Self>) {
        if let Some(why) = self.blocked_by_windows(cx) {
            self.error = Some(why);
            cx.notify();
            return;
        }
        let Some(targets) = Targets::installed() else {
            self.error = Some("No home folder to write the workspaces to.".into());
            cx.notify();
            return;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        match bring_in::apply(&self.grid, &targets, now) {
            Ok(outcome) => {
                info!(
                    "brought {} projects into {} workspaces ({} sessions moved, {} left out)",
                    outcome.record.placed.len(),
                    outcome.files.len(),
                    outcome.record.sessions_moved,
                    outcome.record.left_out.len()
                );
                cx.emit(ImportEvent::Saved(outcome));
            }
            Err(e) => {
                warn!("bringing projects in was refused: {e}");
                self.error = Some(e);
                cx.notify();
            }
        }
    }

    fn column_colour(&self, column: usize) -> Hsla {
        self.grid
            .columns
            .get(column)
            .and_then(|c| c.colour.as_deref())
            .and_then(crate::workspace::colour_rgb)
            .map_or(theme().accent, |c| rgb(c).into())
    }

    fn render_header_row(&self, cx: &mut Context<Self>) -> Div {
        let t = theme();
        let mut row = div()
            .flex()
            .flex_row()
            .items_end()
            .h(px(48.0))
            .pb(px(8.0))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .w(px(PROJECT_W))
                    .flex_shrink_0()
                    .pl(px(20.0))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.text_muted)
                    .child("PROJECT"),
            );
        for (i, input) in self.names.iter().enumerate() {
            let name = self
                .grid
                .columns
                .get(i)
                .map(|c| c.name.clone())
                .unwrap_or_default();
            let sub = match self.grid.existing_for(&name) {
                Some(_) => "adds to existing".to_string(),
                None => match self.grid.count_in(i) {
                    0 => "empty · not made".to_string(),
                    _ => "new".to_string(),
                },
            };
            row = row.child(
                div()
                    .w(px(COLUMN_W))
                    .flex_shrink_0()
                    .px(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .size(px(7.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(self.column_colour(i)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(3.0))
                                    .rounded(px(4.0))
                                    .hover(|s| s.bg(t.bg_hover))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_primary)
                                    .child(input.clone()),
                            ),
                    )
                    .child(
                        div()
                            .pl(px(12.0))
                            .text_size(px(10.0))
                            .text_color(t.text_faint)
                            .child(sub),
                    ),
            );
        }
        row.child(
            div()
                .id("import-add-workspace")
                .w(px(ADD_W))
                .flex_shrink_0()
                .px(px(10.0))
                .pb(px(14.0))
                .text_size(px(12.0))
                .text_color(t.accent)
                .cursor_pointer()
                .hover(|s| s.text_color(t.text_primary))
                .child("+ Workspace")
                .on_click(cx.listener(|this, _, window, cx| this.add_column(window, cx))),
        )
    }

    fn render_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = theme();
        let mut out: Vec<AnyElement> = Vec::new();
        let mut folder: Option<&std::path::Path> = None;
        for (r, row) in self.grid.rows.iter().enumerate() {
            if folder != Some(row.folder.as_path()) {
                folder = Some(row.folder.as_path());
                let n = self
                    .grid
                    .rows
                    .iter()
                    .filter(|x| x.folder == row.folder)
                    .count();
                out.push(
                    div()
                        .pl(px(20.0))
                        .pt(px(10.0))
                        .pb(px(4.0))
                        .text_size(px(11.0))
                        .font_family(crate::theme::FONT_MONO)
                        .text_color(t.text_faint)
                        .child(format!("{} · {n}", tilde(&row.folder)))
                        .into_any_element(),
                );
            }

            let note = match (row.ticks.len(), row.home()) {
                (n, Some(home)) if n > 1 && row.sessions > 0 => Some(format!(
                    "in {} workspaces · sessions stay in {}",
                    count_word(n),
                    self.grid
                        .columns
                        .get(home)
                        .map(|c| c.name.as_str())
                        .unwrap_or_default()
                )),
                (n, _) if n > 1 => Some(format!("in {} workspaces", count_word(n))),
                _ => None,
            };
            let detail = match (&note, row.sessions) {
                (Some(_), _) | (None, 0) => None,
                (None, n) => Some(plural(n, "session", "sessions")),
            };
            let multi = note.is_some();
            let mut line =
                div()
                    .id(("import-row", r))
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(ROW_H))
                    .when(multi, |d| d.bg(t.bg_hover_soft))
                    .hover(|s| s.bg(t.bg_hover_soft))
                    .child(
                        div()
                            .w(px(PROJECT_W))
                            .flex_shrink_0()
                            .pl(px(20.0))
                            .pr(px(8.0))
                            .flex()
                            .flex_row()
                            .items_baseline()
                            .gap(px(8.0))
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(13.0))
                                    .text_color(t.text_primary)
                                    .child(row.project.name.clone()),
                            )
                            .children(detail.map(|d| {
                                div().text_size(px(11.0)).text_color(t.text_faint).child(d)
                            }))
                            .children(note.map(|n| {
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.0))
                                    .text_color(t.accent)
                                    .child(n)
                            })),
                    );
            for c in 0..self.grid.columns.len() {
                let ticked = row.ticks.contains(&c);
                let colour = self.column_colour(c);
                line = line.child(
                    div()
                        .w(px(COLUMN_W))
                        .flex_shrink_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .id(("import-tick", r * 1000 + c))
                                .size(px(15.0))
                                .rounded(px(4.0))
                                .border_1()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .map(|d| {
                                    if ticked {
                                        d.bg(colour)
                                            .border_color(colour)
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(t.bg_base)
                                            .child("✓")
                                    } else {
                                        d.border_color(t.border_strong)
                                            .hover(|s| s.border_color(colour))
                                    }
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.grid.toggle(r, c);
                                    this.error = None;
                                    cx.notify();
                                })),
                        ),
                );
            }
            out.push(line.into_any_element());
        }
        out
    }
}

/// A footer button.
fn button(id: &'static str, label: String, primary: bool, enabled: bool) -> Stateful<Div> {
    let t = theme();
    div()
        .id(id)
        .px(px(14.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .text_size(px(12.0))
        .map(|d| match (primary, enabled) {
            (true, true) => d
                .bg(t.accent)
                .text_color(t.text_on_accent)
                .cursor_pointer()
                .hover(|s| s.opacity(0.9)),
            (true, false) => d.bg(t.bg_raised).text_color(t.text_faint),
            (false, _) => d
                .bg(t.bg_raised)
                .text_color(t.text_secondary)
                .cursor_pointer()
                .hover(|s| s.bg(t.bg_hover)),
        })
        .child(label)
}

impl Render for ImportGrid {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        let summary = self.grid.summary();
        let problems = self.grid.problems();
        let can_save = problems.is_empty() && summary.entries > 0;
        let table_w = PROJECT_W + COLUMN_W * self.grid.columns.len() as f32 + ADD_W;
        let message = self.error.clone().or_else(|| problems.first().cloned());

        let header = div()
            .px(px(24.0))
            .pt(px(20.0))
            .pb(px(14.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.text_primary)
                    .child(format!(
                        "Bring in {}",
                        plural(self.grid.rows.len(), "project", "projects")
                    )),
            )
            .child(div().text_size(px(12.0)).text_color(t.text_muted).child(
                "Ticks are a suggestion from each project's folder. Sessions go with the first \
                 workspace you tick; the others start empty.",
            ))
            .child(div().text_size(px(12.0)).text_color(t.text_faint).child(
                "A project you leave unticked is not deleted: it stays on this list, and \
                 Add project… can find it later. Click a column's name to rename it.",
            ));

        let table = div()
            .id("import-x")
            .flex_1()
            .min_h_0()
            .overflow_x_scroll()
            .border_t_1()
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .w(px(table_w))
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(self.render_header_row(cx))
                    .child(
                        div()
                            .id("import-y")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .pb(px(10.0))
                            .children(self.render_rows(cx)),
                    ),
            );

        let create_label = match summary.workspaces {
            1 => "Create 1 workspace".to_string(),
            n => format!("Create {n} workspaces"),
        };
        let footer = div()
            .px(px(24.0))
            .py(px(12.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(t.text_secondary)
                            .child(summary.footer()),
                    )
                    .children(
                        message.map(|m| div().text_size(px(12.0)).text_color(t.danger).child(m)),
                    ),
            )
            .child(
                button("import-not-now", "Not now".into(), false, true)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ImportEvent::Cancelled))),
            )
            .child(
                button("import-create", create_label, true, can_save).when(can_save, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                }),
            );

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg_base)
            .font_family(crate::theme::FONT_UI)
            .child(header)
            .child(table)
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::{count_word, tilde};

    #[test]
    fn home_is_shown_as_a_tilde() {
        let home = dirs::home_dir().expect("home");
        assert_eq!(tilde(&home.join("Sites/clients")), "~/Sites/clients");
        assert_eq!(tilde(&home), "~");
        assert_eq!(tilde(std::path::Path::new("/opt/x")), "/opt/x");
    }

    #[test]
    fn small_counts_are_words() {
        assert_eq!(count_word(2), "two");
        assert_eq!(count_word(9), "9");
    }
}
