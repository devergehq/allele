//! Start a session on the paired Mac that an agent named (DEV-2199).
//!
//! ```text
//!   sessions_create { machine } ─► runner_offer ─► sessions_create there ─► answer
//!                                  refuses? stop    asked once, never again
//! ```
//!
//! The offer comes first for three reasons: it says what the project is called
//! there, it says why that Mac would refuse, and an Allele that doesn't know the
//! question is too old to tell an agent from a person.
//!
//! **A start that fails never moves to another Mac**, and a create is sent once.
//!
//! **From the moment it is sent, the session may be there**, unless that Mac
//! clearly says that it isn't ([`is_there`]). So this Mac chooses the session's
//! id and writes it down first. Whatever comes back, the agent can ask for it.
//!
//! [`super::auto`] comes through here too, once it has chosen a Mac.

use std::future::Future;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;

use gpui::{App, AsyncApp};

use super::auto::{self, Mac};
use super::placed::Row;
use super::{app, route, Offer};
use crate::app_services::AppServices;
use crate::dispatch::create::find_session;
use crate::dispatch::handover;
use crate::dispatch::protocol::{AskedBy, CreateRequest, ErrorCode, Machine, Request, Response};
use crate::git::NotPushed;
use crate::remote::follow::CallError;
use crate::remote::peers::TrustedPeer;
use crate::remote::RemoteService;
use crate::session::Ancestor;
use crate::sync::ProjectIdentity;

/// How much longer than the create git may take to say what isn't pushed.
const GIT_LIMIT: Duration = Duration::from_secs(3);

/// Files named in the warning. The rest are counted.
const FILES_NAMED: usize = 5;

/// A session to start on `peer`.
pub(super) struct Order {
    pub(super) peer: TrustedPeer,
    pub(super) job: Job,
    /// Why Allele chose that Mac. `None` when the agent named it.
    pub(super) why: Option<String>,
}

/// What to start, wherever that is.
pub(super) struct Job {
    pub(super) project: ProjectIdentity,
    /// Where the caller works on that project here.
    pub(super) folder: Option<PathBuf>,
    /// As asked for, with who asked.
    pub(super) request: CreateRequest,
}

/// Start what `request` asks for on the Mac it names. `false` when that is this
/// one, or none is named.
pub(super) fn forward(
    request: &CreateRequest,
    reply: &Sender<Response>,
    cx: &mut AsyncApp,
) -> bool {
    let wanted = request.machine.as_deref().map(str::trim);
    let Some(wanted) = wanted.filter(|m| !m.is_empty()) else {
        return false;
    };
    if let Some(refusal) = cx.update(|cx| handover::refusal(request, cx)) {
        let _ = reply.send(refusal);
        return true;
    }
    if wanted.eq_ignore_ascii_case(auto::AUTO) {
        auto::forward(request.clone(), reply.clone(), cx);
        return true;
    }
    let (remote, order) = match cx.update(|cx| order(request, wanted, cx)) {
        Ok(Some(found)) => found,
        Ok(None) => return false,
        Err(message) => {
            let _ = reply.send(error(ErrorCode::BadRequest, message));
            return true;
        }
    };
    let reply = reply.clone();
    cx.spawn(async move |cx| {
        let id = order.peer.id;
        let answer = carry_out(order, |op| route::ask(&remote, id, op), cx).await;
        // A client that hung up is normal, not an error.
        let _ = reply.send(answer);
    })
    .detach();
    true
}

pub(super) async fn carry_out<F>(
    order: Order,
    ask: impl Fn(Request) -> F,
    cx: &mut AsyncApp,
) -> Response
where
    F: Future<Output = Result<Response, CallError>>,
{
    let Order { peer, job, why } = order;
    let Job {
        project,
        folder,
        request,
    } = job;
    let background = cx.background_executor().clone();
    let git = folder.map(|f| background.spawn(async move { crate::git::not_pushed(&f) }));
    let (machine, id) = (peer.machine_name, peer.id);
    let who: Vec<String> = request.chain.iter().map(ToString::to_string).collect();
    tracing::info!(
        "runner: {} starts a session on {machine}",
        who.join(" \u{203a} ")
    );
    let project = match offered(&machine, project, &ask).await {
        Ok(project) => project,
        Err(refusal) => return refusal,
    };
    let placed = cx.update(|cx| cx.try_global::<AppServices>().map(|s| s.placed.clone()));
    let save = || {
        let placed = placed.clone();
        background.spawn(async move { placed.iter().for_each(|placed| placed.save()) })
    };
    let new = uuid::Uuid::new_v4().to_string();
    if let Some(placed) = &placed {
        placed.keep(Row {
            session_id: new.clone(),
            name: request.name.clone(),
            project: request.project.clone(),
            peer: id.to_string(),
            machine: machine.clone(),
            why: why.clone().unwrap_or_default(),
            unsure: true,
            ..Row::default()
        });
        save().await;
    }
    // Again, because it may have handed over while the Macs were asked.
    if let Some(refusal) = cx.update(|cx| handover::refusal(&request, cx)) {
        if let Some(placed) = &placed {
            placed.forget(&new);
            save().detach();
        }
        return refusal;
    }
    let (mut answer, there) = create(&machine, project, &new, request, ask).await;
    if let Response::Created { session } = &mut answer {
        session.chosen_because = why;
    }
    if let Some(placed) = &placed {
        match (&answer, there) {
            (Response::Created { session }, _) => {
                placed.forget(&new);
                placed.note(id, session);
            }
            (_, Some(true)) => placed.confirm(&new),
            (_, Some(false)) => placed.forget(&new),
            (_, None) => {}
        }
        save().detach();
    }
    if let Response::Created { session } = &mut answer {
        if let Some(git) = git {
            let known = app::within(git, background.timer(GIT_LIMIT)).await;
            session.missing_there = missing_there(&machine, known.flatten());
        }
    }
    answer
}

/// Find the Mac, the project and the caller. `None` when `wanted` is this Mac.
fn order(
    request: &CreateRequest,
    wanted: &str,
    cx: &mut App,
) -> Result<Option<(RemoteService, Order)>, String> {
    let Some(services) = cx.try_global::<AppServices>() else {
        return Err("Allele is still starting; try again shortly".into());
    };
    let remote = services.remote.clone();
    let own_name = remote.own_name();
    let Some(peer) = named(wanted, own_name.as_deref(), &remote.paired())? else {
        return Ok(None);
    };
    let order = Order {
        peer,
        job: job(request, cx),
        why: None,
    };
    Ok(Some((remote, order)))
}

/// Find the project and the caller.
pub(super) fn job(request: &CreateRequest, cx: &mut App) -> Job {
    let (mut request, caller) = (request.clone(), request.caller_session_id.clone());
    request.chain.clear();
    let (project, folder) = here(&request.project, caller.as_deref(), &mut request.chain, cx);
    if request.chain.is_empty() {
        request.chain.push(Ancestor {
            session_id: caller.unwrap_or_default(),
            name: "an agent".into(),
            machine: None,
        });
    }
    Job {
        project,
        folder,
        request,
    }
}

/// What the project is, and where the caller works on it: in its own folder if
/// it is a session of that project. A project that isn't on this Mac goes by
/// its name. Writes who the caller is into `chain`.
fn here(
    wanted: &str,
    caller: Option<&str>,
    chain: &mut Vec<Ancestor>,
    cx: &mut App,
) -> (ProjectIdentity, Option<PathBuf>) {
    let mut found = None;
    for window in crate::open_windows::states(cx) {
        let Some(window) = window.upgrade() else {
            continue;
        };
        let state = window.read(cx);
        let session = caller.and_then(|id| find_session(state, id));
        if let Some(s) = session {
            *chain = s.origin.chain_through(&s.id, &s.label);
        }
        let project = state
            .projects
            .iter()
            .find(|p| p.name == wanted || p.id == wanted);
        // The caller's window decides, as for a session here.
        if let Some(p) = project.filter(|_| found.is_none() || session.is_some()) {
            let own = session
                .filter(|s| p.sessions.iter().any(|x| x.id == s.id))
                .and_then(|s| s.clone_path.clone());
            let folder = own.unwrap_or_else(|| p.source_path.clone());
            found = Some((shareable(p.identity()), Some(folder)));
        }
    }
    found.unwrap_or_else(|| {
        let identity = ProjectIdentity {
            name: wanted.to_string(),
            git_remote: None,
        };
        (identity, None)
    })
}

/// `project` without what another Mac may not see, such as a token in its URL.
fn shareable(project: ProjectIdentity) -> ProjectIdentity {
    let remote = project.git_remote.as_deref();
    ProjectIdentity {
        git_remote: remote.and_then(crate::sync::identity::shareable_remote),
        ..project
    }
}

/// The paired Mac called `wanted`, or with that id. `None` for this one.
fn named(
    wanted: &str,
    own_name: Option<&str>,
    peers: &[TrustedPeer],
) -> Result<Option<TrustedPeer>, String> {
    if let Some(peer) = peers.iter().find(|p| p.id.to_string() == wanted) {
        return Ok(Some(peer.clone()));
    }
    let same = |name: &str| name.trim().to_lowercase() == wanted.to_lowercase();
    let here = own_name.is_some_and(same);
    let there: Vec<&TrustedPeer> = peers.iter().filter(|p| same(&p.machine_name)).collect();
    match (here, there.as_slice()) {
        (true, []) => Ok(None),
        (false, [peer]) => Ok(Some((*peer).clone())),
        (false, []) => {
            let known: Vec<&str> = peers.iter().map(|p| p.machine_name.as_str()).collect();
            let known = if known.is_empty() {
                "No Mac is paired with this one".to_string()
            } else {
                format!("Paired with this one: {}", known.join(", "))
            };
            Err(format!(
                "no paired Mac is called \u{201c}{wanted}\u{201d}. {known}. Leave `machine` out \
                 to start on this one"
            ))
        }
        (_, there) => {
            let ids: Vec<String> = there.iter().map(|p| p.id.to_string()).collect();
            Err(format!(
                "more than one Mac is called \u{201c}{wanted}\u{201d}. Give the id instead: {}",
                ids.join(" or ")
            ))
        }
    }
}

fn error(code: ErrorCode, message: String) -> Response {
    Response::Error { code, message }
}

/// Ask `machine` whether it would. The project's id there, or the refusal.
async fn offered<F>(
    machine: &str,
    project: ProjectIdentity,
    ask: &impl Fn(Request) -> F,
) -> Result<String, Response>
where
    F: Future<Output = Result<Response, CallError>>,
{
    let wanted = project.name.clone();
    let offer = match ask(Request::RunnerOffer { project }).await {
        Ok(Response::RunnerOffer { offer }) => offer,
        other => return Err(no_offer(machine, other)),
    };
    let Offer {
        project, refusal, ..
    } = *offer;
    let Some(project) = project else {
        let why = refusal.unwrap_or_else(|| "doesn't have this project".into());
        return Err(error(
            ErrorCode::ProjectNotRegistered,
            format!("{machine} {why} (\u{201c}{wanted}\u{201d}). Nothing was started"),
        ));
    };
    if let Some(refusal) = refusal {
        return Err(error(
            ErrorCode::MachineRefused,
            format!("{machine} {refusal}. Nothing was started"),
        ));
    }
    Ok(project)
}

/// Whether the session is on the other Mac, by its error to the create. `None`
/// when that isn't clear, which is every error not known to come before the
/// start.
fn is_there(code: ErrorCode) -> Option<bool> {
    match code {
        ErrorCode::PromptDeliveryUnconfirmed | ErrorCode::AgentExited => Some(true),
        ErrorCode::ProjectNotRegistered
        | ErrorCode::SourcePathMissing
        | ErrorCode::WorktreeDirty
        | ErrorCode::CloneFailed
        | ErrorCode::BranchResolutionFailed
        | ErrorCode::AgentNotConfigured
        | ErrorCode::CapacityExceeded
        | ErrorCode::DepthLimitExceeded
        | ErrorCode::PermissionDenied
        | ErrorCode::BadRequest => Some(false),
        _ => None,
    }
}

/// Ask `machine` once to start the session with the id `new`. The answer, and
/// whether the session is there, if that is clear.
async fn create<F>(
    machine: &str,
    project: String,
    new: &str,
    mut request: CreateRequest,
    ask: impl Fn(Request) -> F,
) -> (Response, Option<bool>)
where
    F: Future<Output = Result<Response, CallError>>,
{
    let name = request.name.clone();
    request.project = project;
    request.machine = None;
    request.session_id = Some(new.to_string());
    // They mean something on this Mac only.
    request.caller_session_id = None;
    request.caller_reply_to = None;
    let unclear = match ask(Request::SessionsCreate(request)).await {
        Ok(Response::Created { mut session }) => {
            session.machine = Some(machine.to_string());
            session.reply_to = None;
            session.missing_there = None;
            session.chosen_because = None;
            return (Response::Created { session }, Some(true));
        }
        Ok(Response::Error { code, message }) => match is_there(code) {
            None => format!("gave no clear answer ({message})"),
            there => {
                let answer = Ok(Response::Error { code, message });
                return (route::answer_of(machine, answer), there);
            }
        },
        Ok(_) => "gave an answer to another question".to_string(),
        Err(e @ (CallError::Dropped | CallError::TimedOut)) => e.to_string(),
        Err(e @ (CallError::Busy | CallError::Unreachable)) => {
            return (route::answer_of(machine, Err(e)), Some(false));
        }
    };
    let message = format!(
        "{machine} {unclear}. The session may have started there, as \u{201c}{name}\u{201d} or \
         with a number after it. Its id is {new}: once {machine} is connected, \
         allele_sessions_status says whether it is there. Ask that first, and don't create it \
         again before you know"
    );
    (error(ErrorCode::MachineUnreachable, message), None)
}

/// The answer when no offer came. Nothing was started, whatever the reason.
fn no_offer(machine: &str, answer: Result<Response, CallError>) -> Response {
    match answer {
        Ok(Response::Error {
            code: ErrorCode::BadRequest,
            ..
        }) => error(
            ErrorCode::MachineRefused,
            format!(
                "{machine} has an older Allele, which can't start sessions for agents on another \
                 Mac. Update it there. Nothing was started"
            ),
        ),
        Ok(Response::Error { code, message }) => {
            error(code, format!("{machine}: {message}. Nothing was started"))
        }
        Ok(_) => error(
            ErrorCode::Internal,
            format!("{machine} gave an answer to another question. Nothing was started"),
        ),
        Err(CallError::Busy) => error(
            ErrorCode::CapacityExceeded,
            format!("{machine} {}. Nothing was started", CallError::Busy),
        ),
        Err(e) => error(
            ErrorCode::MachineUnreachable,
            format!("{machine} {e}. Nothing was started"),
        ),
    }
}

/// What the caller has here that a session on `machine` can't have. `None` when
/// everything is pushed.
fn missing_there(machine: &str, work: Option<NotPushed>) -> Option<String> {
    let Some(NotPushed { commits, files }) = work else {
        return Some(format!(
            "Allele couldn't check whether all your work is pushed. What isn't, the session on \
             {machine} doesn't have"
        ));
    };
    let mut parts = Vec::new();
    match commits {
        0 => {}
        1 => parts.push("1 commit that isn't pushed".to_string()),
        n => parts.push(format!("{n} commits that aren't pushed")),
    }
    if !files.is_empty() {
        let mut names = files[..files.len().min(FILES_NAMED)].join(", ");
        if files.len() > FILES_NAMED {
            names += &format!(" and {} more", files.len() - FILES_NAMED);
        }
        parts.push(format!("uncommitted changes in {names}"));
    }
    (!parts.is_empty()).then(|| {
        format!(
            "The session on {machine} doesn't have work that is only here: {}",
            parts.join(", and ")
        )
    })
}

/// Answer `machines_list`: this Mac and each paired one.
pub(super) fn list(
    wanted: String,
    caller: Option<String>,
    reply: Sender<Response>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx| {
        let (project, _) = cx.update(|cx| here(&wanted, caller.as_deref(), &mut Vec::new(), cx));
        let macs = survey(&project, caller.as_deref(), cx).await;
        let machines = macs.into_iter().map(|mac| mac.machine).collect();
        let _ = reply.send(Response::Machines { machines });
    })
    .detach();
}

/// Would this Mac and each paired one take a session of `project` for `caller`?
/// This one is first. All are asked at once.
pub(super) async fn survey(
    project: &ProjectIdentity,
    caller: Option<&str>,
    cx: &mut AsyncApp,
) -> Vec<Mac> {
    let (remote, too_deep) = cx.update(|cx| {
        let remote = cx.try_global::<AppServices>().map(|s| s.remote.clone());
        (remote, too_deep(caller, cx))
    });
    let asked: Vec<_> = remote
        .iter()
        .flat_map(|remote| remote.paired().into_iter().map(move |peer| (remote, peer)))
        .map(|(remote, peer)| {
            let project = project.clone();
            let answer = route::ask(remote, peer.id, Request::RunnerOffer { project });
            (peer, cx.background_executor().spawn(answer))
        })
        .collect();
    let own_name = remote.as_ref().and_then(RemoteService::own_name);
    let own = app::offer(project, Some(AskedBy::Agent), cx).await;
    let mut macs = vec![Mac {
        peer: None,
        machine: Machine {
            name: own_name.unwrap_or_else(|| "this Mac".into()),
            this_mac: true,
            refusal: own.refusal.clone().or(too_deep),
            offer: Some(Box::new(own)),
            ..Machine::default()
        },
    }];
    for (peer, answer) in asked {
        macs.push(Mac {
            machine: machine(peer.clone(), answer.await),
            peer: Some(peer),
        });
    }
    macs
}

/// Why this Mac starts no session for `caller`, if other sessions started it.
/// The offer doesn't know who asks, and depth counts on each Mac by itself.
fn too_deep(caller: Option<&str>, cx: &mut App) -> Option<String> {
    let windows = crate::open_windows::states(cx);
    windows.iter().filter_map(|w| w.upgrade()).find_map(|w| {
        let state = w.read(cx);
        let depth = find_session(state, caller?)?.origin.depth();
        let limit = state.user_settings.dispatch.max_depth;
        (depth >= limit).then(|| format!("starts no sessions for agents this deep (limit {limit})"))
    })
}

fn machine(peer: TrustedPeer, answer: Result<Response, CallError>) -> Machine {
    let name = peer.machine_name;
    let (refusal, offer) = match answer {
        Ok(Response::RunnerOffer { offer }) => (offer.refusal.clone(), Some(offer)),
        other => match no_offer(&name, other) {
            Response::Error { message, .. } => {
                (Some(message.replace(". Nothing was started", "")), None)
            }
            _ => (None, None),
        },
    };
    Machine {
        id: Some(peer.id.to_string()),
        name,
        this_mac: false,
        refusal,
        offer,
    }
}

#[path = "start_tests.rs"]
mod tests;
