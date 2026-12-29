//! Adding a project of this Mac to a paired one (DEV-2030), from New Session
//! or from the project's menu. Both queue a [`RemoteAdd`] and end up in
//! [`AppState::add_remote_project`].
//!
//! What is sent is which repository it is, never a folder or how this Mac
//! signs in. The other Mac answers at once and clones on its own;
//! [`crate::project_adds`] is its side.

use gpui::Context;
use tokio::sync::broadcast::error::RecvError;

use crate::app_state::AppState;
use crate::dispatch::protocol::{CreateRequest, ErrorCode, ProjectSummary, Request, Response};
use crate::git::clone::{CloneProgress, CloneStep};
use crate::project_adds::{AddProject, AddUpdate};
use crate::remote::follow::{CallError, HostAdd};
use crate::remote::{PeerId, RemoteService};
use crate::remote_sessions::{failure_text, RemoteCreate};
use crate::repo_prefs::RepoPrefs;
use crate::sync::address::CloneAddress;
use crate::sync::identity::project_identity;
use crate::sync::ProjectIdentity;

/// An add that was asked for in this window.
#[derive(Clone, Debug)]
pub(crate) struct RemoteAdd {
    pub peer: PeerId,
    pub host_name: String,
    /// The project here.
    pub project_id: String,
    /// The session to start there once it is added. Its `project` is filled in
    /// then: the project has no id on that Mac before.
    pub then: Option<CreateRequest>,
}

/// "downloading 42%", for the row that shows an add.
pub(crate) fn progress_text(progress: CloneProgress) -> String {
    let step = match progress.step {
        CloneStep::Starting => return "starting".to_string(),
        CloneStep::Downloading => "downloading",
        CloneStep::Unpacking => "unpacking",
        CloneStep::Writing => "writing files",
    };
    match progress.percent {
        Some(percent) => format!("{step} {percent}%"),
        None => step.to_string(),
    }
}

/// Ask `peer` to add a project and follow it to its end. The project there,
/// and whether it was there before; or what to tell the user.
pub(crate) async fn add(
    remote: &RemoteService,
    peer: PeerId,
    host: &str,
    request: AddProject,
    mut progress: impl FnMut(CloneProgress),
) -> Result<(ProjectSummary, bool), String> {
    // Before asking, or the first updates could be missed.
    let mut updates = remote.hosts().subscribe_adds();
    let answer = remote.call(peer, Request::ProjectsAdd(request)).await;
    let Ok(Response::ProjectAdding { repository: asked }) = answer else {
        return Err(refusal_text(host, &answer));
    };
    loop {
        let update = match updates.recv().await {
            Ok((from, update)) if from == peer => update,
            Ok(_) | Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => HostAdd::Lost,
        };
        match update {
            HostAdd::Update { repository, update } if repository == asked => match update {
                AddUpdate::Cloning { progress: now } => progress(now),
                AddUpdate::Added { project, already } => return Ok((*project, already)),
                AddUpdate::Failed { message } => {
                    return Err(format!("{host} couldn't add the project: {message}"))
                }
            },
            HostAdd::Update { .. } => {}
            HostAdd::Lost => return Err(lost_text(host)),
        }
    }
}

fn lost_text(host: &str) -> String {
    format!(
        "The connection to {host} was lost while it added the project. It may still finish \
         there. Ask again to see: it won't clone twice."
    )
}

/// What to say when the host didn't start.
pub(crate) fn refusal_text(host: &str, answer: &Result<Response, CallError>) -> String {
    match answer {
        Err(CallError::Dropped | CallError::TimedOut) => lost_text(host),
        Ok(Response::Error {
            code: ErrorCode::PermissionDenied,
            ..
        }) => format!(
            "{host} doesn't let this Mac add projects. In {host}'s Settings → Machines, turn \
             on control and \u{201c}Add projects\u{201d} for this Mac."
        ),
        // An Allele from before this can't read the request.
        Ok(Response::Error {
            code: ErrorCode::BadRequest,
            message,
        }) if message.contains("unknown variant") => {
            format!("Allele on {host} is too old to add projects. Update it there first.")
        }
        other => failure_text(host, None, other)
            .unwrap_or_else(|| format!("{host} sent an unexpected answer.")),
    }
}

impl AppState {
    pub(crate) fn add_remote_project(&mut self, add: RemoteAdd, cx: &mut Context<Self>) {
        let RemoteAdd {
            peer,
            host_name,
            project_id,
            then,
        } = add;
        let Some(project) = self.projects.iter().find(|p| p.id == project_id) else {
            return;
        };
        let (name, source) = (project.name.clone(), project.source_path.clone());
        let identity = project.identity();
        let prefs = RepoPrefs::for_project(&self.scope_settings(), &project.settings);
        if then.is_none() && self.remote_ui.is_adding(peer, &identity) {
            return;
        }
        let label = then.as_ref().map(|c| c.name.clone());
        let token = self
            .remote_ui
            .start_adding(peer, identity, &host_name, label);
        let remote = self.remote.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (project_name, base_branch) =
                (name.clone(), prefs.configured_base().map(str::to_string));
            // Read now, from Git: what is kept in memory is only for comparing.
            let request = cx
                .background_executor()
                .spawn(async move { request_for(project_name, &source, &prefs, base_branch) })
                .await;
            let end = match request {
                Ok(request) => {
                    add_with_progress(&remote, peer, &host_name, request, token, &this, cx).await
                }
                Err(why) => Err(why),
            };
            let _ = this.update(cx, |this, cx| {
                this.remote_ui.finish(token);
                match (end, then) {
                    (Err(why), _) => this.pull_warning = Some(why),
                    (Ok((project, _)), Some(request)) => this.create_remote_session(
                        RemoteCreate {
                            peer,
                            host_name,
                            project: ProjectIdentity {
                                name: project.name,
                                git_remote: project.git_remote,
                            },
                            request: CreateRequest {
                                project: project.id,
                                ..request
                            },
                        },
                        cx,
                    ),
                    (Ok((_, already)), None) => {
                        let is = if already { "is already" } else { "is now" };
                        this.sync_notice =
                            Some(format!("\u{201c}{name}\u{201d} {is} on {host_name}."));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

async fn add_with_progress(
    remote: &RemoteService,
    peer: PeerId,
    host: &str,
    request: AddProject,
    token: u64,
    this: &gpui::WeakEntity<AppState>,
    cx: &mut gpui::AsyncApp,
) -> Result<(ProjectSummary, bool), String> {
    add(remote, peer, host, request, |progress| {
        let _ = this.update(cx, |this, cx| {
            this.remote_ui.set_progress(token, progress);
            cx.notify();
        });
    })
    .await
}

/// What is sent about the project at `source`. Blocking: asks Git.
fn request_for(
    name: String,
    source: &std::path::Path,
    prefs: &RepoPrefs,
    base_branch: Option<String>,
) -> Result<AddProject, String> {
    let url = project_identity("", source, prefs)
        .git_remote
        .ok_or_else(|| {
            format!(
                "\u{201c}{name}\u{201d} has no remote repository, so another Mac can't clone it."
            )
        })?;
    let repository = CloneAddress::from_url(&url)
        .map_err(|e| format!("\u{201c}{name}\u{201d} can't be added to another Mac: {e}."))?;
    Ok(AddProject {
        repository,
        name,
        base_branch,
    })
}

// Test-only: the file gates itself with `#![cfg(test)]`.
#[path = "remote_adds_tests.rs"]
mod tests;
