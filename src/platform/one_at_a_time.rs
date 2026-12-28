//! Running at most one helper program at a time.
//!
//! macOS plays every sound of every app through one service. Hundreds of
//! `afplay` started within minutes overloaded it, and the Mac had no sound for
//! a while (DEV-2064, DEV-2065). Alerts can arrive in any number, so the limit
//! is here and not with the callers.

use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often a running helper is checked for its end.
const POLL: Duration = Duration::from_millis(50);

pub(crate) struct OneAtATime {
    busy: Arc<AtomicBool>,
    /// A helper that runs longer is stopped, so one that hangs can't block
    /// every later one.
    limit: Duration,
}

/// Frees the place when dropped, however the helper ended.
struct Place(Arc<AtomicBool>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl OneAtATime {
    pub(crate) fn new(limit: Duration) -> Self {
        Self {
            busy: Arc::default(),
            limit,
        }
    }

    /// Start `command`, unless the last one is still running. Says whether it
    /// started. Returns once it has: a thread of its own waits for the end.
    pub(crate) fn start(&self, mut command: Command) -> std::io::Result<bool> {
        if self.busy.swap(true, Ordering::Acquire) {
            return Ok(false);
        }
        let place = Place(Arc::clone(&self.busy));
        // The thread starts the helper, so there is never one without a
        // thread to stop and reap it.
        let (started, outcome) = std::sync::mpsc::sync_channel(1);
        let limit = self.limit;
        std::thread::Builder::new()
            .name("one-at-a-time".into())
            .spawn(move || {
                let _place = place;
                match command.spawn() {
                    Ok(child) => {
                        let _ = started.send(Ok(true));
                        wait_or_stop(child, limit);
                    }
                    Err(e) => {
                        let _ = started.send(Err(e));
                    }
                }
            })?;
        outcome
            .recv()
            .unwrap_or_else(|_| Err(std::io::Error::other("the helper's thread ended early")))
    }
}

fn wait_or_stop(mut child: Child, limit: Duration) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(POLL),
            Ok(Some(_)) => return,
            Err(e) => {
                tracing::warn!("waiting for pid {} failed: {e}", child.id());
                return;
            }
        }
    }
    tracing::warn!("pid {} ran longer than {limit:?}: stopping it", child.id());
    // `Child` still owns the process, so its id can't belong to another one.
    if let Err(e) = child.kill().and_then(|()| child.wait().map(|_| ())) {
        tracing::warn!("stopping pid {} failed: {e}", child.id());
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sleep(seconds: &str) -> Command {
        let mut command = Command::new("/bin/sleep");
        command.arg(seconds);
        command
    }

    /// Start `/bin/sleep 0` until it is accepted, for at most 20 seconds.
    fn starts_again(one: &OneAtATime) -> bool {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if one.start(sleep("0")).unwrap() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn a_hundred_at_once_start_one() {
        let one = OneAtATime::new(Duration::from_secs(60));
        let started = std::thread::scope(|s| {
            let all: Vec<_> = (0..100)
                .map(|_| s.spawn(|| one.start(sleep("5")).unwrap()))
                .collect();
            all.into_iter()
                .filter_map(|t| t.join().ok())
                .filter(|s| *s)
                .count()
        });
        assert_eq!(started, 1);
        assert!(starts_again(&one), "the next one starts after it ended");
    }

    #[test]
    fn one_that_hangs_is_stopped_and_the_next_one_starts() {
        let one = OneAtATime::new(Duration::from_secs(2));
        assert!(one.start(sleep("600")).unwrap());
        assert!(!one.start(sleep("0")).unwrap(), "still running");
        assert!(starts_again(&one));
    }

    #[test]
    fn one_that_cannot_start_says_so_and_blocks_nothing() {
        let one = OneAtATime::new(Duration::from_secs(60));
        assert!(one.start(Command::new("/nonexistent/helper")).is_err());
        assert!(starts_again(&one));
    }
}
