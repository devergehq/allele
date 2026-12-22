//! New workspace… (⇧⌘N, W7): name it and pick a colour, then add projects
//! or skip. Create writes `~/.allele/workspaces/<folder>/workspace.toml` and
//! opens the workspace in a window of its own.
//!
//! ```text
//!  1 · Name and colour          2 · Add projects (or skip)
//!  ┌ New workspace ─────────┐   ┌ Add projects to Bakery Goods ──┐
//!  │ Name [Bakery Goods   ] │   │ ▢ bakery-ui  ~/Sites/…      ✕  │
//!  │ Saved as ~/.allele/…/  │   │ + Choose folders…  + From another workspace…
//!  │ Colour ● ● ● ● ● ●     │   ├────────────────────────────────┤
//!  ├────────────────────────┤   │ Skip, add later  Back  Create · 1 project
//!  │        Cancel   Next   │   └────────────────────────────────┘
//!  └────────────────────────┘
//! ```

use std::path::{Path, PathBuf};

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::{chrome, Dismiss};
use crate::icon::{icon, name as icons};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::theme;
use crate::workspace::{self, ProjectEntry, Workspace};

/// The six colours offered (W7), by their palette names.
pub(crate) const SWATCHES: [&str; 6] = ["blue", "mauve", "teal", "peach", "yellow", "red"];

/// Why `name` cannot be a new workspace under `root`, or `None` if it can.
pub(crate) fn name_problem(name: &str, root: &Path) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return Some("Give the workspace a name.".into());
    }
    let ws = Workspace::new(name);
    let Ok(file) = ws.file_in(root) else {
        return Some("Use at least one letter or digit.".into());
    };
    if file.exists() {
        let folder = crate::open_workspace::folder_of(&file).unwrap_or_default();
        return Some(format!(
            "A workspace already uses the folder {folder}/. Pick another name."
        ));
    }
    None
}

/// The workspace to write: `name`, `colour`, and `projects` each with an id.
pub(crate) fn build(name: &str, colour: &str, projects: &[ProjectEntry]) -> Workspace {
    let mut ws = Workspace::new(name.trim());
    ws.colour = Some(colour.to_string());
    ws.projects = projects.to_vec();
    ws.assign_ids();
    ws
}

/// Add `path` to `entries` as a fresh entry, unless it is listed already.
pub(crate) fn add_folder(entries: &mut Vec<ProjectEntry>, path: PathBuf) {
    if !entries.iter().any(|e| e.path == path) {
        entries.push(ProjectEntry::new(path));
    }
}

/// A project already in some workspace, offered by "From another workspace…".
#[derive(Clone)]
struct Offer {
    path: PathBuf,
    name: String,
    from: String,
}

/// Every project in every workspace, once per folder, by name.
fn offers() -> Vec<Offer> {
    let mut out: Vec<Offer> = Vec::new();
    for ws in crate::workspace::load_installed().workspaces {
        for entry in &ws.workspace.projects {
            if !out.iter().any(|o| o.path == entry.path) {
                out.push(Offer {
                    path: entry.path.clone(),
                    name: entry.display_name(),
                    from: ws.workspace.name.clone(),
                });
            }
        }
    }
    out.sort_by_key(|o| o.name.to_lowercase());
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Name,
    Projects,
}

/// The setup dialog.
pub(crate) struct Setup {
    focus: FocusHandle,
    step: Step,
    name: Entity<TextInput>,
    colour: usize,
    projects: Vec<ProjectEntry>,
    /// The "From another workspace…" list is showing.
    browsing: bool,
    offers: Vec<Offer>,
    error: Option<String>,
}

impl EventEmitter<Dismiss> for Setup {}

impl Focusable for Setup {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.step {
            Step::Name => self.name.focus_handle(cx),
            Step::Projects => self.focus.clone(),
        }
    }
}

impl Setup {
    pub(crate) fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| TextInput::new(cx, "", "Bakery Goods"));
        cx.subscribe(&name, |this: &mut Self, _, event: &TextInputEvent, cx| {
            match event {
                TextInputEvent::Changed => this.error = None,
                TextInputEvent::Submitted => this.next(cx),
            }
            cx.notify();
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            step: Step::Name,
            name,
            colour: 0,
            projects: Vec::new(),
            browsing: false,
            offers: Vec::new(),
            error: None,
        }
    }

    fn name_text(&self, cx: &App) -> String {
        self.name.read(cx).text().trim().to_string()
    }

    fn next(&mut self, cx: &mut Context<Self>) {
        let Some(root) = crate::paths::workspaces_root() else {
            self.error = Some("No home folder to keep workspaces in.".into());
            return;
        };
        if let Some(problem) = name_problem(&self.name_text(cx), &root) {
            self.error = Some(problem);
            cx.notify();
            return;
        }
        self.error = None;
        self.step = Step::Projects;
        self.offers = offers();
        cx.notify();
    }

    fn choose_folders(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add to workspace".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                let _ = this.update(cx, |this: &mut Self, cx| {
                    for path in paths {
                        // Session folders are copies of a git repository, so
                        // the folder becomes one, as Add project… does.
                        if let Err(e) = crate::git::git_init(&path) {
                            tracing::warn!("git_init: {} failed: {e}", path.display());
                        }
                        add_folder(&mut this.projects, path);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Write the workspace and open it; `with_projects` false is "Skip, add
    /// later".
    fn create(&mut self, with_projects: bool, cx: &mut Context<Self>) {
        let Some(root) = crate::paths::workspaces_root() else {
            return;
        };
        let name = self.name_text(cx);
        // Checked again: another setup may have taken the name since Next,
        // and `save_in` writes over a file of the same name.
        if let Some(problem) = name_problem(&name, &root) {
            self.error = Some(problem);
            cx.notify();
            return;
        }
        let projects = if with_projects {
            self.projects.clone()
        } else {
            Vec::new()
        };
        let ws = build(&name, SWATCHES[self.colour], &projects);
        let file = match ws.save_in(&root) {
            Ok(file) => file,
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        let me = cx.weak_entity();
        cx.defer(
            move |cx| match crate::startup::window::open_workspace(cx, &file) {
                Ok(_) => {
                    let _ = me.update(cx, |_, cx| cx.emit(Dismiss));
                    crate::welcome::give_way(cx);
                }
                Err(e) => {
                    let _ = me.update(cx, |this, cx| {
                        this.error = Some(format!("Created, but could not open it: {e}"));
                        cx.notify();
                    });
                }
            },
        );
    }

    fn render_name(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = theme();
        let name = self.name_text(cx);
        let saved_as = workspace::folder_name(&name).map_or_else(
            || "Saved in ~/.allele/workspaces/".to_string(),
            |f| format!("Saved as ~/.allele/workspaces/{f}/"),
        );
        let focused = self.name.focus_handle(cx).is_focused(window);
        let label = |s: &'static str| div().text_size(px(11.0)).text_color(t.text_muted).child(s);
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .p(px(18.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(div().mb(px(6.0)).child(chrome::title("New workspace")))
                    .child(label("Name"))
                    .child(chrome::field(self.name.clone().into(), false, focused))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_family(crate::theme::FONT_MONO)
                            .text_color(t.text_faint)
                            .child(saved_as),
                    )
                    .children(self.error.clone().map(chrome::error))
                    .child(div().mt(px(6.0)).child(label("Colour")))
                    .child(div().flex().flex_row().gap(px(10.0)).children(
                        SWATCHES.iter().enumerate().map(|(i, swatch)| {
                            let rgb_ = workspace::colour_rgb(swatch).unwrap_or(0x89b4fa);
                            let chosen = i == self.colour;
                            div()
                                .id(("setup-colour", i))
                                .size(px(20.0))
                                .rounded_full()
                                .cursor_pointer()
                                .border_2()
                                .border_color(if chosen {
                                    t.text_primary
                                } else {
                                    transparent_black()
                                })
                                .child(div().size_full().rounded_full().bg(rgb(rgb_)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.colour = i;
                                    cx.notify();
                                }))
                        }),
                    )),
            )
            .child(
                chrome::footer()
                    .child(div().flex_1())
                    .child(
                        chrome::button("setup-cancel", "Cancel", false)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Dismiss))),
                    )
                    .child(
                        chrome::button("setup-next", "Next", true)
                            .on_click(cx.listener(|this, _, _, cx| this.next(cx))),
                    ),
            )
    }

    fn render_projects(&mut self, cx: &mut Context<Self>) -> Div {
        let t = theme();
        let name = self.name_text(cx);
        let rows = self.projects.iter().enumerate().map(|(i, entry)| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(t.bg_raised)
                .child(icon(icons::FOLDER, 14.0, t.success))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().text_size(px(13.0)).child(entry.display_name()))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .font_family(crate::theme::FONT_MONO)
                                .text_color(t.text_faint)
                                .child(chrome::tilde(&entry.path)),
                        ),
                )
                .child(
                    div()
                        .id(("setup-remove", i))
                        .cursor_pointer()
                        .p(px(2.0))
                        .rounded(px(4.0))
                        .hover(|s| s.bg(t.bg_hover))
                        .child(icon(icons::X, 12.0, t.text_muted))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if i < this.projects.len() {
                                this.projects.remove(i);
                            }
                            cx.notify();
                        })),
                )
        });
        let offers = self
            .offers
            .iter()
            .filter(|o| !self.projects.iter().any(|e| e.path == o.path))
            .cloned()
            .collect::<Vec<_>>();
        let browser = div()
            .id("setup-offers")
            .overflow_y_scroll()
            .max_h(px(140.0))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(t.border_subtle)
            .p(px(4.0))
            .when(offers.is_empty(), |d| {
                d.child(
                    div()
                        .p(px(8.0))
                        .text_size(px(11.0))
                        .text_color(t.text_muted)
                        .child("No other workspace has a project to add."),
                )
            })
            .children(offers.into_iter().enumerate().map(|(i, offer)| {
                let path = offer.path.clone();
                div()
                    .id(("setup-offer", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(t.bg_hover))
                    .child(div().flex_1().text_size(px(12.0)).child(offer.name))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(t.text_faint)
                            .child(offer.from),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        add_folder(&mut this.projects, path.clone());
                        cx.notify();
                    }))
            }));
        let create_label = if self.projects.is_empty() {
            "Create".to_string()
        } else {
            format!("Create · {}", chrome::count(self.projects.len(), "project"))
        };
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .p(px(18.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .mb(px(6.0))
                            .child(chrome::title(format!("Add projects to {name}"))),
                    )
                    .when(self.projects.is_empty(), |d| {
                        d.child(
                            div().text_size(px(12.0)).text_color(t.text_muted).child(
                                "No projects yet. Add some now, or skip and add them later.",
                            ),
                        )
                    })
                    .child(
                        div()
                            .id("setup-projects")
                            .overflow_y_scroll()
                            .max_h(px(170.0))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .children(rows),
                    )
                    .child(
                        div()
                            .mt(px(4.0))
                            .flex()
                            .flex_row()
                            .gap(px(14.0))
                            .child(
                                chrome::link("setup-choose", "+ Choose folders…").on_click(
                                    cx.listener(|this, _, _, cx| this.choose_folders(cx)),
                                ),
                            )
                            .child(
                                chrome::link("setup-browse", "+ From another workspace…").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.browsing = !this.browsing;
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                    .when(self.browsing, |d| d.child(browser))
                    .children(self.error.clone().map(chrome::error)),
            )
            .child(
                chrome::footer()
                    .child(
                        div()
                            .id("setup-skip")
                            .flex_1()
                            .text_size(px(11.0))
                            .text_color(t.text_muted)
                            .cursor_pointer()
                            .hover(|s| s.text_color(t.text_primary))
                            .child("Skip, add later")
                            .on_click(cx.listener(|this, _, _, cx| this.create(false, cx))),
                    )
                    .child(
                        chrome::button("setup-back", "Back", false).on_click(cx.listener(
                            |this, _, window, cx| {
                                this.step = Step::Name;
                                this.name.focus_handle(cx).focus(window, cx);
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        chrome::button("setup-create", create_label, true)
                            .on_click(cx.listener(|this, _, _, cx| this.create(true, cx))),
                    ),
            )
    }
}

impl Render for Setup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.step {
            Step::Name => self.render_name(window, cx),
            Step::Projects => self.render_projects(cx),
        };
        chrome::backdrop("setup-backdrop")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(Dismiss)),
            )
            .child(
                chrome::card("setup-card", 460.0)
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(|_, e: &KeyDownEvent, _, cx| {
                        if e.keystroke.key == "escape" {
                            cx.emit(Dismiss);
                            cx.stop_propagation();
                        }
                    }))
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{add_folder, build, name_problem, SWATCHES};
    use crate::workspace::{self, Workspace};
    use std::path::PathBuf;

    fn root() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    /// ISC-13: every colour offered is one the workspace file understands.
    #[test]
    fn every_swatch_is_a_palette_colour() {
        for s in SWATCHES {
            assert!(workspace::colour_rgb(s).is_some(), "{s}");
        }
    }

    /// ISC-14: a blank name, a name with no letters, and a name whose folder
    /// is taken are each refused, with a reason.
    #[test]
    fn a_name_is_refused_when_blank_unusable_or_taken() {
        let root = root();
        assert!(name_problem("  ", root.path()).is_some());
        assert!(name_problem("---", root.path()).is_some());
        assert_eq!(name_problem("Bakery Goods", root.path()), None);
        Workspace::new("Bakery Goods")
            .save_in(root.path())
            .expect("saved");
        let problem = name_problem("bakery  goods!", root.path()).expect("taken");
        assert!(problem.contains("bakery-goods/"), "{problem}");
    }

    /// ISC-16: what Create writes is the name, the colour, and the projects
    /// in order, each with an id.
    #[test]
    fn create_writes_name_colour_and_projects_with_ids() {
        let mut entries = Vec::new();
        add_folder(&mut entries, PathBuf::from("/src/a"));
        add_folder(&mut entries, PathBuf::from("/src/b"));
        add_folder(&mut entries, PathBuf::from("/src/a"));
        let ws = build(" Bakery Goods ", "teal", &entries);
        assert_eq!(ws.name, "Bakery Goods");
        assert_eq!(ws.colour.as_deref(), Some("teal"));
        let paths: Vec<_> = ws.projects.iter().map(|e| e.path.clone()).collect();
        assert_eq!(paths, [PathBuf::from("/src/a"), PathBuf::from("/src/b")]);
        assert!(ws.projects.iter().all(|e| e.id.is_some()));

        let root = root();
        let file = ws.save_in(root.path()).expect("saved");
        assert_eq!(Workspace::load(&file).expect("loads"), ws);
    }

    /// ISC-17: Skip writes a workspace with no projects.
    #[test]
    fn skipping_writes_a_workspace_with_no_projects() {
        let ws = build("Solo", "blue", &[]);
        assert!(ws.projects.is_empty());
        let root = root();
        let file = ws.save_in(root.path()).expect("saved");
        assert!(Workspace::load(&file).expect("loads").projects.is_empty());
    }
}
