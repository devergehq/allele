//! The welcome window's Recent list (DEV-1506, W1).
//!
//! `~/.allele/recent-workspaces.json` holds the workspaces opened last, most
//! recent first, at most [`MAX`]. Each is named by its `workspace.toml`
//! path, which is what opening one needs; a workspace whose file has gone is
//! left out when the list is shown, and dropped the next time it is written.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::warn;

/// How many workspaces Recent holds.
pub const MAX: usize = 5;

/// One workspace in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Its `workspace.toml`.
    pub path: PathBuf,
    /// When it was last opened, in seconds since the Unix epoch.
    pub opened_at: u64,
}

/// The list, most recently opened first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    #[serde(default)]
    pub workspaces: Vec<Entry>,
}

impl Recent {
    /// Note that the workspace at `path` was opened at `opened_at`: it moves
    /// to the top, once, and the list keeps the newest [`MAX`].
    pub fn record(&mut self, path: &Path, opened_at: u64) {
        self.workspaces.retain(|e| e.path != path);
        self.workspaces.insert(
            0,
            Entry {
                path: path.to_path_buf(),
                opened_at,
            },
        );
        self.workspaces.truncate(MAX);
    }

    /// Drop workspaces whose file is gone. Returns whether any was dropped.
    pub fn prune_missing(&mut self) -> bool {
        let before = self.workspaces.len();
        self.workspaces.retain(|e| e.path.is_file());
        self.workspaces.len() != before
    }

    /// Read the list from `path`. A missing or unreadable file is an empty
    /// list: Recent is a convenience, never a reason to fail.
    pub fn load_from(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(mut recent) => {
                recent.workspaces.truncate(MAX);
                recent
            }
            Err(e) => {
                warn!(
                    "{} is not a Recent list ({e}); starting it again",
                    path.display()
                );
                Self::default()
            }
        }
    }

    /// Write the list to `path`, atomically.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// The installed list, under [`crate::paths::recent_workspaces_file`].
    pub fn load() -> Self {
        crate::paths::recent_workspaces_file()
            .map(|p| Self::load_from(&p))
            .unwrap_or_default()
    }

    /// Record `workspace` as opened now in the installed list.
    pub fn record_opened(workspace: &Path) {
        let Some(file) = crate::paths::recent_workspaces_file() else {
            return;
        };
        let mut recent = Self::load_from(&file);
        recent.prune_missing();
        recent.record(workspace, now_secs());
        if let Err(e) = recent.save_to(&file) {
            warn!("could not save {}: {e}", file.display());
        }
    }
}

/// Seconds since the Unix epoch, now.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(r: &Recent) -> Vec<String> {
        r.workspaces
            .iter()
            .map(|e| e.path.display().to_string())
            .collect()
    }

    #[test]
    fn the_last_opened_is_first_and_listed_once() {
        let mut r = Recent::default();
        r.record(Path::new("/a"), 1);
        r.record(Path::new("/b"), 2);
        r.record(Path::new("/a"), 3);
        assert_eq!(names(&r), ["/a", "/b"]);
        assert_eq!(r.workspaces[0].opened_at, 3);
    }

    #[test]
    fn it_holds_at_most_five() {
        let mut r = Recent::default();
        for i in 0..8 {
            r.record(Path::new(&format!("/w{i}")), i);
        }
        assert_eq!(names(&r), ["/w7", "/w6", "/w5", "/w4", "/w3"]);
    }

    #[test]
    fn it_round_trips_and_a_bad_file_is_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recent-workspaces.json");
        assert_eq!(Recent::load_from(&file), Recent::default(), "missing");

        let mut r = Recent::default();
        r.record(Path::new("/a/workspace.toml"), 7);
        r.save_to(&file).unwrap();
        assert_eq!(Recent::load_from(&file), r);

        std::fs::write(&file, "not json").unwrap();
        assert_eq!(Recent::load_from(&file), Recent::default());
    }

    #[test]
    fn workspaces_whose_file_is_gone_are_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().join("workspace.toml");
        std::fs::write(&here, "name = \"x\"\n").unwrap();
        let mut r = Recent::default();
        r.record(Path::new("/gone/workspace.toml"), 1);
        r.record(&here, 2);
        assert!(r.prune_missing());
        assert_eq!(r.workspaces.len(), 1);
        assert_eq!(r.workspaces[0].path, here);
    }
}
