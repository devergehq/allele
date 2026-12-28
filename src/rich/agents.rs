//! What this session and other sessions said to each other (DEV-2049).

use std::collections::HashMap;

use super::document::{BlockId, BlockKind, RichDocument};
use crate::stream::Sender;

/// The talk with one other session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Talk {
    pub name: String,
    /// Newest first.
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub id: BlockId,
    /// Whether this session sent it.
    pub sent: bool,
    pub text: String,
}

const UNNAMED: &str = "Another session";

/// Every talk in the conversation, the one with the newest message first.
pub fn talks(document: &RichDocument) -> Vec<Talk> {
    // Most messages go to an address. Who has it, its own messages say.
    let mut names: HashMap<&str, &str> = HashMap::new();
    for block in document.blocks() {
        if let BlockKind::UserPrompt { prompt } = &block.kind {
            if let (Sender::Session(Some(name)), Some(from)) = (&prompt.sender, &prompt.from) {
                names.insert(from, name);
            }
        }
    }
    let mut talks: Vec<Talk> = Vec::new();
    for block in document.blocks().iter().rev() {
        let (name, sent, text) = match &block.kind {
            BlockKind::UserPrompt { prompt } => {
                let name = match &prompt.sender {
                    Sender::Session(name) | Sender::Program(name) => name.as_deref(),
                    _ => continue,
                };
                (name.unwrap_or(UNNAMED), false, prompt.text.as_str())
            }
            BlockKind::ToolCall {
                tool_name,
                input_full,
                result,
                ..
            } if tool_name == "SendMessage" && block.parent_agent_id.is_none() => {
                let given = |name: &str| input_full.get(name).and_then(|v| v.as_str());
                let failed = result.as_ref().is_some_and(|r| r.is_error);
                let (Some(to), Some(text), false) = (given("to"), given("message"), failed) else {
                    continue;
                };
                // "name [ref]": the ref changes all the time.
                let to = match to.rsplit_once(" [") {
                    Some((name, rest)) if rest.ends_with(']') => name,
                    _ => to,
                };
                let is_address = to.starts_with("uds:") || to.starts_with("bridge:");
                let unknown = if is_address { UNNAMED } else { to };
                (names.get(to).copied().unwrap_or(unknown), true, text)
            }
            _ => continue,
        };
        if text.trim().is_empty() {
            continue;
        }
        let message = Message {
            id: block.id,
            sent,
            text: text.to_string(),
        };
        match talks.iter_mut().find(|talk| talk.name == name) {
            Some(talk) => talk.messages.push(message),
            None => talks.push(Talk {
                name: name.to_string(),
                messages: vec![message],
            }),
        }
    }
    talks
}

#[cfg(test)]
mod tests {
    use super::talks;
    use crate::rich::Conversation;
    use crate::stream::{Prompt, RichEvent, Sender};

    fn told(c: &mut Conversation, sender: Sender, from: Option<&str>, text: &str) {
        c.push_user_prompt(Prompt {
            sender,
            from: from.map(str::to_string),
            ..Prompt::from(text)
        });
    }

    fn sent(c: &mut Conversation, to: &str, text: &str, is_error: bool) {
        c.apply_event(RichEvent::ToolUse {
            tool_use_id: text.into(),
            tool_name: "SendMessage".into(),
            input: serde_json::json!({ "to": to, "message": text }),
            parent_agent_id: None,
        });
        c.apply_event(RichEvent::ToolResult {
            tool_use_id: text.into(),
            output: "".into(),
            is_error,
            parent_agent_id: None,
        });
    }

    #[test]
    fn what_was_said_both_ways_is_together() {
        let mut c = Conversation::new(Default::default());
        let baker = || Sender::Session(Some("Baker".into()));
        told(&mut c, Sender::You, None, "bake");
        sent(&mut c, "uds:/s/1.sock", "Is the oven free?", false);
        told(&mut c, baker(), Some("uds:/s/1.sock"), "From noon.");
        told(&mut c, Sender::Floor, None, "news");
        sent(&mut c, "Miller [3fa9c1]", "Flour, please.", false);
        sent(&mut c, "Miller", "Not sent.", true);
        // The same session after a restart.
        told(&mut c, baker(), Some("uds:/s/2.sock"), "Noon it is.");
        sent(&mut c, "uds:/s/2.sock", "Thanks.", false);
        sent(&mut c, "uds:/s/9.sock", "Who is this?", false);

        let found: Vec<_> = talks(&c.document)
            .into_iter()
            .map(|talk| {
                let said = talk.messages.iter();
                let said = said.map(|m| format!("{} {}", if m.sent { ">" } else { "<" }, m.text));
                (talk.name, said.collect::<Vec<_>>())
            })
            .collect();
        let expected = [
            ("Another session", vec!["> Who is this?"]),
            (
                "Baker",
                vec![
                    "> Thanks.",
                    "< Noon it is.",
                    "< From noon.",
                    "> Is the oven free?",
                ],
            ),
            ("Miller", vec!["> Flour, please."]),
        ];
        let expected = expected.map(|(name, said)| {
            let said = said.into_iter().map(str::to_string);
            (name.to_string(), said.collect::<Vec<_>>())
        });
        assert_eq!(found, expected);
    }
}
