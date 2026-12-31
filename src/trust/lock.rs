//! Claude Code's own lock on `~/.claude.json`.
//!
//! Claude Code makes the folder `~/.claude.json.lock` before it saves that
//! file, and removes it afterwards. A program that writes the file without the
//! lock loses its change to Claude Code, or wipes what Claude Code just saved
//! (DEV-2211).
//!
//! Only the existence of a lock is documented, not its form. This is what
//! 2.1.358 does. If that changes, Allele's writes are no longer kept apart from
//! Claude Code's, as before this lock.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tracing::warn;

/// How often to look whether the lock is free. Claude Code holds it for about
/// 20 ms.
const LOOK_AGAIN: Duration = Duration::from_millis(5);

/// The lock, held until this is dropped.
pub(super) struct ConfigLock {
    path: PathBuf,
    /// Device and inode of the folder this made.
    made: (u64, u64),
}

impl ConfigLock {
    /// Take the lock on `target`, waiting up to `wait` for whoever has it.
    ///
    /// `None` when it can't be had. The caller then writes without it: a
    /// session that starts matters more than a rare lost entry. Blocks, so a
    /// long `wait` doesn't belong on the UI thread.
    pub(super) fn take(target: &Path, wait: Duration) -> Option<Self> {
        let path = lock_path(target);
        let since = Instant::now();
        loop {
            match fs::create_dir(&path) {
                Ok(()) => break,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    if since.elapsed() >= wait {
                        warn!(
                            "{} was still locked after {} ms; writing without the lock",
                            target.display(),
                            wait.as_millis()
                        );
                        return None;
                    }
                    std::thread::sleep(LOOK_AGAIN);
                }
                Err(e) => {
                    warn!(
                        "could not lock {}: {e}; writing without the lock",
                        target.display()
                    );
                    return None;
                }
            }
        }
        match identity(&path) {
            Some(made) => Some(Self { path, made }),
            None => {
                warn!("the lock on {} vanished at once", target.display());
                None
            }
        }
    }
}

impl Drop for ConfigLock {
    /// Claude Code takes a lock over that nobody touched for 10 seconds, so
    /// after a long pause the folder can be someone else's. That one stays.
    fn drop(&mut self) {
        if identity(&self.path) != Some(self.made) {
            return;
        }
        if let Err(e) = fs::remove_dir(&self.path) {
            warn!("could not remove {}: {e}", self.path.display());
        }
    }
}

pub(super) fn lock_path(target: &Path) -> PathBuf {
    let mut path = target.as_os_str().to_owned();
    path.push(".lock");
    PathBuf::from(path)
}

fn identity(path: &Path) -> Option<(u64, u64)> {
    let found = fs::symlink_metadata(path).ok()?;
    Some((found.dev(), found.ino()))
}

/// What happens when Allele and Claude Code write `~/.claude.json` at the same
/// time. Every test has its own folder; none touches the real file.
#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::{json, Value};
    use tempfile::TempDir;

    use super::*;
    use crate::trust::{change, load_claude_json, rekey_in, stamp_trust};

    /// Long enough that only a broken lock would use it up.
    const PATIENT: Duration = Duration::from_secs(60);

    fn scratch(contents: &Value) -> (TempDir, PathBuf) {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join(".claude.json");
        fs::write(&target, contents.to_string()).unwrap();
        (tmp, target)
    }

    fn trust(target: &Path, key: &str, wait: Duration) {
        change(target, wait, |root| stamp_trust(root, key).map(|()| true)).unwrap();
    }

    fn trusted(target: &Path, key: &str) -> bool {
        load_claude_json(target).unwrap()["projects"][key]["hasTrustDialogAccepted"] == true
    }

    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Lines {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn logged(f: impl FnOnce()) -> String {
        let lines = Lines::default();
        let sink = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || sink.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let text = lines.0.lock().unwrap().clone();
        String::from_utf8(text).unwrap()
    }

    #[test]
    fn a_write_waits_for_whoever_has_the_lock_and_keeps_what_they_saved() {
        let (_tmp, target) = scratch(&json!({}));
        let lock = lock_path(&target);
        fs::create_dir(&lock).unwrap();
        std::thread::scope(|scope| {
            let ours = scope.spawn(|| trust(&target, "/ours", PATIENT));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!trusted(&target, "/ours"), "written under a foreign lock");
            fs::write(&target, json!({ "saved": "by Claude" }).to_string()).unwrap();
            fs::remove_dir(&lock).unwrap();
            ours.join().unwrap();
        });
        assert!(trusted(&target, "/ours"));
        assert_eq!(load_claude_json(&target).unwrap()["saved"], "by Claude");
        assert!(!lock.exists());
    }

    #[test]
    fn a_lock_held_for_too_long_is_logged_and_left_and_the_write_goes_ahead() {
        let (_tmp, target) = scratch(&json!({}));
        let lock = lock_path(&target);
        fs::create_dir(&lock).unwrap();
        let wait = Duration::from_millis(100);
        let since = Instant::now();
        let log = logged(|| trust(&target, "/ours", wait));
        assert!(since.elapsed() >= wait);
        assert!(trusted(&target, "/ours"));
        assert!(log.contains("still locked after 100 ms"), "{log}");
        assert!(lock.exists(), "someone else's lock was removed");
    }

    #[test]
    fn a_failure_while_reading_or_changing_or_writing_leaves_no_lock() {
        let (_tmp, target) = scratch(&json!({}));
        let lock = lock_path(&target);

        fs::write(&target, "not json").unwrap();
        assert!(change(&target, PATIENT, |_| Ok(true)).is_err());
        assert!(!lock.exists(), "after a failed read");

        fs::write(&target, "{}").unwrap();
        let failed = change(&target, PATIENT, |_| {
            assert!(lock.exists());
            Err(std::io::Error::other("no").into())
        });
        assert!(failed.is_err());
        assert!(!lock.exists(), "after a failed change");

        // A folder in the file's place can't be replaced by a file.
        let failed = change(&target, PATIENT, |_| {
            fs::remove_file(&target)?;
            fs::create_dir_all(target.join("inside"))?;
            Ok(true)
        });
        assert!(failed.is_err());
        assert!(!lock.exists(), "after a failed write");
    }

    #[test]
    fn a_lock_that_someone_else_took_over_is_not_removed() {
        let (_tmp, target) = scratch(&json!({}));
        let lock = lock_path(&target);
        let ours = ConfigLock::take(&target, PATIENT).unwrap();
        // Kept beside it, so the new folder can't get the same inode.
        fs::rename(&lock, target.with_extension("old")).unwrap();
        fs::create_dir(&lock).unwrap();
        drop(ours);
        assert!(lock.exists());
    }

    /// Claude Code's side is written out here, so that a change to Allele's lock
    /// can't change both sides at once.
    #[test]
    fn many_writers_at_once_lose_nothing_of_allele_or_of_claude() {
        const WRITERS: usize = 6;
        const EACH: usize = 15;
        let (_tmp, target) = scratch(&json!({}));
        let lock = lock_path(&target);
        let together = std::sync::Barrier::new(2 * WRITERS);
        std::thread::scope(|scope| {
            for w in 0..WRITERS {
                let (target, lock, together) = (&target, &lock, &together);
                scope.spawn(move || {
                    together.wait();
                    for n in 0..EACH {
                        trust(target, &format!("/ours/{w}/{n}"), PATIENT);
                    }
                });
                scope.spawn(move || {
                    together.wait();
                    for n in 0..EACH {
                        while fs::create_dir(lock).is_err() {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        let mut root = load_claude_json(target).unwrap();
                        root[format!("claude-{w}-{n}")] = json!(true);
                        let new = target.with_extension(format!("claude-{w}"));
                        fs::write(&new, root.to_string()).unwrap();
                        fs::rename(&new, target).unwrap();
                        fs::remove_dir(lock).unwrap();
                    }
                });
            }
        });
        let root = load_claude_json(&target).unwrap();
        for w in 0..WRITERS {
            for n in 0..EACH {
                let ours = &root["projects"][format!("/ours/{w}/{n}")];
                assert_eq!(ours["hasTrustDialogAccepted"], true, "ours {w} {n}");
                assert_eq!(root[format!("claude-{w}-{n}")], true, "Claude's {w} {n}");
            }
        }
        assert!(!lock.exists());
    }

    /// It runs at launch on the main thread, and nearly always has nothing to do.
    #[test]
    fn a_launch_with_nothing_to_move_does_not_wait_for_the_lock() {
        let (_tmp, target) = scratch(&json!({ "projects": { "/new": {} } }));
        fs::create_dir(lock_path(&target)).unwrap();
        let moves = [("/old".to_string(), "/new".to_string())];
        let log = logged(|| assert_eq!(rekey_in(&target, &moves).unwrap(), 0));
        assert_eq!(log, "", "it asked for the lock");
    }
}
