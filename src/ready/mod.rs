//! Is a project ready to work on, on this Mac? (DEV-2031)
//!
//! ```text
//!   project added ─┐
//!   `auto` asks ───┤
//!   the user asks ─┼─► ReadyChecks::ask ─► `ready` in the source copy ([`run`])
//!   a paired Mac ──┘    │ joins the check                │ own thread, 60 s
//!   (control stream)    │ that runs                      ▼
//!        ◄──────────────┴──── Readiness { ready, reason, checked_at_ms }
//! ```
//!
//! Only the project knows what it needs. Allele runs its optional `ready`
//! command and passes its answer on: exit code 0 is ready, and otherwise the
//! last line of its output is the reason. Allele names and checks no tool.
//!
//! **What can't be checked is not ready.** A command that can't be started, that
//! hangs, or an `allele.json` that can't be read gives a reason and never a
//! pass. A project without the command has no result at all.
//!
//! **The output stays here.** It can hold secrets, so other Macs get the reason
//! only. The end of it is in a file only this user can read
//! ([`output_file`]), replaced at each check.

pub(crate) mod app;
mod run;

use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::config::{resolve_script_command, substitute, ProjectConfig, ProjectEnv};
use crate::settings::ProjectSettings;

/// A check that runs longer is stopped, and counts as not ready.
pub(crate) const LIMIT: Duration = Duration::from_secs(60);

/// What a check found, and when. This is all another Mac is told.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Readiness {
    pub ready: bool,
    /// Why not, in one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub checked_at_ms: u64,
}

impl Readiness {
    /// Why it is not ready. `None` when it is.
    pub(crate) fn problem(&self) -> Option<&str> {
        (!self.ready).then(|| self.reason.as_deref().unwrap_or("it gave no reason"))
    }

    /// "5m ago".
    pub(crate) fn when(&self) -> String {
        crate::decisions::ago(self.checked_at_ms / 1000)
    }
}

/// The project a check is about.
#[derive(Clone, Debug)]
pub struct Subject {
    pub name: String,
    pub source_path: PathBuf,
    pub settings: ProjectSettings,
}

/// The running app, as a check sees it. Blocking.
pub trait ReadyHost: Send + Sync {
    fn look(&self, project_id: &str) -> Result<Subject, String>;
    /// Keep the result. `None`: the project has no check.
    fn record(&self, project_id: &str, result: Option<Readiness>);
}

/// A finished check. `Ok(None)`: the project has none. `Err`: there is no such
/// project, or the app can't say.
pub type Answer = Result<Option<Readiness>, String>;

/// How a check ends, for whoever asked. Dropping it stops nothing.
pub struct Asked(watch::Receiver<Option<Answer>>);

impl Asked {
    pub async fn answer(mut self) -> Answer {
        match self.0.wait_for(Option::is_some).await {
            Ok(end) => end.clone().unwrap_or_else(|| Err(stopped())),
            Err(_) => Err(stopped()),
        }
    }
}

fn stopped() -> String {
    "the check stopped unexpectedly".to_string()
}

type Running = Arc<Mutex<HashMap<String, watch::Receiver<Option<Answer>>>>>;

/// The checks this Mac is running, one per project. Cheap to clone.
#[derive(Clone)]
pub struct ReadyChecks {
    host: Arc<dyn ReadyHost>,
    limit: Duration,
    /// Where the output is kept, if anywhere.
    folder: Option<PathBuf>,
    running: Running,
}

impl ReadyChecks {
    pub fn new(host: Arc<dyn ReadyHost>, limit: Duration, folder: Option<PathBuf>) -> Self {
        Self {
            host,
            limit,
            folder,
            running: Running::default(),
        }
    }

    /// Check a project, or follow the check of it that already runs. Returns at
    /// once.
    pub fn ask(&self, project_id: &str) -> Asked {
        // Looking and starting are one step, so two requests can't both start.
        let mut running = lock(&self.running);
        if let Some(end) = running.get(project_id) {
            return Asked(end.clone());
        }
        let (tx, end) = watch::channel(None);
        running.insert(project_id.to_string(), end.clone());
        drop(running);

        let job = Job {
            project_id: project_id.to_string(),
            running: Arc::clone(&self.running),
            end: tx,
        };
        let (host, limit) = (Arc::clone(&self.host), self.limit);
        let folder = self.folder.clone();
        let spawned = std::thread::Builder::new()
            .name("ready-check".into())
            .spawn(move || {
                let answer = host.look(&job.project_id).map(|subject| {
                    let output = folder.and_then(|f| output_file(&f, &job.project_id));
                    let result = check(&subject, limit, output.as_deref());
                    // Before anyone can see it: asking again after that has to
                    // run a new check, not follow this one.
                    job.leave_list();
                    host.record(&job.project_id, result.clone());
                    result
                });
                job.finish(answer);
            });
        // The job is dropped with the closure on an error, which ends the check.
        if let Err(e) = spawned {
            tracing::warn!("could not start a ready check: {e}");
        }
        Asked(end)
    }
}

/// One running check. However it ends, it says so and makes room for the next.
struct Job {
    project_id: String,
    running: Running,
    end: watch::Sender<Option<Answer>>,
}

impl Job {
    fn finish(&self, answer: Answer) {
        self.leave_list();
        self.end.send_if_modified(|end| {
            let first = end.is_none();
            if first {
                *end = Some(answer);
            }
            first
        });
    }

    fn leave_list(&self) {
        let mut running = lock(&self.running);
        // The next check of this project may have started already.
        let ours = running
            .get(&self.project_id)
            .is_some_and(|end| end.same_channel(&self.end.subscribe()));
        if ours {
            running.remove(&self.project_id);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.finish(Err(stopped()));
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run a project's check. `None` when it has none. Blocking.
fn check(subject: &Subject, limit: Duration, output: Option<&Path>) -> Option<Readiness> {
    // It would be taken for this check's.
    if let Some(old) = output {
        let _ = std::fs::remove_file(old);
    }
    let found = match plan(subject) {
        Ok(None) => return None,
        Ok(Some((command, env))) => run::run(&command, &subject.source_path, env, limit),
        Err(why) => Err(why),
    };
    let reason = match found {
        Ok(ran) => {
            if let Some(Err(e)) = output.map(|path| keep_output(path, &ran.output)) {
                tracing::warn!("could not keep the output of a ready check: {e}");
            }
            ran.problem(limit)
        }
        Err(why) => Some(why),
    };
    Some(Readiness {
        ready: reason.is_none(),
        reason,
        checked_at_ms: crate::status_feed::host::unix_ms(SystemTime::now()),
    })
}

type Planned = (String, Vec<(String, String)>);

/// The command and its environment, or `None` without one. `Err` is why this
/// can't be known.
///
/// Field by field, as for `env` (DEV-488): a `ready` in `allele.json` wins, and
/// one that is not there falls back to the project's settings. A file that sets
/// only drawer terminals must not silently switch the check off.
fn plan(subject: &Subject) -> Result<Option<Planned>, String> {
    let source = &subject.source_path;
    if !source.is_dir() {
        return Err("the project's folder is missing".to_string());
    }
    let config = ProjectConfig::try_load(source)?;
    let set = |command: &Option<String>| {
        let command = command.as_deref().unwrap_or_default().trim();
        (!command.is_empty()).then(|| command.to_string())
    };
    let command = match config.as_ref().and_then(|c| set(&c.ready)) {
        // It belongs to the repository, so it is relative to that. The scripts
        // folder `startup` uses is empty on a Mac that only cloned it.
        Some(command) => command,
        None => match set(&subject.settings.ready) {
            Some(command) => resolve_script_command(&command, &subject.name),
            None => return Ok(None),
        },
    };
    let mut env = ProjectEnv::pick(config.as_ref(), &subject.settings).materialise(
        None,
        source,
        std::env::var("PATH").ok().as_deref(),
    );
    crate::paths::overlay_child_home(&mut env);
    Ok(Some((substitute(&command, None, source), env)))
}

/// Where a project's output is kept. `None` for an id that is no plain file
/// name.
pub(crate) fn output_file(folder: &Path, project_id: &str) -> Option<PathBuf> {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    (!project_id.is_empty() && project_id.chars().all(plain))
        .then(|| folder.join(format!("{project_id}.log")))
}

/// The older one is gone by now, so the mode is always this one.
fn keep_output(path: &Path, output: &[u8]) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(output)
}

/// Remove what a removed project's last check left.
pub(crate) fn forget_output(project_id: &str) {
    if let Some(path) = crate::paths::ready_output_dir().and_then(|f| output_file(&f, project_id)) {
        let _ = std::fs::remove_file(path);
    }
}

/// No app behind it, for services in tests.
#[cfg(test)]
impl ReadyChecks {
    pub fn unavailable() -> Self {
        struct Nobody;
        impl ReadyHost for Nobody {
            fn look(&self, _: &str) -> Result<Subject, String> {
                Err("no workspace is open in Allele".to_string())
            }
            fn record(&self, _: &str, _: Option<Readiness>) {}
        }
        Self::new(Arc::new(Nobody), LIMIT, None)
    }
}

// Test-only: the file gates itself with `#![cfg(test)]`.
pub(crate) mod tests;
