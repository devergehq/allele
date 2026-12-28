//! Animations that never end, such as the mark of a working session.
//!
//! GPUI's `Animation::repeat` asks for a new frame on every display frame, and
//! one new frame lays out and paints the whole window. One pulsing dot was
//! enough to use most of a core for as long as any session ran (DEV-2081).
//!
//! Here all of them move together, [`STEPS_PER_SECOND`] times a second, on one
//! timer. A view asks for its next step only while it is being drawn. macOS
//! asks a covered or hidden window for no frames, so there the clock stops by
//! itself, and the first frame after it starts it again.
//!
//! `tests/architecture.rs` refuses `.repeat()` anywhere in `src/`.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use gpui::{
    percentage, pulsating_between, App, EntityId, Global, IntoElement, RenderOnce, Styled, Svg,
    Transformation, Window,
};

/// Every step redraws the window, so this number is what the animations cost.
pub const STEPS_PER_SECOND: u32 = 8;

const STEP: Duration = Duration::from_millis(1000 / STEPS_PER_SECOND as u64);
const BREATH: Duration = Duration::from_millis(2200);

/// `mark`, turning once in `turn`.
pub fn turning(mark: Svg, turn: Duration) -> Moving {
    Moving {
        mark,
        motion: Motion::Turn(turn),
    }
}

/// `mark`, fading out and in again.
pub fn breathing(mark: Svg) -> Moving {
    Moving {
        mark,
        motion: Motion::Breathe,
    }
}

enum Motion {
    Turn(Duration),
    Breathe,
}

#[derive(IntoElement)]
pub struct Moving {
    mark: Svg,
    motion: Motion,
}

impl RenderOnce for Moving {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let shown = next_step(window.current_view(), cx);
        match self.motion {
            Motion::Turn(turn) => self
                .mark
                .with_transformation(Transformation::rotate(percentage(phase(shown, turn)))),
            Motion::Breathe => self
                .mark
                .opacity(pulsating_between(0.35, 1.0)(phase(shown, BREATH))),
        }
    }
}

struct Clock {
    start: Instant,
    /// The views drawn since the last step. Only they are drawn again.
    waiting: HashSet<EntityId>,
    /// A timer runs exactly while somebody waits.
    ticking: bool,
}

impl Global for Clock {}

/// Draw `view` again at the next step. Returns the time to show now, which is
/// a whole number of steps, so a redraw for another reason moves nothing.
fn next_step(view: EntityId, cx: &mut App) -> Duration {
    let now = cx.background_executor().now();
    if !cx.has_global::<Clock>() {
        cx.set_global(Clock {
            start: now,
            waiting: HashSet::new(),
            ticking: false,
        });
    }
    let clock = cx.global_mut::<Clock>();
    clock.waiting.insert(view);
    let elapsed = now.saturating_duration_since(clock.start);
    let shown = last_step(elapsed);
    if !std::mem::replace(&mut clock.ticking, true) {
        let wait = shown + STEP - elapsed;
        cx.spawn(async move |cx| {
            cx.background_executor().timer(wait).await;
            cx.update(|cx| {
                let clock = cx.global_mut::<Clock>();
                clock.ticking = false;
                for view in std::mem::take(&mut clock.waiting) {
                    cx.notify(view);
                }
            });
        })
        .detach();
    }
    shown
}

fn last_step(elapsed: Duration) -> Duration {
    STEP * (elapsed.as_millis() / STEP.as_millis()) as u32
}

/// How far `shown` is through its current round of `round`, from 0 to 1.
fn phase(shown: Duration, round: Duration) -> f32 {
    (shown.as_millis() % round.as_millis()) as f32 / round.as_millis() as f32
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui::{
        div, Context, IntoElement, ParentElement, Render, Styled, TestAppContext, Window,
        WindowHandle,
    };

    use super::{breathing, phase, turning, Clock, STEP, STEPS_PER_SECOND};
    use crate::icon::{icon, name};

    struct Marks {
        moving: bool,
        draws: Rc<Cell<u32>>,
    }

    impl Render for Marks {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.draws.set(self.draws.get() + 1);
            let mark = || icon(name::LOADER, 12.0, gpui::red());
            div().size_full().children(self.moving.then(|| {
                div()
                    .child(turning(mark(), Duration::from_millis(1400)))
                    .child(breathing(mark()))
                    .child(breathing(mark()))
            }))
        }
    }

    fn open(cx: &mut TestAppContext) -> (WindowHandle<Marks>, Rc<Cell<u32>>) {
        let draws = Rc::new(Cell::new(0));
        let window = cx.add_window(|_, _| Marks {
            moving: true,
            draws: draws.clone(),
        });
        cx.run_until_parked();
        draws.set(0);
        (window, draws)
    }

    /// Step by step, because a timer that is started late only counts from then.
    fn a_second_passes(cx: &mut TestAppContext) {
        for _ in 0..STEPS_PER_SECOND {
            cx.executor().advance_clock(STEP);
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn many_marks_draw_the_window_once_a_step(cx: &mut TestAppContext) {
        let (_window, draws) = open(cx);
        a_second_passes(cx);
        assert_eq!(draws.get(), STEPS_PER_SECOND);
    }

    #[gpui::test]
    fn two_windows_share_one_timer(cx: &mut TestAppContext) {
        let (_a, a_draws) = open(cx);
        let (_b, b_draws) = open(cx);
        a_draws.set(0);
        a_second_passes(cx);
        assert_eq!(
            (a_draws.get(), b_draws.get()),
            (STEPS_PER_SECOND, STEPS_PER_SECOND)
        );
    }

    /// The same as a window macOS asks for no frames: nothing draws the mark.
    #[gpui::test]
    fn the_clock_stops_when_no_mark_is_drawn(cx: &mut TestAppContext) {
        let (window, draws) = open(cx);
        window
            .update(cx, |marks, _, cx| {
                marks.moving = false;
                cx.notify();
            })
            .unwrap();
        a_second_passes(cx);
        draws.set(0);
        a_second_passes(cx);
        assert_eq!(draws.get(), 0);
        cx.update(|cx| assert!(!cx.global::<Clock>().ticking));

        window
            .update(cx, |marks, _, cx| {
                marks.moving = true;
                cx.notify();
            })
            .unwrap();
        draws.set(0);
        a_second_passes(cx);
        assert_eq!(draws.get(), STEPS_PER_SECOND, "it starts again");
    }

    #[test]
    fn every_step_shows_a_different_picture() {
        let turn = Duration::from_millis(1400);
        for n in 0..100 {
            assert_ne!(phase(STEP * n, turn), phase(STEP * (n + 1), turn));
        }
        assert_eq!(phase(turn, turn), 0.0);
    }
}
