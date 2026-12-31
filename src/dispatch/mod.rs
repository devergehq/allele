//! Off-thread access to the GPUI foreground thread (DEV-415).
//!
//! Groundwork for agent session dispatch. Everything that will eventually
//! drive allele from outside the process — the control socket, the MCP
//! server — runs on a background executor and has to get back onto the
//! foreground thread to touch `AppState`.
//!
//! For most of that, `Entity::update` is enough: it hands back a
//! `&mut AppState` and a `&mut Context<AppState>`, which is exactly what
//! the hook-event poller in `src/main.rs` uses to fold events into session
//! status every 250ms.
//!
//! Session creation is the exception, and it is the one thing dispatch
//! exists to do. [`AppState::add_session_to_project_with_details`] also
//! needs a `&mut Window` — it calls `apply_project_config` and
//! `cx.spawn_in(window, …)` — and `Entity::update` cannot supply one. So
//! the poller's route is structurally insufficient here, and off-thread
//! callers go through the stashed `AppState::main_window` handle instead.
//!
//! That is the whole purpose of this module: one primitive,
//! [`update_in_main_window`], so no caller has to rediscover the
//! distinction.

pub(crate) mod address;
pub(crate) mod admission;
pub(crate) mod create;
pub(crate) mod ext;
pub(crate) mod handler;
pub(crate) mod handover;
pub(crate) mod hub;
pub(crate) mod manage;
pub(crate) mod mcp;
pub(crate) mod protocol;
pub(crate) mod pty;
mod queued;
pub(crate) mod server;

use std::sync::mpsc::{Receiver, Sender};

use gpui::{App, AsyncApp, Context, WeakEntity, Window};

use crate::app_state::AppState;
use crate::errors::{AlleleError, Result};

/// Why a window's state is gone. Closing one window looks the same from here as
/// quitting, and an agent reads this (DEV-2211).
const WINDOW_GONE: &str = "its window was closed, or Allele is quitting";

/// Run `f` on the GPUI foreground thread with main-window access.
///
/// `this` is the weak handle every `cx.spawn` closure already receives.
/// Returns `Err` if the window is gone ([`WINDOW_GONE`]) or if the handle
/// has not been stashed yet — both of which a dispatch caller must surface
/// as a failed request rather than a hang.
#[allow(dead_code)] // first consumer lands with the control socket
pub(crate) fn update_in_main_window<R>(
    this: &WeakEntity<AppState>,
    cx: &mut AsyncApp,
    f: impl FnOnce(&mut AppState, &mut Window, &mut Context<AppState>) -> R,
) -> Result<R> {
    let handle = this
        .read_with(cx, |state, _cx| state.main_window)
        .map_err(|_| AlleleError::Dispatch(WINDOW_GONE.into()))?
        .ok_or_else(|| AlleleError::Dispatch("main window handle not stashed yet".into()))?;

    handle
        .update(cx, f)
        .map_err(|e| AlleleError::Dispatch(format!("main window is gone: {e}")))
}

/// Start the foreground drain and bind the control socket onto it (DEV-415).
///
/// Returns the drain's sender. The remote listener (DEV-1161) sends on it too,
/// so a paired machine's request is answered by exactly the handler — and
/// counted against exactly the admission cap — a local caller's is.
///
/// The drain runs even when the socket cannot be bound (another Allele already
/// serves it, or the path is unusable): local dispatch is then unavailable,
/// but paired machines are not affected, and nor is the rest of the app.
///
/// One per process, at `App` scope (DEV-1506): each request is answered by
/// the workspace window it is about, found through `crate::open_windows`.
pub(crate) fn spawn_control_socket(cx: &mut App) -> Drains {
    let (tx, rx) = std::sync::mpsc::channel();
    let (screens, screens_rx) = std::sync::mpsc::channel();
    let (conversations, conversations_rx) = std::sync::mpsc::channel();
    server::spawn_listener(tx.clone());
    spawn_control_loop(rx, screens_rx, conversations_rx, cx);
    Drains {
        requests: tx,
        screens,
        conversations,
    }
}

/// The foreground drain's inputs.
pub(crate) struct Drains {
    /// Dispatch requests: `control.sock` and paired machines alike.
    pub requests: Sender<server::ControlRequest>,
    /// Remote screen streams looking up a session's terminal (DEV-1165).
    pub screens: Sender<server::ScreenLookup>,
    /// Paired machines watching a session's conversation (DEV-1272).
    pub conversations: Sender<server::ConversationCall>,
}

/// Which window a request is for (DEV-1506).
enum Route {
    /// The window holding this session; the most recent window when none
    /// does, so the handler gives its usual "no such session" answer.
    Session(String),
    /// The window with a project of this name or id: the calling session's
    /// own window when it has one, so a dispatcher's worker lands in the
    /// dispatcher's workspace even when another workspace also has the
    /// project, or is the one in front.
    Project {
        project: String,
        caller: Option<String>,
    },
    /// Every window, answers merged.
    All,
}

fn route_of(request: &protocol::Request) -> Route {
    use protocol::Request as R;
    match request {
        R::ProjectsList | R::SessionsList | R::RunnerOffer { .. } | R::MachinesList { .. } => {
            Route::All
        }
        // Refused whichever window it reaches.
        R::ProjectsAdd(_) | R::ProjectsCheck { .. } => Route::Session(String::new()),
        R::SessionsStatus { session_id }
        | R::SessionsDiscard { session_id }
        | R::SessionsSuspend { session_id }
        | R::SessionsResume { session_id }
        | R::SessionsInterrupt { session_id }
        | R::SessionsPrompt { session_id, .. } => Route::Session(session_id.clone()),
        R::SessionsCreate(req) => Route::Project {
            project: req.project.clone(),
            caller: req.caller_session_id.clone(),
        },
        R::SessionsHandOver(req) => Route::Project {
            project: req.project.clone(),
            caller: req.caller_session_id.clone(),
        },
        R::DecisionsPost(req) => Route::Session(req.caller_session_id.clone().unwrap_or_default()),
        R::DecisionsList { caller_session_id }
        | R::DecisionsWithdraw {
            caller_session_id, ..
        } => Route::Session(caller_session_id.clone().unwrap_or_default()),
    }
}

/// The window a session- or project-addressed request goes to.
fn target(route: &Route, cx: &mut AsyncApp) -> Option<WeakEntity<AppState>> {
    cx.update(|cx| match route {
        Route::Session(id) => {
            crate::open_windows::owner(cx, id).or_else(|| crate::open_windows::lead(cx))
        }
        Route::Project { project, caller } => {
            let has = |state: &AppState| {
                state
                    .projects
                    .iter()
                    .any(|p| &p.name == project || &p.id == project)
            };
            let callers = caller
                .as_deref()
                .and_then(|id| crate::open_windows::owner(cx, id))
                .map(|w| {
                    let held = w.upgrade().is_some_and(|s| has(s.read(cx)));
                    (w, held)
                });
            prefer_callers(callers, || crate::open_windows::find(cx, has))
                .or_else(|| crate::open_windows::lead(cx))
        }
        Route::All => crate::open_windows::lead(cx),
    })
}

/// Create a session on this Mac for a caller on this Mac, as the drain would
/// (DEV-2200). For `runner::auto`, once it has chosen this one.
pub(crate) async fn create_here(
    request: protocol::CreateRequest,
    cx: &mut AsyncApp,
) -> protocol::Response {
    let request = protocol::Request::SessionsCreate(request);
    let window = target(&route_of(&request), cx);
    match (request, window) {
        (protocol::Request::SessionsCreate(request), Some(this)) => {
            create::run(request, server::Origin::ThisMac, &this, cx).await
        }
        _ => no_window(),
    }
}

/// The caller's window when it has the project, else the first window that
/// does (most recently active first). `callers` is the caller's window and
/// whether it has the project. Split out so the choice is testable without
/// windows.
fn prefer_callers<W>(callers: Option<(W, bool)>, others: impl FnOnce() -> Option<W>) -> Option<W> {
    match callers {
        Some((w, true)) => Some(w),
        _ => others(),
    }
}

/// The answer when no workspace window is open to take a request.
fn no_window() -> protocol::Response {
    protocol::Response::Error {
        code: protocol::ErrorCode::Internal,
        message: "no workspace is open in Allele".to_string(),
    }
}

/// Fold one window's answer to a list request into the answer so far.
fn merge_list(into: protocol::Response, next: protocol::Response) -> protocol::Response {
    use protocol::Response as R;
    match (into, next) {
        (R::Projects { mut projects }, R::Projects { projects: more }) => {
            projects.extend(more);
            R::Projects { projects }
        }
        (R::Sessions { mut sessions }, R::Sessions { sessions: more }) => {
            sessions.extend(more);
            R::Sessions { sessions }
        }
        // An error from one window does not hide the others' answers.
        (R::Error { .. }, other) => other,
        (so_far, _) => so_far,
    }
}

/// Answer control-socket requests on the GPUI foreground thread.
///
/// Accept and per-connection reads happen on `server`'s own threads because
/// `UnixListener` is blocking; this is the other end, where a `&mut Window`
/// exists and session creation is therefore possible.
pub(crate) fn spawn_control_loop(
    rx: Receiver<server::ControlRequest>,
    screens: Receiver<server::ScreenLookup>,
    conversations: Receiver<server::ConversationCall>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(20))
                .await;

            // Drain everything queued rather than one per tick, so a burst of
            // dispatches is not paced at one request per interval.
            while let Ok(server::ControlRequest {
                request,
                client,
                origin,
                reply,
            }) = rx.try_recv()
            {
                let asked_by = origin.asked_by();
                // It looks in every window itself, and asks git.
                if let protocol::Request::RunnerOffer { project } = request {
                    crate::runner::app::spawn(project, asked_by, reply, cx);
                    continue;
                }
                // A session on a paired Mac is that Mac's to answer for, and so
                // is one to start there.
                if crate::runner::route::forward(&request, origin, &reply, cx) {
                    continue;
                }
                let route = route_of(&request);

                // Creation, interrupt and follow-up prompts all wait on the
                // session to react, which takes seconds and must not hold up
                // the drain. Each answers on `reply` when done; the socket
                // thread is already blocked waiting for exactly that.
                if matches!(
                    request,
                    protocol::Request::SessionsCreate(_)
                        | protocol::Request::SessionsHandOver(_)
                        | protocol::Request::SessionsInterrupt { .. }
                        | protocol::Request::SessionsPrompt { .. }
                ) {
                    let Some(this) = target(&route, cx) else {
                        let _ = reply.send(no_window());
                        continue;
                    };
                    match request {
                        protocol::Request::SessionsCreate(req) => {
                            create::spawn(req, origin, reply, this, cx);
                        }
                        protocol::Request::SessionsHandOver(req) => {
                            handover::spawn(req, origin, reply, this, cx);
                        }
                        protocol::Request::SessionsInterrupt { session_id } => {
                            manage::spawn_interrupt(session_id, asked_by, reply, this, cx);
                        }
                        protocol::Request::SessionsPrompt { session_id, prompt } => {
                            let from = match asked_by {
                                Some(protocol::AskedBy::Person) => crate::stream::Sender::You,
                                Some(protocol::AskedBy::Agent) => {
                                    crate::stream::Sender::on_paired_mac(&prompt)
                                }
                                _ => crate::stream::Sender::of_client(client.as_deref(), &prompt),
                            };
                            manage::spawn_prompt(session_id, prompt, from, reply, this, cx);
                        }
                        _ => unreachable!("matched above"),
                    }
                    continue;
                }

                let windows: Vec<WeakEntity<AppState>> = match route {
                    Route::All => cx.update(crate::open_windows::states),
                    _ => target(&route, cx).into_iter().collect(),
                };
                let mut response: Option<protocol::Response> = None;
                for this in windows {
                    let answer = update_in_main_window(&this, cx, |state, window, cx| {
                        handler::handle(request.clone(), asked_by, state, window, cx)
                    })
                    .unwrap_or_else(|e| protocol::Response::Error {
                        code: protocol::ErrorCode::Internal,
                        message: e.to_string(),
                    });
                    response = Some(match response {
                        None => answer,
                        Some(so_far) => merge_list(so_far, answer),
                    });
                }
                // A client that hung up mid-request is normal, not an error.
                let _ = reply.send(response.unwrap_or_else(|| match request {
                    // Nothing open lists nothing.
                    protocol::Request::ProjectsList => protocol::Response::Projects {
                        projects: Vec::new(),
                    },
                    protocol::Request::SessionsList => protocol::Response::Sessions {
                        sessions: Vec::new(),
                    },
                    _ => no_window(),
                }));
            }

            // A lookup only reads `AppState`, so it is answered inline.
            while let Ok(server::ScreenLookup { session_id, reply }) = screens.try_recv() {
                let found = cx
                    .update(|cx| crate::open_windows::owner(cx, &session_id))
                    .and_then(|this| {
                        this.update(cx, |state, cx| pty::mirror_of(state, &session_id, cx))
                            .ok()
                            .flatten()
                    });
                let _ = reply.send(found);
            }

            // A paired Mac's conversation view (DEV-1272): what a session
            // wants now, and its Allow / Deny. Both are quick, so inline.
            while let Ok(call) = conversations.try_recv() {
                use server::{AnswerOutcome, ConversationCall};
                match call {
                    ConversationCall::Look { session_id, reply } => {
                        let look = cx
                            .update(|cx| crate::open_windows::owner(cx, &session_id))
                            .and_then(|this| {
                                this.update(cx, |state, cx| {
                                    state.remote_conversation_look(&session_id, cx)
                                })
                                .ok()
                                .flatten()
                            });
                        let _ = reply.send(look);
                    }
                    ConversationCall::Answer {
                        session_id,
                        prompt_id,
                        allow,
                        reply,
                    } => {
                        let outcome = cx
                            .update(|cx| crate::open_windows::owner(cx, &session_id))
                            .and_then(|this| {
                                this.update(cx, |state, cx| {
                                    state.answer_remote_permission(
                                        &session_id,
                                        prompt_id,
                                        allow,
                                        cx,
                                    )
                                })
                                .ok()
                            })
                            .unwrap_or(AnswerOutcome::Gone);
                        let _ = reply.send(outcome);
                    }
                    ConversationCall::Panel { session_id, reply } => {
                        let facts = cx
                            .update(|cx| crate::open_windows::owner(cx, &session_id))
                            .and_then(|this| {
                                this.update(cx, |state, cx| state.watched_panel(&session_id, cx))
                                    .ok()
                                    .flatten()
                            });
                        let _ = reply.send(facts);
                    }
                    ConversationCall::AnswerPanel {
                        session_id,
                        answer,
                        reply,
                    } => {
                        let outcome = cx
                            .update(|cx| crate::open_windows::owner(cx, &session_id))
                            .and_then(|this| {
                                this.update(cx, |state, cx| {
                                    state.answer_watched_panel(&session_id, answer, cx)
                                })
                                .ok()
                            })
                            .unwrap_or(AnswerOutcome::Gone);
                        let _ = reply.send(outcome);
                    }
                    // Waits to see the session start on it: answered later.
                    ConversationCall::Prompt {
                        session_id,
                        text,
                        reply,
                    } => match cx
                        .update(|cx| crate::open_windows::owner(cx, &session_id))
                        .or_else(|| cx.update(crate::open_windows::lead))
                    {
                        Some(this) => {
                            // The message box on a paired Mac: a person.
                            let from = crate::stream::Sender::You;
                            manage::spawn_prompt(session_id, text, from, reply, this, cx)
                        }
                        None => drop(reply),
                    },
                }
            }

            // The `allele.ext/1` stream (DEV-1254). Builds a view only while
            // someone is subscribed or waiting on one, and only ever queues
            // onto bounded channels, so a slow client cannot stall the UI.
            // One view across every open window (DEV-1506).
            let hub = hub::Hub::global();
            if let Some(with_archives) = hub.wants_view(std::time::Instant::now()) {
                let windows = cx.update(crate::open_windows::states);
                let mut merged: Option<hub::View> = None;
                for this in windows {
                    let Ok(view) = this.update(cx, |state, cx| ext::view(state, cx, with_archives))
                    else {
                        continue;
                    };
                    merged = Some(match merged {
                        None => view,
                        Some(so_far) => ext::merge_views(so_far, view),
                    });
                }
                let mut view = match merged {
                    Some(view) => view,
                    None => cx.update(|cx| ext::empty_view(cx)),
                };
                if with_archives {
                    (view.elsewhere, view.unlisted) =
                        cx.update(|cx| crate::runner::route::sessions(cx));
                }
                hub.publish(view, std::time::Instant::now());
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{div, IntoElement, Render, TestAppContext, WindowHandle};

    /// Stand-in for `AppState`: does the one thing the real `render` does.
    struct Probe {
        handle: Option<WindowHandle<Probe>>,
    }

    impl Render for Probe {
        fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            if self.handle.is_none() {
                self.handle = window.window_handle().downcast::<Probe>();
            }
            div()
        }
    }

    /// It is answered by [`crate::runner`], which looks in every window.
    #[gpui::test]
    fn an_offer_is_answered_without_a_window(cx: &mut TestAppContext) {
        let (requests, rx) = std::sync::mpsc::channel();
        let (_screens, screens) = std::sync::mpsc::channel();
        let (_conversations, conversations) = std::sync::mpsc::channel();
        // The hub is shared by all tests, so the loop may have to answer another
        // test's subscriber. Without a window that takes the services.
        cx.update(|cx| crate::app_services::pair_for_test(cx, "Desk", &[]));
        cx.update(|cx| spawn_control_loop(rx, screens, conversations, cx));
        let (reply, answer) = std::sync::mpsc::channel();
        let project = crate::sync::meta::ProjectIdentity {
            name: "app".into(),
            git_remote: None,
        };
        requests
            .send(server::ControlRequest {
                request: protocol::Request::RunnerOffer { project },
                client: None,
                origin: server::Origin::PairedMac(Some(protocol::AskedBy::Agent)),
                reply,
            })
            .unwrap();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(20));
        cx.run_until_parked();
        let Ok(protocol::Response::RunnerOffer { offer }) = answer.try_recv() else {
            panic!("no offer");
        };
        let why = offer.refusal.unwrap();
        assert!(why.contains("no workspace open"), "{why}");
    }

    #[test]
    fn requests_route_by_the_session_or_project_they_name() {
        use protocol::Request as R;
        assert!(matches!(route_of(&R::SessionsList), Route::All));
        assert!(matches!(route_of(&R::ProjectsList), Route::All));
        assert!(matches!(
            route_of(&R::SessionsStatus { session_id: "s".into() }),
            Route::Session(id) if id == "s"
        ));
        assert!(matches!(
            route_of(&R::DecisionsList { caller_session_id: Some("c".into()) }),
            Route::Session(id) if id == "c"
        ));
        let create = R::SessionsCreate(
            serde_json::from_str(
                r#"{"project":"allele","name":"n","prompt":"p","caller_session_id":"c"}"#,
            )
            .expect("a minimal create request parses"),
        );
        assert!(matches!(
            route_of(&create),
            Route::Project { project, caller } if project == "allele" && caller.as_deref() == Some("c")
        ));
    }

    /// A create goes to the dispatcher's own workspace when it has the
    /// project, even when another window (the one in front) has it too.
    #[test]
    fn a_create_prefers_the_callers_window() {
        let chosen = prefer_callers(Some(("callers", true)), || Some("front"));
        assert_eq!(chosen, Some("callers"));
    }

    #[test]
    fn a_create_goes_elsewhere_when_the_callers_window_lacks_the_project() {
        let chosen = prefer_callers(Some(("callers", false)), || Some("other"));
        assert_eq!(chosen, Some("other"));
        let chosen = prefer_callers(None, || Some("other"));
        assert_eq!(chosen, Some("other"));
    }

    #[test]
    fn list_answers_from_two_windows_are_joined() {
        use protocol::{ProjectSummary, Response as R};
        let summary = |name: &str| ProjectSummary {
            id: name.into(),
            name: name.into(),
            source_path: format!("/tmp/{name}"),
            session_count: 0,
            git_remote: None,
            readiness: None,
        };
        let joined = merge_list(
            R::Projects {
                projects: vec![summary("a")],
            },
            R::Projects {
                projects: vec![summary("b")],
            },
        );
        let R::Projects { projects } = joined else {
            panic!("expected projects");
        };
        let names: Vec<_> = projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);

        // One window's error does not hide the other's answer.
        let joined = merge_list(no_window(), R::Sessions { sessions: vec![] });
        assert!(matches!(joined, R::Sessions { .. }));
    }

    /// The assumption `AppState::render` relies on to stash `main_window`:
    /// a root view can recover its own *typed* window handle mid-render.
    /// `downcast` compares `TypeId`s against the window's recorded root-view
    /// type, so this would silently yield `None` — leaving dispatch
    /// permanently unavailable — if the type were not yet registered by the
    /// time the first frame runs.
    #[gpui::test]
    fn root_view_recovers_its_typed_window_handle_during_render(cx: &mut TestAppContext) {
        let window = cx.add_window(|_window, _cx| Probe { handle: None });
        cx.run_until_parked();

        let handle = window
            .update(cx, |probe, _window, _cx| probe.handle)
            .expect("window is live");

        assert_eq!(
            handle,
            Some(window),
            "render must recover the same typed handle the window was created with"
        );
    }
}
