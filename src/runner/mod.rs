//! Can this Mac take a session, and how busy is it? (DEV-1778)
//!
//! ```text
//!   a paired Mac ─► runner_offer { project } ─► the checks a create makes ─┐
//!                                               what [`Meter`] measured  ──┴─► Offer
//! ```
//!
//! An [`Offer`] promises nothing and reserves nothing: a create is checked again
//! when it comes. The Mac that asks compares the offers and chooses.
//!
//! **What can't be measured is left out**, never guessed. The Mac that asks
//! decides what a missing value means.
//!
//! An Allele from before this answers the question with `bad_request`, and that
//! is how another Mac knows that it is too old.

pub(crate) mod app;
mod auto;
pub(crate) mod placed;
pub(crate) mod route;
mod start;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

use crate::platform::{CpuTicks, Memory, Vitals};
use crate::ready::Readiness;

/// What "lately" means, for how busy the processor was and for how many
/// sessions started. Long enough that one short build doesn't decide.
pub(crate) const SPAN: Duration = Duration::from_secs(5 * 60);

/// How long another Mac waits for an offer.
pub(crate) const ANSWER_LIMIT: Duration = Duration::from_secs(5);

/// One Mac's answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    /// The project's id on this Mac, if it is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Why this Mac would refuse a session now, to follow its name:
    /// "doesn't have this project". Absent when it would take one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    /// The project's folder and git didn't answer in time, so a create may
    /// still refuse. The Mac that asks puts this one last.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unchecked: bool,
    /// Sessions that agents started, and how many of them this Mac allows.
    pub agent_sessions: usize,
    pub agent_limit: usize,
    /// Sessions of any kind that started in the last [`SPAN`] or are starting.
    /// The measurements don't show their work yet.
    pub started_lately: usize,
    /// What the project's last ready check found.
    #[serde(
        default,
        deserialize_with = "known",
        skip_serializing_if = "Option::is_none"
    )]
    pub readiness: Option<Readiness>,
    /// How old that is, by this Mac's own clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_secs_ago: Option<u64>,
    #[serde(flatten)]
    pub vitals: Measured,
}

/// Read a value, or leave it out if this version doesn't know it. An error here
/// would end the control stream to that Mac, with every request on it.
fn known<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<T>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).ok())
}

/// What this Mac measured of itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Measured {
    /// Processor cores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cores: Option<usize>,
    /// How much of the processor was in use over the last [`SPAN`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy_percent: Option<u8>,
    /// The five-minute load average. It also counts programs that wait for the
    /// disk, so it can be high while the processor is free: to show, not to
    /// choose by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<f64>,
    #[serde(
        default,
        deserialize_with = "known",
        skip_serializing_if = "Option::is_none"
    )]
    pub memory: Option<Memory>,
    /// Free space where sessions are kept, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_disk: Option<u64>,
}

/// Readings of the processor's counters over the last [`SPAN`].
#[derive(Default)]
struct Busy(VecDeque<(Instant, CpuTicks)>);

impl Busy {
    fn note(&mut self, now: Instant, ticks: CpuTicks) {
        self.0.push_back((now, ticks));
        // Keep one reading that is at least as old as the span.
        while self
            .0
            .get(1)
            .is_some_and(|(at, _)| now.duration_since(*at) >= SPAN)
        {
            self.0.pop_front();
        }
    }

    /// `None` until there are two readings to compare.
    fn percent(&self) -> Option<u8> {
        let (first, last) = (self.0.front()?.1, self.0.back()?.1);
        // The counters start again from 0 after about 20 days on 24 cores.
        let busy = u64::from(last.busy.wrapping_sub(first.busy));
        let idle = u64::from(last.idle.wrapping_sub(first.idle));
        let percent = (busy * 100 + (busy + idle) / 2).checked_div(busy + idle)?;
        u8::try_from(percent).ok()
    }
}

/// Measures this Mac. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Meter {
    vitals: Arc<dyn Vitals>,
    busy: Arc<Mutex<Busy>>,
}

impl Meter {
    pub(crate) fn new(vitals: Arc<dyn Vitals>) -> Self {
        Self {
            vitals,
            busy: Arc::default(),
        }
    }

    /// Read the processor's counters once.
    fn sample(&self, now: Instant) {
        if let Some(ticks) = self.vitals.cpu_ticks() {
            self.busy
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .note(now, ticks);
        }
    }

    /// Everything, as of now. Reads the disk's state: not for the foreground.
    fn measure(&self, now: Instant) -> Measured {
        self.sample(now);
        let busy_percent = self
            .busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .percent();
        Measured {
            cores: std::thread::available_parallelism().ok().map(usize::from),
            busy_percent,
            load: self.vitals.load(),
            memory: self.vitals.memory(),
            free_disk: crate::paths::sessions_root().and_then(|p| self.vitals.free_disk(&p)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticks(busy: u32, idle: u32) -> CpuTicks {
        CpuTicks { busy, idle }
    }

    #[test]
    fn one_reading_says_nothing() {
        let mut busy = Busy::default();
        assert_eq!(busy.percent(), None);
        busy.note(Instant::now(), ticks(500, 500));
        assert_eq!(busy.percent(), None, "that is since the Mac started");
    }

    #[test]
    fn it_is_the_share_between_the_first_and_the_last_reading() {
        let start = Instant::now();
        let mut busy = Busy::default();
        busy.note(start, ticks(1000, 9000));
        busy.note(start + Duration::from_secs(15), ticks(1039, 9061));
        assert_eq!(busy.percent(), Some(39));
    }

    #[test]
    fn readings_older_than_the_span_no_longer_count() {
        let start = Instant::now();
        let mut busy = Busy::default();
        busy.note(start, ticks(0, 0));
        // Busy for one span, then idle for one.
        busy.note(start + SPAN, ticks(100, 0));
        assert_eq!(busy.percent(), Some(100));
        busy.note(start + SPAN * 2, ticks(100, 100));
        assert_eq!(busy.percent(), Some(0));
        assert_eq!(busy.0.len(), 2);
    }

    #[test]
    fn a_counter_that_starts_again_is_no_jump() {
        let start = Instant::now();
        let mut busy = Busy::default();
        busy.note(start, ticks(u32::MAX - 24, u32::MAX - 50));
        busy.note(start + Duration::from_secs(15), ticks(0, 24));
        assert_eq!(busy.percent(), Some(25));
    }

    /// Another Mac may be on a newer or older version than this one.
    #[test]
    fn an_offer_without_measurements_can_be_read() {
        let bare = r#"{"agent_sessions":1,"agent_limit":20,"started_lately":0,"new":true}"#;
        let offer: Offer = serde_json::from_str(bare).unwrap();
        assert_eq!(offer.vitals, Measured::default());
        assert_eq!((offer.project, offer.refusal), (None, None));
        assert!(!offer.unchecked);
    }

    #[test]
    fn a_word_from_a_later_version_is_left_out() {
        let later = r#"{"agent_sessions":1,"agent_limit":20,"started_lately":0,
            "memory":"compressed","readiness":"soon","load":2.5}"#;
        let offer: Offer = serde_json::from_str(later).unwrap();
        assert_eq!((offer.vitals.memory, offer.readiness), (None, None));
        assert_eq!(offer.vitals.load, Some(2.5));
        let now = later.replace("compressed", "critical");
        let offer: Offer = serde_json::from_str(&now).unwrap();
        assert_eq!(offer.vitals.memory, Some(Memory::Critical));
    }
}
