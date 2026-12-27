//! What was said to Claude, and who said it (DEV-1912).
//!
//! The one place a transcript line is read as a prompt. Claude Code records
//! them in three shapes: a `user` record whose content is a string, one whose
//! content is a list (a picture, or a message sent early), and an attachment
//! called `queued_command` for a message delivered while Claude was working.
//! It also writes `user` records nobody typed.

use serde_json::Value;

use super::tool_output::{read_picture, ToolPicture};

/// Who a prompt came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sender {
    You,
    /// Another session on this Mac, by name when it gave one.
    Session(Option<String>),
    /// Claude Code itself: a background task ended, for example.
    ClaudeCode,
}

/// A message that Claude was given.
#[derive(Debug, Clone, PartialEq)]
pub struct Prompt {
    pub sender: Sender,
    pub text: String,
    pub pictures: Vec<ToolPicture>,
}

/// Something you typed.
impl From<&str> for Prompt {
    fn from(text: &str) -> Self {
        Self {
            sender: Sender::You,
            text: text.to_string(),
            pictures: Vec::new(),
        }
    }
}

impl Prompt {
    /// Read one transcript line, or `None` when it isn't a prompt to show.
    pub fn read(line: &str) -> Option<Self> {
        // Most lines are neither, and can be very long.
        if !line.contains(r#""user""#) && !line.contains(r#""queued_command""#) {
            return None;
        }
        let record: Value = serde_json::from_str(line).ok()?;
        let is = |name: &str| record.get(name).and_then(Value::as_bool) == Some(true);
        match record.get("type")?.as_str()? {
            // The summary that replaces a long conversation.
            "user" if is("isCompactSummary") => None,
            "user" => Self::build(
                record.pointer("/message/content")?,
                record.get("origin"),
                is("isMeta"),
            ),
            "attachment" => {
                let queued = record.get("attachment")?;
                if queued.get("type")?.as_str()? != "queued_command" {
                    return None;
                }
                Self::build(
                    queued.get("prompt")?,
                    queued.get("origin"),
                    queued.get("isMeta").and_then(Value::as_bool) == Some(true),
                )
            }
            _ => None,
        }
    }

    fn build(content: &Value, origin: Option<&Value>, is_meta: bool) -> Option<Self> {
        let of = |name: &str| origin.and_then(|o| o.get(name)).and_then(Value::as_str);
        let sender = match of("kind") {
            Some("peer") => Sender::Session(of("name").map(str::to_string)),
            // Text Claude Code adds for Claude to read.
            _ if is_meta => return None,
            // Older records don't say; those are a person's.
            None | Some("human") => Sender::You,
            Some(_) => Sender::ClaudeCode,
        };
        let (mut text, pictures) = read_content(content)?;
        match sender {
            Sender::You => {}
            // Without the wrapper that Claude Code puts around it.
            Sender::Session(_) => {
                if let Some(body) = of("body") {
                    text = body.to_string();
                }
            }
            Sender::ClaudeCode => {
                if let Some(summary) = between(&text, "<summary>", "</summary>") {
                    text = summary.to_string();
                }
            }
        }
        let text = text.trim().to_string();
        (!text.is_empty() || !pictures.is_empty()).then_some(Self {
            sender,
            text,
            pictures,
        })
    }
}

/// The text and pictures of a prompt, or `None` for a tool's result.
fn read_content(content: &Value) -> Option<(String, Vec<ToolPicture>)> {
    let blocks = match content {
        Value::String(text) => return Some((text.clone(), Vec::new())),
        Value::Array(blocks) => blocks,
        _ => return None,
    };
    let mut lines = Vec::new();
    let mut pictures = Vec::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("tool_result") => return None,
            Some("text") => lines.extend(block.get("text").and_then(Value::as_str)),
            Some("image") => pictures.push(read_picture(block)),
            _ => {}
        }
    }
    Some((lines.join("\n"), pictures))
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(start)?;
    Some(rest.split_once(end)?.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(content: Value) -> Value {
        json!({"type": "user", "message": {"role": "user", "content": content}})
    }

    fn with(mut record: Value, name: &str, value: Value) -> Value {
        record[name] = value;
        record
    }

    fn read(record: Value) -> Option<Prompt> {
        Prompt::read(&record.to_string())
    }

    fn picture() -> Value {
        json!({"type": "image", "source": {"type": "base64", "data": "QUJD"}})
    }

    #[test]
    fn a_typed_prompt_is_yours() {
        assert_eq!(read(user(json!("hello"))), Some("hello".into()));
        let human = with(user(json!("hello")), "origin", json!({"kind": "human"}));
        assert_eq!(read(human), Some("hello".into()));
    }

    #[test]
    fn a_prompt_with_a_picture_keeps_both() {
        let prompt = read(user(
            json!([picture(), {"type": "text", "text": "look at this"}]),
        ))
        .unwrap();
        assert_eq!(prompt.sender, Sender::You);
        assert_eq!(prompt.text, "look at this");
        assert_eq!(prompt.pictures.len(), 1);
    }

    #[test]
    fn a_picture_alone_is_a_prompt() {
        let prompt = read(user(json!([picture()]))).unwrap();
        assert_eq!((prompt.text.as_str(), prompt.pictures.len()), ("", 1));
    }

    #[test]
    fn a_prompt_sent_while_claude_was_working_is_yours() {
        assert_eq!(
            read(user(json!([{"type": "text", "text": "also this"}]))),
            Some("also this".into())
        );
        let queued = |prompt: Value| {
            json!({"type": "attachment", "attachment": {
                "type": "queued_command", "prompt": prompt, "origin": {"kind": "human"},
            }})
        };
        assert_eq!(read(queued(json!("and this"))), Some("and this".into()));
        assert_eq!(
            read(queued(json!([{"type": "text", "text": "and this"}]))),
            Some("and this".into())
        );
    }

    #[test]
    fn a_tool_result_is_not_a_prompt() {
        let result = json!([
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
            {"type": "text", "text": "beside it"},
        ]);
        assert_eq!(read(user(result)), None);
    }

    #[test]
    fn what_claude_code_writes_for_claude_is_not_shown() {
        for flag in ["isMeta", "isCompactSummary"] {
            assert_eq!(read(with(user(json!("x")), flag, json!(true))), None);
        }
        assert_eq!(read(user(json!(" "))), None);
    }

    #[test]
    fn another_session_is_named_and_unwrapped() {
        let record = with(
            with(
                user(json!("Another session says: hi")),
                "isMeta",
                json!(true),
            ),
            "origin",
            json!({"kind": "peer", "name": "Reviewer", "body": "hi"}),
        );
        let prompt = read(record).unwrap();
        assert_eq!(prompt.sender, Sender::Session(Some("Reviewer".into())));
        assert_eq!(prompt.text, "hi");
    }

    #[test]
    fn a_kind_allele_does_not_know_is_never_yours() {
        let record =
            |kind: &str, text: &str| with(user(json!(text)), "origin", json!({"kind": kind}));
        let done = record(
            "task-notification",
            "<task-notification><summary>Build finished</summary></task-notification>",
        );
        let prompt = read(done).unwrap();
        assert_eq!(prompt.sender, Sender::ClaudeCode);
        assert_eq!(prompt.text, "Build finished");
        assert_eq!(
            read(record("something-new", "x")).unwrap().sender,
            Sender::ClaudeCode
        );
    }

    #[test]
    fn other_records_are_not_prompts() {
        for record in [
            json!({"type": "assistant", "message": {"role": "user", "content": "hi"}}),
            json!({"type": "attachment", "attachment": {"type": "file", "prompt": "user"}}),
        ] {
            assert_eq!(read(record), None);
        }
    }
}
