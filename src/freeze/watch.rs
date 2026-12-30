//! Looks for the signs of a freeze and tells the user (DEV-2077). What they
//! mean is decided in [`super`].

use std::time::{Duration, Instant};

use gpui::*;

use super::{Alert, Freeze, COUNT_SPAN};
use crate::app_state::AppState;
use crate::notifications::{Notice, Target};
use crate::session::SessionStatus;
use crate::theme::theme;

const POLL: Duration = Duration::from_secs(5);

/// One per process: the Mac freezes, not a window.
#[derive(Default)]
struct Live(Freeze);

impl Global for Live {}

/// Whether sessions that start by themselves should wait.
pub(crate) fn holds(cx: &App) -> bool {
    cx.try_global::<Live>().is_some_and(|live| live.0.holds())
}

/// Look for the life of the app. Started once at launch. A timer, not the
/// render tick, which stops when the display sleeps.
pub(crate) fn spawn(cx: &mut App) {
    cx.spawn(async move |cx| loop {
        let macos = crate::platform::global().permissions.clone();
        let question = cx
            .background_executor()
            .spawn({
                let macos = macos.clone();
                async move { macos.question_open() }
            })
            .await;
        if cx.update(|cx| look(question, Instant::now(), cx)) {
            cx.spawn(async move |cx| {
                let checks = cx
                    .background_executor()
                    .spawn(async move { macos.checks_in_last(COUNT_SPAN) })
                    .await;
                cx.update(|cx| counted(checks, Instant::now(), cx));
            })
            .detach();
        }
        cx.background_executor().timer(POLL).await;
    })
    .detach();
}

/// One look. Returns whether permission checks should be counted now.
fn look(question: bool, now: Instant, cx: &mut App) -> bool {
    let mut working = Vec::new();
    for window in crate::open_windows::states(cx) {
        let _ = window.read_with(cx, |state: &AppState, _| {
            for session in state.projects.iter().flat_map(|p| &p.sessions) {
                if session.status == SessionStatus::Running {
                    working.push((session.id.clone(), session.last_active));
                }
            }
        });
    }
    change(cx, |freeze| freeze.look(question, &working, now));
    cx.default_global::<Live>().0.start_count(now)
}

fn counted(checks: Option<usize>, now: Instant, cx: &mut App) {
    if checks.is_none() {
        tracing::warn!("freeze: could not count macOS's permission checks");
    }
    change(cx, |freeze| freeze.counted(checks, now));
}

/// Change what is known, announce what is new, and redraw if it shows.
fn change(cx: &mut App, f: impl FnOnce(&mut Freeze) -> Option<Alert>) {
    let freeze = &mut cx.default_global::<Live>().0;
    let before = (freeze.alert(), freeze.holds());
    let new = f(freeze);
    let after = (freeze.alert(), freeze.holds());
    if before == after {
        return;
    }
    tracing::info!("freeze: alert {:?}, holds starts: {}", after.0, after.1);
    for (i, window) in crate::open_windows::states(cx).into_iter().enumerate() {
        let _ = window.update(cx, |state: &mut AppState, cx| {
            // The most recent window speaks for all of them.
            if let Some(alert) = new.filter(|_| i == 0) {
                if state.user_settings.notifications_enabled {
                    notice(alert).post(&*state.platform.notifier);
                }
            }
            cx.notify();
        });
    }
}

fn notice(alert: Alert) -> Notice {
    Notice {
        title: alert.title().to_string(),
        subtitle: String::new(),
        body: alert.body(),
        target: Target::Freeze,
    }
}

/// The main-window banner, while something is wrong.
pub(crate) fn render_banner(cx: &mut Context<AppState>) -> Option<Div> {
    let alert = cx.try_global::<Live>()?.0.alert()?;
    Some(
        div()
            .w_full()
            .flex_shrink_0()
            .px(px(16.0))
            .py(px(10.0))
            .bg(theme().tint_warning_soft)
            .border_b_1()
            .border_color(theme().warning)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(13.0))
                    .text_color(theme().text_primary)
                    .child(format!(
                        "{}. {} Until it is over, sessions that start by themselves wait.",
                        alert.title(),
                        alert.body()
                    )),
            )
            .child(
                div()
                    .id("freeze-start-anyway-btn")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(theme().accent)
                    .text_size(px(11.0))
                    .text_color(theme().text_on_accent)
                    .child("Start them anyway")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_: &mut AppState, _, _, cx| {
                            // Not from inside this window's own update.
                            cx.defer(dismiss);
                        }),
                    ),
            ),
    )
}

fn dismiss(cx: &mut App) {
    change(cx, |freeze| {
        freeze.dismiss();
        None
    });
}

/// Put the app in a freeze, or out of it, for a test elsewhere.
#[cfg(test)]
pub(crate) fn set_for_test(question: bool, cx: &mut App) {
    look(question, Instant::now(), cx);
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
