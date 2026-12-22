//! What launch does with session folders before any window opens: finish the
//! DEV-1504 move, then decide which folders the sweep may trash (DEV-1631).
//!
//! The two belong together. A session is recorded in `state.json` or in one
//! of the per-workspace `state/<folder>.json` files (DEV-1506), and a folder
//! that moves without its record following looks abandoned to the sweep. So
//! both work from one strict read of every state file, and when that read, or
//! saving what the move changed, fails, nothing is trashed at this launch.
//!
//! A folder is listed for the sweep only when all of this holds:
//!
//! - no session in any state file records its path;
//! - its marker, branch and name match no session's id, whatever path that
//!   session records;
//! - it can be recognised as a session folder at all. Anything else someone
//!   put there is left alone.
//!
//! The list is made before a window can open, so a session created while the
//! sweep is still running is never on it.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use tracing::{info, warn};

use super::migrate::{self, Layout};
use crate::state::{self, PersistedState};

/// Where launch looks. Tests point every field at a temp dir.
pub struct Places {
    pub layout: Layout,
    /// `~/.allele/state.json`.
    pub state_json: PathBuf,
    /// `~/.allele/state`, the per-workspace state files.
    pub states_dir: PathBuf,
}

impl Places {
    /// The real locations; `None` without a home directory.
    pub fn installed() -> Option<Self> {
        Some(Self {
            layout: Layout::installed()?,
            state_json: crate::paths::state_file()?,
            states_dir: crate::paths::workspace_states_dir()?,
        })
    }
}

/// Move session folders to where they belong, record that in the state files
/// that hold them, and return the folders that are safe to trash.
///
/// `project_names` maps a project id to its name, and `in_use` says whether
/// something is running in a folder.
pub fn settle(
    places: &Places,
    project_names: &HashMap<String, String>,
    in_use: &mut dyn FnMut(&Path) -> bool,
) -> Vec<PathBuf> {
    let (files, mut states) = match read_states(places) {
        Ok(read) => read,
        Err(e) => {
            warn!("session folders: {e} — moving and sweeping nothing at this launch");
            return Vec::new();
        }
    };
    info!(
        "Loaded persisted state: {} sessions in {} file(s)",
        states.iter().map(|s| s.sessions.len()).sum::<usize>(),
        files.len()
    );

    let outcome = migrate::run(&places.layout, &mut states, project_names, in_use);
    let mut saved = true;
    for &i in &outcome.changed_states {
        if let Err(e) = states[i].save_to(&files[i]) {
            warn!(
                "session folders: could not save {} after moving: {e} — sweeping nothing at \
                 this launch",
                files[i].display()
            );
            saved = false;
        }
    }
    if !saved {
        return Vec::new();
    }
    abandoned_folders(&places.layout.new_root, &states)
}

/// Every state file with its contents, or why one could not be read. A file
/// read as empty would make each of its sessions' folders look abandoned, and
/// so would one that was damaged and set aside, at this launch or any earlier
/// one, until the user resolves it (DEV-1635).
fn read_states(places: &Places) -> Result<(Vec<PathBuf>, Vec<PersistedState>), String> {
    let copies = state::damaged::all_copies(&places.state_json, &places.states_dir)
        .map_err(|e| format!("could not look for damaged state files ({e})"))?;
    if let Some(copy) = copies.first() {
        return Err(format!(
            "{} is a damaged state file not yet resolved",
            copy.display()
        ));
    }
    let files = state::state_files(&places.state_json, &places.states_dir)
        .map_err(|e| format!("{} could not be read ({e})", places.states_dir.display()))?;
    let states = files
        .iter()
        .map(|f| PersistedState::try_load_from(f))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((files, states))
}

/// The first eight characters of a session id, which name its folder.
fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// `<sessions_root>/<project>/<folder>` directories that belong to no
/// session in `states`. When in doubt a folder is left out, and logged.
fn abandoned_folders(sessions_root: &Path, states: &[PersistedState]) -> Vec<PathBuf> {
    let referenced: HashSet<PathBuf> = states
        .iter()
        .flat_map(state::referenced_clone_paths)
        .collect();
    let live: HashSet<String> = states
        .iter()
        .flat_map(|s| &s.sessions)
        .map(|s| short(&s.id))
        .collect();

    let mut abandoned = Vec::new();
    for rel in migrate::clones_on_disk(sessions_root) {
        let folder = sessions_root.join(rel);
        let canonical = fs::canonicalize(&folder).unwrap_or_else(|_| folder.clone());
        if referenced.contains(&canonical) || referenced.contains(&folder) {
            continue;
        }
        match why_keep(&folder, &live) {
            Some(why) => info!("Orphan sweep: left {} — {why}", folder.display()),
            None => abandoned.push(folder),
        }
    }
    abandoned
}

/// Why a folder no session records must stay, or `None` when it is an
/// abandoned session folder.
fn why_keep(folder: &Path, live: &HashSet<String>) -> Option<String> {
    if let Err(e) = fs::read_to_string(folder.join(super::SESSION_MARKER)) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Some(format!("its session marker could not be read ({e})"));
        }
    }
    // The name is checked as well as the marker: either may be the one that
    // still names the session.
    let ids = [
        super::resolve_session_id_for_orphan(folder),
        super::session_id_from_folder_name(folder),
    ];
    if let Some(id) = ids.iter().flatten().find(|id| live.contains(&short(id))) {
        return Some(format!("it belongs to session {id}, recorded elsewhere"));
    }
    if ids.iter().all(Option::is_none) {
        return Some("it is not recognisable as a session folder".to_string());
    }
    None
}

// Gated by its own `#![cfg(test)]`, which the architecture tests read.
#[path = "launch_tests.rs"]
mod tests;
