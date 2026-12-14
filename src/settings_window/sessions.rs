//! Settings → Sessions (frame S1): how new sessions start, how idle ones fade
//! and park, and how long discarded ones are kept. Every row is a
//! [`SettingRow`]; the two settings that only lived in `settings.json`
//! (fading and parking idle drawers) have rows of their own (DEV-1511).

use gpui::*;

use super::row::{group, on_off, step_ladder, stepper, switch, SettingRow, Source};
use super::widgets::input_frame;
use super::{push, SettingsWindowState};
use crate::archive_retention::MAX_RETENTION_DAYS_IN_UI;
use crate::icon::{icon, name as icons};
use crate::settings::Settings;
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::{theme, FONT_MONO};
use crate::{AppState, SettingsAction};

/// Stops for "Fade idle sessions after", in hours. `0` is off.
const REST_AFTER_HOURS: &[u64] = &[0, 1, 2, 4, 8, 12, 24, 48, 72, 168];
/// Stops for "Stop idle drawer terminals after", in minutes. `0` is off.
const PARK_IDLE_MINS: &[u64] = &[0, 5, 10, 15, 30, 60, 120, 240, 480];

/// Mirrors the Sessions settings and pushes each edit back to the app.
pub(super) struct SessionsSection {
    cleanup_paths: Vec<String>,
    draft_input: Entity<TextInput>,
    git_pull_before_new_session: bool,
    promote_attention_sessions: bool,
    keep_awake_while_working: bool,
    continue_interrupted_sessions: bool,
    usage_counting_enabled: bool,
    archive_retention_days: u64,
    rest_after_hours: u64,
    drawer_park_idle_mins: u64,
    /// Allele's defaults, for the source chips and Reset.
    defaults: Settings,
}

impl SessionsSection {
    pub(super) fn new(cx: &mut Context<SettingsWindowState>, settings: &Settings) -> Self {
        let draft_input = cx.new(|cx| TextInput::new(cx, "", "Add path"));
        cx.subscribe(&draft_input, |this, input, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Submitted) {
                let value = input.read(cx).text().to_string();
                this.sessions.commit_draft(value, &this.app, cx);
                input.update(cx, |i, cx| i.set_text_silent("", cx));
            }
        })
        .detach();

        Self {
            cleanup_paths: settings.session_cleanup_paths.clone(),
            draft_input,
            git_pull_before_new_session: settings.git_pull_before_new_session,
            promote_attention_sessions: settings.promote_attention_sessions,
            keep_awake_while_working: settings.keep_awake_while_working,
            continue_interrupted_sessions: settings.continue_interrupted_sessions,
            usage_counting_enabled: settings.usage_counting_enabled,
            archive_retention_days: settings.archive_retention_days.max(1),
            rest_after_hours: settings.rest_after_hours,
            drawer_park_idle_mins: settings.drawer_park_idle_mins,
            defaults: Settings::default(),
        }
    }

    /// Rows whose value differs from Allele's default, for the nav badge.
    pub(super) fn changed_count(&self) -> usize {
        self.sources().iter().filter(|s| s.is_changed()).count()
    }

    fn sources(&self) -> [Source; 9] {
        let d = &self.defaults;
        [
            Source::of_bool(
                self.git_pull_before_new_session,
                d.git_pull_before_new_session,
            ),
            self.cleanup_source(),
            Source::of_bool(
                self.continue_interrupted_sessions,
                d.continue_interrupted_sessions,
            ),
            Source::of_bool(
                self.promote_attention_sessions,
                d.promote_attention_sessions,
            ),
            Source::of(&self.rest_after_hours, &d.rest_after_hours, |h| hours(*h)),
            Source::of_bool(self.keep_awake_while_working, d.keep_awake_while_working),
            Source::of_bool(self.usage_counting_enabled, d.usage_counting_enabled),
            Source::of(&self.drawer_park_idle_mins, &d.drawer_park_idle_mins, |m| {
                minutes(*m)
            }),
            Source::of(
                &self.archive_retention_days,
                &d.archive_retention_days,
                |d| days(*d),
            ),
        ]
    }

    fn cleanup_source(&self) -> Source {
        Source::of(
            &self.cleanup_paths,
            &self.defaults.session_cleanup_paths,
            |d| format!("{} paths", d.len()),
        )
    }

    fn commit_draft(
        &mut self,
        value: String,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return;
        }
        if !self.cleanup_paths.iter().any(|p| p == trimmed) {
            self.cleanup_paths.push(trimmed.to_string());
            push(
                SettingsAction::UpdateCleanupPaths(self.cleanup_paths.clone()),
                app,
                cx,
            );
        }
        cx.notify();
    }

    fn remove_path(
        &mut self,
        idx: usize,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        if idx < self.cleanup_paths.len() {
            self.cleanup_paths.remove(idx);
            push(
                SettingsAction::UpdateCleanupPaths(self.cleanup_paths.clone()),
                app,
                cx,
            );
        }
    }

    pub(super) fn render(&self, cx: &mut Context<SettingsWindowState>) -> impl IntoElement {
        let [pull, cleanup, carry_on, promote, rest, awake, usage, park, retention] =
            self.sources();
        let d = &self.defaults;

        let new_sessions = vec![
            bool_row(
                "pull-before-creating",
                "Pull before creating",
                "Runs git pull in the project's source folder first. If the pull fails, \
                 the session starts from what is on disk.",
                "git_pull_before_new_session",
                self.git_pull_before_new_session,
                d.git_pull_before_new_session,
                pull,
                |s| &mut s.git_pull_before_new_session,
                SettingsAction::UpdateGitPullBeforeNewSession,
                cx,
            ),
            SettingRow::new("cleanup-paths", "Cleanup paths")
                .help(
                    "Deleted from every new clone, and again when a discarded session \
                     moves to trash. Stale sockets, pid files and build caches.",
                )
                .key("session_cleanup_paths")
                .body(self.render_cleanup_paths(cx))
                .source(cleanup)
                .on_reset(cx.listener(|this, _, _, cx| {
                    this.sessions.cleanup_paths =
                        this.sessions.defaults.session_cleanup_paths.clone();
                    push(
                        SettingsAction::UpdateCleanupPaths(this.sessions.cleanup_paths.clone()),
                        &this.app,
                        cx,
                    );
                }))
                .into_any_element(),
            bool_row(
                "continue-interrupted",
                "Continue interrupted sessions",
                "When a quit or restart cuts sessions off mid-task, Allele reopens them \
                 and asks each to carry on, three at a time.",
                "continue_interrupted_sessions",
                self.continue_interrupted_sessions,
                d.continue_interrupted_sessions,
                carry_on,
                |s| &mut s.continue_interrupted_sessions,
                SettingsAction::UpdateContinueInterrupted,
                cx,
            ),
        ];

        let sidebar = vec![
            bool_row(
                "promote-attention",
                "Move sessions that need you to the top",
                "Waiting for input, or a reply is ready.",
                "promote_attention_sessions",
                self.promote_attention_sessions,
                d.promote_attention_sessions,
                promote,
                |s| &mut s.promote_attention_sessions,
                SettingsAction::UpdatePromoteAttentionSessions,
                cx,
            ),
            ladder_row(
                "rest-after",
                "Fade idle sessions after",
                "The row shows what closing it would lose, then fades. Off turns this off.",
                "rest_after_hours",
                self.rest_after_hours,
                rest,
                REST_AFTER_HOURS,
                hours,
                |s| &mut s.rest_after_hours,
                d.rest_after_hours,
                SettingsAction::UpdateRestAfterHours,
                cx,
            ),
        ];

        let this_mac = vec![
            bool_row(
                "keep-awake",
                "Keep this Mac awake while sessions work",
                "While any session is running or waiting for you. The display still sleeps.",
                "keep_awake_while_working",
                self.keep_awake_while_working,
                d.keep_awake_while_working,
                awake,
                |s| &mut s.keep_awake_while_working,
                SettingsAction::UpdateKeepAwake,
                cx,
            ),
            bool_row(
                "usage-counting",
                "Count time on each tab",
                "Kept in ~/.allele/tab-usage.json and never sent anywhere.",
                "usage_counting_enabled",
                self.usage_counting_enabled,
                d.usage_counting_enabled,
                usage,
                |s| &mut s.usage_counting_enabled,
                SettingsAction::UpdateUsageCounting,
                cx,
            ),
            ladder_row(
                "park-idle",
                "Stop idle drawer terminals after",
                "Kills the dev server, worker or bundler in an idle session's drawer to \
                 free memory.",
                "drawer_park_idle_mins",
                self.drawer_park_idle_mins,
                park,
                PARK_IDLE_MINS,
                minutes,
                |s| &mut s.drawer_park_idle_mins,
                d.drawer_park_idle_mins,
                SettingsAction::UpdateDrawerParkIdleMins,
                cx,
            ),
        ];

        let archives = vec![self.retention_row(retention, cx)];

        super::row::pane(
            "sessions-pane",
            "Sessions",
            "How new sessions start, how idle ones fade, and how long discarded ones are kept.",
            super::settings_file_link(cx),
        )
        .child(group("New sessions", new_sessions))
        .child(group("Sidebar", sidebar))
        .child(group("This Mac", this_mac))
        .child(group("Archives", archives))
    }

    fn retention_row(&self, source: Source, cx: &mut Context<SettingsWindowState>) -> AnyElement {
        let days_now = self.archive_retention_days;
        let upper = MAX_RETENTION_DAYS_IN_UI.max(days_now);
        SettingRow::new("archive-retention", "Keep archives for")
            .help(
                "A discarded session can be restored until then. Its trash copy is \
                 deleted with it. Checked at launch and hourly.",
            )
            .key("archive_retention_days")
            .control(stepper(
                "archive-retention",
                days(days_now),
                days_now > 1,
                days_now < upper,
                cx.listener(|this, _, _, cx| this.sessions.set_retention(-1, &this.app, cx)),
                cx.listener(|this, _, _, cx| this.sessions.set_retention(1, &this.app, cx)),
            ))
            .source(source)
            .on_reset(cx.listener(|this, _, _, cx| {
                let default = this.sessions.defaults.archive_retention_days;
                let delta = default as i64 - this.sessions.archive_retention_days as i64;
                this.sessions.set_retention(delta, &this.app, cx);
            }))
            .into_any_element()
    }

    /// Step the retention by `delta` days, within 1 and the larger of the UI
    /// maximum and a hand-edited value.
    fn set_retention(
        &mut self,
        delta: i64,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let upper = MAX_RETENTION_DAYS_IN_UI
            .max(self.archive_retention_days)
            .max(self.defaults.archive_retention_days);
        let next = self
            .archive_retention_days
            .saturating_add_signed(delta)
            .clamp(1, upper);
        if next == self.archive_retention_days {
            return;
        }
        self.archive_retention_days = next;
        push(SettingsAction::UpdateArchiveRetentionDays(next), app, cx);
    }

    /// The paths as removable chips, then the field that adds one.
    fn render_cleanup_paths(&self, cx: &mut Context<SettingsWindowState>) -> Div {
        let mut chips = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        for (idx, path) in self.cleanup_paths.iter().enumerate() {
            chips = chips.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .pl(px(8.0))
                    .pr(px(4.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .bg(theme().bg_surface)
                    .border_1()
                    .border_color(theme().border_subtle)
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_family(FONT_MONO)
                            .text_color(theme().text_primary)
                            .child(path.clone()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("cleanup-remove-{idx}")))
                            .cursor_pointer()
                            .rounded(px(4.0))
                            .p(px(2.0))
                            .hover(|s| s.bg(theme().bg_raised))
                            .child(icon(icons::X, 10.0, theme().text_faint))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.sessions.remove_path(idx, &this.app, cx);
                                }),
                            ),
                    ),
            );
        }
        let add = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(
                // `input_frame` grows from a zero basis; give it a width of
                // its own inside the wrapping chip row.
                div()
                    .flex()
                    .w(px(180.0))
                    .child(input_frame(self.draft_input.clone())),
            )
            .child(super::row::button(
                "cleanup-add",
                "Add",
                cx.listener(|this, _, _, cx| {
                    let value = this.sessions.draft_input.read(cx).text().to_string();
                    this.sessions.commit_draft(value, &this.app, cx);
                    this.sessions
                        .draft_input
                        .update(cx, |i, cx| i.set_text_silent("", cx));
                }),
            ));
        chips.child(add)
    }
}

/// An on/off row whose switch flips the field `field` picks out and pushes
/// `action` with the new value; Reset puts `default` back.
#[allow(clippy::too_many_arguments)]
fn bool_row(
    id: &'static str,
    label: &'static str,
    help: &'static str,
    key: &'static str,
    value: bool,
    default: bool,
    source: Source,
    field: fn(&mut SessionsSection) -> &mut bool,
    action: fn(bool) -> SettingsAction,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    let set =
        move |this: &mut SettingsWindowState, next: bool, cx: &mut Context<SettingsWindowState>| {
            *field(&mut this.sessions) = next;
            push(action(next), &this.app, cx);
        };
    SettingRow::new(id, label)
        .help(help)
        .key(key)
        .control(switch(
            id,
            value,
            cx.listener(move |this, _, _, cx| {
                let next = !*field(&mut this.sessions);
                set(this, next, cx);
            }),
        ))
        .source(source)
        .on_reset(cx.listener(move |this, _, _, cx| set(this, default, cx)))
        .into_any_element()
}

/// A stepper row over the stops in `ladder`; Reset puts `default` back.
#[allow(clippy::too_many_arguments)]
fn ladder_row(
    id: &'static str,
    label: &'static str,
    help: &'static str,
    key: &'static str,
    value: u64,
    source: Source,
    ladder: &'static [u64],
    describe: fn(u64) -> String,
    field: fn(&mut SessionsSection) -> &mut u64,
    default: u64,
    action: fn(u64) -> SettingsAction,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    let set =
        move |this: &mut SettingsWindowState, next: u64, cx: &mut Context<SettingsWindowState>| {
            let slot = field(&mut this.sessions);
            if *slot != next {
                *slot = next;
                push(action(next), &this.app, cx);
            }
        };
    let step = move |up: bool| {
        cx_step(move |this: &mut SettingsWindowState, cx| {
            let current = *field(&mut this.sessions);
            set(this, step_ladder(ladder, current, up), cx);
        })
    };
    let lowest = ladder.first().copied().unwrap_or(0);
    let highest = ladder.last().copied().unwrap_or(0);
    SettingRow::new(id, label)
        .help(help)
        .key(key)
        .new_here()
        .control(stepper(
            id,
            describe(value),
            value > lowest,
            value < highest,
            cx.listener(step(false)),
            cx.listener(step(true)),
        ))
        .source(source)
        .on_reset(cx.listener(move |this, _, _, cx| set(this, default, cx)))
        .into_any_element()
}

/// Adapt a `(state, cx)` closure to a mouse listener's shape.
fn cx_step(
    f: impl Fn(&mut SettingsWindowState, &mut Context<SettingsWindowState>) + 'static,
) -> impl Fn(&mut SettingsWindowState, &MouseDownEvent, &mut Window, &mut Context<SettingsWindowState>)
       + 'static {
    move |this, _, _, cx| f(this, cx)
}

/// "Off", "1 hour", "24 hours", "3 days", "7 days".
pub(super) fn hours(h: u64) -> String {
    match h {
        0 => on_off(false).to_string(),
        1 => "1 hour".into(),
        h if h >= 48 && h % 24 == 0 => days(h / 24),
        h => format!("{h} hours"),
    }
}

/// "Off", "5 min", "1 hour", "2 hours".
pub(super) fn minutes(m: u64) -> String {
    match m {
        0 => on_off(false).to_string(),
        m if m >= 60 && m % 60 == 0 => hours(m / 60),
        m => format!("{m} min"),
    }
}

/// "1 day", "14 days".
pub(super) fn days(d: u64) -> String {
    if d == 1 {
        "1 day".into()
    } else {
        format!("{d} days")
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in `gpui::test`, which shadows `#[test]`.
    use super::{hours, minutes, Settings, PARK_IDLE_MINS, REST_AFTER_HOURS};

    #[test]
    fn hours_read_as_people_say_them() {
        assert_eq!(hours(0), "Off");
        assert_eq!(hours(1), "1 hour");
        assert_eq!(hours(24), "24 hours");
        assert_eq!(hours(72), "3 days");
        assert_eq!(hours(168), "7 days");
        assert_eq!(hours(50), "50 hours");
    }

    #[test]
    fn minutes_roll_up_into_hours() {
        assert_eq!(minutes(0), "Off");
        assert_eq!(minutes(15), "15 min");
        assert_eq!(minutes(60), "1 hour");
        assert_eq!(minutes(480), "8 hours");
        assert_eq!(minutes(90), "90 min");
    }

    #[test]
    fn the_ladders_include_off_and_the_defaults() {
        let defaults = Settings::default();
        assert_eq!(REST_AFTER_HOURS[0], 0);
        assert_eq!(PARK_IDLE_MINS[0], 0);
        assert!(REST_AFTER_HOURS.contains(&defaults.rest_after_hours));
        assert!(PARK_IDLE_MINS.contains(&defaults.drawer_park_idle_mins));
    }
}
