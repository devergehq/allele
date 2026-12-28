//! The scratch folder Claude Code gives a session (DEV-1903).
//!
//! It lies outside the workspace, so discarding a session leaves it behind.
//! Its build folders go on discard; the rest may be worth keeping (reports,
//! pictures), so it stays as long as the session's archive.
//!
//! Claude Code documents neither the place nor the name. The name comes from
//! the conversation's id, so a folder found here belongs to that session. Should
//! Claude Code change it, nothing is found and nothing is deleted.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tracing::{info, warn};

use super::build_folders;

/// How deep in the scratch folder copies of an app are looked for.
const DEPTH: usize = 3;

/// The scratch folders of this Mac's sessions.
pub fn root() -> Option<PathBuf> {
    let settings = dirs::home_dir()
        .and_then(|home| std::fs::read(home.join(".claude/settings.json")).ok())
        .unwrap_or_default();
    // SAFETY: getuid never fails.
    let user = unsafe { libc::getuid() };
    root_from(&settings, std::env::var_os("CLAUDE_CODE_TMPDIR"), user)
}

/// Claude Code's settings win over the environment it is started in.
fn root_from(settings: &[u8], env: Option<std::ffi::OsString>, user: u32) -> Option<PathBuf> {
    let set = serde_json::from_slice::<serde_json::Value>(settings)
        .ok()
        .and_then(|s| Some(PathBuf::from(s["env"]["CLAUDE_CODE_TMPDIR"].as_str()?)));
    let base = set
        .or(env.map(PathBuf::from))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from("/private/tmp"));
    base.is_absolute()
        .then(|| base.join(format!("claude-{user}")).join("s"))
}

/// The folder of the session `id` in `root`, if it has one.
pub fn folder(root: &Path, id: &str) -> Option<PathBuf> {
    uuid::Uuid::parse_str(id).ok()?;
    let folder = root.join(name(id));
    // A link would lead somewhere else.
    std::fs::symlink_metadata(&folder)
        .is_ok_and(|m| m.is_dir())
        .then_some(folder)
}

/// What Claude Code calls the folder of the conversation `id`.
pub(crate) fn name(id: &str) -> String {
    let hash = Sha256::digest(id.as_bytes());
    let number = hash[..8].iter().fold(0u64, |n, b| n << 8 | u64::from(*b));
    format!("{:012}", number % 1_000_000_000_000)
}

/// The build folders of the app copies in the scratch folder `scratch`,
/// inside and outside it. `source` is the project's own checkout. For a copy
/// of another project only the inside ones count: a folder elsewhere may be
/// shared with checkouts nobody asked about.
pub fn build_folders_in(
    scratch: &Path,
    source: &Path,
    ask: impl Fn(&Path) -> Option<build_folders::Workspace>,
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut look_in = vec![(scratch.to_path_buf(), 0)];
    while let Some((dir, depth)) = look_in.pop() {
        if dir.join("Cargo.toml").is_file() || dir.join(".git").exists() {
            let same = same_project(&dir, source);
            for folder in build_folders::of_copy(&dir, source, &ask) {
                if (same || folder.starts_with(scratch)) && !found.contains(&folder) {
                    found.push(folder);
                }
            }
            continue;
        }
        if depth == DEPTH {
            continue;
        }
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            // Not through links.
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                look_in.push((entry.path(), depth + 1));
            }
        }
    }
    found
}

/// Whether the repository `copy` began with a commit that `source` has.
fn same_project(copy: &Path, source: &Path) -> bool {
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    // Without this, git would answer for a repository further up.
    if !copy.join(".git").exists() {
        return false;
    }
    git(copy, &["rev-list", "--max-parents=0", "HEAD"]).is_some_and(|first| {
        first
            .lines()
            .any(|c| git(source, &["cat-file", "-e", &format!("{c}^{{commit}}")]).is_some())
    })
}

/// Remove the scratch folders of `ids`, whose archives are gone. One that a
/// program works in stays. Returns how many went.
pub fn remove(root: &Path, ids: &[String], mut in_use: impl FnMut(&Path) -> bool) -> usize {
    let mut removed = 0;
    for id in ids {
        let Some(folder) = folder(root, id) else {
            continue;
        };
        if in_use(&folder) {
            info!("Kept the scratch folder {}: in use", folder.display());
            continue;
        }
        match super::remove_tree_paced(&folder) {
            Ok(()) => {
                info!(
                    "Deleted the scratch folder {} with archive {id}",
                    folder.display()
                );
                removed += 1;
            }
            Err(e) => warn!(
                "Could not delete the scratch folder {}: {e}",
                folder.display()
            ),
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const ID: &str = "1c564b98-846d-46b6-a259-4a42d6a6c766";

    #[test]
    fn the_place_comes_from_claudes_settings_then_the_environment() {
        let set = br#"{"env":{"CLAUDE_CODE_TMPDIR":"/Volumes/Big/claude"}}"#;
        let from =
            |settings: &[u8], env: Option<&str>| root_from(settings, env.map(Into::into), 501);
        let at = |p: &str| Some(PathBuf::from(p));
        assert_eq!(
            from(set, Some("/x")),
            at("/Volumes/Big/claude/claude-501/s")
        );
        assert_eq!(from(b"{}", Some("/x")), at("/x/claude-501/s"));
        assert_eq!(from(b"not json", None), at("/private/tmp/claude-501/s"));
        assert_eq!(from(b"{}", Some("relative")), None);
    }

    #[test]
    fn a_session_has_the_folder_named_after_its_id() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(folder(root.path(), ID), None, "none there");
        // As Claude Code named it.
        let own = root.path().join("021714146509");
        fs::create_dir(&own).unwrap();
        assert_eq!(folder(root.path(), ID), Some(own.clone()));
        fs::create_dir(root.path().join(name("not an id"))).unwrap();
        assert_eq!(folder(root.path(), "not an id"), None);
        fs::remove_dir(&own).unwrap();
        std::os::unix::fs::symlink(root.path(), &own).unwrap();
        assert_eq!(folder(root.path(), ID), None, "a link");
    }

    #[test]
    fn only_the_folders_of_deleted_archives_go() {
        let root = tempfile::tempdir().unwrap();
        let own = root.path().join("021714146509");
        let other = root.path().join("000000000001");
        for dir in [&own, &other] {
            fs::create_dir_all(dir.join("scratchpad")).unwrap();
        }
        let ids = [ID.to_string()];
        assert_eq!(remove(root.path(), &ids, |_| true), 0);
        assert!(own.exists(), "in use");
        assert_eq!(remove(root.path(), &ids, |_| false), 1);
        assert!(!own.exists());
        assert!(other.exists());
    }

    /// A repository with one commit of its own.
    fn project(dir: &Path, name: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("Cargo.toml"), name).unwrap();
        git(dir, &["init", "-q"]);
        git(dir, &["add", "-A"]);
        let who = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ];
        git(dir, &[&who[..], &["commit", "-qm", name]].concat());
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    #[test]
    fn a_shared_folder_of_another_project_is_not_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, scratch) = (tmp.path().join("source"), tmp.path().join("scratch"));
        let pad = scratch.join("scratchpad");
        project(&source, "ours");
        fs::create_dir_all(pad.join("next")).unwrap();
        fs::create_dir_all(pad.join("report")).unwrap();
        let ours = pad.join("next/app");
        git(
            tmp.path(),
            &[
                "clone",
                "-q",
                source.to_str().unwrap(),
                ours.to_str().unwrap(),
            ],
        );
        let other = pad.join("other");
        project(&other, "theirs");
        let builds = tmp.path().join("builds");
        let shared = builds.join("shared");
        let mut found = build_folders_in(&scratch, &source, |dir| {
            let folders = if dir == source {
                vec![source.join("target"), shared.clone()]
            } else {
                assert!(dir == ours || dir == other, "{dir:?}");
                let elsewhere = builds.join(dir.file_name().unwrap());
                vec![dir.join("target"), elsewhere, shared.clone()]
            };
            Some(build_folders::Workspace {
                members: vec![dir.to_path_buf()],
                folders,
            })
        });
        found.sort();
        let mut expected = [
            ours.join("target"),
            builds.join("app"),
            other.join("target"),
        ];
        expected.sort();
        assert_eq!(found, expected);
    }
}
