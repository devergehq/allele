//! Reopening the sessions that were running when Allele quit (DEV-1449).
//!
//! Quitting ends every session, and before this every one of them came back
//! paused (⏸). Now the quit banner offers "Reopen these N sessions next time",
//! ticked by default, and the next launch restarts those sessions the way
//! macOS reopens windows after a restart. Sessions still end on quit; they are
//! *started again* on launch, through the same `resume_session` path a click
//! uses, with each session's own project setup.
//!
//! This file is the part with no GPUI in it: what is written to `state.json`,
//! what a launch decides from it, and the queue that starts three at a time.
//! `ui.rs` wires it into `AppState` and draws the notices.
//!
//! ## What a launch reads
//!
//! [`ReopenRecord`] lives at the top level of `state.json`, never on a
//! session, so sync — which carries sessions one bundle at a time — never
//! takes it to the other Mac.
//!
//! - **An orderly quit** writes [`ReopenRecord::quit`]: the sessions to reopen
//!   (empty when the tick was cleared).
//! - **No quit record** means the last run did not quit in an orderly way
//!   (force quit, `kill -9`, a crash). The sessions whose last saved status
//!   had an agent up (running, idle, ★ or ⚠) reopen — the same states the
//!   quit banner counts ([`counts_as_running`]).
//! - **A guard** ([`ReopenRecord::guard`]) is written, synchronously, before
//!   the first session starts reopening, and cleared a minute after the last
//!   one is back (or at an orderly quit). Finding it on launch means Allele
//!   went down while reopening or within a minute of it, so this launch
//!   reopens nothing and says why.
//! - **No record at all** is a file written before this existed. Nothing
//!   reopens: an upgrade must not read every old session's status as a force
//!   quit and start them all.

pub mod carry_on;
pub mod ui;

use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::session::SessionStatus;
use crate::state::PersistedSession;

/// How many sessions may be starting at the same moment.
pub const MAX_STARTING: usize = 3;

/// How long after a reopen an abnormal exit still counts against it.
pub const GUARD_WINDOW: Duration = Duration::from_secs(60);

/// How long a session may take to say it is back before its slot is given to
/// the next one. `claude --resume` normally reports in a few seconds; one that
/// is sitting on a startup dialog never does until someone answers it, and
/// must not hold a slot forever.
pub const START_TIMEOUT: Duration = Duration::from_secs(20);

/// Whether the quit banner counts a session, and so whether it reopens:
/// any session whose agent is up — working, idle, finished (★) or waiting on
/// a permission prompt (⚠). Only paused and ended sessions are left out.
///
/// The one definition shared by the banner's count, the quit record and the
/// force-quit fallback, so the three can never disagree about "running".
pub fn counts_as_running(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Running
            | SessionStatus::Idle
            | SessionStatus::ResponseReady
            | SessionStatus::AwaitingInput
    )
}

/// Whether a session at quit was in the middle of a turn: working, or stopped
/// on a permission prompt. The prompt does not survive `claude --resume`, so
/// either way it comes back marked "Interrupted by quit" — and is prompted to
/// carry on unless that was turned off (DEV-1499, [`carry_on`]).
///
/// From the status alone: the force-quit fallback has nothing else. A live
/// session also knows whether its ⚠ is a real prompt or only Claude's idle
/// nudge; the orderly quit asks [`crate::session::Session`] for that.
pub fn was_mid_task(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Running | SessionStatus::AwaitingInput
    )
}

/// A session that was mid-turn at quit and has been reopened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterruptedByQuit {
    /// When Allele quit, if it quit in an orderly way. A force quit leaves no
    /// time to show.
    pub quit_at: Option<SystemTime>,
    /// Its agent has said SessionStart since the reopen, so it can be sent
    /// its prompt to carry on (DEV-1499).
    pub agent_up: bool,
}

/// A set of sessions to reopen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    /// Session ids, in sidebar order.
    #[serde(default)]
    pub ids: Vec<String>,
    /// The ids among them that were mid-turn. They come back marked
    /// "Interrupted by quit", and carry on by themselves when `carry_on`
    /// says so (DEV-1499).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mid_task: Vec<String>,
    /// The ids among them whose turn had finished (★) and not been picked up.
    /// They come back finished rather than merely idle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finished: Vec<String>,
    /// When Allele quit, if it quit in an orderly way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quit_at: Option<SystemTime>,
    /// Whether the mid-task sessions are prompted to carry on once back
    /// (DEV-1499): the ⌘Q banner's answer, or `true` for Quit and update.
    /// `None` when the quit never asked (a crash) or predates the question;
    /// the setting decides then ([`carry_on::launch_choice`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carry_on: Option<bool>,
}

/// Written before reopening starts; its presence at launch means Allele did
/// not survive the reopen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guard {
    pub since: SystemTime,
    pub batch: Batch,
}

/// Everything about reopening that survives a restart. Top level of
/// `state.json`; see the module comment for how a launch reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReopenRecord {
    /// The tick as it was left. `None` until the banner has been answered
    /// once, which reads as ticked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick: Option<bool>,
    /// Written only by an orderly quit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quit: Option<Batch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<Guard>,
    /// When this run last prompted interrupted sessions to carry on
    /// (DEV-1501). Written as each prompt goes out and cleared
    /// [`carry_on::CRASH_WINDOW`] later, or at an orderly quit. Finding it at
    /// launch with no quit record means Allele went down soon after carrying
    /// sessions on — perhaps because of them — so that launch does not carry
    /// them on again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_on_at: Option<SystemTime>,
}

/// What a launch does about the sessions that were running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchPlan {
    /// Leave everything paused, as before DEV-1449.
    Nothing,
    /// Reopen this batch.
    Reopen(Batch),
    /// Allele went down while reopening this batch. Reopen nothing and offer
    /// to reopen it anyway.
    Guarded(Batch),
}

/// Decide what this launch does, from what the last run left on disk.
pub fn plan_launch(record: Option<&ReopenRecord>, sessions: &[PersistedSession]) -> LaunchPlan {
    let Some(record) = record else {
        return LaunchPlan::Nothing;
    };
    let plan = if let Some(guard) = &record.guard {
        LaunchPlan::Guarded(guard.batch.clone())
    } else if let Some(quit) = &record.quit {
        LaunchPlan::Reopen(quit.clone())
    } else {
        // No orderly quit: the last statuses saved are the best record of
        // what was running when it went.
        LaunchPlan::Reopen(Batch {
            ids: sessions
                .iter()
                .filter(|s| counts_as_running(s.last_known_status))
                .map(|s| s.id.clone())
                .collect(),
            mid_task: sessions
                .iter()
                .filter(|s| was_mid_task(s.last_known_status))
                .map(|s| s.id.clone())
                .collect(),
            finished: sessions
                .iter()
                .filter(|s| s.last_known_status == SessionStatus::ResponseReady)
                .map(|s| s.id.clone())
                .collect(),
            quit_at: None,
            carry_on: None,
        })
    };
    // Only sessions that still exist can reopen; a project removed by hand
    // drops its sessions on load.
    let keep = |b: Batch| -> Option<Batch> {
        let ids: Vec<String> = b
            .ids
            .into_iter()
            .filter(|id| sessions.iter().any(|s| &s.id == id))
            .collect();
        (!ids.is_empty()).then_some(Batch { ids, ..b })
    };
    match plan {
        LaunchPlan::Reopen(b) => keep(b).map_or(LaunchPlan::Nothing, LaunchPlan::Reopen),
        LaunchPlan::Guarded(b) => keep(b).map_or(LaunchPlan::Nothing, LaunchPlan::Guarded),
        LaunchPlan::Nothing => LaunchPlan::Nothing,
    }
}

/// The batch in start order: the session you were looking at first, the rest
/// in sidebar order.
pub fn start_order(batch: &Batch, active: Option<&str>) -> Vec<String> {
    let mut ids = batch.ids.clone();
    if let Some(pos) = active.and_then(|a| ids.iter().position(|id| id == a)) {
        let first = ids.remove(pos);
        ids.insert(0, first);
    }
    ids
}

/// One session's place in the reopen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Waiting,
    Starting(Instant),
    /// Back, or given up on (its workspace was gone, it needs a conversation
    /// picked). Either way it no longer holds a slot or a place in line.
    Done,
}

/// How a sidebar row shows a session that is being reopened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowState {
    /// Waiting its turn; `place` is 1 for next in line.
    Waiting {
        place: usize,
    },
    Starting,
}

/// The sessions being reopened, started at most [`MAX_STARTING`] at a time.
#[derive(Debug, Clone, Default)]
pub struct Queue {
    jobs: Vec<(String, Phase)>,
}

impl Queue {
    pub fn new(ids: Vec<String>) -> Self {
        Self {
            jobs: ids.into_iter().map(|id| (id, Phase::Waiting)).collect(),
        }
    }

    pub fn total(&self) -> usize {
        self.jobs.len()
    }

    fn count(&self, f: impl Fn(&Phase) -> bool) -> usize {
        self.jobs.iter().filter(|(_, p)| f(p)).count()
    }

    pub fn starting(&self) -> usize {
        self.count(|p| matches!(p, Phase::Starting(_)))
    }

    /// Sessions that have begun: starting or back. The X in "Reopening X of N".
    pub fn begun(&self) -> usize {
        self.count(|p| !matches!(p, Phase::Waiting))
    }

    pub fn back(&self) -> usize {
        self.count(|p| matches!(p, Phase::Done))
    }

    /// Every session is back; the notice can go.
    pub fn is_finished(&self) -> bool {
        self.jobs.iter().all(|(_, p)| *p == Phase::Done)
    }

    /// The next session to start, if a slot is free. Marks it starting.
    pub fn take_next(&mut self, now: Instant) -> Option<String> {
        if self.starting() >= MAX_STARTING {
            return None;
        }
        let (id, phase) = self.jobs.iter_mut().find(|(_, p)| *p == Phase::Waiting)?;
        *phase = Phase::Starting(now);
        Some(id.clone())
    }

    /// The ids currently starting.
    pub fn starting_ids(&self) -> Vec<String> {
        self.jobs
            .iter()
            .filter(|(_, p)| matches!(p, Phase::Starting(_)))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The session is back (or will not start); free its slot.
    pub fn mark_done(&mut self, id: &str) {
        if let Some((_, p)) = self.jobs.iter_mut().find(|(j, _)| j == id) {
            *p = Phase::Done;
        }
    }

    /// Free the slots of sessions that have been starting too long.
    pub fn expire(&mut self, now: Instant) {
        for (_, p) in &mut self.jobs {
            if let Phase::Starting(since) = *p {
                if now.saturating_duration_since(since) >= START_TIMEOUT {
                    *p = Phase::Done;
                }
            }
        }
    }

    /// Stop reopening: whatever has not started stays paused. Returns those ids.
    pub fn stop(&mut self) -> Vec<String> {
        let left: Vec<String> = self
            .jobs
            .iter()
            .filter(|(_, p)| *p == Phase::Waiting)
            .map(|(id, _)| id.clone())
            .collect();
        self.jobs.retain(|(_, p)| *p != Phase::Waiting);
        left
    }

    /// How a session's sidebar row reads, or `None` if it is not in line.
    pub fn row(&self, id: &str) -> Option<RowState> {
        let mut place = 0;
        for (j, p) in &self.jobs {
            if *p == Phase::Waiting {
                place += 1;
            }
            if j == id {
                return match p {
                    Phase::Waiting => Some(RowState::Waiting { place }),
                    Phase::Starting(_) => Some(RowState::Starting),
                    Phase::Done => None,
                };
            }
        }
        None
    }
}

/// "1st", "2nd", "3rd", "4th" … for "waiting its turn · 2nd in line".
pub fn ordinal(n: usize) -> String {
    let suffix = match (n % 10, n % 100) {
        (1, 11) | (2, 12) | (3, 13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn persisted(id: &str, status: SessionStatus) -> PersistedSession {
        let s = crate::session::Session::suspended_from_persisted(
            id.into(),
            id.into(),
            SystemTime::UNIX_EPOCH,
            SystemTime::UNIX_EPOCH,
            Duration::ZERO,
            None,
            crate::session::Orchestration::Full,
        );
        let mut p = PersistedSession::from_session(&s, "proj");
        p.last_known_status = status;
        p
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn all_statuses() -> Vec<PersistedSession> {
        vec![
            persisted("run", SessionStatus::Running),
            persisted("idle", SessionStatus::Idle),
            persisted("ready", SessionStatus::ResponseReady),
            persisted("blocked", SessionStatus::AwaitingInput),
            persisted("paused", SessionStatus::Suspended),
            persisted("done", SessionStatus::Done),
        ]
    }

    #[test]
    fn every_session_whose_agent_is_up_counts() {
        let counted: Vec<String> = all_statuses()
            .into_iter()
            .filter(|s| counts_as_running(s.last_known_status))
            .map(|s| s.id)
            .collect();
        assert_eq!(counted, ids(&["run", "idle", "ready", "blocked"]));
    }

    #[test]
    fn working_and_blocked_sessions_were_mid_task_and_finished_ones_were_not() {
        assert!(was_mid_task(SessionStatus::Running));
        assert!(was_mid_task(SessionStatus::AwaitingInput));
        assert!(!was_mid_task(SessionStatus::ResponseReady));
        assert!(!was_mid_task(SessionStatus::Idle));
    }

    // --- plan_launch ---

    #[test]
    fn a_file_from_before_reopen_existed_reopens_nothing() {
        assert_eq!(plan_launch(None, &all_statuses()), LaunchPlan::Nothing);
    }

    #[test]
    fn an_orderly_quit_reopens_exactly_what_it_recorded() {
        let record = ReopenRecord {
            tick: Some(true),
            quit: Some(Batch {
                ids: ids(&["idle"]),
                ..Batch::default()
            }),
            guard: None,
            carried_on_at: None,
        };
        // "run" was running in the last save but the quit did not record it:
        // the quit's own list wins.
        assert_eq!(
            plan_launch(Some(&record), &all_statuses()),
            LaunchPlan::Reopen(Batch {
                ids: ids(&["idle"]),
                ..Batch::default()
            })
        );
    }

    #[test]
    fn an_unticked_quit_reopens_nothing() {
        let record = ReopenRecord {
            tick: Some(false),
            quit: Some(Batch::default()),
            guard: None,
            carried_on_at: None,
        };
        assert_eq!(
            plan_launch(Some(&record), &all_statuses()),
            LaunchPlan::Nothing
        );
    }

    #[test]
    fn a_force_quit_reopens_every_session_whose_agent_was_up() {
        let record = ReopenRecord {
            tick: Some(true),
            quit: None,
            guard: None,
            carried_on_at: None,
        };
        assert_eq!(
            plan_launch(Some(&record), &all_statuses()),
            LaunchPlan::Reopen(Batch {
                ids: ids(&["run", "idle", "ready", "blocked"]),
                // ⚠: its permission prompt does not survive the resume.
                mid_task: ids(&["run", "blocked"]),
                // ★: comes back finished, not interrupted.
                finished: ids(&["ready"]),
                quit_at: None,
                carry_on: None,
            })
        );
    }

    /// The force-quit path reopens regardless of the tick: the tick is a
    /// question asked at an orderly quit, and a force quit never asked it.
    #[test]
    fn a_force_quit_reopens_even_when_the_tick_was_cleared() {
        let record = ReopenRecord {
            tick: Some(false),
            quit: None,
            guard: None,
            carried_on_at: None,
        };
        assert!(matches!(
            plan_launch(Some(&record), &all_statuses()),
            LaunchPlan::Reopen(_)
        ));
    }

    #[test]
    fn a_guard_left_on_disk_reopens_nothing_and_offers_the_batch() {
        let batch = Batch {
            ids: ids(&["run", "idle"]),
            mid_task: ids(&["run"]),
            finished: Vec::new(),
            quit_at: None,
            carry_on: None,
        };
        let record = ReopenRecord {
            tick: Some(true),
            quit: None,
            guard: Some(Guard {
                since: SystemTime::now(),
                batch: batch.clone(),
            }),
            carried_on_at: None,
        };
        assert_eq!(
            plan_launch(Some(&record), &all_statuses()),
            LaunchPlan::Guarded(batch)
        );
    }

    #[test]
    fn sessions_that_no_longer_exist_are_left_out() {
        let record = ReopenRecord {
            tick: None,
            quit: Some(Batch {
                ids: ids(&["gone", "idle"]),
                ..Batch::default()
            }),
            guard: None,
            carried_on_at: None,
        };
        assert_eq!(
            plan_launch(Some(&record), &all_statuses()),
            LaunchPlan::Reopen(Batch {
                ids: ids(&["idle"]),
                ..Batch::default()
            })
        );
        let only_gone = ReopenRecord {
            quit: Some(Batch {
                ids: ids(&["gone"]),
                ..Batch::default()
            }),
            ..ReopenRecord::default()
        };
        assert_eq!(
            plan_launch(Some(&only_gone), &all_statuses()),
            LaunchPlan::Nothing
        );
    }

    #[test]
    fn the_record_round_trips_through_json() {
        let record = ReopenRecord {
            tick: Some(false),
            quit: Some(Batch {
                ids: ids(&["a", "b", "c"]),
                mid_task: ids(&["b"]),
                finished: ids(&["c"]),
                quit_at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(5)),
                carry_on: Some(false),
            }),
            guard: Some(Guard {
                since: SystemTime::UNIX_EPOCH,
                batch: Batch::default(),
            }),
            carried_on_at: None,
        };
        let json = serde_json::to_string(&record).unwrap();
        let back: ReopenRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back, record);
        // An empty record writes nothing but braces.
        assert_eq!(
            serde_json::to_string(&ReopenRecord::default()).unwrap(),
            "{}"
        );
    }

    /// Sync carries sessions, one bundle each, and a pulled session always
    /// lands paused. So a session running on one Mac can never be put on the
    /// other Mac's reopen list, even by that Mac's force-quit fallback, and a
    /// pull leaves this Mac's own record alone.
    #[test]
    fn sync_never_carries_the_reopen_list_to_the_other_mac() {
        use crate::sync::meta::{ProjectIdentity, SessionBundleMeta, SyncHeader};
        let running_here = persisted("shared", SessionStatus::Running);
        let bundle = SessionBundleMeta::from_persisted(
            &running_here,
            ProjectIdentity {
                name: "allele".into(),
                git_remote: None,
            },
            SyncHeader {
                revision: 1,
                last_writer_device: "mac-a".into(),
                updated_at: SystemTime::UNIX_EPOCH,
            },
        );
        let json = serde_json::to_string(&bundle).unwrap();
        assert!(!json.contains("reopen"), "{json}");
        assert!(!json.contains("Running"), "{json}");

        let record = ReopenRecord {
            tick: Some(false),
            quit: Some(Batch {
                ids: ids(&["mine"]),
                ..Batch::default()
            }),
            guard: None,
            carried_on_at: None,
        };
        let mut other_mac = crate::state::PersistedState {
            sessions: vec![persisted("mine", SessionStatus::Suspended)],
            reopen: Some(record.clone()),
            ..Default::default()
        };
        let mut ledger = crate::sync::ledger::SyncLedger::default();
        crate::sync::pull::apply_pull(&mut other_mac, &mut ledger, bundle.to_persisted("proj"), 1);
        assert_eq!(
            other_mac.reopen,
            Some(record),
            "a pull leaves the record alone"
        );

        // The other Mac force-quits: the pulled session is not reopened.
        let crashed = ReopenRecord::default();
        assert_eq!(
            plan_launch(Some(&crashed), &other_mac.sessions),
            LaunchPlan::Nothing
        );
    }

    // --- start_order ---

    #[test]
    fn the_active_session_starts_first() {
        let batch = Batch {
            ids: ids(&["a", "b", "c"]),
            ..Batch::default()
        };
        assert_eq!(start_order(&batch, Some("c")), ids(&["c", "a", "b"]));
        assert_eq!(start_order(&batch, Some("zz")), ids(&["a", "b", "c"]));
        assert_eq!(start_order(&batch, None), ids(&["a", "b", "c"]));
    }

    // --- Queue ---

    #[test]
    fn no_more_than_three_start_at_once() {
        let mut q = Queue::new(ids(&["a", "b", "c", "d", "e"]));
        let now = Instant::now();
        let mut started = Vec::new();
        while let Some(id) = q.take_next(now) {
            started.push(id);
        }
        assert_eq!(started, ids(&["a", "b", "c"]));
        assert_eq!(q.starting(), 3);
        assert_eq!(q.row("d"), Some(RowState::Waiting { place: 1 }));
        assert_eq!(q.row("e"), Some(RowState::Waiting { place: 2 }));

        // One comes back: exactly one more may start.
        q.mark_done("b");
        assert_eq!(q.take_next(now), Some("d".into()));
        assert_eq!(q.take_next(now), None);
        assert_eq!(q.row("b"), None, "back rows read as normal rows");
        assert_eq!(q.row("d"), Some(RowState::Starting));
        assert_eq!(q.row("e"), Some(RowState::Waiting { place: 1 }));
        assert_eq!(q.begun(), 4);
        assert_eq!(q.back(), 1);
    }

    #[test]
    fn a_session_that_never_reports_back_frees_its_slot() {
        let mut q = Queue::new(ids(&["a", "b", "c", "d"]));
        let t0 = Instant::now();
        while q.take_next(t0).is_some() {}
        q.expire(t0 + START_TIMEOUT - Duration::from_millis(1));
        assert_eq!(q.starting(), 3, "not yet");
        q.expire(t0 + START_TIMEOUT);
        assert_eq!(q.starting(), 0);
        assert_eq!(q.take_next(t0 + START_TIMEOUT), Some("d".into()));
    }

    #[test]
    fn the_queue_finishes_when_every_session_is_back() {
        let mut q = Queue::new(ids(&["a", "b"]));
        let now = Instant::now();
        while q.take_next(now).is_some() {}
        assert!(!q.is_finished());
        q.mark_done("a");
        assert!(!q.is_finished());
        q.mark_done("b");
        assert!(q.is_finished());
    }

    #[test]
    fn stop_leaves_the_waiting_sessions_out() {
        let mut q = Queue::new(ids(&["a", "b", "c", "d", "e"]));
        let now = Instant::now();
        while q.take_next(now).is_some() {}
        assert_eq!(q.stop(), ids(&["d", "e"]));
        assert_eq!(q.take_next(now), None);
        assert_eq!(q.row("d"), None);
        assert_eq!(q.total(), 3);
    }

    #[test]
    fn ordinals_read_naturally() {
        assert_eq!(ordinal(1), "1st");
        assert_eq!(ordinal(2), "2nd");
        assert_eq!(ordinal(3), "3rd");
        assert_eq!(ordinal(4), "4th");
        assert_eq!(ordinal(11), "11th");
        assert_eq!(ordinal(12), "12th");
        assert_eq!(ordinal(22), "22nd");
    }
}
