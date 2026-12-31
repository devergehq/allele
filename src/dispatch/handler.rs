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

use crate::actions::{ResumeMode, SessionCursor};
use crate::app_state::AppState;
use crate::dispatch::address;
use crate::dispatch::protocol::{
    no_such_session, AskedBy, DiscardedSession, ErrorCode, InterruptedSession, ProjectSummary,
    Request, Response, SessionState, SessionSummary,
};
use crate::session::{Session, SessionStatus};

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
        // On this Mac a person clicks; only one at a paired Mac asks here.
        Request::SessionsSuspend { .. } | Request::SessionsResume { .. }
            if asked_by != Some(AskedBy::Person) =>
        {
            Response::Error {
                code: ErrorCode::PermissionDenied,
                message: "only a person can suspend or resume a session, in Allele's window"
                    .to_string(),
            }
        }
        Request::SessionsSuspend { session_id } => sessions_suspend(state, &session_id, window, cx),
        Request::SessionsResume { session_id } => sessions_resume(state, &session_id, window, cx),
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
    let Some(cursor) = find(state, session_id) else {
        return no_such_session(session_id);
    };
    let SessionCursor {
        project_idx,
        session_idx,
    } = cursor;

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

    state.remove_session(cursor, window, cx);

    Response::Discarded { session: discarded }
}

fn find(state: &AppState, session_id: &str) -> Option<SessionCursor> {
    state.projects.iter().enumerate().find_map(|(p_idx, p)| {
        let session_idx = p.sessions.iter().position(|s| s.id == session_id)?;
        Some(SessionCursor {
            project_idx: p_idx,
            session_idx,
        })
    })
}

/// Do what the row's Suspend button does here (DEV-2205). One that is already
/// suspended stays so, and the answer says that too.
fn sessions_suspend(
    state: &mut AppState,
    session_id: &str,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> Response {
    let Some(cursor) = find(state, session_id) else {
        return no_such_session(session_id);
    };
    let was = state.projects[cursor.project_idx].sessions[cursor.session_idx].status;
    if was != SessionStatus::Suspended {
        state.close_session_keep_clone(cursor, window, cx);
    }
    Response::Suspended {
        session: changed(state, cursor, was),
    }
}

/// Start a suspended session (DEV-2205), leaving alone what the person at this
/// Mac has in front of them. One that is already running is left as it is.
///
/// What needs someone here to answer is refused: a dialog on this Mac is no use
/// to a person at the other.
fn sessions_resume(
    state: &mut AppState,
    session_id: &str,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> Response {
    let Some(cursor) = find(state, session_id) else {
        return no_such_session(session_id);
    };
    let session = &state.projects[cursor.project_idx].sessions[cursor.session_idx];
    let (was, label) = (session.status, session.label.clone());
    if was == SessionStatus::Suspended
        && !state.resume_session(cursor, ResumeMode::Background, window, cx)
    {
        return Response::Error {
            code: ErrorCode::Internal,
            message: format!(
                "\u{201c}{label}\u{201d} has to be resumed there. Its session folder is missing, \
                 or Allele has to ask which conversation to carry on."
            ),
        };
    }
    Response::Resumed {
        session: changed(state, cursor, was),
    }
}

fn changed(state: &AppState, cursor: SessionCursor, was: SessionStatus) -> InterruptedSession {
    let session = &state.projects[cursor.project_idx].sessions[cursor.session_idx];
    InterruptedSession {
        session_id: session.id.clone(),
        name: session.label.clone(),
        was_state: SessionState::from(was),
        now_state: SessionState::from(session.status),
    }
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
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    use gpui::TestAppContext;

    use super::*;
    use crate::app_state::fixture::Fixture;
    use crate::project::Project;
    use crate::session::Orchestration;

    /// One session, "s", started by hand.
    fn fixture(status: SessionStatus, folder: Option<PathBuf>, cx: &mut TestAppContext) -> Fixture {
        let now = SystemTime::now();
        let mut session = Session::suspended_from_persisted(
            "s".into(),
            "by hand".into(),
            now,
            now,
            Duration::ZERO,
            folder,
            Orchestration::Nothing,
        );
        session.status = status;
        let mut project = Project::new("web".into(), PathBuf::from("/nowhere/web"));
        project.sessions.push(session);
        Fixture::with_projects(vec![project], cx)
    }

    fn ask(
        fx: &Fixture,
        by: Option<AskedBy>,
        request: Request,
        cx: &mut TestAppContext,
    ) -> Response {
        fx.update(cx, |state, window, cx| {
            handle(request, by, state, window, cx)
        })
    }

    fn status(fx: &Fixture, cx: &mut TestAppContext) -> Option<SessionStatus> {
        fx.update(cx, |s, _, _| {
            s.projects[0].sessions.first().map(|s| s.status)
        })
    }

    fn code(response: &Response) -> Option<ErrorCode> {
        match response {
            Response::Error { code, .. } => Some(*code),
            _ => None,
        }
    }

    fn suspend() -> Request {
        Request::SessionsSuspend {
            session_id: "s".into(),
        }
    }

    fn resume() -> Request {
        Request::SessionsResume {
            session_id: "s".into(),
        }
    }

    #[gpui::test]
    fn only_a_person_suspends_or_resumes(cx: &mut TestAppContext) {
        for (was, request) in [
            (SessionStatus::Idle, suspend()),
            (SessionStatus::Suspended, resume()),
        ] {
            let fx = fixture(was, None, cx);
            // `None` is `control.sock`, or an Allele that doesn't say.
            for by in [None, Some(AskedBy::Agent)] {
                let refused = ask(&fx, by, request.clone(), cx);
                assert_eq!(code(&refused), Some(ErrorCode::PermissionDenied), "{by:?}");
                assert_eq!(status(&fx, cx), Some(was));
            }
        }
    }

    #[gpui::test]
    fn a_person_suspends_a_session_and_asking_again_is_no_error(cx: &mut TestAppContext) {
        let fx = fixture(SessionStatus::Running, None, cx);
        for was in [SessionState::Running, SessionState::Suspended] {
            let Response::Suspended { session } = ask(&fx, Some(AskedBy::Person), suspend(), cx)
            else {
                panic!("not suspended");
            };
            assert_eq!(session.was_state, was);
            assert_eq!(session.now_state, SessionState::Suspended);
        }
        assert_eq!(status(&fx, cx), Some(SessionStatus::Suspended));
    }

    #[gpui::test]
    fn a_person_resumes_a_session_and_this_macs_selection_stays(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = tempfile::tempdir().unwrap();
        let fx = fixture(
            SessionStatus::Suspended,
            Some(folder.path().to_path_buf()),
            cx,
        );
        fx.update(cx, |state, _, _| {
            // Stands in for the agent: it starts, and waits for input.
            state.user_settings.agents = vec![crate::settings::AgentConfig {
                id: "cat".into(),
                kind: crate::settings::AgentKind::Generic,
                display_name: "cat".into(),
                path: Some("/bin/cat".into()),
                extra_args: Vec::new(),
                enabled: true,
            }];
        });
        for was in [SessionState::Suspended, SessionState::Running] {
            let Response::Resumed { session } = ask(&fx, Some(AskedBy::Person), resume(), cx)
            else {
                panic!("not resumed");
            };
            assert_eq!(session.was_state, was);
            assert_eq!(session.now_state, SessionState::Running);
        }
        let active = fx.update(cx, |state, _, _| state.active);
        assert_eq!(active, None, "nothing here was brought to the front");
        ask(&fx, Some(AskedBy::Person), suspend(), cx);
    }

    #[gpui::test]
    fn a_session_that_cannot_start_says_why_and_stays_suspended(cx: &mut TestAppContext) {
        let gone = Some(PathBuf::from("/nowhere/session-folder"));
        let fx = fixture(SessionStatus::Suspended, gone, cx);
        let answer = ask(&fx, Some(AskedBy::Person), resume(), cx);
        let Response::Error { message, .. } = answer else {
            panic!("{answer:?}");
        };
        assert!(message.contains("has to be resumed there"), "{message}");
        assert_eq!(status(&fx, cx), Some(SessionStatus::Suspended));
    }

    #[gpui::test]
    fn an_unknown_session_is_not_found(cx: &mut TestAppContext) {
        let fx = Fixture::new(cx);
        for request in [suspend(), resume()] {
            let answer = ask(&fx, Some(AskedBy::Person), request, cx);
            assert_eq!(code(&answer), Some(ErrorCode::SessionNotFound));
        }
    }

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
