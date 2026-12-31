//! The control stream end to end over the in-memory network: a host running
//! the real gate, listener and control stream, and a client speaking frames.
//! The dispatch handler is scripted — what it is handed is the assertion.
//!
//! The DEV-1161 acceptance criteria, and where each is checked:
//!
//! | criterion | test |
//! | -- | -- |
//! | a `view` peer gets a correct `sessions_list` | `a_view_peer_lists_sessions` |
//! | a `view` peer's create is a permission error | `a_view_peers_create_is_refused_with_a_typed_error` |
//! | a `control` peer's create reaches the host | `a_control_peers_create_reaches_the_dispatch_handler` |
//! | remote creates count against the admission cap | `the_control_queue_hands_requests_to_the_socket_drain_unchanged` |
//! | a request never raises the window | `tests/architecture.rs` — `window_raising_stays_out_of_request_paths` |
//! | one log line per request, naming the peer | `each_request_logs_one_line_naming_the_peer` |
//! | a `protocol: 2` hello is refused readably | `a_protocol_2_hello_is_refused_with_a_readable_message` |

#![cfg(test)]

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;

use super::control::{ControlContext, ControlQueue, HostName, RemoteDispatch};
use super::listener::{self, Gate};
use super::pairing::{HostPairing, PairingCode, PairingSecret};
use super::peers::{PeerPermissions, TrustedPeer};
use super::registry::PeerRegistry;
use super::testing::{MemNet, MemTransport};
use super::transport::{PeerConnection, PeerStream, PeerTransport};
use super::wire::{
    read_frame_within, write_frame, Frame, StreamRefusal, MAX_PEER_FRAME, PAIRING_VERSION,
};
use crate::dispatch::protocol::{
    AskedBy, CreateRequest, CreatedSession, ErrorCode, Request, Response, SessionState,
    SessionSummary,
};
use crate::repositories::fakes::InMemoryPeersRepository;
use crate::session::Orchestration;

/// Answers from a script and remembers every request it was handed.
#[derive(Default)]
struct Script {
    calls: Mutex<Vec<Request>>,
    /// Who each of them was said to be from.
    by: Mutex<Vec<Option<AskedBy>>>,
}

impl Script {
    fn calls(&self) -> Vec<Request> {
        self.calls.lock().unwrap().clone()
    }
}

fn summary(id: &str) -> SessionSummary {
    SessionSummary {
        session_id: id.into(),
        name: "Fix the thing".into(),
        project: "allele".into(),
        state: SessionState::Running,
        state_age_secs: 3,
        dispatched: true,
        depth: 1,
        reply_to: None,
        group: None,
    }
}

#[async_trait]
impl RemoteDispatch for Script {
    async fn call(&self, op: Request, by: Option<AskedBy>) -> Response {
        self.calls.lock().unwrap().push(op.clone());
        self.by.lock().unwrap().push(by);
        match op {
            Request::SessionsList => Response::Sessions {
                sessions: vec![summary("s-1"), summary("s-2")],
            },
            Request::SessionsCreate(req) => Response::Created {
                session: Box::new(CreatedSession {
                    session_id: "s-new".into(),
                    name: req.name,
                    project: req.project,
                    state: SessionState::Idle,
                    reply_to: None,
                    machine: None,
                    missing_there: None,
                    chosen_because: None,
                }),
            },
            _ => Response::Projects { projects: vec![] },
        }
    }
}

struct Host {
    t: Arc<MemTransport>,
    registry: PeerRegistry,
    pairing: Arc<HostPairing>,
    script: Arc<Script>,
}

impl Host {
    fn start(net: &Arc<MemNet>) -> Self {
        let script = Arc::new(Script::default());
        Self::start_with(net, script.clone(), script)
    }

    fn start_with(
        net: &Arc<MemNet>,
        dispatch: Arc<dyn RemoteDispatch>,
        script: Arc<Script>,
    ) -> Self {
        let t = net.endpoint();
        let registry = PeerRegistry::load(Arc::new(InMemoryPeersRepository::default()));
        let pairing = Arc::new(HostPairing::default());
        let control = ControlContext {
            project_adds: crate::project_adds::ProjectAdds::unavailable(),
            ready_checks: crate::ready::ReadyChecks::unavailable(),
            dispatch,
            host_name: HostName::new(Some("Studio".into()), || None),
            status_feed: crate::status_feed::StatusFeed::new(),
            screens: Arc::new(super::screen::NoScreens),
            conversations: Arc::new(crate::remote::conversation::NoConversations),
            viewers: Default::default(),
        };
        let gate = Gate::new(
            registry.clone(),
            Arc::clone(&pairing),
            Arc::new(AtomicBool::new(true)),
            control,
        );
        tokio::spawn(listener::run(t.clone() as Arc<dyn PeerTransport>, gate));
        Self {
            t,
            registry,
            pairing,
            script,
        }
    }

    /// A peer this host trusts, with `permissions`, connected.
    async fn peer(
        &self,
        net: &Arc<MemNet>,
        permissions: PeerPermissions,
    ) -> (Arc<MemTransport>, Arc<dyn PeerConnection>) {
        let laptop = net.endpoint();
        let mut peer = TrustedPeer::newly_paired(laptop.local_id(), "Laptop");
        peer.permissions = permissions;
        self.registry.add_paired(peer).unwrap();
        self.registry
            .set_control(laptop.local_id(), permissions.control)
            .unwrap();
        let conn = laptop.dial_mem(self.t.local_id()).await;
        (laptop, conn)
    }
}

const VIEW: PeerPermissions = PeerPermissions::NEW_PEER;
const CONTROL: PeerPermissions = PeerPermissions {
    view: true,
    control: true,
    add_projects: false,
    agents: false,
};

async fn read(stream: &mut PeerStream) -> Frame {
    timeout(
        Duration::from_secs(5),
        read_frame_within(&mut stream.recv, MAX_PEER_FRAME),
    )
    .await
    .expect("a frame in time")
    .expect("a readable frame")
}

/// Open a control stream and say hello with `protocol`; return the stream
/// and the host's first reply.
async fn hello(conn: &Arc<dyn PeerConnection>, protocol: u32) -> (PeerStream, Frame) {
    let mut stream = conn.open_stream().await.unwrap();
    let hello = Frame::Hello {
        protocol,
        machine_name: "Laptop".into(),
        permissions: None,
    };
    write_frame(&mut stream.send, &hello).await.unwrap();
    let reply = read(&mut stream).await;
    (stream, reply)
}

/// The next frame that is not the host saying what the peer may do now.
async fn read_answer(stream: &mut PeerStream) -> Frame {
    loop {
        match read(stream).await {
            Frame::Hello { .. } => {}
            other => return other,
        }
    }
}

/// As an older Allele asks: without saying who does.
async fn call(stream: &mut PeerStream, id: u64, op: Request) -> Response {
    call_by(stream, id, None, op).await
}

async fn call_by(stream: &mut PeerStream, id: u64, by: Option<AskedBy>, op: Request) -> Response {
    write_frame(&mut stream.send, &Frame::Request { id, by, op })
        .await
        .unwrap();
    match read_answer(stream).await {
        Frame::Response { id: got, result } => {
            assert_eq!(got, id, "the answer names its request");
            result
        }
        other => panic!("expected a response, got {other:?}"),
    }
}

fn create(caller: Option<&str>) -> Request {
    Request::SessionsCreate(CreateRequest {
        project: "allele".into(),
        name: "From the laptop".into(),
        prompt: "read the brief".into(),
        orchestration: Orchestration::Nothing,
        caller_session_id: caller.map(str::to_string),
        caller_reply_to: caller.map(|_| "uds:/tmp/cc-socks/1.sock".to_string()),
        group: None,
        machine: None,
        chain: Vec::new(),
        session_id: None,
    })
}

fn is_denied(r: &Response) -> bool {
    matches!(
        r,
        Response::Error {
            code: ErrorCode::PermissionDenied,
            ..
        }
    )
}

#[tokio::test]
async fn the_host_hello_carries_its_name_and_the_peers_live_permissions() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn) = host.peer(&net, VIEW).await;
    let (_stream, reply) = hello(&conn, 1).await;
    assert_eq!(
        reply,
        Frame::Hello {
            protocol: 1,
            machine_name: "Studio".into(),
            permissions: Some(VIEW),
        }
    );
}

/// AC: a `view` peer gets a correct `sessions_list` response.
#[tokio::test]
async fn a_view_peer_lists_sessions() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn) = host.peer(&net, VIEW).await;
    let (mut stream, _) = hello(&conn, 1).await;
    let result = call(&mut stream, 1, Request::SessionsList).await;
    assert_eq!(
        result,
        Response::Sessions {
            sessions: vec![summary("s-1"), summary("s-2")]
        }
    );
    assert_eq!(host.script.calls(), vec![Request::SessionsList]);
}

/// AC: a `view` peer's `sessions_create` returns a permission error — and the
/// handler is never asked.
#[tokio::test]
async fn a_view_peers_create_is_refused_with_a_typed_error() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn) = host.peer(&net, VIEW).await;
    let (mut stream, _) = hello(&conn, 1).await;
    for (id, op) in [
        (1, create(None)),
        (
            2,
            Request::SessionsInterrupt {
                session_id: "s-1".into(),
            },
        ),
        (
            3,
            Request::SessionsDiscard {
                session_id: "s-1".into(),
            },
        ),
    ] {
        let result = call(&mut stream, id, op).await;
        assert!(is_denied(&result), "{result:?}");
    }
    assert!(
        host.script.calls().is_empty(),
        "nothing reached the handler"
    );
    // The stream is still usable: a refusal is an answer, not a hang-up.
    let result = call(&mut stream, 4, Request::SessionsList).await;
    assert!(matches!(result, Response::Sessions { .. }));
}

/// A peer with `control` but not `view` cannot read.
#[tokio::test]
async fn a_control_only_peer_cannot_list() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn) = host
        .peer(
            &net,
            PeerPermissions {
                view: false,
                control: true,
                add_projects: false,
                agents: false,
            },
        )
        .await;
    let (mut stream, _) = hello(&conn, 1).await;
    assert!(is_denied(
        &call(&mut stream, 1, Request::SessionsList).await
    ));
}

/// AC: a `control` peer's `sessions_create` creates a session on the host —
/// it reaches the same handler `control.sock` uses, without the caller
/// claims that only name things on the host.
#[tokio::test]
async fn a_control_peers_create_reaches_the_dispatch_handler() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn) = host.peer(&net, CONTROL).await;
    let (mut stream, _) = hello(&conn, 1).await;
    let result = call(&mut stream, 9, create(Some("a-host-session"))).await;
    assert!(
        matches!(&result, Response::Created { session } if session.session_id == "s-new"),
        "{result:?}"
    );
    assert_eq!(host.script.calls(), vec![create(None)]);
}

/// DEV-1194: `control` lets in the person at the other Mac. Their agents need
/// a switch of their own, and an Allele that doesn't say who asks keeps what
/// it had.
#[tokio::test]
async fn an_agents_request_needs_its_own_switch() {
    let agents_too = PeerPermissions {
        agents: true,
        ..CONTROL
    };
    let session_id = || "s-1".to_string();
    let changes = || {
        [
            create(None),
            Request::RunnerOffer {
                project: crate::sync::meta::ProjectIdentity {
                    name: "p".into(),
                    git_remote: None,
                },
            },
            Request::SessionsInterrupt {
                session_id: session_id(),
            },
            Request::SessionsDiscard {
                session_id: session_id(),
            },
            Request::SessionsPrompt {
                session_id: session_id(),
                prompt: "p".into(),
            },
        ]
    };
    for (grant, by, let_in) in [
        (CONTROL, None, true),
        (CONTROL, Some(AskedBy::Person), true),
        (CONTROL, Some(AskedBy::Agent), false),
        (agents_too, Some(AskedBy::Agent), true),
    ] {
        let net = MemNet::new();
        let host = Host::start(&net);
        let (_laptop, conn) = host.peer(&net, grant).await;
        let (mut stream, _) = hello(&conn, 1).await;
        for (id, op) in changes().into_iter().enumerate() {
            let result = call_by(&mut stream, id as u64, by, op).await;
            assert_eq!(!is_denied(&result), let_in, "{by:?}: {result:?}");
        }
        let heard = if let_in { vec![by; 5] } else { vec![] };
        assert_eq!(*host.script.by.lock().unwrap(), heard);
        // Reading needs `view`, whoever asks.
        let list = call_by(&mut stream, 9, by, Request::SessionsList).await;
        assert!(matches!(list, Response::Sessions { .. }), "{list:?}");
    }
}

/// DEV-2205, from the other Mac's frame to the session here: with every grant
/// on, an agent there still can't suspend, resume, interrupt or discard what a
/// person started. The person there can, over the same stream.
#[gpui::test]
fn a_paired_macs_agent_leaves_a_persons_session_alone(cx: &mut gpui::TestAppContext) {
    use crate::session::{Session, SessionStatus};
    use std::time::SystemTime;

    let now = SystemTime::now();
    let mut session = Session::suspended_from_persisted(
        "by-hand".into(),
        "By hand".into(),
        now,
        now,
        Duration::ZERO,
        None,
        Orchestration::Nothing,
    );
    session.status = SessionStatus::Running;
    let mut project = crate::project::Project::new("alpha".into(), "/nowhere/alpha".into());
    project.sessions.push(session);
    let fx = crate::app_state::fixture::Fixture::with_projects(vec![project], cx);

    let (tx, rx) = std::sync::mpsc::channel();
    let (_screens, screens_rx) = std::sync::mpsc::channel();
    let (_conversations, conversations_rx) = std::sync::mpsc::channel();
    cx.update(|cx| {
        crate::dispatch::spawn_control_loop(rx, screens_rx, conversations_rx, cx);
    });

    // The other Mac, on a runtime of its own: it asks, and hands on the answer.
    let (asks, mut asked) = tokio::sync::mpsc::unbounded_channel::<(AskedBy, Request)>();
    let (answers, answered) = std::sync::mpsc::channel();
    let laptop = std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let net = MemNet::new();
            let queue = Arc::new(ControlQueue::new(tx));
            let host = Host::start_with(&net, queue, Arc::new(Script::default()));
            let everything = PeerPermissions {
                view: true,
                control: true,
                add_projects: true,
                agents: true,
            };
            let (_laptop, conn) = host.peer(&net, everything).await;
            let (mut stream, _) = hello(&conn, 1).await;
            let mut id = 0;
            while let Some((by, op)) = asked.recv().await {
                id += 1;
                let answer = call_by(&mut stream, id, Some(by), op).await;
                answers.send(answer).unwrap();
            }
        });
    });
    let ask = |by, op, cx: &mut gpui::TestAppContext| {
        asks.send((by, op)).unwrap();
        for _ in 0..500 {
            cx.executor().advance_clock(Duration::from_millis(20));
            cx.run_until_parked();
            if let Ok(answer) = answered.try_recv() {
                return answer;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no answer");
    };
    let status = |cx: &mut gpui::TestAppContext| {
        fx.update(cx, |state, _, _| {
            state.projects[0].sessions.first().map(|s| s.status)
        })
    };
    let session_id = || "by-hand".to_string();
    let suspend = || Request::SessionsSuspend {
        session_id: session_id(),
    };
    let resume = || Request::SessionsResume {
        session_id: session_id(),
    };
    let interrupt = || Request::SessionsInterrupt {
        session_id: session_id(),
    };
    let discard = || Request::SessionsDiscard {
        session_id: session_id(),
    };

    for (op, why) in [
        (suspend(), ErrorCode::PermissionDenied),
        (resume(), ErrorCode::PermissionDenied),
        (interrupt(), ErrorCode::NotDispatched),
        (discard(), ErrorCode::NotDispatched),
    ] {
        let answer = ask(AskedBy::Agent, op, cx);
        assert!(
            matches!(&answer, Response::Error { code, .. } if *code == why),
            "{answer:?}"
        );
        assert_eq!(status(cx), Some(SessionStatus::Running));
    }

    // It has no terminal here, so this gets as far as looking for one.
    let answer = ask(AskedBy::Person, interrupt(), cx);
    assert!(
        matches!(&answer, Response::Error { code: ErrorCode::Internal, message }
            if message.contains("no terminal")),
        "{answer:?}"
    );
    let answer = ask(AskedBy::Person, suspend(), cx);
    assert!(matches!(answer, Response::Suspended { .. }), "{answer:?}");
    assert_eq!(status(cx), Some(SessionStatus::Suspended));
    let answer = ask(AskedBy::Person, discard(), cx);
    assert!(matches!(answer, Response::Discarded { .. }), "{answer:?}");
    assert_eq!(status(cx), None);

    drop(asks);
    laptop.join().unwrap();
}

/// As on `control.sock` (§7.9), whatever the grant.
#[tokio::test]
async fn an_agent_never_adds_a_project() {
    use crate::project_adds::tests;
    let net = MemNet::new();
    let host = Host::start(&net);
    let everything = PeerPermissions {
        view: true,
        control: true,
        add_projects: true,
        agents: true,
    };
    let (_laptop, conn) = host.peer(&net, everything).await;
    let (mut stream, _) = hello(&conn, 1).await;
    let add = || Request::ProjectsAdd(tests::request(tests::URL));
    let result = call_by(&mut stream, 1, Some(AskedBy::Agent), add()).await;
    assert!(is_denied(&result), "{result:?}");
    let result = call_by(&mut stream, 2, Some(AskedBy::Person), add()).await;
    assert!(!is_denied(&result), "{result:?}");
}

/// Permissions are read per request: a grant changed mid-connection applies
/// to the very next request on the open stream.
#[tokio::test]
async fn a_permission_change_applies_to_the_next_request() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (laptop, conn) = host.peer(&net, VIEW).await;
    let (mut stream, _) = hello(&conn, 1).await;
    assert!(is_denied(&call(&mut stream, 1, create(None)).await));

    host.registry.set_control(laptop.local_id(), true).unwrap();
    assert!(matches!(
        call(&mut stream, 2, create(None)).await,
        Response::Created { .. }
    ));

    host.registry.set_control(laptop.local_id(), false).unwrap();
    assert!(is_denied(&call(&mut stream, 3, create(None)).await));
    assert_eq!(host.script.calls().len(), 1);
}

/// AC: a `protocol: 2` hello is refused with a readable error, and the
/// connection then closes.
#[tokio::test(start_paused = true)]
async fn a_protocol_2_hello_is_refused_with_a_readable_message() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn) = host.peer(&net, CONTROL).await;
    let (_stream, reply) = hello(&conn, 2).await;
    let Frame::Refused { code, message } = reply else {
        panic!("expected a refusal, got {reply:?}");
    };
    assert_eq!(code, StreamRefusal::UnsupportedProtocol);
    assert!(
        message.contains("protocol 1") && message.contains('2') && message.contains("Update"),
        "{message}"
    );
    // The host lets the client hang up first, then closes it itself.
    let reason = timeout(Duration::from_secs(10), conn.closed())
        .await
        .expect("the host closes the connection");
    assert_eq!(reason, message);
    assert!(host.script.calls().is_empty());
}

#[tokio::test]
async fn a_second_control_stream_on_one_connection_is_refused() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn) = host.peer(&net, VIEW).await;
    let (mut first, _) = hello(&conn, 1).await;
    let (_second, reply) = hello(&conn, 1).await;
    assert!(
        matches!(
            reply,
            Frame::Refused {
                code: StreamRefusal::AlreadyOpen,
                ..
            }
        ),
        "{reply:?}"
    );
    // The first is unaffected.
    assert!(matches!(
        call(&mut first, 1, Request::SessionsList).await,
        Response::Sessions { .. }
    ));
}

/// An op this host does not know — from a newer Allele — is answered, not
/// left hanging.
#[tokio::test]
async fn an_unknown_op_is_answered_with_bad_request() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn) = host.peer(&net, CONTROL).await;
    let (mut stream, _) = hello(&conn, 1).await;
    let body = br#"{"type":"request","id":5,"op":{"op":"sessions_teleport"}}"#;
    super::wire::write_body(&mut stream.send, body)
        .await
        .unwrap();
    match read(&mut stream).await {
        Frame::Response {
            id: 5,
            result:
                Response::Error {
                    code: ErrorCode::BadRequest,
                    ..
                },
        } => {}
        other => panic!("{other:?}"),
    }
}

/// Removing a peer ends its control stream with the connection.
#[tokio::test]
async fn removing_a_peer_ends_its_control_stream() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (laptop, conn) = host.peer(&net, CONTROL).await;
    let (_stream, _) = hello(&conn, 1).await;
    host.registry.remove(laptop.local_id()).unwrap();
    timeout(Duration::from_secs(2), conn.closed())
        .await
        .expect("closed");
    let id = laptop.local_id();
    timeout(Duration::from_secs(2), async {
        while host.registry.live_count(id) > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("released");
}

/// A trusted peer re-pairing (it lost its own list) still reaches the pairing
/// exchange — the listener routes `pair_hello` there, not to control.
#[tokio::test]
async fn a_pair_hello_from_a_trusted_peer_still_reaches_pairing() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (laptop, conn) = host.peer(&net, VIEW).await;
    let code = PairingCode {
        host: host.t.local_id(),
        secret: PairingSecret::generate().unwrap(),
    };
    host.pairing
        .open(code.clone(), "Studio".into(), tokio::time::Instant::now());
    let mut stream = conn.open_stream().await.unwrap();
    let hello = Frame::PairHello {
        v: PAIRING_VERSION,
        secret: code.secret.to_text(),
        machine_name: "Laptop".into(),
    };
    write_frame(&mut stream.send, &hello).await.unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            if let super::pairing::HostView::AwaitingApproval { request, .. } =
                host.pairing.view(tokio::time::Instant::now())
            {
                assert_eq!(request.client, laptop.local_id());
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the re-pairing reached the approval prompt");
}

/// AC: remote creates count against the host's dispatch admission cap.
///
/// The production dispatcher puts the request on the very channel
/// `control.sock` feeds; the foreground drain routes `sessions_create` from
/// it to `dispatch::create`, which applies `admission::admit`. So the cap a
/// remote create meets is the local one by construction. This pins the hand
/// off: the drain receives the request unchanged, and its answer (here, the
/// cap being full) comes back unchanged.
#[tokio::test]
async fn the_control_queue_hands_requests_to_the_socket_drain_unchanged() {
    use crate::dispatch::server::Origin;
    let full = || Response::Error {
        code: ErrorCode::CapacityExceeded,
        message: "full".into(),
    };
    // An older Allele doesn't say who asked. That is still not this Mac.
    for by in [Some(AskedBy::Person), Some(AskedBy::Agent), None] {
        let (tx, rx) = std::sync::mpsc::channel::<crate::dispatch::server::ControlRequest>();
        let drain = std::thread::spawn(move || {
            let req = rx.recv().unwrap();
            let _ = req.reply.send(full());
            (req.request, req.origin)
        });
        let answer = ControlQueue::new(tx).call(create(None), by).await;
        assert_eq!(answer, full());
        let received = drain.join().unwrap();
        assert_eq!(received, (create(None), Origin::PairedMac(by)));
    }
}

/// A dispatcher whose drain is gone answers rather than hangs.
#[tokio::test]
async fn the_control_queue_answers_when_the_app_is_gone() {
    let (tx, rx) = std::sync::mpsc::channel();
    drop(rx);
    let answer = ControlQueue::new(tx)
        .call(Request::SessionsList, None)
        .await;
    assert!(matches!(
        answer,
        Response::Error {
            code: ErrorCode::Internal,
            ..
        }
    ));
}

/// Many requests in flight on one stream all come back, each under its id.
#[tokio::test]
async fn concurrent_requests_are_answered_by_id() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn) = host.peer(&net, VIEW).await;
    let (mut stream, _) = hello(&conn, 1).await;
    for id in 0..20 {
        write_frame(
            &mut stream.send,
            &Frame::Request {
                id,
                by: None,
                op: Request::SessionsList,
            },
        )
        .await
        .unwrap();
    }
    let mut seen = Vec::new();
    for _ in 0..20 {
        match read(&mut stream).await {
            Frame::Response { id, .. } => seen.push(id),
            other => panic!("{other:?}"),
        }
    }
    seen.sort_unstable();
    assert_eq!(seen, (0..20).collect::<Vec<_>>());
}

/// A dispatcher that holds every call until released, so requests pile up in
/// flight; it records into the host's script once let through.
struct Gated {
    script: Arc<Script>,
    gate: tokio::sync::Semaphore,
}

#[async_trait]
impl RemoteDispatch for Gated {
    async fn call(&self, op: Request, by: Option<AskedBy>) -> Response {
        self.gate.acquire().await.unwrap().forget();
        self.script.call(op, by).await
    }
}

/// A request admitted but still queued for a slot is checked again when it
/// gets one: revoking `control` stops it, not just the requests after it.
#[tokio::test]
async fn revoking_control_stops_a_create_still_waiting_for_a_slot() {
    let running = super::control::MAX_IN_FLIGHT as u64;
    those_waiting_are_stopped(running, CONTROL, None, |registry, id| {
        registry.set_control(id, false).unwrap()
    })
    .await;
}

/// DEV-1194: so does turning off its agents, for what an agent asked.
#[tokio::test]
async fn turning_off_its_agents_stops_their_create_still_waiting_for_a_slot() {
    let agents_too = PeerPermissions {
        agents: true,
        ..CONTROL
    };
    let running = super::control::MAX_BY_AGENTS as u64;
    those_waiting_are_stopped(running, agents_too, Some(AskedBy::Agent), |registry, id| {
        registry.set_agents(id, false).unwrap()
    })
    .await;
}

async fn those_waiting_are_stopped(
    running: u64,
    grant: PeerPermissions,
    by: Option<AskedBy>,
    revoke: impl FnOnce(&PeerRegistry, crate::remote::PeerId),
) {
    let net = MemNet::new();
    let script = Arc::new(Script::default());
    let gated = Arc::new(Gated {
        script: script.clone(),
        gate: tokio::sync::Semaphore::new(0),
    });
    let host = Host::start_with(&net, gated.clone(), script.clone());
    let (laptop, conn) = host.peer(&net, grant).await;
    let (mut stream, _) = hello(&conn, 1).await;
    let max = super::control::MAX_IN_FLIGHT as u64;
    for id in 0..=max {
        write_frame(
            &mut stream.send,
            &Frame::Request {
                id,
                by,
                op: create(None),
            },
        )
        .await
        .unwrap();
    }
    // Give the host time to admit all of them: `running` in flight, the rest
    // waiting.
    tokio::time::sleep(Duration::from_millis(100)).await;
    revoke(&host.registry, laptop.local_id());
    gated.gate.add_permits(64);

    let mut denied = Vec::new();
    for _ in 0..=max {
        if let Frame::Response { id, result } = read_answer(&mut stream).await {
            if is_denied(&result) {
                denied.push(id);
            }
        }
    }
    denied.sort_unstable();
    let waiting: Vec<u64> = (running..=max).collect();
    assert_eq!(denied, waiting, "only those waiting are stopped");
    assert_eq!(script.calls().len(), running as usize);
}

/// A second stream with a protocol this host does not speak is refused as a
/// second stream; it does not tear down the working one.
#[tokio::test]
async fn a_bad_second_hello_leaves_the_first_control_stream_alone() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn) = host.peer(&net, VIEW).await;
    let (mut first, _) = hello(&conn, 1).await;
    let (_second, reply) = hello(&conn, 2).await;
    assert!(
        matches!(
            reply,
            Frame::Refused {
                code: StreamRefusal::AlreadyOpen,
                ..
            }
        ),
        "{reply:?}"
    );
    assert!(!conn.is_closed());
    assert!(matches!(
        call(&mut first, 1, Request::SessionsList).await,
        Response::Sessions { .. }
    ));
}

/// A stream that does not start with a hello is told so.
#[tokio::test]
async fn a_stream_without_a_hello_is_refused_readably() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn) = host.peer(&net, CONTROL).await;
    let mut stream = conn.open_stream().await.unwrap();
    write_frame(
        &mut stream.send,
        &Frame::Request {
            id: 1,
            by: None,
            op: Request::SessionsList,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        read(&mut stream).await,
        Frame::Refused {
            code: StreamRefusal::BadHello,
            ..
        }
    ));
    assert!(host.script.calls().is_empty());
}

/// Whoever asks for a session waits for every Mac's offer first.
#[test]
fn a_mac_that_gives_no_offer_is_not_waited_for_long() {
    let project = crate::sync::meta::ProjectIdentity {
        name: "p".into(),
        git_remote: None,
    };
    let limit = super::service::call_deadline(&Request::RunnerOffer { project });
    assert_eq!(limit, crate::runner::ANSWER_LIMIT);
}

/// A host whose creates and slow offers don't end, and one stream to it.
async fn stuck_host(net: &Arc<MemNet>, offers_too: bool) -> (Host, MemStream) {
    let script = Arc::new(Script::default());
    let gated = Arc::new(Stuck {
        script: script.clone(),
        offers_too,
    });
    let host = Host::start_with(net, gated, script);
    let grant = PeerPermissions {
        agents: true,
        ..CONTROL
    };
    let (laptop, conn) = host.peer(net, grant).await;
    let (stream, _) = hello(&conn, 1).await;
    (host, (laptop, conn, stream))
}

type MemStream = (Arc<MemTransport>, Arc<dyn PeerConnection>, PeerStream);

struct Stuck {
    script: Arc<Script>,
    offers_too: bool,
}

#[async_trait]
impl RemoteDispatch for Stuck {
    async fn call(&self, op: Request, by: Option<AskedBy>) -> Response {
        let stuck = match op {
            Request::SessionsCreate(_) => true,
            Request::RunnerOffer { .. } => self.offers_too,
            _ => false,
        };
        if stuck {
            std::future::pending::<()>().await;
        }
        self.script.call(op, by).await
    }
}

async fn ask(stream: &mut PeerStream, id: u64, by: AskedBy, op: Request) {
    let by = Some(by);
    write_frame(&mut stream.send, &Frame::Request { id, by, op })
        .await
        .unwrap();
}

/// The id of the next answer, and whether it says that there are too many.
async fn next_answer(stream: &mut PeerStream) -> (u64, bool) {
    let too_many = ErrorCode::CapacityExceeded;
    match timeout(Duration::from_secs(5), read_answer(stream)).await {
        Ok(Frame::Response { id, result }) => (
            id,
            matches!(result, Response::Error { code, .. } if code == too_many),
        ),
        other => panic!("{other:?}"),
    }
}

fn an_offer() -> Request {
    Request::RunnerOffer {
        project: crate::sync::meta::ProjectIdentity {
            name: "p".into(),
            git_remote: None,
        },
    }
}

fn an_interrupt() -> Request {
    Request::SessionsInterrupt {
        session_id: "s-1".into(),
    }
}

/// Creates can hold every slot for minutes, with more of them waiting. A Mac
/// that didn't answer meanwhile would look as if it couldn't be reached.
#[tokio::test]
async fn an_offer_does_not_wait_for_the_creates() {
    let net = MemNet::new();
    let (_host, (_laptop, _conn, mut stream)) = stuck_host(&net, false).await;
    for id in 0..12 {
        ask(&mut stream, id, AskedBy::Person, create(None)).await;
    }
    ask(&mut stream, 99, AskedBy::Agent, an_offer()).await;
    assert_eq!(next_answer(&mut stream).await, (99, false));
}

/// Whatever its agents wait for, the person at that Mac gets through.
#[tokio::test]
async fn a_persons_interrupt_does_not_wait_for_agents() {
    let net = MemNet::new();
    let (_host, (_laptop, _conn, mut stream)) = stuck_host(&net, true).await;
    for id in 0..12 {
        ask(&mut stream, id, AskedBy::Agent, create(None)).await;
        ask(&mut stream, 20 + id, AskedBy::Agent, an_offer()).await;
    }
    ask(&mut stream, 99, AskedBy::Person, an_interrupt()).await;
    assert_eq!(next_answer(&mut stream).await, (99, false));
}

#[tokio::test]
async fn a_flood_is_refused_at_once() {
    let net = MemNet::new();
    let (_host, (_laptop, _conn, mut stream)) = stuck_host(&net, false).await;
    let max = super::control::MAX_OPEN as u64;
    for id in 0..=max {
        ask(&mut stream, id, AskedBy::Agent, create(None)).await;
    }
    assert_eq!(next_answer(&mut stream).await, (max, true));
    // The person at that Mac still gets through.
    ask(&mut stream, 99, AskedBy::Person, an_interrupt()).await;
    assert_eq!(next_answer(&mut stream).await, (99, false));
}

/// The stream ends, its connection doesn't. What waits must not start later,
/// when nobody hears of it.
#[tokio::test]
async fn nothing_waiting_starts_once_the_stream_has_ended() {
    let net = MemNet::new();
    let script = Arc::new(Script::default());
    let gated = Arc::new(Gated {
        script: script.clone(),
        gate: tokio::sync::Semaphore::new(0),
    });
    let host = Host::start_with(&net, gated.clone(), script.clone());
    let (_laptop, conn) = host.peer(&net, CONTROL).await;
    let (mut stream, _) = hello(&conn, 1).await;
    let max = super::control::MAX_IN_FLIGHT as u64;
    for id in 0..=max {
        ask(&mut stream, id, AskedBy::Person, create(None)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    stream.send.shutdown().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    gated.gate.add_permits(64);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(script.calls().len(), max as usize);
}

/// The whole connection goes, which can drop the stream's task before it gets
/// to its own end. A race, so each way is tried many times.
async fn nothing_waiting_starts_once(gone: impl Fn(&Host, &Arc<dyn PeerConnection>)) {
    let max = super::control::MAX_IN_FLIGHT;
    for round in 0..20 {
        let net = MemNet::new();
        let script = Arc::new(Script::default());
        let gated = Arc::new(Gated {
            script: script.clone(),
            gate: tokio::sync::Semaphore::new(0),
        });
        let host = Host::start_with(&net, gated.clone(), script.clone());
        // Each request holds the dispatch until it is done or given up.
        let holders = |n: usize, what: &'static str| {
            let gated = &gated;
            async move {
                let settled = async {
                    while Arc::strong_count(gated) != n {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                };
                let settled = timeout(Duration::from_secs(5), settled).await;
                assert!(settled.is_ok(), "round {round}: {what}");
            }
        };
        let idle = Arc::strong_count(&gated);
        let (_laptop, conn) = host.peer(&net, CONTROL).await;
        let (mut stream, _) = hello(&conn, 1).await;
        let connected = Arc::strong_count(&gated);
        for id in 0..max as u64 + 4 {
            ask(&mut stream, id, AskedBy::Person, create(None)).await;
        }
        holders(connected + max + 4, "not every request was read").await;
        gone(&host, &conn);
        holders(idle + max, "a create still waits to start").await;
        gated.gate.add_permits(64);
        holders(idle, "a running create did not finish").await;
        assert_eq!(script.calls().len(), max, "round {round}");
    }
}

#[tokio::test]
async fn nothing_waiting_starts_once_the_connection_is_gone() {
    nothing_waiting_starts_once(|_, conn| conn.close("host went to sleep")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_waiting_starts_once_the_connection_is_gone_on_four_threads() {
    nothing_waiting_starts_once(|_, conn| conn.close("host went to sleep")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_waiting_starts_once_remote_connections_are_off() {
    nothing_waiting_starts_once(|host, _| host.registry.close_all("switched off")).await;
}
