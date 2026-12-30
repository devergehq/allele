//! What this Mac answers when another asks whether it can take a session.
#![cfg(test)]

use std::path::Path;

use gpui::TestAppContext;

use super::*;
use crate::app_state::fixture::{Fixture, FixtureSpec};
use crate::platform::{CpuTicks, Memory, Vitals};
use crate::project::Project;
use crate::settings::Settings;

const REMOTE: &str = "github.com/org/app";

struct Fake;

impl Vitals for Fake {
    fn cpu_ticks(&self) -> Option<CpuTicks> {
        Some(CpuTicks { busy: 1, idle: 1 })
    }
    fn load(&self) -> Option<f64> {
        Some(36.0)
    }
    fn memory(&self) -> Option<Memory> {
        Some(Memory::Warning)
    }
    fn free_disk(&self, _: &Path) -> Option<u64> {
        None
    }
}

fn git(folder: &Path, args: &[&str]) {
    let done = std::process::Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

/// A project named `app` with nothing uncommitted.
fn project(folder: &Path) -> Project {
    git(folder, &["init", "-q"]);
    let mut project = Project::new("app".into(), folder.to_path_buf());
    project.git_remote = Some(REMOTE.into());
    project
}

fn with_agent() -> Settings {
    let agent = serde_json::json!({ "id": "a", "path": "/bin/sh" });
    Settings {
        agents: vec![serde_json::from_value(agent).unwrap()],
        ..Settings::default()
    }
}

fn mac(projects: Vec<Project>, settings: Settings, cx: &mut TestAppContext) -> Fixture {
    cx.executor().allow_parking();
    let spec = FixtureSpec {
        projects,
        settings,
        ..FixtureSpec::default()
    };
    Fixture::build(spec, cx)
}

fn wanted(name: &str, remote: Option<&str>) -> ProjectIdentity {
    ProjectIdentity {
        name: name.into(),
        git_remote: remote.map(String::from),
    }
}

async fn ask(wanted: ProjectIdentity, by: AskedBy, cx: &TestAppContext) -> Offer {
    offer(&wanted, Some(by), &mut cx.to_async()).await
}

#[gpui::test]
async fn a_mac_with_the_project_offers_a_place(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let project = project(folder.path());
    let id = project.id.clone();
    let _mac = mac(vec![project], with_agent(), cx);
    // Its name differs on the other Mac; the repository is the same.
    let offer = ask(wanted("other", Some(REMOTE)), AskedBy::Agent, cx).await;
    assert_eq!(offer.refusal, None);
    assert_eq!(offer.project, Some(id));
    assert_eq!((offer.agent_sessions, offer.agent_limit), (0, 20));
    assert_eq!(offer.vitals, Measured::default(), "nothing measures here");
}

#[gpui::test]
async fn what_was_measured_goes_along(cx: &mut TestAppContext) {
    let _mac = mac(vec![], with_agent(), cx);
    cx.update(|cx| cx.set_global(Meter::new(std::sync::Arc::new(Fake))));
    let measured = ask(wanted("app", None), AskedBy::Agent, cx).await.vitals;
    assert_eq!(measured.load, Some(36.0));
    assert_eq!(measured.memory, Some(Memory::Warning));
    assert_eq!(measured.busy_percent, None, "one reading says nothing");
    assert_eq!(measured.free_disk, None);
    assert!(measured.cores.is_some());
}

#[gpui::test]
async fn it_says_that_the_project_is_not_there(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let _mac = mac(vec![project(folder.path())], with_agent(), cx);
    // The same name, but another repository.
    let other = wanted("app", Some("github.com/org/other"));
    let offer = ask(other, AskedBy::Agent, cx).await;
    assert_eq!(offer.project, None);
    assert_eq!(offer.refusal.as_deref(), Some("doesn't have this project"));
}

/// The reasons of the project itself. They hold no path, because that names
/// the user.
#[gpui::test]
async fn it_says_what_is_wrong_with_the_project(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().to_path_buf();
    let _mac = mac(vec![project(&path)], with_agent(), cx);
    let app = || wanted("app", Some(REMOTE));

    std::fs::write(path.join("new.txt"), "x").unwrap();
    let dirty = ask(app(), AskedBy::Agent, cx).await.refusal.unwrap();
    assert_eq!(dirty, "has uncommitted changes in the project");

    drop(folder);
    let gone = ask(app(), AskedBy::Agent, cx).await.refusal.unwrap();
    assert_eq!(gone, "no longer has the project's folder");
}

#[gpui::test]
async fn it_says_that_no_agent_is_set_up(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let settings = Settings {
        agents: vec![],
        ..Settings::default()
    };
    let _mac = mac(vec![project(folder.path())], settings, cx);
    let offer = ask(wanted("app", Some(REMOTE)), AskedBy::Agent, cx).await;
    let why = offer.refusal.unwrap();
    assert!(why.contains("no agent set up"), "{why}");
}

/// As for a create: the limits are for agents, not for the person.
#[gpui::test]
async fn the_limits_are_for_agents(cx: &mut TestAppContext) {
    for (max_depth, max_sessions, says) in [(1, 0, "limit of 0"), (0, 20, "no sessions for agents")]
    {
        let folder = tempfile::tempdir().unwrap();
        let mut settings = with_agent();
        settings.dispatch = crate::dispatch::admission::DispatchLimits {
            max_depth,
            max_sessions,
        };
        let _mac = mac(vec![project(folder.path())], settings, cx);
        let app = || wanted("app", Some(REMOTE));
        let why = ask(app(), AskedBy::Agent, cx).await.refusal.unwrap();
        assert!(why.contains(says), "{why}");
        assert_eq!(ask(app(), AskedBy::Person, cx).await.refusal, None);
    }
}

#[gpui::test]
async fn a_mac_that_stands_still_offers_nothing(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let _mac = mac(vec![project(folder.path())], with_agent(), cx);
    let app = || wanted("app", Some(REMOTE));
    cx.update(|cx| crate::freeze::watch::set_for_test(true, cx));
    let why = ask(app(), AskedBy::Agent, cx).await.refusal.unwrap();
    assert!(why.contains("stands still"), "{why}");
}

#[gpui::test]
async fn sessions_that_started_lately_are_counted(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut project = project(folder.path());
    project
        .loading_sessions
        .push(crate::project::LoadingSession {
            id: "l".into(),
            label: "L".into(),
            status: "Cloning".into(),
        });
    let now = SystemTime::now();
    for (id, age) in [("new", 10), ("old", SPAN.as_secs() + 10)] {
        let at = now - Duration::from_secs(age);
        let mut session = crate::session::Session::suspended_from_persisted(
            id.into(),
            id.into(),
            at,
            at,
            Duration::ZERO,
            None,
            crate::session::Orchestration::Nothing,
        );
        session.status = crate::session::SessionStatus::Running;
        project.sessions.push(session);
    }
    let _mac = mac(vec![project], with_agent(), cx);
    let offer = ask(wanted("app", Some(REMOTE)), AskedBy::Agent, cx).await;
    assert_eq!(offer.started_lately, 2, "the one starting and the new one");
}

/// A slow git doesn't hold up the answer.
#[gpui::test]
async fn waiting_ends_at_the_limit(cx: &mut TestAppContext) {
    let background = cx.executor();
    let quick = in_time(std::future::ready(Some("no")), &background).await;
    assert_eq!(quick, Some("no"));
    let clock = background.clone();
    let late = background
        .clone()
        .spawn(async move { in_time(std::future::pending(), &clock).await });
    background.run_until_parked();
    background.advance_clock(GIT_LIMIT);
    assert_eq!(late.await, None);
    assert!(GIT_LIMIT < crate::runner::ANSWER_LIMIT);
}
