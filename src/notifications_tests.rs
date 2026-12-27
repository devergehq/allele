use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use gpui::TestAppContext;

use super::*;
use crate::actions::{PendingAction, SessionAction};
use crate::app_state::fixture::Fixture;
use crate::project::Project;
use crate::session::{Orchestration, Session};

fn waiting(kind: AttentionKind, tool: Option<&str>, detail: Option<&str>) -> AttentionContext {
    AttentionContext {
        kind,
        tool_name: tool.map(Into::into),
        tool_input_summary: detail.map(Into::into),
        message: Some("Claude is waiting for your input".into()),
        request: None,
        menu: None,
        prompt_id: 1,
    }
}

#[test]
fn a_permission_says_what_the_session_wants_to_do() {
    let body = |tool, detail| waiting_body(&waiting(AttentionKind::Permission, tool, detail));
    assert_eq!(
        body(Some("Bash"), Some("Run the tests")),
        "Needs permission for Bash: Run the tests"
    );
    assert_eq!(body(Some("Bash"), None), "Needs permission to use Bash");
    assert_eq!(
        body(Some("mcp__linear__create_issue"), None),
        "Needs permission to use create_issue"
    );
    assert_eq!(body(None, None), "Needs your permission");
}

#[test]
fn a_question_and_a_plan_are_told_apart() {
    let body = |tool| waiting_body(&waiting(AttentionKind::Question, Some(tool), None));
    assert_eq!(body("AskUserQuestion"), "Has a question for you");
    assert_eq!(body("ExitPlanMode"), "Has a plan for you to review");
}

#[test]
fn an_idle_session_is_not_called_blocked() {
    let mut ctx = waiting(AttentionKind::Idle, None, None);
    assert_eq!(waiting_body(&ctx), "Waiting for your next prompt");
    // Another tool's own announcement is passed on.
    ctx.message = Some("Review of the login page is done".into());
    assert_eq!(waiting_body(&ctx), "Review of the login page is done");
}

#[test]
fn a_target_survives_the_trip_through_macos() {
    let peer = crate::remote::LocalIdentity::ephemeral().id();
    for target in [
        Target::Session {
            id: "s-a".into(),
            workspace: Some(PathBuf::from("/w/lh/workspace.toml")),
        },
        Target::Session {
            id: "s-a".into(),
            workspace: None,
        },
        Target::Remote {
            peer,
            session_id: "r".into(),
        },
        Target::Pairing,
    ] {
        let raw = serde_json::to_string(&target).expect("encodes");
        assert_eq!(
            serde_json::from_str::<Target>(&raw).expect("decodes"),
            target
        );
    }
}

fn project_with(name: &str, sessions: &[&str]) -> Project {
    let mut p = Project::new(name.into(), PathBuf::from(format!("/tmp/{name}")));
    let now = SystemTime::now();
    for id in sessions {
        p.sessions.push(Session::suspended_from_persisted(
            (*id).into(),
            (*id).into(),
            now,
            now,
            Duration::ZERO,
            None,
            Orchestration::Full,
        ));
    }
    p
}

/// The click is handled by the window holding the session, not the one in
/// front, and picks that session out of several.
#[gpui::test]
fn a_click_selects_the_session_in_the_window_that_holds_it(cx: &mut TestAppContext) {
    let a = Fixture::with_projects(vec![project_with("alpha", &["s-1", "s-2"])], cx);
    let b = Fixture::with_projects(vec![project_with("beta", &["s-3"])], cx);

    let selects = a.update(cx, |state, _, cx| {
        assert!(!state.show_session("s-3", cx), "not this window's session");
        assert!(state.pending_action.is_none());
        assert!(state.show_session("s-2", cx));
        matches!(
            state.pending_action.take(),
            Some(PendingAction::Session(SessionAction::SelectSession {
                project_idx: 0,
                session_idx: 1
            }))
        )
    });
    assert!(selects);
    cx.update(|cx| {
        assert_eq!(open_windows::owner_window(cx, "s-2"), Some(a.window));
        assert_eq!(open_windows::owner_window(cx, "s-3"), Some(b.window));
        assert_eq!(open_windows::owner_window(cx, "gone"), None);
    });
}

#[gpui::test]
fn a_click_that_cannot_open_its_workspace_says_why(cx: &mut TestAppContext) {
    let fx = Fixture::with_projects(vec![project_with("alpha", &["s-1"])], cx);
    cx.update(|cx| {
        open(
            cx,
            Target::Session {
                id: "gone".into(),
                workspace: Some(PathBuf::from("/nowhere/lh/workspace.toml")),
            },
        )
    });
    let notice = fx.update(cx, |state, _, _| state.sync_notice.clone());
    assert!(
        notice
            .as_deref()
            .is_some_and(|n| n.starts_with("Could not open that session")),
        "{notice:?}"
    );
}

#[gpui::test]
fn a_click_for_an_unpaired_mac_opens_nothing_and_says_so(cx: &mut TestAppContext) {
    let fx = Fixture::new(cx);
    let peer = crate::remote::LocalIdentity::ephemeral().id();
    cx.update(|cx| {
        open(
            cx,
            Target::Remote {
                peer,
                session_id: "r".into(),
            },
        )
    });
    let notice = fx.update(cx, |state, _, _| state.sync_notice.clone());
    assert_eq!(
        notice.as_deref(),
        Some("That Mac is no longer paired with this one.")
    );
}
