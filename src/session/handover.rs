//! One session handing its work over to another (DEV-2171).
//!
//! Not a [`SessionOrigin`](super::SessionOrigin): the new session is the user's
//! own there, and an older Allele that met an unknown kind would fail to read
//! `state.json` and start with no sessions at all. It ignores a field it
//! doesn't know.

use serde::{Deserialize, Serialize};

/// A session's part in handovers, on both ends. Saved, archived and synced with
/// it, so that "once" stays once.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Handover {
    /// The session that handed its work over to this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Predecessor>,
    /// The session this one handed its work over to. It may start no more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<Successor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Predecessor {
    pub session_id: String,
    /// As it was called then.
    pub name: String,
    /// It counted towards `max_sessions`, so this one does too. Otherwise a
    /// helper that hands over and is then discarded would free its place and
    /// leave a session behind that counts nowhere, again and again.
    pub counted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Successor {
    pub session_id: String,
    /// As it was called then.
    pub name: String,
}

impl Handover {
    pub fn is_empty(&self) -> bool {
        self.from.is_none() && self.to.is_none()
    }

    /// This one, from another Mac, with what is only known here. A copy from
    /// before the handover must not give the session a second one.
    pub fn or(self, known: &Self) -> Self {
        Self {
            from: self.from.or_else(|| known.from.clone()),
            to: self.to.or_else(|| known.to.clone()),
        }
    }
}
