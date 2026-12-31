//! `sessions.hand_over`: a session passes its work on to a new one that
//! starts at the top level, as if the user had started it (DEV-2171).
//!
//! A create goes one level deeper each time, so a chain of handovers ran into
//! `max_depth` although nobody fanned out. A handover replaces a session, so it
//! isn't checked against that limit. What keeps it from multiplying sessions:
//!
//! - **Once.** A session has at most one successor, and after that it starts no
//!   more sessions, here or on another Mac. So a chain goes on but can't branch.
//! - **Only a session Allele can identify.** A create from an unknown caller
//!   counts as the user's; here that would be a way to hand over without end.
//! - **The place in the cap goes along.** See
//!   [`Predecessor::counted`](crate::session::Predecessor::counted).
//!
//! The check and the claim are one step on the foreground thread, across every
//! window. The claim is a [`Pending`] until the new session exists, and is then
//! written on both sessions. Either end alone is enough to refuse a second one:
//! they can sit in two windows, whose state is saved in two files.
//! A window that was closed at that moment catches up when it opens ([`recall`]).

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::Sender;
use std::time::Duration;

use gpui::{App, AsyncApp, Context, WeakEntity, Window};

use super::protocol::{CreateRequest, ErrorCode, HandOverRequest, Response};
use super::server::Origin;
use super::{create, update_in_main_window};
use crate::actions::SessionCursor;
use crate::app_state::AppState;
use crate::session::{
    Handover, Orchestration, Predecessor, Session, SessionOrigin, SessionStatus, Successor,
};
use crate::state::PersistedState;

type Refusal = (ErrorCode, String);

/// A handover whose new session is still being made.
pub(crate) struct Pending {
    from: Predecessor,
    /// What the new session will be called.
    name: String,
}

/// Run a handover to completion and answer on `reply`.
pub(super) fn spawn(
    request: HandOverRequest,
    origin: Origin,
    reply: Sender<Response>,
    this: WeakEntity<AppState>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx| {
        let answer = run(request, origin, &this, cx).await;
        // A client that hung up is normal, not an error.
        let _ = reply.send(answer);
    })
    .detach();
}

async fn run(
    request: HandOverRequest,
    origin: Origin,
    this: &WeakEntity<AppState>,
    cx: &mut AsyncApp,
) -> Response {
    // `remote::control` refuses it too. No session of a paired Mac is known here.
    if origin != Origin::ThisMac {
        let message = "a session hands over on its own Mac only".to_string();
        return error(ErrorCode::PermissionDenied, message);
    }
    if !create::wait_for_macos(cx).await {
        return create::stands_still();
    }
    let begun = update_in_main_window(this, cx, |state, window, cx| {
        begin(
            &request,
            state,
            cx,
            |state, project, name, prompt, how, cx| {
                state.add_session_to_project_with_details(
                    project, name, None, None, prompt, how, None, window, cx,
                )
            },
        )
    });
    let started = match begun {
        Ok(Ok(started)) => started,
        Ok(Err((code, message))) => return error(code, message),
        Err(e) => return error(ErrorCode::Internal, e.to_string()),
    };
    finish(started, origin, this, cx).await
}

/// How long the caller waits for the new session's folder. Its prompt has its
/// own time after that, or a slow folder would use it up.
const FOLDER_LIMIT: Duration = Duration::from_secs(240);

// The caller hears before the socket gives up, or it would ask again.
const _: () = assert!(
    create::HOLD_LIMIT.as_secs()
        + FOLDER_LIMIT.as_secs()
        + create::PROMPT_CONFIRM_TIMEOUT.as_secs()
        < super::server::REPLY_TIMEOUT.as_secs()
);

/// Wait for the new session's folder and for its agent to take the prompt. If
/// the agent ends instead, undo the handover, also after the caller was told
/// that the folder takes longer.
async fn finish(
    started: create::Started,
    origin: Origin,
    this: &WeakEntity<AppState>,
    cx: &mut AsyncApp,
) -> Response {
    if create::folder_made(&started.session_id, Some(FOLDER_LIMIT), this, cx).await {
        return settle(started, origin, this, cx).await;
    }
    let message = format!(
        "\u{201c}{}\u{201d} (session_id {}) has your work, but its folder is still being made after \
         {}s. Don't hand over again: Allele starts it when the folder is ready. If that fails, or \
         its agent ends at once, the handover is undone and you can. \
         allele_sessions_status answers session_not_found until then, which is no failure",
        started.name,
        started.session_id,
        FOLDER_LIMIT.as_secs()
    );
    let this = this.clone();
    cx.spawn(async move |cx| {
        create::folder_made(&started.session_id, None, &this, cx).await;
        settle(started, origin, &this, cx).await;
    })
    .detach();
    error(ErrorCode::PromptDeliveryUnconfirmed, message)
}

/// [`finish`], once the folder is there.
async fn settle(
    started: create::Started,
    origin: Origin,
    this: &WeakEntity<AppState>,
    cx: &mut AsyncApp,
) -> Response {
    let new = started.session_id.clone();
    match create::confirmed(started, origin, this, cx).await {
        Response::Error {
            code: ErrorCode::AgentExited,
            message,
        } => {
            let undone =
                update_in_main_window(this, cx, |state, window, cx| undo(state, &new, window, cx));
            let message = if undone.unwrap_or(false) {
                message.replace(
                    create::STILL_THERE,
                    "Nothing was handed over: the session is archived, and you can hand over again",
                )
            } else {
                message
            };
            error(ErrorCode::AgentExited, message)
        }
        answer => answer,
    }
}

/// Check, claim and start, on the foreground thread. `make` starts the new
/// session's folder and returns its id.
fn begin(
    request: &HandOverRequest,
    state: &mut AppState,
    cx: &mut Context<AppState>,
    make: impl FnOnce(
        &mut AppState,
        usize,
        String,
        Option<String>,
        Orchestration,
        &mut Context<AppState>,
    ) -> Option<String>,
) -> Result<create::Started, Refusal> {
    let bad = |message: &str| Err((ErrorCode::BadRequest, message.to_string()));
    if request.machine.is_some() {
        return bad("a handover starts on this Mac only. Leave `machine` out. Nothing was started");
    }
    if request.prompt.trim().is_empty() {
        return bad("a handover needs a prompt that says what the new session takes over");
    }

    let (caller, reply_to) = (&request.caller_session_id, &request.caller_reply_to);
    let (caller, reply_to) = (caller.as_deref(), reply_to.as_deref());
    let others = crate::open_windows::others(cx);
    let (from, orchestration) = {
        let mut states = vec![&*state];
        states.extend(others.iter().map(|o| o.read(cx)));
        if let Some(message) = handed_over(&states, caller, reply_to, cx) {
            return Err((ErrorCode::AlreadyHandedOver, message));
        }
        let [session] = callers(&states, caller, reply_to, cx)[..] else {
            return Err((
                ErrorCode::CallerNotKnown,
                "Allele can't tell which of its sessions is asking, so nothing was handed over. \
                 Only a session in one of its open windows can hand over"
                    .to_string(),
            ));
        };
        let from = Predecessor {
            session_id: session.id.clone(),
            name: session.label.clone(),
            counted: session.counts_as_dispatched(),
        };
        (from, session.orchestration)
    };
    // The depth limit doesn't count here, but `0` is how someone turns off
    // every start by an agent.
    let limits = state.user_settings.dispatch;
    if limits.max_depth == 0 {
        let message = create::depth_limit_message(0, &limits);
        return Err((ErrorCode::DepthLimitExceeded, message));
    }

    let create = CreateRequest {
        project: request.project.clone(),
        name: request.name.clone(),
        prompt: request.prompt.clone(),
        orchestration: request.orchestration.unwrap_or(orchestration),
        caller_session_id: None,
        caller_reply_to: None,
        group: request.group.clone(),
        machine: None,
        chain: Vec::new(),
        session_id: None,
    };
    // The prompt goes as it was written: no reply address, nobody to report to.
    // The conversation still shows the user that a session wrote it.
    let sender = crate::stream::Sender::Session(Some(from.name.clone()));
    let own = (
        SessionOrigin::Human,
        Some(create.prompt.clone()),
        Some(sender),
    );
    let started = create::begin_as(
        &create,
        None,
        state,
        cx,
        |_, _| Ok(own),
        |state, project, name, prompt, _, cx| {
            make(state, project, name, prompt, create.orchestration, cx)
        },
    )?;
    tracing::info!(
        "dispatch: {} hands over to {}",
        from.session_id,
        started.session_id
    );
    let name = started.name.clone();
    let pending = Pending { from, name };
    let id = started.session_id.clone();
    state.pending_handovers.insert(id, pending);
    Ok(started)
}

/// The new session exists: write the handover on both. For any other session,
/// nothing. `session` is about to join `state`.
pub(crate) fn landed(state: &mut AppState, session: &mut Session, cx: &mut Context<AppState>) {
    let Some(Pending { from, .. }) = state.pending_handovers.remove(&session.id) else {
        return;
    };
    let to = Successor {
        session_id: session.id.clone(),
        name: session.label.clone(),
    };
    everywhere(state, cx, |state| {
        let archives = state.projects.iter_mut().flat_map(|p| &mut p.archives);
        let old = archives.filter(|a| a.id == from.session_id);
        let mut changed = false;
        for handover in old.map(|a| &mut a.handover) {
            handover.to = Some(to.clone());
            changed = true;
        }
        for old in sessions_mut(state).filter(|s| s.id == from.session_id) {
            old.handover.to = Some(to.clone());
            changed = true;
        }
        changed
    });
    session.handover.from = Some(from);
}

/// The new session's agent ended before it took its prompt, so nobody has the
/// work: put the session away and let the old one try again. Not when somebody
/// has started it again meanwhile, or when it has handed over itself. `true` when it was undone.
fn undo(state: &mut AppState, new: &str, window: &mut Window, cx: &mut Context<AppState>) -> bool {
    let found = state.projects.iter().enumerate().find_map(|(p_idx, p)| {
        let session_idx = p.sessions.iter().position(|s| s.id == new)?;
        Some((p_idx, session_idx))
    });
    let Some((project_idx, session_idx)) = found else {
        return false;
    };
    if state.projects[project_idx].sessions[session_idx].status != SessionStatus::Done {
        return false;
    }
    // Its work went on to another: freeing the old one would make two of it.
    let others = crate::open_windows::others(cx);
    let mut states = vec![&*state];
    states.extend(others.iter().map(|o| o.read(cx)));
    if successor(&states, new).is_some() {
        return false;
    }
    // Restored from the archive later, it is a session like any other.
    let session = &mut state.projects[project_idx].sessions[session_idx];
    session.handover.from = None;
    everywhere(state, cx, |state| {
        let mut changed = false;
        for project in &mut state.projects {
            let sessions = project.sessions.iter_mut().map(|s| &mut s.handover);
            let archives = project.archives.iter_mut().map(|a| &mut a.handover);
            for old in sessions.chain(archives) {
                if old.to.as_ref().is_some_and(|to| to.session_id == new) {
                    old.to = None;
                    changed = true;
                }
            }
        }
        changed
    });
    super::hub::Hub::global().note_discarded(new);
    let cursor = SessionCursor {
        project_idx,
        session_idx,
    };
    state.remove_session(cursor, window, cx);
    true
}

/// Why the caller may start no more sessions, if it has handed over. For every
/// way to start one: a create here, one on another Mac, a second handover.
pub(super) fn handed_over(
    states: &[&AppState],
    caller: Option<&str>,
    reply_to: Option<&str>,
    cx: &App,
) -> Option<String> {
    let sessions = callers(states, caller, reply_to, cx);
    // As it says itself only when no open session fits: it can be archived by
    // now. Otherwise the id can be another session's, whose conversation it
    // resumed.
    let itself = caller.filter(|_| sessions.is_empty());
    let ids = sessions.iter().map(|s| s.id.as_str()).chain(itself);
    ids.into_iter().find_map(|id| {
        let (to, starting) = successor(states, id)?;
        let (name, what) = (&to.name, to.session_id);
        let does = if starting {
            "is handing"
        } else {
            "has handed"
        };
        Some(format!(
            "this session {does} its work over to \u{201c}{name}\u{201d} (session_id {what}), so it \
             starts no more sessions. Leave the rest of the work to that one. Nothing was started"
        ))
    })
}

/// [`handed_over`], as the answer to a create that may go to another Mac.
pub(crate) fn refusal(request: &CreateRequest, cx: &mut App) -> Option<Response> {
    let windows: Vec<_> = crate::open_windows::states(cx)
        .iter()
        .filter_map(WeakEntity::upgrade)
        .collect();
    let states: Vec<&AppState> = windows.iter().map(|w| w.read(cx)).collect();
    let (caller, reply_to) = (&request.caller_session_id, &request.caller_reply_to);
    handed_over(&states, caller.as_deref(), reply_to.as_deref(), cx)
        .map(|message| error(ErrorCode::AlreadyHandedOver, message))
}

/// Write into `state`, a workspace about to open, the handovers that its file
/// missed: its window was closed while the new session was being made. Looks at
/// every open window and at the file of every workspace. `true` when something
/// was missing.
///
/// A file that can't be read is left out, and logged: it must not keep someone
/// from opening another workspace.
pub(crate) fn recall(
    state: &mut PersistedState,
    state_json: &Path,
    states_dir: &Path,
    cx: &mut App,
) -> bool {
    let mut made: HashMap<String, Successor> = HashMap::new();
    let mut note = |id: &str, name: &str, handover: &Handover| {
        if let Some(from) = &handover.from {
            let to = Successor {
                session_id: id.to_string(),
                name: name.to_string(),
            };
            made.insert(from.session_id.clone(), to);
        }
    };
    let files = crate::state::state_files(state_json, states_dir).unwrap_or_else(|e| {
        tracing::warn!("handovers: {} can't be read: {e}", states_dir.display());
        vec![state_json.to_path_buf()]
    });
    for file in files {
        match PersistedState::try_load_from(&file) {
            Ok(saved) => {
                for s in &saved.sessions {
                    note(&s.id, &s.label, &s.handover);
                }
                for a in &saved.archived_sessions {
                    note(&a.id, &a.label, &a.handover);
                }
            }
            Err(e) => tracing::warn!("handovers: {e}"),
        }
    }
    // What a window has not saved yet.
    for window in crate::open_windows::states(cx) {
        let Some(window) = window.upgrade() else {
            continue;
        };
        for project in &window.read(cx).projects {
            for s in &project.sessions {
                note(&s.id, &s.label, &s.handover);
            }
            for a in &project.archives {
                note(&a.id, &a.label, &a.handover);
            }
        }
    }

    let sessions = state.sessions.iter_mut().map(|s| (&s.id, &mut s.handover));
    let archives = state.archived_sessions.iter_mut();
    let archives = archives.map(|a| (&a.id, &mut a.handover));
    let mut changed = false;
    for (id, handover) in sessions.chain(archives) {
        if handover.to.is_none() {
            handover.to = made.get(id).cloned();
            changed |= handover.to.is_some();
        }
    }
    changed
}

/// The sessions a caller can be. By its process first: the conversation id it
/// sends stops being its session's after `/clear`, and two sessions can hold
/// one conversation.
fn callers<'a>(
    states: &[&'a AppState],
    id: Option<&str>,
    reply_to: Option<&str>,
    cx: &App,
) -> Vec<&'a Session> {
    let find = |is_it: &dyn Fn(&Session) -> bool| -> Vec<&'a Session> {
        let projects = states.iter().flat_map(|s| &s.projects);
        let sessions = projects.flat_map(|p| &p.sessions);
        sessions.filter(|s| is_it(s)).collect()
    };
    let by_process = reply_to.map_or_else(Vec::new, |address| {
        find(&|s| super::address::is_of(address, s, cx))
    });
    if !by_process.is_empty() {
        return by_process;
    }
    id.map_or_else(Vec::new, |id| {
        find(&|s| s.id == id || s.claude_session_id() == id)
    })
}

/// Who the session `id` handed over to, and whether that one is still starting.
fn successor(states: &[&AppState], id: &str) -> Option<(Successor, bool)> {
    let projects = || states.iter().flat_map(|s| &s.projects);
    let sessions = || projects().flat_map(|p| &p.sessions);
    let archives = || projects().flat_map(|p| &p.archives);

    let own = sessions().filter(|s| s.id == id).map(|s| &s.handover);
    let own = own.chain(archives().filter(|a| a.id == id).map(|a| &a.handover));
    let own = own.into_iter().find_map(|h| h.to.clone());
    let is_from = |from: &Predecessor| from.session_id == id;
    let by_the_new = || {
        let new = sessions().map(|s| (&s.id, &s.label, &s.handover));
        let archived = archives().map(|a| (&a.id, &a.label, &a.handover));
        let mut new = new.chain(archived);
        let (id, name, _) = new.find(|(_, _, h)| h.from.as_ref().is_some_and(is_from))?;
        Some(Successor {
            session_id: id.clone(),
            name: name.clone(),
        })
    };
    if let Some(to) = own.or_else(by_the_new) {
        return Some((to, false));
    }
    let mut pending = states.iter().flat_map(|s| &s.pending_handovers);
    let (new, pending) = pending.find(|(_, p)| is_from(&p.from))?;
    let to = Successor {
        session_id: new.clone(),
        name: pending.name.clone(),
    };
    Some((to, true))
}

fn sessions_mut(state: &mut AppState) -> impl Iterator<Item = &mut Session> {
    state.projects.iter_mut().flat_map(|p| &mut p.sessions)
}

/// Do `change` in every window, and save those where it changed something.
fn everywhere(
    state: &mut AppState,
    cx: &mut Context<AppState>,
    change: impl Fn(&mut AppState) -> bool,
) {
    if change(state) {
        state.mark_state_dirty();
    }
    for other in crate::open_windows::others(cx) {
        other.update(cx, |state, cx| {
            if change(state) {
                state.mark_state_dirty();
                cx.notify();
            }
        });
    }
}

fn error(code: ErrorCode, message: String) -> Response {
    Response::Error { code, message }
}

#[path = "handover_tests.rs"]
mod tests;
