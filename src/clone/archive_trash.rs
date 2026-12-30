//! Finding and removing the trash entries that belong to an archived session
//! (DEV-1473).
//!
//! Discarding a session archives its work as a ref in the canonical repo and
//! moves its workspace into `~/.allele/trash/` (see [`super::trash_clone`]).
//! Restore only ever reads the ref, so once the user deletes the archive the
//! trash copy has no remaining purpose. **Delete archive** and **Delete all
//! archives** use this module to remove it then, instead of leaving it on
//! disk until the TTL purge.
//!
//! A trash entry is named by [`super::move_into_trash`] as
//! `<project>-<clone>-<epoch>`, with a `-<n>` counter on a same-second
//! collision. `<clone>` is the session id's first eight characters, or
//! `<id8>-alt` when that directory was already taken. Nothing else is stored
//! about the entry, so the name is the only link back to its session.

use std::path::{Path, PathBuf};
use tracing::{info, warn};

/// The workspace directory name a session's clone was created under: its
/// id's first eight characters (see [`super::create_session_clone`]).
fn short_id(session_id: &str) -> String {
    session_id.chars().take(8).collect()
}

/// Whether trash entry `name` is a workspace of `session_id` from
/// `project_name`.
///
/// The match is exact on everything but the timestamp: `<project>-<id8>-`,
/// then an optional `alt-`, then the epoch digits and an optional `-<digits>`
/// counter. Anything else — another project whose name merely starts the
/// same way, another session sharing a prefix, a stray file — is not a match.
pub fn is_session_trash_entry(name: &str, project_name: &str, session_id: &str) -> bool {
    let id8 = short_id(session_id);
    if project_name.is_empty() || id8.is_empty() {
        return false;
    }
    let Some(rest) = name
        .strip_prefix(project_name)
        .and_then(|r| r.strip_prefix('-'))
        .and_then(|r| r.strip_prefix(id8.as_str()))
        .and_then(|r| r.strip_prefix('-'))
    else {
        return false;
    };
    let rest = rest.strip_prefix("alt-").unwrap_or(rest);
    let mut parts = rest.split('-');
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(epoch), None, None) => all_digits(epoch),
        (Some(epoch), Some(counter), None) => all_digits(epoch) && all_digits(counter),
        _ => false,
    }
}

/// Every entry directly inside `trash_dir` that belongs to `session_id` of
/// `project_name`. A missing or unreadable `trash_dir` yields none.
pub fn session_trash_entries(
    trash_dir: &Path,
    project_name: &str,
    session_id: &str,
) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(trash_dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = read
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| is_session_trash_entry(n, project_name, session_id))
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// Remove the trash entries of each session in `session_ids` from
/// `trash_dir`. Blocking, paced I/O — call it off the UI thread.
///
/// Returns how many entries were removed. A failure is logged and skipped:
/// it must never undo or block the archive-ref deletion that preceded it,
/// and the TTL purge still collects whatever is left.
pub fn remove_session_trash_in(
    trash_dir: &Path,
    project_name: &str,
    session_ids: &[String],
) -> usize {
    let mut removed = 0usize;
    for session_id in session_ids {
        for entry in session_trash_entries(trash_dir, project_name, session_id) {
            match remove_entry(&entry) {
                Ok(()) => {
                    info!(
                        "Deleted trash entry {} with archive {session_id}",
                        entry.display()
                    );
                    removed += 1;
                }
                Err(e) => warn!(
                    "Could not delete trash entry {} for archive {session_id}: {e}",
                    entry.display()
                ),
            }
        }
    }
    removed
}

/// [`remove_session_trash_in`] against `~/.allele/trash`. Does not create the
/// trash directory when it is absent.
pub fn remove_session_trash(project_name: &str, session_ids: &[String]) -> usize {
    match crate::paths::trash_root() {
        Some(trash_dir) => remove_session_trash_in(&trash_dir, project_name, session_ids),
        None => {
            warn!("Could not locate the trash directory; archive trash left for the TTL purge");
            0
        }
    }
}

/// Remove one trash entry. A symlink or file is unlinked, never followed; a
/// directory is removed paced. The discard-time strip or the TTL purge may be
/// deleting inside the same entry at the same moment, so an entry that is
/// already gone counts as removed, and a walk that lost a race is retried
/// once.
pub(super) fn remove_entry(entry: &Path) -> std::io::Result<()> {
    let first = match std::fs::symlink_metadata(entry) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(meta) if !meta.is_dir() => std::fs::remove_file(entry),
        Ok(_) => super::remove_tree_paced(entry),
    };
    match first {
        Ok(()) => Ok(()),
        Err(_) if std::fs::symlink_metadata(entry).is_err() => Ok(()),
        Err(_) => super::remove_tree_paced(entry),
    }
}

// --- Strip on discard: keep only what git cannot restore ----------------------

/// Dependency folders removed from a fully archived trash copy on top of the
/// cleanup list. Restore re-clones canonical, so it gets these from there.
/// `node_modules` goes at any depth (monorepo packages each have one);
/// `vendor` only at the top, where Composer and Bundler put it — a nested
/// `vendor` is as likely to be someone's own code as a dependency cache.
const DEPENDENCY_DIR_ANY_DEPTH: &str = "node_modules";
const DEPENDENCY_DIRS_TOP_LEVEL: &[&str] = &["vendor"];

/// What [`strip_to_ignored`] did to a trash entry.
#[derive(Debug, PartialEq, Eq)]
pub enum StripOutcome {
    /// The archive covers the worktree: git-held files, the cleanup paths
    /// and dependency folders were removed. `files` counts the git-held
    /// files deleted.
    StrippedToIgnored { files: usize },
    /// The archive could not be shown to cover the worktree, so only the
    /// cleanup paths were removed and everything else was kept. Carries why.
    KeptFull(String),
}

/// Strip a discarded workspace's trash `entry` down to the files git does
/// not hold — `.env`, local databases and the like (DEV-1473).
///
/// Discard archives the session as `refs/allele/archive/<session_id>` in
/// `canonical`, and restore re-clones canonical and checks that ref out, so
/// tracked files, untracked non-ignored files and dependency folders in the
/// trash copy are duplicates. Before deleting any of them this re-proves,
/// inside the entry itself, that the archive covers it
/// ([`crate::git::archive_covers_worktree`]): a clean worktree whose `HEAD`
/// is the archived commit. If that cannot be shown, only `cleanup` (the
/// merged `session_cleanup_paths`, which discard has always stripped) is
/// removed and the rest is kept whole.
///
/// What is never removed:
/// - `.git` — stashes, other local branches and the reflog live only there,
///   and it is mostly APFS-shared with canonical, so it costs little;
/// - submodule directories, and files flagged `assume-unchanged` or
///   `skip-worktree`, whose working copy git does not vouch for;
/// - anything reached through a symlinked directory.
///
/// Blocking, paced I/O. Call it off the UI thread.
pub fn strip_to_ignored(
    entry: &Path,
    canonical: &Path,
    session_id: &str,
    cleanup: &[String],
) -> StripOutcome {
    // Prove coverage and list git's paths before deleting anything: both need
    // the worktree as it was archived.
    let listed = crate::git::archive_covers_worktree(canonical, entry, session_id)
        .and_then(|()| crate::git::paths_held_by_git(entry));
    let paths = match listed {
        Ok(paths) => paths,
        Err(e) => {
            super::strip_rebuildable(entry, cleanup);
            let why = e.to_string();
            warn!(
                "Kept the full trash copy {} (only cleanup paths stripped): {why}",
                entry.display()
            );
            return StripOutcome::KeptFull(why);
        }
    };

    let files = remove_listed_files(entry, &paths);

    let mut extra: Vec<String> = cleanup.to_vec();
    extra.extend(DEPENDENCY_DIRS_TOP_LEVEL.iter().map(|d| d.to_string()));
    super::strip_rebuildable(entry, &extra);
    remove_dirs_named(entry, DEPENDENCY_DIR_ANY_DEPTH);

    info!(
        "Stripped trash copy {} to git-ignored files ({files} git-held file(s) removed)",
        entry.display()
    );
    StripOutcome::StrippedToIgnored { files }
}

/// Run [`strip_to_ignored`] on its own thread so discard only waits for the
/// rename into trash, as [`super::trash_clone`] does for its cleanup strip.
pub fn spawn_strip_to_ignored(
    entry: PathBuf,
    canonical: PathBuf,
    session_id: String,
    cleanup: Vec<String>,
) {
    let shown = entry.display().to_string();
    if let Err(e) = std::thread::Builder::new()
        .name("allele-trash-strip".to_string())
        .spawn(move || strip_to_ignored(&entry, &canonical, &session_id, &cleanup))
    {
        warn!("Could not start the trash strip of {shown}: {e}");
    }
}

/// Whether `rel` is a plain relative path inside `root` with no symlinked
/// directory above it, so deleting `root.join(rel)` stays inside `root`.
fn stays_inside(root: &Path, rel: &Path) -> bool {
    use std::path::Component;
    let parts: Vec<Component> = rel.components().collect();
    if parts.is_empty() || !parts.iter().all(|c| matches!(c, Component::Normal(_))) {
        return false;
    }
    let mut ancestor = root.to_path_buf();
    for c in &parts[..parts.len() - 1] {
        ancestor.push(c);
        match std::fs::symlink_metadata(&ancestor) {
            Ok(m) if m.is_dir() => {}
            // A symlink, a file where a directory should be, or gone.
            _ => return false,
        }
    }
    true
}

/// Delete each listed non-directory under `root`, then the directories that
/// leaves empty. Directories in the list (submodules) are kept. Returns how
/// many files were deleted; one already gone is not an error.
fn remove_listed_files(root: &Path, paths: &[PathBuf]) -> usize {
    let mut pacer = super::Pacer::new();
    let mut removed = 0usize;
    let mut parents: std::collections::BTreeSet<PathBuf> = Default::default();
    for rel in paths {
        if !stays_inside(root, rel) {
            continue;
        }
        let target = root.join(rel);
        match std::fs::symlink_metadata(&target) {
            Ok(m) if m.is_dir() => continue,
            Ok(_) => {}
            Err(_) => continue,
        }
        match std::fs::remove_file(&target) {
            Ok(()) => {
                removed += 1;
                pacer.account(1);
                let mut dir = rel.parent();
                while let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
                    parents.insert(d.to_path_buf());
                    dir = d.parent();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => warn!("strip: could not remove {}: {e}", target.display()),
        }
    }
    // Deepest first, so a parent is tried after its children. `remove_dir`
    // only removes an empty directory, so any that still holds an ignored
    // file stays.
    let mut parents: Vec<PathBuf> = parents.into_iter().collect();
    parents.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for dir in parents {
        let _ = std::fs::remove_dir(root.join(dir));
    }
    removed
}

/// Remove every directory called `name` under `root`, at any depth. Never
/// follows a symlink, and never enters `.git`. Walks with an explicit list, so
/// that a deep tree cannot overflow the stack (DEV-2168).
pub(super) fn remove_dirs_named(root: &Path, name: &str) {
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        // Looked at again here, not trusted from the listing: `read_dir`
        // follows links, so a directory replaced by one since then would lead
        // the walk, and what it deletes, outside `root`.
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for child in read.flatten() {
            let Ok(kind) = child.file_type() else {
                continue;
            };
            if !kind.is_dir() || kind.is_symlink() || child.file_name() == ".git" {
                continue;
            }
            let path = child.path();
            if child.file_name() != name {
                todo.push(path);
            } else if let Err(e) = remove_entry(&path) {
                warn!("strip: could not remove {}: {e}", path.display());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const SESSION: &str = "a1b2c3d4-1111-2222-3333-444455556666";

    #[test]
    fn matches_the_plain_entry_name() {
        assert!(is_session_trash_entry(
            "wharf-a1b2c3d4-1795952695",
            "wharf",
            SESSION
        ));
    }

    #[test]
    fn matches_an_alt_clone_and_a_collision_counter() {
        assert!(is_session_trash_entry(
            "wharf-a1b2c3d4-alt-1795952695",
            "wharf",
            SESSION
        ));
        assert!(is_session_trash_entry(
            "wharf-a1b2c3d4-1795952695-2",
            "wharf",
            SESSION
        ));
        assert!(is_session_trash_entry(
            "wharf-a1b2c3d4-alt-1795952695-3",
            "wharf",
            SESSION
        ));
    }

    #[test]
    fn matches_a_hyphenated_project_name() {
        assert!(is_session_trash_entry(
            "corner-shop-a1b2c3d4-1795952695",
            "corner-shop",
            SESSION
        ));
    }

    #[test]
    fn rejects_another_session_of_the_same_project() {
        assert!(!is_session_trash_entry(
            "wharf-b2c3d4e5-1795730313",
            "wharf",
            SESSION
        ));
    }

    #[test]
    fn rejects_a_project_whose_name_only_starts_the_same() {
        // `wharf` must not reach into `wharf-api`'s trash, nor the reverse.
        assert!(!is_session_trash_entry(
            "wharf-api-a1b2c3d4-1795952695",
            "wharf",
            SESSION
        ));
        assert!(!is_session_trash_entry(
            "wharf-a1b2c3d4-1795952695",
            "wharf-api",
            SESSION
        ));
    }

    #[test]
    fn rejects_names_that_are_not_a_timestamped_entry() {
        for name in [
            "wharf-a1b2c3d4",
            "wharf-a1b2c3d4-",
            "wharf-a1b2c3d4-notes",
            "wharf-a1b2c3d4-1795952695-x",
            "wharf-a1b2c3d4-1795952695-1-2",
            "wharf-a1b2c3d4ff-1795952695",
            "wharfa1b2c3d4-1795952695",
        ] {
            assert!(
                !is_session_trash_entry(name, "wharf", SESSION),
                "{name} must not match"
            );
        }
    }

    #[test]
    fn rejects_an_empty_project_or_session() {
        assert!(!is_session_trash_entry("-a1b2c3d4-1", "", SESSION));
        assert!(!is_session_trash_entry("wharf--1", "wharf", ""));
    }

    #[test]
    fn lookup_finds_only_this_sessions_entries() {
        let trash = tempfile::tempdir().unwrap();
        let mine = ["wharf-a1b2c3d4-1795952695", "wharf-a1b2c3d4-alt-1795952700"];
        let others = [
            "wharf-b2c3d4e5-1795730313",
            "wharf-api-a1b2c3d4-1795952695",
            "harbour-cafe-a1b2c3d4-1795952695",
        ];
        for name in mine.iter().chain(&others) {
            fs::create_dir(trash.path().join(name)).unwrap();
        }
        let found = session_trash_entries(trash.path(), "wharf", SESSION);
        let expected: Vec<PathBuf> = mine.iter().map(|n| trash.path().join(n)).collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn lookup_in_a_missing_trash_dir_finds_nothing() {
        let base = tempfile::tempdir().unwrap();
        assert!(session_trash_entries(&base.path().join("trash"), "wharf", SESSION).is_empty());
    }

    #[test]
    fn removal_deletes_matching_entries_and_keeps_the_rest() {
        let trash = tempfile::tempdir().unwrap();
        let mine = trash.path().join("wharf-a1b2c3d4-1795952695");
        fs::create_dir_all(mine.join("build/deep")).unwrap();
        fs::write(mine.join("build/deep/blob"), b"x").unwrap();
        fs::write(mine.join(".env"), b"SECRET=1").unwrap();
        let other_session = trash.path().join("wharf-b2c3d4e5-1795730313");
        let other_project = trash.path().join("wharf-api-a1b2c3d4-1795952695");
        fs::create_dir(&other_session).unwrap();
        fs::create_dir(&other_project).unwrap();

        let removed = remove_session_trash_in(trash.path(), "wharf", &[SESSION.to_string()]);

        assert_eq!(removed, 1);
        assert!(!mine.exists());
        assert!(other_session.exists());
        assert!(other_project.exists());
    }

    #[test]
    fn removal_covers_every_session_in_a_bulk_delete() {
        let trash = tempfile::tempdir().unwrap();
        let a = trash.path().join("wharf-a1b2c3d4-1795952695");
        let b = trash.path().join("wharf-b2c3d4e5-1795730313");
        let kept = trash.path().join("wharf-deadbeef-1795730313");
        for d in [&a, &b, &kept] {
            fs::create_dir(d).unwrap();
        }
        let ids = vec![SESSION.to_string(), "b2c3d4e5-aaaa".to_string()];
        assert_eq!(remove_session_trash_in(trash.path(), "wharf", &ids), 2);
        assert!(!a.exists());
        assert!(!b.exists());
        assert!(kept.exists());
    }

    #[test]
    fn removal_unlinks_a_symlinked_entry_without_following_it() {
        let base = tempfile::tempdir().unwrap();
        let trash = base.path().join("trash");
        fs::create_dir(&trash).unwrap();
        let outside = base.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"x").unwrap();
        let link = trash.join("wharf-a1b2c3d4-1795952695");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        assert_eq!(
            remove_session_trash_in(&trash, "wharf", &[SESSION.to_string()]),
            1
        );
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(outside.join("keep").exists(), "target must survive");
    }

    #[test]
    fn an_entry_already_gone_counts_as_removed() {
        let trash = tempfile::tempdir().unwrap();
        let gone = trash.path().join("wharf-a1b2c3d4-1795952695");
        assert!(remove_entry(&gone).is_ok());
    }

    // --- strip_to_ignored: real git, end to end ---------------------------

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }

    const ID: &str = "5e55a0de-strip-test";

    /// A canonical repo and a session clone of it, with tracked source,
    /// ignored local state, ignored build output and dependency folders,
    /// plus an untracked non-ignored file for the auto-commit to pick up.
    /// Returns (tempdir guard, canonical, clone).
    fn discarded_workspace() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let base = tempfile::tempdir().unwrap();
        let canonical = base.path().join("canonical");
        fs::create_dir(&canonical).unwrap();
        write(
            &canonical,
            ".gitignore",
            ".env\n*.db\nbuild/\nnode_modules/\n/vendor/\nlib/vendor/\n",
        );
        write(&canonical, "README.md", "readme");
        write(&canonical, "src/main.rs", "fn main() {}");
        write(&canonical, "src/deep/mod.rs", "// mod");
        git(&canonical, &["init", "--quiet", "-b", "master"]);
        git(&canonical, &["add", "-A"]);
        git(&canonical, &["commit", "--quiet", "-m", "base"]);

        let clone = base.path().join("clone");
        git(
            base.path(),
            &["clone", "--quiet", "--local", "canonical", "clone"],
        );
        crate::git::create_session_branch(&clone, ID).unwrap();

        // Local state git cannot restore.
        write(&clone, ".env", "SECRET=1");
        write(&clone, "src/local.db", "rows");
        // Rebuildable output and dependency folders (all ignored).
        write(&clone, "build/out.bin", "13GB");
        write(&clone, "node_modules/left-pad/index.js", "x");
        write(&clone, "packages/app/node_modules/dep/index.js", "x");
        write(&clone, "vendor/autoload.php", "x");
        write(&clone, "lib/vendor/local.php", "x");
        // Session work: an edit and a new, untracked, non-ignored file.
        write(&clone, "src/main.rs", "fn main() { work() }");
        write(&clone, "notes/todo.md", "new file");
        (base, canonical, clone)
    }

    fn cleanup() -> Vec<String> {
        vec!["build".to_string(), "target".to_string()]
    }

    #[test]
    fn a_fully_archived_copy_keeps_only_ignored_local_state() {
        let (_base, canonical, clone) = discarded_workspace();
        crate::git::archive_session_complete(&canonical, &clone, ID).unwrap();

        let outcome = strip_to_ignored(&clone, &canonical, ID, &cleanup());

        // README, .gitignore, src/main.rs, src/deep/mod.rs, notes/todo.md.
        assert_eq!(outcome, StripOutcome::StrippedToIgnored { files: 5 });
        for gone in [
            "README.md",
            ".gitignore",
            "src/main.rs",
            "src/deep",
            "notes",
            "build",
            "node_modules",
            "packages/app/node_modules",
            "vendor",
        ] {
            assert!(!clone.join(gone).exists(), "{gone} should be stripped");
        }
        for kept in [".env", "src/local.db", "lib/vendor/local.php", ".git"] {
            assert!(clone.join(kept).exists(), "{kept} must be kept");
        }
    }

    #[test]
    fn a_change_made_after_the_archive_keeps_the_full_copy() {
        let (_base, canonical, clone) = discarded_workspace();
        crate::git::archive_session_complete(&canonical, &clone, ID).unwrap();
        write(&clone, "src/main.rs", "edited after archive");

        let outcome = strip_to_ignored(&clone, &canonical, ID, &cleanup());

        assert!(matches!(outcome, StripOutcome::KeptFull(_)), "{outcome:?}");
        assert!(clone.join("src/main.rs").exists());
        assert!(clone.join("README.md").exists());
        assert!(clone.join("node_modules").exists());
        // The cleanup list is still stripped, as discard always did.
        assert!(!clone.join("build").exists());
    }

    #[test]
    fn a_copy_that_was_never_archived_is_kept() {
        let (_base, canonical, clone) = discarded_workspace();
        git(&clone, &["add", "-A"]);
        git(&clone, &["commit", "--quiet", "-m", "work"]);

        let outcome = strip_to_ignored(&clone, &canonical, ID, &cleanup());

        assert!(matches!(outcome, StripOutcome::KeptFull(_)), "{outcome:?}");
        assert!(clone.join("src/main.rs").exists());
    }

    #[test]
    fn a_commit_newer_than_the_archive_keeps_the_full_copy() {
        let (_base, canonical, clone) = discarded_workspace();
        crate::git::archive_session_complete(&canonical, &clone, ID).unwrap();
        write(&clone, "later.txt", "after");
        git(&clone, &["add", "-A"]);
        git(&clone, &["commit", "--quiet", "-m", "later"]);

        let outcome = strip_to_ignored(&clone, &canonical, ID, &cleanup());

        assert!(matches!(outcome, StripOutcome::KeptFull(_)), "{outcome:?}");
        assert!(clone.join("later.txt").exists());
    }

    #[test]
    fn an_assume_unchanged_file_is_never_stripped() {
        let (_base, canonical, clone) = discarded_workspace();
        crate::git::archive_session_complete(&canonical, &clone, ID).unwrap();
        // Hidden local edit: status no longer reports it.
        git(&clone, &["update-index", "--assume-unchanged", "README.md"]);
        write(&clone, "README.md", "local only");

        strip_to_ignored(&clone, &canonical, ID, &cleanup());

        assert_eq!(
            fs::read_to_string(clone.join("README.md")).unwrap(),
            "local only"
        );
        assert!(!clone.join("src/main.rs").exists());
    }

    #[test]
    fn a_tracked_symlink_is_unlinked_and_its_target_kept() {
        let (base, canonical, clone) = discarded_workspace();
        let outside = base.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, clone.join("linked")).unwrap();
        crate::git::archive_session_complete(&canonical, &clone, ID).unwrap();

        strip_to_ignored(&clone, &canonical, ID, &cleanup());

        assert!(fs::symlink_metadata(clone.join("linked")).is_err());
        assert!(outside.join("keep").exists());
    }

    #[test]
    fn a_failed_auto_commit_fails_the_archive_but_still_fetches() {
        let (_base, canonical, clone) = discarded_workspace();
        // A held index lock makes `git add` fail.
        fs::write(clone.join(".git/index.lock"), "").unwrap();

        let result = crate::git::archive_session_complete(&canonical, &clone, ID);

        assert!(result.is_err());
        // The committed history was archived anyway.
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&canonical)
            .args(["rev-parse", "--verify", &crate::git::archive_ref_name(ID)])
            .output()
            .unwrap();
        assert!(out.status.success());
        // And a strip on that copy keeps it whole.
        fs::remove_file(clone.join(".git/index.lock")).unwrap();
        let outcome = strip_to_ignored(&clone, &canonical, ID, &cleanup());
        assert!(matches!(outcome, StripOutcome::KeptFull(_)), "{outcome:?}");
        assert!(clone.join("notes/todo.md").exists());
    }

    #[test]
    fn stays_inside_rejects_escapes_and_symlinked_parents() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("real")).unwrap();
        std::os::unix::fs::symlink("/tmp", root.path().join("link")).unwrap();
        assert!(stays_inside(root.path(), Path::new("real/file")));
        assert!(stays_inside(root.path(), Path::new("top-level")));
        assert!(!stays_inside(root.path(), Path::new("link/file")));
        assert!(!stays_inside(root.path(), Path::new("../file")));
        assert!(!stays_inside(root.path(), Path::new("/etc/hosts")));
        assert!(!stays_inside(root.path(), Path::new("")));
    }
}
