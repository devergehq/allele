//! Adding a project to this Mac because a paired Mac asked (DEV-2030).
//!
//! ```text
//!   paired Mac ─ projects_add ─► control stream ─► ProjectAdds::ask
//!                                 (rights checked)     │ joins the clone of that
//!                                                      │ repository, or starts it
//!        ◄─ project_adding ────────────────────────────┤
//!        ◄─ project_add { cloning 42% } ───────────────┤ (own thread)
//!        ◄─ project_add { added | failed } ────────────┘
//! ```
//!
//! **One clone per repository.** [`ProjectAdds`] holds the adds that run, by
//! repository. Asking again, from any Mac and on any connection, follows the
//! one that runs. An add looks for the project first, so asking after it is
//! done returns the project that is there. A lost connection ends nothing.
//!
//! **Nothing half made.** The clone goes to a temporary folder beside its
//! place, and is renamed into it when it is complete ([`run`]).
//!
//! The request names a repository and never a folder: this Mac's own setting
//! decides that. Whether the other Mac may ask is decided in
//! [`crate::remote::control`].

pub(crate) mod app;
mod run;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::dispatch::protocol::ProjectSummary;
use crate::git::clone::CloneProgress;
use crate::repo_prefs::RepoPrefs;
use crate::sync::address::CloneAddress;

pub(crate) use run::remove_leftovers;

/// What a paired Mac asks for. A field this Mac doesn't know refuses the whole
/// request, so one that names a folder is told so instead of being ignored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddProject {
    pub repository: CloneAddress,
    /// The project's name on the Mac that asks. Only used to recognise a
    /// project that is already here.
    pub name: String,
    /// The branch new sessions start from there, if one is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
}

/// Where an add is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AddUpdate {
    Cloning {
        progress: CloneProgress,
    },
    /// The project is on this Mac. `already`: it was there before.
    Added {
        project: Box<ProjectSummary>,
        already: bool,
    },
    Failed {
        message: String,
    },
}

impl AddUpdate {
    pub fn is_final(&self) -> bool {
        !matches!(self, Self::Cloning { .. })
    }
}

/// A project here, and how to read which repository it is.
#[derive(Clone, Debug)]
pub struct KnownProject {
    pub summary: ProjectSummary,
    pub source_path: PathBuf,
    pub prefs: RepoPrefs,
}

/// What an add needs to know about this Mac before it starts.
#[derive(Clone, Debug)]
pub struct HostLook {
    pub projects: Vec<KnownProject>,
    /// Where added projects go.
    pub folder: PathBuf,
}

/// A complete clone, to become a project.
#[derive(Clone, Debug)]
pub struct NewProject {
    pub path: PathBuf,
    /// The form other Macs compare.
    pub git_remote: String,
    pub base_branch: Option<String>,
}

/// The running app, as an add sees it. Blocking.
pub trait ProjectHost: Send + Sync {
    fn look(&self) -> Result<HostLook, String>;
    fn register(&self, project: NewProject) -> Result<ProjectSummary, String>;
}

/// Copies a repository into a folder that doesn't exist yet.
pub trait Cloner: Send + Sync {
    fn clone(
        &self,
        url: &str,
        dest: &std::path::Path,
        progress: &mut dyn FnMut(CloneProgress),
    ) -> Result<(), String>;
}

/// The real one.
pub struct GitCloner;

impl Cloner for GitCloner {
    fn clone(
        &self,
        url: &str,
        dest: &std::path::Path,
        progress: &mut dyn FnMut(CloneProgress),
    ) -> Result<(), String> {
        crate::git::clone::clone(url, dest, crate::git::clone::CloneLimits::NETWORK, progress)
    }
}

type Running = Arc<Mutex<HashMap<String, watch::Receiver<AddUpdate>>>>;

/// The adds this Mac is doing. Cheap to clone.
#[derive(Clone)]
pub struct ProjectAdds {
    host: Arc<dyn ProjectHost>,
    cloner: Arc<dyn Cloner>,
    running: Running,
}

/// An add that was asked for: which repository, and where it is.
pub struct Asked {
    pub repository: String,
    pub updates: watch::Receiver<AddUpdate>,
}

impl ProjectAdds {
    pub fn new(host: Arc<dyn ProjectHost>, cloner: Arc<dyn Cloner>) -> Self {
        Self {
            host,
            cloner,
            running: Running::default(),
        }
    }

    /// Add a project, or follow the add of the same repository that already
    /// runs. Returns at once. `Err` is why the request can't be used.
    pub fn ask(&self, request: AddProject) -> Result<Asked, String> {
        request.repository.check().map_err(|e| e.to_string())?;
        let repository = request.repository.repository();
        // Looking and starting are one step, so two requests can't both start.
        let mut running = lock(&self.running);
        if let Some(updates) = running.get(&repository) {
            return Ok(Asked {
                repository,
                updates: updates.clone(),
            });
        }
        let (tx, updates) = watch::channel(AddUpdate::Cloning {
            progress: CloneProgress::default(),
        });
        running.insert(repository.clone(), updates.clone());
        drop(running);

        let job = Job {
            repository: repository.clone(),
            running: Arc::clone(&self.running),
            updates: tx,
        };
        let (host, cloner) = (Arc::clone(&self.host), Arc::clone(&self.cloner));
        let spawned = std::thread::Builder::new()
            .name("project-add".into())
            .spawn(move || {
                let end = run::run(&request, &*host, &*cloner, &mut |progress| {
                    job.updates.send_replace(AddUpdate::Cloning { progress });
                });
                job.finish(end);
            });
        // The closure, and the job with it, is dropped on an error, which ends
        // the add as failed.
        if let Err(e) = spawned {
            tracing::warn!("could not start adding a project: {e}");
        }
        Ok(Asked {
            repository,
            updates,
        })
    }
}

/// One running add. However it ends, it says so and makes room for the next.
struct Job {
    repository: String,
    running: Running,
    updates: watch::Sender<AddUpdate>,
}

impl Job {
    fn finish(self, end: Result<(ProjectSummary, bool), String>) {
        let end = match end {
            Ok((project, already)) => AddUpdate::Added {
                project: Box::new(project),
                already,
            },
            Err(message) => {
                tracing::info!("adding {} failed: {message}", self.repository);
                AddUpdate::Failed { message }
            }
        };
        // Out of the list first: whoever asks after the end starts a new add,
        // which finds the project if there is one.
        self.leave_list();
        self.updates.send_replace(end);
    }

    fn leave_list(&self) {
        let mut running = lock(&self.running);
        // The next add of this repository may have started already.
        let ours = running
            .get(&self.repository)
            .is_some_and(|updates| updates.same_channel(&self.updates.subscribe()));
        if ours {
            running.remove(&self.repository);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.leave_list();
        self.updates.send_if_modified(|update| {
            if update.is_final() {
                return false;
            }
            *update = AddUpdate::Failed {
                message: "adding the project stopped unexpectedly".to_string(),
            };
            true
        });
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// No app behind it, for services in tests.
#[cfg(test)]
impl ProjectAdds {
    pub fn unavailable() -> Self {
        struct Nobody;
        impl ProjectHost for Nobody {
            fn look(&self) -> Result<HostLook, String> {
                Err("no workspace is open in Allele".to_string())
            }
            fn register(&self, _: NewProject) -> Result<ProjectSummary, String> {
                Err("no workspace is open in Allele".to_string())
            }
        }
        Self::new(Arc::new(Nobody), Arc::new(GitCloner))
    }
}

// Test-only: the file gates itself with `#![cfg(test)]`.
pub(crate) mod tests;
