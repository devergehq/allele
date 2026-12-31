//! Turning control-socket requests into answers (DEV-415).
//!
//! Runs on the GPUI foreground thread with `&mut AppState` and a `&mut Window`
//! — the latter because session creation needs one.
//!
//! **The contract is non-interactive.** Nothing here may raise UI. Allele's
//! normal creation path has two interactive failure modes — a missing source
//! path opens a Relocate modal, a dirty worktree prompts — and both must
//! become error codes here instead. A modal nobody is watching is exactly the
//! hang this whole surface exists to avoid.

use gpui::{Context, Window};

use crate::app_state::AppState;
use crate::dispatch::address;
use crate::dispatch::protocol::{
    no_such_session, AskedBy, DiscardedSession, ErrorCode, ProjectSummary, Request, Response,
    SessionState, SessionSummary,
};
use crate::session::Session;

pub fn handle(
    request: Request,
    asked_by: Option<AskedBy>,
    state: &mut AppState,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> Response {
    match request {
        Request::ProjectsList => projects_list(state),
        // A paired Mac's never gets here: `remote::control` answers it.
        Request::ProjectsAdd(_) => Response::Error {
            code: ErrorCode::PermissionDenied,
            message: "only a person can add a project, in Allele's window".to_string(),
        },
        Request::ProjectsCheck { .. } => Response::Error {
            code: ErrorCode::PermissionDenied,
            message: "only a person can run a project's ready check, in Allele's window"
                .to_string(),
        },
        Request::SessionsList => sessions_list(state, cx),
        Request::SessionsStatus { session_id } => sessions_status(state, &session_id, cx),
        Request::SessionsDiscard { session_id } => {
            sessions_discard(state, &session_id, asked_by, window, cx)
        }
        // Handled before this point — these wait on the session to react,
        // which takes seconds, so they answer on the socket's reply channel
        // directly rather than blocking the drain. See `dispatch::create`
        // and `dispatch::manage`.
        Request::RunnerOffer { .. }
        | Request::MachinesList { .. }
        | Request::SessionsCreate(_)
        | Request::SessionsHandOver(_)
        | Request::SessionsInterrupt { .. }
        | Request::SessionsPrompt { .. } => Response::Error {
            code: ErrorCode::Internal,
            message: "this op must be routed to dispatch::create, dispatch::manage or runner"
                .to_string(),
        },
        // DEV-1267. Posting returns at once: the session carries on with the
        // option it assumed, and the answer comes back when it is next idle.
        Request::DecisionsPost(req) => state.decisions_post(req, cx),
        Request::DecisionsList { caller_session_id } => {
            state.decisions_list(caller_session_id.as_deref())
        }
        Request::DecisionsWithdraw {
            id,
            caller_session_id,
        } => state.decisions_withdraw(&id, caller_session_id.as_deref(), cx),
    }
}

fn projects_list(state: &AppState) -> Response {
    Response::Projects {
        projects: state.projects.iter().map(project_summary).collect(),
    }
}

pub(crate) fn project_summary(p: &crate::project::Project) -> ProjectSummary {
    ProjectSummary {
        id: p.id.clone(),
        name: p.name.clone(),
        source_path: p.source_path.to_string_lossy().to_string(),
        session_count: p.sessions.len(),
        git_remote: p.git_remote.clone(),
        readiness: p.readiness.clone(),
    }
}

fn sessions_list(state: &AppState, cx: &gpui::App) -> Response {
    Response::Sessions {
        sessions: state
            .projects
            .iter()
            .flat_map(|p| p.sessions.iter().map(|s| summarise(s, &p.name, cx)))
            .collect(),
    }
}

fn sessions_status(state: &AppState, session_id: &str, cx: &gpui::App) -> Response {
    for project in state.projects.iter() {
        if let Some(session) = project.sessions.iter().find(|s| s.id == session_id) {
            return Response::Status {
                session: Box::new(summarise(session, &project.name, cx)),
            };
        }
    }
    no_such_session(session_id)
}

/// Remove a dispatched session, or any session when a person asks from a paired
/// Mac, archiving its work (DEV-429).
///
/// Bypasses the sidebar's inline Confirm/Cancel gate deliberately: that is a
/// UI affordance, and a confirmation nobody can answer is the hang this whole
/// surface exists to avoid.
///
/// Non-destructive. `remove_session` auto-commits any uncommitted work and
/// fetches the session branch into `refs/allele/archive/<id>` before deleting
/// the clone, and keeps a labelled row in the archive browser. That is what
/// makes this safe to expose to a caller that is not a person.
fn sessions_discard(
    state: &mut AppState,
    session_id: &str,
    asked_by: Option<AskedBy>,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> Response {
    let found = state.projects.iter().enumerate().find_map(|(p_idx, p)| {
        p.sessions
            .iter()
            .position(|s| s.id == session_id)
            .map(|s_idx| (p_idx, s_idx))
    });
    let Some((project_idx, session_idx)) = found else {
        return no_such_session(session_id);
    };

    let session = &state.projects[project_idx].sessions[session_idx];

    // A caller may clean up what agents created. A human's session is not the
    // agent's to delete, and a confused orchestrator must not be able to wipe
    // work someone is in the middle of. The same person at another Mac may
    // (DEV-1194).
    if asked_by != Some(AskedBy::Person) && !session.origin.is_dispatched() {
        return Response::Error {
            code: ErrorCode::NotDispatched,
            message: format!(
                "session {:?} was started by a human, not dispatched — \
                 discard it from the sidebar",
                session.label
            ),
        };
    }

    let discarded = DiscardedSession {
        session_id: session.id.clone(),
        name: session.label.clone(),
        project: state.projects[project_idx].name.clone(),
        was_state: SessionState::from(session.status),
    };

    // A diff sees the session vanish but not why; say why (DEV-1254).
    crate::dispatch::hub::Hub::global().note_discarded(session_id);

    state.remove_session(
        crate::actions::SessionCursor {
            project_idx,
            session_idx,
        },
        window,
        cx,
    );

    Response::Discarded { session: discarded }
}

fn summarise(session: &Session, project: &str, cx: &gpui::App) -> SessionSummary {
    SessionSummary {
        session_id: session.id.clone(),
        name: session.label.clone(),
        project: project.to_string(),
        state: SessionState::from(session.status),
        state_age_secs: session
            .status_since
            .elapsed()
            .map(|d| d.as_secs())
            .unwrap_or(0),
        dispatched: session.origin.is_dispatched(),
        depth: session.origin.depth(),
        // Resolved per call, never cached: `/clear` and a cold resume both
        // replace the agent process, and a remembered address would then name
        // a socket that is gone. See DEV-440.
        reply_to: address::for_session(session, cx),
        // The project's spelling, not whatever the creating call passed —
        // see `CreateRequest::group` (DEV-853).
        group: session.group.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::fixture::Fixture;
    use std::time::{Duration, SystemTime};

    /// DEV-1194: a session started by hand is not an agent's to discard, but
    /// it is its own user's, from whichever Mac they ask.
    #[gpui::test]
    fn only_a_person_discards_a_session_started_by_hand(cx: &mut gpui::TestAppContext) {
        let mut project = crate::project::Project::new("alpha".into(), "/nowhere/alpha".into());
        let now = SystemTime::now();
        project.sessions.push(Session::suspended_from_persisted(
            "by-hand".into(),
            "By hand".into(),
            now,
            now,
            Duration::ZERO,
            None,
            crate::session::Orchestration::Nothing,
        ));
        let fx = Fixture::with_projects(vec![project], cx);
        let mut discard = |by| {
            fx.update(cx, |state, window, cx| {
                let request = Request::SessionsDiscard {
                    session_id: "by-hand".into(),
                };
                let answer = handle(request, by, state, window, cx);
                (answer, state.projects[0].sessions.len())
            })
        };
        for by in [None, Some(AskedBy::Agent)] {
            let (answer, left) = discard(by);
            assert!(
                matches!(
                    answer,
                    Response::Error {
                        code: ErrorCode::NotDispatched,
                        ..
                    }
                ),
                "{by:?}: {answer:?}"
            );
            assert_eq!(left, 1);
        }
        let (answer, left) = discard(Some(AskedBy::Person));
        assert!(matches!(answer, Response::Discarded { .. }), "{answer:?}");
        assert_eq!(left, 0);
    }
}
