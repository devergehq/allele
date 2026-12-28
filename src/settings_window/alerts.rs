//! Settings → Alerts (frame S3, DEV-1511): how Allele gets your attention.
//!
//! Which sessions may interrupt and for what (DEV-1817), the two sounds and
//! the file each plays, and macOS notifications. A workspace or project can
//! change any of them for its own sessions. Sessions on paired Macs follow
//! Allele's. [`crate::alerts`] is where they take effect.

use std::path::Path;

use gpui::prelude::FluentBuilder;
use gpui::*;

use super::row::{button, choice, on_off, switch, SettingRow, Source};
use super::search::SettingSpec;
use super::SettingsWindowState;
use crate::icon::{icon, name as icons};
use crate::platform::NotificationPermission;
use crate::settings::{AlertLevel, AlertSettings};
use crate::theme::{theme, with_alpha, TEXT_SM, TEXT_XS};
use crate::{AppState, SettingsAction};

/// Where macOS keeps its alert sounds.
const SYSTEM_SOUNDS: &str = "/System/Library/Sounds";
/// Opens System Settings → Notifications.
const NOTIFICATION_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.Notifications-Settings.extension";

const OWN_SESSIONS: SettingSpec = SettingSpec {
    id: "alert-own-sessions",
    group: "What to tell you about",
    label: "Sessions I started",
    help: "Needs an answer: a permission, a question or a plan to review. Everything adds \
           finished replies.",
    key: Some("alert_own_sessions"),
    keywords: &["notify", "mine", "events", "which"],
};
const DISPATCHED_SESSIONS: SettingSpec = SettingSpec {
    id: "alert-dispatched-sessions",
    group: "What to tell you about",
    label: "Sessions started by another session",
    help: "Their replies go to the session that started them.",
    key: Some("alert_dispatched_sessions"),
    keywords: &[
        "notify",
        "dispatched",
        "dispatch",
        "agents",
        "workers",
        "noise",
    ],
};
const SKIP_VISIBLE: SettingSpec = SettingSpec {
    id: "alert-skip-visible",
    group: "What to tell you about",
    label: "Skip the session I'm looking at",
    help: "Only while you are using the Mac. A minute after you stop, it alerts you again.",
    key: Some("alert_skip_visible_session"),
    keywords: &["active", "front", "focused", "visible"],
};
const AWAITING_SOUND: SettingSpec = SettingSpec {
    id: "awaiting-input-row",
    group: "When a session is waiting for you",
    label: "Play a sound",
    help: "Waiting for input or a permission. The main way Allele asks for you.",
    key: Some("sound_on_awaiting_input"),
    keywords: &["attention", "alert", "sounds", "hero", "permission"],
};
const READY_SOUND: SettingSpec = SettingSpec {
    id: "response-ready-row",
    group: "When a reply is ready",
    label: "Play a sound",
    help: "Every finished turn. Off by default because it is frequent.",
    key: Some("sound_on_response_ready"),
    keywords: &["done", "finished", "glass"],
};
const NOTIFICATIONS: SettingSpec = SettingSpec {
    id: "notifications-enabled",
    group: "Notifications",
    label: "Show macOS notifications",
    help: "For the sessions and events chosen above. macOS asks for permission the first time.",
    key: Some("notifications_enabled"),
    keywords: &["banner", "alert"],
};
const NOTIFICATION_SETTINGS: SettingSpec = SettingSpec {
    id: "notification-settings",
    group: "Notifications",
    label: "Open Notification Settings\u{2026}",
    help: "Banners, Focus and the lock screen are set in System Settings.",
    key: None,
    keywords: &["system settings", "do not disturb"],
};

/// Every Alerts row, in pane order (DEV-1513).
pub(super) const SETTINGS: &[SettingSpec] = &[
    OWN_SESSIONS,
    DISPATCHED_SESSIONS,
    SKIP_VISIBLE,
    AWAITING_SOUND,
    READY_SOUND,
    NOTIFICATIONS,
    NOTIFICATION_SETTINGS,
];

/// The notifications row's help. Says so when the switch is on but macOS shows
/// nothing, which would otherwise look like Allele not sending any.
fn notifications_help(enabled: bool, permission: NotificationPermission) -> &'static str {
    match permission {
        NotificationPermission::Denied if enabled => {
            "macOS is blocking these. Turn on Allele in Notification Settings, below."
        }
        NotificationPermission::Unavailable if enabled => {
            "This build cannot post notifications: it is not running from an app bundle."
        }
        _ => NOTIFICATIONS.help,
    }
}

/// Which of the two sounds a control belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Alert {
    AwaitingInput,
    ResponseReady,
}

impl Alert {
    fn id(self) -> &'static str {
        match self {
            Alert::AwaitingInput => "awaiting-input",
            Alert::ResponseReady => "response-ready",
        }
    }
}

/// A row choosing the [`AlertLevel`] that `field` picks out.
fn level_row(
    spec: &'static SettingSpec,
    field: fn(&mut AlertSettings) -> &mut AlertLevel,
    section: &AlertsSection,
    cx: &mut Context<SettingsWindowState>,
) -> SettingRow {
    let chosen = *field(&mut section.alerts.clone());
    let default = *field(&mut section.defaults.clone());
    let this = cx.weak_entity();
    SettingRow::of(spec)
        .new_here()
        // Under the text: beside it, the bar runs into "Overrides ...".
        .body(div().flex().child(choice(
            spec.id,
            &AlertLevel::ALL.map(|l| (l, l.label())),
            chosen,
            move |level, _, cx| {
                this.update(cx, |this, cx| {
                    this.alerts.update(&this.app, cx, |a| *field(a) = level)
                })
                .ok();
            },
        )))
        .on_reset(cx.listener(move |this, _, _, cx| {
            this.alerts.update(&this.app, cx, |a| *field(a) = default)
        }))
}

pub(super) struct AlertsSection {
    alerts: AlertSettings,
    defaults: AlertSettings,
    /// The `.aiff` files in [`SYSTEM_SOUNDS`], read when the window opens.
    sounds: Vec<String>,
    /// The sound list that is open, if one is.
    picking: Option<Alert>,
    /// Whether macOS shows Allele's notifications, as last read.
    permission: NotificationPermission,
}

impl AlertsSection {
    pub(super) fn new(alerts: AlertSettings) -> Self {
        Self {
            alerts,
            defaults: AlertSettings::default(),
            sounds: system_sounds(Path::new(SYSTEM_SOUNDS)),
            picking: None,
            permission: NotificationPermission::Unknown,
        }
    }

    /// Re-read the notification permission each time the window comes forward:
    /// it is changed in System Settings, which this window sends people to.
    pub(super) fn watch_permission(window: &mut Window, cx: &mut Context<SettingsWindowState>) {
        cx.observe_window_activation(window, |this: &mut SettingsWindowState, window, cx| {
            if !window.is_window_active() {
                return;
            }
            let Some(app) = this.app.upgrade() else {
                return;
            };
            let notifier = app.read(cx).platform.notifier.clone();
            notifier.refresh_permission();
            cx.spawn(async move |this, cx| {
                // The answer comes back on another thread, within milliseconds.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(300))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.alerts.permission = notifier.permission();
                    cx.notify();
                });
            })
            .detach();
        })
        .detach();
    }

    pub(super) fn changed_count(&self) -> usize {
        self.sources().iter().filter(|s| s.is_changed()).count()
    }

    /// Awaiting input, response ready, notifications, own sessions, dispatched
    /// sessions, skip visible.
    fn sources(&self) -> [Source; 6] {
        let (a, d) = (&self.alerts, &self.defaults);
        [
            sound_source(
                a.sound_on_awaiting_input,
                a.awaiting_input_sound(),
                d.sound_on_awaiting_input,
                d.awaiting_input_sound(),
            ),
            sound_source(
                a.sound_on_response_ready,
                a.response_ready_sound(),
                d.sound_on_response_ready,
                d.response_ready_sound(),
            ),
            Source::of_bool(a.notifications_enabled, d.notifications_enabled),
            Source::of(&a.own_sessions, &d.own_sessions, |l| l.label().into()),
            Source::of(&a.dispatched_sessions, &d.dispatched_sessions, |l| {
                l.label().into()
            }),
            Source::of_bool(a.skip_visible_session, d.skip_visible_session),
        ]
    }

    fn update(
        &mut self,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
        change: impl FnOnce(&mut AlertSettings),
    ) {
        change(&mut self.alerts);
        let alerts = self.alerts.clone();
        super::push(SettingsAction::UpdateAlerts(alerts), app, cx);
    }

    /// The row `id` names, built as the pane shows it.
    pub(super) fn setting(
        &self,
        id: &str,
        cx: &mut Context<SettingsWindowState>,
    ) -> Option<SettingRow> {
        let [awaiting, ready, notify, own, dispatched, skip] = self.sources();
        let row = match id {
            id if id == OWN_SESSIONS.id => {
                level_row(&OWN_SESSIONS, |a| &mut a.own_sessions, self, cx).source(own)
            }
            id if id == DISPATCHED_SESSIONS.id => level_row(
                &DISPATCHED_SESSIONS,
                |a| &mut a.dispatched_sessions,
                self,
                cx,
            )
            .source(dispatched),
            id if id == SKIP_VISIBLE.id => SettingRow::of(&SKIP_VISIBLE)
                .new_here()
                .control(switch(
                    "alert-skip-visible",
                    self.alerts.skip_visible_session,
                    cx.listener(|this, _, _, cx| {
                        this.alerts.update(&this.app, cx, |a| {
                            a.skip_visible_session = !a.skip_visible_session
                        })
                    }),
                ))
                .source(skip)
                .on_reset(cx.listener(|this, _, _, cx| {
                    let default = this.alerts.defaults.skip_visible_session;
                    this.alerts
                        .update(&this.app, cx, |a| a.skip_visible_session = default)
                })),
            id if id == AWAITING_SOUND.id => {
                self.sound_row(Alert::AwaitingInput, &AWAITING_SOUND, awaiting, cx)
            }
            id if id == READY_SOUND.id => {
                self.sound_row(Alert::ResponseReady, &READY_SOUND, ready, cx)
            }
            id if id == NOTIFICATIONS.id => SettingRow::of(&NOTIFICATIONS)
                .help(notifications_help(
                    self.alerts.notifications_enabled,
                    self.permission,
                ))
                .new_here()
                .control(switch(
                    "notifications-enabled",
                    self.alerts.notifications_enabled,
                    cx.listener(|this, _, _, cx| {
                        this.alerts.update(&this.app, cx, |a| {
                            a.notifications_enabled = !a.notifications_enabled
                        })
                    }),
                ))
                .source(notify)
                .on_reset(cx.listener(|this, _, _, cx| {
                    let default = this.alerts.defaults.notifications_enabled;
                    this.alerts
                        .update(&this.app, cx, |a| a.notifications_enabled = default)
                })),
            id if id == NOTIFICATION_SETTINGS.id => {
                SettingRow::of(&NOTIFICATION_SETTINGS).control(button(
                    "open-notification-settings",
                    "Open",
                    cx.listener(|this, _, _, cx| {
                        if let Some(app) = this.app.upgrade() {
                            let shell = app.read(cx).platform.clone_arcs().shell;
                            shell.open_url(NOTIFICATION_SETTINGS_URL);
                        }
                    }),
                ))
            }
            _ => return None,
        };
        Some(row)
    }

    pub(super) fn render(&self, cx: &mut Context<SettingsWindowState>) -> impl IntoElement {
        let pane = super::row::pane(
            "alerts-pane",
            "Alerts",
            "How Allele gets your attention when a session needs you. Sessions on \
             paired Macs follow the settings under Allele.",
            super::settings_file_link(cx),
        );
        super::row::spec_groups(pane, SETTINGS, |spec| self.setting(spec.id, cx))
    }

    /// "Play a sound": the sound's list, ▶, and the on/off switch.
    fn sound_row(
        &self,
        alert: Alert,
        spec: &'static SettingSpec,
        source: Source,
        cx: &mut Context<SettingsWindowState>,
    ) -> SettingRow {
        let (enabled, path) = match alert {
            Alert::AwaitingInput => (
                self.alerts.sound_on_awaiting_input,
                self.alerts.awaiting_input_sound(),
            ),
            Alert::ResponseReady => (
                self.alerts.sound_on_response_ready,
                self.alerts.response_ready_sound(),
            ),
        };
        let id = alert.id();
        let open = self.picking == Some(alert);
        let path_owned = path.to_string();

        let picker = div()
            .id(SharedString::from(format!("{id}-sound")))
            .cursor_pointer()
            .w(px(132.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if open {
                theme().accent
            } else {
                theme().border_default
            })
            .bg(theme().bg_sunken)
            .text_size(px(TEXT_SM))
            .text_color(theme().text_primary)
            .child(sound_name(path))
            .child(icon(
                if open {
                    icons::CHEVRON_UP
                } else {
                    icons::CHEVRON_DOWN
                },
                10.0,
                theme().text_faint,
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.alerts.picking = if this.alerts.picking == Some(alert) {
                        None
                    } else {
                        Some(alert)
                    };
                    cx.notify();
                }),
            );

        let play = div()
            .id(SharedString::from(format!("{id}-play")))
            .debug_selector(move || format!("{id}-play"))
            .cursor_pointer()
            .px(px(4.0))
            .text_size(px(TEXT_XS))
            .text_color(theme().text_secondary)
            .hover(|s| s.text_color(theme().text_primary))
            .child("\u{25b6}")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.play_sound(&path_owned, cx);
                }),
            );

        let control = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(picker)
            .child(play)
            .child(switch(
                format!("{id}-enabled"),
                enabled,
                cx.listener(move |this, _, _, cx| {
                    this.alerts.update(&this.app, cx, |a| match alert {
                        Alert::AwaitingInput => {
                            a.sound_on_awaiting_input = !a.sound_on_awaiting_input
                        }
                        Alert::ResponseReady => {
                            a.sound_on_response_ready = !a.sound_on_response_ready
                        }
                    })
                }),
            ));

        let mut row = SettingRow::of(spec)
            .new_here()
            .control(control)
            .source(source)
            .on_reset(cx.listener(move |this, _, _, cx| {
                let defaults = this.alerts.defaults.clone();
                this.alerts.update(&this.app, cx, |a| match alert {
                    Alert::AwaitingInput => {
                        a.sound_on_awaiting_input = defaults.sound_on_awaiting_input;
                        a.awaiting_input_sound_path = defaults.awaiting_input_sound_path;
                    }
                    Alert::ResponseReady => {
                        a.sound_on_response_ready = defaults.sound_on_response_ready;
                        a.response_ready_sound_path = defaults.response_ready_sound_path;
                    }
                })
            }));
        if open {
            row = row.body(self.sound_list(alert, path, cx));
        }
        row
    }

    /// The system sounds, open under a row. Choosing one plays it.
    fn sound_list(
        &self,
        alert: Alert,
        current: &str,
        cx: &mut Context<SettingsWindowState>,
    ) -> Div {
        let mut list = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(4.0))
            .p(px(6.0))
            .rounded(px(6.0))
            .bg(theme().bg_sunken);
        if self.sounds.is_empty() {
            return list.child(
                div()
                    .text_size(px(TEXT_XS))
                    .text_color(theme().text_faint)
                    .child(format!("No sounds found in {SYSTEM_SOUNDS}.")),
            );
        }
        for path in &self.sounds {
            let chosen = path == current;
            let path_owned = path.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!(
                        "{}-{}",
                        alert.id(),
                        sound_name(path)
                    )))
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .text_size(px(TEXT_XS))
                    .when(chosen, |d| {
                        d.bg(with_alpha(theme().accent, 0.18))
                            .text_color(theme().accent)
                    })
                    .when(!chosen, |d| {
                        d.text_color(theme().text_secondary)
                            .hover(|s| s.bg(theme().bg_raised))
                    })
                    .child(sound_name(path))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.play_sound(&path_owned, cx);
                            let chosen = Some(path_owned.clone());
                            this.alerts.picking = None;
                            this.alerts.update(&this.app, cx, |a| match alert {
                                Alert::AwaitingInput => a.awaiting_input_sound_path = chosen,
                                Alert::ResponseReady => a.response_ready_sound_path = chosen,
                            });
                        }),
                    ),
            );
        }
        list
    }
}

impl SettingsWindowState {
    fn play_sound(&self, path: &str, cx: &App) {
        if let Some(app) = self.app.upgrade() {
            app.read(cx).platform.shell.play_sound(path);
        }
    }
}

/// A sound row's source: changed when the switch or the file differs.
fn sound_source(enabled: bool, path: &str, default_enabled: bool, default_path: &str) -> Source {
    if enabled == default_enabled && path == default_path {
        Source::Default
    } else if enabled != default_enabled {
        Source::Changed {
            default: on_off(default_enabled).into(),
        }
    } else {
        Source::Changed {
            default: sound_name(default_path).into(),
        }
    }
}

/// "Hero" for `/System/Library/Sounds/Hero.aiff`.
pub(super) fn sound_name(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

/// The sound files in `dir`, by name. Empty when it cannot be read.
fn system_sounds(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut sounds: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("aiff"))
        })
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    sounds.sort_by_key(|p| sound_name(p).to_lowercase());
    sounds
}

#[cfg(test)]
mod sound_window_tests {
    use std::sync::Arc;

    use gpui::{Modifiers, TestAppContext};

    use super::super::{Section, SettingsWindowState};
    use super::Alert;
    use crate::app_state::fixture::Fixture;
    use crate::platform::stand_in::NotedShell;

    #[gpui::test]
    fn the_play_button_plays_through_the_platform(cx: &mut TestAppContext) {
        let fixture = Fixture::new(cx);
        let shell = Arc::new(NotedShell::default());
        let own = shell.clone();
        let (app, sound) = fixture.update(cx, |state, _, cx| {
            state.platform.shell = own;
            let alerts = crate::settings::AlertSettings::from_settings(&state.user_settings);
            (
                cx.entity().downgrade(),
                alerts.awaiting_input_sound().to_string(),
            )
        });
        let (view, vcx) = cx.add_window_view(|_, cx| SettingsWindowState::new(cx, app));
        vcx.update(|_, cx| view.update(cx, |this, cx| this.select(Section::Alerts, cx)));
        vcx.run_until_parked();

        let selector: &'static str = format!("{}-play", Alert::AwaitingInput.id()).leak();
        let at = vcx.debug_bounds(selector).expect("the button is drawn");
        vcx.simulate_click(at.center(), Modifiers::none());
        assert_eq!(shell.all(), [format!("play {sound}")]);
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in `gpui::test`, which shadows `#[test]`.
    use super::{
        notifications_help, sound_name, sound_source, system_sounds, NotificationPermission, Path,
        Source, NOTIFICATIONS,
    };
    use crate::settings::{DEFAULT_AWAITING_INPUT_SOUND, DEFAULT_RESPONSE_READY_SOUND};

    #[test]
    fn the_notifications_row_says_when_macos_is_blocking_them() {
        use NotificationPermission::{Allowed, Denied};
        assert!(notifications_help(true, Denied).contains("blocking"));
        // Off in Allele: what macOS thinks does not matter.
        assert_eq!(notifications_help(false, Denied), NOTIFICATIONS.help);
        assert_eq!(notifications_help(true, Allowed), NOTIFICATIONS.help);
    }

    #[test]
    fn a_sound_is_named_by_its_file() {
        assert_eq!(sound_name(DEFAULT_AWAITING_INPUT_SOUND), "Hero");
        assert_eq!(sound_name(DEFAULT_RESPONSE_READY_SOUND), "Glass");
        assert_eq!(sound_name("/Users/me/beep.wav"), "beep");
    }

    #[test]
    fn the_sound_list_holds_only_aiff_files_by_name() {
        let dir = std::env::temp_dir().join(format!("allele-sounds-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["Tink.aiff", "basso.AIFF", "readme.txt", "Glass.aiff"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let names: Vec<String> = system_sounds(&dir).iter().map(|p| sound_name(p)).collect();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(names, ["basso", "Glass", "Tink"]);
    }

    #[test]
    fn a_missing_sound_folder_lists_nothing() {
        assert!(system_sounds(Path::new("/nonexistent/allele/sounds")).is_empty());
    }

    #[test]
    fn a_sound_row_says_what_changed() {
        let hero = DEFAULT_AWAITING_INPUT_SOUND;
        assert_eq!(sound_source(true, hero, true, hero), Source::Default);
        assert_eq!(
            sound_source(false, hero, true, hero).chip_text().as_ref(),
            "Changed \u{b7} default On"
        );
        assert_eq!(
            sound_source(true, "/System/Library/Sounds/Ping.aiff", true, hero)
                .chip_text()
                .as_ref(),
            "Changed \u{b7} default Hero"
        );
    }
}
