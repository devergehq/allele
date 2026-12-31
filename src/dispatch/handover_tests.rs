#![cfg(test)]

use std::time::{Duration, SystemTime};

use gpui::TestAppContext;

use super::*;
use crate::app_state::fixture::{Fixture, FixtureSpec};
use crate::dispatch::admission::{live_dispatched_count, DispatchLimits};
use crate::project::{LoadingSession, Project};
use crate::state::{ArchivedSession, PersistedSession};

const LIMIT: u8 = 2;

fn session(id: &str, depth: u8) -> Session {
    let now = SystemTime::now();
    let mut session = Session::suspended_from_persisted(
        id.into(),
        format!("Name of {id}"),
        now,
        now,
        Duration::ZERO,
        None,
        Orchestration::StartupOnly,
    );
    if depth > 0 {
        session.origin = SessionOrigin::Dispatched {
            by_session_id: "lead".into(),
            by_label: "Lead".into(),
            depth,
            chain: Vec::new(),
        };
    }
    session
}

/// A window with one project, `name`, in a folder that exists.
fn window(name: &str, sessions: Vec<Session>, cx: &mut TestAppContext) -> Fixture {
    let folder = tempfile::tempdir().expect("a folder").keep();
    let mut project = Project::new(name.into(), folder);
    project.sessions = sessions;
    let settings = crate::settings::Settings {
        agents: vec![crate::settings::AgentConfig {
            id: "cat".into(),
            kind: crate::settings::AgentKind::Generic,
            display_name: "cat".into(),
            path: Some("/bin/cat".into()),
            extra_args: Vec::new(),
            enabled: true,
        }],
        dispatch: DispatchLimits {
            max_depth: LIMIT,
            max_sessions: 3,
        },
        ..Default::default()
    };
    let spec = FixtureSpec {
        projects: vec![project],
        settings,
        ..Default::default()
    };
    Fixture::build(spec, cx)
}

fn request(caller: Option<&str>) -> HandOverRequest {
    HandOverRequest {
        project: "alpha".into(),
        name: "next".into(),
        prompt: "/read the brief\n".into(),
        orchestration: None,
        caller_session_id: caller.map(Into::into),
        caller_reply_to: None,
        group: None,
        machine: None,
    }
}

/// What a create or a handover starts, without a folder or an agent.
fn placeholder(state: &mut AppState, id: &str, name: String) -> Option<String> {
    let loading = LoadingSession {
        id: id.into(),
        label: name,
        status: String::new(),
        archiving: false,
    };
    state.projects[0].loading_sessions.push(loading);
    Some(id.into())
}

type Told = (Option<String>, Orchestration);

/// Ask, in `fx`, for a handover whose new session gets the id `new`.
fn ask(
    fx: &Fixture,
    request: &HandOverRequest,
    new: &str,
    cx: &mut TestAppContext,
) -> Result<Told, Refusal> {
    fx.update(cx, |state, _, cx| {
        let mut told = None;
        begin(request, state, cx, |state, _, name, prompt, how, _| {
            told = Some((prompt, how));
            placeholder(state, new, name)
        })?;
        Ok(told.expect("it was made"))
    })
}

/// The new session's folder is ready, as `add_session_to_project_with_details`
/// does it.
fn arrive(fx: &Fixture, id: &str, cx: &mut TestAppContext) {
    fx.update(cx, |state, _, cx| {
        let mut new = session(id, 0);
        state.projects[0].loading_sessions.retain(|l| l.id != id);
        new.origin = state.pending_dispatch_origins.remove(id).expect("parked");
        landed(state, &mut new, cx);
        state.projects[0].sessions.push(new);
    });
}

fn hand_over(fx: &Fixture, from: &str, new: &str, cx: &mut TestAppContext) {
    ask(fx, &request(Some(from)), new, cx).expect("handed over");
    arrive(fx, new, cx);
}

/// Ask for a helper, and give it up again when it was allowed.
fn helper(fx: &Fixture, caller: &str, cx: &mut TestAppContext) -> Result<u8, ErrorCode> {
    let request: CreateRequest = serde_json::from_value(serde_json::json!({
        "project": "alpha", "name": "helper", "prompt": "go", "caller_session_id": caller,
    }))
    .unwrap();
    fx.update(cx, |state, _, cx| {
        create::begin_with(&request, None, state, cx, |state, _, name, _, _, _| {
            placeholder(state, "helper", name)
        })
        .map_err(|(code, _)| code)?;
        state.projects[0].loading_sessions.clear();
        let origin = state.pending_dispatch_origins.remove("helper");
        Ok(origin.expect("parked").depth())
    })
}

fn code<T: std::fmt::Debug>(answer: Result<T, Refusal>) -> ErrorCode {
    answer.expect_err("refused").0
}

/// Every session as `state.json` keeps it, read back into a new window.
fn restarted(fx: &Fixture, cx: &mut TestAppContext) -> Fixture {
    let (saved, archives) = fx.update(cx, |state, _, _| {
        let project = &state.projects[0];
        let saved = project.sessions.iter();
        let saved = saved.map(|s| PersistedSession::from_session(s, &project.id));
        let saved = serde_json::to_string(&saved.collect::<Vec<_>>()).unwrap();
        (saved, serde_json::to_string(&project.archives).unwrap())
    });
    fx.window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    let saved: Vec<PersistedSession> = serde_json::from_str(&saved).unwrap();
    let sessions = saved.iter().map(crate::session_ops::session_from_persisted);
    let back = window("alpha", sessions.collect(), cx);
    let archives: Vec<ArchivedSession> = serde_json::from_str(&archives).unwrap();
    back.update(cx, |state, _, _| state.projects[0].archives = archives);
    back
}

#[gpui::test]
fn at_the_limit_a_session_hands_over_to_one_at_the_top(cx: &mut TestAppContext) {
    let fx = window("alpha", vec![session("old", LIMIT)], cx);
    assert_eq!(helper(&fx, "old", cx), Err(ErrorCode::DepthLimitExceeded));

    let (prompt, how) = ask(&fx, &request(Some("old")), "new", cx).unwrap();
    // As it was written: no reply address, no word about who sent it.
    assert_eq!(prompt.as_deref(), Some("/read the brief\n"));
    assert_eq!(how, Orchestration::StartupOnly, "as the old one runs");
    arrive(&fx, "new", cx);

    fx.update(cx, |state, _, cx| {
        let [old, new] = &state.projects[0].sessions[..] else {
            panic!("two sessions");
        };
        assert_eq!(new.origin, SessionOrigin::Human);
        // What the sidebar writes under a helper.
        assert_eq!(new.origin.dispatched_by(), None);
        let from = new.handover.from.as_ref().expect("recorded");
        assert_eq!((&*from.session_id, &*from.name), ("old", "Name of old"));
        assert_eq!(old.handover.to.as_ref().unwrap().session_id, "new");
        let entry = crate::dispatch::ext::entry(new, "alpha", cx);
        assert_eq!(entry.handed_over_from.as_deref(), Some("old"));
        assert_eq!((entry.depth, entry.parent), (0, None));
        assert!(state.state_dirty, "it is saved");
    });
    assert_eq!(helper(&fx, "new", cx), Ok(1));
    // And the chain goes on from there.
    hand_over(&fx, "new", "third", cx);
}

#[gpui::test]
fn a_session_hands_over_once_and_starts_nothing_after(cx: &mut TestAppContext) {
    let fx = window("alpha", vec![session("old", 0)], cx);
    assert_eq!(helper(&fx, "old", cx), Ok(1));
    ask(&fx, &request(Some("old")), "new", cx).unwrap();
    // At once: the first one is still starting.
    let (code_, message) = ask(&fx, &request(Some("old")), "twin", cx).unwrap_err();
    assert_eq!(code_, ErrorCode::AlreadyHandedOver);
    assert!(message.contains("is handing its work over"), "{message}");
    assert_eq!(helper(&fx, "old", cx), Err(ErrorCode::AlreadyHandedOver));

    arrive(&fx, "new", cx);
    for fx in [&fx, &restarted(&fx, cx)] {
        if fx.window.update(cx, |_, _, _| ()).is_err() {
            continue; // the one that was closed
        }
        let (code_, message) = ask(fx, &request(Some("old")), "twin", cx).unwrap_err();
        assert_eq!(code_, ErrorCode::AlreadyHandedOver);
        assert!(message.contains("(session_id new)"), "{message}");
        assert_eq!(helper(fx, "old", cx), Err(ErrorCode::AlreadyHandedOver));
        assert_eq!(helper(fx, "new", cx), Ok(1), "the new one may");
    }
}

/// Neither end is needed: the other can be archived, or in a closed window.
#[gpui::test]
fn either_end_alone_refuses_a_second_one(cx: &mut TestAppContext) {
    for lost in ["old's mark", "new"] {
        let fx = window("alpha", vec![session("old", 0)], cx);
        hand_over(&fx, "old", "new", cx);
        fx.update(cx, |state, _, _| {
            let sessions = &mut state.projects[0].sessions;
            if lost == "new" {
                sessions.pop();
            } else {
                sessions[0].handover.to = None;
            }
        });
        let answer = ask(&fx, &request(Some("old")), "twin", cx);
        assert_eq!(code(answer), ErrorCode::AlreadyHandedOver, "without {lost}");
        fx.window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
}

#[gpui::test]
fn it_holds_across_windows(cx: &mut TestAppContext) {
    let a = window("other", vec![session("old", 1)], cx);
    let b = window("alpha", Vec::new(), cx);
    ask(&b, &request(Some("old")), "new", cx).unwrap();
    let again = ask(&b, &request(Some("old")), "twin", cx);
    assert_eq!(code(again), ErrorCode::AlreadyHandedOver);
    arrive(&b, "new", cx);
    a.update(cx, |state, _, _| {
        let to = &state.projects[0].sessions[0].handover.to;
        assert_eq!(to.as_ref().unwrap().session_id, "new");
        let saved = state.state_dirty || state.state_gate.written_at.is_some();
        assert!(saved, "that window saves it too");
    });
}

#[gpui::test]
fn after_the_archive_it_is_still_once(cx: &mut TestAppContext) {
    for new_is_there in [false, true] {
        let fx = window("alpha", vec![session("old", 1)], cx);
        ask(&fx, &request(Some("old")), "new", cx).unwrap();
        if new_is_there {
            arrive(&fx, "new", cx);
        }
        fx.update(cx, |state, window, cx| {
            let cursor = SessionCursor {
                project_idx: 0,
                session_idx: 0,
            };
            state.remove_session(cursor, window, cx);
        });
        if !new_is_there {
            arrive(&fx, "new", cx);
        }
        // Only the archive says it now.
        fx.update(cx, |state, _, _| state.projects[0].sessions.clear());
        let fx = restarted(&fx, cx);
        fx.update(cx, |state, _, _| {
            let to = state.projects[0].archives[0].handover.to.as_ref();
            assert_eq!(to.unwrap().session_id, "new", "goes back with a restore");
        });
        assert_eq!(helper(&fx, "old", cx), Err(ErrorCode::AlreadyHandedOver));
        fx.window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
}

/// The new one is archived, and the old one's own mark is missing.
#[gpui::test]
fn an_archived_successor_still_counts(cx: &mut TestAppContext) {
    let fx = window("alpha", vec![session("old", 0)], cx);
    hand_over(&fx, "old", "new", cx);
    fx.update(cx, |state, window, cx| {
        let cursor = SessionCursor {
            project_idx: 0,
            session_idx: 1,
        };
        state.remove_session(cursor, window, cx);
        state.projects[0].sessions[0].handover.to = None;
    });
    let again = ask(&fx, &request(Some("old")), "twin", cx);
    assert_eq!(code(again), ErrorCode::AlreadyHandedOver);
    assert_eq!(helper(&fx, "old", cx), Err(ErrorCode::AlreadyHandedOver));
}

/// The old one's workspace was closed while the new one was made, so its file
/// doesn't have the handover. It gets it when it opens again, wherever the new
/// one is by then.
#[gpui::test]
fn a_workspace_that_was_closed_meanwhile_catches_up(cx: &mut TestAppContext) {
    for place in ["closed", "archived in a closed one", "open", "archived"] {
        let old = window("beta", vec![session("old", 0), session("free", 0)], cx);
        let new = window("alpha", Vec::new(), cx);
        ask(&new, &request(Some("old")), "new", cx).unwrap();
        let mut saved = old.update(cx, |state, _, _| state.state_snapshot());
        old.window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        drop(old);
        arrive(&new, "new", cx);
        if place.starts_with("archived") {
            new.update(cx, |state, window, cx| {
                let cursor = SessionCursor {
                    project_idx: 0,
                    session_idx: 0,
                };
                state.remove_session(cursor, window, cx);
            });
        }
        let dir = tempfile::tempdir().expect("a folder");
        let (json, states) = (dir.path().join("state.json"), dir.path().join("state"));
        std::fs::create_dir(&states).unwrap();
        // One that can't be read doesn't hide the others.
        std::fs::write(states.join("a.json"), "{").unwrap();
        if place.contains("closed") {
            let snapshot = new.update(cx, |state, _, _| state.state_snapshot());
            snapshot.save_to(&states.join("b.json")).unwrap();
            new.window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            cx.run_until_parked();
        }

        assert!(
            cx.update(|cx| recall(&mut saved, &json, &states, cx)),
            "{place}"
        );
        let to = |id: &str| {
            let found = saved.sessions.iter().find(|s| s.id == id);
            found.expect("saved").handover.to.clone()
        };
        assert_eq!(to("old").expect(place).session_id, "new");
        assert_eq!(to("free"), None);
        let again = cx.update(|cx| recall(&mut saved, &json, &states, cx));
        assert!(!again, "nothing more to write");
        let sessions = saved.sessions.iter();
        let sessions = sessions.map(crate::session_ops::session_from_persisted);
        let reopened = window("beta", sessions.collect(), cx);
        let mut twice = request(Some("old"));
        twice.project = "beta".into();
        let twice = ask(&reopened, &twice, "twin", cx);
        assert_eq!(code(twice), ErrorCode::AlreadyHandedOver, "{place}");
        reopened
            .window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        if !place.contains("closed") {
            new.window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            cx.run_until_parked();
        }
    }
}

#[gpui::test]
fn a_caller_allele_cannot_identify_is_refused(cx: &mut TestAppContext) {
    let mut twin = session("twin", 0);
    twin.claude_session_id = Some("shared".into());
    let mut other = session("other", 0);
    other.claude_session_id = Some("shared".into());
    let fx = window("alpha", vec![twin, other], cx);
    for caller in [None, Some("nobody"), Some(""), Some("shared")] {
        let answer = ask(&fx, &request(caller), "new", cx);
        assert_eq!(code(answer), ErrorCode::CallerNotKnown, "{caller:?}");
    }
    let mut elsewhere = request(Some("nobody"));
    elsewhere.caller_reply_to = Some("uds:/s/1.sock".into());
    assert_eq!(
        code(ask(&fx, &elsewhere, "new", cx)),
        ErrorCode::CallerNotKnown
    );
    // An ordinary create still takes it for the user's.
    assert_eq!(helper(&fx, "nobody", cx), Ok(1));
}

#[gpui::test]
fn a_failed_start_leaves_the_handover(cx: &mut TestAppContext) {
    let fx = window("alpha", vec![session("old", LIMIT)], cx);
    // Refused before anything starts.
    let mut wrong = request(Some("old"));
    wrong.project = "nowhere".into();
    let answer = ask(&fx, &wrong, "new", cx);
    assert_eq!(code(answer), ErrorCode::ProjectNotRegistered);
    let none = fx.update(cx, |state, _, cx| {
        let request = request(Some("old"));
        begin(&request, state, cx, |_, _, _, _, _, _| None).map(|_| ())
    });
    assert_eq!(code(none), ErrorCode::CloneFailed);

    // Its folder can't be made.
    ask(&fx, &request(Some("old")), "new", cx).unwrap();
    fx.update(cx, |state, _, _| {
        state.creation_failed(0, "new", "no branch named main".into());
    });

    // Its agent ends at once.
    hand_over(&fx, "old", "newer", cx);
    let undone = fx.update(cx, |state, window, cx| {
        assert!(!undo(state, "newer", window, cx), "it isn't done");
        state.projects[0].sessions[1].status = SessionStatus::Done;
        undo(state, "newer", window, cx)
    });
    assert!(undone);
    fx.update(cx, |state, _, _| {
        assert_eq!(state.projects[0].sessions.len(), 1);
        assert!(state.projects[0].archives[0].handover.is_empty());
    });

    hand_over(&fx, "old", "newest", cx);
}

/// What the caller reads, and what is left.
#[gpui::test]
fn a_new_agent_that_ends_at_once_is_reported_and_undone(cx: &mut TestAppContext) {
    let fx = window("alpha", vec![session("old", 0)], cx);
    let answer = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot = answer.clone();
    fx.update(cx, |state, _, cx| {
        let request = request(Some("old"));
        let started = begin(&request, state, cx, |state, _, name, _, _, _| {
            placeholder(state, "new", name)
        });
        let started = started.expect("begun");
        cx.spawn(async move |this, cx| {
            *slot.borrow_mut() = Some(finish(started, Origin::ThisMac, &this, cx).await);
        })
        .detach();
    });
    arrive(&fx, "new", cx);
    fx.update(cx, |state, _, _| {
        state.projects[0].sessions[1].status = SessionStatus::Done;
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    let answer = answer.borrow_mut().take().expect("answered");
    let Response::Error { code, message } = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(code, ErrorCode::AgentExited, "{message}");
    assert!(message.contains("you can hand over again"), "{message}");
    assert!(!message.contains("still in the sidebar"), "{message}");
    fx.update(cx, |state, _, _| {
        let [old] = &state.projects[0].sessions[..] else {
            panic!("only the old one is left");
        };
        assert!(old.handover.is_empty());
    });
}

/// Ask through `finish`, and keep what the caller is told.
fn started(
    fx: &Fixture,
    cx: &mut TestAppContext,
) -> std::rc::Rc<std::cell::RefCell<Option<Response>>> {
    let answer = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot = answer.clone();
    fx.update(cx, |state, _, cx| {
        let request = request(Some("old"));
        let started = begin(&request, state, cx, |state, _, name, _, _, _| {
            placeholder(state, "new", name)
        });
        let started = started.expect("begun");
        cx.spawn(async move |this, cx| {
            *slot.borrow_mut() = Some(finish(started, Origin::ThisMac, &this, cx).await);
        })
        .detach();
    });
    cx.run_until_parked();
    answer
}

fn pass(seconds: u64, cx: &mut TestAppContext) {
    for _ in 0..seconds * 10 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }
}

/// The time for a large folder isn't taken from the time to take the prompt.
#[gpui::test]
fn a_slow_folder_does_not_hide_an_agent_that_ends(cx: &mut TestAppContext) {
    for (seconds, answered) in [(130, false), (400, true)] {
        let fx = window("alpha", vec![session("old", 0)], cx);
        let answer = started(&fx, cx);
        pass(seconds, cx);
        assert_eq!(answer.borrow().is_some(), answered, "after {seconds}s");
        if let Some(Response::Error { code, message }) = &*answer.borrow() {
            assert_eq!(*code, ErrorCode::PromptDeliveryUnconfirmed);
            assert!(message.contains("still being made"), "{message}");
            assert!(!message.contains("alive"), "{message}");
            assert!(
                message.contains("session_not_found until then"),
                "{message}"
            );
        }
        arrive(&fx, "new", cx);
        fx.update(cx, |state, _, _| {
            state.projects[0].sessions[1].status = SessionStatus::Done;
        });
        pass(1, cx);
        if !answered {
            let Some(Response::Error { code, .. }) = &*answer.borrow() else {
                panic!("not told");
            };
            assert_eq!(*code, ErrorCode::AgentExited);
        }
        hand_over(&fx, "old", "newer", cx);
        fx.window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
}

/// It resumed the conversation of one that handed over. Its process says who
/// it is, so the conversation's id must not make it that one.
#[gpui::test]
fn one_that_resumed_the_conversation_is_not_the_old_one(cx: &mut TestAppContext) {
    use crate::terminal::{InitialFocus, ShellCommand, TerminalView};
    use gpui::AppContext as _;
    let fx = window("alpha", vec![session("old", 0), session("resumed", 0)], cx);
    hand_over(&fx, "old", "new", cx);
    let pid = fx.update(cx, |state, window, cx| {
        let view = cx.new(|cx| {
            let sleep = ShellCommand::with_args_env("/bin/sleep", vec!["60".into()], Vec::new());
            let focus = InitialFocus::Leave;
            TerminalView::new(window, cx, Some(sleep), None, 13.0, Vec::new(), focus)
        });
        let pid = view.read(cx).agent_pid().expect("it runs");
        let resumed = &mut state.projects[0].sessions[1];
        resumed.terminal_view = Some(view);
        resumed.claude_session_id = Some("old".into());
        pid
    });
    let address = format!("uds:/anywhere/{pid}.sock");
    fx.update(cx, |state, _, cx| {
        let by = |address: Option<&str>| handed_over(&[&*state], Some("old"), address, cx);
        assert_eq!(by(Some(&address)), None);
        assert!(by(None).is_some(), "and without it, it can be the old one");
    });
}

/// It lands while the old one comes back from the archive, which takes as long
/// as making its folder.
#[gpui::test]
fn a_restore_meanwhile_keeps_the_handover(cx: &mut TestAppContext) {
    let fx = window("alpha", vec![session("old", 0)], cx);
    let archive = |fx: &Fixture, cx: &mut TestAppContext| {
        fx.update(cx, |state, window, cx| {
            let cursor = SessionCursor {
                project_idx: 0,
                session_idx: 0,
            };
            state.remove_session(cursor, window, cx);
        });
    };
    ask(&fx, &request(Some("old")), "new", cx).unwrap();
    archive(&fx, cx);
    // The restore has begun: this is the session it will bring back.
    let restored = session("old", 0);
    arrive(&fx, "new", cx);
    fx.update(cx, |state, _, _| {
        state.bring_back("alpha", restored);
        assert!(state.projects[0].archives.is_empty());
        let old = state.projects[0].sessions.last().unwrap();
        assert_eq!(old.handover.to.as_ref().unwrap().session_id, "new");
    });
}

/// Its work went on to a third one, so the old one doesn't get it back.
#[gpui::test]
fn one_that_handed_over_itself_is_not_undone(cx: &mut TestAppContext) {
    for third_is_there in [false, true] {
        let fx = window("alpha", vec![session("old", 0)], cx);
        hand_over(&fx, "old", "new", cx);
        ask(&fx, &request(Some("new")), "third", cx).unwrap();
        if third_is_there {
            arrive(&fx, "third", cx);
        }
        fx.update(cx, |state, window, cx| {
            state.projects[0].sessions[1].status = SessionStatus::Done;
            assert!(!undo(state, "new", window, cx), "{third_is_there}");
            assert_eq!(state.projects[0].sessions[1].id, "new", "still there");
        });
        let again = ask(&fx, &request(Some("old")), "twin", cx);
        assert_eq!(code(again), ErrorCode::AlreadyHandedOver);
        fx.window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
}

/// Undone while the old one is in the archive: it can hand over once it's back.
#[gpui::test]
fn undone_in_the_archive_too(cx: &mut TestAppContext) {
    let fx = window("alpha", vec![session("old", 0)], cx);
    hand_over(&fx, "old", "new", cx);
    fx.update(cx, |state, window, cx| {
        let cursor = SessionCursor {
            project_idx: 0,
            session_idx: 0,
        };
        state.remove_session(cursor, window, cx);
        state.projects[0].sessions[0].status = SessionStatus::Done;
        assert!(undo(state, "new", window, cx));
        let archives = &state.projects[0].archives;
        assert!(archives.iter().all(|a| a.handover.is_empty()));
    });
}

/// A session at a paired Mac hands over there, never here.
#[gpui::test]
fn a_paired_mac_cannot_ask(cx: &mut TestAppContext) {
    use crate::dispatch::protocol::AskedBy;
    let fx = window("alpha", vec![session("old", 0)], cx);
    for by in [None, Some(AskedBy::Agent), Some(AskedBy::Person)] {
        let answer = std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot = answer.clone();
        fx.update(cx, |_, _, cx| {
            cx.spawn(async move |this, cx| {
                let request = request(Some("old"));
                let origin = Origin::PairedMac(by);
                *slot.borrow_mut() = Some(run(request, origin, &this, cx).await);
            })
            .detach();
        });
        cx.run_until_parked();
        let answer = answer.borrow_mut().take();
        let Some(Response::Error { code, .. }) = answer else {
            panic!("{answer:?}");
        };
        assert_eq!(code, ErrorCode::PermissionDenied);
    }
}

/// A helper that hands over and is discarded frees its own place only. Or a
/// lead could start helpers without end, each leaving a session behind.
#[gpui::test]
fn the_place_in_the_cap_goes_along(cx: &mut TestAppContext) {
    let fx = window("alpha", vec![session("lead", 0), session("h1", 1)], cx);
    let live = |cx: &mut TestAppContext| fx.update(cx, |state, _, _| live_dispatched_count(state));
    hand_over(&fx, "h1", "t1", cx);
    assert_eq!(live(cx), 2);
    hand_over(&fx, "t1", "t2", cx);
    assert_eq!(live(cx), 3);
    assert_eq!(helper(&fx, "lead", cx), Err(ErrorCode::CapacityExceeded));
    // A full cap doesn't stop a session from being replaced.
    hand_over(&fx, "lead", "lead2", cx);
    assert_eq!(live(cx), 3, "the user's own session counted nowhere");
    let fx = restarted(&fx, cx);
    fx.update(cx, |state, _, _| {
        assert_eq!(live_dispatched_count(state), 3)
    });
}

#[gpui::test]
fn what_a_handover_does_not_do(cx: &mut TestAppContext) {
    let fx = window("alpha", vec![session("old", 0)], cx);
    for machine in ["auto", "Desk", ""] {
        let mut there = request(Some("old"));
        there.machine = Some(machine.into());
        let (code, message) = ask(&fx, &there, "new", cx).unwrap_err();
        assert_eq!(code, ErrorCode::BadRequest);
        assert!(message.contains("this Mac only"), "{message}");
    }
    let mut empty = request(Some("old"));
    empty.prompt = " \n".into();
    assert_eq!(code(ask(&fx, &empty, "new", cx)), ErrorCode::BadRequest);

    fx.update(cx, |state, _, _| state.user_settings.dispatch.max_depth = 0);
    let off = ask(&fx, &request(Some("old")), "new", cx);
    assert_eq!(code(off), ErrorCode::DepthLimitExceeded, "0 is off");
}

/// `machine` and `auto` don't go through this Mac's own check of a create.
#[gpui::test]
fn a_create_for_another_mac_is_refused_too(cx: &mut TestAppContext) {
    let fx = window("alpha", vec![session("old", 0), session("free", 0)], cx);
    hand_over(&fx, "old", "new", cx);
    for machine in ["auto", "Desk"] {
        let request: CreateRequest = serde_json::from_value(serde_json::json!({
            "project": "alpha", "name": "helper", "prompt": "go",
            "caller_session_id": "old", "machine": machine,
        }))
        .unwrap();
        let (reply, answer) = std::sync::mpsc::channel();
        let op = crate::dispatch::protocol::Request::SessionsCreate(request.clone());
        let mut app = cx.to_async();
        assert!(crate::runner::route::forward(
            &op,
            Origin::ThisMac,
            &reply,
            &mut app
        ));
        let Ok(Response::Error { code, .. }) = answer.try_recv() else {
            panic!("no refusal for {machine}");
        };
        assert_eq!(code, ErrorCode::AlreadyHandedOver);
        let free = CreateRequest {
            caller_session_id: Some("free".into()),
            ..request
        };
        assert!(cx.update(|cx| refusal(&free, cx)).is_none());
    }
}

/// An older Allele ignores the field, and what it wrote still loads.
#[test]
fn a_session_without_a_handover_is_saved_as_before() {
    let saved = PersistedSession::from_session(&session("s", 1), "p");
    let saved = serde_json::to_value(saved).unwrap();
    assert_eq!(saved.get("handover"), None);
    let back: PersistedSession = serde_json::from_value(saved).unwrap();
    assert!(back.handover.is_empty());
}

/// A copy from another Mac, from before the handover, takes nothing back.
#[test]
fn a_pulled_copy_does_not_give_the_handover_back() {
    let to = Successor {
        session_id: "new".into(),
        name: "New".into(),
    };
    let known = crate::session::Handover {
        to: Some(to),
        from: None,
    };
    let pulled = crate::session::Handover::default();
    assert_eq!(pulled.or(&known), known);
}
