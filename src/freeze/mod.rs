//! Notice when macOS stands still over a permission question, say so, and
//! start nothing by itself until it is over (DEV-2077).
//!
//! On 28 December 2026 one unanswered question ("may this program use files on
//! a removable volume?") held up nearly every session for 42 minutes, and the
//! answer was followed by 20 minutes of up to 75 permission checks a second.
//! Allele cannot prevent that. It can shorten the wait, and not add to it.
//!
//! Three signs, each measured against that day:
//!
//! - **A question stays open.** The program that draws macOS's own questions
//!   has a window only while it asks.
//! - **Many working sessions are silent at once.** Replayed over the events
//!   Allele still had, the numbers below matched during the freeze and at no
//!   other time.
//! - **A flood of permission checks**, counted in macOS's log. That read takes
//!   a second or more, so it is done only after one of the first two.
//!
//! This file decides and has no GPUI in it; [`watch`] looks and tells.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};

pub(crate) mod watch;

/// A question open this long is announced. Automatic starts wait from the
/// moment it is seen.
const QUESTION_OPEN: Duration = Duration::from_secs(60);
/// A working session that reported nothing for this long is silent.
const SILENT_AFTER: Duration = Duration::from_secs(5 * 60);
/// This many silent sessions, and two thirds of those working, are a freeze.
/// One long build, or three, is not.
const SILENT_SESSIONS: usize = 4;
/// Sessions that stood still need a moment after the answer.
const RECOVERY: Duration = Duration::from_secs(3 * 60);
/// What one count covers, and how often to count while there is a reason.
pub(crate) const COUNT_SPAN: Duration = Duration::from_secs(10);
const COUNT_EVERY: Duration = Duration::from_secs(15);
/// Checks within [`COUNT_SPAN`] that are many. Mostly there are 0 to 30; the
/// slowest part of the flood had 440.
const FLOOD: usize = 100;
/// How long they must stay many to be a flood. The following night, with no
/// freeze, macOS made up to 884 in ten seconds, for 50 seconds.
const FLOOD_LASTS: Duration = Duration::from_secs(60);
/// Without any count for this long, a flood is no longer claimed.
const COUNT_LOST: Duration = Duration::from_secs(5 * 60);

/// What is wrong, the most telling first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Alert {
    Flood { per_second: usize },
    Question,
    Silent { silent: usize, working: usize },
}

impl Alert {
    /// The same trouble, whatever its numbers are now.
    fn same(self, other: Alert) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Alert::Flood { .. } => "macOS is flooded with permission checks",
            Alert::Question => "macOS is waiting for your answer",
            Alert::Silent { .. } => "Many sessions stand still",
        }
    }

    pub(crate) fn body(self) -> String {
        match self {
            Alert::Flood { per_second } => {
                format!(
                    "About {per_second} a second. Sessions may stand still until it settles. \
                     If it lasts more than ten minutes, save your work and restart the Mac."
                )
            }
            Alert::Question => "Sessions may stand still until you give it. Look for its window; \
                 it may be behind others."
                .to_string(),
            Alert::Silent { silent, working } => format!(
                "{silent} of {working} working sessions reported nothing for {} minutes. \
                 Something on this Mac may be holding them up.",
                SILENT_AFTER.as_secs() / 60
            ),
        }
    }
}

/// How many sessions are working, and how many of those are silent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Quiet {
    pub working: usize,
    pub silent: usize,
}

/// Times each working session by a clock that stops while the Mac sleeps, so
/// waking up does not look like hours of silence.
#[derive(Debug, Default)]
struct Silence {
    seen: HashMap<String, (SystemTime, Instant)>,
}

impl Silence {
    fn look(&mut self, working: &[(String, SystemTime)], now: Instant) -> Quiet {
        let ids: HashSet<&str> = working.iter().map(|(id, _)| id.as_str()).collect();
        self.seen.retain(|id, _| ids.contains(id.as_str()));
        let mut silent = 0;
        for (id, active) in working {
            let entry = self.seen.entry(id.clone()).or_insert((*active, now));
            if entry.0 != *active {
                *entry = (*active, now);
            }
            if now.saturating_duration_since(entry.1) >= SILENT_AFTER {
                silent += 1;
            }
        }
        Quiet {
            working: working.len(),
            silent,
        }
    }
}

/// Permission checks are many: how many a second, since when, and when that
/// was last counted.
#[derive(Debug, Clone, Copy)]
struct Many {
    per_second: usize,
    since: Instant,
    counted: Instant,
}

/// Everything known about a freeze, and what follows from it.
#[derive(Debug, Default)]
pub(crate) struct Freeze {
    silence: Silence,
    quiet: Quiet,
    question_since: Option<Instant>,
    /// When a question that had been announced was answered.
    answered: Option<Instant>,
    /// Since that answer, no count has shown whether a flood follows.
    unsure: bool,
    many: Option<Many>,
    counting: bool,
    last_count: Option<Instant>,
    alert: Option<Alert>,
    /// The person said to go on in spite of this one.
    dismissed: bool,
}

impl Freeze {
    /// Take in what can be seen now. `working` is every running session with
    /// when it last reported anything. Returns an alert to announce.
    pub(crate) fn look(
        &mut self,
        question: bool,
        working: &[(String, SystemTime)],
        now: Instant,
    ) -> Option<Alert> {
        self.quiet = self.silence.look(working, now);
        match (question, self.question_since) {
            (true, None) => self.question_since = Some(now),
            (false, Some(since)) => {
                self.question_since = None;
                if now.saturating_duration_since(since) >= QUESTION_OPEN {
                    self.answered = Some(now);
                    self.unsure = true;
                }
            }
            _ => {}
        }
        if self.since_answer(now).is_some_and(|t| t >= RECOVERY) {
            // Nothing could be counted. Don't hold sessions back for that.
            self.unsure = false;
        }
        if self
            .many
            .is_some_and(|m| now.saturating_duration_since(m.counted) >= COUNT_LOST)
        {
            tracing::warn!("freeze: permission checks can't be counted any more");
            self.many = None;
        }
        self.settle(now)
    }

    /// Whether to count permission checks now. Marks a count as under way.
    pub(crate) fn start_count(&mut self, now: Instant) -> bool {
        // Right after the answer the count would still cover the wait.
        let answer_settled = self.since_answer(now).is_none_or(|t| t >= COUNT_SPAN);
        let reason =
            self.many.is_some() || (self.unsure && answer_settled) || self.many_silent(now);
        let due = self
            .last_count
            .is_none_or(|at| now.saturating_duration_since(at) >= COUNT_EVERY);
        if self.counting || !reason || !due {
            return false;
        }
        self.counting = true;
        self.last_count = Some(now);
        true
    }

    /// A count of the last [`COUNT_SPAN`] is back; `None` when macOS would not
    /// say, which proves neither a flood nor calm.
    pub(crate) fn counted(&mut self, checks: Option<usize>, now: Instant) -> Option<Alert> {
        self.counting = false;
        if let Some(checks) = checks {
            self.unsure = false;
            self.many = (checks >= FLOOD).then(|| Many {
                per_second: checks / COUNT_SPAN.as_secs() as usize,
                since: self.many.map_or(now, |m| m.since),
                counted: now,
            });
        }
        self.settle(now)
    }

    /// "Start anyway": the banner goes and nothing waits any more, until
    /// something else goes wrong.
    pub(crate) fn dismiss(&mut self) {
        self.dismissed = true;
    }

    /// What the banner shows.
    pub(crate) fn alert(&self) -> Option<Alert> {
        self.alert.filter(|_| !self.dismissed)
    }

    /// Whether sessions that start by themselves should wait.
    pub(crate) fn holds(&self) -> bool {
        let may_begin = self.question_since.is_some() || self.unsure || self.many.is_some();
        !self.dismissed && (self.alert.is_some() || may_begin)
    }

    fn since_answer(&self, now: Instant) -> Option<Duration> {
        self.answered.map(|at| now.saturating_duration_since(at))
    }

    fn many_silent(&self, now: Instant) -> bool {
        let Quiet { working, silent } = self.quiet;
        silent >= SILENT_SESSIONS
            && silent * 3 >= working * 2
            && self.since_answer(now).is_none_or(|t| t >= RECOVERY)
    }

    fn settle(&mut self, now: Instant) -> Option<Alert> {
        let question = self
            .question_since
            .is_some_and(|since| now.saturating_duration_since(since) >= QUESTION_OPEN);
        let flood = self
            .many
            .filter(|m| now.saturating_duration_since(m.since) >= FLOOD_LASTS);
        let next = if let Some(Many { per_second, .. }) = flood {
            Some(Alert::Flood { per_second })
        } else if question {
            Some(Alert::Question)
        } else if self.many_silent(now) {
            Some(Alert::Silent {
                silent: self.quiet.silent,
                working: self.quiet.working,
            })
        } else {
            None
        };
        let before = std::mem::replace(&mut self.alert, next);
        let changed = match (before, next) {
            (Some(a), Some(b)) => !a.same(b),
            (None, None) => false,
            _ => true,
        };
        if changed {
            self.dismissed = false;
        }
        next.filter(|_| changed)
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
