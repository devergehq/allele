//! What an agent here gets from a session on a paired Mac.
#![cfg(test)]

use std::time::Duration;

use super::*;
use crate::dispatch::protocol::AskedBy;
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
    let entry = entries("Desk", &host, RemoteHostState::sessions, now).remove(0);
    assert_eq!(entry.machine.as_deref(), Some("Desk"));
    assert_eq!((entry.session_id.as_str(), entry.unreachable), ("s", false));
    assert_eq!(entry.state, allele_contract::State::Running);
    assert_eq!((entry.state_age_secs, entry.dispatched), (30, true));
    assert_eq!(entry.reply_to, None);

    host.connection_lost(now);
    let entry = entries("Desk", &host, RemoteHostState::sessions, now).remove(0);
    assert!(entry.unreachable);
    assert_eq!(
        entry.state,
        allele_contract::State::Running,
        "the last known"
    );
}

/// An agent must learn that its worker over there waits for a person.
#[test]
fn every_state_arrives_as_what_it_is() {
    use crate::dispatch::protocol::SessionState as Old;
    use allele_contract::State;
    for (there, new, old) in [
        (FeedStatus::Running, State::Running, Old::Running),
        (FeedStatus::Idle, State::Idle, Old::Idle),
        (FeedStatus::Done, State::Done, Old::Done),
        (FeedStatus::Suspended, State::Suspended, Old::Suspended),
        (
            FeedStatus::AwaitingInput,
            State::AwaitingInput,
            Old::AwaitingInput,
        ),
        (
            FeedStatus::ResponseReady,
            State::ResponseReady,
            Old::ResponseReady,
        ),
    ] {
        let mut host = RemoteHostState::new();
        host.apply_snapshot(snapshot(vec![session("s", there)]), UNIX_EPOCH);
        let entry = entries("Desk", &host, RemoteHostState::sessions, UNIX_EPOCH).remove(0);
        assert_eq!(entry.state, new);
        assert_eq!(summary(entry).state, old);
    }
}

#[test]
fn a_mac_that_answers_comes_before_one_that_is_gone() {
    let remote = RemoteService::offline(&Default::default());
    let gone = paired(&remote, "Old", vec![session("s", FeedStatus::Idle)]);
    let here = paired(&remote, "Desk", vec![session("s", FeedStatus::Running)]);
    remote.hosts().lost(gone);
    assert_eq!(
        find("s", on_macs(&remote, RemoteHostState::sessions))
            .unwrap()
            .0,
        here
    );
    assert!(find("other", on_macs(&remote, RemoteHostState::sessions)).is_none());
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

    // An older Allele doesn't say who asked.
    for by in [Some(AskedBy::Agent), Some(AskedBy::Person), None] {
        let there = Origin::PairedMac(by);
        assert!(!forward(&status("s"), there, &reply, &mut app));
    }
    let here = Origin::ThisMac;
    assert!(!forward(&status("unknown"), here, &reply, &mut app));
    assert!(!forward(&Request::SessionsList, here, &reply, &mut app));
    assert!(answer.try_recv().is_err());

    assert!(forward(&status("s"), here, &reply, &mut app));
    let Ok(Response::Status { session }) = answer.try_recv() else {
        panic!("no status");
    };
    assert_eq!(session.name, "Fix the tests");

    remote.hosts().lost(desk);
    let discard = Request::SessionsDiscard {
        session_id: "s".into(),
    };
    for request in [status("s"), discard] {
        assert!(forward(&request, here, &reply, &mut app));
        let (code, text) = code_and_text(answer.try_recv().unwrap());
        assert_eq!(code, ErrorCode::MachineUnreachable);
        assert!(text.contains("Desk"), "{text}");
    }
}

/// The line that the other Mac writes above it would hide these from its check.
#[gpui::test]
fn a_prompt_is_checked_before_it_is_sent(cx: &mut gpui::TestAppContext) {
    let remote = RemoteService::offline(&Default::default());
    paired(&remote, "Desk", vec![session("s", FeedStatus::Idle)]);
    cx.update(|cx| cx.set_global(AppServices::with_remote(remote)));
    let (reply, answer) = std::sync::mpsc::channel();
    let mut app = cx.to_async();
    let mut ask = |prompt: String| {
        let request = Request::SessionsPrompt {
            session_id: "s".into(),
            prompt,
        };
        assert!(forward(&request, Origin::ThisMac, &reply, &mut app));
    };
    let max = allele_contract::PROMPT_MAX_CHARS;
    let room = max - crate::stream::added_on_paired_mac("a");
    for bad in ["", " /exit", "!ls", "#note", &"a".repeat(room + 1)] {
        ask(bad.to_string());
        let (code, text) = code_and_text(answer.try_recv().expect("refused at once"));
        assert_eq!(code, ErrorCode::BadRequest, "{text}");
    }
    let longest = "a".repeat(room);
    let there = crate::stream::on_paired_mac(&longest, &"M".repeat(500));
    assert_eq!(there.chars().count(), max, "the other Mac takes it");
    ask(longest);
    // It got past the check: the refusal is now the missing connection's, and
    // that comes from the remote service's own threads.
    cx.executor().allow_parking();
    let tries = (0..2_000).find_map(|_| {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
        answer.try_recv().ok()
    });
    let (code, text) = code_and_text(tries.expect("an answer"));
    assert_eq!(code, ErrorCode::MachineUnreachable, "{text}");
}

#[gpui::test]
fn a_session_its_mac_no_longer_lists_is_never_no_such_session(cx: &mut gpui::TestAppContext) {
    let remote = RemoteService::offline(&Default::default());
    let desk = paired(&remote, "Desk", vec![session("s", FeedStatus::Idle)]);
    cx.update(|cx| cx.set_global(AppServices::with_remote(remote.clone())));
    let (reply, answer) = std::sync::mpsc::channel();
    let mut app = cx.to_async();
    let mut ask = || {
        let request = Request::SessionsStatus {
            session_id: "s".into(),
        };
        assert!(forward(&request, Origin::ThisMac, &reply, &mut app));
        answer.try_recv().unwrap()
    };

    remote.hosts().snapshot(desk, snapshot(Vec::new()));
    let (code, text) = code_and_text(ask());
    assert_eq!(code, ErrorCode::SessionNotListed);
    assert!(text.contains("Desk"), "{text}");
    let (listed, unlisted) = cx.update(|cx| sessions(cx));
    assert_eq!((listed.len(), unlisted.len()), (0, 1));

    let back = vec![session("s", FeedStatus::Running)];
    remote.hosts().snapshot(desk, snapshot(back));
    assert!(matches!(ask(), Response::Status { .. }));
}
