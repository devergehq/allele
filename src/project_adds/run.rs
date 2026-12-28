//! One add, from "is it here already?" to a registered project. Blocking, on
//! a thread of its own.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{AddProject, Cloner, KnownProject, NewProject, ProjectHost};
use crate::dispatch::protocol::ProjectSummary;
use crate::git::clone::CloneProgress;
use crate::sync::address::CloneAddress;
use crate::sync::identity::{project_identity, resolve, shareable_remote, Candidate};
use crate::sync::ProjectIdentity;

/// Start of the name of a clone that is not complete. The number after it is
/// the process that makes it, so another Allele's clone is left alone.
const TEMPORARY: &str = ".allele-adding-";

/// Tells two clones of one process apart: two repositories can have the same
/// folder name.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// Returns the project, and whether it was here before.
pub(super) fn run(
    request: &AddProject,
    host: &dyn ProjectHost,
    cloner: &dyn Cloner,
    progress: &mut dyn FnMut(CloneProgress),
) -> Result<(ProjectSummary, bool), String> {
    let look = host.look()?;
    let address = &request.repository;
    let repository = address.repository();
    if let Some(project) = find(&look.projects, &request.name, &repository) {
        return Ok((project, true));
    }

    let name = address.folder_name();
    let folder = &look.folder;
    std::fs::create_dir_all(folder)
        .map_err(|e| format!("its folder for added projects can't be used: {e}"))?;
    let dest = folder.join(name);
    if dest.symlink_metadata().is_ok() {
        // Cloned before, and since removed from Allele or in a workspace that
        // is closed. Anything else with that name is not Allele's to touch.
        if remote_of(&dest).as_deref() != Some(repository.as_str()) {
            return Err(format!(
                "its folder for added projects already has \u{201c}{name}\u{201d}, and that \
                 isn't this repository"
            ));
        }
    } else {
        remove_leftovers(folder);
        let partial = Partial(folder.join(format!(
            "{TEMPORARY}{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        fetch(address, &partial.0, cloner, progress).map_err(|e| hide(&e, folder))?;
        std::fs::rename(&partial.0, &dest)
            .map_err(|e| format!("the finished clone could not be moved into place: {e}"))?;
    }

    let base_branch = request
        .base_branch
        .as_deref()
        .and_then(|branch| cloned_branch(&dest, branch));
    let project = host.register(NewProject {
        path: dest,
        git_remote: repository,
        base_branch,
    })?;
    Ok((project, false))
}

/// The project here that is this repository, matched as every project of two
/// Macs is ([`resolve`]). The remotes are read now: just after launch, the ones
/// kept in memory can still be missing.
fn find(projects: &[KnownProject], name: &str, repository: &str) -> Option<ProjectSummary> {
    let identities: Vec<ProjectIdentity> = projects
        .iter()
        .map(|p| ProjectIdentity {
            name: p.summary.name.clone(),
            // A folder that is not there now, say on a disk that is not
            // connected, is still what it was.
            git_remote: project_identity("", &p.source_path, &p.prefs)
                .git_remote
                .as_deref()
                .and_then(shareable_remote)
                .or_else(|| p.summary.git_remote.clone()),
        })
        .collect();
    let candidates: Vec<Candidate> = projects
        .iter()
        .zip(&identities)
        .map(|(p, identity)| Candidate {
            project_id: &p.summary.id,
            identity,
        })
        .collect();
    let wanted = ProjectIdentity {
        name: name.to_string(),
        git_remote: Some(repository.to_string()),
    };
    let id = resolve(&wanted, &candidates)?;
    let at = projects.iter().position(|p| p.summary.id == id)?;
    let mut found = projects[at].summary.clone();
    found.git_remote = identities[at].git_remote.clone();
    Some(found)
}

/// Clone over SSH, then over HTTPS. Nothing says which one this Mac is signed
/// in to, and trying takes seconds.
fn fetch(
    address: &CloneAddress,
    dest: &Path,
    cloner: &dyn Cloner,
    progress: &mut dyn FnMut(CloneProgress),
) -> Result<(), String> {
    let Err(ssh) = cloner.clone(&address.ssh_url(), dest, progress) else {
        return Ok(());
    };
    remove(dest)?;
    progress(CloneProgress::default());
    let Err(https) = cloner.clone(&address.https_url(), dest, progress) else {
        return Ok(());
    };
    Err(format!(
        "it can't clone the repository. SSH: {ssh} HTTPS: {https}"
    ))
}

/// A clone that is not complete. Removed unless it was renamed.
struct Partial(PathBuf);

impl Drop for Partial {
    fn drop(&mut self) {
        if let Err(e) = remove(&self.0) {
            tracing::warn!("{e}");
        }
    }
}

fn remove(folder: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(folder) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("an unfinished clone could not be removed: {e}"))
        }
        _ => Ok(()),
    }
}

/// Remove what an Allele that is no longer running left half cloned.
pub(crate) fn remove_leftovers(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid = name
            .to_str()
            .and_then(|n| n.strip_prefix(TEMPORARY))
            .and_then(|n| n.split('-').next())
            .and_then(|pid| pid.parse::<i32>().ok())
            .filter(|pid| *pid > 0);
        let Some(pid) = pid else { continue };
        if !process_runs(pid) {
            if let Err(e) = remove(&entry.path()) {
                tracing::warn!("{e}");
            }
        }
    }
}

fn process_runs(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    let there = unsafe { libc::kill(pid, 0) } == 0;
    // Not ours to signal means that it exists.
    there || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The comparable form of the remote of the repository at `path`, if it is
/// one. `origin`, because that is what a clone names it.
fn remote_of(path: &Path) -> Option<String> {
    // Git would otherwise answer for a repository around it.
    if !path.join(".git").exists() {
        return None;
    }
    crate::git::remote_url(path, "origin")
        .as_deref()
        .and_then(shareable_remote)
}

/// `branch` if the clone has it. One that was never pushed is not there, and
/// set anyway it would stop every new session.
fn cloned_branch(repo: &Path, branch: &str) -> Option<String> {
    crate::git::has_fetched_branch(repo, "origin", branch).then(|| branch.to_string())
}

/// Git can name the folder it writes to, which names this Mac's user.
fn hide(message: &str, folder: &Path) -> String {
    message.replace(&*folder.to_string_lossy(), "\u{2026}")
}
