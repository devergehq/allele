//! The running app's half of an offer: finding the project, and asking what a
//! create would ask.

use std::collections::{HashMap, HashSet};
use std::future::{poll_fn, Future};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::mpsc::Sender;
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{App, AsyncApp, BackgroundExecutor, Global};
use tokio::sync::watch;

#[cfg(test)]
use super::Measured;
use super::{Meter, Offer, SPAN};
use crate::app_state::AppState;
use crate::dispatch::create;
use crate::dispatch::protocol::{AskedBy, ErrorCode, Response};
use crate::git;
use crate::ready::Readiness;
use crate::session::{Session, SessionOrigin, SessionStatus};
use crate::settings::AgentConfig;
use crate::sync::identity::{resolve, Candidate};
use crate::sync::meta::ProjectIdentity;

const SAMPLE_EVERY: Duration = Duration::from_secs(15);

/// How long looking may take. Less than [`super::ANSWER_LIMIT`], so that what
/// is known by then still arrives in time.
const LOOK_LIMIT: Duration = Duration::from_secs(3);

/// What is wrong with a project, once somebody has looked.
type Found = Option<Option<&'static str>>;

/// The projects being looked at, by folder. Git can take longer than
/// [`LOOK_LIMIT`], and then the next question follows the same look instead of
/// starting another git.
#[derive(Default)]
struct Looking(HashMap<PathBuf, watch::Receiver<Found>>);

impl Global for Looking {}
impl Global for Meter {}

/// Measure for the life of the app. Started once at launch.
pub(crate) fn start(cx: &mut App) {
    let meter = Meter::new(crate::platform::global().vitals.clone());
    cx.set_global(meter.clone());
    cx.spawn(async move |cx| loop {
        meter.sample(Instant::now());
        cx.background_executor().timer(SAMPLE_EVERY).await;
    })
    .detach();
}

/// Answer a `runner_offer` on `reply`. Off the drain, because git can take a
/// while to say whether the project has uncommitted changes.
pub(crate) fn spawn(
    wanted: ProjectIdentity,
    asked_by: Option<AskedBy>,
    reply: Sender<Response>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx| {
        let offer = Box::new(offer(&wanted, asked_by, cx).await);
        // Whoever asked may have stopped waiting.
        let _ = reply.send(Response::RunnerOffer { offer });
    })
    .detach();
}

/// What the windows say, before anything slow is asked.
#[derive(Default)]
struct Look {
    project: Option<String>,
    source_path: Option<PathBuf>,
    /// The user's agents and which is the default.
    agents: (Vec<AgentConfig>, Option<String>),
    readiness: Option<Readiness>,
    refusal: Option<String>,
    agent_sessions: usize,
    agent_limit: usize,
    started_lately: usize,
}

async fn offer(wanted: &ProjectIdentity, asked_by: Option<AskedBy>, cx: &mut AsyncApp) -> Offer {
    let (look, meter, found) = cx.update(|cx| {
        let mut look = look(wanted, asked_by, SystemTime::now(), cx);
        let (agents, default_agent) = std::mem::take(&mut look.agents);
        let found = look.source_path.clone().map(|path| {
            let folder = path.clone();
            follow(path, cx, move || {
                objection(&folder, &agents, default_agent.as_deref())
            })
        });
        (look, cx.try_global::<Meter>().cloned(), found)
    });
    let background = cx.background_executor().clone();
    let measuring = background.spawn(async move { meter.map(|m| m.measure(Instant::now())) });
    let finding = async move {
        let mut found = found?;
        let found = found.wait_for(Option::is_some).await.ok()?;
        found.flatten()
    };
    // Without an answer in time there is no objection: a create asks again.
    let (vitals, objection) = in_time(measuring, finding, &background).await;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    Offer {
        project: look.project,
        refusal: objection.map(String::from).or(look.refusal),
        agent_sessions: look.agent_sessions,
        agent_limit: look.agent_limit,
        started_lately: look.started_lately,
        checked_secs_ago: look
            .readiness
            .as_ref()
            .map(|r| now_ms.saturating_sub(r.checked_at_ms) / 1000),
        readiness: look.readiness,
        vitals: vitals.flatten().unwrap_or_default(),
    }
}

/// Why a create would refuse the project at `folder`. Reads the disk and runs
/// git, so not for the foreground.
fn objection(
    folder: &Path,
    agents: &[AgentConfig],
    default_agent: Option<&str>,
) -> Option<&'static str> {
    if !folder.exists() {
        Some("no longer has the project's folder")
    } else if !create::agent_set_up(agents, default_agent, folder) {
        Some("has no agent set up for this project")
    } else if git::is_dirty_without_lock(folder) {
        Some("has uncommitted changes in the project")
    } else {
        None
    }
}

/// Look at the project in `folder`, or follow the look that is already going on.
fn follow(
    folder: PathBuf,
    cx: &mut App,
    look: impl FnOnce() -> Option<&'static str> + Send + 'static,
) -> watch::Receiver<Found> {
    if let Some(found) = cx.default_global::<Looking>().0.get(&folder) {
        return found.clone();
    }
    let (tell, found) = watch::channel(None);
    let looking = &mut cx.default_global::<Looking>().0;
    looking.insert(folder.clone(), found.clone());
    cx.spawn(async move |cx| {
        let objection = cx.background_executor().spawn(async move { look() }).await;
        // First, so that whoever asks after this gets a new look.
        cx.update(|cx| cx.default_global::<Looking>().0.remove(&folder));
        let _ = tell.send(Some(objection));
    })
    .detach();
    found
}

/// What both give by [`LOOK_LIMIT`]. They share that time.
async fn in_time<A, B>(
    measuring: impl Future<Output = A>,
    finding: impl Future<Output = Option<B>>,
    background: &BackgroundExecutor,
) -> (Option<A>, Option<B>) {
    let (first, second) = (background.timer(LOOK_LIMIT), background.timer(LOOK_LIMIT));
    let measured = within(measuring, first).await;
    (measured, within(finding, second).await.flatten())
}

/// What `work` gives, or `None` if `limit` ends first.
async fn within<T>(work: impl Future<Output = T>, limit: impl Future<Output = ()>) -> Option<T> {
    let (mut work, mut limit) = (pin!(work), pin!(limit));
    poll_fn(|cx| match work.as_mut().poll(cx) {
        Poll::Ready(done) => Poll::Ready(Some(done)),
        Poll::Pending => limit.as_mut().poll(cx).map(|()| None),
    })
    .await
}

fn look(
    wanted: &ProjectIdentity,
    asked_by: Option<AskedBy>,
    now: SystemTime,
    cx: &mut App,
) -> Look {
    let windows: Vec<_> = crate::open_windows::states(cx)
        .into_iter()
        .filter_map(|w| w.upgrade())
        .collect();
    let Some(lead) = windows.first() else {
        return Look {
            refusal: Some("has no workspace open in Allele".into()),
            ..Look::default()
        };
    };
    let started_lately = windows.iter().map(|w| started(w.read(cx), now)).sum();

    // Every window's projects, each with the window it is in. A folder that is
    // open in two windows is one project, or its name would fit two.
    let mut folders = HashSet::new();
    let projects: Vec<(usize, String, ProjectIdentity)> = windows
        .iter()
        .enumerate()
        .flat_map(|(at, w)| w.read(cx).projects.iter().map(move |p| (at, p)))
        .filter(|(_, p)| folders.insert(p.source_path.clone()))
        .map(|(at, p)| {
            let identity = ProjectIdentity {
                name: p.name.clone(),
                git_remote: p.git_remote.clone(),
            };
            (at, p.id.clone(), identity)
        })
        .collect();
    let candidates: Vec<Candidate> = projects
        .iter()
        .map(|(_, id, identity)| Candidate {
            project_id: id,
            identity,
        })
        .collect();
    let found = resolve(wanted, &candidates)
        .and_then(|id| projects.iter().find(|(_, project, _)| project == id));

    // The limits are the same in every window: one app, one cap.
    let window = found.map_or(lead, |(at, ..)| &windows[*at]).clone();
    let room = window.update(cx, |state, cx| {
        create::room(&SessionOrigin::Human, state, cx)
    });
    let mut look = Look {
        agent_sessions: room.live,
        agent_limit: room.limits.max_sessions,
        started_lately,
        ..Look::default()
    };
    let Some((_, id, _)) = found else {
        look.refusal = Some("doesn't have this project".into());
        return look;
    };
    let state = window.read(cx);
    let Some(project) = state.projects.iter().find(|p| &p.id == id) else {
        return look;
    };
    look.project = Some(id.clone());
    look.source_path = Some(project.source_path.clone());
    look.readiness = project.readiness.clone();
    let settings = &state.user_settings;
    look.agents = (settings.agents.clone(), settings.default_agent.clone());

    // A person's own session is outside the limits for agents.
    let limit = match room.depth {
        _ if asked_by == Some(AskedBy::Person) => None,
        Ok(_) => None,
        Err(ErrorCode::DepthLimitExceeded) => Some("starts no sessions for agents".to_string()),
        Err(_) => Some(format!(
            "is at its limit of {} sessions started by agents",
            room.limits.max_sessions
        )),
    };
    // Only an agent's create waits while macOS stands still.
    look.refusal = if asked_by == Some(AskedBy::Agent) && crate::freeze::watch::holds(cx) {
        Some("stands still, probably over an unanswered macOS question".into())
    } else {
        limit
    };
    look
}

/// Sessions that are starting, or whose agent was launched in the last [`SPAN`].
/// One that was resumed is as much work as a new one.
fn started(state: &AppState, now: SystemTime) -> usize {
    let lately = |s: &&Session| {
        // A time in the future means that the clock was set back.
        s.status != SessionStatus::Suspended
            && s.launched_at
                .is_some_and(|at| now.duration_since(at).is_ok_and(|age| age < SPAN))
    };
    state
        .projects
        .iter()
        .map(|p| {
            let starting = p.loading_sessions.iter().filter(|s| !s.archiving);
            starting.count() + p.sessions.iter().filter(lately).count()
        })
        .sum()
}

#[path = "app_tests.rs"]
mod tests;
