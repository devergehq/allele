//! The way from an agent on this Mac to a session on a paired one (DEV-2193).
//!
//! The only one: `src/dispatch/` may not name the remote modules, and there
//! only the drain may name this file (`tests/architecture.rs`). What goes
//! through here is always an agent's, so the other Mac checks that it lets
//! this Mac's agents in.
//!
//! A request that came from a paired Mac is never passed on, whatever it says
//! about who asked: its session is here or nowhere. The third Mac trusts this
//! one, not the one that asked.

use std::collections::HashSet;
use std::future::Future;
use std::sync::mpsc::Sender;
use std::time::{SystemTime, UNIX_EPOCH};

use allele_contract::SessionEntry;
use gpui::{App, AsyncApp};

use super::start;
use crate::app_services::AppServices;
use crate::dispatch::protocol::{ErrorCode, Request, Response, SessionSummary};
use crate::dispatch::server::Origin;
use crate::dispatch::{ext, manage};
use crate::remote::follow::CallError;
use crate::remote::{PeerId, RemoteService};
use crate::session::SessionStatus;
use crate::status_feed::client::{Reachability, RemoteHostState};
use crate::status_feed::model::{self, FeedStatus};

/// Answer `request` from the paired Mac that has its session. `false` when it
/// is this Mac's to answer: a window here has the session, or no Mac does.
pub(crate) fn forward(
    request: &Request,
    origin: Origin,
    reply: &Sender<Response>,
    cx: &mut AsyncApp,
) -> bool {
    if origin != Origin::ThisMac {
        return false;
    }
    match request {
        Request::SessionsCreate(create) => return start::forward(create, reply, cx),
        Request::MachinesList {
            project,
            caller_session_id,
        } => {
            start::list(
                project.clone(),
                caller_session_id.clone(),
                reply.clone(),
                cx,
            );
            return true;
        }
        _ => {}
    }
    let (Request::SessionsStatus { session_id }
    | Request::SessionsPrompt { session_id, .. }
    | Request::SessionsInterrupt { session_id }
    | Request::SessionsDiscard { session_id }) = request
    else {
        return false;
    };
    let found = cx.update(|cx| {
        if crate::open_windows::owner(cx, session_id).is_some() {
            return None;
        }
        let services = cx.try_global::<AppServices>()?;
        let (listed, unlisted) = known(services);
        if let Some((peer, session)) = find(session_id, listed) {
            return Some(Ok((services.remote.clone(), peer, session)));
        }
        let session = unlisted.iter().find(|s| &s.session_id == session_id)?;
        Some(Err(ext::unlisted(session)))
    });
    let (remote, peer, session) = match found {
        None => return false,
        Some(Ok(found)) => found,
        Some(Err(answer)) => {
            let _ = reply.send(answer);
            return true;
        }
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
    // The other Mac puts a line above the prompt, so it can no longer tell one
    // that Claude Code would read as a command.
    if let Request::SessionsPrompt { prompt, .. } = request {
        let added = crate::stream::added_on_paired_mac(prompt);
        let room = allele_contract::PROMPT_MAX_CHARS - added;
        if let Err(refusal) = manage::check_prompt(prompt, room) {
            let _ = reply.send(refusal);
            return true;
        }
    }
    let answer = ask(&remote, peer, request.clone());
    let machine = session.machine.unwrap_or_default();
    cx.background_executor()
        .spawn(async move {
            // A client that hung up is normal, not an error.
            let _ = reply.send(answer_of(&machine, answer.await));
        })
        .detach();
    true
}

/// Ask a paired Mac for an agent here. The one place that does.
pub(super) fn ask(
    remote: &RemoteService,
    peer: PeerId,
    op: Request,
) -> impl Future<Output = Result<Response, CallError>> + Send + 'static {
    remote.call_for_agent(peer, op)
}

/// The sessions that paired Macs list, as last heard, and those they no longer
/// do. Asks no Mac, so it is quick.
pub(crate) fn sessions(cx: &App) -> (Vec<SessionEntry>, Vec<SessionEntry>) {
    let Some(services) = cx.try_global::<AppServices>() else {
        return Default::default();
    };
    let (listed, unlisted) = known(services);
    (listed.into_iter().map(|(_, s)| s).collect(), unlisted)
}

/// Every session that is or was on a paired Mac, as far as this one knows: what
/// their feeds say, and then what agents here started there.
fn known(services: &AppServices) -> (Vec<(PeerId, SessionEntry)>, Vec<SessionEntry>) {
    let remote = &services.remote;
    let mut listed = on_macs(remote, RemoteHostState::sessions);
    let unlisted = on_macs(remote, RemoteHostState::unlisted);
    let mut unlisted: Vec<SessionEntry> = unlisted.into_iter().map(|(_, s)| s).collect();
    let feeds = listed.iter().map(|(_, s)| s).chain(&unlisted);
    let seen: HashSet<String> = feeds.map(|s| s.session_id.clone()).collect();
    let (peers, now) = (remote.paired(), SystemTime::now());
    for row in services.placed.rows() {
        if seen.contains(&row.session_id) {
            if row.unsure {
                services.placed.confirm(&row.session_id);
            }
            continue;
        }
        let mut entry = row.entry(now);
        let peer = peers.iter().find(|p| p.id.to_string() == row.peer);
        let host = peer.and_then(|p| remote.hosts().get(p.id));
        let connected = host.is_some_and(|h| h.reachability() == Reachability::Connected);
        match peer {
            // Its Mac's list is a moment behind.
            Some(peer) if connected && row.is_fresh(now) && !row.unsure => {
                entry.state = allele_contract::State::Running;
                listed.push((peer.id, entry));
            }
            _ => {
                entry.unreachable = peer.is_some() && !connected;
                unlisted.push(entry);
            }
        }
    }
    (listed, unlisted)
}

/// Which of a paired Mac's sessions to look at.
type Which = fn(&RemoteHostState) -> &[model::SessionEntry];

/// Those sessions of every paired Mac, in the order the Macs were paired.
fn on_macs(remote: &RemoteService, which: Which) -> Vec<(PeerId, SessionEntry)> {
    let now = SystemTime::now();
    let mut sessions = Vec::new();
    for peer in remote.paired() {
        if let Some(host) = remote.hosts().get(peer.id) {
            let entries = entries(&peer.machine_name, &host, which, now);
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

fn entries(
    machine: &str,
    host: &RemoteHostState,
    which: Which,
    now: SystemTime,
) -> Vec<SessionEntry> {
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
    which(host).iter().map(entry).collect()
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
pub(super) fn answer_of(machine: &str, result: Result<Response, CallError>) -> Response {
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

#[path = "route_tests.rs"]
mod tests;
