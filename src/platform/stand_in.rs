//! Stand-ins for the services of the Mac a test runs on. The test window uses
//! them, so a test makes no sound, opens nothing, reads no real secret, and has
//! the same result whether or not someone is at the Mac (DEV-2064).
#![cfg(test)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// The name of the Mac a test runs on, as [`NotedShell`] gives it.
pub(crate) const COMPUTER_NAME: &str = "A test's Mac";

/// Notes what it was asked to do, and does nothing.
#[derive(Default)]
pub(crate) struct NotedShell(Mutex<Vec<String>>);

impl NotedShell {
    fn note(&self, what: String) {
        self.0.lock().unwrap().push(what);
    }

    pub(crate) fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl super::SystemShell for NotedShell {
    fn open_url(&self, url: &str) {
        self.note(format!("open {url}"));
    }
    fn reveal_in_files(&self, path: &Path) {
        self.note(format!("show {}", path.display()));
    }
    fn play_sound(&self, sound: &str) {
        self.note(format!("play {sound}"));
    }
    fn show_fatal_dialog(&self, title: &str, _: &str) {
        self.note(format!("dialog {title}"));
    }
    fn computer_name(&self) -> Option<String> {
        Some(COMPUTER_NAME.into())
    }
}

/// A Mac last used this long ago, or one that doesn't say.
pub(crate) struct Idle(pub(crate) Option<Duration>);

impl super::Presence for Idle {
    fn idle_for(&self) -> Option<Duration> {
        self.0
    }
}

/// An in-memory stand-in for the Keychain.
#[derive(Default)]
pub(crate) struct MemoryStore(pub(crate) Mutex<HashMap<(String, String), Vec<u8>>>);

impl super::SecretStore for MemoryStore {
    fn load(&self, service: &str, account: &str) -> crate::errors::Result<Option<Vec<u8>>> {
        let map = self.0.lock().unwrap();
        Ok(map.get(&(service.into(), account.into())).cloned())
    }

    fn store(&self, service: &str, account: &str, secret: &[u8]) -> crate::errors::Result<()> {
        let mut map = self.0.lock().unwrap();
        map.insert((service.into(), account.into()), secret.to_vec());
        Ok(())
    }
}
