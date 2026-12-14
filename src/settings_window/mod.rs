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
//! All text fields use the reusable `text_input::TextInput` component,
//! which gives proper cursor, drag-to-select, paste, IME, and arrow
//! navigation. The settings window subscribes to each input's
//! `Changed` / `Submitted` events to push state out.

use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::theme;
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
mod projects;
mod repo_defaults;
pub(crate) mod row;
mod sessions;
mod sync;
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
use sessions::SessionsSection;
use sync::SyncSection;

#[derive(Clone, Copy, PartialEq, Eq)]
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
}

impl Section {
    fn label(self) -> &'static str {
        match self {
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
    /// Global settings search box — filters the section list (DEV-25).
    settings_search_input: Entity<TextInput>,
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
}

impl SettingsWindowState {
    /// Build the window state, deriving every section's initial values from the
    /// app's current `user_settings`. The main window remains the source of
    /// truth; this just mirrors it into per-section state.
    pub fn new(cx: &mut Context<Self>, app: WeakEntity<AppState>) -> Self {
        let settings = app
            .upgrade()
            .map(|app| app.read(cx).user_settings.clone())
            .unwrap_or_default();

        let settings_search_input = cx.new(|cx| TextInput::new(cx, "", "Search settings"));
        cx.subscribe(&settings_search_input, |_, _, _: &TextInputEvent, cx| {
            cx.notify()
        })
        .detach();

        let mut s = Self {
            app,
            selected: Section::Sessions,
            settings_search_input,
            sessions: SessionsSection::new(cx, &settings),
            editor: EditorSection::new(
                cx,
                settings.external_editor_command.clone().unwrap_or_default(),
            ),
            browser: BrowserSection::new(settings.browser_integration_enabled),
            agents: AgentsSection::new(settings.agents.clone(), settings.default_agent.clone()),
            appearance: AppearanceSection::new(&settings),
            alerts: AlertsSection::new(crate::settings::AlertSettings::from_settings(&settings)),
            naming: NamingSection::new(
                cx,
                settings.naming.claude.model.clone().unwrap_or_default(),
                settings.naming.opencode.model.clone().unwrap_or_default(),
            ),
            infrastructure: InfraSection::new(settings.base_infra_enabled),
            projects: ProjectsSection::new(cx),
            repo_defaults: repo_defaults::RepoDefaultsSection::new(
                cx,
                settings.git_remote.as_deref(),
                settings.git_base_branch.as_deref(),
            ),
            sync: SyncSection::new(cx, &settings.sync),
            machines: MachinesSection::new(cx, &settings.remote),
        };
        s.agents.sync_inputs(cx);
        s
    }

    /// Rebuild every section from the app's `user_settings`, keeping the
    /// selected section and the search text. Called when `settings.json` was
    /// reloaded after an outside edit (DEV-1278), so the window neither shows
    /// nor, on its next edit, pushes back the values from before it.
    pub(crate) fn reload_from_app(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected;
        let search = self.settings_search_input.clone();
        *self = Self::new(cx, self.app.clone());
        self.selected = selected;
        self.settings_search_input = search;
        // The rebuilt Machines section has not loaded its identity yet.
        if selected == Section::Machines {
            let app = self.app.clone();
            self.machines.load(&app, cx);
        }
        cx.notify();
    }
}

impl Render for SettingsWindowState {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .size_full()
            .bg(theme().bg_base)
            .text_color(theme().text_primary)
            .child(render_sidebar(self, cx))
            .child(render_pane(self, cx))
    }
}

fn render_sidebar(
    this: &mut SettingsWindowState,
    cx: &mut Context<SettingsWindowState>,
) -> impl IntoElement {
    let selected = this.selected;
    let query = this
        .settings_search_input
        .read(cx)
        .text()
        .trim()
        .to_lowercase();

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
                .child(this.settings_search_input.clone()),
        );

    let mut any_match = false;
    for (heading, sections) in NAV {
        let shown: Vec<Section> = sections
            .iter()
            .copied()
            .filter(|s| s.matches(&query))
            .collect();
        if shown.is_empty() {
            continue;
        }
        any_match = true;
        if let Some(heading) = heading {
            list = list.child(
                div()
                    .px(px(14.0))
                    .pt(px(10.0))
                    .pb(px(3.0))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme().text_faint)
                    .child(heading.to_uppercase()),
            );
        }
        for section in shown {
            let badge = nav_badge(this, section);
            list = list.child(nav_row(section, section == selected, badge, cx));
        }
    }

    if !any_match {
        list = list.child(
            div()
                .px(px(14.0))
                .py(px(6.0))
                .text_size(px(11.0))
                .text_color(theme().text_faint)
                .child("No matching settings"),
        );
    }

    list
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
    is_selected: bool,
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
        } else {
            theme().text_secondary
        })
        .bg(if is_selected {
            theme().bg_raised
        } else {
            theme().bg_surface
        })
        .hover(|s| s.bg(theme().bg_raised))
        .child(section.label())
        .children(badge)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| {
                this.selected = section;
                if section == Section::Machines {
                    let app = this.app.clone();
                    this.machines.load(&app, cx);
                }
                cx.notify();
            }),
        )
}

/// The file a pane's values are saved in, with Reveal, for the pane header.
fn settings_file_link(cx: &mut Context<SettingsWindowState>) -> Option<AnyElement> {
    let path = crate::settings::Settings::path()?;
    let shown = match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    };
    Some(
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
            .into_any_element(),
    )
}

/// Queue `action` on the app and redraw this window.
fn push(
    action: crate::SettingsAction,
    app: &WeakEntity<AppState>,
    cx: &mut Context<SettingsWindowState>,
) {
    app.update(cx, |state: &mut AppState, cx| {
        state.pending_action = Some(action.into());
        cx.notify();
    })
    .ok();
    cx.notify();
}

fn render_pane(
    this: &mut SettingsWindowState,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    // One clipping boundary for every section. `flex_shrink_0` on the list
    // protects it from being squashed but relocates the pressure here, and
    // several sections carry min-content vectors of their own (Projects' fixed
    // detail column, Infrastructure's paths). Containing it once is what stops
    // this class of bug recurring each time a section gains a long string.
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .min_h(px(0.0))
        .overflow_hidden()
        .child(render_section_pane(this, cx))
        .into_any_element()
}

fn render_section_pane(
    this: &mut SettingsWindowState,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    match this.selected {
        Section::General => render_general(this, cx).into_any_element(),
        Section::Projects => this
            .projects
            .render(&this.app, &this.repo_defaults, cx)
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
        self.selected = Section::Machines;
        // Clear any search filter so the Machines row is listed beside it.
        self.settings_search_input
            .update(cx, |input, cx| input.set_text_silent("", cx));
        let app = self.app.clone();
        self.machines.load(&app, cx);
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
        cx.new(move |cx| SettingsWindowState::new(cx, app))
    })
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in `gpui::test`, which shadows `#[test]`.
    use super::{Section, NAV};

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
