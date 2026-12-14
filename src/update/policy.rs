//! When it is safe to restart, and when to ask (DEV-1494).
//!
//! Quitting kills every PTY. Sessions come back by cold resume, so a session
//! that is idle, finished, suspended or showing a response loses nothing. One
//! that is working, or blocked on a permission prompt, would be cut off.

use std::time::{Duration, Instant};

use crate::session::SessionStatus;

/// How long "Later" holds the prompt back when no session goes busy and idle
/// again in the meantime.
pub(crate) const SNOOZE: Duration = Duration::from_secs(4 * 60 * 60);

/// Whether restarting now would cut a session off.
pub(crate) fn is_busy(status: SessionStatus) -> bool {
    match status {
        SessionStatus::Running | SessionStatus::AwaitingInput => true,
        SessionStatus::Idle
        | SessionStatus::Done
        | SessionStatus::Suspended
        | SessionStatus::ResponseReady => false,
    }
}

/// How many of `statuses` are busy.
pub(crate) fn busy_count(statuses: impl IntoIterator<Item = SessionStatus>) -> usize {
    statuses.into_iter().filter(|s| is_busy(*s)).count()
}

/// What "Quit and update" does, given how many sessions are busy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForceStep {
    /// Nothing would be cut off: quit and update straight away.
    QuitNow,
    /// Say how many sessions will be interrupted, and wait for a yes.
    Confirm(usize),
}

pub(crate) fn force_step(busy: usize) -> ForceStep {
    if busy == 0 {
        ForceStep::QuitNow
    } else {
        ForceStep::Confirm(busy)
    }
}

/// The confirmation shown before "Quit and update" interrupts sessions.
pub(crate) fn interrupt_text(busy: usize) -> String {
    if busy == 1 {
        "1 session is working and will be interrupted. It resumes after the update.".to_string()
    } else {
        format!(
            "{busy} sessions are working and will be interrupted. They resume after the update."
        )
    }
}

/// "Later" on the prompt: held until a session has been busy and gone idle
/// again, or until [`SNOOZE`] has passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Snooze {
    at: Instant,
    seen_busy: bool,
}

/// Decides when the "Update now?" prompt is shown.
#[derive(Debug, Default, Clone)]
pub(crate) struct PromptPolicy {
    snooze: Option<Snooze>,
}

impl PromptPolicy {
    /// Fold in how many sessions are busy right now. Called on every tick.
    pub(crate) fn observe(&mut self, busy: usize, now: Instant) {
        let Some(snooze) = self.snooze.as_mut() else {
            return;
        };
        if now.saturating_duration_since(snooze.at) >= SNOOZE {
            self.snooze = None;
        } else if busy > 0 {
            snooze.seen_busy = true;
        } else if snooze.seen_busy {
            // Busy and then idle again: a natural pause worth asking in.
            self.snooze = None;
        }
    }

    /// Whether to show the prompt.
    pub(crate) fn should_show(&self, staged: bool, busy: usize) -> bool {
        staged && busy == 0 && self.snooze.is_none()
    }

    /// The user chose "Later".
    pub(crate) fn later(&mut self, now: Instant) {
        self.snooze = Some(Snooze {
            at: now,
            seen_busy: false,
        });
    }

    /// The user asked for the prompt (the "Update ready" pill).
    pub(crate) fn unsnooze(&mut self) {
        self.snooze = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [SessionStatus; 6] = [
        SessionStatus::Running,
        SessionStatus::Idle,
        SessionStatus::Done,
        SessionStatus::Suspended,
        SessionStatus::AwaitingInput,
        SessionStatus::ResponseReady,
    ];

    #[test]
    fn only_working_and_blocked_sessions_are_busy() {
        let busy: Vec<_> = ALL.into_iter().filter(|s| is_busy(*s)).collect();
        assert_eq!(
            busy,
            vec![SessionStatus::Running, SessionStatus::AwaitingInput]
        );
        assert_eq!(busy_count(ALL), 2);
        assert_eq!(busy_count([]), 0);
    }

    #[test]
    fn quit_and_update_confirms_only_when_something_is_busy() {
        assert_eq!(force_step(0), ForceStep::QuitNow);
        assert_eq!(force_step(3), ForceStep::Confirm(3));
    }

    #[test]
    fn the_interrupt_text_counts_the_sessions() {
        assert_eq!(
            interrupt_text(2),
            "2 sessions are working and will be interrupted. They resume after the update."
        );
        assert!(interrupt_text(1).starts_with("1 session is working"));
    }

    #[test]
    fn the_prompt_shows_only_with_an_update_staged_and_nothing_busy() {
        let p = PromptPolicy::default();
        assert!(p.should_show(true, 0));
        assert!(!p.should_show(true, 1));
        assert!(!p.should_show(false, 0));
    }

    #[test]
    fn later_hides_the_prompt_while_nothing_changes() {
        let t0 = Instant::now();
        let mut p = PromptPolicy::default();
        p.later(t0);
        for minutes in [1, 30, 60, 239] {
            p.observe(0, t0 + Duration::from_secs(minutes * 60));
            assert!(!p.should_show(true, 0), "{minutes}m: it never nags");
        }
    }

    #[test]
    fn later_ends_when_a_session_has_been_busy_and_gone_idle_again() {
        let t0 = Instant::now();
        let mut p = PromptPolicy::default();
        p.later(t0);
        p.observe(1, t0 + Duration::from_secs(60));
        assert!(!p.should_show(true, 1), "still busy");
        p.observe(1, t0 + Duration::from_secs(120));
        p.observe(0, t0 + Duration::from_secs(180));
        assert!(p.should_show(true, 0), "busy, then idle: ask again");
    }

    #[test]
    fn later_ends_after_four_hours() {
        let t0 = Instant::now();
        let mut p = PromptPolicy::default();
        p.later(t0);
        p.observe(0, t0 + SNOOZE);
        assert!(p.should_show(true, 0));
    }

    #[test]
    fn four_hours_passing_while_busy_still_waits_for_idle() {
        let t0 = Instant::now();
        let mut p = PromptPolicy::default();
        p.later(t0);
        p.observe(2, t0 + SNOOZE);
        assert!(
            !p.should_show(true, 2),
            "never restarts over a busy session"
        );
        p.observe(0, t0 + SNOOZE + Duration::from_secs(1));
        assert!(p.should_show(true, 0));
    }

    #[test]
    fn the_pill_brings_the_prompt_back() {
        let mut p = PromptPolicy::default();
        p.later(Instant::now());
        p.unsnooze();
        assert!(p.should_show(true, 0));
    }
}
