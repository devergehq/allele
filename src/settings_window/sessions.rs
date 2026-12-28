//! Settings → Sessions (frame S1): how new sessions start, how idle ones fade
//! and park, and how long discarded ones are kept. Every row is a
//! [`SettingRow`]; the two settings that only lived in `settings.json`
//! (fading and parking idle drawers) have rows of their own (DEV-1511).

use gpui::*;

use super::row::{on_off, step_ladder, stepper, switch, SettingRow, Source};
use super::search::SettingSpec;
use super::widgets::input_frame;
use super::{push, SettingsWindowState};
use crate::archive_retention::MAX_RETENTION_DAYS_IN_UI;
use crate::clone::leftovers::Report;
use crate::conversations::relative_time;
use crate::icon::{icon, name as icons};
use crate::reader::human_size;
use crate::settings::Settings;
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::{theme, FONT_MONO};
use crate::{AppState, SettingsAction};

/// Stops for "Fade idle sessions after", in hours. `0` is off.
const REST_AFTER_HOURS: &[u64] = &[0, 1, 2, 4, 8, 12, 24, 48, 72, 168];
/// Stops for "Stop idle drawer terminals after", in minutes. `0` is off.
const PARK_IDLE_MINS: &[u64] = &[0, 5, 10, 15, 30, 60, 120, 240, 480];

const PULL: SettingSpec = SettingSpec {
    id: "pull-before-creating",
    group: "New sessions",
    label: "Pull before creating",
    help: "Runs git pull in the project's source folder first. If the pull fails, \
           the session starts from what is on disk.",
    key: Some("git_pull_before_new_session"),
    keywords: &["fetch", "update source"],
};
const CLEANUP: SettingSpec = SettingSpec {
    id: "cleanup-paths",
    group: "New sessions",
    label: "Cleanup paths",
    help: "Deleted from every new clone, and again when a discarded session \
           moves to trash. Stale sockets, pid files and build caches.",
    key: Some("session_cleanup_paths"),
    keywords: &["workspace", "path", "socket", "pid", "cache"],
};
const CONTINUE: SettingSpec = SettingSpec {
    id: "continue-interrupted",
    group: "New sessions",
    label: "Continue interrupted sessions",
    help: "When a quit or restart cuts sessions off mid-task, Allele reopens them \
           and asks each to carry on, three at a time.",
    key: Some("continue_interrupted_sessions"),
    keywords: &["resume", "carry on", "crash"],
};
const PROMOTE: SettingSpec = SettingSpec {
    id: "promote-attention",
    group: "Sidebar",
    label: "Move sessions that need you to the top",
    help: "Waiting for input, or a reply is ready.",
    key: Some("promote_attention_sessions"),
    keywords: &["attention", "promote", "sort", "order"],
};
const REST: SettingSpec = SettingSpec {
    id: "rest-after",
    group: "Sidebar",
    label: "Fade idle sessions after",
    help: "The row shows what closing it would lose, then fades. Off turns this off.",
    key: Some("rest_after_hours"),
    keywords: &["rest", "resting", "dim"],
};
const AWAKE: SettingSpec = SettingSpec {
    id: "keep-awake",
    group: "This Mac",
    label: "Keep this Mac awake while sessions work",
    help: "While any session is running or waiting for you. The display still sleeps.",
    key: Some("keep_awake_while_working"),
    keywords: &["power", "caffeinate", "battery"],
};
const USAGE: SettingSpec = SettingSpec {
    id: "usage-counting",
    group: "This Mac",
    label: "Count time on each tab",
    help: "Kept in ~/.allele/tab-usage.json and never sent anywhere.",
    key: Some("usage_counting_enabled"),
    keywords: &["usage", "tracking", "statistics"],
};
const PARK: SettingSpec = SettingSpec {
    id: "park-idle",
    group: "This Mac",
    label: "Stop idle drawer terminals after",
    help: "Kills the dev server, worker or bundler in an idle session's drawer to \
           free memory.",
    key: Some("drawer_park_idle_mins"),
    keywords: &["park", "memory", "dev server"],
};
const LEFTOVERS: SettingSpec = SettingSpec {
    id: "discard-cleans-up",
    group: "Archives",
    label: "Clean up after discarded sessions",
    help: "Deletes a session's cargo build folder when you discard it, and its \
           Claude Code scratch folder when its archive is deleted. Once a day, \
           also build folders whose workspace is gone. What another checkout or \
           a running program uses stays.",
    key: Some("discard_cleans_up"),
    keywords: &[
        "cargo", "rust", "target", "disk", "space", "clean", "scratch",
    ],
};
const RETENTION: SettingSpec = SettingSpec {
    id: "archive-retention",
    group: "Archives",
    label: "Keep archives for",
    help: "A discarded session can be restored until then. Its trash copy is \
           deleted with it. Checked at launch and hourly.",
    key: Some("archive_retention_days"),
    keywords: &["retention", "days", "restore", "discard", "delete"],
};

const BUILD_PLACES: SettingSpec = SettingSpec {
    id: "build-folder-places",
    group: "Archives",
    label: "Further places with build folders",
    help: "The daily clean-up looks where cargo keeps its build folders now. Add a \
           place it used before, or another drive.",
    key: Some("build_folder_places"),
    keywords: &["cargo", "rust", "target", "disk", "drive", "clean"],
};
/// Every Sessions row, in pane order. The pane renders from this and search
/// indexes it (DEV-1513).
pub(super) const SETTINGS: &[SettingSpec] = &[
    PULL,
    CLEANUP,
    CONTINUE,
    PROMOTE,
    REST,
    AWAKE,
    USAGE,
    PARK,
    RETENTION,
    LEFTOVERS,
    BUILD_PLACES,
];

/// Mirrors the Sessions settings and pushes each edit back to the app.
pub(super) struct SessionsSection {
    /// The cleanup paths this scope edits: all of Allele's at Allele scope,
    /// only the scope's own below it.
    cleanup_paths: Vec<String>,
    /// Below Allele, the paths that come from above, counted by where they
    /// come from ("7 from Allele"), shown collapsed (DEV-1512).
    cleanup_inherited: Vec<(String, usize)>,
    draft_input: Entity<TextInput>,
    git_pull_before_new_session: bool,
    pub(super) promote_attention_sessions: bool,
    keep_awake_while_working: bool,
    continue_interrupted_sessions: bool,
    usage_counting_enabled: bool,
    archive_retention_days: u64,
    discard_cleans_up: bool,
    build_folder_places: Vec<String>,
    place_input: Entity<TextInput>,
    /// What the daily clean-up removed last.
    last_clean_up: Option<String>,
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
        let place_input = cx.new(|cx| TextInput::new(cx, "", "Add folder"));
        cx.subscribe(&place_input, |this, _, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Submitted) {
                this.sessions.commit_place(&this.app, cx);
            }
        })
        .detach();
        Self {
            cleanup_paths: settings.session_cleanup_paths.clone(),
            cleanup_inherited: Vec::new(),
            draft_input,
            git_pull_before_new_session: settings.git_pull_before_new_session,
            promote_attention_sessions: settings.promote_attention_sessions,
            keep_awake_while_working: settings.keep_awake_while_working,
            continue_interrupted_sessions: settings.continue_interrupted_sessions,
            usage_counting_enabled: settings.usage_counting_enabled,
            archive_retention_days: settings.archive_retention_days.max(1),
            discard_cleans_up: settings.discard_cleans_up,
            build_folder_places: settings.build_folder_places.clone(),
            place_input,
            last_clean_up: Report::file().and_then(|f| last_clean_up(&Report::read(&f))),
            rest_after_hours: settings.rest_after_hours,
            drawer_park_idle_mins: settings.drawer_park_idle_mins,
            defaults: Settings::default(),
        }
    }

    /// Below Allele: this scope's own cleanup paths, and how many come from
    /// each scope above.
    pub(super) fn set_cleanup_scope(&mut self, own: Vec<String>, inherited: Vec<(String, usize)>) {
        self.cleanup_paths = own;
        self.cleanup_inherited = inherited;
    }

    /// Rows whose value differs from Allele's default, for the nav badge.
    pub(super) fn changed_count(&self) -> usize {
        self.sources().iter().filter(|s| s.is_changed()).count()
    }

    fn sources(&self) -> [Source; 11] {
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
            Source::of_bool(self.discard_cleans_up, d.discard_cleans_up),
            Source::of(&self.build_folder_places, &d.build_folder_places, |d| {
                format!("{} places", d.len())
            }),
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

    /// The row `id` names, built as the pane shows it. `None` for an id this
    /// pane does not own.
    pub(super) fn setting(
        &self,
        id: &str,
        cx: &mut Context<SettingsWindowState>,
    ) -> Option<SettingRow> {
        let [pull, cleanup, carry_on, promote, rest, awake, usage, park, retention, leftovers, places] =
            self.sources();
        let d = &self.defaults;
        let row = match id {
            id if id == PULL.id => bool_row(
                &PULL,
                self.git_pull_before_new_session,
                d.git_pull_before_new_session,
                pull,
                |s| &mut s.git_pull_before_new_session,
                SettingsAction::UpdateGitPullBeforeNewSession,
                cx,
            ),
            id if id == CLEANUP.id => SettingRow::of(&CLEANUP)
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
                })),
            id if id == CONTINUE.id => bool_row(
                &CONTINUE,
                self.continue_interrupted_sessions,
                d.continue_interrupted_sessions,
                carry_on,
                |s| &mut s.continue_interrupted_sessions,
                SettingsAction::UpdateContinueInterrupted,
                cx,
            ),
            id if id == PROMOTE.id => bool_row(
                &PROMOTE,
                self.promote_attention_sessions,
                d.promote_attention_sessions,
                promote,
                |s| &mut s.promote_attention_sessions,
                SettingsAction::UpdatePromoteAttentionSessions,
                cx,
            ),
            id if id == REST.id => ladder_row(
                &REST,
                self.rest_after_hours,
                rest,
                REST_AFTER_HOURS,
                hours,
                |s| &mut s.rest_after_hours,
                d.rest_after_hours,
                SettingsAction::UpdateRestAfterHours,
                cx,
            ),
            id if id == AWAKE.id => bool_row(
                &AWAKE,
                self.keep_awake_while_working,
                d.keep_awake_while_working,
                awake,
                |s| &mut s.keep_awake_while_working,
                SettingsAction::UpdateKeepAwake,
                cx,
            ),
            id if id == USAGE.id => bool_row(
                &USAGE,
                self.usage_counting_enabled,
                d.usage_counting_enabled,
                usage,
                |s| &mut s.usage_counting_enabled,
                SettingsAction::UpdateUsageCounting,
                cx,
            ),
            id if id == PARK.id => ladder_row(
                &PARK,
                self.drawer_park_idle_mins,
                park,
                PARK_IDLE_MINS,
                minutes,
                |s| &mut s.drawer_park_idle_mins,
                d.drawer_park_idle_mins,
                SettingsAction::UpdateDrawerParkIdleMins,
                cx,
            ),
            id if id == LEFTOVERS.id => {
                let row = bool_row(
                    &LEFTOVERS,
                    self.discard_cleans_up,
                    d.discard_cleans_up,
                    leftovers,
                    |s| &mut s.discard_cleans_up,
                    SettingsAction::UpdateDiscardCleansUp,
                    cx,
                );
                match &self.last_clean_up {
                    Some(last) => row.body(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme().text_faint)
                            .child(last.clone()),
                    ),
                    None => row,
                }
            }
            id if id == BUILD_PLACES.id => SettingRow::of(&BUILD_PLACES)
                .body(self.render_build_places(cx))
                .source(places)
                .on_reset(cx.listener(|this, _, _, cx| {
                    this.sessions.set_build_places(Vec::new(), &this.app, cx);
                })),
            id if id == RETENTION.id => self.retention_row(retention, cx),
            _ => return None,
        };
        Some(row)
    }

    pub(super) fn render(&self, cx: &mut Context<SettingsWindowState>) -> impl IntoElement {
        let pane = super::row::pane(
            "sessions-pane",
            "Sessions",
            "How new sessions start, how idle ones fade, and how long discarded ones are kept.",
            super::settings_file_link(cx),
        );
        super::row::spec_groups(pane, SETTINGS, |spec| self.setting(spec.id, cx))
    }

    fn retention_row(&self, source: Source, cx: &mut Context<SettingsWindowState>) -> SettingRow {
        let days_now = self.archive_retention_days;
        let upper = MAX_RETENTION_DAYS_IN_UI.max(days_now);
        SettingRow::of(&RETENTION)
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
        let mut chips = chip_row();
        for (from, n) in &self.cleanup_inherited {
            chips = chips.child(
                div()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(theme().border_subtle)
                    .text_size(px(11.0))
                    .font_family(FONT_MONO)
                    .text_color(theme().text_faint)
                    .child(format!("{n} from {from}")),
            );
        }
        let own_tint = !self.cleanup_inherited.is_empty();
        for (idx, path) in self.cleanup_paths.iter().enumerate() {
            chips = chips.child(path_chip(
                format!("cleanup-remove-{idx}"),
                path,
                own_tint,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.sessions.remove_path(idx, &this.app, cx);
                }),
            ));
        }
        chips.child(add_box(
            "cleanup-add",
            &self.draft_input,
            cx.listener(|this, _, _, cx| {
                let value = this.sessions.draft_input.read(cx).text().to_string();
                this.sessions.commit_draft(value, &this.app, cx);
                this.sessions
                    .draft_input
                    .update(cx, |i, cx| i.set_text_silent("", cx));
            }),
        ))
    }

    fn render_build_places(&self, cx: &mut Context<SettingsWindowState>) -> Div {
        let mut chips = chip_row();
        for (idx, place) in self.build_folder_places.iter().enumerate() {
            chips = chips.child(path_chip(
                format!("build-place-remove-{idx}"),
                place,
                false,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    let mut places = this.sessions.build_folder_places.clone();
                    if idx < places.len() {
                        places.remove(idx);
                    }
                    this.sessions.set_build_places(places, &this.app, cx);
                }),
            ));
        }
        chips.child(add_box(
            "build-place-add",
            &self.place_input,
            cx.listener(|this, _, _, cx| this.sessions.commit_place(&this.app, cx)),
        ))
    }

    fn set_build_places(
        &mut self,
        places: Vec<String>,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        self.build_folder_places = places.clone();
        push(SettingsAction::UpdateBuildFolderPlaces(places), app, cx);
        cx.notify();
    }

    fn commit_place(&mut self, app: &WeakEntity<AppState>, cx: &mut Context<SettingsWindowState>) {
        let place = self.place_input.read(cx).text().trim().to_string();
        self.place_input
            .update(cx, |i, cx| i.set_text_silent("", cx));
        if !place.is_empty() && !self.build_folder_places.contains(&place) {
            let mut places = self.build_folder_places.clone();
            places.push(place);
            self.set_build_places(places, app, cx);
        }
    }
}

/// What the last daily clean-up that found something removed. `None` before
/// the first.
fn last_clean_up(report: &Report) -> Option<String> {
    let n = report.removed.len();
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(report.removed_at);
    (n > 0).then(|| {
        format!(
            "Last clean-up, {}: {n} build folder{}, {} given back",
            relative_time(when),
            if n == 1 { "" } else { "s" },
            human_size(report.bytes()),
        )
    })
}

fn chip_row() -> Div {
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
}

/// A path with an ✕ that takes it off the list.
fn path_chip(
    remove_id: String,
    path: &str,
    own_tint: bool,
    on_remove: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .pl(px(8.0))
        .pr(px(4.0))
        .py(px(2.0))
        .rounded(px(5.0))
        .bg(if own_tint {
            crate::theme::with_alpha(theme().accent, 0.12)
        } else {
            theme().bg_surface
        })
        .border_1()
        .border_color(theme().border_subtle)
        .child(
            div()
                .text_size(px(11.0))
                .font_family(FONT_MONO)
                .text_color(theme().text_primary)
                .child(path.to_string()),
        )
        .child(
            div()
                .id(SharedString::from(remove_id))
                .cursor_pointer()
                .rounded(px(4.0))
                .p(px(2.0))
                .hover(|s| s.bg(theme().bg_raised))
                .child(icon(icons::X, 10.0, theme().text_faint))
                .on_mouse_down(MouseButton::Left, on_remove),
        )
}

/// A field for a path, with an Add button.
fn add_box(
    id: &'static str,
    input: &Entity<TextInput>,
    on_add: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            // `input_frame` grows from a zero basis; give it a width of
            // its own inside the wrapping chip row.
            div().flex().w(px(180.0)).child(input_frame(input.clone())),
        )
        .child(super::row::button(id, "Add", on_add))
}

/// An on/off row whose switch flips the field `field` picks out and pushes
/// `action` with the new value; Reset puts `default` back.
fn bool_row(
    spec: &'static SettingSpec,
    value: bool,
    default: bool,
    source: Source,
    field: fn(&mut SessionsSection) -> &mut bool,
    action: fn(bool) -> SettingsAction,
    cx: &mut Context<SettingsWindowState>,
) -> SettingRow {
    let set =
        move |this: &mut SettingsWindowState, next: bool, cx: &mut Context<SettingsWindowState>| {
            *field(&mut this.sessions) = next;
            push(action(next), &this.app, cx);
        };
    SettingRow::of(spec)
        .control(switch(
            spec.id,
            value,
            cx.listener(move |this, _, _, cx| {
                let next = !*field(&mut this.sessions);
                set(this, next, cx);
            }),
        ))
        .source(source)
        .on_reset(cx.listener(move |this, _, _, cx| set(this, default, cx)))
}

/// A stepper row over the stops in `ladder`; Reset puts `default` back.
#[allow(clippy::too_many_arguments)]
fn ladder_row(
    spec: &'static SettingSpec,
    value: u64,
    source: Source,
    ladder: &'static [u64],
    describe: fn(u64) -> String,
    field: fn(&mut SessionsSection) -> &mut u64,
    default: u64,
    action: fn(u64) -> SettingsAction,
    cx: &mut Context<SettingsWindowState>,
) -> SettingRow {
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
    SettingRow::of(spec)
        .new_here()
        .control(stepper(
            spec.id,
            describe(value),
            value > lowest,
            value < highest,
            cx.listener(step(false)),
            cx.listener(step(true)),
        ))
        .source(source)
        .on_reset(cx.listener(move |this, _, _, cx| set(this, default, cx)))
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
    use super::{
        hours, last_clean_up, minutes, relative_time, Report, Settings, PARK_IDLE_MINS,
        REST_AFTER_HOURS,
    };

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

    #[test]
    fn the_last_clean_up_says_how_many_and_how_much() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let one = crate::clone::leftovers::Leftover {
            folder: "/b/00/1".into(),
            workspace: "/s/bakery/aaaa".into(),
            bytes: 3 * 1024 * 1024 * 1024,
        };
        let mut report = Report {
            looked_at: now,
            ..Report::default()
        };
        assert_eq!(last_clean_up(&report), None);
        report.removed_at = now - 3 * 24 * 60 * 60 - 60;
        report.removed = vec![one.clone()];
        let ago = relative_time(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(report.removed_at),
        );
        assert_eq!(
            last_clean_up(&report),
            Some(format!(
                "Last clean-up, {ago}: 1 build folder, 3.0 GB given back"
            ))
        );
        report.removed.push(one);
        assert_eq!(
            last_clean_up(&report),
            Some(format!(
                "Last clean-up, {ago}: 2 build folders, 6.0 GB given back"
            ))
        );
    }
}
