//! What an agent here gets from a session on a paired Mac.
#![cfg(test)]

use std::time::Duration;

use super::*;
use crate::remote::peers::TrustedPeer;
use crate::remote::LocalIdentity;
use crate::status_feed::model::StatusSnapshot;

fn session(id: &str, status: FeedStatus) -> model::SessionEntry {
    model::SessionEntry {
        id: id.into(),
        label: "Fix the tests".into(),
        project_id: "p".into(),
        project_name: "app".into(),
        git_remote: None,
        group: Some("review".into()),
        status,
        attention: None,
        dispatched: true,
        last_activity_ms: 10_000,
    }
}

fn snapshot(sessions: Vec<model::SessionEntry>) -> StatusSnapshot {
    StatusSnapshot { seq: 1, sessions }
}

/// A service that is paired with `machine`, which has `sessions`.
fn paired(remote: &RemoteService, machine: &str, sessions: Vec<model::SessionEntry>) -> PeerId {
    let id = LocalIdentity::ephemeral().id();
    let peer = TrustedPeer::newly_paired(id, machine);
    remote.registry().add_paired(peer).unwrap();
    remote.hosts().snapshot(id, snapshot(sessions));
    id
}

#[test]
fn a_listed_session_names_its_mac() {
    let mut host = RemoteHostState::new();
    let now = UNIX_EPOCH + Duration::from_secs(40);
    host.apply_snapshot(snapshot(vec![session("s", FeedStatus::Running)]), now);
    let entry = entries("Desk", &host, now).remove(0);
    assert_eq!(entry.machine.as_deref(), Some("Desk"));
    assert_eq!((entry.session_id.as_str(), entry.unreachable), ("s", false));
    assert_eq!(entry.state, allele_contract::State::Running);
    assert_eq!((entry.state_age_secs, entry.dispatched), (30, true));
    assert_eq!(entry.reply_to, None);

    host.connection_lost(now);
    let entry = entries("Desk", &host, now).remove(0);
    assert!(entry.unreachable);
    assert_eq!(
        entry.state,
        allele_contract::State::Running,
        "the last known"
    );
}

#[test]
fn a_mac_that_answers_comes_before_one_that_is_gone() {
    let remote = RemoteService::offline(&Default::default());
    let gone = paired(&remote, "Old", vec![session("s", FeedStatus::Idle)]);
    let here = paired(&remote, "Desk", vec![session("s", FeedStatus::Running)]);
    remote.hosts().lost(gone);
    assert_eq!(find("s", all(&remote)).unwrap().0, here);
    assert!(find("other", all(&remote)).is_none());
}

fn code_and_text(answer: Response) -> (ErrorCode, String) {
    match answer {
        Response::Error { code, message } => (code, message),
        other => panic!("{other:?}"),
    }
}

#[test]
fn no_answer_is_never_no_such_session() {
    let said = |e| code_and_text(answer_of("Desk", Err(e)));
    for e in [CallError::Dropped, CallError::TimedOut] {
        let (code, text) = said(e);
        assert_eq!(code, ErrorCode::MachineUnreachable);
        assert!(
            text.starts_with("Desk ") && text.contains("may still"),
            "{text}"
        );
    }
    let (code, text) = said(CallError::Unreachable);
    assert_eq!(code, ErrorCode::MachineUnreachable);
    assert!(!text.contains("may still"), "{text}");
    assert_eq!(said(CallError::Busy).0, ErrorCode::CapacityExceeded);
}

#[test]
fn a_refusal_says_which_mac_refused() {
    let refused = Response::Error {
        code: ErrorCode::PermissionDenied,
        message: "no".into(),
    };
    let (code, text) = code_and_text(answer_of("Desk", Ok(refused)));
    assert_eq!(
        (code, text.as_str()),
        (ErrorCode::PermissionDenied, "Desk: no")
    );
}

#[gpui::test]
fn only_this_macs_own_agents_are_led_to_another(cx: &mut gpui::TestAppContext) {
    let remote = RemoteService::offline(&Default::default());
    let desk = paired(&remote, "Desk", vec![session("s", FeedStatus::Idle)]);
    cx.update(|cx| cx.set_global(AppServices::with_remote(remote.clone())));
    let (reply, answer) = std::sync::mpsc::channel();
    let status = |id: &str| Request::SessionsStatus {
        session_id: id.into(),
    };
    let mut app = cx.to_async();

    for by in [AskedBy::Agent, AskedBy::Person] {
        assert!(!forward(&status("s"), Some(by), &reply, &mut app));
    }
    assert!(!forward(&status("unknown"), None, &reply, &mut app));
    assert!(!forward(&Request::SessionsList, None, &reply, &mut app));
    assert!(answer.try_recv().is_err());

    assert!(forward(&status("s"), None, &reply, &mut app));
    let Ok(Response::Status { session }) = answer.try_recv() else {
        panic!("no status");
    };
    assert_eq!(session.name, "Fix the tests");

    remote.hosts().lost(desk);
    let discard = Request::SessionsDiscard {
        session_id: "s".into(),
    };
    for request in [status("s"), discard] {
        assert!(forward(&request, None, &reply, &mut app));
        let (code, text) = code_and_text(answer.try_recv().unwrap());
        assert_eq!(code, ErrorCode::MachineUnreachable);
        assert!(text.contains("Desk"), "{text}");
    }
}
