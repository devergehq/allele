//! Native Settings window — a standalone GPUI entity opened from the
//! "Allele → Settings…" menu item.
//!
//! Layout matches the platform convention: section list on the left, grouped
//! under Sessions / Projects / This Mac / Integrations, and the selected
//! section's pane on the right. Panes are built from one row component,
//! [`row::SettingRow`] (DEV-1511): label and help, control, source chip,
//! Reset.
//!
//! The window owns no persistent state. It mirrors the relevant fields
//! from `AppState.user_settings` and pushes every mutation back through
//! a `PendingAction::*`, so the main window remains the single source
//! of truth for settings and persistence.
//!
//! The window shows one scope at a time (DEV-1512, frames S5, S6, S8): Allele,
//! a workspace, or one project in it, picked with the control along the top.
//! Every row then says where its value comes from, and an edit is saved at
//! that scope. See [`scope`] and [`scope_ui`].
//!
//! The search box finds settings, not sections (DEV-1513, frame S7): while it
//! holds a query the pane is replaced by the matching rows themselves, live,
//! grouped by scope. See [`search`] for how panes join the index.
//!
//! All text fields use the reusable `text_input::TextInput` component,
//! which gives proper cursor, drag-to-select, paste, IME, and arrow
//! navigation. The settings window subscribes to each input's
//! `Changed` / `Submitted` events to push state out.

use std::time::Duration;

use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::{theme, TEXT_SM, TEXT_XS};
use crate::AppState;
use gpui::*;

mod agents;
mod alerts;
mod appearance;
mod browser;
mod editor;
mod infrastructure;
mod machines;
mod naming;
mod pairing;
mod project_scope;
mod projects;
mod repo_defaults;
pub(crate) mod row;
pub(crate) mod scope;
mod scope_ui;
mod search;
mod sessions;
mod sync;
// Test-only: the file gates itself with `#![cfg(test)]`.
mod tag_tests;
pub(crate) mod widgets;
use agents::AgentsSection;
use alerts::AlertsSection;
use appearance::AppearanceSection;
use browser::BrowserSection;
use editor::EditorSection;
use infrastructure::InfraSection;
use machines::MachinesSection;
use naming::NamingSection;
use projects::ProjectsSection;
use row::{PaneFocus, SettingRow};
use search::{Hit, Results, SettingSpec};
use sessions::SessionsSection;
use sync::SyncSection;

/// How long a row opened from a search result stays highlighted.
const HIGHLIGHT_FOR: Duration = Duration::from_secs(3);

/// The panes whose settings are rows, with their rows (DEV-1513). A pane joins
/// search by adding itself here and answering
/// [`SettingsWindowState::setting_row`]; every other pane is found as a whole
/// by its [`Section::keywords`].
const SEARCHABLE: &[(Section, &[SettingSpec])] = &[
    (Section::Sessions, sessions::SETTINGS),
    (Section::Agents, agents::SETTINGS),
    (Section::Naming, naming::SETTINGS),
    (Section::Projects, projects::SETTINGS),
    (Section::Appearance, appearance::SETTINGS),
    (Section::Alerts, alerts::SETTINGS),
    (Section::Machines, machines::SETTINGS),
    (Section::Sync, sync::SETTINGS),
    (Section::Editor, editor::SETTINGS),
    (Section::Browser, browser::SETTINGS),
    (Section::Infrastructure, infrastructure::SETTINGS),
];

/// Every section in nav order, with its rows when it is on rows. What
/// [`search::search`] searches.
fn search_index() -> Vec<(Section, Option<&'static [SettingSpec]>)> {
    NAV.iter()
        .flat_map(|(_, sections)| sections.iter().copied())
        .map(|section| {
            let specs = SEARCHABLE
                .iter()
                .find(|(s, _)| *s == section)
                .map(|(_, specs)| *specs);
            (section, specs)
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    General,
    Projects,
    Infrastructure,
    Sessions,
    Agents,
    Naming,
    Editor,
    Browser,
    Appearance,
    Alerts,
    Sync,
    Machines,
    /// One project's settings on one page (DEV-1512, frame S6). In the nav
    /// only at project scope.
    ProjectScope,
}

impl Section {
    fn label(self) -> &'static str {
        match self {
            Section::ProjectScope => "This project",
            Section::General => "General",
            Section::Projects => "Projects",
            Section::Infrastructure => "Infrastructure",
            Section::Sessions => "Sessions",
            Section::Agents => "Agents",
            Section::Naming => "Naming",
            Section::Editor => "Editor",
            Section::Browser => "Browser",
            Section::Appearance => "Appearance",
            Section::Alerts => "Alerts",
            Section::Sync => "Sync",
            Section::Machines => "Machines",
        }
    }

    /// Extra terms this section answers to.
    ///
    /// Matching on the label alone made the search box near-useless: the
    /// labels are single abstract nouns, so you had to already know which
    /// section owned a setting in order to find it. These are the words people
    /// actually reach for — the control's own vocabulary ("traefik", "font
    /// size", "chrome") rather than the drawer it happens to live in.
    fn keywords(self) -> &'static [&'static str] {
        match self {
            Section::ProjectScope => &[],
            Section::General => &[
                "general",
                "update",
                "updates",
                "upgrade",
                "version",
                "release",
                "check for updates",
                "download",
            ],
            Section::Projects => &[
                "project",
                "repository",
                "repo",
                "orchestration",
                "precedence",
                "source",
                "per-project",
                "startup",
                "config",
                "remote",
                "base branch",
                "default branch",
            ],
            Section::Infrastructure => &[
                "infrastructure",
                "traefik",
                "proxy",
                "reverse proxy",
                "docker",
                "network",
                "tls",
                "certificate",
                "cert",
                "https",
                "dns",
                "route",
                "port",
            ],
            Section::Sessions => &[
                "session",
                "cleanup",
                "path",
                "git pull",
                "pull",
                "attention",
                "promote",
                "sleep",
                "awake",
                "power",
                "workspace",
                "clone",
                "archive",
                "retention",
                "trash",
                "days",
                "fade",
                "idle",
                "rest",
                "drawer",
                "park",
            ],
            Section::Agents => &[
                "agent",
                "claude",
                "opencode",
                "codex",
                "registry",
                "default agent",
                "command",
                "model",
                "cli",
            ],
            Section::Naming => &[
                "naming",
                "name",
                "branch",
                "branch name",
                "slug",
                "title",
                "auto-name",
                "model",
            ],
            Section::Editor => &[
                "editor",
                "external editor",
                "open in",
                "vscode",
                "zed",
                "command",
            ],
            Section::Browser => &["browser", "chrome", "integration", "tab"],
            Section::Appearance => &[
                "appearance",
                "theme",
                "font",
                "font size",
                "text size",
                "terminal",
                "colour",
                "color",
                "dark",
                "light",
                "sidebar",
                "machines on top",
                "active",
                "preview",
            ],
            Section::Alerts => &[
                "alert",
                "alerts",
                "sound",
                "sounds",
                "notification",
                "notifications",
                "attention",
                "waiting",
                "reply",
                "hero",
                "glass",
            ],
            Section::Sync => &[
                "sync",
                "store",
                "remote",
                "connection",
                "backup",
                "restore",
                "share",
                "device",
            ],
            Section::Machines => &[
                "machine",
                "machines",
                "computer name",
                "relay",
                "iroh",
                "peer",
                "pair",
                "identity",
                "multi-machine",
                "network",
                "remote",
                "qr",
                "code",
                "approve",
                "trusted",
                "control",
                "revoke",
            ],
        }
    }

    /// Whether this section should stay visible for `query` (already
    /// lowercased and trimmed). An empty query matches everything.
    fn matches(self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        self.label().to_lowercase().contains(query)
            || self.keywords().iter().any(|kw| kw.contains(query))
    }
}

pub struct SettingsWindowState {
    app: WeakEntity<AppState>,
    selected: Section,
    /// Global settings search box. While it holds a query the pane shows the
    /// matching settings (DEV-1513).
    settings_search_input: Entity<TextInput>,
    /// The result ↑ and ↓ have moved to, as an index into the results.
    search_cursor: usize,
    /// Scroll state of the results, so the cursor's row stays in view.
    results_scroll: ScrollHandle,
    /// The pane last opened from a result, with the row to highlight and the
    /// pane's scroll state. Dropped when another pane is chosen.
    focus: Option<(Section, PaneFocus)>,
    /// Bumped on each open, so an older highlight's timer leaves a newer
    /// highlight alone.
    focus_generation: u64,
    /// Scroll the focused row into view on the next frame.
    scroll_to_focus: bool,
    /// Sessions section (cleanup paths + creation toggles).
    sessions: SessionsSection,
    /// Editor section (external-editor command).
    editor: EditorSection,
    /// Browser section (Chrome integration toggle).
    browser: BrowserSection,
    /// Agents section (coding-agent registry).
    agents: AgentsSection,
    /// Appearance section (font size, sidebar choices, theme).
    appearance: AppearanceSection,
    /// Alerts section (sounds and notifications).
    alerts: AlertsSection,
    /// Naming section (branch-naming mode + model overrides).
    naming: NamingSection,
    /// Infrastructure section (base-infra toggle).
    infrastructure: InfraSection,
    /// Projects section (per-project orchestration).
    projects: ProjectsSection,
    /// Allele-wide remote and base branch, shown in the Projects pane.
    repo_defaults: repo_defaults::RepoDefaultsSection,
    /// Sync section (session-sync store config + connection test).
    sync: SyncSection,
    /// Machines section (machine name, machine id, relay URL).
    machines: MachinesSection,
    /// One project's own settings, at project scope.
    project_scope: project_scope::ProjectScopeSection,
    /// The scope shown, and everything known to show it (DEV-1512).
    scope: scope_ui::ScopeState,
    /// The title last given to the window, so it is set only on a change.
    title: String,
}

impl SettingsWindowState {
    /// Build the window state, deriving every section's initial values from the
    /// app's current `user_settings`. The main window remains the source of
    /// truth; this just mirrors it into per-section state.
    pub fn new(cx: &mut Context<Self>, app: WeakEntity<AppState>) -> Self {
        let scope = scope_ui::ScopeState::open(&app, cx);
        Self::build(cx, app, scope, None)
    }

    /// Every section built from `scope`'s values. `search` keeps an existing
    /// search box (and its subscription) when the panes are rebuilt.
    fn build(
        cx: &mut Context<Self>,
        app: WeakEntity<AppState>,
        scope: scope_ui::ScopeState,
        search: Option<Entity<TextInput>>,
    ) -> Self {
        let allele = app
            .upgrade()
            .map(|app| app.read(cx).user_settings.clone())
            .unwrap_or_default();
        // What the panes show and edit: this scope's values.
        let settings = scope.effective(&allele);
        let text = |key: &str| -> Option<String> {
            scope
                .value(key)
                .and_then(|v| v.as_str().map(str::to_string))
        };
        let (remote, base_branch) = (text("git_remote"), text("git_base_branch"));

        let settings_search_input = search.unwrap_or_else(|| {
            let input = cx.new(|cx| TextInput::new(cx, "", "Search settings"));
            cx.subscribe(
                &input,
                |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                    TextInputEvent::Changed => {
                        this.search_cursor = 0;
                        this.results_scroll.scroll_to_item(0);
                        cx.notify();
                    }
                    // ↩ (the input consumes Enter, so it arrives as Submitted).
                    TextInputEvent::Submitted => this.open_cursor(false, cx),
                },
            )
            .detach();
            input
        });

        let mut sessions = SessionsSection::new(cx, &settings);
        if scope.scope() != crate::workspace::resolve::Scope::Allele {
            // Cleanup paths add up: this scope edits its own, and the rest
            // are shown collapsed by where they come from.
            let items = scope.resolution.cleanup_paths();
            let here = scope.scope();
            let own = items
                .iter()
                .filter(|r| r.scope == here)
                .map(|r| r.value.clone())
                .collect();
            let mut inherited: Vec<(String, usize)> = Vec::new();
            for item in items.iter().filter(|r| r.scope < here) {
                let name = scope.name(item.scope);
                match inherited.iter_mut().find(|(n, _)| *n == name) {
                    Some((_, count)) => *count += 1,
                    None => inherited.push((name, 1)),
                }
            }
            sessions.set_cleanup_scope(own, inherited);
        }
        let project_scope = project_scope::ProjectScopeSection::new(cx, |key| scope.value(key));

        let mut s = Self {
            app,
            selected: Section::Sessions,
            settings_search_input,
            search_cursor: 0,
            results_scroll: ScrollHandle::new(),
            focus: None,
            focus_generation: 0,
            scroll_to_focus: false,
            sessions,
            editor: EditorSection::new(
                cx,
                settings.external_editor_command.clone().unwrap_or_default(),
            ),
            browser: BrowserSection::new(settings.browser_integration_enabled),
            agents: AgentsSection::new(settings.agents.clone(), settings.default_agent.clone()),
            appearance: AppearanceSection::new(&settings),
            alerts: AlertsSection::new(crate::settings::AlertSettings::from_settings(&settings)),
            naming: NamingSection::new(cx, settings.naming.clone()),
            infrastructure: InfraSection::new(settings.base_infra_enabled),
            projects: ProjectsSection::new(cx),
            repo_defaults: repo_defaults::RepoDefaultsSection::new(
                cx,
                remote.as_deref(),
                base_branch.as_deref(),
            ),
            sync: SyncSection::new(cx, &settings.sync),
            machines: MachinesSection::new(cx, &settings.remote),
            project_scope,
            scope,
            title: String::new(),
        };
        s.agents.sync_inputs(cx);
        s
    }

    /// Rebuild every section from the app's `user_settings`, keeping the
    /// selected section and the search text. Called when `settings.json` was
    /// reloaded after an outside edit (DEV-1278), so the window neither shows
    /// nor, on its next edit, pushes back the values from before it.
    pub(crate) fn reload_from_app(&mut self, cx: &mut Context<Self>) {
        self.scope.reload(&self.app, cx);
        self.rebuild_sections(cx);
    }

    /// Rebuild every section from the scope's current values, keeping the
    /// selected section, the search, the scope and what is expanded.
    pub(crate) fn rebuild_sections(&mut self, cx: &mut Context<Self>) {
        let scope = std::mem::take(&mut self.scope);
        let search = self.settings_search_input.clone();
        let next = Self::build(cx, self.app.clone(), scope, Some(search));
        let old = std::mem::replace(self, next);
        self.selected = old.selected;
        self.search_cursor = old.search_cursor;
        self.results_scroll = old.results_scroll;
        self.focus = old.focus;
        self.focus_generation = old.focus_generation;
        self.title = old.title;
        // The rebuilt Machines section has not loaded its identity yet.
        if self.selected == Section::Machines {
            let app = self.app.clone();
            self.machines.load(&app, cx);
        }
        // Nor has the project's resolved remote and base branch.
        self.refresh_project_prefs(cx);
        // A project that has gone falls back to Allele; its page goes too.
        if self.selected == Section::ProjectScope
            && self.scope.scope() != crate::workspace::resolve::Scope::Project
        {
            self.selected = Section::Projects;
        }
        cx.notify();
    }
}

impl SettingsWindowState {
    /// The search query, normalised. Empty when nothing is typed.
    fn query(&self, cx: &App) -> String {
        search::normalise(self.settings_search_input.read(cx).text())
    }

    /// The results for what is typed, or `None` when nothing is.
    fn results(&self, cx: &App) -> Option<(String, Results)> {
        let query = self.query(cx);
        if query.is_empty() {
            return None;
        }
        let results = search::search(&query, &search_index());
        Some((query, self.scoped_results(results)))
    }

    /// Below Allele, the results this scope can set come first, under its
    /// name, and the Allele-only ones after them under Allele, where ⌘↩
    /// opens them (DEV-1512).
    fn scoped_results(&self, results: Results) -> Results {
        use crate::workspace::resolve::Scope;
        let here = self.scope.scope();
        if here == Scope::Allele {
            return results;
        }
        let names = [Scope::Allele, Scope::Workspace, Scope::Project, Scope::Repo]
            .map(|s| self.scope.name(s));
        let name = |s: Scope| names[s as usize].clone();
        let (mut mine, mut allele) = (Vec::new(), Vec::new());
        for hit in results.flat() {
            let section = hit.section();
            let key = match hit {
                Hit::Setting { spec, .. } => spec.key,
                Hit::Pane { .. } => None,
            };
            let only_pane = scope_ui::allele_only_pane(section);
            let locked = matches!(hit, Hit::Pane { .. }) && only_pane
                || scope::row_state(
                    &self.scope.resolution,
                    here,
                    self.scope.target.is_legacy_project(),
                    key,
                    only_pane,
                    &name,
                )
                .is_some_and(|s| matches!(s, scope::RowState::Locked(scope::Lock::AlleleOnly)));
            if locked {
                allele.push(hit);
            } else {
                mine.push(hit);
            }
        }
        let groups = [(here, mine), (Scope::Allele, allele)]
            .into_iter()
            .filter(|(_, hits)| !hits.is_empty())
            .map(|(scope, hits)| search::ScopeGroup { scope, hits })
            .collect();
        Results { groups }
    }

    /// Show `section`, as a click in the nav does.
    fn select(&mut self, section: Section, cx: &mut Context<Self>) {
        if self.selected != section {
            self.focus = None;
        }
        self.selected = section;
        if section == Section::Machines {
            let app = self.app.clone();
            self.machines.load(&app, cx);
        }
        cx.notify();
    }

    /// Empty the search box, which brings back the pane that was showing.
    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.settings_search_input
            .update(cx, |input, cx| input.set_text_silent("", cx));
        self.search_cursor = 0;
        cx.notify();
    }

    /// Move the result cursor by `delta`.
    fn move_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some((_, results)) = self.results(cx) else {
            return;
        };
        self.search_cursor = search::step_cursor(self.search_cursor, delta, results.len());
        // Child 0 of the results list is the title; each result row is one
        // child after it, with a heading child before each scope's rows.
        if let Some(child) = result_child_index(&results, self.search_cursor) {
            self.results_scroll.scroll_to_item(child);
        }
        cx.notify();
    }

    /// Open the result under the cursor: ↩, or ⌘↩ with `at_scope`.
    fn open_cursor(&mut self, at_scope: bool, cx: &mut Context<Self>) {
        let Some((_, results)) = self.results(cx) else {
            return;
        };
        let cursor = self.search_cursor.min(results.len().saturating_sub(1));
        let hit = results.flat().nth(cursor);
        let scope = results.scope_at(cursor);
        if let Some(hit) = hit {
            if at_scope {
                if let Some(scope) = scope {
                    self.show_scope(scope, cx);
                }
            }
            self.open_hit(hit, cx);
        }
    }

    /// Switch the window's scope control to `scope`, for ⌘↩ on a result.
    /// A result is grouped under the scope being shown, or under Allele when
    /// only Allele can set it.
    fn show_scope(&mut self, scope: search::Scope, cx: &mut Context<Self>) {
        if scope == search::Scope::Allele {
            self.set_target(scope::Target::Allele, cx);
        }
    }

    /// Show `hit`'s pane with its row highlighted and scrolled into view, and
    /// clear the search.
    fn open_hit(&mut self, hit: Hit, cx: &mut Context<Self>) {
        self.clear_search(cx);
        self.select(hit.section(), cx);
        self.focus = hit.row_id().map(|row| (hit.section(), PaneFocus::new(row)));
        self.scroll_to_focus = self.focus.is_some();
        self.focus_generation += 1;
        let generation = self.focus_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HIGHLIGHT_FOR).await;
            this.update(cx, |this, cx| {
                if this.focus_generation == generation {
                    if let Some((_, focus)) = this.focus.as_mut() {
                        focus.row = None;
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// One row of a pane on rows, built by that pane, so a result's control
    /// is the pane's own and edits it in place. `None` for a pane not on rows
    /// or an id it does not own.
    fn setting_row(
        &self,
        section: Section,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Option<SettingRow> {
        match section {
            Section::Sessions => self.sessions.setting(id, cx),
            Section::Appearance => self.appearance.setting(id, cx),
            Section::Alerts => self.alerts.setting(id, cx),
            Section::Projects => self.repo_defaults.setting(id, cx),
            Section::Machines => self.machines.setting(id, cx),
            Section::Agents => self.agents.setting(id, cx),
            Section::Naming => self.naming.setting(id, &self.app, cx),
            Section::Editor => self.editor.setting(id, cx),
            Section::Browser => self.browser.setting(id, cx),
            Section::Infrastructure => self.infrastructure.setting(id, &self.app, cx),
            Section::Sync => self.sync.setting(id, cx),
            Section::ProjectScope => self.project_scope.setting(id, cx),
            Section::General => None,
        }
    }
}

/// The results list's child index for the result at `cursor`: the title is
/// child 0, and each scope adds a heading before its rows.
fn result_child_index(results: &Results, cursor: usize) -> Option<usize> {
    let mut child = 1;
    let mut seen = 0;
    for group in &results.groups {
        child += 1;
        if cursor < seen + group.hits.len() {
            return Some(child + (cursor - seen));
        }
        child += group.hits.len();
        seen += group.hits.len();
    }
    None
}

impl Render for SettingsWindowState {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.scroll_to_focus) {
            if let Some((_, focus)) = &self.focus {
                // Lands on the next frame, once this one has laid the row out.
                focus.anchor.scroll_to(window, cx);
            }
        }
        let title = self.title();
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
        let results = self.results(cx);
        let view = self.scope.view(cx.entity().downgrade());
        div()
            .flex()
            .flex_row()
            .size_full()
            .bg(theme().bg_base)
            .text_color(theme().text_primary)
            .child(render_sidebar(self, results.as_ref(), cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .child(scope_ui::render_scope_bar(self, cx))
                    .child(row::with_scope(view, || render_pane(self, results, cx))),
            )
    }
}

fn render_sidebar(
    this: &mut SettingsWindowState,
    results: Option<&(String, Results)>,
    cx: &mut Context<SettingsWindowState>,
) -> impl IntoElement {
    let selected = this.selected;
    let results = results.map(|(_, r)| r);

    let mut list = div()
        .id("settings-nav")
        .flex()
        .flex_col()
        .overflow_y_scroll()
        // Without this the 180pt width is only a *preferred* width: a pane with
        // high min-content width (Infrastructure's unwrapped filesystem paths)
        // wins the negotiation and squashes the list and its search box.
        .flex_shrink_0()
        .w(px(180.0))
        .h_full()
        .py(px(12.0))
        .border_r_1()
        .border_color(theme().border_subtle)
        .bg(theme().bg_surface)
        .child(
            div()
                .mx(px(10.0))
                .mb(px(8.0))
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(theme().border_default)
                .bg(theme().bg_sunken)
                // The input lays out at its own natural width; clip it to the
                // list rather than letting it paint over the pane.
                .min_w(px(0.0))
                .overflow_hidden()
                // ↑ ↓ ⌘↩ esc. ↩ itself is the input's Submit, handled in the
                // subscription.
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    let keystroke = &event.keystroke;
                    match keystroke.key.as_str() {
                        "up" => this.move_cursor(-1, cx),
                        "down" => this.move_cursor(1, cx),
                        "escape" => this.clear_search(cx),
                        "enter" if keystroke.modifiers.platform => this.open_cursor(true, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }))
                .child(this.settings_search_input.clone()),
        );

    // At project scope its own page comes first (S6).
    let lower = this.scope.scope() != crate::workspace::resolve::Scope::Allele;
    if this.scope.scope() == crate::workspace::resolve::Scope::Project && results.is_none() {
        list = list.child(nav_heading("This project", None));
        let badge = scope_ui::set_here_badge(this.scope.set_here(Section::ProjectScope));
        list = list.child(nav_row(
            Section::ProjectScope,
            this.scope.name(crate::workspace::resolve::Scope::Project),
            selected == Section::ProjectScope,
            false,
            badge,
            cx,
        ));
    }

    // While searching, every section stays listed so the layout holds still
    // as you type; sections without hits are dimmed and show no count (S7).
    for (heading, sections) in NAV {
        let hits_in_group: usize = results
            .map(|r| sections.iter().map(|s| r.count_in(*s)).sum())
            .unwrap_or(0);
        if let Some(heading) = heading {
            let note = if results.is_some() && hits_in_group == 0 {
                Some("no matches")
            } else if results.is_none() && lower && scope_ui::group_is_allele_only(sections) {
                Some("set under Allele")
            } else {
                None
            };
            list = list.child(nav_heading(heading, note));
        }
        for section in sections.iter().copied() {
            let row = match results {
                None => {
                    // A waiting pairing request is news at any scope.
                    let waiting = section == Section::Machines && this.machines.waiting();
                    let badge = if lower && !waiting {
                        scope_ui::set_here_badge(this.scope.set_here(section))
                    } else {
                        nav_badge(this, section)
                    };
                    // Below Allele, a pane only Allele can set is dimmed,
                    // not hidden, so nothing silently disappears (S5).
                    let dimmed = lower && scope_ui::allele_only_pane(section);
                    nav_row(
                        section,
                        section.label(),
                        section == selected,
                        dimmed,
                        badge,
                        cx,
                    )
                }
                Some(results) => {
                    let count = results.count_in(section);
                    let badge = (count > 0).then(|| count_badge(count));
                    nav_row(section, section.label(), false, count == 0, badge, cx)
                }
            };
            list = list.child(row);
        }
    }

    list
}

/// A nav group's heading, with a quiet note on its right.
fn nav_heading(heading: &str, note: Option<&'static str>) -> Div {
    div()
        .flex()
        .flex_row()
        .justify_between()
        .px(px(14.0))
        .pt(px(10.0))
        .pb(px(3.0))
        .text_size(px(10.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme().text_faint)
        .child(heading.to_uppercase())
        .children(note.map(|note| {
            div()
                .text_size(px(10.0))
                .font_weight(FontWeight::NORMAL)
                .text_color(theme().text_ghost)
                .child(note)
        }))
}

/// The number of results in a section, beside it in the nav while searching.
fn count_badge(count: usize) -> AnyElement {
    div()
        .px(px(6.0))
        .rounded_full()
        .bg(theme().bg_raised)
        .text_size(px(10.0))
        .text_color(theme().text_secondary)
        .child(count.to_string())
        .into_any_element()
}

/// The nav, grouped by what the settings are about (frame S1). General, the
/// app's version and updates, sits above the groups.
const NAV: &[(Option<&str>, &[Section])] = &[
    (None, &[Section::General]),
    (
        Some("Sessions"),
        &[Section::Sessions, Section::Agents, Section::Naming],
    ),
    (Some("Projects"), &[Section::Projects]),
    (
        Some("This Mac"),
        &[
            Section::Appearance,
            Section::Alerts,
            Section::Machines,
            Section::Sync,
        ],
    ),
    (
        Some("Integrations"),
        &[Section::Editor, Section::Browser, Section::Infrastructure],
    ),
];

/// What a nav row shows on its right: how many of the pane's values differ
/// from Allele's defaults, or that the pane is new.
fn nav_badge(this: &SettingsWindowState, section: Section) -> Option<AnyElement> {
    let changed = match section {
        Section::Sessions => this.sessions.changed_count(),
        Section::Appearance => this.appearance.changed_count(),
        Section::Alerts => this.alerts.changed_count(),
        _ => 0,
    };
    if section == Section::Machines && this.machines.waiting() {
        return Some(
            div()
                .px(px(6.0))
                .rounded_full()
                .bg(crate::theme::with_alpha(theme().accent, 0.18))
                .text_size(px(10.0))
                .text_color(theme().accent)
                .child("1 waiting")
                .into_any_element(),
        );
    }
    if changed > 0 {
        return Some(
            div()
                .px(px(6.0))
                .rounded_full()
                .bg(crate::theme::with_alpha(theme().accent, 0.18))
                .text_size(px(10.0))
                .text_color(theme().accent)
                .child(format!("{changed} changed"))
                .into_any_element(),
        );
    }
    (section == Section::Alerts).then(|| row::tag("new").into_any_element())
}

fn nav_row(
    section: Section,
    label: impl Into<SharedString>,
    is_selected: bool,
    dimmed: bool,
    badge: Option<AnyElement>,
    cx: &mut Context<SettingsWindowState>,
) -> impl IntoElement {
    let id: SharedString = format!("settings-section-{}", section.label()).into();
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(14.0))
        .py(px(5.0))
        .text_size(px(12.0))
        .cursor_pointer()
        .text_color(if is_selected {
            theme().text_primary
        } else if dimmed {
            theme().text_dim
        } else {
            theme().text_secondary
        })
        .bg(if is_selected {
            theme().bg_raised
        } else {
            theme().bg_surface
        })
        .hover(|s| s.bg(theme().bg_raised))
        .child(label.into())
        .children(badge)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| {
                // Choosing a pane while searching shows that pane.
                this.clear_search(cx);
                this.select(section, cx);
            }),
        )
}

/// The file a pane's values are saved in, with Reveal, for the pane header.
fn settings_file_link(cx: &mut Context<SettingsWindowState>) -> Option<AnyElement> {
    // At a workspace or project scope, the workspace's own file.
    let path = match row::scope_file().flatten() {
        Some(file) => file,
        None => crate::settings::Settings::path()?,
    };
    Some(file_link(path, cx))
}

/// `path`, shortened under home, with Reveal.
fn file_link(path: std::path::PathBuf, cx: &mut Context<SettingsWindowState>) -> AnyElement {
    let shown = match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .flex_shrink_0()
        .child(
            div()
                .text_size(px(10.0))
                .font_family(crate::theme::FONT_MONO)
                .text_color(theme().text_faint)
                .child(shown),
        )
        .child(
            div()
                .id("reveal-settings-file")
                .cursor_pointer()
                .text_size(px(11.0))
                .text_color(theme().accent)
                .hover(|s| s.text_color(theme().lavender))
                .child("Reveal")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(app) = this.app.upgrade() {
                            let shell = app.read(cx).platform.clone_arcs().shell;
                            shell.reveal_in_files(&path);
                        }
                    }),
                ),
        )
        .into_any_element()
}

/// Save `action` at the scope being shown: queued on the app at Allele
/// scope, written to the workspace or project below it (DEV-1512). Deferred
/// to the end of this update, since the window's own state is borrowed by
/// the pane that called it.
fn push(
    action: crate::SettingsAction,
    _app: &WeakEntity<AppState>,
    cx: &mut Context<SettingsWindowState>,
) {
    let this = cx.entity().downgrade();
    cx.defer(move |cx| {
        this.update(cx, |this, cx| this.route(action, cx)).ok();
    });
    cx.notify();
}

fn render_pane(
    this: &mut SettingsWindowState,
    results: Option<(String, Results)>,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    let content = match results {
        Some((query, results)) => render_results(this, &query, &results, cx),
        None => {
            let focus = this
                .focus
                .as_ref()
                .filter(|(section, _)| *section == this.selected)
                .map(|(_, focus)| focus.clone());
            row::with_focus(focus.as_ref(), || render_section_pane(this, cx))
        }
    };
    // One clipping boundary for every section. `flex_shrink_0` on the list
    // protects it from being squashed but relocates the pressure here, and
    // several sections carry min-content vectors of their own (Projects' fixed
    // detail column, Infrastructure's paths). Containing it once is what stops
    // this class of bug recurring each time a section gains a long string.
    // A flex column under the scope bar, so the pane's own `flex_1` takes
    // what is left of the height rather than the window's.
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .child(content)
        .into_any_element()
}

/// What the pane shows while the search box holds `query` (frame S7): the
/// matching settings as their real rows, grouped by scope, with the keys
/// that move between and open them.
fn render_results(
    this: &mut SettingsWindowState,
    query: &str,
    results: &Results,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    let (settings, panes) = results.counts();
    let cursor = this.search_cursor.min(results.len().saturating_sub(1));

    // Flat children, so the scroll handle can bring the cursor's row into
    // view by index; see `result_child_index`.
    let mut list = div()
        .id("search-results")
        .track_scroll(&this.results_scroll)
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .overflow_x_hidden()
        .overflow_y_scroll()
        .p(px(20.0))
        .child(
            div()
                .pb(px(14.0))
                .child(widgets::section_title(results_title(
                    settings, panes, query,
                ))),
        );

    if results.is_empty() {
        list = list.child(
            div()
                .text_size(px(TEXT_SM))
                .text_color(theme().text_muted)
                .child(
                    "Search looks at each setting's name, what it does, its \
                     settings.json key, and the words its pane answers to.",
                ),
        );
    }

    let mut index = 0;
    for group in &results.groups {
        let file = if group.scope == search::Scope::Allele {
            crate::settings::Settings::path().map(|p| file_link(p, cx))
        } else {
            settings_file_link(cx)
        };
        list = list.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .pb(px(6.0))
                .child(
                    div()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme().text_faint)
                        .child(format!(
                            "{} \u{b7} {}",
                            this.scope.name(group.scope).to_uppercase(),
                            group.hits.len()
                        )),
                )
                .children(file),
        );
        let last = group.hits.len().saturating_sub(1);
        for (i, hit) in group.hits.iter().copied().enumerate() {
            let only = scope_ui::allele_only_pane(hit.section());
            let row = row::with_pane_allele_only(only, || {
                result_row(this, hit, query, index == cursor, cx)
            });
            list = list.child(card_piece(row, i == 0, i == last));
            index += 1;
        }
    }

    div()
        .size_full()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .child(list)
        .child(search_hints())
        .into_any_element()
}

/// "4 settings match “trash”".
fn results_title(settings: usize, panes: usize, query: &str) -> String {
    let plural = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    let what = match (settings, panes) {
        (0, 0) => return format!("No settings match \u{201c}{query}\u{201d}"),
        (s, 0) => plural(s, "setting", "settings"),
        (0, p) => plural(p, "pane", "panes"),
        (s, p) => format!(
            "{} and {}",
            plural(s, "setting", "settings"),
            plural(p, "pane", "panes")
        ),
    };
    let verb = if settings + panes == 1 {
        "matches"
    } else {
        "match"
    };
    format!("{what} {verb} \u{201c}{query}\u{201d}")
}

/// One result: the setting's real row with where it lives above it, or, for
/// a pane not on rows yet, a row that opens the pane.
fn result_row(
    this: &mut SettingsWindowState,
    hit: Hit,
    query: &str,
    selected: bool,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    let section = hit.section();
    let crumb_text = match hit {
        Hit::Setting { spec, .. } => format!("{} \u{203a} {}", section.label(), spec.group),
        Hit::Pane { .. } => "Pane".to_string(),
    };
    let crumb = div()
        .id(SharedString::from(format!(
            "search-crumb-{}",
            hit.row_id().unwrap_or(section.label())
        )))
        .cursor_pointer()
        .text_size(px(10.0))
        .text_color(theme().text_faint)
        .hover(|s| s.text_color(theme().accent))
        .child(crumb_text)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_hit(hit, cx);
            }),
        );
    let row = match hit {
        Hit::Setting { spec, .. } => this.setting_row(section, spec.id, cx),
        Hit::Pane { .. } => None,
    };
    let row = row.unwrap_or_else(|| {
        SettingRow::new(
            SharedString::from(format!("search-pane-{}", section.label())),
            section.label(),
        )
        .help(format!(
            "\u{201c}{query}\u{201d} is somewhere in this pane."
        ))
        .control(row::button(
            SharedString::from(format!("search-open-{}", section.label())),
            "Open",
            cx.listener(move |this, _, _, cx| this.open_hit(hit, cx)),
        ))
    });
    row.breadcrumb(crumb)
        .matching(query)
        .selected(selected)
        .into_any_element()
}

/// A result row drawn as part of its scope's card: the card's top edge on
/// the first row, a divider between rows, the bottom edge on the last.
fn card_piece(row: AnyElement, first: bool, last: bool) -> Div {
    let edge = crate::theme::with_alpha(theme().border_subtle, 0.6);
    let radius = px(crate::theme::RADIUS_LG);
    let mut piece = div()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .bg(crate::theme::with_alpha(theme().bg_raised, 0.4))
        .border_l_1()
        .border_r_1()
        .border_t_1()
        .border_color(edge);
    if first {
        piece = piece.rounded_t(radius);
    }
    if last {
        piece = piece.border_b_1().rounded_b(radius).mb(px(16.0));
    }
    piece.child(row)
}

/// The keys the results answer to, along the bottom.
fn search_hints() -> Div {
    let hint = |keys: &'static str, what: &'static str| {
        div()
            .flex()
            .flex_row()
            .gap(px(6.0))
            .child(div().text_color(theme().text_muted).child(keys))
            .child(what)
    };
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap(px(18.0))
        .px(px(20.0))
        .py(px(8.0))
        .border_t_1()
        .border_color(theme().border_subtle)
        .text_size(px(TEXT_XS))
        .text_color(theme().text_faint)
        .child(hint("\u{2191} \u{2193}", "move between results"))
        .child(hint("\u{21a9}", "open in its pane"))
        .child(hint("\u{2318}\u{21a9}", "open at its scope"))
        .child(hint("esc", "clear search"))
}

fn render_section_pane(
    this: &mut SettingsWindowState,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    let section = this.selected;
    row::with_pane_allele_only(scope_ui::allele_only_pane(section), || {
        render_section(this, cx)
    })
}

fn render_section(
    this: &mut SettingsWindowState,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    match this.selected {
        Section::General => render_general(this, cx).into_any_element(),
        Section::ProjectScope => project_scope::render(this, cx),
        Section::Projects => this
            .projects
            .render(&this.scope, &this.repo_defaults, cx)
            .into_any_element(),
        Section::Infrastructure => this.infrastructure.render(&this.app, cx).into_any_element(),
        Section::Sessions => this.sessions.render(cx).into_any_element(),
        Section::Agents => this.agents.render(cx).into_any_element(),
        Section::Naming => this.naming.render(&this.app, cx).into_any_element(),
        Section::Editor => this.editor.render(cx).into_any_element(),
        Section::Browser => this.browser.render(cx).into_any_element(),
        Section::Appearance => this.appearance.render(cx).into_any_element(),
        Section::Alerts => this.alerts.render(cx).into_any_element(),
        Section::Sync => this.sync.render(cx).into_any_element(),
        Section::Machines => this.machines.render(cx).into_any_element(),
    }
}

/// Settings → General: the app's version and updates (DEV-1494). The card
/// reads the updater's state from the app on every render; the updater
/// redraws this window when that state changes.
fn render_general(
    this: &mut SettingsWindowState,
    cx: &mut Context<SettingsWindowState>,
) -> impl IntoElement {
    div()
        .id("general-pane")
        // Fill and scroll as the other panes do (DEV-399).
        .h_full()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.0))
        .overflow_x_hidden()
        .overflow_y_scroll()
        .p(px(20.0))
        .gap(px(12.0))
        .child(widgets::section_title("General"))
        .child(crate::update::ui::render_settings(&this.app, cx))
}

impl SettingsWindowState {
    /// Show the Machines section scrolled to the pairing controls, where a
    /// waiting request's Approve prompt is (DEV-1188).
    pub fn show_pairing(&mut self, cx: &mut Context<Self>) {
        // Clear any search, which would otherwise cover the pane.
        self.clear_search(cx);
        self.select(Section::Machines, cx);
        self.machines.scroll_to_pairing();
        cx.notify();
    }
}

/// Open the Settings window, or focus the existing one if it's already
/// visible. Returns the window handle so the caller can track it on
/// `AppState`.
pub fn open_settings_window(
    cx: &mut App,
    app: WeakEntity<AppState>,
) -> anyhow::Result<WindowHandle<SettingsWindowState>> {
    // Sized so the widest sections (Projects' two-column layout, Infrastructure's
    // filesystem paths) are readable on open. At the old 640x440 every session
    // started with a manual resize.
    let window_size = size(px(940.0), px(660.0));
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Allele Settings".into()),
            ..Default::default()
        }),
        // Floor raised in step with the section list's fixed 180pt width, so a
        // fully-shrunk window still leaves a usable pane beside it.
        window_min_size: Some(size(px(680.0), px(420.0))),
        window_bounds: Some(WindowBounds::centered(window_size, cx)),
        ..Default::default()
    };

    cx.open_window(options, move |window, cx| {
        let app_for_close = app.clone();
        window.on_window_should_close(cx, move |_window, cx| {
            if let Some(strong) = app_for_close.upgrade() {
                strong.update(cx, |state: &mut AppState, _cx| {
                    state.settings_window = None;
                });
            }
            true
        });
        cx.new(move |cx| {
            AlertsSection::watch_permission(window, cx);
            SettingsWindowState::new(cx, app)
        })
    })
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in `gpui::test`, which shadows `#[test]`.
    use super::{
        result_child_index, results_title, search, search_index, Section, NAV, SEARCHABLE,
    };

    const ALL: [Section; 12] = [
        Section::General,
        Section::Projects,
        Section::Infrastructure,
        Section::Sessions,
        Section::Agents,
        Section::Naming,
        Section::Editor,
        Section::Browser,
        Section::Appearance,
        Section::Alerts,
        Section::Sync,
        Section::Machines,
    ];

    #[test]
    fn every_section_is_in_the_nav_once() {
        for section in ALL {
            let count = NAV
                .iter()
                .flat_map(|(_, sections)| sections.iter())
                .filter(|s| **s == section)
                .count();
            assert_eq!(count, 1, "{} is listed {count} times", section.label());
        }
    }

    #[test]
    fn alerts_sits_under_this_mac() {
        let this_mac = NAV
            .iter()
            .find(|(heading, _)| *heading == Some("This Mac"))
            .map(|(_, sections)| *sections)
            .unwrap_or_default();
        assert!(this_mac.contains(&Section::Alerts));
    }

    #[test]
    fn the_results_title_counts_what_matched() {
        assert_eq!(
            results_title(4, 0, "trash"),
            "4 settings match \u{201c}trash\u{201d}"
        );
        assert_eq!(
            results_title(1, 0, "font"),
            "1 setting matches \u{201c}font\u{201d}"
        );
        assert_eq!(
            results_title(0, 1, "traefik"),
            "1 pane matches \u{201c}traefik\u{201d}"
        );
        assert_eq!(
            results_title(2, 1, "remote"),
            "2 settings and 1 pane match \u{201c}remote\u{201d}"
        );
        assert_eq!(
            results_title(0, 0, "zzz"),
            "No settings match \u{201c}zzz\u{201d}"
        );
    }

    #[test]
    fn the_cursor_maps_to_its_row_in_the_results_list() {
        let results = search::search("trash", &search_index());
        // Title, Allele heading, then the rows.
        assert_eq!(result_child_index(&results, 0), Some(2));
        assert_eq!(result_child_index(&results, 1), Some(3));
        assert_eq!(result_child_index(&results, 2), None);
    }

    #[test]
    fn every_searchable_pane_is_in_the_nav() {
        for (section, _) in SEARCHABLE {
            assert!(search_index()
                .iter()
                .any(|(s, specs)| s == section && specs.is_some()));
        }
    }

    #[test]
    fn alerts_answers_to_sound_and_notification() {
        assert!(Section::Alerts.matches("sound"));
        assert!(Section::Alerts.matches("notification"));
    }

    /// The setting is "Cleanup paths" everywhere (DEV-1511).
    #[test]
    fn no_pane_says_strip_on_trash() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/settings_window");
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
            // Spelled in two parts so this test does not find itself.
            let old_name = format!("{} on trash", "strip");
            assert!(
                !text.contains(&old_name),
                "{} names the old setting",
                path.display()
            );
        }
    }
}

/// The search driven through a real window: typed text, keys, clicks, and
/// the app state a result's control writes to (DEV-1513).
#[cfg(test)]
mod search_window_tests {
    use gpui::{Entity, Focusable as _, KeyBinding, Modifiers, TestAppContext, VisualTestContext};

    use super::{Section, SettingsWindowState};
    use crate::app_state::fixture::Fixture;
    use crate::text_input;

    fn open(
        cx: &mut TestAppContext,
    ) -> (Fixture, Entity<SettingsWindowState>, &mut VisualTestContext) {
        let fixture = Fixture::new(cx);
        let app = fixture.update(cx, |_, _, cx| cx.entity().downgrade());
        cx.update(|cx| {
            // The two of the app's text-input bindings these tests press.
            cx.bind_keys([
                KeyBinding::new("enter", text_input::Submit, Some(text_input::KEY_CONTEXT)),
                KeyBinding::new(
                    "backspace",
                    text_input::Backspace,
                    Some(text_input::KEY_CONTEXT),
                ),
            ])
        });
        let (view, vcx) = cx.add_window_view(|_, cx| SettingsWindowState::new(cx, app));
        vcx.update(|window, cx| {
            let input = view.read(cx).settings_search_input.clone();
            input.read(cx).focus_handle(cx).focus(window, cx);
        });
        vcx.run_until_parked();
        (fixture, view, vcx)
    }

    fn query(view: &Entity<SettingsWindowState>, vcx: &mut VisualTestContext) -> String {
        vcx.update(|_, cx| view.read(cx).query(cx))
    }

    fn result_ids(
        view: &Entity<SettingsWindowState>,
        vcx: &mut VisualTestContext,
    ) -> Vec<&'static str> {
        vcx.update(|_, cx| {
            view.read(cx)
                .results(cx)
                .map(|(_, r)| r.flat().filter_map(|h| h.row_id()).collect())
                .unwrap_or_default()
        })
    }

    #[gpui::test]
    fn typing_trash_lists_both_rows_that_mention_it(cx: &mut TestAppContext) {
        let (_fixture, view, vcx) = open(cx);
        vcx.simulate_input("trash");
        let ids = result_ids(&view, vcx);
        assert!(ids.contains(&"cleanup-paths"), "{ids:?}");
        assert!(ids.contains(&"archive-retention"), "{ids:?}");
        // The results are drawn as the panes' own rows.
        assert!(vcx.debug_bounds("archive-retention-plus").is_some());
    }

    #[gpui::test]
    fn a_results_control_changes_the_setting_in_place(cx: &mut TestAppContext) {
        let (fixture, view, vcx) = open(cx);
        let before = fixture.update(vcx, |s, _, _| s.user_settings.promote_attention_sessions);
        vcx.simulate_input("promote_attention");
        assert_eq!(result_ids(&view, vcx), ["promote-attention"]);

        let switch = vcx
            .debug_bounds("promote-attention")
            .expect("the result row's switch is drawn");
        vcx.simulate_click(switch.center(), Modifiers::none());
        vcx.run_until_parked();

        // The click went through the pane's own handler...
        let shown = vcx.update(|_, cx| view.read(cx).sessions.promote_attention_sessions);
        assert_eq!(shown, !before);
        // ...to the app, and from there to settings.json (an in-memory fake).
        fixture.update(vcx, |state, window, cx| {
            if state.pending_action.is_some() {
                state.dispatch_pending_action(window, cx);
            }
        });
        fixture.checkpoint(vcx);
        assert_eq!(
            fixture.settings.snapshot().promote_attention_sessions,
            !before
        );
        // The results stay up for the next change.
        assert_eq!(query(&view, vcx), "promote_attention");
    }

    #[gpui::test]
    fn enter_opens_the_row_in_its_pane_highlighted(cx: &mut TestAppContext) {
        let (_fixture, view, vcx) = open(cx);
        vcx.update(|_, cx| view.update(cx, |this, cx| this.select(Section::Appearance, cx)));
        vcx.simulate_input("trash");
        let ids = result_ids(&view, vcx);
        let target = ids
            .iter()
            .position(|id| *id == "archive-retention")
            .unwrap();
        for _ in 0..target {
            vcx.simulate_keystrokes("down");
        }
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();

        vcx.update(|_, cx| {
            let this = view.read(cx);
            assert!(this.selected == Section::Sessions);
            assert_eq!(this.query(cx), "");
            let (section, focus) = this.focus.as_ref().expect("a row is highlighted");
            assert!(*section == Section::Sessions);
            assert_eq!(
                focus.row.as_ref().map(|r| r.to_string()).as_deref(),
                Some("archive-retention")
            );
        });
        // The pane is drawn with the row in it.
        assert!(vcx.debug_bounds("archive-retention-plus").is_some());
    }

    #[gpui::test]
    fn cmd_enter_opens_the_result_at_its_scope(cx: &mut TestAppContext) {
        let (_fixture, view, vcx) = open(cx);
        vcx.update(|_, cx| view.update(cx, |this, cx| this.select(Section::Alerts, cx)));
        vcx.simulate_input("font size");
        vcx.simulate_keystrokes("cmd-enter");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let this = view.read(cx);
            assert!(this.selected == Section::Appearance);
            let row = this.focus.as_ref().and_then(|(_, f)| f.row.as_ref());
            assert_eq!(row.map(|r| r.to_string()).as_deref(), Some("font-size"));
        });
    }

    #[gpui::test]
    fn escape_brings_back_the_pane_that_was_open(cx: &mut TestAppContext) {
        let (_fixture, view, vcx) = open(cx);
        vcx.update(|_, cx| view.update(cx, |this, cx| this.select(Section::Alerts, cx)));
        vcx.simulate_input("trash");
        assert!(!result_ids(&view, vcx).is_empty());
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert_eq!(query(&view, vcx), "");
        assert!(vcx.update(|_, cx| view.read(cx).selected) == Section::Alerts);
        assert!(vcx.debug_bounds("notifications-enabled").is_some());
    }

    #[gpui::test]
    fn deleting_the_query_brings_back_the_pane_that_was_open(cx: &mut TestAppContext) {
        let (_fixture, view, vcx) = open(cx);
        vcx.update(|_, cx| view.update(cx, |this, cx| this.select(Section::Appearance, cx)));
        vcx.simulate_input("trash");
        vcx.simulate_keystrokes("backspace backspace backspace backspace backspace");
        vcx.run_until_parked();
        assert_eq!(query(&view, vcx), "");
        assert!(vcx.update(|_, cx| view.read(cx).selected) == Section::Appearance);
        assert!(vcx.debug_bounds("font-size-plus").is_some());
    }

    #[gpui::test]
    fn up_and_down_move_the_cursor_within_the_results(cx: &mut TestAppContext) {
        let (_fixture, view, vcx) = open(cx);
        vcx.simulate_input("trash");
        let count = result_ids(&view, vcx).len();
        vcx.simulate_keystrokes("up down down down down down down");
        let cursor = vcx.update(|_, cx| view.read(cx).search_cursor);
        assert_eq!(cursor, count - 1);
        vcx.simulate_keystrokes("up");
        let cursor = vcx.update(|_, cx| view.read(cx).search_cursor);
        assert_eq!(cursor, count.saturating_sub(2));
    }
}
