//! Who sent each prompt that Allele typed (DEV-1911).
//!
//! Claude Code records what Allele types as if a person had typed it. So
//! Allele writes the sender down itself, before it types, and the conversation
//! matches a recorded prompt back to it.
//!
//! One append-only file per session, `<root>/.allele/senders/<session>.jsonl`.
//! It holds a hash of the text, never the text.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::stream::{unwrapped, Sender};

#[derive(Serialize, Deserialize)]
struct Entry {
    /// Seconds since 1970.
    at: u64,
    sender: Sender,
    sha256: String,
}

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(unwrapped(text).as_bytes()))
}

/// The file for `session_id`, or `None` for an id that isn't a plain name.
fn file_in(dir: &Path, session_id: &str) -> Option<PathBuf> {
    let plain = !session_id.is_empty()
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    plain.then(|| dir.join(format!("{session_id}.jsonl")))
}

#[cfg(not(test))]
fn dir() -> Option<PathBuf> {
    crate::paths::senders_dir()
}

// Tests share the real home, where the live app keeps its files. So they record
// nowhere, unless one names a folder of its own.
#[cfg(test)]
thread_local! {
    pub(crate) static TEST_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn dir() -> Option<PathBuf> {
    TEST_DIR.with_borrow(Clone::clone)
}

/// Write down who is about to prompt `session_id`. A failure is logged and
/// the prompt still goes: the session matters more than its heading.
pub(crate) fn record(session_id: &str, sender: &Sender, prompt: &str) {
    let Some(dir) = dir() else {
        return;
    };
    if let Err(e) = record_in(&dir, session_id, sender, prompt) {
        tracing::warn!("senders: could not record who prompted {session_id}: {e}");
    }
}

fn record_in(dir: &Path, session_id: &str, sender: &Sender, prompt: &str) -> std::io::Result<()> {
    let file = file_in(dir, session_id)
        .ok_or_else(|| std::io::Error::other("the session id is not a plain name"))?;
    let entry = Entry {
        at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        sender: sender.clone(),
        sha256: hash(prompt),
    };
    let mut line = serde_json::to_string(&entry)?;
    line.push('\n');
    std::fs::create_dir_all(dir)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?
        .write_all(line.as_bytes())
}

/// The senders recorded for one session, matched off as its transcript is
/// read from the start.
#[derive(Default)]
pub struct Senders {
    file: Option<PathBuf>,
    /// Bytes of `file` read so far.
    read: usize,
    waiting: HashMap<String, Vec<Sender>>,
}

impl Senders {
    pub fn of(session_id: &str) -> Self {
        Self {
            file: dir().and_then(|dir| file_in(&dir, session_id)),
            ..Self::default()
        }
    }

    /// Who sent `text`, if Allele typed it. Each record answers once, so the
    /// same words typed later by a person stay theirs.
    pub fn claim(&mut self, text: &str) -> Option<Sender> {
        self.file.as_ref()?;
        let key = hash(text);
        if !self.waiting.contains_key(&key) {
            self.read_new();
        }
        let senders = self.waiting.get_mut(&key)?;
        let sender = senders.remove(0);
        if senders.is_empty() {
            self.waiting.remove(&key);
        }
        Some(sender)
    }

    fn read_new(&mut self) {
        let Some(bytes) = self.file.as_ref().and_then(|f| std::fs::read(f).ok()) else {
            return;
        };
        let new = bytes.get(self.read..).unwrap_or_default();
        // Up to the last complete line; the rest is still being written.
        let Some(end) = new.iter().rposition(|b| *b == b'\n') else {
            return;
        };
        self.read += end + 1;
        for line in new[..end].split(|b| *b == b'\n') {
            if let Ok(entry) = serde_json::from_slice::<Entry>(line) {
                self.waiting
                    .entry(entry.sha256)
                    .or_default()
                    .push(entry.sender);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reader(dir: &Path) -> Senders {
        Senders {
            file: file_in(dir, "s1"),
            ..Senders::default()
        }
    }

    #[test]
    fn a_recorded_sender_answers_once_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut early = reader(dir.path());
        assert_eq!(early.claim("news"), None);
        record_in(dir.path(), "s1", &Sender::Floor, "news").unwrap();
        // The open conversation picks it up, wrapped as Claude Code pastes it…
        let pasted = "<pasted_content id=\"1\">\nnews\n</pasted_content id=\"1\">";
        assert_eq!(early.claim(pasted), Some(Sender::Floor));
        // …once: a person repeating the words is a person.
        assert_eq!(early.claim("news"), None);
        // A new reader, as after a restart, starts again.
        assert_eq!(reader(dir.path()).claim("news"), Some(Sender::Floor));
    }

    #[test]
    fn quoting_a_prompt_is_not_sending_it() {
        let dir = tempfile::tempdir().unwrap();
        record_in(dir.path(), "s1", &Sender::Floor, "news").unwrap();
        assert_eq!(reader(dir.path()).claim("what does this mean? news"), None);
    }

    #[test]
    fn the_text_is_not_kept_and_a_path_is_not_a_session() {
        let dir = tempfile::tempdir().unwrap();
        record_in(dir.path(), "s1", &Sender::Floor, "private words").unwrap();
        let kept = std::fs::read_to_string(dir.path().join("s1.jsonl")).unwrap();
        assert!(!kept.contains("private"));
        assert!(record_in(dir.path(), "../s1", &Sender::Floor, "x").is_err());
    }
}
