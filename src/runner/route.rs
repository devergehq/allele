//! The way from an agent on this Mac to a session on a paired one (DEV-2193).
//!
//! The only one: `src/dispatch/` may not name the remote modules, and there
//! only the drain may name this file (`tests/architecture.rs`). What goes
//! through here is always an agent's, so the other Mac checks that it lets
//! this Mac's agents in.
//!
//! A request that came from a paired Mac is never passed on: its session is
//! here or nowhere.

use std::sync::mpsc::Sender;
use std::time::{SystemTime, UNIX_EPOCH};

use allele_contract::SessionEntry;
use gpui::{App, AsyncApp};

use crate::app_services::AppServices;
use crate::dispatch::ext;
use crate::dispatch::protocol::{AskedBy, ErrorCode, Request, Response, SessionSummary};
use crate::remote::follow::CallError;
use crate::remote::{PeerId, RemoteService};
use crate::session::SessionStatus;
use crate::status_feed::client::{Reachability, RemoteHostState};
use crate::status_feed::model::{self, FeedStatus};

/// Answer `request` from the paired Mac that has its session. `false` when it
/// is this Mac's to answer: a window here has the session, or no Mac does.
pub(crate) fn forward(
    request: &Request,
    asked_by: Option<AskedBy>,
    reply: &Sender<Response>,
    cx: &mut AsyncApp,
) -> bool {
    let (Request::SessionsStatus { session_id }
    | Request::SessionsPrompt { session_id, .. }
    | Request::SessionsInterrupt { session_id }
    | Request::SessionsDiscard { session_id }) = request
    else {
        return false;
    };
    if asked_by.is_some() {
        return false;
    }
    let found = cx.update(|cx| {
        if crate::open_windows::owner(cx, session_id).is_some() {
            return None;
        }
        let remote = cx.try_global::<AppServices>()?.remote.clone();
        let (peer, session) = find(session_id, all(&remote))?;
        Some((remote, peer, session))
    });
    let Some((remote, peer, session)) = found else {
        return false;
    };
    let reply = reply.clone();
    if session.unreachable {
        let _ = reply.send(ext::unreachable(&session));
        return true;
    }
    if matches!(request, Request::SessionsStatus { .. }) {
        let _ = reply.send(Response::Status {
            session: Box::new(summary(session)),
        });
        return true;
    }
    let answer = remote.call_for_agent(peer, request.clone());
    let machine = session.machine.unwrap_or_default();
    cx.background_executor()
        .spawn(async move {
            // A client that hung up is normal, not an error.
            let _ = reply.send(answer_of(&machine, answer.await));
        })
        .detach();
    true
}

/// The sessions on paired Macs, as last heard. Asks no Mac, so it is quick.
pub(crate) fn sessions(cx: &App) -> Vec<SessionEntry> {
    let Some(services) = cx.try_global::<AppServices>() else {
        return Vec::new();
    };
    all(&services.remote).into_iter().map(|(_, s)| s).collect()
}

/// Every session on a paired Mac, in the order the Macs were paired.
fn all(remote: &RemoteService) -> Vec<(PeerId, SessionEntry)> {
    let now = SystemTime::now();
    let mut sessions = Vec::new();
    for peer in remote.paired() {
        if let Some(host) = remote.hosts().get(peer.id) {
            let entries = entries(&peer.machine_name, &host, now);
            sessions.extend(entries.into_iter().map(|s| (peer.id, s)));
        }
    }
    sessions
}

/// The session with this id. A session that moved between Macs can still be in
/// the last known list of one that is gone, so a Mac that answers comes first.
fn find(id: &str, sessions: Vec<(PeerId, SessionEntry)>) -> Option<(PeerId, SessionEntry)> {
    sessions
        .into_iter()
        .filter(|(_, s)| s.session_id == id)
        .min_by_key(|(_, s)| s.unreachable)
}

fn entries(machine: &str, host: &RemoteHostState, now: SystemTime) -> Vec<SessionEntry> {
    let unreachable = host.reachability() != Reachability::Connected;
    let now_ms = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let entry = |s: &model::SessionEntry| {
        let status = status_of(s.status);
        SessionEntry {
            session_id: s.id.clone(),
            name: s.label.clone(),
            project: s.project_name.clone(),
            group: s.group.clone(),
            state: ext::state_of(status),
            input: ext::input_of(status, true),
            // The feed says when something last happened, which is as near as
            // it comes to when the state changed.
            state_age_secs: now_ms.saturating_sub(s.last_activity_ms) / 1000,
            dispatched: s.dispatched,
            // The feed doesn't say how deep.
            depth: u8::from(s.dispatched),
            machine: Some(machine.to_string()),
            unreachable,
            ..SessionEntry::default()
        }
    };
    host.sessions().iter().map(entry).collect()
}

fn status_of(status: FeedStatus) -> SessionStatus {
    match status {
        FeedStatus::Running => SessionStatus::Running,
        FeedStatus::Idle => SessionStatus::Idle,
        FeedStatus::Done => SessionStatus::Done,
        FeedStatus::Suspended => SessionStatus::Suspended,
        FeedStatus::AwaitingInput => SessionStatus::AwaitingInput,
        FeedStatus::ResponseReady => SessionStatus::ResponseReady,
    }
}

/// `session` for a client that never said `hello`, whose answers don't change.
fn summary(session: SessionEntry) -> SessionSummary {
    SessionSummary {
        session_id: session.session_id,
        name: session.name,
        project: session.project,
        state: ext::legacy_state(session.state),
        state_age_secs: session.state_age_secs,
        dispatched: session.dispatched,
        depth: session.depth,
        reply_to: None,
        group: session.group,
    }
}

/// What the agent is told. `machine_unreachable`, and never
/// `session_not_found`, when that Mac didn't answer: a dispatcher starts a
/// second worker when it reads that the first is gone.
fn answer_of(machine: &str, result: Result<Response, CallError>) -> Response {
    let error = |code, message| Response::Error { code, message };
    match result {
        Ok(Response::Error { code, message }) => error(code, format!("{machine}: {message}")),
        Ok(answer) => answer,
        // It was not sent, so asking again is safe.
        Err(e @ CallError::Busy) => error(ErrorCode::CapacityExceeded, format!("{machine} {e}")),
        Err(e @ CallError::Unreachable) => error(
            ErrorCode::MachineUnreachable,
            format!("{machine} {e}. Nothing was sent to it"),
        ),
        Err(e @ (CallError::Dropped | CallError::TimedOut)) => error(
            ErrorCode::MachineUnreachable,
            format!(
                "{machine} {e}. It may still have done what you asked: look at the session's \
                 state before you ask again"
            ),
        ),
    }
}

#[cfg(test)]
#[path = "route_tests.rs"]
mod tests;
