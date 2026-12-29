//! Sessions a quit cut off mid-task carry on by themselves once they are back
//! (DEV-1499).
//!
//! DEV-1449 reopens them waiting: "interrupted by quit · waiting for you".
//! With a handful that is fine; with twenty, every update or restart ends in
//! typing "continue" twenty times. Now, once a reopened session's agent is up
//! (its SessionStart hook has fired), Allele sends it one prompt,
//! [`PROMPT`], through the same send-and-confirm path the control socket's
//! `sessions_prompt` uses — never a second way of writing to the PTY.
//!
//! This file has no GPUI in it: whether a quit asks for it, which sessions
//! qualify, the queue that sends three at a time, and what a send's answer
//! means. `ui.rs` drives it.
//!
//! ## The rules
//!
//! - **Which sessions.** Only those reopened with the `interrupted_by_quit`
//!   mark: the agent was working (`Running`) or on a permission prompt
//!   (`AwaitingInput`) at quit. ★, idle, ended and paused sessions are never
//!   pushed here ([`super::was_mid_task`]).
//! - **At most once.** A session is prompted at most once per launch. A send
//!   that may have typed anything is never repeated; only a refusal from the
//!   gate, which types nothing, is tried again, and only for
//!   [`READY_TIMEOUT`] after the session started reopening.
//! - **Not all at once.** At most [`MAX_SENDING`] sends are in flight; the
//!   next goes as one finishes (its session started on the prompt, or the
//!   send gave up).
//! - **You first.** A session you type into, or prompt yourself, before its
//!   turn comes is skipped ([`Qualifies`]).
//! - **No crash loop.** If Allele went down within [`CRASH_WINDOW`] of
//!   carrying sessions on, the next launch carries none on (DEV-1501), so a
//!   session whose work takes Allele down is not prompted straight back
//!   into it. One launch only; see [`crash_loop_suspected`].
//! - **Not into a freeze.** While macOS stands still over a permission question
//!   nothing is sent; it goes on by itself afterwards ([`crate::freeze`]).
//! - **Your choice.** The setting *Continue interrupted sessions after a
//!   restart*, on by default, and a tick on the ⌘Q banner for one quit.
//!   Quit and update always continues, because its confirmation promises the
//!   sessions resume. See [`quit_choice`] and [`launch_choice`].

use std::time::{Duration, Instant, SystemTime};

use super::ReopenRecord;
use crate::dispatch::protocol::{ErrorCode, Response};

/// What each interrupted session is sent.
pub const PROMPT: &str = crate::stream::CARRY_ON;

/// How many sends may be in flight at once.
pub const MAX_SENDING: usize = 3;

/// How long after a session starts reopening it may take to be ready for its
/// prompt. The same two minutes `sessions_prompt` gives a cold agent before it
/// calls the session stuck on a startup dialog; past it, the session is left
/// waiting for you as before.
pub const READY_TIMEOUT: Duration = Duration::from_secs(120);

/// How long to wait before asking again after the gate refused a send that
/// typed nothing (the agent's input editor not drawn yet, say).
pub const RETRY_AFTER: Duration = Duration::from_secs(2);

/// What the ⌘Q banner records for this quit: the tick if it was touched
/// during this run, otherwise the setting.
///
/// Not remembered across quits, unlike the reopen tick: the tick is "just
/// this once"; the lasting choice is the setting.
pub fn quit_choice(setting: bool, tick: Option<bool>) -> bool {
    tick.unwrap_or(setting)
}

/// Whether this launch continues the batch it reopens.
///
/// `recorded` is what the last quit wrote: the banner's answer, or `true` for
/// Quit and update. `None` — a force quit or crash, which never asked, or a
/// record written before DEV-1499 — falls back to the setting.
///
/// `crash_loop` ([`crash_loop_suspected`]) overrides both: a session whose
/// work took Allele down is not carried straight back into it (DEV-1501).
pub fn launch_choice(recorded: Option<bool>, setting: bool, crash_loop: bool) -> bool {
    !crash_loop && recorded.unwrap_or(setting)
}

/// How long after carrying sessions on a crash still counts against them
/// (DEV-1501).
pub const CRASH_WINDOW: Duration = Duration::from_secs(120);

/// Whether the last run went down soon after carrying sessions on: no
/// orderly-quit record, and its carry-on mark still on disk. That launch
/// reopens the interrupted sessions marked but waiting, rather than prompting
/// them into the same crash again.
///
/// One launch only: the launch rewrites the record without the mark, and a
/// launch that skipped carry-on never writes one.
pub fn crash_loop_suspected(record: Option<&ReopenRecord>) -> bool {
    record.is_some_and(|r| r.quit.is_none() && r.carried_on_at.is_some())
}

/// The carry-on mark as it stands at `now`: gone once [`CRASH_WINDOW`] has
/// passed since it was written. A clock that went backwards keeps it until
/// the window has passed by the new clock.
pub fn mark_after(at: Option<SystemTime>, now: SystemTime) -> Option<SystemTime> {
    at.filter(|t| {
        now.duration_since(*t)
            .map_or(true, |age| age < CRASH_WINDOW)
    })
}

/// Whether a session waiting for its prompt still wants it. The driver asks
/// before every send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Qualifies {
    /// Still marked "interrupted by quit". The mark clears when the session
    /// works again — your prompt, a tool, a turn ending — or stops.
    pub interrupted: bool,
    /// Someone has pressed a key in the session's terminal since it was
    /// reopened. Their half-typed message must not be sent with ours.
    pub typed: bool,
}

impl Qualifies {
    fn ok(self) -> bool {
        self.interrupted && !self.typed
    }
}

/// What a send's answer means for the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The session started on the prompt.
    Prompted,
    /// The gate refused before typing anything. Safe to ask again.
    NotYet,
    /// Anything else: typed and unconfirmed, or gone. Never
    /// sent again.
    GaveUp,
}

/// Read a `sessions_prompt` answer.
///
/// The gate's own refusals are tried again, because it gives them before
/// writing a byte: still starting, input box not drawn, a turn already
/// running. `session_awaiting_person` is one of them (DEV-1805). A box being
/// drawn shows for an instant without its cursor, which reads as a menu, and a
/// real menu may be closed within [`READY_TIMEOUT`].
/// `prompt_delivery_unconfirmed` means the text *was* typed, so sending again
/// could submit it twice.
pub fn outcome(response: &Response) -> Outcome {
    match response {
        Response::Prompted { .. } => Outcome::Prompted,
        Response::Error {
            code:
                ErrorCode::SessionBusy | ErrorCode::SessionNotLive | ErrorCode::SessionAwaitingPerson,
            ..
        } => Outcome::NotYet,
        _ => Outcome::GaveUp,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Reopening; its agent has not said SessionStart yet.
    Starting,
    /// Agent up; waiting for a free slot (or for `RETRY_AFTER` to pass).
    Ready { not_before: Instant },
    /// A send is in flight.
    Sending,
    /// Prompted, skipped, or given up on.
    Done,
}

#[derive(Debug, Clone)]
struct Job {
    id: String,
    phase: Phase,
    /// When it started reopening; `READY_TIMEOUT` counts from here.
    since: Instant,
}

/// The interrupted sessions to continue this launch, sent at most
/// [`MAX_SENDING`] at a time.
#[derive(Debug, Clone, Default)]
pub struct CarryOn {
    jobs: Vec<Job>,
}

impl CarryOn {
    /// A session marked interrupted has started reopening. A session already
    /// seen this launch is not added again: at most once.
    pub fn push(&mut self, id: &str, now: Instant) {
        if self.jobs.iter().any(|j| j.id == id) {
            return;
        }
        self.jobs.push(Job {
            id: id.to_string(),
            phase: Phase::Starting,
            since: now,
        });
    }

    /// Its SessionStart has fired.
    pub fn agent_up(&mut self, id: &str, now: Instant) {
        if let Some(j) = self.job_mut(id) {
            if j.phase == Phase::Starting {
                j.phase = Phase::Ready { not_before: now };
            }
        }
    }

    /// Nothing is sent for now (DEV-2077): the wait does not count against
    /// [`READY_TIMEOUT`].
    pub fn postpone(&mut self, now: Instant) {
        for j in &mut self.jobs {
            if matches!(j.phase, Phase::Starting | Phase::Ready { .. }) {
                j.since = now;
            }
        }
    }

    /// Drop every waiting session that no longer qualifies. A send already
    /// in flight is left to finish: its bytes may be on their way.
    pub fn sweep(&mut self, mut check: impl FnMut(&str) -> Qualifies) {
        for j in &mut self.jobs {
            if matches!(j.phase, Phase::Starting | Phase::Ready { .. }) && !check(&j.id).ok() {
                j.phase = Phase::Done;
            }
        }
    }

    /// Give up on sessions that were not ready for their prompt in time.
    pub fn expire(&mut self, now: Instant) {
        for j in &mut self.jobs {
            if matches!(j.phase, Phase::Starting | Phase::Ready { .. })
                && now.saturating_duration_since(j.since) >= READY_TIMEOUT
            {
                j.phase = Phase::Done;
            }
        }
    }

    fn sending(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| j.phase == Phase::Sending)
            .count()
    }

    /// The next session to prompt, if a slot is free. Marks it sending.
    pub fn take_next(&mut self, now: Instant) -> Option<String> {
        if self.sending() >= MAX_SENDING {
            return None;
        }
        let j = self
            .jobs
            .iter_mut()
            .find(|j| matches!(j.phase, Phase::Ready { not_before } if not_before <= now))?;
        j.phase = Phase::Sending;
        Some(j.id.clone())
    }

    /// A send has answered.
    pub fn answered(&mut self, id: &str, outcome: Outcome, now: Instant) {
        let Some(j) = self.job_mut(id) else {
            return;
        };
        if j.phase != Phase::Sending {
            return;
        }
        j.phase = match outcome {
            Outcome::NotYet if now.saturating_duration_since(j.since) < READY_TIMEOUT => {
                Phase::Ready {
                    not_before: now + RETRY_AFTER,
                }
            }
            _ => Phase::Done,
        };
    }

    /// Still to be prompted: the sidebar reads "continuing after restart"
    /// rather than "waiting for you".
    pub fn is_pending(&self, id: &str) -> bool {
        self.jobs
            .iter()
            .any(|j| j.id == id && j.phase != Phase::Done)
    }

    /// The sessions not yet settled, for the driver to look at.
    pub fn pending_ids(&self) -> Vec<String> {
        self.jobs
            .iter()
            .filter(|j| j.phase != Phase::Done)
            .map(|j| j.id.clone())
            .collect()
    }

    /// Nothing left to send; the driver can stop looking.
    pub fn is_finished(&self) -> bool {
        self.jobs.iter().all(|j| j.phase == Phase::Done)
    }

    fn job_mut(&mut self, id: &str) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::protocol::{InterruptedSession, SessionState};

    const YES: Qualifies = Qualifies {
        interrupted: true,
        typed: false,
    };

    fn ready(ids: &[&str], now: Instant) -> CarryOn {
        let mut c = CarryOn::default();
        for id in ids {
            c.push(id, now);
            c.agent_up(id, now);
        }
        c
    }

    fn drain(c: &mut CarryOn, now: Instant) -> Vec<String> {
        std::iter::from_fn(|| c.take_next(now)).collect()
    }

    // --- the setting and the per-quit tick ---

    #[test]
    fn the_quit_banner_records_the_setting_unless_the_tick_was_touched() {
        assert!(quit_choice(true, None));
        assert!(!quit_choice(false, None));
        assert!(!quit_choice(true, Some(false)), "one quit opts out");
        assert!(quit_choice(false, Some(true)), "or in");
    }

    #[test]
    fn a_launch_follows_the_quit_and_falls_back_to_the_setting() {
        // Quit and update records true whatever the setting says.
        assert!(launch_choice(Some(true), false, false));
        assert!(!launch_choice(Some(false), true, false));
        // A crash never asked; an older record never wrote it.
        assert!(launch_choice(None, true, false));
        assert!(!launch_choice(None, false, false));
    }

    // --- the crash-loop guard (DEV-1501) ---

    fn crashed_with_mark(at: Option<SystemTime>) -> ReopenRecord {
        ReopenRecord {
            carried_on_at: at,
            ..ReopenRecord::default()
        }
    }

    #[test]
    fn a_crash_soon_after_carrying_on_skips_carry_on() {
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        // Still on disk when Allele went down, a minute after the prompts.
        let mark = mark_after(Some(t0), t0 + Duration::from_secs(60));
        let record = crashed_with_mark(mark);
        assert!(crash_loop_suspected(Some(&record)));
        // Whatever the setting says, and with no quit to have asked.
        assert!(!launch_choice(
            None,
            true,
            crash_loop_suspected(Some(&record))
        ));
    }

    #[test]
    fn the_guard_lasts_one_launch() {
        // The guarded launch writes its record without the mark, and sends
        // no prompt to write a new one. If it crashes too, the launch after
        // carries on as normal.
        let after_guarded_launch = crashed_with_mark(None);
        assert!(!crash_loop_suspected(Some(&after_guarded_launch)));
        assert!(launch_choice(None, true, false));
    }

    #[test]
    fn a_clean_quit_is_unaffected() {
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        // A ⌘Q or Quit and update right after carrying on: the quit record
        // says it was not a crash (and the quit clears the mark anyway).
        let record = ReopenRecord {
            quit: Some(super::super::Batch {
                carry_on: Some(true),
                ..Default::default()
            }),
            carried_on_at: Some(t0),
            ..ReopenRecord::default()
        };
        assert!(!crash_loop_suspected(Some(&record)));
        assert!(launch_choice(Some(true), false, false));
    }

    #[test]
    fn a_crash_after_the_window_still_carries_on() {
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(
            mark_after(Some(t0), t0 + CRASH_WINDOW - Duration::from_secs(1)),
            Some(t0)
        );
        let mark = mark_after(Some(t0), t0 + CRASH_WINDOW);
        assert_eq!(mark, None, "cleared before the crash");
        let record = crashed_with_mark(mark);
        assert!(!crash_loop_suspected(Some(&record)));
        assert!(launch_choice(None, true, false));
    }

    #[test]
    fn no_record_and_an_older_record_suspect_nothing() {
        assert!(!crash_loop_suspected(None));
        assert!(!crash_loop_suspected(Some(&ReopenRecord::default())));
    }

    // --- the queue ---

    #[test]
    fn time_in_a_freeze_does_not_use_up_the_two_minutes() {
        let start = Instant::now();
        let mut c = ready(&["a"], start);
        let after = start + READY_TIMEOUT * 5;
        c.postpone(after);
        c.expire(after);
        assert_eq!(c.take_next(after), Some("a".to_string()));
        // One already being sent is not touched.
        c.postpone(after);
        assert_eq!(c.sending(), 1);
    }

    #[test]
    fn nothing_is_sent_before_the_agent_is_up() {
        let now = Instant::now();
        let mut c = CarryOn::default();
        c.push("a", now);
        assert_eq!(c.take_next(now), None);
        assert!(c.is_pending("a"));
        c.agent_up("a", now);
        assert_eq!(c.take_next(now), Some("a".into()));
    }

    #[test]
    fn no_more_than_three_are_sent_at_once() {
        let now = Instant::now();
        let mut c = ready(&["a", "b", "c", "d", "e"], now);
        assert_eq!(drain(&mut c, now), ["a", "b", "c"]);
        // One starts on its prompt: exactly one more goes.
        c.answered("b", Outcome::Prompted, now);
        assert_eq!(drain(&mut c, now), ["d"]);
        c.answered("a", Outcome::GaveUp, now);
        assert_eq!(drain(&mut c, now), ["e"]);
    }

    #[test]
    fn a_session_is_prompted_at_most_once() {
        let now = Instant::now();
        let mut c = ready(&["a"], now);
        assert_eq!(c.take_next(now), Some("a".into()));
        c.answered("a", Outcome::Prompted, now);
        assert!(!c.is_pending("a"));
        // Its SessionStart again (a /clear), or a second reopen push.
        c.push("a", now);
        c.agent_up("a", now);
        assert_eq!(c.take_next(now), None);
        assert!(c.is_finished());
    }

    #[test]
    fn a_send_that_may_have_typed_is_never_repeated() {
        let now = Instant::now();
        let mut c = ready(&["a"], now);
        c.take_next(now);
        c.answered("a", Outcome::GaveUp, now);
        assert_eq!(c.take_next(now + RETRY_AFTER * 10), None);
        assert!(c.is_finished());
    }

    #[test]
    fn a_refusal_that_typed_nothing_is_tried_again_after_a_pause() {
        let now = Instant::now();
        let mut c = ready(&["a"], now);
        c.take_next(now);
        c.answered("a", Outcome::NotYet, now);
        assert_eq!(c.take_next(now), None, "not in a loop");
        assert!(c.is_pending("a"));
        assert_eq!(c.take_next(now + RETRY_AFTER), Some("a".into()));
    }

    #[test]
    fn retries_stop_when_the_session_has_had_its_time() {
        let t0 = Instant::now();
        let mut c = ready(&["a"], t0);
        c.take_next(t0);
        c.answered("a", Outcome::NotYet, t0 + READY_TIMEOUT);
        assert!(c.is_finished());
    }

    #[test]
    fn a_session_whose_agent_never_comes_up_is_given_up_on() {
        let t0 = Instant::now();
        let mut c = CarryOn::default();
        c.push("a", t0);
        c.expire(t0 + READY_TIMEOUT - Duration::from_millis(1));
        assert!(c.is_pending("a"));
        c.expire(t0 + READY_TIMEOUT);
        assert!(!c.is_pending("a"));
        // A late SessionStart does not bring it back.
        c.agent_up("a", t0 + READY_TIMEOUT);
        assert_eq!(c.take_next(t0 + READY_TIMEOUT), None);
    }

    #[test]
    fn a_send_in_flight_is_not_expired_or_swept() {
        let t0 = Instant::now();
        let mut c = ready(&["a"], t0);
        c.take_next(t0);
        c.expire(t0 + READY_TIMEOUT * 2);
        c.sweep(|_| Qualifies {
            interrupted: false,
            typed: true,
        });
        assert!(c.is_pending("a"), "its answer settles it");
        c.answered("a", Outcome::Prompted, t0);
        assert!(c.is_finished());
    }

    // --- you first ---

    #[test]
    fn a_session_you_type_into_first_is_skipped() {
        let now = Instant::now();
        let mut c = ready(&["a", "b"], now);
        c.sweep(|id| Qualifies {
            interrupted: true,
            typed: id == "a",
        });
        assert!(!c.is_pending("a"));
        assert_eq!(drain(&mut c, now), ["b"]);
    }

    #[test]
    fn a_session_you_prompted_first_is_skipped() {
        let now = Instant::now();
        let mut c = CarryOn::default();
        c.push("a", now);
        // Your prompt cleared the mark before its agent even said Start.
        c.sweep(|_| Qualifies {
            interrupted: false,
            typed: false,
        });
        c.agent_up("a", now);
        assert_eq!(c.take_next(now), None);
    }

    #[test]
    fn a_qualifying_session_stays_in_line() {
        let now = Instant::now();
        let mut c = ready(&["a"], now);
        c.sweep(|_| YES);
        assert_eq!(c.take_next(now), Some("a".into()));
    }

    // --- reading answers ---

    #[test]
    fn only_refusals_that_typed_nothing_are_retried() {
        let err = |code| Response::Error {
            code,
            message: String::new(),
        };
        let prompted = Response::Prompted {
            session: InterruptedSession {
                session_id: "a".into(),
                name: "a".into(),
                was_state: SessionState::from(crate::session::SessionStatus::Idle),
                now_state: SessionState::from(crate::session::SessionStatus::Running),
            },
        };
        assert_eq!(outcome(&prompted), Outcome::Prompted);
        assert_eq!(outcome(&err(ErrorCode::SessionBusy)), Outcome::NotYet);
        assert_eq!(outcome(&err(ErrorCode::SessionNotLive)), Outcome::NotYet);
        assert_eq!(
            outcome(&err(ErrorCode::SessionAwaitingPerson)),
            Outcome::NotYet
        );
        assert_eq!(
            outcome(&err(ErrorCode::PromptDeliveryUnconfirmed)),
            Outcome::GaveUp
        );
        assert_eq!(outcome(&err(ErrorCode::Internal)), Outcome::GaveUp);
    }

    #[test]
    fn the_prompt_passes_the_send_checks() {
        // No leading `/`, `!` or `#`, no control characters, short.
        let first = PROMPT.trim_start().chars().next().unwrap();
        assert!(first.is_alphabetic());
        assert!(!PROMPT.chars().any(char::is_control));
        assert!(PROMPT.chars().count() < allele_contract::PROMPT_MAX_CHARS);
    }
}
