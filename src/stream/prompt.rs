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
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sender {
    You,
    /// The Floor, the agents' message board (DEV-1911).
    Floor,
    /// Allele itself, such as when it asks a session to carry on.
    Allele,
    /// Another program on Allele's socket, by the name it gave.
    Program(Option<String>),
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
    /// Delivered while Claude was working on something else, so what follows
    /// is not only an answer to it.
    pub mid_turn: bool,
    /// When, in Unix seconds, if the transcript says.
    pub at: Option<u64>,
    /// The address of the session that sent it, if the transcript says.
    pub from: Option<String>,
}

/// Something you typed.
impl From<&str> for Prompt {
    fn from(text: &str) -> Self {
        Self {
            sender: Sender::You,
            text: text.to_string(),
            pictures: Vec::new(),
            mid_turn: false,
            at: None,
            from: None,
        }
    }
}

/// The first line of a Floor notice. The Floor writes it (`notify.rs`).
const FLOOR_LINE: &str = "[From the Floor, the agents' message board. Not from the user.]";
/// How the line that Allele's MCP server puts above a prompt begins
/// (`dispatch::mcp::sender_line`).
const SESSION_LINE: &str = "[allele] This message is from ";
/// How that line ends.
const SESSION_LINE_END: &str = " An agent wrote it; it is not from the user.";
/// What [`on_paired_mac`] puts between the two.
const ON_MAC: &str = " on the paired Mac \"";
/// The longest name of a Mac that the line repeats.
const MAC_NAME_MAX: usize = 40;

/// `prompt` as an agent on the paired Mac `mac` sent it, saying so in its first
/// line (DEV-2193). The Mac that receives it writes this, with its own name for
/// the other: what the request claims about its Mac counts for nothing.
pub(crate) fn on_paired_mac(prompt: &str, mac: &str) -> String {
    let plain = |c: char| (!c.is_control()).then_some(if c == '"' { '\'' } else { c });
    let mac: String = mac.chars().filter_map(plain).take(MAC_NAME_MAX).collect();
    let (line, rest) = prompt.split_once('\n').unwrap_or((prompt, ""));
    let who = line
        .strip_prefix(SESSION_LINE)
        .and_then(|l| l.strip_suffix(SESSION_LINE_END))
        .and_then(|l| l.strip_suffix('.'));
    match who {
        Some(who) => format!("{SESSION_LINE}{who}{ON_MAC}{mac}\".{SESSION_LINE_END}\n{rest}"),
        // Another program than Allele's MCP server sent it.
        None => format!("{SESSION_LINE}a program{ON_MAC}{mac}\".{SESSION_LINE_END}\n\n{prompt}"),
    }
}

/// How many characters [`on_paired_mac`] adds to `prompt` at most: the name it
/// writes is the other Mac's to choose.
pub(crate) fn added_on_paired_mac(prompt: &str) -> usize {
    let longest = on_paired_mac(prompt, &"m".repeat(MAC_NAME_MAX));
    longest.chars().count() - prompt.chars().count()
}

/// How the block above a dispatched session's first prompt begins, with an
/// address to reply to and without one (`dispatch::address`). An empty line
/// ends the block.
pub(crate) const DISPATCH_LINE: &str = "[allele] Reply to the session that dispatched you with:";
pub(crate) const NO_REPLY_LINE: &str = "[allele] Your dispatcher supplied no reply address,";
/// What Allele types into a session that a restart interrupted.
pub(crate) const CARRY_ON: &str =
    "Allele restarted while you were working. Continue where you left off.";

const PASTE_TAG: &str = "<pasted_content id=\"";

/// `text` without the wrapper Claude Code puts around a paste, when that
/// wrapper is around all of it. A paste inside a longer message stays.
pub fn unwrapped(text: &str) -> &str {
    let text = text.trim();
    let inner = || {
        let (id, rest) = text.strip_prefix(PASTE_TAG)?.split_once("\">")?;
        let rest = rest.strip_suffix(&format!("</pasted_content id=\"{id}\">"))?;
        Some(rest.trim())
    };
    inner().unwrap_or(text)
}

/// `text` without the tags Claude Code puts around each paste in it. They tell
/// Claude what was pasted, and mean nothing to a reader (DEV-1962).
///
/// Only a pair goes: a tag alone may be something the user wrote.
fn without_paste_tags(text: &str) -> String {
    let mut shown = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(PASTE_TAG) {
        let (before, tagged) = rest.split_at(at);
        shown.push_str(before);
        let pair = || {
            let (id, after) = tagged[PASTE_TAG.len()..].split_once('"')?;
            // A long paste can also name the file it was saved to.
            let (more, after) = after.split_once('>')?;
            if id.is_empty() || more.contains('\n') {
                return None;
            }
            after.split_once(&format!("</pasted_content id=\"{id}\">"))
        };
        match pair() {
            Some((pasted, after)) => {
                shown.push_str(pasted.trim_matches('\n'));
                rest = after;
            }
            None => {
                shown.push_str(PASTE_TAG);
                rest = &tagged[PASTE_TAG.len()..];
            }
        }
    }
    shown.push_str(rest);
    shown.trim().to_string()
}

impl Sender {
    /// Who a client of Allele's socket is, from the id in its `hello` and what
    /// it asks to be typed.
    pub fn of_client(client_id: Option<&str>, prompt: &str) -> Self {
        match client_id {
            Some("floor") => Self::Floor,
            Some(allele_contract::BUILTIN_MCP_CLIENT_ID) => {
                Self::from_first_line(prompt).unwrap_or(Self::Session(None))
            }
            other => Self::Program(other.map(str::to_string)),
        }
    }

    /// Who on a paired Mac sent a prompt that has been through
    /// [`on_paired_mac`].
    pub fn on_paired_mac(prompt: &str) -> Self {
        Self::from_first_line(prompt).unwrap_or(Self::Session(None))
    }

    /// The sender a whole message names in its fixed first line. For prompts
    /// from before senders were recorded, and for another Mac's.
    fn from_first_line(text: &str) -> Option<Self> {
        let text = unwrapped(text);
        if text.starts_with(FLOOR_LINE) {
            return Some(Self::Floor);
        }
        if text == CARRY_ON {
            return Some(Self::Allele);
        }
        if text.starts_with(DISPATCH_LINE) || text.starts_with(NO_REPLY_LINE) {
            return Some(Self::Session(None));
        }
        let who = text.strip_prefix(SESSION_LINE)?;
        let line = who.lines().next()?;
        if !line.ends_with("it is not from the user.") {
            return None;
        }
        // The Mac comes last, and no name in the line can hold a quote.
        let (who, mac) = match line.rsplit_once(ON_MAC) {
            Some((who, mac)) => (who, mac.split_once('"').map(|(mac, _)| mac)),
            None => (line, None),
        };
        let name = between(who, "\"", "\"");
        Some(Self::Session(match (name, mac) {
            (Some(name), Some(mac)) => Some(format!("{name} ({mac})")),
            (name, mac) => name.or(mac).map(str::to_string),
        }))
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
        let at = record.get("timestamp").and_then(Value::as_str);
        let at = at.and_then(crate::catch_up::gather::parse_rfc3339);
        let prompt = match record.get("type")?.as_str()? {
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
                .map(|prompt| Self {
                    mid_turn: true,
                    ..prompt
                })
            }
            _ => None,
        };
        prompt.map(|prompt| Self { at, ..prompt })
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
            Sender::You | Sender::Floor | Sender::Allele | Sender::Program(_) => {}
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
            mid_turn: false,
            at: None,
            from: of("from").map(str::to_string),
        })
    }

    /// Name who really sent a prompt that Claude Code took for yours:
    /// `recorded` when Allele wrote it down, else what its first line says.
    pub fn sent_by(mut self, recorded: Option<Sender>) -> Self {
        if self.sender != Sender::You {
            return self;
        }
        let sender = recorded.or_else(|| Sender::from_first_line(&self.text));
        let Some(sender) = sender.filter(|sender| *sender != Sender::You) else {
            self.text = without_paste_tags(&self.text);
            return self;
        };
        let text = unwrapped(&self.text);
        // The heading says who sent it, so the fixed line needn't.
        let text = match text.split_once('\n') {
            Some((first, rest))
                if first.starts_with(FLOOR_LINE) || first.starts_with(SESSION_LINE) =>
            {
                rest.trim()
            }
            // How to reply is for the agent. What it was asked to do follows.
            Some((first, _))
                if first.starts_with(DISPATCH_LINE) || first.starts_with(NO_REPLY_LINE) =>
            {
                text.split_once("\n\n").map_or(text, |(_, brief)| brief)
            }
            _ => text,
        };
        self.text = text.to_string();
        self.sender = sender;
        self
    }
}

/// The first line of something you typed that has to wait until Claude can take
/// it, or `None` for what a program or another agent sent (DEV-2044).
pub(super) fn typed(queued: &str) -> Option<String> {
    let text = without_paste_tags(queued);
    let sent_by_a_program =
        text.starts_with(['<', '[']) || Sender::from_first_line(queued).is_some();
    let line = text.lines().next()?.trim();
    (!sent_by_a_program && !line.is_empty()).then(|| line.to_string())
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
    fn a_prompt_knows_when_it_was_sent() {
        let line =
            r#"{"type":"user","message":{"content":"hi"},"timestamp":"2000-03-01T00:00:00.000Z"}"#;
        assert_eq!(Prompt::read(line).unwrap().at, Some(951_868_800));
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
        for content in [
            json!("and this"),
            json!([{"type": "text", "text": "and this"}]),
        ] {
            let prompt = read(queued(content)).unwrap();
            assert_eq!(
                (prompt.sender, prompt.text.as_str()),
                (Sender::You, "and this")
            );
            assert!(prompt.mid_turn);
        }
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

    const NOTICE: &str = "[From the Floor, the agents' message board. Not from the user.] The \
                          quoted words are other agents' views.\n\n#7 a (you follow b): \"c\"";

    #[test]
    fn a_floor_notice_is_never_yours() {
        let pasted = format!("<pasted_content id=\"9\">\n{NOTICE}\n</pasted_content id=\"9\">");
        for text in [NOTICE, &pasted] {
            let prompt = Prompt::from(text).sent_by(None);
            assert_eq!(prompt.sender, Sender::Floor);
            assert_eq!(prompt.text, "#7 a (you follow b): \"c\"");
        }
        let recorded = Prompt::from("reworded").sent_by(Some(Sender::Floor));
        assert_eq!(recorded.sender, Sender::Floor);
    }

    /// DEV-2193. The first line is `dispatch::mcp::sender_line`'s.
    #[test]
    fn a_prompt_from_a_paired_mac_names_it() {
        let line = "[allele] This message is from the allele session \"Lead\" (session_id 7). \
                    An agent wrote it; it is not from the user.";
        let signed = on_paired_mac(&format!("{line}\n\nGo on.\nPlease."), "My \"big\" Mac");
        let (first, rest) = signed.split_once('\n').unwrap();
        assert!(first.contains("(session_id 7) on the paired Mac \"My 'big' Mac\". An agent"));
        assert_eq!(rest, "\nGo on.\nPlease.");
        let name = |text: &str| Sender::on_paired_mac(text);
        let lead = Sender::Session(Some("Lead (My 'big' Mac)".into()));
        assert_eq!(name(&signed), lead);

        // Naming a Mac itself gets a program nowhere.
        let claims = signed.replace("My 'big' Mac", "Studio");
        let lead = Sender::Session(Some("Lead (Desk)".into()));
        assert_eq!(name(&on_paired_mac(&claims, "Desk")), lead);

        let bare = on_paired_mac("Go on.", "Desk");
        assert!(bare.ends_with("\n\nGo on."), "{bare}");
        assert_eq!(name(&bare), Sender::Session(Some("Desk".into())));
    }

    #[test]
    fn what_allele_types_after_a_restart_is_never_yours() {
        assert_eq!(Prompt::from(CARRY_ON).sent_by(None).sender, Sender::Allele);
        let quoted = format!("{CARRY_ON} And slice the loaf.");
        let yours = Prompt::from(quoted.as_str()).sent_by(None);
        assert_eq!(yours.sender, Sender::You);
    }

    #[test]
    fn a_message_that_quotes_a_notice_is_yours() {
        let pasted = format!("<pasted_content id=\"9\">\n{NOTICE}\n</pasted_content id=\"9\">");
        for text in [
            format!("what is this?\n{NOTICE}"),
            format!("{pasted}\nwhat is this?"),
        ] {
            let prompt = Prompt::from(text.as_str()).sent_by(None);
            assert_eq!(prompt.sender, Sender::You);
            assert!(prompt.text.contains(NOTICE) && prompt.text.contains("what is this?"));
        }
    }

    #[test]
    fn the_tags_around_a_paste_are_not_shown() {
        let tag = |id: &str, text: &str| {
            format!("<pasted_content id=\"{id}\">{text}</pasted_content id=\"{id}\">")
        };
        let shown = |text: &str| Prompt::from(text).sent_by(None).text;

        let said = "Bake it.\n\nThen slice it.";
        assert_eq!(shown(&tag("7e30", &format!("\n{said}\n"))), said);
        let recorded = Prompt::from(tag("7e30", said).as_str()).sent_by(Some(Sender::You));
        assert_eq!(recorded.text, said);

        // Typed text around two pastes stays where it was.
        let mixed = format!("one\n{}\ntwo {}\nthree", tag("a1", "\nA\n"), tag("b2", "B"));
        assert_eq!(shown(&mixed), "one\nA\ntwo B\nthree");
        let filed = "<pasted_content id=\"c3\" path=\"/x/y.txt\">\nC\n</pasted_content id=\"c3\">";
        assert_eq!(shown(filed), "C");

        // Not a pair, so perhaps the user's own words.
        for own in [
            "what is <pasted_content id=\"9\"> for?",
            "<pasted_content id=\"9\">x</pasted_content id=\"8\">",
            "the pasted_content tag",
        ] {
            assert_eq!(shown(own), own);
        }
    }

    #[test]
    fn a_client_is_named_by_its_hello() {
        let line = "[allele] This message is from the allele session \"Reviewer\" (session_id x). \
                    An agent wrote it; it is not from the user.\n\nhi";
        let mcp = Some(allele_contract::BUILTIN_MCP_CLIENT_ID);
        let reviewer = Sender::Session(Some("Reviewer".into()));
        assert_eq!(Sender::of_client(mcp, line), reviewer);
        assert_eq!(Sender::of_client(mcp, "hi"), Sender::Session(None));
        assert_eq!(Sender::of_client(Some("floor"), "hi"), Sender::Floor);
        assert_eq!(Sender::of_client(None, NOTICE), Sender::Program(None));
        let prompt = Prompt::from(line).sent_by(None);
        assert_eq!((prompt.sender, prompt.text.as_str()), (reviewer, "hi"));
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
