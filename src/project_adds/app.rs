//! The running app's half of an add: what is here, and registering a finished
//! clone. Both need the foreground, so they are queued to a loop there.

use std::sync::{mpsc as std_mpsc, Arc};
use std::time::Duration;

use gpui::{App, AsyncApp, Context};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use super::{GitCloner, HostLook, KnownProject, NewProject, ProjectAdds, ProjectHost};
use crate::app_state::AppState;
use crate::dispatch::handler::project_summary;
use crate::dispatch::protocol::ProjectSummary;
use crate::project::Project;
use crate::repo_prefs::RepoPrefs;

/// Both calls are quick, so a wait this long means the app is stuck.
const ANSWER: Duration = Duration::from_secs(30);

enum Call {
    Look(std_mpsc::Sender<Result<HostLook, String>>),
    Register(NewProject, std_mpsc::Sender<Result<ProjectSummary, String>>),
}

struct Queue(UnboundedSender<Call>);

impl Queue {
    fn ask<T>(
        &self,
        call: impl FnOnce(std_mpsc::Sender<Result<T, String>>) -> Call,
    ) -> Result<T, String> {
        let (reply, answer) = std_mpsc::channel();
        self.0
            .send(call(reply))
            .map_err(|_| "Allele is shutting down".to_string())?;
        answer
            .recv_timeout(ANSWER)
            .map_err(|_| "Allele did not answer in time".to_string())?
    }
}

impl ProjectHost for Queue {
    fn look(&self) -> Result<HostLook, String> {
        self.ask(Call::Look)
    }

    fn register(&self, project: NewProject) -> Result<ProjectSummary, String> {
        self.ask(|reply| Call::Register(project, reply))
    }
}

/// Start answering, and remove what an earlier run left half cloned.
pub(crate) fn start(cx: &mut App, folder: Option<std::path::PathBuf>) -> ProjectAdds {
    if let Some(folder) = folder {
        cx.background_executor()
            .spawn(async move { super::remove_leftovers(&folder) })
            .detach();
    }
    let (tx, mut calls) = unbounded_channel();
    cx.spawn(async move |cx| {
        while let Some(call) = calls.recv().await {
            match call {
                Call::Look(reply) => {
                    let _ = reply.send(look(cx));
                }
                Call::Register(project, reply) => {
                    let _ = reply.send(register(project, cx));
                }
            }
        }
    })
    .detach();
    ProjectAdds::new(Arc::new(Queue(tx)), Arc::new(GitCloner))
}

fn no_window() -> String {
    "no workspace is open in Allele there".to_string()
}

fn look(cx: &mut AsyncApp) -> Result<HostLook, String> {
    let windows = cx.update(crate::open_windows::states);
    let mut projects = Vec::new();
    let mut folder = None;
    for window in windows {
        let _ = window.read_with(cx, |state, _| {
            projects.extend(state.known_projects());
            folder = folder
                .take()
                .or_else(|| state.user_settings.remote.resolved_projects_folder());
        });
    }
    let folder = folder.ok_or_else(no_window)?;
    Ok(HostLook { projects, folder })
}

fn register(project: NewProject, cx: &mut AsyncApp) -> Result<ProjectSummary, String> {
    cx.update(crate::open_windows::lead)
        .and_then(|window| {
            window
                .update(cx, |state, cx| state.register_added_project(project, cx))
                .ok()
        })
        .ok_or_else(no_window)
}

impl AppState {
    fn known_projects(&self) -> Vec<KnownProject> {
        let scope = self.scope_settings();
        self.projects
            .iter()
            .map(|p| KnownProject {
                summary: project_summary(p),
                source_path: p.source_path.clone(),
                prefs: RepoPrefs::for_project(&scope, &p.settings),
            })
            .collect()
    }

    /// Make a finished clone a project of this window. No session is started.
    pub(crate) fn register_added_project(
        &mut self,
        new: NewProject,
        cx: &mut Context<Self>,
    ) -> ProjectSummary {
        let mut project = Project::new(Project::name_from_path(&new.path), new.path);
        project.settings.default_branch = new.base_branch;
        // Known already, so the Mac that asked is told which repository this
        // is without waiting for `startup::project_remotes`.
        project.git_remote = Some(new.git_remote);
        let summary = project_summary(&project);
        self.projects.push(project);
        self.mark_settings_dirty();
        cx.notify();
        // Tells whoever is at this Mac when something is missing. The Mac that
        // asked for the project joins this check, or runs it again (DEV-2031).
        let _ = crate::ready::app::ask(&summary.id, cx);
        summary
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gpui::TestAppContext;

    use super::{NewProject, RepoPrefs};
    use crate::app_state::fixture::Fixture;
    use crate::dispatch::protocol::{ErrorCode, Request, Response};
    use crate::project_adds::tests::{request, URL};

    /// A finished clone is a project of the window at once, with what the
    /// other Mac needs to recognise it, and is saved.
    #[gpui::test]
    fn a_finished_clone_becomes_a_project(cx: &mut TestAppContext) {
        let fx = Fixture::new(cx);
        let before = fx.update(cx, |state, _, _| state.projects.len());
        let new = NewProject {
            path: PathBuf::from("/added/App"),
            git_remote: "github.com/org/app".into(),
            base_branch: Some("develop".into()),
        };
        let summary = fx.update(cx, |state, _, cx| state.register_added_project(new, cx));
        assert_eq!(summary.name, "App");
        assert_eq!(summary.git_remote.as_deref(), Some("github.com/org/app"));

        let known = fx.update(cx, |state, _, _| state.known_projects());
        assert_eq!(known.len(), before + 1);
        let added = known.last().expect("it is there");
        assert_eq!(added.summary, summary);
        assert_eq!(RepoPrefs::configured_base(&added.prefs), Some("develop"));

        fx.checkpoint(cx);
        let saved = fx.settings.snapshot().projects;
        assert!(saved.iter().any(|p| p.source_path.ends_with("added/App")));
    }

    /// D-4: adding a project is for a person. What an agent sends to
    /// `control.sock` gets here, and starts nothing.
    #[gpui::test]
    fn an_agents_request_is_refused(cx: &mut TestAppContext) {
        let fx = Fixture::new(cx);
        let before = fx.update(cx, |state, _, _| state.projects.len());
        let answer = fx.update(cx, |state, window, cx| {
            let ask = Request::ProjectsAdd(request(URL));
            crate::dispatch::handler::handle(ask, None, state, window, cx)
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
        let after = fx.update(cx, |state, _, _| state.projects.len());
        assert_eq!(after, before);
    }
}
