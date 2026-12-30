//! What this Mac answers when another asks whether it can take a session.
#![cfg(test)]

use std::future::{pending, ready};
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
    assert!(!offer.unchecked, "there was nothing to check");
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
        // An Allele from before this doesn't say who asks.
        let unsaid = offer(&app(), None, &mut cx.to_async()).await;
        assert_eq!(unsaid.refusal, Some(why));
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
    // As for a create, a person doesn't have to wait.
    assert_eq!(ask(app(), AskedBy::Person, cx).await.refusal, None);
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
            archiving: false,
        });
    // One that was discarded, whose folder is still being put away.
    project
        .loading_sessions
        .push(crate::project::LoadingSession {
            id: "d".into(),
            label: "D (archiving)".into(),
            status: "Archiving".into(),
            archiving: true,
        });
    let now = SystemTime::now();
    let ago = |secs| now - Duration::from_secs(secs);
    let long = SPAN.as_secs() + 10;
    // Created long ago, all of them: what counts is when the agent started.
    for (id, launched) in [
        ("resumed", Some(ago(10))),
        ("working for long", Some(ago(long))),
        ("not resumed", None),
    ] {
        let mut session = crate::session::Session::suspended_from_persisted(
            id.into(),
            id.into(),
            ago(long),
            ago(long),
            Duration::ZERO,
            None,
            crate::session::Orchestration::Nothing,
        );
        session.status = SessionStatus::Running;
        session.launched_at = launched;
        project.sessions.push(session);
    }
    let _mac = mac(vec![project], with_agent(), cx);
    let offer = ask(wanted("app", Some(REMOTE)), AskedBy::Agent, cx).await;
    assert_eq!(
        offer.started_lately, 2,
        "the one starting and the resumed one"
    );
}

/// The same with the real resume and discard, which say what is counted.
#[gpui::test]
async fn resuming_counts_and_discarding_does_not(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut project = project(folder.path());
    let long_ago = SystemTime::now() - SPAN * 2;
    let session = Session::suspended_from_persisted(
        "s".into(),
        "S".into(),
        long_ago,
        long_ago,
        Duration::ZERO,
        Some(folder.path().to_path_buf()),
        crate::session::Orchestration::Nothing,
    );
    project.sessions.push(session);
    let mac = mac(vec![project], with_agent(), cx);
    let count =
        |cx: &mut TestAppContext| mac.update(cx, |state, _, _| started(state, SystemTime::now()));
    assert_eq!(count(cx), 0);
    let cursor = crate::actions::SessionCursor {
        project_idx: 0,
        session_idx: 0,
    };
    let resumed = mac.update(cx, |state, window, cx| {
        state.resume_session(cursor, crate::actions::ResumeMode::Background, window, cx)
    });
    assert!(resumed);
    assert_eq!(count(cx), 1);
    // Its folder is put away later, by a task that doesn't run here.
    let left = mac.update(cx, |state, window, cx| {
        // Not the project's own folder.
        state.projects[0].sessions[0].clone_path = Some("/nowhere/s".into());
        state.remove_session(cursor, window, cx);
        (
            state.projects[0].loading_sessions.len(),
            started(state, SystemTime::now()),
        )
    });
    assert_eq!(left, (1, 0));
}

/// Nobody at this Mac asked, so nothing of theirs is locked or changed.
#[gpui::test]
async fn an_offer_leaves_the_index_alone(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("file.txt");
    std::fs::write(&file, "x").unwrap();
    let project = project(folder.path());
    git(folder.path(), &["add", "file.txt"]);
    let file = std::fs::File::options().write(true).open(&file).unwrap();
    file.set_modified(SystemTime::now() - SPAN).unwrap();
    let index = || std::fs::read(folder.path().join(".git/index")).unwrap();
    let before = index();
    let _mac = mac(vec![project], with_agent(), cx);
    let why = ask(wanted("app", Some(REMOTE)), AskedBy::Agent, cx)
        .await
        .refusal;
    assert_eq!(
        why.as_deref(),
        Some("has uncommitted changes in the project")
    );
    assert!(index() == before);
}

/// A slow disk or a slow git doesn't hold up the answer, and both together
/// don't take twice as long.
#[gpui::test]
async fn waiting_ends_at_the_limit(cx: &mut TestAppContext) {
    let background = cx.executor();
    let quick = in_time(ready(1), ready(Some(2)), &background).await;
    assert_eq!(quick, (Some(1), Some(2)));
    // The test's clock runs ahead by itself, so what counts is how far.
    let start = background.now();
    let late = in_time(pending::<u8>(), pending::<Option<u8>>(), &background).await;
    assert_eq!(late, (None, None));
    assert_eq!(background.now() - start, LOOK_LIMIT);
    let known = in_time(pending::<u8>(), ready(Some(2)), &background).await;
    assert_eq!(known, (None, Some(2)), "what is known still goes out");
    assert!(LOOK_LIMIT < crate::runner::ANSWER_LIMIT);
}

/// However often another Mac asks, one git at a time looks at a project.
#[gpui::test]
fn questions_about_a_project_share_one_look(cx: &mut TestAppContext) {
    let looks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ask = |cx: &mut App| {
        let looks = looks.clone();
        follow("/app".into(), cx, move || {
            looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some("no")
        })
    };
    let count = || looks.load(std::sync::atomic::Ordering::SeqCst);
    let (first, second) = cx.update(|cx| (ask(cx), ask(cx)));
    assert_eq!(count(), 0, "git ran while the app waited");
    cx.run_until_parked();
    assert_eq!(count(), 1);
    assert_eq!(
        (*first.borrow(), *second.borrow()),
        (Some(Some("no")), Some(Some("no")))
    );
    // An answer is not kept: the next question looks again.
    let third = cx.update(ask);
    assert_eq!(*third.borrow(), None);
    cx.run_until_parked();
    assert_eq!(count(), 2);
}

/// Without a remote only the name can match, and it is there twice.
#[gpui::test]
async fn a_folder_open_in_two_windows_is_one_project(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let open = || {
        let mut project = project(folder.path());
        project.git_remote = None;
        vec![project]
    };
    let _one = mac(open(), with_agent(), cx);
    let _two = mac(open(), with_agent(), cx);
    assert_eq!(cx.update(|cx| crate::open_windows::states(cx).len()), 2);
    let offer = ask(wanted("app", None), AskedBy::Agent, cx).await;
    assert_eq!(offer.refusal, None);
}

#[gpui::test]
async fn the_last_ready_check_goes_along(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut project = project(folder.path());
    let checked = SystemTime::now() - Duration::from_secs(90);
    let checked = checked.duration_since(UNIX_EPOCH).unwrap();
    let readiness = Readiness {
        ready: false,
        reason: Some("no .env".into()),
        checked_at_ms: checked.as_millis() as u64,
    };
    project.readiness = Some(readiness.clone());
    let _mac = mac(vec![project], with_agent(), cx);
    let offer = ask(wanted("app", Some(REMOTE)), AskedBy::Agent, cx).await;
    assert_eq!(offer.readiness, Some(readiness));
    let ago = offer.checked_secs_ago.unwrap();
    assert!((90..150).contains(&ago), "{ago}");
}

#[gpui::test]
async fn sessions_that_agents_started_are_counted(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut project = project(folder.path());
    let by_agent = SessionOrigin::Dispatched {
        by_session_id: "lead".into(),
        by_label: "Lead".into(),
        depth: 1,
        chain: Vec::new(),
    };
    for (id, origin) in [("one", by_agent), ("two", SessionOrigin::Human)] {
        let mut session = Session::suspended_from_persisted(
            id.into(),
            id.into(),
            UNIX_EPOCH,
            UNIX_EPOCH,
            Duration::ZERO,
            None,
            crate::session::Orchestration::Nothing,
        );
        session.origin = origin;
        project.sessions.push(session);
    }
    let _mac = mac(vec![project], with_agent(), cx);
    let offer = ask(wanted("app", Some(REMOTE)), AskedBy::Agent, cx).await;
    assert_eq!(offer.agent_sessions, 1);
}

/// Whichever window is in front.
#[gpui::test]
async fn every_window_counts(cx: &mut TestAppContext) {
    let folders = [(); 2].map(|()| tempfile::tempdir().unwrap());
    let open = |at: usize| {
        let mut project = project(folders[at].path());
        project.name = format!("app-{at}");
        project.git_remote = None;
        let starting = crate::project::LoadingSession {
            id: format!("l-{at}"),
            label: "L".into(),
            status: "Cloning".into(),
            archiving: false,
        };
        project.loading_sessions.push(starting);
        vec![project]
    };
    let _one = mac(open(0), with_agent(), cx);
    let _two = mac(open(1), with_agent(), cx);
    for name in ["app-0", "app-1"] {
        let offer = ask(wanted(name, None), AskedBy::Agent, cx).await;
        assert_eq!((offer.refusal, offer.started_lately), (None, 2), "{name}");
    }
}

/// Git hangs, say. That is not the same as "would take one".
#[gpui::test]
async fn an_offer_says_when_the_project_was_not_checked(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let _mac = mac(vec![project(folder.path())], with_agent(), cx);
    let app = || wanted("app", Some(REMOTE));
    assert!(!ask(app(), AskedBy::Agent, cx).await.unchecked);

    let (_never, found) = watch::channel(None);
    let path = folder.path().to_path_buf();
    cx.update(|cx| cx.default_global::<Looking>().0.insert(path, found));
    let mut later = cx.to_async();
    let asked = cx
        .foreground_executor()
        .spawn(async move { offer(&app(), Some(AskedBy::Agent), &mut later).await });
    cx.run_until_parked();
    cx.executor().advance_clock(LOOK_LIMIT);
    let offer = asked.await;
    assert_eq!((offer.unchecked, offer.refusal), (true, None));
}
