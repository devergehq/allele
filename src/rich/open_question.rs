//! The question Claude ended a reply with, while you have not answered it
//! (DEV-1983).

use super::document::{Block, BlockKind};
use crate::stream::Sender;

/// Longest question shown whole. Of a longer paragraph, the last sentence.
const LONGEST: usize = 300;

/// The question that still waits for a reply. A Floor notice or a finished
/// background task starts a new turn without answering anything, so the turns
/// they started are looked past.
pub(super) fn open_question(blocks: &[Block]) -> Option<String> {
    let mut last_word = true;
    for block in blocks.iter().rev() {
        // What a subagent says is not said to you.
        if block.parent_agent_id.is_some() {
            continue;
        }
        match &block.kind {
            BlockKind::Text { content, .. } if last_word => {
                if let Some(question) = asks(content) {
                    return Some(question);
                }
                last_word = false;
            }
            BlockKind::UserPrompt { prompt } => match prompt.sender {
                Sender::Floor | Sender::ClaudeCode => last_word = true,
                _ => return None,
            },
            _ => {}
        }
    }
    None
}

/// The question a reply ends with.
fn asks(reply: &str) -> Option<String> {
    let last = reply.trim_end().rsplit("\n\n").next()?;
    let last = last.replace("**", "").replace('`', "");
    let last = last.split_whitespace().collect::<Vec<_>>().join(" ");
    let last = last.trim_end_matches(['*', '_', ')', '"', '”']);
    if !last.ends_with('?') {
        return None;
    }
    if last.chars().count() <= LONGEST {
        return Some(last.to_string());
    }
    let start = [". ", "! ", ": ", "? "]
        .iter()
        .filter_map(|end| last.rfind(end).map(|at| at + end.len()))
        .max();
    let sentence = &last[start.unwrap_or(0)..];
    if sentence.chars().count() <= LONGEST {
        return Some(sentence.to_string());
    }
    let cut: String = sentence.chars().take(LONGEST).collect();
    Some(format!("{}…", cut.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rich::document::BlockId;
    use crate::stream::Prompt;

    fn said(text: &str) -> BlockKind {
        BlockKind::Text {
            content: text.into(),
            streaming: false,
        }
    }

    fn told(sender: Sender) -> BlockKind {
        BlockKind::UserPrompt {
            prompt: Prompt {
                sender,
                ..Prompt::from("words")
            },
        }
    }

    fn open(kinds: Vec<BlockKind>) -> Option<String> {
        let blocks = kinds.into_iter().enumerate().map(|(n, kind)| Block {
            id: n as BlockId,
            kind,
            parent_agent_id: None,
            collapsed: false,
            cached_height: None,
        });
        open_question(&blocks.collect::<Vec<_>>())
    }

    #[test]
    fn a_reply_that_ends_with_a_question_is_open() {
        let reply = "Both are ready.\n\nDo you want me to **merge** `412`\nand 413?\n";
        let expected = Some("Do you want me to merge 412 and 413?".to_string());
        assert_eq!(open(vec![told(Sender::You), said(reply)]), expected);
    }

    #[test]
    fn a_reply_that_asks_nothing_or_asks_on_the_way_is_not() {
        assert_eq!(open(vec![said("Done.")]), None);
        assert_eq!(open(vec![said("Why twice?\n\nTwo parts start it.")]), None);
        assert_eq!(open(vec![said("Which one?"), said("Found it.")]), None);
    }

    #[test]
    fn it_stays_open_until_you_reply() {
        let asked = || said("Shall I publish it?");
        let after = |sender| open(vec![asked(), told(sender), said("Nothing here.")]);
        let still = Some("Shall I publish it?".to_string());
        assert_eq!(after(Sender::Floor), still);
        assert_eq!(after(Sender::ClaudeCode), still);
        assert_eq!(after(Sender::You), None);
        // Whoever started this session answers its questions.
        assert_eq!(after(Sender::Session(None)), None);
        assert_eq!(open(vec![asked(), told(Sender::You)]), None, "just sent");
    }

    #[test]
    fn a_subagent_asks_you_nothing() {
        let block = Block {
            id: 0,
            kind: said("Shall I?"),
            parent_agent_id: Some("t1".into()),
            collapsed: false,
            cached_height: None,
        };
        assert_eq!(open_question(&[block]), None);
    }

    #[test]
    fn of_a_long_paragraph_the_last_sentence_is_shown() {
        let long = format!("{} Shall I go on?", "It is a long story.".repeat(20));
        assert_eq!(asks(&long).as_deref(), Some("Shall I go on?"));
    }
}
