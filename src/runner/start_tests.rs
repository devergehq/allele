//! What an agent gets that names a Mac for a new session.
#![cfg(test)]

use std::cell::RefCell;
use std::future::ready;

use super::*;
use crate::dispatch::protocol::{CreatedSession, SessionState};
use crate::project::Project;
use crate::remote::{LocalIdentity, PeerId};

type Answer = Result<Response, CallError>;

fn request() -> CreateRequest {
    CreateRequest {
        project: "app".into(),
        name: "Worker".into(),
        prompt: "go".into(),
        orchestration: Default::default(),
        caller_session_id: Some("lead".into()),
        caller_reply_to: Some("uds:/x.sock".into()),
        group: Some("review".into()),
        machine: Some("Desk".into()),
        session_id: None,
        chain: vec![Ancestor {
            session_id: "lead".into(),
            name: "Lead".into(),
            machine: None,
        }],
    }
}

fn project() -> ProjectIdentity {
    ProjectIdentity {
        name: "app".into(),
        git_remote: Some("github.com/org/app".into()),
    }
}

fn offer(project: Option<&str>, refusal: Option<&str>) -> Answer {
    let offer = serde_json::from_value(serde_json::json!({
        "project": project,
        "refusal": refusal,
        "agent_sessions": 0,
        "agent_limit": 20,
        "started_lately": 0,
    }));
    Ok(Response::RunnerOffer {
        offer: Box::new(offer.expect("an offer")),
    })
}

fn created() -> Answer {
    Ok(Response::Created {
        session: Box::new(CreatedSession {
            session_id: "new".into(),
            name: "Worker 2".into(),
            project: "app".into(),
            state: SessionState::Running,
            reply_to: Some("uds:/there.sock".into()),
            machine: Some("what that Mac claims".into()),
            missing_there: Some("the same".into()),
            chosen_because: Some("the same".into()),
        }),
    })
}

/// Start on a Mac that gives `answers`. Returns what it was asked, too.
async fn started(answers: Vec<Answer>) -> (Response, Vec<Request>) {
    let asked = RefCell::new(Vec::new());
    let answers = RefCell::new(answers.into_iter());
    let ask = |op| {
        asked.borrow_mut().push(op);
        ready(answers.borrow_mut().next().expect("asked too often"))
    };
    let answer = match offered("Desk", project(), &ask).await {
        Ok(project) => create("Desk", project, "id-of-new", request(), ask).await.0,
        Err(refusal) => refusal,
    };
    drop(answers);
    (answer, asked.into_inner())
}

fn code_and_text(answer: Response) -> (ErrorCode, String) {
    match answer {
        Response::Error { code, message } => (code, message),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_mac_is_asked_first_and_then_starts_the_session() {
    let (answer, asked) = started(vec![offer(Some("id-there"), None), created()]).await;
    let Response::Created { session } = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(session.session_id, "new");
    assert_eq!(session.machine.as_deref(), Some("Desk"));
    assert_eq!((session.reply_to, session.missing_there), (None, None));
    assert_eq!(session.chosen_because, None);

    let [Request::RunnerOffer { project: wanted }, Request::SessionsCreate(sent)] = &asked[..]
    else {
        panic!("{asked:?}");
    };
    assert_eq!(wanted, &project());
    assert_eq!(sent.project, "id-there", "as it is called there");
    assert_eq!(sent.session_id.as_deref(), Some("id-of-new"));
    let here_only = (
        &sent.machine,
        &sent.caller_session_id,
        &sent.caller_reply_to,
    );
    assert_eq!(here_only, (&None, &None, &None));
    assert_eq!(
        (&sent.chain, &sent.group),
        (&request().chain, &request().group)
    );
}

#[tokio::test]
async fn a_mac_that_would_not_gets_no_create() {
    let refused = |code| {
        Ok(Response::Error {
            code,
            message: "no".into(),
        })
    };
    for (answer, code, says) in [
        (
            offer(None, Some("doesn't have this project")),
            ErrorCode::ProjectNotRegistered,
            "Desk doesn't have this project (\u{201c}app\u{201d})",
        ),
        (
            offer(Some("p"), Some("has no agent set up")),
            ErrorCode::MachineRefused,
            "Desk has no agent set up",
        ),
        (
            refused(ErrorCode::BadRequest),
            ErrorCode::MachineRefused,
            "older Allele",
        ),
        (
            refused(ErrorCode::PermissionDenied),
            ErrorCode::PermissionDenied,
            "Desk: no",
        ),
        (
            Err(CallError::Unreachable),
            ErrorCode::MachineUnreachable,
            "isn't connected",
        ),
        (
            Err(CallError::TimedOut),
            ErrorCode::MachineUnreachable,
            "didn't answer",
        ),
        (
            Err(CallError::Busy),
            ErrorCode::CapacityExceeded,
            "still answering",
        ),
        (created(), ErrorCode::Internal, "another question"),
    ] {
        let (answer, asked) = started(vec![answer]).await;
        let (got, text) = code_and_text(answer);
        assert_eq!(got, code, "{text}");
        assert!(text.contains(says), "{text}");
        assert!(text.ends_with("Nothing was started"), "{text}");
        assert_eq!(asked.len(), 1);
    }
}

/// [`started`] panics when the Mac is asked a third time.
#[tokio::test]
async fn a_create_without_an_answer_may_have_started_and_is_not_sent_again() {
    let unclear = |message: &str| {
        Ok(Response::Error {
            code: ErrorCode::Internal,
            message: message.into(),
        })
    };
    for lost in [
        Err(CallError::Dropped),
        Err(CallError::TimedOut),
        // Its Allele quit, or its window went, in the middle of the create.
        unclear("Allele did not answer in time"),
        unclear("main window is gone"),
        offer(None, None),
    ] {
        let (answer, asked) = started(vec![offer(Some("p"), None), lost]).await;
        let (code, text) = code_and_text(answer);
        assert_eq!(code, ErrorCode::MachineUnreachable);
        for says in [
            "may have started",
            "\u{201c}Worker\u{201d}",
            "don't create it again",
            "id-of-new",
            "once Desk is connected",
        ] {
            assert!(text.contains(says), "{text}");
        }
        assert_eq!(asked.len(), 2);
    }
    let answers = vec![offer(Some("p"), None), Err(CallError::Unreachable)];
    let (_, text) = code_and_text(started(answers).await.0);
    assert!(text.contains("Nothing was sent"), "{text}");
}

fn peer(name: &str) -> TrustedPeer {
    TrustedPeer::newly_paired(LocalIdentity::ephemeral().id(), name)
}

#[test]
fn a_mac_is_named_by_its_name_or_its_id() {
    let peers = [peer("Desk"), peer("Studio"), peer("studio ")];
    let named = |wanted: &str| named(wanted, Some("Lap"), &peers);
    let id = |found: Result<Option<TrustedPeer>, String>| found.unwrap().map(|p| p.id);
    assert_eq!(id(named("desk")), Some(peers[0].id));
    assert_eq!(id(named("LAP")), None, "this Mac");
    assert_eq!(id(named(&peers[2].id.to_string())), Some(peers[2].id));

    let several = named("Studio").unwrap_err();
    for peer in &peers[1..] {
        assert!(several.contains(&peer.id.to_string()), "{several}");
    }
    let unknown = named("Dsk").unwrap_err();
    assert!(unknown.contains("Desk, Studio"), "{unknown}");
    // A paired Mac with this one's name is never taken for it, nor the reverse.
    assert!(super::named("Desk", Some("desk"), &peers).is_err());
}

#[test]
fn the_warning_names_what_is_only_here() {
    let work = |commits, files: &[&str]| {
        let files = files.iter().map(|f| f.to_string()).collect();
        missing_there("Desk", Some(NotPushed { commits, files }))
    };
    assert_eq!(work(0, &[]), None);
    let text = work(2, &["a.rs"]).unwrap();
    assert!(text.contains("2 commits that aren't pushed, and uncommitted changes in a.rs"));
    let text = work(1, &["a", "b", "c", "d", "e", "f", "g"]).unwrap();
    assert!(text.contains("1 commit that isn't pushed"), "{text}");
    assert!(text.ends_with("a, b, c, d, e and 2 more"), "{text}");
    let unknown = missing_there("Desk", None).unwrap();
    assert!(unknown.contains("couldn't check"), "{unknown}");
}

fn pair(cx: &mut gpui::TestAppContext, name: &str) -> (RemoteService, PeerId) {
    let remote = RemoteService::offline(&Default::default());
    let peer = peer(name);
    remote.registry().add_paired(peer.clone()).unwrap();
    cx.update(|cx| cx.set_global(AppServices::with_remote(remote.clone())));
    (remote, peer.id)
}

#[gpui::test]
fn an_order_says_who_asks_and_what_the_project_is(cx: &mut gpui::TestAppContext) {
    pair(cx, "Desk");
    let mut app = Project::new("app".into(), "/src/app".into());
    app.git_remote = Some("https://me:secret@github.com/Org/app.git".into());
    let mut lead = crate::session::Session::suspended_from_persisted(
        "lead".into(),
        "Lead".into(),
        std::time::SystemTime::now(),
        std::time::SystemTime::now(),
        Duration::ZERO,
        None,
        Default::default(),
    );
    lead.clone_path = Some("/clones/lead".into());
    lead.origin = crate::session::SessionOrigin::Dispatched {
        by_session_id: "boss".into(),
        by_label: "Boss".into(),
        depth: 1,
        chain: vec![Ancestor {
            session_id: "boss".into(),
            name: "Boss".into(),
            machine: None,
        }],
    };
    app.sessions.push(lead);
    let _fx = crate::app_state::fixture::Fixture::with_projects(vec![app], cx);

    let order = |request: &CreateRequest, cx: &mut gpui::TestAppContext| {
        let wanted = request.machine.clone().unwrap();
        cx.update(|cx| order(request, &wanted, cx))
            .unwrap()
            .unwrap()
            .1
    };
    let by_lead = order(&request(), cx);
    assert_eq!(by_lead.peer.machine_name, "Desk");
    assert_eq!(by_lead.job.project, project(), "and no secret");
    assert_eq!(by_lead.job.folder, Some("/clones/lead".into()));
    let names = |order: &Order| -> Vec<String> {
        order
            .job
            .request
            .chain
            .iter()
            .map(|a| a.name.clone())
            .collect()
    };
    assert_eq!(names(&by_lead), ["Boss", "Lead"]);

    let mut unknown = request();
    unknown.caller_session_id = None;
    let by_shell = order(&unknown, cx);
    assert_eq!(by_shell.job.folder, Some("/src/app".into()));
    assert_eq!(names(&by_shell), ["an agent"], "a claimed chain is dropped");

    unknown.project = "only-there".into();
    let elsewhere = order(&unknown, cx);
    assert_eq!(elsewhere.job.project.name, "only-there");
    assert_eq!(elsewhere.job.folder, None);
}

/// Through the drain's own door: who may name a Mac, and what is kept.
#[gpui::test]
fn only_a_request_from_here_names_another_mac(cx: &mut gpui::TestAppContext) {
    use crate::dispatch::protocol::AskedBy;
    use crate::dispatch::server::Origin;
    pair(cx, "Desk");
    let (reply, answer) = std::sync::mpsc::channel();
    let mut app = cx.to_async();
    let create = Request::SessionsCreate(request());
    let list = Request::MachinesList {
        project: "app".into(),
        caller_session_id: None,
    };
    for by in [Some(AskedBy::Agent), None] {
        for request in [&create, &list] {
            let there = Origin::PairedMac(by);
            assert!(!route::forward(request, there, &reply, &mut app));
        }
    }
    let mut stays = request();
    stays.machine = None;
    let stays = Request::SessionsCreate(stays);
    assert!(!route::forward(&stays, Origin::ThisMac, &reply, &mut app));

    let mut wrong = request();
    wrong.machine = Some("Dsk".into());
    let wrong = Request::SessionsCreate(wrong);
    assert!(route::forward(&wrong, Origin::ThisMac, &reply, &mut app));
    let (code, _) = code_and_text(answer.try_recv().unwrap());
    assert_eq!(code, ErrorCode::BadRequest);

    assert!(route::forward(&create, Origin::ThisMac, &reply, &mut app));
    let (code, text) = code_and_text(soon(cx, || answer.try_recv().ok()));
    assert_eq!(code, ErrorCode::MachineUnreachable, "{text}");

    assert!(route::forward(&list, Origin::ThisMac, &reply, &mut app));
    let Response::Machines { machines } = soon(cx, || answer.try_recv().ok()) else {
        panic!("no list");
    };
    assert_eq!(machines.len(), 2);
    assert!(machines[0].this_mac && machines[0].offer.is_some());
    assert_eq!(machines[1].name, "Desk");
    let refusal = machines[1].refusal.as_deref().unwrap();
    assert_eq!(refusal, "Desk isn't connected right now");
}

/// The whole start: what the answer warns of, and what is written down.
#[gpui::test]
fn a_started_session_is_kept_with_its_mac(cx: &mut gpui::TestAppContext) {
    use crate::runner::placed::Placed;
    let remote = RemoteService::offline(&Default::default());
    let why = "Allele chose Desk";
    let dir = tempfile::tempdir().expect("a folder");
    let file = dir.path().join("placed.json");
    let mut services = AppServices::with_remote(remote);
    services.placed = std::sync::Arc::new(Placed::load(Some(file.clone())));
    cx.update(|cx| cx.set_global(services));
    let desk = peer("Desk");
    let id = desk.id;
    let order = Order {
        peer: desk,
        job: Job {
            project: project(),
            folder: Some(dir.path().join("not a repository")),
            request: request(),
        },
        why: Some(why.into()),
    };
    let (reply, answer) = std::sync::mpsc::channel();
    cx.update(|cx| {
        cx.spawn(async move |cx| {
            let answers = RefCell::new(vec![created(), offer(Some("p"), None)]);
            let ask = |_| ready(answers.borrow_mut().pop().expect("asked too often"));
            let _ = reply.send(carry_out(order, ask, cx).await);
        })
        .detach();
    });
    let Response::Created { session } = soon(cx, || answer.try_recv().ok()) else {
        panic!("not started");
    };
    assert!(session.missing_there.unwrap().contains("couldn't check"));
    assert_eq!(session.chosen_because.as_deref(), Some(why));
    let rows = soon(cx, || {
        Some(Placed::load(Some(file.clone())).rows()).filter(|r| !r.is_empty())
    });
    assert_eq!(rows.len(), 1);
    assert_eq!((&*rows[0].session_id, &*rows[0].machine), ("new", "Desk"));
    assert_eq!(rows[0].peer, id.to_string());
    let kept = Placed::load(Some(file)).why("new");
    assert_eq!(kept.as_deref(), Some(why), "for the sidebar");
}

/// Every answer but a clear "not started" leaves a trace, and it is there
/// before that Mac is asked.
#[gpui::test]
fn what_may_have_started_is_known_after_a_restart(cx: &mut gpui::TestAppContext) {
    use crate::runner::placed::Placed;
    let failed = |code| {
        Err::<Response, _>(()).or(Ok(Response::Error {
            code,
            message: "why".into(),
        }))
    };
    for (answer, kept, says) in [
        (
            failed(ErrorCode::PromptDeliveryUnconfirmed),
            true,
            "was started there",
        ),
        (failed(ErrorCode::AgentExited), true, "was started there"),
        (failed(ErrorCode::Internal), true, "may have started"),
        (Err(CallError::Dropped), true, "may have started"),
        (failed(ErrorCode::CloneFailed), false, ""),
        (Err(CallError::Unreachable), false, ""),
    ] {
        let (remote, _) = pair(cx, "Desk");
        let dir = tempfile::tempdir().expect("a folder");
        let file = dir.path().join("placed.json");
        let mut services = AppServices::with_remote(remote.clone());
        services.placed = std::sync::Arc::new(Placed::load(Some(file.clone())));
        cx.update(|cx| cx.set_global(services));
        let order = Order {
            peer: remote.paired().remove(0),
            job: Job {
                project: project(),
                folder: None,
                request: request(),
            },
            why: Some("Allele chose Desk".into()),
        };
        let (reply, told) = std::sync::mpsc::channel();
        let written = file.clone();
        cx.update(|cx| {
            cx.spawn(async move |cx| {
                let answers = RefCell::new(vec![answer, offer(Some("p"), None)]);
                let id = RefCell::new(String::new());
                let ask = |op| {
                    if let Request::SessionsCreate(create) = op {
                        let new = create.session_id.expect("an id");
                        let rows = Placed::load(Some(written.clone())).rows();
                        assert!(rows.iter().any(|r| r.session_id == new && r.unsure));
                        *id.borrow_mut() = new;
                    }
                    ready(answers.borrow_mut().pop().expect("asked too often"))
                };
                let answer = carry_out(order, ask, cx).await;
                let _ = reply.send((answer, id.into_inner()));
            })
            .detach();
        });
        let (_, id) = soon(cx, || told.try_recv().ok());
        cx.run_until_parked();

        let mut services = AppServices::with_remote(remote);
        services.placed = std::sync::Arc::new(Placed::load(Some(file)));
        cx.update(|cx| cx.set_global(services));
        let (listed, unlisted) = cx.update(|cx| route::sessions(cx));
        assert!(listed.is_empty());
        let found = unlisted.iter().find(|s| s.session_id == id);
        assert_eq!(found.is_some(), kept, "{says}");
        if let Some(session) = found {
            let why = cx.update(|cx| crate::app_services::get(cx).placed.why(&id));
            assert_eq!(why.as_deref(), Some("Allele chose Desk"));
            let (code, text) = code_and_text(crate::dispatch::ext::unlisted(session));
            assert_eq!(code, ErrorCode::MachineUnreachable);
            assert!(text.contains(says), "{text}");
        }
    }
}

/// It handed its work over while the other Mac was asked whether it had room
/// (DEV-2171).
#[gpui::test]
fn a_caller_that_hands_over_meanwhile_starts_nothing_there(cx: &mut gpui::TestAppContext) {
    use crate::session::Successor;
    let now = std::time::SystemTime::now();
    let mut old = crate::session::Session::suspended_from_persisted(
        "lead".into(),
        "Lead".into(),
        now,
        now,
        Duration::ZERO,
        None,
        Default::default(),
    );
    old.handover.to = Some(Successor {
        session_id: "next".into(),
        name: "Next".into(),
    });
    let mut web = crate::project::Project::new("web".into(), "/nowhere/web".into());
    web.sessions.push(old);
    let _fx = crate::app_state::fixture::Fixture::with_projects(vec![web], cx);
    let order = Order {
        peer: peer("Desk"),
        job: Job {
            project: project(),
            folder: None,
            request: CreateRequest {
                caller_session_id: Some("lead".into()),
                ..request()
            },
        },
        why: None,
    };
    let (reply, answer) = std::sync::mpsc::channel();
    cx.update(|cx| {
        cx.spawn(async move |cx| {
            let ask = |op| {
                assert!(!matches!(op, Request::SessionsCreate(_)), "it was sent");
                ready(offer(Some("p"), None))
            };
            let _ = reply.send(carry_out(order, ask, cx).await);
        })
        .detach();
    });
    let (code, _) = code_and_text(soon(cx, || answer.try_recv().ok()));
    assert_eq!(code, ErrorCode::AlreadyHandedOver);
}

/// Or the agent hears "didn't answer in time" while the session starts.
#[test]
fn the_socket_waits_longer_than_a_start_elsewhere_can_take() {
    let create = Request::SessionsCreate(request());
    let there = crate::remote::service::call_deadline(&create);
    let named = crate::runner::ANSWER_LIMIT + there + GIT_LIMIT;
    let chosen = crate::runner::ANSWER_LIMIT + auto::CHECKS_LIMIT + named;
    assert!(chosen < crate::dispatch::server::REPLY_TIMEOUT);
}

/// Its Mac is connected and lists it, or doesn't.
#[gpui::test]
fn an_unclear_start_is_settled_by_its_macs_list(cx: &mut gpui::TestAppContext) {
    use crate::runner::placed::Row;
    use crate::status_feed::model::{SessionEntry, StatusSnapshot};
    let (remote, desk) = pair(cx, "Desk");
    let placed = cx.update(|cx| crate::app_services::get(cx).placed.clone());
    placed.keep(Row {
        session_id: "new".into(),
        name: "Worker".into(),
        peer: desk.to_string(),
        machine: "Desk".into(),
        unsure: true,
        ..Row::default()
    });
    let list = |seq, sessions| StatusSnapshot { seq, sessions };
    remote.hosts().snapshot(desk, list(1, Vec::new()));
    let (listed, unlisted) = cx.update(|cx| route::sessions(cx));
    assert!(listed.is_empty(), "nobody knows that it runs");
    let (code, text) = code_and_text(crate::dispatch::ext::unlisted(&unlisted[0]));
    assert_eq!(code, ErrorCode::SessionNotListed);
    assert!(text.contains("no clear answer"), "{text}");
    assert!(text.contains("still be starting"), "{text}");
    let mut later = unlisted[0].clone();
    for (age, says) in [
        (599, "still be starting"),
        (600, "most likely didn't start"),
    ] {
        let row = placed.rows().remove(0);
        later.state_age_secs = row
            .entry(std::time::UNIX_EPOCH + Duration::from_secs(row.at + age))
            .state_age_secs;
        let (_, text) = code_and_text(crate::dispatch::ext::unlisted(&later));
        assert!(text.contains(says), "{age}: {text}");
    }

    let there = serde_json::from_value::<SessionEntry>(serde_json::json!({
        "id": "new", "label": "Worker", "project_id": "p", "project_name": "app", "status": "running",
        "last_activity_ms": 1, "dispatched": true,
    }));
    remote
        .hosts()
        .snapshot(desk, list(2, vec![there.expect("an entry")]));
    let (listed, unlisted) = cx.update(|cx| route::sessions(cx));
    assert_eq!((listed.len(), unlisted.len()), (1, 0));
    assert!(!placed.rows()[0].unsure);
}

/// The remote service answers from its own threads.
fn soon<T>(cx: &mut gpui::TestAppContext, look: impl Fn() -> Option<T>) -> T {
    cx.executor().allow_parking();
    let found = (0..2_000).find_map(|_| {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(20));
        std::thread::sleep(Duration::from_millis(5));
        look()
    });
    found.expect("in time")
}

/// After a restart, or before its Mac's list has it.
#[gpui::test]
fn a_placed_session_is_never_unknown(cx: &mut gpui::TestAppContext) {
    use crate::status_feed::model::StatusSnapshot;
    let (remote, desk) = pair(cx, "Desk");
    let Ok(Response::Created { mut session }) = created() else {
        unreachable!()
    };
    session.machine = Some("Desk".into());
    let placed = cx.update(|cx| crate::app_services::get(cx).placed.clone());
    placed.note(desk, &session);
    let seen = |cx: &mut gpui::TestAppContext| cx.update(|cx| route::sessions(cx));

    let (listed, unlisted) = seen(cx);
    assert!(listed.is_empty());
    assert!(unlisted[0].unreachable, "its Mac hasn't connected yet");
    let (code, text) = code_and_text(crate::dispatch::ext::unlisted(&unlisted[0]));
    assert_eq!(code, ErrorCode::MachineUnreachable);
    assert!(text.contains("was started there"), "{text}");

    let empty = || StatusSnapshot {
        seq: 1,
        sessions: Vec::new(),
    };
    remote.hosts().snapshot(desk, empty());
    let (listed, unlisted) = seen(cx);
    assert_eq!((listed.len(), unlisted.len()), (1, 0), "a moment behind");
    assert_eq!(listed[0].state, allele_contract::State::Running);

    placed.age_for_test(Duration::from_secs(120));
    let (listed, unlisted) = seen(cx);
    assert_eq!((listed.len(), unlisted.len()), (0, 1));
    let (code, _) = code_and_text(crate::dispatch::ext::unlisted(&unlisted[0]));
    assert_eq!(code, ErrorCode::SessionNotListed);
}
