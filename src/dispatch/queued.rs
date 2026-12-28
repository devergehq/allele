//! Whether Claude Code queued a message that was typed while it worked
//! (DEV-2016). It writes each one it queues to the session's transcript.

use crate::stream::types::QueueOperationEvent;
use crate::transcript::RawTail;
use std::path::PathBuf;

/// More than a turn writes between two looks.
const LOOK_BYTES: u64 = 4 * 1024 * 1024;

pub(super) struct Watch {
    tail: RawTail,
    /// The message's first line with text. A long one is written down inside
    /// a tag, so the whole does not compare.
    starts: String,
}

impl Watch {
    /// Only what is written from now on counts.
    pub fn new(transcript: PathBuf, message: &str) -> Self {
        let written = std::fs::metadata(&transcript).map_or(0, |m| m.len());
        let first = message.lines().map(str::trim).find(|l| !l.is_empty());
        Self {
            tail: RawTail::from(transcript, written),
            starts: first.unwrap_or_default().to_string(),
        }
    }

    pub fn look(&mut self) -> bool {
        let read = self.tail.read(LOOK_BYTES);
        // Written anew, it holds old messages too, which prove nothing.
        !read.restarted && read.lines.iter().any(|l| self.is_it(&l.text))
    }

    fn is_it(&self, line: &str) -> bool {
        if !line.contains(r#""queue-operation""#) {
            return false;
        }
        let Ok(op) = serde_json::from_str::<QueueOperationEvent>(line) else {
            return false;
        };
        let text = op.content.unwrap_or_default();
        // A program's own notices are queued the same way.
        op.operation.as_deref() == Some("enqueue")
            && !text.starts_with("<task-notification>")
            && text.contains(&self.starts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn only_this_message_queued_from_now_on_counts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let add = |operation: &str, content: &str| {
            let line = serde_json::json!({
                "type": "queue-operation", "operation": operation, "content": content
            });
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path);
            writeln!(file.unwrap(), "{line}").unwrap();
        };
        add("enqueue", "bake it");
        let mut watch = Watch::new(path.clone(), "\nbake it\nthen slice it");
        assert!(!watch.look(), "from before");
        add("enqueue", "something else");
        add("remove", "bake it");
        add("enqueue", "<task-notification> bake it");
        assert!(!watch.look());
        add(
            "enqueue",
            "<pasted_content id=\"1\">\nbake it\nthen slice it",
        );
        assert!(watch.look());
        std::fs::write(&path, "").unwrap();
        add("enqueue", "bake it");
        assert!(!watch.look(), "rewritten");
    }
}
