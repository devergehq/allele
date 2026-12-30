//! The running app's half of an offer: finding the project, and asking what a
//! create would ask.

use std::future::{poll_fn, Future};
use std::path::PathBuf;
use std::pin::pin;
use std::sync::mpsc::Sender;
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{App, AsyncApp, BackgroundExecutor, Global};

#[cfg(test)]
use super::Measured;
use super::{Meter, Offer, SPAN};
use crate::app_state::AppState;
use crate::dispatch::create;
use crate::dispatch::protocol::{AskedBy, ErrorCode, Response};
use crate::git;
use crate::ready::Readiness;
use crate::session::SessionOrigin;
use crate::sync::identity::{resolve, Candidate};
use crate::sync::meta::ProjectIdentity;

const SAMPLE_EVERY: Duration = Duration::from_secs(15);

/// How long git may take to say whether the project has uncommitted changes.
/// Less than [`super::ANSWER_LIMIT`], so that the rest still arrives in time,
/// and so that repeated questions can't fill the peer's request slots.
const GIT_LIMIT: Duration = Duration::from_secs(3);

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
    readiness: Option<Readiness>,
    refusal: Option<String>,
    agent_sessions: usize,
    agent_limit: usize,
    started_lately: usize,
}

async fn offer(wanted: &ProjectIdentity, asked_by: Option<AskedBy>, cx: &mut AsyncApp) -> Offer {
    let (look, meter) = cx.update(|cx| {
        let look = look(wanted, asked_by, SystemTime::now(), cx);
        (look, cx.try_global::<Meter>().cloned())
    });
    let background = cx.background_executor().clone();
    let source_path = look.source_path.clone();
    let checking = background.spawn(async move {
        let path = source_path?;
        if !path.exists() {
            Some("no longer has the project's folder")
        } else if git::is_working_tree_dirty(&path) {
            Some("has uncommitted changes in the project")
        } else {
            None
        }
    });
    let vitals = background
        .spawn(async move { meter.map(|m| m.measure(Instant::now())) })
        .await
        .unwrap_or_default();
    let project_refusal = in_time(checking, &background).await;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    Offer {
        project: look.project,
        refusal: project_refusal.map(String::from).or(look.refusal),
        agent_sessions: look.agent_sessions,
        agent_limit: look.agent_limit,
        started_lately: look.started_lately,
        checked_secs_ago: look
            .readiness
            .as_ref()
            .map(|r| now_ms.saturating_sub(r.checked_at_ms) / 1000),
        readiness: look.readiness,
        vitals,
    }
}

/// What `checking` objects to. Without an answer by [`GIT_LIMIT`] there is no
/// objection: a create asks again.
async fn in_time(
    checking: impl Future<Output = Option<&'static str>>,
    background: &BackgroundExecutor,
) -> Option<&'static str> {
    let (mut checking, mut limit) = (pin!(checking), pin!(background.timer(GIT_LIMIT)));
    poll_fn(|cx| match checking.as_mut().poll(cx) {
        Poll::Ready(objection) => Poll::Ready(objection),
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

    // Every window's projects, each with the window it is in.
    let projects: Vec<(usize, String, ProjectIdentity)> = windows
        .iter()
        .enumerate()
        .flat_map(|(at, w)| {
            w.read(cx).projects.iter().map(move |p| {
                let identity = ProjectIdentity {
                    name: p.name.clone(),
                    git_remote: p.git_remote.clone(),
                };
                (at, p.id.clone(), identity)
            })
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
    look.refusal = if !create::agent_set_up(state, &project.source_path) {
        Some("has no agent set up for this project".into())
    } else if crate::freeze::watch::holds(cx) {
        Some("stands still, probably over an unanswered macOS question".into())
    } else {
        limit
    };
    look
}

/// Sessions that are starting, or started in the last [`SPAN`].
fn started(state: &AppState, now: SystemTime) -> usize {
    state
        .projects
        .iter()
        .map(|p| {
            let lately = p.sessions.iter().filter(|s| {
                // A time in the future means that the clock was set back.
                s.status != crate::session::SessionStatus::Suspended
                    && now.duration_since(s.started_at).is_ok_and(|age| age < SPAN)
            });
            p.loading_sessions.len() + lately.count()
        })
        .sum()
}

#[path = "app_tests.rs"]
mod tests;
