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

use std::sync::mpsc::Sender;
use std::time::Duration;

use gpui::{AsyncApp, WeakEntity};

use crate::app_state::AppState;
use crate::dispatch::address;
use crate::dispatch::admission;
use crate::dispatch::protocol::{CreateRequest, CreatedSession, ErrorCode, Response, SessionState};
use crate::dispatch::update_in_main_window;
use crate::session::{SessionOrigin, SessionStatus};
use crate::{agents, config, git};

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
    reply: Sender<Response>,
    this: WeakEntity<AppState>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx| {
        let response = run(request, &this, cx).await;
        // A client that hung up is normal, not an error.
        let _ = reply.send(response);
    })
    .detach();
}

/// How long a request waits for a frozen macOS before it is refused (DEV-2077).
/// With [`PROMPT_CONFIRM_TIMEOUT`] it stays under the socket's
/// [`REPLY_TIMEOUT`](super::server::REPLY_TIMEOUT): a session started after its
/// caller has given up would be started a second time by the caller.
const HOLD_LIMIT: Duration = Duration::from_secs(150);

/// Wait while macOS stands still. False if it still does after [`HOLD_LIMIT`].
/// Only an agent's request waits: one without a calling session is a person's,
/// from another Mac or a shell.
async fn may_start(request: &CreateRequest, cx: &mut AsyncApp) -> bool {
    let mut waited = Duration::ZERO;
    while request.caller_session_id.is_some() && cx.update(|cx| crate::freeze::watch::holds(cx)) {
        if waited >= HOLD_LIMIT {
            return false;
        }
        cx.background_executor().timer(POLL_INTERVAL).await;
        waited += POLL_INTERVAL;
    }
    true
}

async fn run(request: CreateRequest, this: &WeakEntity<AppState>, cx: &mut AsyncApp) -> Response {
    if !may_start(&request, cx).await {
        return error(
            ErrorCode::CapacityExceeded,
            "macOS on this Mac stands still, probably over an unanswered permission \
             question, so Allele starts no sessions by itself. Nothing was started. \
             The user has been told; try again in a few minutes"
                .to_string(),
        );
    }
    let started = match update_in_main_window(this, cx, |state, window, cx| {
        begin(&request, state, window, cx)
    }) {
        Ok(inner) => inner,
        Err(e) => return error(ErrorCode::Internal, e.to_string()),
    };

    let started = match started {
        Ok(s) => s,
        Err((code, message)) => return error(code, message),
    };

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
                    session: CreatedSession {
                        session_id: started.session_id,
                        name: started.name,
                        project: started.project,
                        state: SessionState::from(observed.status),
                        // Resolved here rather than at launch: the socket does
                        // not exist until the agent has booted, and by now
                        // allele has watched it consume a prompt, so it has.
                        reply_to: observed.reply_to,
                    },
                };
            }
            // The session vanished — closed by a human mid-create, most
            // likely. Report rather than spin to the deadline.
            Ok(None) => {
                return error(
                    ErrorCode::Internal,
                    "session disappeared before its prompt was confirmed".to_string(),
                )
            }
            Ok(Some(_)) => continue,
            Err(e) => return error(ErrorCode::Internal, e.to_string()),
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

struct Started {
    session_id: String,
    name: String,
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
    state: &mut AppState,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<AppState>,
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
    let project_override = config::ProjectConfig::load(&source_path).and_then(|c| c.agent);
    if agents::resolve(
        &state.user_settings.agents,
        state.user_settings.default_agent.as_deref(),
        project_override.as_deref(),
        None,
    )
    .is_none()
    {
        return Err((
            ErrorCode::AgentNotConfigured,
            "no enabled agent with a resolvable binary".to_string(),
        ));
    }

    // Depth comes from allele's own record of the calling session, not from
    // the request. An unknown caller is depth 0 — see `caller_session_id`.
    //
    // The caller may sit in another workspace window, and the cap counts every
    // window's dispatched sessions: one process, one cap (DEV-1506).
    let others = crate::open_windows::others(cx);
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

    // Limits come from the user's settings, never the request — see
    // `admission::DispatchLimits`.
    let limits = state.user_settings.dispatch;
    let live = admission::live_dispatched_count(state)
        + others
            .iter()
            .map(|o| admission::live_dispatched_count(o.read(cx)))
            .sum::<usize>();
    let depth = admission::admit(&caller_origin, live, &limits).map_err(|code| {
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
    })?;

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
    };

    // The reply address goes into the prompt rather than being left to the
    // dispatcher to state, because a dispatcher cannot state it correctly:
    // `ListAgents` does not list self, and its sidebar name is not the name
    // its process answers to. When there is no address, the worker is told
    // that in its first line — see `dispatch_preamble`. See DEV-440.
    let prompt =
        address::compose_dispatch_prompt(request.caller_reply_to.as_deref(), &request.prompt);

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
    let session_id = state
        .add_session_to_project_with_details(
            project_idx,
            name.clone(),
            None,
            None,
            Some(prompt.clone()),
            request.orchestration,
            window,
            cx,
        )
        .ok_or_else(|| {
            (
                ErrorCode::CloneFailed,
                "allele did not begin provisioning a session folder".to_string(),
            )
        })?;
    // Before the prompt is typed, which waits for the session to start.
    crate::senders::record(
        &session_id,
        &crate::stream::Sender::Session(Some(by_label)),
        &prompt,
    );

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
    // provisioning fails and a human is left looking at the wreckage.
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
fn find_session<'a>(state: &'a AppState, session_id: &str) -> Option<&'a crate::session::Session> {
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
fn depth_limit_message(caller_depth: u8, limits: &admission::DispatchLimits) -> String {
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
        let request = CreateRequest {
            project: "alpha".into(),
            name: "worker".into(),
            prompt: "go".into(),
            orchestration: Default::default(),
            caller_session_id: caller.map(str::to_string),
            caller_reply_to: None,
            group: None,
        };
        cx.update(|cx| crate::freeze::watch::set_for_test(true, cx));
        let answer = std::rc::Rc::new(std::cell::Cell::new(None));
        let slot = answer.clone();
        cx.spawn(|mut cx| async move { slot.set(Some(may_start(&request, &mut cx).await)) })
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
