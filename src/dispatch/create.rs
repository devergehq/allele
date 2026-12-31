//! `sessions.create` — the part that actually starts a session (DEV-415).
//!
//! Everything else on the control socket answers from state already in hand.
//! This provisions a workspace, launches an agent and waits to see the prompt
//! land, so it is the only operation that cannot be answered synchronously.
//!
//! ## Why the reply comes back late
//!
//! Validation and launch run on the GPUI foreground thread; the wait for the
//! prompt cannot, because it takes seconds and would freeze the UI. So the
//! whole operation runs as a detached task holding the socket's reply channel,
//! and the socket thread — already blocked on `recv_timeout` — simply gets its
//! answer when there is one. The drain loop is never held up.
//!
//! ## Success means the prompt landed, not that the PTY was written to
//!
//! Allele delivers an initial prompt as a bracketed paste followed by a bare
//! carriage return on an 80ms timer, racing the agent's TUI boot. That has
//! only ever been exercised one session at a time by a human. Twenty
//! simultaneous dispatches on a loaded machine is a different test, and the
//! failure mode is a session that sits there having consumed nothing.
//!
//! So success is reported only once allele *observes* the prompt being
//! submitted — via the same hook events that drive the sidebar. On timeout the
//! session is deliberately **left alive and visible**: a human can see an idle
//! session and recover it, whereas a phantom success reported to an
//! orchestrator is unrecoverable, because nothing ever looks at it again.
//!
//! ## A person at a paired Mac (DEV-1194)
//!
//! They get what New Session gives them here: a session of their own, outside
//! the cap and the depth limit, with their prompt as they wrote it. The answer
//! comes once the session exists, prompt or not, because they are looking at
//! it from then on.

use std::sync::mpsc::Sender;
use std::time::Duration;

use gpui::{AsyncApp, WeakEntity};

use crate::app_state::AppState;
use crate::dispatch::address;
use crate::dispatch::admission;
use crate::dispatch::handover::handed_over;
use crate::dispatch::protocol::{
    AskedBy, CreateRequest, CreatedSession, ErrorCode, Response, SessionState,
};
use crate::dispatch::server::Origin;
use crate::dispatch::update_in_main_window;
use crate::session::{SessionOrigin, SessionStatus};
use crate::{agents, git};

/// How long to wait for the agent to consume its prompt before giving up on
/// confirming it. Generous: a cold agent on a busy machine can take a while to
/// draw its first frame, and a false `prompt_delivery_unconfirmed` would send
/// an orchestrator chasing a session that is fine.
pub(super) const PROMPT_CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// When to re-send the submit keystroke, as milliseconds after the initial
/// send, if `user_prompt_submit` still has not been observed (DEV-426).
///
/// Allele types an initial prompt as a bracketed paste followed by a bare
/// carriage return on an 80ms timer, racing the agent's TUI boot. That race
/// has now been lost twice in production, in two different ways: once to
/// first-run onboarding swallowing the paste, and once in a perfectly ordinary
/// environment where the paste landed in the input box and the carriage return
/// simply did not submit it. The timer is not fragile only under onboarding —
/// it is fragile.
///
/// **Only the submit is retried, never the paste.** A duplicated carriage
/// return on an empty input is a no-op; a duplicated paste would send the
/// prompt twice. That asymmetry is the entire reason this is safe to do
/// blindly, without reading the terminal back.
///
/// Backoff rather than a tight loop: if the TUI is still booting, hammering it
/// achieves nothing, and the later attempts cover the slow-machine case that a
/// short fixed retry would miss.
const SUBMIT_RETRIES_MS: [u128; 7] = [1_000, 2_500, 5_000, 10_000, 20_000, 40_000, 80_000];

/// Run a create request to completion and answer on `reply`.
pub(crate) fn spawn(
    request: CreateRequest,
    origin: Origin,
    reply: Sender<Response>,
    this: WeakEntity<AppState>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx| {
        let response = run(request, origin, &this, cx).await;
        // A client that hung up is normal, not an error.
        let _ = reply.send(response);
    })
    .detach();
}

/// How long a request waits for a frozen macOS before it is refused (DEV-2077).
/// With [`PROMPT_CONFIRM_TIMEOUT`] it stays under the socket's
/// [`REPLY_TIMEOUT`](super::server::REPLY_TIMEOUT): a session started after its
/// caller has given up would be started a second time by the caller.
pub(super) const HOLD_LIMIT: Duration = Duration::from_secs(150);

/// Wait while macOS stands still. False if it still does after [`HOLD_LIMIT`].
/// Only an agent's request waits. One without a calling session is a person's,
/// from another Mac or a shell. An agent at a paired Mac is refused at once: its
/// right to ask was checked before this and may be gone after a wait, and a
/// waiting request holds up the person's own from that Mac.
async fn may_start(request: &CreateRequest, asked_by: Option<AskedBy>, cx: &mut AsyncApp) -> bool {
    if asked_by == Some(AskedBy::Agent) {
        return !cx.update(|cx| crate::freeze::watch::holds(cx));
    }
    request.caller_session_id.is_none() || wait_for_macos(cx).await
}

/// The wait of [`may_start`], for an agent on this Mac.
pub(super) async fn wait_for_macos(cx: &mut AsyncApp) -> bool {
    let mut waited = Duration::ZERO;
    while cx.update(|cx| crate::freeze::watch::holds(cx)) {
        if waited >= HOLD_LIMIT {
            return false;
        }
        cx.background_executor().timer(POLL_INTERVAL).await;
        waited += POLL_INTERVAL;
    }
    true
}

pub(super) fn stands_still() -> Response {
    error(
        ErrorCode::CapacityExceeded,
        "macOS on this Mac stands still, probably over an unanswered permission \
         question, so Allele starts no sessions by itself. Nothing was started. \
         The user has been told; try again in a few minutes"
            .to_string(),
    )
}

pub(super) async fn run(
    request: CreateRequest,
    origin: Origin,
    this: &WeakEntity<AppState>,
    cx: &mut AsyncApp,
) -> Response {
    let asked_by = origin.asked_by();
    if !may_start(&request, asked_by, cx).await {
        return stands_still();
    }
    let started = match update_in_main_window(this, cx, |state, window, cx| {
        begin(&request, asked_by, state, window, cx)
    }) {
        Ok(inner) => inner,
        Err(e) => return error(ErrorCode::Internal, e.to_string()),
    };

    let started = match started {
        Ok(s) => s,
        Err((code, message)) => return error(code, message),
    };
    confirmed(started, origin, this, cx).await
}

/// Wait until a session's folder is made, or making it has failed. False if it
/// still isn't after `limit`; without one, it waits as long as it takes.
pub(super) async fn folder_made(
    session_id: &str,
    limit: Option<Duration>,
    this: &WeakEntity<AppState>,
    cx: &mut AsyncApp,
) -> bool {
    let mut waited = Duration::ZERO;
    loop {
        let loading = update_in_main_window(this, cx, |state, _window, cx| {
            observe(state, session_id, cx).is_some_and(|o| o.loading)
        });
        if !loading.unwrap_or(false) {
            return true;
        }
        if limit.is_some_and(|limit| waited >= limit) {
            return false;
        }
        cx.background_executor().timer(POLL_INTERVAL).await;
        waited += POLL_INTERVAL;
    }
}

/// Wait for what whoever asked is told about the session that was started.
pub(super) async fn confirmed(
    started: Started,
    origin: Origin,
    this: &WeakEntity<AppState>,
    cx: &mut AsyncApp,
) -> Response {
    if origin.asked_by() == Some(AskedBy::Person) {
        return opened(started, this, cx).await;
    }

    // Wait for allele to observe the prompt being submitted, re-sending the
    // submit keystroke on a backoff until it does. See `SUBMIT_RETRIES_MS`.
    let deadline = PROMPT_CONFIRM_TIMEOUT.as_millis() / POLL_INTERVAL.as_millis();
    let mut retries = SUBMIT_RETRIES_MS.iter().peekable();
    let mut elapsed_ms: u128 = 0;

    for _ in 0..deadline {
        cx.background_executor().timer(POLL_INTERVAL).await;
        elapsed_ms += POLL_INTERVAL.as_millis();

        if let Some(&&due) = retries.peek() {
            if elapsed_ms >= due {
                retries.next();
                let _ = update_in_main_window(this, cx, |state, _window, cx| {
                    crate::dispatch::pty::submit(state, &started.session_id, cx)
                });
            }
        }

        let state = update_in_main_window(this, cx, |state, _window, cx| {
            observe(state, &started.session_id, cx)
        });
        match state {
            Ok(Some(observed))
                if consumed_prompt(observed.status)
                    && observed.status != started.claimed_status =>
            {
                return Response::Created {
                    session: Box::new(CreatedSession {
                        session_id: started.session_id,
                        name: started.name,
                        project: started.project,
                        state: SessionState::from(observed.status),
                        // Resolved here rather than at launch: the socket does
                        // not exist until the agent has booted, and by now
                        // allele has watched it consume a prompt, so it has.
                        reply_to: observed.reply_to,
                        machine: None,
                        missing_there: None,
                        chosen_because: None,
                    }),
                };
            }
            Ok(Some(observed)) if observed.status == SessionStatus::Done => {
                let shown = update_in_main_window(this, cx, |state, _window, cx| {
                    last_words(origin, || {
                        crate::dispatch::pty::last_lines(state, &started.session_id, LAST_LINES, cx)
                    })
                });
                return ended(&started, origin, &shown.unwrap_or_default());
            }
            // The session vanished — closed by a human mid-create, most
            // likely. Report rather than spin to the deadline.
            Ok(None) => {
                let why = update_in_main_window(this, cx, |state, _window, _cx| {
                    state.failed_creates.remove(&started.session_id)
                });
                return match why {
                    Ok(Some(why)) => error(
                        ErrorCode::CloneFailed,
                        format!("\u{201c}{}\u{201d} was not started: {why}", started.name),
                    ),
                    _ => error(
                        ErrorCode::Internal,
                        "session disappeared before its prompt was confirmed".to_string(),
                    ),
                };
            }
            Ok(Some(_)) => continue,
            Err(e) => return lost_sight(&started, &e),
        }
    }

    error(
        ErrorCode::PromptDeliveryUnconfirmed,
        format!(
            "session {} started as \"{}\" but allele did not observe its prompt \
             within {}s, after {} submit attempts. The session is alive and visible \
             in the sidebar, and the prompt is most likely sitting unsent in its \
             input box — pressing Enter in that session will start it.",
            started.session_id,
            started.name,
            PROMPT_CONFIRM_TIMEOUT.as_secs(),
            SUBMIT_RETRIES_MS.len() + 1,
        ),
    )
}

/// How many lines of the terminal say why an agent ended.
const LAST_LINES: usize = 5;

/// What the terminal showed, for an agent on this Mac. One on a paired Mac isn't
/// given it: what stands there can be private, and it need not see this Mac's
/// screens to know that the session ended.
fn last_words(origin: Origin, read: impl FnOnce() -> Vec<String>) -> Vec<String> {
    if origin == Origin::ThisMac {
        read()
    } else {
        Vec::new()
    }
}

/// Where a session is whose agent ended at once. Not after a handover.
pub(super) const STILL_THERE: &str = "The session is still in the sidebar, as done. Nothing runs \
     in it, so discard it before you create another";

/// The agent's process ended before it was seen to take its prompt (DEV-2211).
fn ended(started: &Started, origin: Origin, shown: &[String]) -> Response {
    let mut message = format!(
        "session {} started as \u{201c}{}\u{201d}, but its agent ended before Allele saw it take \
         its prompt. {STILL_THERE}",
        started.session_id, started.name
    );
    if !shown.is_empty() {
        message += &format!(". Its terminal last showed:\n{}", shown.join("\n"));
    }
    // An Allele that doesn't say who asks is older than `agent_exited`. It drops
    // the whole connection over a code it doesn't know.
    let code = if origin == Origin::PairedMac(None) {
        ErrorCode::PromptDeliveryUnconfirmed
    } else {
        ErrorCode::AgentExited
    };
    error(code, message)
}

/// How long a person's create waits for its session. A pull and a clone can be
/// slow. Under the socket's [`REPLY_TIMEOUT`](super::server::REPLY_TIMEOUT), so
/// that they still get an answer.
const OPEN_LIMIT: Duration = Duration::from_secs(280);

/// Answer a person once their session is there to open. It isn't watched for its
/// prompt, and Enter is not sent again: they have it open, and Enter could
/// answer what it asks them.
async fn opened(started: Started, this: &WeakEntity<AppState>, cx: &mut AsyncApp) -> Response {
    let mut waited = Duration::ZERO;
    while waited < OPEN_LIMIT {
        cx.background_executor().timer(POLL_INTERVAL).await;
        waited += POLL_INTERVAL;
        let look = update_in_main_window(this, cx, |state, _window, cx| {
            observe(state, &started.session_id, cx)
                .ok_or_else(|| state.failed_creates.remove(&started.session_id))
        });
        match look {
            Ok(Ok(observed)) if observed.loading => {}
            Ok(Ok(observed)) => {
                return Response::Created {
                    session: Box::new(CreatedSession {
                        session_id: started.session_id,
                        name: started.name,
                        project: started.project,
                        state: SessionState::from(observed.status),
                        reply_to: observed.reply_to,
                        machine: None,
                        missing_there: None,
                        chosen_because: None,
                    }),
                }
            }
            Ok(Err(reason)) => {
                let reason = reason.map_or(".".to_string(), |r| format!(": {r}"));
                return error(
                    ErrorCode::CloneFailed,
                    format!("\u{201c}{}\u{201d} was not started{reason}", started.name),
                );
            }
            Err(e) => return lost_sight(&started, &e),
        }
    }
    error(
        ErrorCode::Internal,
        format!(
            "\u{201c}{}\u{201d} is still being set up. It shows in the sidebar when it is ready.",
            started.name
        ),
    )
}

/// Its window went while its caller waited. The session may well come back with
/// its workspace. Until then it is in no window, so its status says "not found".
fn lost_sight(started: &Started, why: &crate::errors::AlleleError) -> Response {
    let Started {
        session_id, name, ..
    } = started;
    error(
        ErrorCode::Internal,
        format!(
            "\u{201c}{name}\u{201d} was started, with the id {session_id}, but then Allele lost \
             sight of it: {why}. If its workspace was closed, allele_sessions_status doesn't find \
             it until that is open again. Don't create it again before you have looked there"
        ),
    )
}

pub(super) struct Started {
    pub(super) session_id: String,
    pub(super) name: String,
    project: String,
    /// The session's status at the moment its id was claimed.
    ///
    /// Confirmation requires a *transition* away from this, so a session that
    /// was already past the prompt cannot be reported as having consumed one
    /// it never received (DEV-601).
    claimed_status: SessionStatus,
}

/// What the poll loop needs to see each tick: the session's status, and — once
/// its agent has booted far enough to bind a socket — its address.
///
/// Read together in one foreground hop rather than two, so the address can
/// never describe a different moment than the status it is reported beside.
struct Observed {
    status: SessionStatus,
    /// Its folder is still being made, so there is no session to open yet.
    loading: bool,
    reply_to: Option<String>,
}

/// Validate and launch, on the foreground thread.
///
/// Every failure here is a code. Allele's interactive creation paths — the
/// Relocate modal on a missing source path, the confirmation on a dirty
/// worktree — are pre-empted by checking the same conditions first, because a
/// modal raised for a caller that is not a person is a hang.
fn begin(
    request: &CreateRequest,
    asked_by: Option<AskedBy>,
    state: &mut AppState,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<AppState>,
) -> Result<Started, (ErrorCode, String)> {
    begin_with(
        request,
        asked_by,
        state,
        cx,
        |state, project, name, prompt, id, cx| {
            state.add_session_to_project_with_details(
                project,
                name,
                None,
                None,
                prompt,
                request.orchestration,
                id,
                window,
                cx,
            )
        },
    )
}

/// [`begin`], with `make` to start the session's folder and return its id, which
/// is the one it is given, if any. A test makes none.
pub(super) fn begin_with(
    request: &CreateRequest,
    asked_by: Option<AskedBy>,
    state: &mut AppState,
    cx: &mut gpui::Context<AppState>,
    make: impl FnOnce(
        &mut AppState,
        usize,
        String,
        Option<String>,
        Option<String>,
        &mut gpui::Context<AppState>,
    ) -> Option<String>,
) -> Result<Started, (ErrorCode, String)> {
    let start = |state: &AppState, cx: &mut gpui::Context<AppState>| {
        // A person's own session is neither counted nor limited, as one started
        // in this Mac's window isn't.
        if asked_by == Some(AskedBy::Person) {
            return Ok(own_session(&request.prompt));
        }
        let depth = admit(request, state, cx)?;
        Ok(dispatched(request, asked_by, depth, state))
    };
    let given = given_id(request, asked_by);
    begin_as(request, given, state, cx, start, make)
}

/// The part that a create and a [handover](super::handover) share. `start` says
/// whether the caller may, and what the new session is recorded as and told.
pub(super) fn begin_as(
    request: &CreateRequest,
    given: Option<String>,
    state: &mut AppState,
    cx: &mut gpui::Context<AppState>,
    start: impl FnOnce(&AppState, &mut gpui::Context<AppState>) -> Result<Start, (ErrorCode, String)>,
    make: impl FnOnce(
        &mut AppState,
        usize,
        String,
        Option<String>,
        Option<String>,
        &mut gpui::Context<AppState>,
    ) -> Option<String>,
) -> Result<Started, (ErrorCode, String)> {
    let project_idx = state
        .projects
        .iter()
        .position(|p| p.name == request.project || p.id == request.project)
        .ok_or_else(|| {
            (
                ErrorCode::ProjectNotRegistered,
                format!("no project named or identified by {:?}", request.project),
            )
        })?;

    let source_path = state.projects[project_idx].source_path.clone();
    if !source_path.exists() {
        return Err((
            ErrorCode::SourcePathMissing,
            format!("project source {} no longer exists", source_path.display()),
        ));
    }

    // The UI asks the user whether to proceed with a dirty tree. Dispatch
    // refuses instead: the alternative is silently copying someone's
    // uncommitted work into twenty clones.
    if git::is_working_tree_dirty(&source_path) {
        return Err((
            ErrorCode::WorktreeDirty,
            format!(
                "{} has uncommitted changes; commit or stash before dispatching",
                source_path.display()
            ),
        ));
    }

    // An agent must actually be resolvable, or the session opens on a bare
    // shell and silently never answers anyone.
    if !agent_set_up(state) {
        return Err((
            ErrorCode::AgentNotConfigured,
            "no enabled agent with a resolvable binary".to_string(),
        ));
    }

    let (origin, prompt, sender) = start(state, cx)?;

    if let Some(id) = &given {
        check_id(id, state, cx)?;
    }

    // Validated *before* a workspace is provisioned, so a refused group does
    // not leave a clone and a branch behind for a request that failed. Interned
    // in the same step, which is what makes `Review` join an existing `review`
    // rather than creating a second group (DEV-853).
    let group = match request.group.as_deref() {
        Some(raw) => state.projects[project_idx]
            .intern_group(raw)
            .map_err(|e| (ErrorCode::BadRequest, e.message()))?,
        None => None,
    };

    let name = unique_name(state, request.name.trim());

    // The id comes back from the call that minted it (DEV-601).
    //
    // It used to be inferred: snapshot `sessions` before, then take the first
    // entry in `loading_sessions` that was not in that snapshot. The snapshot
    // never included `loading_sessions`, and the new session is appended last,
    // so any other entry already provisioning — a concurrent dispatch, a
    // human's New Session, or a discard's "(archiving)" placeholder — was
    // claimed in its place. Deterministic, not a race: wrong every time the
    // list was non-empty. The caller then received a foreign id, the dispatch
    // attribution was filed under it (leaving the real session `human` and
    // undiscardable), and the submit retries below were typed into someone
    // else's terminal.
    let session_id =
        make(state, project_idx, name.clone(), prompt.clone(), given, cx).ok_or_else(|| {
            (
                ErrorCode::CloneFailed,
                "allele did not begin provisioning a session folder".to_string(),
            )
        })?;
    // Before the prompt is typed, which waits for the session to start.
    if let (Some(sender), Some(prompt)) = (sender, &prompt) {
        crate::senders::record(&session_id, &sender, prompt);
    }

    // A session created a moment ago cannot already have consumed a prompt.
    // If one has, the id does not describe this request, and confirming it
    // would report success for a prompt this caller never delivered. The id
    // fix above should make this unreachable; it is here so that any future
    // path handing back a stale or already-running session fails loudly
    // instead of silently certifying someone else's work.
    let claimed_status = observe(state, &session_id, cx)
        .map(|observed| observed.status)
        .unwrap_or(SessionStatus::Suspended);
    if consumed_prompt(claimed_status) {
        return Err((
            ErrorCode::Internal,
            format!(
                "session {session_id} had already consumed a prompt when it was claimed, \
                 so it cannot be the session this request created"
            ),
        ));
    }

    // Recorded against the loading session so attribution survives even if
    // provisioning fails and a human is left looking at the wreckage. A
    // person's own is recorded too: it says that nobody at this window asked,
    // so the keyboard and the selection stay where they are.
    state
        .pending_dispatch_origins
        .insert(session_id.clone(), origin);
    // Likewise the group: the clone lands asynchronously, so there is no
    // `Session` to set it on yet. Claimed at materialisation (DEV-853).
    if let Some(group) = group {
        state
            .pending_session_groups
            .insert(session_id.clone(), group);
    }

    Ok(Started {
        session_id,
        name,
        project: state.projects[project_idx].name.clone(),
        claimed_status,
    })
}

/// The id that a paired Mac's agent gives its new session (DEV-2199).
fn given_id(request: &CreateRequest, asked_by: Option<AskedBy>) -> Option<String> {
    let given = request.session_id.clone();
    given.filter(|_| asked_by == Some(AskedBy::Agent))
}

/// Files and folders are named by it, so it has to look like one of ours, and
/// it may not be another session's.
fn check_id(
    id: &str,
    state: &AppState,
    cx: &mut gpui::Context<AppState>,
) -> Result<(), (ErrorCode, String)> {
    let ours = uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id);
    let has = |state: &AppState| {
        let mut starting = state.projects.iter().flat_map(|p| &p.loading_sessions);
        // An archive is kept in git under its session's id.
        let mut archived = state.projects.iter().flat_map(|p| &p.archives);
        find_session(state, id).is_some()
            || starting.any(|s| s.id == id)
            || archived.any(|a| a.id == id)
    };
    let others = crate::open_windows::others(cx);
    if ours && !has(state) && !others.iter().any(|o| has(o.read(cx))) {
        return Ok(());
    }
    Err((
        ErrorCode::BadRequest,
        "the new session's id is not a free one".to_string(),
    ))
}

/// Whether an agent would start for a project. Its `allele.json` can choose
/// which one, but not that there is none: `agents::resolve` falls back to any.
pub(crate) fn agent_set_up(state: &AppState) -> bool {
    agents::resolve(&state.user_settings.agents, None, None, None).is_some()
}

/// What this Mac's limits say about one more dispatched session.
pub(crate) struct Room {
    /// Dispatched sessions there are now, in every window.
    pub live: usize,
    /// From the user's settings, never the request: see
    /// [`admission::DispatchLimits`].
    pub limits: admission::DispatchLimits,
    /// The new session's depth, or which limit is in the way.
    pub depth: Result<u8, ErrorCode>,
}

/// Whether `creator` may have one more. Changes and announces nothing.
pub(crate) fn room(
    creator: &SessionOrigin,
    state: &AppState,
    cx: &mut gpui::Context<AppState>,
) -> Room {
    let limits = state.user_settings.dispatch;
    let live = admission::live_dispatched_count(state)
        + crate::open_windows::others(cx)
            .iter()
            .map(|o| admission::live_dispatched_count(o.read(cx)))
            .sum::<usize>();
    Room {
        live,
        limits,
        depth: admission::admit(creator, live, &limits),
    }
}

/// The depth of the session an agent asks for, or why it may not have one.
fn admit(
    request: &CreateRequest,
    state: &AppState,
    cx: &mut gpui::Context<AppState>,
) -> Result<u8, (ErrorCode, String)> {
    // Depth comes from allele's own record of the calling session, not from
    // the request. An unknown caller is depth 0 — see `caller_session_id`.
    //
    // The caller may sit in another workspace window, and the cap counts every
    // window's dispatched sessions: one process, one cap (DEV-1506).
    let others = crate::open_windows::others(cx);
    let mut states = vec![state];
    states.extend(others.iter().map(|o| o.read(cx)));
    let (caller, reply_to) = (&request.caller_session_id, &request.caller_reply_to);
    if let Some(message) = handed_over(&states, caller.as_deref(), reply_to.as_deref(), cx) {
        return Err((ErrorCode::AlreadyHandedOver, message));
    }
    let caller_origin = request
        .caller_session_id
        .as_deref()
        .and_then(|id| {
            find_session_origin(state, id).or_else(|| {
                others
                    .iter()
                    .find_map(|o| find_session_origin(o.read(cx), id))
            })
        })
        .unwrap_or(SessionOrigin::Human);

    let Room {
        live,
        limits,
        depth,
    } = room(&caller_origin, state, cx);
    depth.map_err(|code| {
        // Announced on the `allele.ext/1` stream, because a refusal leaves no
        // trace in any session's state for a subscriber to notice (DEV-1254).
        let (wire, limit) = match code {
            ErrorCode::DepthLimitExceeded => (
                allele_contract::ErrorCode::DepthLimitExceeded,
                u64::from(limits.max_depth),
            ),
            _ => (
                allele_contract::ErrorCode::CapacityExceeded,
                limits.max_sessions as u64,
            ),
        };
        crate::dispatch::hub::Hub::global().dispatch_refused(
            request.caller_session_id.clone(),
            wire,
            caller_origin.depth().saturating_add(1),
            limit,
        );
        let message = match code {
            ErrorCode::DepthLimitExceeded => depth_limit_message(caller_origin.depth(), &limits),
            _ => format!(
                "{live} dispatched sessions already running (limit {})",
                limits.max_sessions
            ),
        };
        (code, message)
    })
}

/// What a new session is recorded as, what it is told, and who told it when
/// that was not the user.
pub(super) type Start = (SessionOrigin, Option<String>, Option<crate::stream::Sender>);

/// A person's own session: their prompt as they wrote it, or none.
fn own_session(prompt: &str) -> Start {
    let prompt = (!prompt.trim().is_empty()).then(|| prompt.to_string());
    (SessionOrigin::Human, prompt, None)
}

/// A session an agent asked for, at `depth`.
fn dispatched(
    request: &CreateRequest,
    asked_by: Option<AskedBy>,
    depth: u8,
    state: &AppState,
) -> Start {
    // From `control.sock` a chain is only a claim. `remote::control` has gone
    // through a paired Mac's.
    if let (Some(AskedBy::Agent), Some(from)) = (asked_by, request.chain.last()) {
        let origin = SessionOrigin::Dispatched {
            by_session_id: from.session_id.clone(),
            by_label: from.to_string(),
            depth,
            chain: request.chain.clone(),
        };
        let who: Vec<String> = request.chain.iter().map(ToString::to_string).collect();
        tracing::info!(
            "dispatch: a session is started by {}",
            who.join(" \u{203a} ")
        );
        let prompt = address::compose_from_paired_mac(from, &request.prompt);
        let sender = crate::stream::Sender::Session(Some(from.to_string()));
        return (origin, Some(prompt), Some(sender));
    }
    let caller = request
        .caller_session_id
        .as_deref()
        .and_then(|id| find_session(state, id));
    let by_label = caller
        .map(|s| s.label.clone())
        .unwrap_or_else(|| "an agent".to_string());
    let origin = SessionOrigin::Dispatched {
        by_session_id: by_session_id(caller, request.caller_session_id.as_deref()),
        by_label: by_label.clone(),
        depth,
        chain: caller.map_or_else(Vec::new, |s| s.origin.chain_through(&s.id, &s.label)),
    };

    // The reply address goes into the prompt rather than being left to the
    // dispatcher to state, because a dispatcher cannot state it correctly:
    // `ListAgents` does not list self, and its sidebar name is not the name
    // its process answers to. When there is no address, the worker is told
    // that in its first line — see `dispatch_preamble`. See DEV-440.
    let prompt =
        address::compose_dispatch_prompt(request.caller_reply_to.as_deref(), &request.prompt);
    let sender = crate::stream::Sender::Session(Some(by_label));
    (origin, Some(prompt), Some(sender))
}

/// A name no session has ever carried, live or archived.
///
/// Uniqueness across *time*, not across live sessions. `ListAgents` shows only
/// live ones, so a dead session's name is exactly the one that collides — and
/// because bare-name addressing is keyed on the string and resolves to the
/// newest holder, a reused name silently retargets an orchestrator that
/// amortised it. Allele persists every session it has created and is the only
/// component positioned to prevent that.
fn unique_name(state: &AppState, requested: &str) -> String {
    let mut taken = std::collections::HashSet::new();
    for project in state.projects.iter() {
        taken.extend(project.sessions.iter().map(|s| s.label.clone()));
        taken.extend(project.loading_sessions.iter().map(|l| l.label.clone()));
        taken.extend(project.archives.iter().map(|a| a.label.clone()));
    }
    unique_name_among(&taken, requested)
}

/// The pure half of [`unique_name`], so the rule can be tested without an app.
fn unique_name_among(taken: &std::collections::HashSet<String>, requested: &str) -> String {
    let requested = if requested.is_empty() {
        "Dispatched"
    } else {
        requested
    };
    if !taken.contains(requested) {
        return requested.to_string();
    }
    for n in 2..1000 {
        let candidate = format!("{requested} {n}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    format!("{requested} {}", uuid::Uuid::new_v4())
}

/// The live session a caller id names. The MCP server sends the caller's
/// Claude conversation id, which equals its Allele id only until the
/// conversation rotates, so either is accepted.
pub(crate) fn find_session<'a>(
    state: &'a AppState,
    session_id: &str,
) -> Option<&'a crate::session::Session> {
    state
        .projects
        .iter()
        .flat_map(|p| p.sessions.iter())
        .find(|s| s.id == session_id || s.claude_session_id() == session_id)
}

fn find_session_origin(state: &AppState, session_id: &str) -> Option<SessionOrigin> {
    find_session(state, session_id).map(|s| s.origin.clone())
}

/// What a dispatched session records as its parent: the caller's Allele id
/// when the caller is a known session, so the feed's `parent` names a
/// `session_id` (DEV-1268). An unknown caller is kept as sent.
fn by_session_id(caller: Option<&crate::session::Session>, sent: Option<&str>) -> String {
    caller
        .map(|s| s.id.clone())
        .or_else(|| sent.map(String::from))
        .unwrap_or_default()
}

fn observe(state: &AppState, session_id: &str, cx: &gpui::App) -> Option<Observed> {
    if state
        .projects
        .iter()
        .any(|p| p.loading_sessions.iter().any(|l| l.id == session_id))
    {
        // Still cloning. Not a status yet, but not gone either — and with no
        // process there is nothing to address.
        return Some(Observed {
            status: SessionStatus::Suspended,
            loading: true,
            reply_to: None,
        });
    }
    state
        .projects
        .iter()
        .flat_map(|p| p.sessions.iter())
        .find(|s| s.id == session_id)
        .map(|s| Observed {
            status: s.status,
            loading: false,
            reply_to: address::for_session(s, cx),
        })
}

/// Whether a status implies the agent consumed its prompt.
///
/// `Running` is set from `user_prompt_submit` and the tool-use hooks, all of
/// which mean the prompt landed. The attention states are included because an
/// agent that has already reached a permission prompt or finished a turn
/// plainly read something — treating those as unconfirmed would report failure
/// for a session that is further along than the one we were waiting for.
fn consumed_prompt(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Running | SessionStatus::AwaitingInput | SessionStatus::ResponseReady
    )
}

fn error(code: ErrorCode, message: String) -> Response {
    Response::Error { code, message }
}

/// Why a caller at `caller_depth` was refused under `limits`.
///
/// States the caller's depth beside the limit, because once the limit is
/// configurable "dispatched sessions may not dispatch" is no longer true in
/// general — at depth 2 a worker may. Deliberately does **not** name the
/// setting: the reader is an orchestrator running the very rule the limit
/// exists to stop, and telling it where the limit lives invites it to edit
/// the owner's settings rather than do the work itself.
pub(super) fn depth_limit_message(caller_depth: u8, limits: &admission::DispatchLimits) -> String {
    if limits.max_depth == 0 {
        return "dispatch is turned off on this machine (depth limit 0)".to_string();
    }
    format!(
        "this session is at dispatch depth {caller_depth} and the depth limit is {}, \
         so it may not dispatch",
        limits.max_depth
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    // ── What a dispatched session records as its parent (DEV-1268) ─────

    use crate::app_state::fixture::Fixture;
    use crate::project::Project;
    use crate::session::Session;
    use gpui::TestAppContext;

    /// A project holding one session `lead` whose conversation has rotated
    /// to `conv-lead`, as it does after `/clear` or a resume.
    fn rotated_lead() -> Project {
        let mut p = Project::new("alpha".to_string(), std::path::PathBuf::from("/tmp/alpha"));
        let now = std::time::SystemTime::now();
        let mut lead = Session::suspended_from_persisted(
            "lead".into(),
            "Lead".into(),
            now,
            now,
            Duration::ZERO,
            None,
            crate::session::Orchestration::Full,
        );
        lead.claude_session_id = Some("conv-lead".into());
        p.sessions.push(lead);
        p
    }

    fn recorded(fx: &Fixture, cx: &mut TestAppContext, sent: Option<&str>) -> String {
        fx.update(cx, |state, _w, _cx| {
            by_session_id(sent.and_then(|id| find_session(state, id)), sent)
        })
    }

    /// The MCP server sends the caller's conversation id; the child must
    /// record the caller's Allele id, which is what the feed's `session_id`
    /// carries.
    #[gpui::test]
    fn a_caller_known_by_its_conversation_id_is_recorded_by_its_allele_id(cx: &mut TestAppContext) {
        let fx = Fixture::with_projects(vec![rotated_lead()], cx);
        assert_eq!(recorded(&fx, cx, Some("conv-lead")), "lead");
        assert_eq!(recorded(&fx, cx, Some("lead")), "lead");
    }

    /// Unchanged from before DEV-1268: an id that names no session is kept
    /// as sent, and no caller at all records nothing.
    #[gpui::test]
    fn an_unknown_or_absent_caller_is_recorded_as_sent(cx: &mut TestAppContext) {
        let fx = Fixture::with_projects(vec![rotated_lead()], cx);
        assert_eq!(recorded(&fx, cx, Some("conv-gone")), "conv-gone");
        assert_eq!(recorded(&fx, cx, None), "");
    }

    fn taken(names: &[&str]) -> HashSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn an_unused_name_is_returned_unchanged() {
        assert_eq!(unique_name_among(&taken(&[]), "Fix Auth"), "Fix Auth");
    }

    /// The point of the rule: an *archived* session's name must still be
    /// treated as taken. `ListAgents` shows only live sessions, so a dead
    /// session's name is exactly the one that collides — and bare-name
    /// addressing resolves to the newest holder, silently retargeting an
    /// orchestrator that amortised it.
    #[test]
    fn a_dead_sessions_name_is_still_taken() {
        assert_eq!(
            unique_name_among(&taken(&["Fix Auth"]), "Fix Auth"),
            "Fix Auth 2"
        );
    }

    #[test]
    fn suffixes_skip_past_existing_suffixes() {
        let t = taken(&["Fix Auth", "Fix Auth 2", "Fix Auth 3"]);
        assert_eq!(unique_name_among(&t, "Fix Auth"), "Fix Auth 4");
    }

    /// An empty name would otherwise produce a bare suffix like " 2", which is
    /// unaddressable and unreadable in a sidebar.
    #[test]
    fn an_empty_name_gets_a_usable_default() {
        assert_eq!(unique_name_among(&taken(&[]), ""), "Dispatched");
        assert_eq!(
            unique_name_among(&taken(&["Dispatched"]), ""),
            "Dispatched 2"
        );
    }

    /// Success means the agent read its prompt. `Idle` is what a session that
    /// started and consumed nothing looks like — reporting success there is
    /// the phantom this whole wait exists to prevent.
    #[test]
    fn idle_does_not_count_as_having_consumed_the_prompt() {
        assert!(!consumed_prompt(SessionStatus::Idle));
        assert!(!consumed_prompt(SessionStatus::Suspended));
        assert!(!consumed_prompt(SessionStatus::Done));
    }

    /// A session already blocked on a permission prompt, or already finished a
    /// turn, has plainly read something — treating those as unconfirmed would
    /// report failure for a session further along than the one we waited for.
    /// The schedule must fit inside the confirmation budget, or the last
    /// attempts never fire and the constant lies about how many were made.
    #[test]
    fn every_retry_fits_within_the_confirmation_budget() {
        let budget = PROMPT_CONFIRM_TIMEOUT.as_millis();
        for due in SUBMIT_RETRIES_MS {
            assert!(
                due < budget,
                "retry at {due}ms exceeds the {budget}ms budget"
            );
        }
    }

    /// Strictly increasing, so the backoff actually backs off: a schedule that
    /// repeated or went backwards would hammer a booting TUI.
    #[test]
    fn the_retry_schedule_backs_off() {
        for pair in SUBMIT_RETRIES_MS.windows(2) {
            assert!(pair[1] > pair[0], "{:?} is not increasing", pair);
        }
    }

    /// The first retry has to be soon enough to fix the common case quickly —
    /// an orchestrator waiting 30s for a keystroke that failed at 80ms is a
    /// bad trade — and late enough that a normally-booting TUI has drawn.
    #[test]
    fn the_first_retry_is_prompt_but_not_instant() {
        let first = SUBMIT_RETRIES_MS[0];
        assert!((500..=2_000).contains(&first), "first retry at {first}ms");
    }

    /// The refusal has to be true at whatever limit is configured — the old
    /// "dispatched sessions may not dispatch" is false at depth 2.
    #[test]
    fn the_depth_refusal_states_the_callers_depth_and_the_limit() {
        let depth_two = admission::DispatchLimits {
            max_depth: 2,
            max_sessions: 30,
        };
        let message = depth_limit_message(2, &depth_two);
        assert!(message.contains("depth 2"), "{message}");
        assert!(message.contains("limit is 2"), "{message}");

        let message = depth_limit_message(1, &admission::DispatchLimits::default());
        assert!(message.contains("depth 1"), "{message}");
        assert!(message.contains("limit is 1"), "{message}");
    }

    /// Only a limit of 0 refuses a human's session, and "depth 0 at limit 0"
    /// would read as a bug rather than a setting.
    #[test]
    fn the_depth_refusal_says_when_dispatch_is_off() {
        let off = admission::DispatchLimits {
            max_depth: 0,
            ..Default::default()
        };
        assert!(depth_limit_message(0, &off).contains("turned off"));
    }

    /// The reader is an agent running the rule the limit exists to stop;
    /// pointing it at the setting invites it to raise its own limit.
    #[test]
    fn the_depth_refusal_does_not_name_the_setting() {
        let message = depth_limit_message(1, &admission::DispatchLimits::default());
        assert!(!message.contains("settings"), "{message}");
        assert!(!message.contains("max_depth"), "{message}");
    }

    // ── A frozen macOS (DEV-2077) ──────────────────────────────────────

    #[test]
    fn a_held_request_still_answers_before_its_caller_gives_up() {
        assert!(HOLD_LIMIT + PROMPT_CONFIRM_TIMEOUT < crate::dispatch::server::REPLY_TIMEOUT);
    }

    /// Whether a request may start, asked for in a freeze that ends after
    /// `ends`, or never; and how long the answer took.
    fn asked_in_a_freeze(
        caller: Option<&str>,
        ends: Option<Duration>,
        cx: &mut gpui::TestAppContext,
    ) -> (bool, Duration) {
        asked_in_a_freeze_by(None, caller, ends, cx)
    }

    fn asked_in_a_freeze_by(
        asked_by: Option<AskedBy>,
        caller: Option<&str>,
        ends: Option<Duration>,
        cx: &mut gpui::TestAppContext,
    ) -> (bool, Duration) {
        let request = CreateRequest {
            project: "alpha".into(),
            name: "worker".into(),
            prompt: "go".into(),
            orchestration: Default::default(),
            caller_session_id: caller.map(str::to_string),
            caller_reply_to: None,
            group: None,
            machine: None,
            chain: Vec::new(),
            session_id: None,
        };
        cx.update(|cx| crate::freeze::watch::set_for_test(true, cx));
        let answer = std::rc::Rc::new(std::cell::Cell::new(None));
        let slot = answer.clone();
        cx.spawn(
            |mut cx| async move { slot.set(Some(may_start(&request, asked_by, &mut cx).await)) },
        )
        .detach();
        let mut waited = Duration::ZERO;
        loop {
            cx.run_until_parked();
            if let Some(may) = answer.get() {
                return (may, waited);
            }
            assert!(waited < Duration::from_secs(600), "never answered");
            if ends.is_some_and(|at| waited >= at) {
                cx.update(|cx| crate::freeze::watch::set_for_test(false, cx));
            }
            cx.executor().advance_clock(Duration::from_secs(1));
            waited += Duration::from_secs(1);
        }
    }

    #[gpui::test]
    fn a_dispatched_session_waits_for_the_freeze_to_end(cx: &mut gpui::TestAppContext) {
        let ends = Duration::from_secs(40);
        let (may, waited) = asked_in_a_freeze(Some("boss"), Some(ends), cx);
        assert!(may);
        assert!(waited >= ends, "{waited:?}");
    }

    #[gpui::test]
    fn a_freeze_that_goes_on_refuses_it(cx: &mut gpui::TestAppContext) {
        let (may, waited) = asked_in_a_freeze(Some("boss"), None, cx);
        assert!(!may);
        assert!(waited >= HOLD_LIMIT, "{waited:?}");
    }

    #[gpui::test]
    fn a_persons_own_request_does_not_wait(cx: &mut gpui::TestAppContext) {
        assert_eq!(asked_in_a_freeze(None, None, cx), (true, Duration::ZERO));
        assert_eq!(
            asked_in_a_freeze_by(Some(AskedBy::Person), None, None, cx),
            (true, Duration::ZERO)
        );
    }

    /// Its session is on the other Mac, so the request names none (DEV-1194).
    #[gpui::test]
    fn an_agent_at_a_paired_mac_is_refused_at_once(cx: &mut gpui::TestAppContext) {
        assert_eq!(
            asked_in_a_freeze_by(Some(AskedBy::Agent), None, None, cx),
            (false, Duration::ZERO)
        );
    }

    // ── Who asked (DEV-1194) ────────────────────────────────────────────

    #[test]
    fn a_persons_session_is_their_own_with_their_words_only() {
        let (origin, prompt, sender) = own_session("read the brief");
        assert_eq!(origin, SessionOrigin::Human);
        assert_eq!(prompt.as_deref(), Some("read the brief"));
        assert_eq!(sender, None);
        assert_eq!(own_session(" \n").1, None, "no prompt, so nothing is sent");
    }

    /// Ask what a person hears about `new`, whose folder is being made. `then`
    /// is what becomes of it a second later.
    fn heard_about(
        origin: Origin,
        then: impl FnOnce(&mut AppState),
        cx: &mut TestAppContext,
    ) -> (Response, Duration) {
        let mut project = Project::new("alpha".into(), "/nowhere/alpha".into());
        project
            .loading_sessions
            .push(crate::project::LoadingSession {
                id: "new".into(),
                label: "Fix it".into(),
                status: "Creating session folder…".into(),
                archiving: false,
            });
        let fx = Fixture::with_projects(vec![project], cx);
        fx.update(cx, |state, _w, _cx| {
            let origins = &mut state.pending_dispatch_origins;
            origins.insert("new".into(), SessionOrigin::Human);
        });
        let answer = std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot = answer.clone();
        fx.update(cx, |_state, _w, cx| {
            cx.spawn(async move |this, cx| {
                let started = Started {
                    session_id: "new".into(),
                    name: "Fix it".into(),
                    project: "alpha".into(),
                    claimed_status: SessionStatus::Suspended,
                };
                *slot.borrow_mut() = Some(confirmed(started, origin, &this, cx).await);
            })
            .detach();
        });
        let mut waited = Duration::ZERO;
        let mut then = Some(then);
        loop {
            cx.run_until_parked();
            if let Some(answer) = answer.borrow_mut().take() {
                return (answer, waited);
            }
            assert!(waited < Duration::from_secs(600), "never answered");
            cx.executor().advance_clock(Duration::from_secs(1));
            waited += Duration::from_secs(1);
            if let Some(then) = then.take() {
                cx.run_until_parked();
                assert!(answer.borrow().is_none(), "answered before it was there");
                fx.update(cx, |state, _w, _cx| then(state));
            }
        }
    }

    #[gpui::test]
    fn a_persons_create_is_answered_once_the_session_exists(cx: &mut TestAppContext) {
        let (answer, _) = heard_about(
            Origin::PairedMac(Some(AskedBy::Person)),
            |state| {
                let now = std::time::SystemTime::now();
                let project = &mut state.projects[0];
                project.loading_sessions.clear();
                project.sessions.push(Session::suspended_from_persisted(
                    "new".into(),
                    "Fix it".into(),
                    now,
                    now,
                    Duration::ZERO,
                    None,
                    crate::session::Orchestration::Nothing,
                ));
            },
            cx,
        );
        assert!(
            matches!(&answer, Response::Created { session } if session.session_id == "new"),
            "{answer:?}"
        );
    }

    /// It said that the session was alive, after two minutes (DEV-2211).
    #[gpui::test]
    fn an_agent_that_ended_is_reported_at_once(cx: &mut TestAppContext) {
        for (origin, says) in [
            (Origin::ThisMac, ErrorCode::AgentExited),
            (
                Origin::PairedMac(Some(AskedBy::Agent)),
                ErrorCode::AgentExited,
            ),
            // 0.30.0 can't read the new code, and would drop the connection.
            (
                Origin::PairedMac(None),
                ErrorCode::PromptDeliveryUnconfirmed,
            ),
        ] {
            let (answer, waited) = heard_about(
                origin,
                |state| {
                    let now = std::time::SystemTime::now();
                    let project = &mut state.projects[0];
                    project.loading_sessions.clear();
                    let mut session = Session::suspended_from_persisted(
                        "new".into(),
                        "Fix it".into(),
                        now,
                        now,
                        Duration::ZERO,
                        None,
                        crate::session::Orchestration::Full,
                    );
                    session.status = SessionStatus::Done;
                    project.sessions.push(session);
                },
                cx,
            );
            assert!(waited <= Duration::from_secs(2), "{waited:?}");
            let Response::Error { code, message } = answer else {
                panic!("{answer:?}");
            };
            assert_eq!(code, says, "{origin:?}");
            assert!(message.contains("session new started as"), "{message}");
            assert!(message.contains("its agent ended"), "{message}");
        }
    }

    #[test]
    fn only_an_agent_on_this_mac_reads_the_terminal() {
        let read = || vec!["No, exit".to_string()];
        assert_eq!(last_words(Origin::ThisMac, read), ["No, exit"]);
        // `None` is an older Allele that doesn't say who asks.
        for by in [Some(AskedBy::Agent), Some(AskedBy::Person), None] {
            let shown = last_words(Origin::PairedMac(by), read);
            assert!(shown.is_empty(), "{by:?}");
        }
        let started = Started {
            session_id: "s1".into(),
            name: "Worker".into(),
            project: "app".into(),
            claimed_status: SessionStatus::Suspended,
        };
        let says = |shown: &[String]| match ended(&started, Origin::ThisMac, shown) {
            Response::Error { message, .. } => message,
            other => panic!("{other:?}"),
        };
        assert!(says(&read()).ends_with("last showed:\nNo, exit"));
        assert!(!says(&[]).contains("terminal"));
    }

    /// The banner is about another session by then.
    #[gpui::test]
    fn whoever_asked_reads_why_their_own_session_was_not_made(cx: &mut TestAppContext) {
        for by in [AskedBy::Person, AskedBy::Agent] {
            let (answer, _) = heard_about(
                Origin::PairedMac(Some(by)),
                |state| {
                    state.creation_failed(0, "new", "no branch named main".into());
                    assert_eq!(state.pull_warning.as_deref(), Some("no branch named main"));
                    state.pull_warning = Some("git pull failed: another one".into());
                },
                cx,
            );
            let Response::Error { code, message } = answer else {
                panic!("{answer:?}");
            };
            assert_eq!(code, ErrorCode::CloneFailed);
            assert!(message.contains("no branch named main"), "{message}");
            assert!(!message.contains("another one"), "{message}");
        }
    }

    /// Somebody closed it while it was being made. No reason is made up.
    #[gpui::test]
    fn a_session_that_is_just_gone_borrows_no_reason(cx: &mut TestAppContext) {
        let (answer, _) = heard_about(
            Origin::PairedMac(Some(AskedBy::Person)),
            |state| {
                state.projects[0].loading_sessions.clear();
                state.pull_warning = Some("git pull failed: another one".into());
            },
            cx,
        );
        let Response::Error { message, .. } = answer else {
            panic!("{answer:?}");
        };
        assert!(message.ends_with("was not started."), "{message}");
    }

    /// It said that Allele was shutting down, though only a window had closed.
    #[gpui::test]
    fn a_closed_window_is_not_called_a_shutdown(cx: &mut TestAppContext) {
        let gone = gpui::WeakEntity::<AppState>::new_invalid();
        let looked = update_in_main_window(&gone, &mut cx.to_async(), |_, _, _| ());
        let why = looked.expect_err("there is no window").to_string();
        assert!(why.contains("its window was closed"), "{why}");
        assert!(!why.contains("shutting down"), "{why}");
    }

    /// Its caller would create a second one, reading only that a window is gone.
    #[test]
    fn a_session_whose_window_went_is_not_reported_as_never_started() {
        let started = Started {
            session_id: "s1".into(),
            name: "Worker".into(),
            project: "app".into(),
            claimed_status: SessionStatus::Suspended,
        };
        let why = crate::errors::AlleleError::Dispatch("main window is gone".into());
        let Response::Error { code, message } = lost_sight(&started, &why) else {
            panic!("not an error");
        };
        assert_eq!(
            code,
            ErrorCode::Internal,
            "a paired Mac reads it as unclear"
        );
        for says in [
            "was started",
            "s1",
            "main window is gone",
            "until that is open again",
            "Don't create it again",
        ] {
            assert!(message.contains(says), "{message}");
        }
    }

    /// It names files and folders here, so not everything goes.
    #[gpui::test]
    fn only_a_paired_macs_agent_chooses_the_id_and_only_a_free_one(cx: &mut TestAppContext) {
        let mut project = crate::project::Project::new("app".into(), "/src/app".into());
        let (taken, free) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4().to_string());
        let archived = uuid::Uuid::new_v4().to_string();
        project.archives.push(crate::state::ArchivedSession {
            id: archived.clone(),
            project_id: project.id.clone(),
            label: String::new(),
            archived_at: 0,
            orchestration: None,
            handover: Default::default(),
        });
        project
            .loading_sessions
            .push(crate::project::LoadingSession {
                id: taken.to_string(),
                label: String::new(),
                status: String::new(),
                archiving: false,
            });
        let mac = crate::app_state::fixture::Fixture::with_projects(vec![project], cx);
        let check = |id: &str, cx: &mut TestAppContext| {
            let checked = mac
                .window
                .update(cx, |state, _, cx| check_id(id, state, cx));
            checked.unwrap().map_err(|(code, _)| code)
        };
        assert_eq!(check(&free, cx), Ok(()));
        let shouted = free.to_uppercase();
        for bad in [&*taken.to_string(), &*archived, "", "../../x", &*shouted] {
            assert_eq!(check(bad, cx), Err(ErrorCode::BadRequest), "{bad}");
        }

        let request: CreateRequest = serde_json::from_value(serde_json::json!({
            "project": "app", "name": "Worker", "prompt": "go", "session_id": free,
        }))
        .unwrap();
        assert_eq!(given_id(&request, Some(AskedBy::Agent)), Some(free));
        for other in [Some(AskedBy::Person), None] {
            assert_eq!(given_id(&request, other), None);
        }
    }

    /// The person is at the other Mac, so nothing moves at this one: neither the
    /// keyboard nor the selection.
    #[gpui::test]
    fn a_persons_session_from_a_paired_mac_leaves_this_window_alone(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().expect("a folder");
        let settings = crate::settings::Settings {
            agents: vec![stand_in()],
            ..Default::default()
        };
        let fx = Fixture::build(
            crate::app_state::fixture::FixtureSpec {
                projects: vec![Project::new("alpha".into(), dir.path().into())],
                settings,
                ..Default::default()
            },
            cx,
        );
        let request = CreateRequest {
            project: "alpha".into(),
            name: "worker".into(),
            prompt: "read the brief".into(),
            orchestration: Default::default(),
            caller_session_id: None,
            caller_reply_to: None,
            group: None,
            machine: None,
            chain: Vec::new(),
            session_id: None,
        };
        fx.update(cx, |state, _window, cx| {
            let person = Some(AskedBy::Person);
            let started = begin_with(
                &request,
                person,
                state,
                cx,
                |state, _, name, prompt, _, _| {
                    assert_eq!(prompt.as_deref(), Some("read the brief"));
                    state.projects[0]
                        .loading_sessions
                        .push(crate::project::LoadingSession {
                            id: "new".into(),
                            label: name,
                            status: String::new(),
                            archiving: false,
                        });
                    Some("new".into())
                },
            );
            assert!(started.is_ok());
            assert_eq!(
                state.pending_dispatch_origins.get("new"),
                Some(&SessionOrigin::Human)
            );
            assert_eq!(
                state.arrival_focus("new"),
                crate::terminal::InitialFocus::Leave
            );
            assert_eq!(
                state.arrival_focus("started-here"),
                crate::terminal::InitialFocus::Take
            );
        });
    }

    /// DEV-2199: what this Mac keeps and says of a session that an agent on a
    /// paired Mac starts. The limits count here only, however long the chain.
    #[gpui::test]
    fn a_paired_macs_agent_is_named_with_its_mac(cx: &mut TestAppContext) {
        use crate::session::Ancestor;
        let dir = tempfile::tempdir().expect("a folder");
        let settings = crate::settings::Settings {
            agents: vec![stand_in()],
            ..Default::default()
        };
        let spec = crate::app_state::fixture::FixtureSpec {
            projects: vec![Project::new("alpha".into(), dir.path().into())],
            settings,
            ..Default::default()
        };
        let fx = Fixture::build(spec, cx);
        let link = |n: usize| Ancestor {
            session_id: format!("s{n}"),
            name: format!("Lead {n}"),
            machine: Some("Desk".into()),
        };
        let chain: Vec<Ancestor> = (0..9).map(link).collect();
        let request = CreateRequest {
            session_id: Some(uuid::Uuid::new_v4().to_string()),
            project: "alpha".into(),
            name: "worker".into(),
            prompt: "read the brief".into(),
            orchestration: Default::default(),
            caller_session_id: None,
            caller_reply_to: None,
            group: None,
            machine: None,
            chain: chain.clone(),
        };
        let start = |asked_by, id: &'static str, cx: &mut TestAppContext| {
            fx.update(cx, |state, _window, cx| {
                let mut told = String::new();
                let started = begin_with(
                    &request,
                    asked_by,
                    state,
                    cx,
                    |state, _, name, p, given, _| {
                        let by_agent = asked_by == Some(AskedBy::Agent);
                        assert_eq!(given, request.session_id.clone().filter(|_| by_agent));
                        told = p.unwrap_or_default();
                        let loading = crate::project::LoadingSession {
                            id: id.into(),
                            label: name,
                            status: String::new(),
                            archiving: false,
                        };
                        state.projects[0].loading_sessions.push(loading);
                        Some(id.into())
                    },
                );
                assert!(started.is_ok());
                (told, state.pending_dispatch_origins[id].clone())
            })
        };
        let (told, origin) = start(Some(AskedBy::Agent), "from-desk", cx);
        assert!(told.contains("\"Lead 8\" (session_id \"s8\") on the paired Mac \"Desk\""));
        assert!(told.ends_with("read the brief"), "{told}");
        assert_eq!(origin.dispatched_by(), Some("Lead 8 (Desk)"));
        assert_eq!((origin.depth(), origin.chain()), (1, &chain[..]));

        // On this Mac's own socket a chain is only a claim.
        let (told, origin) = start(None, "from-here", cx);
        assert!(!told.contains("Desk"), "{told}");
        assert!(origin.is_dispatched() && origin.chain().is_empty());
    }

    /// An agent that is there on every Mac.
    fn stand_in() -> crate::settings::AgentConfig {
        crate::settings::AgentConfig {
            id: "stand-in".into(),
            kind: crate::settings::AgentKind::Generic,
            display_name: "Stand-in".into(),
            path: Some("/bin/sh".into()),
            extra_args: Vec::new(),
            enabled: true,
        }
    }

    /// A slow pull or clone. Nothing is said about a prompt or about Enter.
    #[gpui::test]
    fn a_person_is_told_that_it_is_still_being_made(cx: &mut TestAppContext) {
        let (answer, waited) = heard_about(Origin::PairedMac(Some(AskedBy::Person)), |_| {}, cx);
        assert!(waited >= OPEN_LIMIT, "{waited:?}");
        assert!(waited < crate::dispatch::server::REPLY_TIMEOUT);
        let Response::Error { message, .. } = answer else {
            panic!("{answer:?}");
        };
        assert!(message.contains("still being set up"), "{message}");
        assert!(!message.contains("Enter"), "{message}");
    }

    /// With the cap at zero. The group is too long, so the one that gets past
    /// the limits is refused there and no folder is made.
    #[gpui::test]
    fn only_a_persons_session_is_outside_the_cap(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().expect("a folder");
        let mut settings = crate::settings::Settings {
            agents: vec![stand_in()],
            ..Default::default()
        };
        settings.dispatch.max_sessions = 0;
        let fx = Fixture::build(
            crate::app_state::fixture::FixtureSpec {
                projects: vec![Project::new("alpha".into(), dir.path().into())],
                settings,
                ..Default::default()
            },
            cx,
        );
        let request = CreateRequest {
            project: "alpha".into(),
            name: "worker".into(),
            prompt: String::new(),
            orchestration: Default::default(),
            caller_session_id: None,
            caller_reply_to: None,
            group: Some("g".repeat(200)),
            machine: None,
            chain: Vec::new(),
            session_id: None,
        };
        let mut refused = |by| {
            fx.update(cx, |state, window, cx| {
                begin(&request, by, state, window, cx).err().map(|e| e.0)
            })
        };
        assert_eq!(refused(Some(AskedBy::Person)), Some(ErrorCode::BadRequest));
        for by in [None, Some(AskedBy::Agent)] {
            assert_eq!(refused(by), Some(ErrorCode::CapacityExceeded), "{by:?}");
        }
    }

    #[test]
    fn states_past_the_prompt_all_count() {
        assert!(consumed_prompt(SessionStatus::Running));
        assert!(consumed_prompt(SessionStatus::AwaitingInput));
        assert!(consumed_prompt(SessionStatus::ResponseReady));
    }

    /// The rule the claim-time check in `begin` rests on (DEV-601).
    ///
    /// A session whose workspace is still being provisioned reports
    /// `Suspended`, which is the only state a just-created session can be in.
    /// Every state that counts as having consumed a prompt therefore means the
    /// claimed id belongs to some *other* session — the failure that let a
    /// mis-claim be reported as a success, rather than as the error it is.
    #[test]
    fn a_freshly_created_session_has_not_consumed_a_prompt() {
        assert!(
            !consumed_prompt(SessionStatus::Suspended),
            "a session still provisioning must be claimable"
        );

        for status in [
            SessionStatus::Running,
            SessionStatus::AwaitingInput,
            SessionStatus::ResponseReady,
        ] {
            assert!(
                consumed_prompt(status),
                "{status:?} at claim time means the id is not this request's session"
            );
        }
    }
}
