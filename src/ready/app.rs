//! The running app's half of a ready check: which project it is, keeping what
//! it found, and asking for one in this Mac's own window.

use std::path::{Path, PathBuf};
use std::sync::{mpsc as std_mpsc, Arc};
use std::time::Duration;

use gpui::{App, AsyncApp, Context, Global};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use super::{Readiness, ReadyChecks, ReadyHost, Subject, LIMIT};
use crate::app_state::AppState;

/// Finding a project is quick, so a wait this long means the app is stuck.
const ANSWER: Duration = Duration::from_secs(30);

enum Call {
    Look(String, std_mpsc::Sender<Result<Subject, String>>),
    /// Answered once it is kept: whoever asked can then read it there.
    Record(String, Option<Readiness>, std_mpsc::Sender<()>),
}

struct Queue(UnboundedSender<Call>);

impl ReadyHost for Queue {
    fn look(&self, project_id: &str) -> Result<Subject, String> {
        let (reply, answer) = std_mpsc::channel();
        self.0
            .send(Call::Look(project_id.to_string(), reply))
            .map_err(|_| "Allele is shutting down".to_string())?;
        answer
            .recv_timeout(ANSWER)
            .map_err(|_| "Allele did not answer in time".to_string())?
    }

    fn record(&self, project_id: &str, result: Option<Readiness>) {
        let (kept, done) = std_mpsc::channel();
        let call = Call::Record(project_id.to_string(), result, kept);
        if self.0.send(call).is_err() || done.recv_timeout(ANSWER).is_err() {
            tracing::warn!("the result of a ready check could not be kept");
        }
    }
}

/// The app's checks, for its windows.
struct Checks(ReadyChecks);

impl Global for Checks {}

/// Start answering.
pub(crate) fn start(cx: &mut App) -> ReadyChecks {
    start_with(cx, crate::paths::ready_output_dir())
}

fn start_with(cx: &mut App, output: Option<PathBuf>) -> ReadyChecks {
    let (tx, mut calls) = unbounded_channel();
    cx.spawn(async move |cx| {
        while let Some(call) = calls.recv().await {
            match call {
                Call::Look(id, reply) => {
                    let _ = reply.send(look(&id, cx));
                }
                Call::Record(id, result, kept) => {
                    record(&id, result, cx);
                    let _ = kept.send(());
                }
            }
        }
    })
    .detach();
    let checks = ReadyChecks::new(Arc::new(Queue(tx)), LIMIT, output);
    cx.set_global(Checks(checks.clone()));
    checks
}

fn look(project_id: &str, cx: &mut AsyncApp) -> Result<Subject, String> {
    cx.update(crate::open_windows::states)
        .into_iter()
        .find_map(|window| {
            window
                .read_with(cx, |state, _| state.ready_subject(project_id))
                .ok()
                .flatten()
        })
        .ok_or_else(|| "that project is no longer open in Allele there".to_string())
}

fn record(project_id: &str, result: Option<Readiness>, cx: &mut AsyncApp) {
    for window in cx.update(crate::open_windows::states) {
        let _ = window.update(cx, |state, cx| {
            state.record_readiness(project_id, result.clone(), cx);
        });
    }
}

/// The project at `path` in any window: its id, and what its last check found.
pub(crate) fn at_path(path: &Path, cx: &mut App) -> Option<(String, Option<Readiness>)> {
    crate::open_windows::states(cx)
        .into_iter()
        .filter_map(|window| window.upgrade())
        .find_map(|state| {
            let projects = &state.read(cx).projects;
            let project = projects.iter().find(|p| p.source_path == path)?;
            Some((project.id.clone(), project.readiness.clone()))
        })
}

/// Check a project of this Mac. `None` before the app has started its services.
pub(crate) fn ask(project_id: &str, cx: &App) -> Option<super::Asked> {
    cx.try_global::<Checks>().map(|c| c.0.ask(project_id))
}

/// "“App” is not ready on Studio: no .env file".
pub(crate) fn not_ready_text(project: &str, place: &str, why: &str) -> String {
    format!("\u{201c}{project}\u{201d} is not ready on {place}: {why}")
}

const HERE: &str = "this Mac";

impl AppState {
    fn ready_subject(&self, project_id: &str) -> Option<Subject> {
        let project = self.projects.iter().find(|p| p.id == project_id)?;
        Some(Subject {
            name: project.name.clone(),
            source_path: project.source_path.clone(),
            settings: project.settings.clone(),
        })
    }

    /// Keep what a check found, and show it when the project is not ready,
    /// whoever asked: the reason is about this Mac.
    pub(crate) fn record_readiness(
        &mut self,
        project_id: &str,
        result: Option<Readiness>,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.iter_mut().find(|p| p.id == project_id) else {
            return;
        };
        // The next check can end before this one's result gets here.
        let at = |r: &Option<Readiness>| r.as_ref().map(|r| r.checked_at_ms);
        if result.is_some() && at(&project.readiness) > at(&result) {
            return;
        }
        if let Some(why) = result.as_ref().and_then(Readiness::problem) {
            self.pull_warning = Some(not_ready_text(&project.name, HERE, why));
        }
        project.readiness = result;
        cx.notify();
    }

    /// "Check if Ready" in a project's menu.
    pub(crate) fn check_ready(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let Some(name) = self
            .projects
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| p.name.clone())
        else {
            return;
        };
        let Some(asked) = ask(project_id, cx) else {
            return;
        };
        let checking = format!("Checking whether \u{201c}{name}\u{201d} is ready\u{2026}");
        self.sync_notice = Some(checking.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let answer = asked.answer().await;
            let _ = this.update(cx, |this, cx| {
                let said = match answer {
                    Ok(Some(result)) if result.ready => {
                        Some(format!("\u{201c}{name}\u{201d} is ready on {HERE}."))
                    }
                    // `record_readiness` has shown the reason.
                    Ok(Some(_)) => None,
                    Ok(None) => Some(format!(
                        "\u{201c}{name}\u{201d} has no ready check. Set one in its project \
                         settings, or as \u{201c}ready\u{201d} in its allele.json."
                    )),
                    Err(why) => {
                        this.pull_warning = Some(format!(
                            "Allele couldn't check whether \u{201c}{name}\u{201d} is ready: {why}"
                        ));
                        None
                    }
                };
                // Another message may have taken the place meanwhile.
                if said.is_some() || this.sync_notice.as_deref() == Some(checking.as_str()) {
                    this.sync_notice = said;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::Readiness;
    use crate::app_state::fixture::Fixture;
    use crate::dispatch::handler::{handle, project_summary};
    use crate::dispatch::protocol::{ErrorCode, Request, Response};
    use crate::project::Project;

    fn found(reason: Option<&str>) -> Option<Readiness> {
        Some(Readiness {
            ready: reason.is_none(),
            reason: reason.map(Into::into),
            checked_at_ms: 7,
        })
    }

    /// R-9: the reason is shown on the Mac that ran the check, and is what
    /// paired Macs are told.
    #[gpui::test]
    fn a_failed_check_is_shown_and_told(cx: &mut TestAppContext) {
        let project = Project::new("App".into(), "/src/app".into());
        let id = project.id.clone();
        let fx = Fixture::with_projects(vec![project], cx);
        fx.update(cx, |state, _, cx| {
            state.record_readiness(&id, found(Some("no .env file")), cx);
            let shown = state.pull_warning.take().expect("a banner");
            assert!(
                shown.contains("App") && shown.contains("no .env file"),
                "{shown}"
            );
            let told = project_summary(&state.projects[0]).readiness;
            assert_eq!(told, found(Some("no .env file")));

            state.record_readiness(&id, found(None), cx);
            assert_eq!(state.pull_warning, None, "ready is no warning");
            let mut late = found(Some("from before"));
            if let Some(late) = &mut late {
                late.checked_at_ms = 6;
            }
            state.record_readiness(&id, late, cx);
            assert_eq!(state.projects[0].readiness, found(None), "newest wins");
            state.record_readiness(&id, None, cx);
            assert_eq!(state.projects[0].readiness, None, "the check was removed");
        });
    }

    /// The whole way: a project that is added is checked in its folder, and the
    /// reason is shown and kept. Then "Check if Ready" finds it repaired.
    #[gpui::test]
    fn an_added_project_is_checked_at_once(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().expect("a folder");
        let config = r#"{"ready": "test -e .env || { echo no .env file; exit 1; }"}"#;
        std::fs::write(dir.path().join("allele.json"), config).expect("write");
        let fx = Fixture::new(cx);
        let handle = fx.window;
        cx.update(|cx| {
            let state = handle.entity(cx).expect("the window's state");
            crate::open_windows::register(cx, handle, &state, None);
            super::start_with(cx, None);
        });
        let new = crate::project_adds::NewProject {
            path: dir.path().to_path_buf(),
            git_remote: "github.com/org/app".into(),
            base_branch: None,
        };
        let id = fx.update(cx, |state, _, cx| state.register_added_project(new, cx).id);
        let found = checked(&fx, cx, |r| !r.ready);
        assert_eq!(found.problem(), Some("no .env file"));
        let shown = fx.update(cx, |state, _, _| state.pull_warning.take());
        assert!(shown.is_some_and(|s| s.contains("no .env file")));

        std::fs::write(dir.path().join(".env"), "").expect("write");
        fx.update(cx, |state, _, cx| state.check_ready(&id, cx));
        checked(&fx, cx, |r| r.ready);
        // The answer comes after the result was kept.
        wait_for(&fx, cx, |state| {
            let said = state.sync_notice.as_deref()?;
            said.contains("is ready on this Mac").then_some(())
        });
    }

    /// Wait for a result like this on the last project.
    fn checked(
        fx: &Fixture,
        cx: &mut TestAppContext,
        like: impl Fn(&Readiness) -> bool,
    ) -> Readiness {
        wait_for(fx, cx, |state| {
            let found = state.projects.last()?.readiness.clone();
            found.filter(&like)
        })
    }

    fn wait_for<T>(
        fx: &Fixture,
        cx: &mut TestAppContext,
        look: impl Fn(&crate::app_state::AppState) -> Option<T>,
    ) -> T {
        let started = std::time::Instant::now();
        loop {
            cx.run_until_parked();
            if let Some(there) = fx.update(cx, |state, _, _| look(state)) {
                return there;
            }
            assert!(started.elapsed().as_secs() < 20, "it did not come");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// The check runs the project's own command outside any session, so an
    /// agent on `control.sock` can't ask for one. Creating with `auto` starts
    /// one if the last is over an hour old (`runner::auto`).
    #[gpui::test]
    fn an_agents_request_is_refused(cx: &mut TestAppContext) {
        let fx = Fixture::new(cx);
        let answer = fx.update(cx, |state, window, cx| {
            let project = "p".to_string();
            handle(Request::ProjectsCheck { project }, None, state, window, cx)
        });
        assert!(
            matches!(
                answer,
                Response::Error {
                    code: ErrorCode::PermissionDenied,
                    ..
                }
            ),
            "{answer:?}"
        );
    }
}
