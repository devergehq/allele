//! Notices that a session's process has ended.
//!
//! On a timer and not while drawing: GPUI doesn't draw a window that is covered
//! or hidden, or whose display sleeps. A Mac that others start sessions on often
//! looks like that, and whoever waits for a session there must hear that it
//! ended (DEV-2211).

use std::time::Duration;

use gpui::Context;
use tracing::warn;

use crate::app_state::AppState;
use crate::session::SessionStatus;
use crate::transcript;

const LOOK: Duration = Duration::from_millis(250);

/// Look at this window's sessions for as long as it is there.
pub(crate) fn spawn(cx: &mut Context<AppState>) {
    cx.spawn(async move |this, cx| loop {
        cx.background_executor().timer(LOOK).await;
        if this.update(cx, |state, cx| state.note_ended(cx)).is_err() {
            break;
        }
    })
    .detach();
}

impl AppState {
    /// Update session statuses from their processes.
    fn note_ended(&mut self, cx: &mut Context<Self>) {
        // Any attached session (Running, Idle, AwaitingInput, ResponseReady)
        // can transition to Done when its PTY actually exits. Done and
        // Suspended sessions are already terminal/attached-less and are
        // skipped.
        let mut pty_state_dirty = false;
        let mut newly_done: Vec<(String, Option<std::path::PathBuf>)> = Vec::new();
        let now = std::time::Instant::now();
        for project in &mut self.projects {
            for session in &mut project.sessions {
                if matches!(
                    session.status,
                    SessionStatus::Done | SessionStatus::Suspended
                ) {
                    continue;
                }
                let Some(tv) = session.terminal_view.as_ref() else {
                    continue;
                };
                if tv.read(cx).has_exited() {
                    // If we're still inside the resume grace window, treat
                    // this as a resume failure — revert to Suspended and
                    // drop the PTY so the user can try again or the UI can
                    // prompt them — rather than silently locking them into
                    // the "Session ended" overlay.
                    let resume_failed = session
                        .resuming_until
                        .map(|deadline| now < deadline)
                        .unwrap_or(false);
                    if resume_failed {
                        warn!(
                            "Resume failed for session {} — PTY exited inside grace window",
                            session.id
                        );
                        session.terminal_view = None;
                        session.set_status(SessionStatus::Suspended);
                    } else {
                        warn!(
                            "PTY exited for session {} ({}) — marking Done",
                            session.id, session.label
                        );
                        session.set_status(SessionStatus::Done);
                        // Refreshed just below rather than at the next 15s
                        // tick: the "Session ended" bar needs its Resume
                        // affordance now, and answering it costs filesystem
                        // work that must not happen here. See DEV-602.
                        newly_done.push((session.id.clone(), session.clone_path.clone()));
                    }
                    session.last_active = std::time::SystemTime::now();
                    session.resuming_until = None;
                    pty_state_dirty = true;
                } else if let Some(deadline) = session.resuming_until {
                    if now >= deadline {
                        session.resuming_until = None;
                    }
                }
            }
        }
        if pty_state_dirty {
            self.mark_state_dirty();
            cx.notify();
        }

        // One session just ended, at most a few ever at once — so this is a
        // one-shot per exit, not a poll, and the filesystem work happens off
        // the foreground thread.
        for (id, clone_path) in newly_done {
            cx.spawn(async move |this, cx| {
                let resumable = cx
                    .background_executor()
                    .spawn({
                        let id = id.clone();
                        async move { transcript::session_is_resumable(clone_path.as_deref(), &id) }
                    })
                    .await;
                let _ = this.update(cx, |this: &mut AppState, cx| {
                    if this.record_resumable(&id, resumable) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Instant, SystemTime};

    use gpui::{AppContext as _, Entity, TestAppContext};

    use super::*;
    use crate::app_state::fixture::Fixture;
    use crate::project::Project;
    use crate::session::{Orchestration, Session};
    use crate::terminal::{InitialFocus, ShellCommand, TerminalView};

    /// A window with one session for each script, and nothing drawn from here
    /// on. The window is taken away for that, because GPUI's test build draws
    /// after every update.
    fn undrawn(scripts: &[&str], resuming: bool, cx: &mut TestAppContext) -> Entity<AppState> {
        let now = SystemTime::now();
        let mut project = Project::new("alpha".into(), "/nowhere/alpha".into());
        for script in scripts {
            let id = script.to_string();
            let full = Orchestration::Full;
            let mut session = Session::suspended_from_persisted(
                id.clone(),
                id,
                now,
                now,
                Duration::ZERO,
                None,
                full,
            );
            session.status = SessionStatus::Running;
            session.resuming_until = resuming.then(|| Instant::now() + Duration::from_secs(600));
            project.sessions.push(session);
        }
        let fx = Fixture::with_projects(vec![project], cx);
        let state = fx.update(cx, |state, window, cx| {
            for session in &mut state.projects[0].sessions {
                let args = vec!["-c".into(), session.id.clone()];
                let shell = ShellCommand::with_args_env("/bin/sh", args, Vec::new());
                session.terminal_view = Some(cx.new(|cx| {
                    let leave = InitialFocus::Leave;
                    TerminalView::new(window, cx, Some(shell), None, 13.0, Vec::new(), leave)
                }));
            }
            spawn(cx);
            window.remove_window();
            cx.entity()
        });
        cx.run_until_parked();
        assert!(cx.windows().is_empty(), "a window could still draw");
        state
    }

    fn statuses(state: &Entity<AppState>, cx: &mut TestAppContext) -> Vec<SessionStatus> {
        state.read_with(cx, |state, _| {
            let sessions = &state.projects[0].sessions;
            sessions.iter().map(|s| s.status).collect()
        })
    }

    /// Until the first session is no longer running, 10 s at most.
    fn first_changes(state: &Entity<AppState>, cx: &mut TestAppContext) {
        for _ in 0..1000 {
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
            if statuses(state, cx)[0] != SessionStatus::Running {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("nobody noticed that it ended");
    }

    #[gpui::test]
    fn an_ended_session_is_noticed_while_nothing_is_drawn(cx: &mut TestAppContext) {
        let state = undrawn(&["exit 1", "exec cat"], false, cx);
        first_changes(&state, cx);
        let expected = [SessionStatus::Done, SessionStatus::Running];
        assert_eq!(statuses(&state, cx), expected);
    }

    /// One that ends right after a resume can be resumed again.
    #[gpui::test]
    fn a_failed_resume_is_noticed_too(cx: &mut TestAppContext) {
        let state = undrawn(&["exit 1"], true, cx);
        first_changes(&state, cx);
        assert_eq!(statuses(&state, cx), [SessionStatus::Suspended]);
        state.read_with(cx, |state, _| {
            assert!(state.projects[0].sessions[0].terminal_view.is_none());
        });
    }
}
