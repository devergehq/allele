//! Everything a conversation says, without anything that draws it (DEV-1913).
//!
//! It is plain data, so a long one can be built on another thread and handed
//! to [`super::RichView`] whole.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::asks::{Ask, Asks};
use super::document::{BlockId, BlockKind, RichDocument};
use super::milestones::{milestones, Milestone};
use super::reader::{JumpKind, NarrativeIndex};
use super::rich_view::block_index_text;
use crate::stream::{NoticeKind, Prompt, RichEvent, Said, Sender};
use crate::transcript::TranscriptEvent;

pub struct Conversation {
    pub(super) document: RichDocument,
    /// Navigation index over the narrative (DEV-31): powers the jump strip
    /// and search. Filled as blocks are added.
    pub(super) index: NarrativeIndex,
    /// Blocks of a Floor turn that nothing has come of yet.
    unindexed: Vec<BlockId>,
    /// What Claude has asked and you have not answered.
    asks: Asks,
    /// A text that may be a reply: nothing says, and more may come.
    unsure: Option<BlockId>,
    /// Everything Claude asked you, answered or not, oldest first.
    asked: Vec<Ask>,
    /// The pull requests that have their line, by address or else by name.
    named: HashSet<String>,
    /// The pull requests it names, oldest first.
    pub(super) pull_requests: Vec<String>,
    /// The model, branch, context and mode it last named.
    pub vitals: super::vitals::Vitals,
    /// Found when asked for, and kept until something is added.
    milestones: OnceCell<Arc<[Milestone]>>,
}

impl Conversation {
    pub fn new(tool_visibility: HashMap<String, bool>) -> Self {
        let mut document = RichDocument::new();
        document.set_tool_visibility(tool_visibility);
        Self {
            document,
            index: NarrativeIndex::new(),
            unindexed: Vec::new(),
            asks: Asks::default(),
            unsure: None,
            asked: Vec::new(),
            named: HashSet::new(),
            pull_requests: Vec::new(),
            vitals: Default::default(),
            milestones: OnceCell::new(),
        }
    }

    /// When the lines that come next were written.
    pub fn set_clock(&mut self, at: Option<u64>) {
        self.document.set_clock(at);
    }

    /// The moments worth going back to, newest first.
    pub fn milestones(&self) -> Arc<[Milestone]> {
        let found = || {
            let mut asked = self.asked.clone();
            if let Some(id) = self.unsure {
                asked.extend(self.asks().of(id).cloned());
            }
            milestones(&self.document, asked).into()
        };
        self.milestones.get_or_init(found).clone()
    }

    /// What came from a transcript, in order.
    pub fn add(&mut self, events: Vec<TranscriptEvent>) {
        for event in events {
            match event {
                TranscriptEvent::Rich(event) => self.apply_event(event),
                TranscriptEvent::Vitals(now) => self.vitals = now,
                TranscriptEvent::At(at) => self.set_clock(at),
                TranscriptEvent::UserPrompt(prompt) => self.push_user_prompt(prompt),
            }
        }
    }

    pub fn apply_event(&mut self, event: RichEvent) {
        self.milestones.take();
        if let RichEvent::Notice {
            kind: NoticeKind::PullRequest,
            text,
            link,
            ..
        } = &event
        {
            // Claude Code writes the same one again and again, often hundreds
            // of times. It gets one line, where it first appears (DEV-1958).
            if !self.named.insert(link.as_ref().unwrap_or(text).clone()) {
                self.document.skip_block();
                return;
            }
            self.pull_requests.extend(link.clone());
        }
        let failed = match &event {
            RichEvent::ToolResult {
                tool_use_id,
                is_error: true,
                ..
            } => self.document.call_block(tool_use_id),
            _ => None,
        };
        if let Some(id) = self.document.apply_event(event) {
            self.hear(id);
            self.index_block(id);
        }
        if let Some(id) = failed {
            self.index.mark(id, JumpKind::Failed);
        }
    }

    pub fn push_user_prompt(&mut self, prompt: Prompt) {
        self.settle();
        self.asks.told(&prompt.sender);
        self.milestones.take();
        let id = self.document.push_user_prompt(prompt);
        self.index_block(id);
    }

    /// Take note of what a new block asks you.
    fn hear(&mut self, id: BlockId) {
        let Some(block) = self.document.block(id) else {
            return;
        };
        // What a subagent says is not said to you.
        let BlockKind::Text { content, .. } = &block.kind else {
            return;
        };
        if block.parent_agent_id.is_some() || self.document.is_unread_event(id) {
            return;
        }
        match self.document.said(id) {
            Said::Note => {}
            Said::Unknown => self.unsure = Some(id),
            Said::Reply => {
                if self.asks.heard(id, content) {
                    self.asked.extend(self.asks.of(id).cloned());
                    self.document.keep_turn_of(id);
                }
                self.document.fold_work(id);
            }
        }
    }

    /// What Claude has asked and you have not answered.
    pub fn asks(&self) -> Asks {
        let mut asks = self.asks.clone();
        let last = self.unsure.and_then(|id| self.document.block(id));
        if let Some((id, BlockKind::Text { content, .. })) = last.map(|b| (b.id, &b.kind)) {
            asks.heard(id, content);
        }
        asks
    }

    /// Take the last reply for one, though the transcript doesn't say so.
    fn settle(&mut self) {
        self.asks = self.asks();
        if let Some(id) = self.unsure.take() {
            self.asked.extend(self.asks.of(id).cloned());
        }
    }

    pub fn dismiss(&mut self, ask: &Ask) {
        self.settle();
        self.asks.dismiss(ask);
    }

    /// The id the next block will get. Two readings of the same lines give
    /// their blocks ids a fixed distance apart, and this is how to find it.
    pub fn next_id(&self) -> BlockId {
        self.document.next_id()
    }

    /// What each block says, by id, leaving out the waiting indicator.
    #[cfg(test)]
    pub fn said(&self) -> Vec<(BlockId, String)> {
        let blocks = self.document.blocks().iter();
        blocks
            .filter(|b| !matches!(b.kind, BlockKind::AwaitingResponse))
            .map(|b| (b.id, block_index_text(&b.kind)))
            .collect()
    }

    /// Show the permission `from` was asking for, if any: it comes from the
    /// running session, not from the transcript.
    pub(super) fn take_permission_from(&mut self, from: &mut Conversation) {
        if let Some(BlockKind::PermissionRequest {
            tool_name,
            summary,
            input,
        }) = from.document.take_permission_request()
        {
            self.document
                .push_permission_request(tool_name, summary, input);
        }
    }

    /// Record a freshly-created block into the navigation index (DEV-31).
    fn index_block(&mut self, id: BlockId) {
        // What is left out can't be jumped to. Its blocks wait here, in case
        // something comes of the turn after all.
        if self.document.is_left_out(id) {
            self.unindexed.push(id);
            return;
        }
        for id in std::mem::take(&mut self.unindexed) {
            if !self.document.is_left_out(id) {
                self.record_in_index(id);
            }
        }
        self.record_in_index(id);
    }

    fn record_in_index(&mut self, id: BlockId) {
        let document = &self.document;
        let (Some(block), Some(ix)) = (document.block(id), document.index_of(id)) else {
            return;
        };
        let kind = match &block.kind {
            // The message itself will be found, once it is there.
            BlockKind::Notice {
                kind: NoticeKind::Queued,
                ..
            } => return,
            BlockKind::UserPrompt { prompt } if prompt.sender == Sender::You => {
                Some(JumpKind::Yours)
            }
            BlockKind::Text { .. } if document.is_unread_event(id) => Some(JumpKind::Failed),
            BlockKind::Text { .. } if document.names_speaker(ix) => Some(JumpKind::Reply),
            _ => None,
        };
        self.index.record(id, &block_index_text(&block.kind));
        if let Some(kind) = kind {
            self.index.mark(id, kind);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_pull_request_is_named_once_in_order() {
        let mut conversation = Conversation::new(Default::default());
        for (kind, url) in [
            (NoticeKind::PullRequest, "https://github.com/o/r/pull/1"),
            (NoticeKind::PullRequest, "https://github.com/o/r/pull/2"),
            (NoticeKind::PullRequest, "https://github.com/o/r/pull/1"),
            (NoticeKind::Artifact, "https://example.com"),
        ] {
            conversation.apply_event(RichEvent::Notice {
                kind,
                text: String::new(),
                link: Some(url.into()),
                parent_agent_id: None,
            });
        }
        let ends: Vec<_> = conversation
            .pull_requests
            .iter()
            .map(|u| &u[27..])
            .collect();
        assert_eq!(ends, ["/1", "/2"]);
    }

    fn say(conversation: &mut Conversation, text: &str, said: Said) {
        conversation.apply_event(RichEvent::TextBlock {
            text: text.into(),
            said,
            parent_agent_id: None,
        });
    }

    #[test]
    fn only_what_a_reply_asks_is_open() {
        let mut conversation = Conversation::new(Default::default());
        conversation.push_user_prompt("bake".into());
        say(&mut conversation, "Shall I knead first?", Said::Note);
        assert!(conversation.asks().open().is_empty(), "it went on itself");
        say(&mut conversation, "May I slice it?", Said::Reply);
        conversation.push_user_prompt(Prompt {
            sender: Sender::Floor,
            ..Prompt::from("news")
        });
        // Nothing says what this is, so it counts as long as it is the last.
        say(&mut conversation, "Shall I buy flour?", Said::Unknown);
        assert_eq!(conversation.asks().open().len(), 2);
        say(&mut conversation, "I bought it.", Said::Unknown);
        assert_eq!(conversation.asks().open().len(), 1);
    }

    #[test]
    fn a_floor_turn_that_asked_you_something_new_is_shown() {
        let mut conversation = Conversation::new(Default::default());
        conversation.push_user_prompt("bake".into());
        for (reply, left_out) in [
            ("Nothing for us.", 1),
            ("Loaf 3 is still waiting for your yes.", 1),
            ("Loaf 3 is still waiting for your yes.", 2),
        ] {
            conversation.push_user_prompt(Prompt {
                sender: Sender::Floor,
                ..Prompt::from("news")
            });
            say(&mut conversation, reply, Said::Reply);
            assert_eq!(conversation.document.left_out_count(), left_out, "{reply}");
        }
    }

    #[test]
    fn each_failed_call_is_an_error_to_jump_to() {
        let mut conversation = Conversation::new(Default::default());
        for (id, is_error) in [("a", false), ("b", true), ("c", false)] {
            conversation.apply_event(RichEvent::ToolUse {
                tool_use_id: id.into(),
                tool_name: "Bash".into(),
                input: serde_json::json!({"command": "bake"}),
                parent_agent_id: None,
            });
            conversation.apply_event(RichEvent::ToolResult {
                tool_use_id: id.into(),
                output: "".into(),
                is_error,
                parent_agent_id: None,
            });
        }
        assert_eq!(conversation.index.points(JumpKind::Failed), [1]);
    }

    #[test]
    fn a_pull_request_gets_one_line_however_often_it_is_written() {
        let mut conversation = Conversation::new(Default::default());
        let mut write = |text: &str, link: Option<&str>| {
            conversation.apply_event(RichEvent::Notice {
                kind: NoticeKind::PullRequest,
                text: text.into(),
                link: link.map(Into::into),
                parent_agent_id: None,
            });
        };
        for _ in 0..50 {
            write("pull request o/r#1", Some("https://github.com/o/r/pull/1"));
        }
        write("pull request o/r#2", Some("https://github.com/o/r/pull/2"));
        write("pull request o/r#1", Some("https://github.com/o/r/pull/1"));
        // Without an address, the name tells them apart.
        write("pull request o/r#3", None);
        write("pull request o/r#4", None);
        write("pull request o/r#3", None);
        let lines: Vec<_> = conversation.said().into_iter().map(|(_, t)| t).collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(conversation.next_id(), 55, "a repeat still counts");
        // From a left out line on, the next one that is there.
        assert_eq!(conversation.document.first_from(10), 1);
        assert_eq!(conversation.document.first_from(60), 4);
    }
}
