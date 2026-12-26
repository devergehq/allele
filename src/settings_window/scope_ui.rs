//! The Settings window's scope (DEV-1512): which scope it shows, the control
//! along the top that switches it, and where an edit made at that scope goes.
//! What a row says at a scope, and how an edit becomes a write, is
//! [`super::scope`].

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use gpui::prelude::FluentBuilder;
use gpui::*;

use super::row::{chip, switch, ChipTone};
use super::scope::{self, Catalog, Edit, Impact, ScopeView, Target};
use super::{Section, SettingsWindowState, SEARCHABLE};
use crate::settings::Settings;
use crate::theme::{theme, with_alpha, TEXT_XS};
use crate::workspace::resolve::{Resolution, Scope};
use crate::AppState;

/// Which list the scope control has open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScopeMenu {
    Workspaces,
    Projects,
}

/// The scope the window shows, and what it knows to show it.
pub(super) struct ScopeState {
    pub target: Target,
    pub catalog: Catalog,
    pub resolution: Rc<Resolution>,
    pub impact: Rc<HashMap<String, Impact>>,
    pub only_overrides: bool,
    pub expanded: HashSet<String>,
    pub menu: Option<(ScopeMenu, Point<Pixels>)>,
}

impl Default for ScopeState {
    /// Allele, knowing nothing yet: a placeholder while the panes rebuild.
    fn default() -> Self {
        Self {
            target: Target::Allele,
            catalog: Catalog::default(),
            resolution: Rc::new(Resolution::new(&Settings::default())),
            impact: Rc::default(),
            only_overrides: false,
            expanded: HashSet::new(),
            menu: None,
        }
    }
}

impl ScopeState {
    /// The window's scope when it opens: its own window's workspace, or
    /// Allele in the all-projects window (and in tests).
    pub(super) fn open(app: &WeakEntity<AppState>, cx: &mut App) -> Self {
        let catalog = Catalog::load(app, cx);
        let target = catalog
            .own_workspace
            .clone()
            .map_or(Target::Allele, Target::Workspace);
        let allele = allele_settings(app, cx);
        let mut state = Self {
            target,
            catalog,
            resolution: Rc::new(Resolution::new(&allele)),
            impact: Rc::default(),
            only_overrides: false,
            expanded: HashSet::new(),
            menu: None,
        };
        state.resolve(&allele);
        state
    }

    /// Re-read every workspace, then re-resolve. A target that has gone (its
    /// workspace deleted, its project removed) falls back to Allele.
    pub(super) fn reload(&mut self, app: &WeakEntity<AppState>, cx: &mut App) {
        self.catalog = Catalog::load(app, cx);
        let allele = allele_settings(app, cx);
        self.resolve(&allele);
    }

    fn resolve(&mut self, allele: &Settings) {
        if !self.catalog.holds(&self.target) {
            self.target = Target::Allele;
        }
        self.resolution = Rc::new(self.catalog.resolution(&self.target, allele));
        let keys = SEARCHABLE
            .iter()
            .flat_map(|(_, specs)| scope::row_keys(specs.iter()));
        self.impact = Rc::new(self.catalog.impacts(keys));
    }

    pub(super) fn scope(&self) -> Scope {
        self.target.scope()
    }

    pub(super) fn name(&self, scope: Scope) -> String {
        self.catalog.name(&self.target, scope)
    }

    /// The settings the panes show and edit: Allele's own at Allele scope
    /// (so nothing is lost to serde on the way back to `settings.json`),
    /// otherwise every override applied.
    pub(super) fn effective(&self, allele: &Settings) -> Settings {
        match self.target {
            Target::Allele => allele.clone(),
            _ => self.resolution.settings(),
        }
    }

    /// `key`'s value as this scope sees it.
    /// `key` as this scope's controls show it. At project scope that is the
    /// value that runs, so a row allele.json locks shows allele.json's.
    pub(super) fn value(&self, key: &str) -> Option<serde_json::Value> {
        let scope = match self.scope() {
            Scope::Project => Scope::Repo,
            scope => scope,
        };
        scope::effective(&self.resolution, scope, key)
    }

    /// The workspace whose projects the project menu lists: the target's,
    /// else this window's own. `None` lists the all-projects window's.
    pub(super) fn project_context(&self) -> Option<PathBuf> {
        self.target
            .workspace()
            .map(PathBuf::from)
            .or_else(|| self.catalog.own_workspace.clone())
    }

    /// The view every row is drawn with.
    pub(super) fn view(&self, window: WeakEntity<SettingsWindowState>) -> Rc<ScopeView> {
        Rc::new(ScopeView {
            target: self.target.clone(),
            resolution: self.resolution.clone(),
            names: [Scope::Allele, Scope::Workspace, Scope::Project, Scope::Repo]
                .map(|s| self.name(s)),
            only_overrides: self.only_overrides,
            expanded: self.expanded.clone(),
            impact: self.impact.clone(),
            window,
        })
    }

    /// How many of `section`'s rows are set at this scope (the nav's "3 set
    /// here"). Zero at Allele scope, where the nav counts changed values.
    pub(super) fn set_here(&self, section: Section) -> usize {
        if self.scope() == Scope::Allele {
            return 0;
        }
        let view_names =
            [Scope::Allele, Scope::Workspace, Scope::Project, Scope::Repo].map(|s| self.name(s));
        let name = |s: Scope| view_names[s as usize].clone();
        let keys: Vec<&'static str> = match section {
            Section::ProjectScope => super::project_scope::ROW_KEYS.to_vec(),
            _ => SEARCHABLE
                .iter()
                .find(|(s, _)| *s == section)
                .map(|(_, specs)| scope::row_keys(specs.iter()))
                .unwrap_or_default(),
        };
        keys.into_iter()
            .filter(|key| {
                scope::row_state(
                    &self.resolution,
                    self.scope(),
                    self.target.is_legacy_project(),
                    Some(key),
                    allele_only_pane(section),
                    &name,
                )
                .is_some_and(|s| s.is_own())
            })
            .count()
    }
}

/// Panes about this Mac: below Allele every row in them is Allele-only.
pub(super) fn allele_only_pane(section: Section) -> bool {
    matches!(
        section,
        Section::Machines | Section::Sync | Section::Browser | Section::Infrastructure
    )
}

fn allele_settings(app: &WeakEntity<AppState>, cx: &App) -> Settings {
    app.upgrade()
        .map(|app| app.read(cx).user_settings.clone())
        .unwrap_or_default()
}

impl SettingsWindowState {
    /// Workspace settings (⌘,): show this window's own workspace, or Allele
    /// in a window with none. Settings may already be open elsewhere.
    pub(crate) fn show_own_workspace(&mut self, cx: &mut Context<Self>) {
        self.scope.reload(&self.app, cx);
        let target = self
            .scope
            .catalog
            .own_workspace
            .clone()
            .map_or(Target::Allele, Target::Workspace);
        if self.scope.target == target {
            // Already there: show what the file says now.
            self.rebuild_sections(cx);
        } else {
            self.set_target(target, cx);
        }
    }

    /// Show settings for `target`. The panes are rebuilt with its values.
    pub(crate) fn set_target(&mut self, target: Target, cx: &mut Context<Self>) {
        self.scope.menu = None;
        if self.scope.target == target {
            cx.notify();
            return;
        }
        let was_project = self.scope.scope() == Scope::Project;
        self.scope.target = target;
        self.scope.expanded.clear();
        self.scope.reload(&self.app, cx);
        self.rebuild_sections(cx);
        let is_project = self.scope.scope() == Scope::Project;
        if is_project {
            self.select(Section::ProjectScope, cx);
        } else if was_project && self.selected == Section::ProjectScope {
            self.select(Section::Projects, cx);
        }
        cx.notify();
    }

    /// Where an edit from a pane goes. At Allele scope, to the app as
    /// before; below it, as writes of only the keys that change.
    pub(super) fn route(&mut self, action: crate::SettingsAction, cx: &mut Context<Self>) {
        if self.scope.target == Target::Allele {
            self.app
                .update(cx, |state: &mut AppState, cx| {
                    state.pending_action = Some(action.into());
                    cx.notify();
                })
                .ok();
            cx.notify();
            return;
        }
        let edits = scope::edits_for(
            &self.scope.resolution,
            self.scope.scope(),
            scope::action_leaves(&action),
        );
        self.write_scoped(edits, false, cx);
    }

    /// Write `edits` at the current scope and refresh the chips. `rebuild`
    /// also rebuilds the panes from the new values, which a Reset needs and
    /// an edit typed into a field must not have (it would lose the cursor).
    pub(crate) fn write_scoped(&mut self, edits: Vec<Edit>, rebuild: bool, cx: &mut Context<Self>) {
        if edits.is_empty() {
            return;
        }
        if let Err(e) = scope::write(&self.scope.target, &edits, &self.app, cx) {
            tracing::warn!("settings: could not save at this scope: {e}");
        }
        // Turned on here while Allele's own switch is off: macOS has not been
        // asked yet, and now is when someone is at the Mac (DEV-1817).
        if edits
            .iter()
            .any(|e| e.key == "notifications_enabled" && e.value == Some(true.into()))
        {
            if let Some(app) = self.app.upgrade() {
                app.read(cx).platform.notifier.request_permission();
            }
        }
        self.scope.reload(&self.app, cx);
        // Cleanup paths drop what a scope above already has, so redraw them
        // from what was saved.
        let additive = edits
            .iter()
            .any(|e| crate::workspace::resolve::ADDITIVE.contains(&e.key.as_str()));
        if rebuild || additive {
            self.rebuild_sections(cx);
        }
        if edits
            .iter()
            .any(|e| e.key == "git_remote" || e.key == "git_base_branch")
        {
            self.refresh_project_prefs(cx);
        }
        cx.notify();
    }

    /// At project scope, work out in the background which remote and base
    /// branch the project's repo resolves to (DEV-1510), for "Resolves to".
    pub(super) fn refresh_project_prefs(&mut self, cx: &mut Context<Self>) {
        let Target::Project { workspace, path } = &self.scope.target else {
            return;
        };
        let allele = allele_settings(&self.app, cx);
        let prefs = match workspace {
            Some(file) => {
                let ws = self.scope.catalog.workspace(file).map(|w| &w.workspace);
                let project = ws
                    .and_then(|w| w.entry(path))
                    .map(|e| e.project_settings())
                    .unwrap_or_default();
                crate::repo_prefs::RepoPrefs::in_workspace(&allele, ws, &project)
            }
            None => {
                let project = self
                    .scope
                    .catalog
                    .legacy
                    .iter()
                    .flatten()
                    .find(|p| &p.path == path)
                    .map(|p| p.settings.clone())
                    .unwrap_or_default();
                crate::repo_prefs::RepoPrefs::for_project(&allele, &project)
            }
        };
        let path = path.clone();
        self.repo_defaults.resolve(prefs, path, cx);
    }

    /// Reset `key` at this scope: it inherits again.
    pub(crate) fn reset_scoped(&mut self, key: &str, cx: &mut Context<Self>) {
        self.write_scoped(vec![Edit::remove(key)], true, cx);
    }

    pub(crate) fn toggle_expanded(&mut self, row: String, cx: &mut Context<Self>) {
        if !self.scope.expanded.remove(&row) {
            self.scope.expanded.insert(row);
        }
        cx.notify();
    }

    /// Repo ›: the project's `allele.json`, shown in Finder.
    pub(crate) fn open_repo_file(&mut self, cx: &mut Context<Self>) {
        let Target::Project { path, .. } = &self.scope.target else {
            return;
        };
        let file = path.join("allele.json");
        if let Some(app) = self.app.upgrade() {
            let shell = app.read(cx).platform.clone_arcs().shell;
            shell.reveal_in_files(&file);
        }
    }

    fn open_menu(&mut self, menu: ScopeMenu, at: Point<Pixels>, cx: &mut Context<Self>) {
        // Read again, so a workspace made since the window opened is listed.
        self.scope.reload(&self.app, cx);
        self.scope.menu = Some((menu, at));
        cx.notify();
    }

    /// "LightHouse Settings", so the title bar says which scope is showing.
    pub(super) fn title(&self) -> String {
        match self.scope.scope() {
            Scope::Allele => "Allele Settings".into(),
            scope => format!("{} Settings", self.scope.name(scope)),
        }
    }
}

/// The bar along the top: `Settings for  Allele · LightHouse ▾ · api ▾`,
/// and *Show only overrides* (S5, S6, S8).
pub(super) fn render_scope_bar(
    this: &mut SettingsWindowState,
    cx: &mut Context<SettingsWindowState>,
) -> impl IntoElement {
    let state = &this.scope;
    let scope = state.scope();
    let workspace_file = state.project_context();
    let workspace_name = workspace_file
        .as_deref()
        .and_then(|f| state.catalog.workspace(f))
        .map(|w| w.workspace.name.clone());
    let workspace_colour = workspace_file
        .as_deref()
        .and_then(|f| state.catalog.workspace(f))
        .and_then(|w| w.workspace.colour_rgb());
    let has_workspaces = !state.catalog.workspaces.is_empty();
    let project_name = (scope == Scope::Project).then(|| state.name(Scope::Project));
    let has_projects = !state
        .catalog
        .projects_in(workspace_file.as_deref())
        .is_empty();
    let count_here = |s: Scope| -> Option<String> {
        (scope == s)
            .then(|| state.resolution.set_at(s).len())
            .filter(|n| *n > 0)
            .map(|n| scope::count(n, "override", "overrides"))
    };

    let allele = segment(
        "scope-allele",
        "Allele",
        "this Mac",
        None,
        scope == Scope::Allele,
        false,
    )
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(|this, _, _, cx| this.set_target(Target::Allele, cx)),
    );

    let ws_label = workspace_name.clone().unwrap_or_else(|| {
        if state.catalog.legacy.is_some() {
            "All projects".into()
        } else {
            "Workspace".into()
        }
    });
    let ws_detail = count_here(Scope::Workspace).unwrap_or_else(|| "workspace".into());
    let file_for_click = workspace_file.clone();
    let workspace = segment(
        "scope-workspace",
        ws_label,
        ws_detail,
        workspace_colour,
        scope == Scope::Workspace,
        has_workspaces,
    )
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
            // The name picks the workspace; ▾ (or a second click) lists them.
            match &file_for_click {
                Some(file) if this.scope.target != Target::Workspace(file.clone()) => {
                    this.set_target(Target::Workspace(file.clone()), cx)
                }
                _ => this.open_menu(ScopeMenu::Workspaces, e.position, cx),
            }
        }),
    );

    let project_label = project_name.unwrap_or_else(|| "Project".into());
    // With no project chosen the segment is a prompt, not a name.
    let project_detail = count_here(Scope::Project).unwrap_or_else(|| "choose".into());
    let project = segment(
        "scope-project",
        project_label,
        project_detail,
        None,
        scope == Scope::Project,
        has_projects,
    )
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(|this, e: &MouseDownEvent, _, cx| {
            this.open_menu(ScopeMenu::Projects, e.position, cx)
        }),
    );

    let only = state.only_overrides;
    let toggle = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(TEXT_XS))
                .text_color(theme().text_secondary)
                .child("Show only overrides"),
        )
        .child(switch(
            "show-only-overrides",
            only,
            cx.listener(|this, _, _, cx| {
                this.scope.only_overrides = !this.scope.only_overrides;
                cx.notify();
            }),
        ));

    let menu = this
        .scope
        .menu
        .map(|(menu, at)| render_menu(this, menu, at, cx));

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_shrink_0()
        .gap(px(12.0))
        .px(px(14.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(theme().border_subtle)
        .bg(theme().bg_surface)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .min_w(px(0.0))
                .child(
                    div()
                        .text_size(px(TEXT_XS))
                        .text_color(theme().text_faint)
                        .mr(px(4.0))
                        .child("Settings for"),
                )
                .child(allele)
                .child(workspace)
                .child(project),
        )
        .child(toggle)
        .children(menu)
}

/// One part of the scope control.
fn segment(
    id: &'static str,
    label: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    colour: Option<u32>,
    selected: bool,
    has_menu: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .px(px(9.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .bg(if selected {
            theme().bg_raised
        } else {
            theme().bg_surface
        })
        .border_1()
        .border_color(if selected {
            theme().border_default
        } else {
            theme().bg_surface
        })
        .hover(|s| s.bg(theme().bg_raised))
        .when_some(colour, |d, rgb| {
            d.child(div().size(px(7.0)).rounded_full().bg(rgb_color(rgb)))
        })
        .child(
            div()
                .text_size(px(12.0))
                .text_color(if selected {
                    theme().text_primary
                } else {
                    theme().text_secondary
                })
                .child(label.into()),
        )
        .child(
            div()
                .text_size(px(10.0))
                .text_color(if selected {
                    theme().accent
                } else {
                    theme().text_faint
                })
                .child(detail.into()),
        )
        .when(has_menu, |d| {
            d.child(
                div()
                    .text_size(px(9.0))
                    .text_color(theme().text_faint)
                    .child("\u{25be}"),
            )
        })
}

fn rgb_color(rgb: u32) -> Hsla {
    gpui::rgb(rgb).into()
}

/// The list the control opened, over a backdrop that closes it.
fn render_menu(
    this: &SettingsWindowState,
    menu: ScopeMenu,
    at: Point<Pixels>,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    let state = &this.scope;
    let mut items: Vec<(SharedString, SharedString, Target, bool)> = Vec::new();
    match menu {
        ScopeMenu::Workspaces => {
            for known in &state.catalog.workspaces {
                let n = known.workspace.projects.len();
                let detail = format!(
                    "{}{}",
                    scope::count(n, "project", "projects"),
                    if known.open { " \u{b7} open" } else { "" }
                );
                let target = Target::Workspace(known.file.clone());
                let current = state.target.workspace() == Some(known.file.as_path());
                items.push((
                    known.workspace.name.clone().into(),
                    detail.into(),
                    target,
                    current,
                ));
            }
        }
        ScopeMenu::Projects => {
            let context = state.project_context();
            for (name, path) in state.catalog.projects_in(context.as_deref()) {
                let target = Target::Project {
                    workspace: context.clone(),
                    path: path.clone(),
                };
                let current = state.target == target;
                items.push((
                    name.into(),
                    super::projects::tilde(&path).into(),
                    target,
                    current,
                ));
            }
        }
    }
    let empty = match menu {
        ScopeMenu::Workspaces => "No workspaces yet",
        ScopeMenu::Projects => "No projects here",
    };
    let mut list = div()
        .id("scope-menu")
        .occlude()
        .flex()
        .flex_col()
        .min_w(px(220.0))
        .max_h(px(360.0))
        .overflow_y_scroll()
        .py(px(4.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(theme().border_default)
        .bg(theme().bg_surface)
        .shadow_lg();
    if items.is_empty() {
        list = list.child(
            div()
                .px(px(12.0))
                .py(px(6.0))
                .text_size(px(12.0))
                .text_color(theme().text_faint)
                .child(empty),
        );
    }
    for (i, (name, detail, target, current)) in items.into_iter().enumerate() {
        list = list.child(
            div()
                .id(SharedString::from(format!("scope-menu-item-{i}")))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(12.0))
                .py(px(5.0))
                .cursor_pointer()
                .when(current, |d| d.bg(with_alpha(theme().accent, 0.12)))
                .hover(|s| s.bg(theme().bg_raised))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme().text_primary)
                        .child(name),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(theme().text_faint)
                        .child(detail),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.set_target(target.clone(), cx);
                    }),
                ),
        );
    }
    let at = point(at.x, at.y + px(14.0));
    deferred(
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(
                div()
                    .id("scope-menu-backdrop")
                    .occlude()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.scope.menu = None;
                            cx.notify();
                        }),
                    ),
            )
            .child(anchored().position(at).snap_to_window().child(list)),
    )
    .into_any_element()
}

/// The nav's badge at a scope below Allele: "3 set here", or nothing.
pub(super) fn set_here_badge(count: usize) -> Option<AnyElement> {
    (count > 0).then(|| {
        chip(format!("{count} set here"), ChipTone::Accent)
            .text_size(px(10.0))
            .into_any_element()
    })
}

/// Whether a NAV group is wholly about this Mac below Allele, so its
/// heading says "set under Allele".
pub(super) fn group_is_allele_only(sections: &[Section]) -> bool {
    !sections.is_empty() && sections.iter().all(|s| allele_only_pane(*s))
}
