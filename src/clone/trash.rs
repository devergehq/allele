//! Dating trash entries, and purging the ones no archive owns (DEV-1472).
//!
//! A trash entry is the leftover of a discarded session folder. Most belong to an
//! archive (`refs/allele/archive/<id>` plus a row in the Archives list); those
//! are removed together with their archive by
//! [`crate::archive_retention`], one clock for both. The rest — session folders
//! moved here by the orphan sweep or by removing a project, or entries whose
//! archive was deleted while their removal failed — have no archive to go
//! with, so [`purge_unowned_in`] removes them once they are older than the
//! same retention period.
//!
//! An entry is dated by the unix-seconds suffix that
//! [`super::move_into_trash`] puts in its name, not by its mtime: a rename
//! into trash leaves the directory's own mtime alone, so an entry could look
//! months old the moment it landed. The mtime is only the fallback for a name
//! that does not parse.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tracing::{info, warn};

/// The smallest number read as a unix timestamp (2001-09-09). The clone id
/// in an entry name is 8 hex digits, at most 99_999_999 when all digits, and
/// the collision counter is small, so neither can be mistaken for one.
const MIN_PLAUSIBLE_EPOCH: u64 = 1_000_000_000;

/// When an entry was trashed, read from the unix-seconds suffix of its name:
/// `<project>-<id8>-<epoch>`, or `<project>-<id8>-<epoch>-<n>` when two
/// discards landed in the same second.
pub fn trashed_epoch_from_name(name: &str) -> Option<u64> {
    fn number(part: &str) -> Option<u64> {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    }
    let mut parts = name.rsplit('-');
    let last = number(parts.next()?)?;
    if last >= MIN_PLAUSIBLE_EPOCH {
        return Some(last);
    }
    // `last` was the collision counter; the epoch sits before it.
    let epoch = number(parts.next()?)?;
    (epoch >= MIN_PLAUSIBLE_EPOCH).then_some(epoch)
}

/// When the entry at `path` was trashed: the epoch in its name, else its
/// mtime. `None` when neither is available.
pub fn trashed_at(path: &Path) -> Option<SystemTime> {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(trashed_epoch_from_name)
        .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .or_else(|| fs::symlink_metadata(path).and_then(|m| m.modified()).ok())
}

/// Remove every entry in `trash_dir` that `is_owned` says no archive owns and
/// that was trashed at least `retention` before `now`. Returns how many were
/// removed. Blocking, paced I/O — call it off the UI thread.
///
/// An owned entry is never touched here: it goes with its archive. An entry
/// with no date at all is kept. A failure on one entry is logged and the
/// sweep goes on. A missing `trash_dir` removes nothing.
pub fn purge_unowned_in(
    trash_dir: &Path,
    now: SystemTime,
    retention: Duration,
    is_owned: impl Fn(&str) -> bool,
) -> usize {
    let Ok(read) = fs::read_dir(trash_dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in read.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_owned(name) {
            continue;
        }
        let Some(at) = trashed_at(&path) else {
            continue;
        };
        // An entry dated in the future (a clock change) counts as brand new.
        if now.duration_since(at).unwrap_or_default() < retention {
            continue;
        }
        match super::archive_trash::remove_entry(&path) {
            Ok(()) => {
                info!("Purged trash entry {} (no archive)", path.display());
                removed += 1;
            }
            Err(e) => warn!("Failed to purge trash entry {}: {e}", path.display()),
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 60 * 60;
    const NOW: u64 = 1_765_400_000;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn unique_tmp(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "allele-trash-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn name_epoch_is_the_last_segment() {
        assert_eq!(
            trashed_epoch_from_name("allele-e20c315f-1765400000"),
            Some(1_765_400_000)
        );
    }

    #[test]
    fn name_epoch_skips_the_collision_counter() {
        assert_eq!(
            trashed_epoch_from_name("allele-e20c315f-1765400000-2"),
            Some(1_765_400_000)
        );
    }

    #[test]
    fn name_epoch_survives_dashes_and_the_alt_marker() {
        assert_eq!(
            trashed_epoch_from_name("propertynow-fe-1a2b3c4d-alt-1765400000"),
            Some(1_765_400_000)
        );
    }

    #[test]
    fn an_all_digit_clone_id_is_not_read_as_an_epoch() {
        assert_eq!(trashed_epoch_from_name("proj-12345678"), None);
        assert_eq!(
            trashed_epoch_from_name("proj-12345678-1765400000"),
            Some(1_765_400_000)
        );
    }

    #[test]
    fn names_without_an_epoch_do_not_parse() {
        for name in [
            "",
            "-",
            "notes.txt",
            "proj-abc",
            "proj-abc-+1765400000",
            "proj-abc-1765400000x",
            ".DS_Store",
        ] {
            assert_eq!(trashed_epoch_from_name(name), None, "{name:?}");
        }
    }

    #[test]
    fn unowned_entries_go_at_the_retention_age_by_name_not_mtime() {
        let trash = unique_tmp("unowned");
        // Every entry's mtime is the real present; only the names differ.
        let past = format!("proj-aaaaaaaa-{}", NOW - 15 * DAY);
        let exactly = format!("proj-bbbbbbbb-{}-1", NOW - 14 * DAY);
        let young = format!("proj-cccccccc-{}", NOW - 14 * DAY + 1);
        let future = format!("proj-dddddddd-{}", NOW + DAY);
        for name in [&past, &exactly, &young, &future] {
            fs::create_dir_all(trash.join(name).join("src")).unwrap();
        }

        let removed = purge_unowned_in(&trash, at(NOW), Duration::from_secs(14 * DAY), |_| false);

        assert_eq!(removed, 2);
        assert!(!trash.join(&past).exists());
        assert!(!trash.join(&exactly).exists());
        assert!(trash.join(&young).exists());
        assert!(trash.join(&future).exists());
        fs::remove_dir_all(&trash).unwrap();
    }

    #[test]
    fn an_owned_entry_is_never_purged_here() {
        let trash = unique_tmp("owned");
        let owned = format!("proj-aaaaaaaa-{}", NOW - 90 * DAY);
        fs::create_dir_all(trash.join(&owned)).unwrap();

        let removed = purge_unowned_in(&trash, at(NOW), Duration::from_secs(14 * DAY), |n| {
            n == owned
        });

        assert_eq!(removed, 0);
        assert!(trash.join(&owned).exists());
        fs::remove_dir_all(&trash).unwrap();
    }

    #[test]
    fn an_unparsable_name_falls_back_to_mtime() {
        let trash = unique_tmp("mtime");
        fs::create_dir_all(trash.join("legacy-entry")).unwrap();
        let retention = Duration::from_secs(14 * DAY);

        // Its mtime is the real present: not yet due...
        assert_eq!(
            purge_unowned_in(&trash, SystemTime::now(), retention, |_| false),
            0
        );
        // ...and due once "now" is 30 days on.
        let later = SystemTime::now() + Duration::from_secs(30 * DAY);
        assert_eq!(purge_unowned_in(&trash, later, retention, |_| false), 1);
        assert!(!trash.join("legacy-entry").exists());
        fs::remove_dir_all(&trash).unwrap();
    }

    #[test]
    fn a_missing_trash_dir_removes_nothing() {
        let missing = std::env::temp_dir().join(format!("allele-none-{}", uuid::Uuid::new_v4()));
        assert_eq!(
            purge_unowned_in(&missing, at(NOW), Duration::from_secs(DAY), |_| false),
            0
        );
    }
}
