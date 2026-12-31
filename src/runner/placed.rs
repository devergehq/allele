//! Which sessions agents here started on a paired Mac (DEV-2199).
//!
//! The status feed says where a session is, but only once its Mac has connected
//! since this Allele started, and a moment late for a new one. An id that
//! isn't known reads as `session_not_found`, and a dispatcher starts a second
//! worker on that answer. So each start is written down, and that before the
//! other Mac is asked: Allele can quit while it waits for the answer.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use allele_contract::{Input, SessionEntry, State};
use serde::{Deserialize, Serialize};

use crate::remote::PeerId;
use crate::repositories::{read_owner_only, write_owner_only};

/// How many are kept. The oldest go.
const KEPT: usize = 500;

/// How long a new session may be missing from its Mac's list.
const FRESH: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Row {
    pub(crate) session_id: String,
    pub(crate) name: String,
    pub(crate) project: String,
    /// The Mac's id, and what it was called.
    pub(crate) peer: String,
    pub(crate) machine: String,
    /// Why Allele chose that Mac. Empty when the agent named it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) why: String,
    /// In Unix seconds.
    pub(crate) at: u64,
    /// Its Mac was asked to start it and hasn't clearly said that it did.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) unsure: bool,
}

impl Row {
    pub(crate) fn is_fresh(&self, now: SystemTime) -> bool {
        let now = now.duration_since(UNIX_EPOCH).unwrap_or_default();
        now.checked_sub(Duration::from_secs(self.at))
            .is_some_and(|age| age < FRESH)
    }

    /// What is known of it: that it was started, or without a time in
    /// `started_at`, that it may have been, and `state_age_secs` ago.
    pub(crate) fn entry(&self, now: SystemTime) -> SessionEntry {
        let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        SessionEntry {
            session_id: self.session_id.clone(),
            name: self.name.clone(),
            project: self.project.clone(),
            state: State::Unknown,
            input: Input::Unknown,
            dispatched: true,
            depth: 1,
            machine: Some(self.machine.clone()),
            started_at: if self.unsure { 0 } else { self.at },
            state_age_secs: now.saturating_sub(self.at),
            ..SessionEntry::default()
        }
    }
}

#[derive(Default)]
pub(crate) struct Placed {
    /// `None` keeps nothing after a restart.
    path: Option<PathBuf>,
    rows: Mutex<Vec<Row>>,
    /// Held while writing, so that the newest rows are written last.
    writing: Mutex<()>,
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Placed {
    /// What `path` holds. A file that can't be read is left alone until the
    /// next session is placed.
    pub(crate) fn load(path: Option<PathBuf>) -> Self {
        let read = path.as_deref().map(read_owner_only::<Vec<Row>>);
        let rows = read.unwrap_or(Ok(Vec::new())).unwrap_or_else(|e| {
            tracing::warn!("runner: can't read which sessions were placed where: {e}");
            Vec::new()
        });
        Self {
            path,
            rows: Mutex::new(rows),
            writing: Mutex::default(),
        }
    }

    pub(crate) fn rows(&self) -> Vec<Row> {
        lock(&self.rows).clone()
    }

    /// Why Allele chose the Mac that `session_id` is on.
    pub(crate) fn why(&self, session_id: &str) -> Option<String> {
        let rows = lock(&self.rows);
        let row = rows.iter().find(|r| r.session_id == session_id)?;
        (!row.why.is_empty()).then(|| row.why.clone())
    }

    /// Known from now on; [`save`](Self::save) keeps it after a restart.
    pub(crate) fn note(&self, peer: PeerId, session: &crate::dispatch::protocol::CreatedSession) {
        self.keep(Row {
            session_id: session.session_id.clone(),
            name: session.name.clone(),
            project: session.project.clone(),
            peer: peer.to_string(),
            machine: session.machine.clone().unwrap_or_default(),
            why: session.chosen_because.clone().unwrap_or_default(),
            ..Row::default()
        });
    }

    /// Known from now on, as of now.
    pub(crate) fn keep(&self, mut row: Row) {
        let at = SystemTime::now().duration_since(UNIX_EPOCH);
        row.at = at.map_or(0, |d| d.as_secs());
        let mut rows = lock(&self.rows);
        rows.retain(|r| r.session_id != row.session_id);
        rows.push(row);
        let over = rows.len().saturating_sub(KEPT);
        rows.drain(..over);
    }

    /// Its Mac has it after all.
    pub(crate) fn confirm(&self, session_id: &str) {
        let mut rows = lock(&self.rows);
        if let Some(row) = rows.iter_mut().find(|r| r.session_id == session_id) {
            row.unsure = false;
        }
    }

    /// It was never started.
    pub(crate) fn forget(&self, session_id: &str) {
        lock(&self.rows).retain(|r| r.session_id != session_id);
    }

    #[cfg(test)]
    pub(crate) fn age_for_test(&self, by: Duration) {
        for row in lock(&self.rows).iter_mut() {
            row.at -= by.as_secs();
        }
    }

    /// Write the file. Not for the foreground.
    pub(crate) fn save(&self) {
        let Some(path) = &self.path else { return };
        let _writing = lock(&self.writing);
        let written = serde_json::to_vec_pretty(&self.rows())
            .map_err(crate::errors::AlleleError::from)
            .and_then(|json| write_owner_only(path, &json));
        if let Err(e) = written {
            tracing::warn!("runner: can't keep which sessions were placed where: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::LocalIdentity;

    fn created(id: &str) -> crate::dispatch::protocol::CreatedSession {
        crate::dispatch::protocol::CreatedSession {
            session_id: id.into(),
            name: format!("Worker {id}"),
            project: "app".into(),
            state: crate::dispatch::protocol::SessionState::Running,
            reply_to: None,
            machine: Some("Desk".into()),
            missing_there: None,
            chosen_because: None,
        }
    }

    #[test]
    fn what_was_placed_is_known_after_a_restart() {
        let dir = tempfile::tempdir().expect("a folder");
        let path = dir.path().join("placed.json");
        let placed = Placed::load(Some(path.clone()));
        assert!(placed.rows().is_empty());
        let peer = LocalIdentity::ephemeral().id();
        for n in 0..KEPT + 2 {
            placed.note(peer, &created(&n.to_string()));
        }
        placed.note(peer, &created("7"));
        placed.save();

        let rows = Placed::load(Some(path.clone())).rows();
        assert_eq!(rows.len(), KEPT);
        assert_eq!(rows[0].session_id, "2", "the oldest went");
        let last = rows.last().unwrap();
        assert_eq!((last.session_id.as_str(), &*last.machine), ("7", "Desk"));
        assert_eq!(last.peer, peer.to_string());
        assert!(last.is_fresh(SystemTime::now()));
        assert!(!last.is_fresh(SystemTime::now() + FRESH));

        std::fs::write(&path, "{ torn").unwrap();
        assert!(Placed::load(Some(path)).rows().is_empty());
    }
}
