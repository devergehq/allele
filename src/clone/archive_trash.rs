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
fn remove_entry(entry: &Path) -> std::io::Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const SESSION: &str = "0501a6cd-1111-2222-3333-444455556666";

    #[test]
    fn matches_the_plain_entry_name() {
        assert!(is_session_trash_entry(
            "porch-0501a6cd-1795952695",
            "porch",
            SESSION
        ));
    }

    #[test]
    fn matches_an_alt_clone_and_a_collision_counter() {
        assert!(is_session_trash_entry(
            "porch-0501a6cd-alt-1795952695",
            "porch",
            SESSION
        ));
        assert!(is_session_trash_entry(
            "porch-0501a6cd-1795952695-2",
            "porch",
            SESSION
        ));
        assert!(is_session_trash_entry(
            "porch-0501a6cd-alt-1795952695-3",
            "porch",
            SESSION
        ));
    }

    #[test]
    fn matches_a_hyphenated_project_name() {
        assert!(is_session_trash_entry(
            "deverge-books-0501a6cd-1795952695",
            "deverge-books",
            SESSION
        ));
    }

    #[test]
    fn rejects_another_session_of_the_same_project() {
        assert!(!is_session_trash_entry(
            "porch-7688d778-1795730313",
            "porch",
            SESSION
        ));
    }

    #[test]
    fn rejects_a_project_whose_name_only_starts_the_same() {
        // `porch` must not reach into `porch-api`'s trash, nor the reverse.
        assert!(!is_session_trash_entry(
            "porch-api-0501a6cd-1795952695",
            "porch",
            SESSION
        ));
        assert!(!is_session_trash_entry(
            "porch-0501a6cd-1795952695",
            "porch-api",
            SESSION
        ));
    }

    #[test]
    fn rejects_names_that_are_not_a_timestamped_entry() {
        for name in [
            "porch-0501a6cd",
            "porch-0501a6cd-",
            "porch-0501a6cd-notes",
            "porch-0501a6cd-1795952695-x",
            "porch-0501a6cd-1795952695-1-2",
            "porch-0501a6cdff-1795952695",
            "porch0501a6cd-1795952695",
        ] {
            assert!(
                !is_session_trash_entry(name, "porch", SESSION),
                "{name} must not match"
            );
        }
    }

    #[test]
    fn rejects_an_empty_project_or_session() {
        assert!(!is_session_trash_entry("-0501a6cd-1", "", SESSION));
        assert!(!is_session_trash_entry("porch--1", "porch", ""));
    }

    #[test]
    fn lookup_finds_only_this_sessions_entries() {
        let trash = tempfile::tempdir().unwrap();
        let mine = ["porch-0501a6cd-1795952695", "porch-0501a6cd-alt-1795952700"];
        let others = [
            "porch-7688d778-1795730313",
            "porch-api-0501a6cd-1795952695",
            "email-client-0501a6cd-1795952695",
        ];
        for name in mine.iter().chain(&others) {
            fs::create_dir(trash.path().join(name)).unwrap();
        }
        let found = session_trash_entries(trash.path(), "porch", SESSION);
        let expected: Vec<PathBuf> = mine.iter().map(|n| trash.path().join(n)).collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn lookup_in_a_missing_trash_dir_finds_nothing() {
        let base = tempfile::tempdir().unwrap();
        assert!(session_trash_entries(&base.path().join("trash"), "porch", SESSION).is_empty());
    }

    #[test]
    fn removal_deletes_matching_entries_and_keeps_the_rest() {
        let trash = tempfile::tempdir().unwrap();
        let mine = trash.path().join("porch-0501a6cd-1795952695");
        fs::create_dir_all(mine.join("build/deep")).unwrap();
        fs::write(mine.join("build/deep/blob"), b"x").unwrap();
        fs::write(mine.join(".env"), b"SECRET=1").unwrap();
        let other_session = trash.path().join("porch-7688d778-1795730313");
        let other_project = trash.path().join("porch-api-0501a6cd-1795952695");
        fs::create_dir(&other_session).unwrap();
        fs::create_dir(&other_project).unwrap();

        let removed = remove_session_trash_in(trash.path(), "porch", &[SESSION.to_string()]);

        assert_eq!(removed, 1);
        assert!(!mine.exists());
        assert!(other_session.exists());
        assert!(other_project.exists());
    }

    #[test]
    fn removal_covers_every_session_in_a_bulk_delete() {
        let trash = tempfile::tempdir().unwrap();
        let a = trash.path().join("porch-0501a6cd-1795952695");
        let b = trash.path().join("porch-7688d778-1795730313");
        let kept = trash.path().join("porch-deadbeef-1795730313");
        for d in [&a, &b, &kept] {
            fs::create_dir(d).unwrap();
        }
        let ids = vec![SESSION.to_string(), "7688d778-aaaa".to_string()];
        assert_eq!(remove_session_trash_in(trash.path(), "porch", &ids), 2);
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
        let link = trash.join("porch-0501a6cd-1795952695");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        assert_eq!(
            remove_session_trash_in(&trash, "porch", &[SESSION.to_string()]),
            1
        );
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(outside.join("keep").exists(), "target must survive");
    }

    #[test]
    fn an_entry_already_gone_counts_as_removed() {
        let trash = tempfile::tempdir().unwrap();
        let gone = trash.path().join("porch-0501a6cd-1795952695");
        assert!(remove_entry(&gone).is_ok());
    }
}
