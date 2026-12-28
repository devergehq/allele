//! The reply Claude Code is writing right now (DEV-1931).
//!
//! The transcript gets a message only once all of it is finished, so a
//! sentence before a long tool call would show up a minute late. Claude Code's
//! `MessageDisplay` hook hands over each batch of finished lines, and Allele's
//! receiver puts them in `events/<session>.live`. That file lasts until the
//! next prompt; the transcript stays the record.

use std::collections::VecDeque;
use std::path::PathBuf;

use crate::transcript::TranscriptEvent;

#[derive(serde::Deserialize)]
struct Batch {
    message_id: String,
    index: usize,
    delta: String,
}

/// How many of the transcript's latest texts a message is compared with.
const RECENT: usize = 8;

/// The text being written, less what the transcript has.
pub(crate) struct LiveText {
    path: Option<PathBuf>,
    recent: VecDeque<String>,
    /// A message that will not be finished: a prompt came after it.
    over: Option<String>,
    latest: Option<String>,
}

impl LiveText {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            recent: VecDeque::new(),
            over: None,
            latest: None,
        }
    }

    /// Take note of what the transcript said.
    pub fn heard(&mut self, events: &[TranscriptEvent]) {
        use crate::stream::RichEvent;
        for event in events {
            match event {
                TranscriptEvent::Rich(RichEvent::TextBlock {
                    text,
                    parent_agent_id: None,
                    ..
                }) => {
                    if self.recent.len() == RECENT {
                        self.recent.pop_front();
                    }
                    self.recent.push_back(text.trim().to_string());
                }
                // An interruption is one too.
                TranscriptEvent::UserPrompt(prompt) if !prompt.mid_turn => {
                    self.over = self.latest.take();
                }
                _ => {}
            }
        }
    }

    pub fn read(&mut self) -> Option<String> {
        let text = std::fs::read_to_string(self.path.as_ref()?).ok()?;
        let (id, message) = latest_message(&text)?;
        if self.over.as_ref() == Some(&id) {
            return None;
        }
        self.latest = Some(id);
        not_yet_in(&message, &self.recent)
    }
}

/// The last message that has begun, as far as it can be read without a gap:
/// batches can arrive out of order.
fn latest_message(file: &str) -> Option<(String, String)> {
    let batches: Vec<Batch> = file
        .lines()
        // The last line may still be being written.
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let id = &batches.iter().rev().find(|b| b.index == 0)?.message_id;
    let mut own: Vec<&Batch> = batches.iter().filter(|b| b.message_id == *id).collect();
    own.sort_by_key(|b| b.index);
    let text = own
        .iter()
        .enumerate()
        .take_while(|(at, batch)| *at == batch.index)
        .map(|(_, batch)| batch.delta.as_str())
        .collect();
    Some((id.clone(), text))
}

/// What is left of `message` without the texts the transcript already has. A
/// message with several texts gets there one text at a time.
fn not_yet_in(message: &str, recent: &VecDeque<String>) -> Option<String> {
    let mut rest = message.trim();
    loop {
        if rest.is_empty() || recent.iter().any(|text| text.starts_with(rest)) {
            return None;
        }
        let there = recent
            .iter()
            .filter(|text| !text.is_empty() && rest.starts_with(text.as_str()))
            .map(String::len)
            .max();
        match there {
            Some(len) => rest = rest[len..].trim_start(),
            None => return Some(rest.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{Prompt, RichEvent};

    fn batch(id: &str, index: usize, delta: &str) -> String {
        let batch = serde_json::json!({ "message_id": id, "index": index, "delta": delta });
        format!("{batch}\n")
    }

    fn said(text: &str) -> TranscriptEvent {
        TranscriptEvent::Rich(RichEvent::TextBlock {
            text: text.into(),
            said: Default::default(),
            parent_agent_id: None,
        })
    }

    fn live(file: &str) -> (tempfile::TempDir, LiveText) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.live");
        std::fs::write(&path, file).unwrap();
        (dir, LiveText::new(Some(path)))
    }

    #[test]
    fn it_shows_the_latest_message_in_order_and_without_gaps() {
        let file = [
            batch("a", 0, "Old.\n"),
            batch("b", 1, "Two.\n"),
            batch("b", 0, "One.\n"),
            batch("b", 3, "Four.\n"),
            r#"{"message_id":"b","ind"#.to_string(),
        ]
        .concat();
        let (_dir, mut live) = live(&file);
        assert_eq!(live.read().as_deref(), Some("One.\nTwo."));
    }

    #[test]
    fn what_the_transcript_has_is_not_shown_again() {
        let (_dir, mut live) = live(&batch("a", 0, "I'll run it.\nThen I look."));
        assert!(live.read().is_some());
        live.heard(&[said("I'll run it.")]);
        assert_eq!(live.read().as_deref(), Some("Then I look."));
        live.heard(&[said("Then I look.\n")]);
        assert_eq!(live.read(), None);
    }

    #[test]
    fn an_interrupted_message_leaves_nothing() {
        let (dir, mut live) = live(&batch("a", 0, "Half a "));
        assert!(live.read().is_some());
        let prompt = Prompt::from("[Request interrupted by user]");
        live.heard(&[TranscriptEvent::UserPrompt(prompt)]);
        assert_eq!(live.read(), None);
        std::fs::write(dir.path().join("s.live"), batch("b", 0, "Next.\n")).unwrap();
        assert_eq!(live.read().as_deref(), Some("Next."));
    }

    #[test]
    fn without_the_hook_there_is_nothing() {
        assert_eq!(LiveText::new(None).read(), None);
        assert_eq!(LiveText::new(Some("/nowhere/s.live".into())).read(), None);
    }
}
