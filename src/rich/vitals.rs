//! What the session runs on: model, branch, id, context used and permission
//! mode (DEV-1933). Read from the transcript's own lines, so a session on
//! another Mac has them too. A fact no line has given is left out.

use gpui::*;

use super::completion::{read_listing, Command};
use super::rich_view::RichView;
use crate::theme::theme;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Vitals {
    pub model: Option<String>,
    pub branch: Option<String>,
    /// Claude Code's id for the conversation, which `claude --resume` takes.
    pub session_id: Option<String>,
    /// Tokens the last request sent.
    pub context: Option<u64>,
    /// As Claude Code names it: "auto", "plan".
    pub mode: Option<String>,
    /// The skills and custom commands it can use.
    pub commands: Vec<Command>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    #[serde(default)]
    is_sidechain: bool,
    git_branch: Option<String>,
    session_id: Option<String>,
    permission_mode: Option<String>,
    message: Option<Message>,
    attachment: Option<Attachment>,
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Attachment {
    SkillListing {
        content: String,
    },
    #[serde(other)]
    Other,
}

/// Any part can be of another shape in a line that isn't Claude's.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Message {
    Reply {
        model: String,
        usage: crate::stream::Usage,
    },
    Other(serde::de::IgnoredAny),
}

impl Vitals {
    /// What one line of the main transcript says.
    pub fn read(line: &str) -> Option<Self> {
        // Most lines say nothing new, and some are megabytes long.
        let news = ["\"usage\"", "\"permissionMode\"", "\"skill_listing\""];
        if !news.iter().any(|key| line.contains(key)) {
            return None;
        }
        let line: Line = serde_json::from_str(line).ok()?;
        if line.is_sidechain {
            return None;
        }
        let mut vitals = Self {
            branch: line.git_branch.filter(|b| !b.is_empty() && b != "HEAD"),
            session_id: line.session_id,
            mode: line.permission_mode,
            ..Self::default()
        };
        if let Some(Message::Reply { model, usage }) = line.message {
            // "<synthetic>" is Claude Code's own message, such as an error.
            if !model.starts_with('<') {
                vitals.model = Some(model);
                let sent = [
                    usage.input_tokens,
                    usage.cache_creation_input_tokens,
                    usage.cache_read_input_tokens,
                ];
                vitals.context = sent.iter().any(Option::is_some).then(|| {
                    // Each is a count; one that is missing sent nothing.
                    sent.iter().flatten().sum()
                });
            }
        }
        if let Some(Attachment::SkillListing { content }) = line.attachment {
            vitals.commands = read_listing(&content);
        }
        Some(vitals)
    }

    /// Take over what `newer` says, and keep the rest.
    pub fn update(&mut self, newer: Self) {
        let Self {
            model,
            branch,
            session_id,
            context,
            mode,
            commands,
        } = newer;
        self.model = model.or(self.model.take());
        self.branch = branch.or(self.branch.take());
        self.session_id = session_id.or(self.session_id.take());
        self.context = context.or(self.context);
        self.mode = mode.or(self.mode.take());
        // A later list can hold only what is new.
        for command in commands {
            match self.commands.iter_mut().find(|c| c.name == command.name) {
                Some(known) => *known = command,
                None => self.commands.push(command),
            }
        }
    }

    /// `window` is how many tokens fit, when Claude Code has said.
    pub(super) fn render(
        &self,
        window: Option<u64>,
        font_size: f32,
        cx: &mut Context<RichView>,
    ) -> Div {
        let part = |text: String, colour: Hsla| {
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_color(colour)
                .child(text)
        };
        let mode = self.mode.as_deref().map(|mode| {
            let (text, colour) = match mode {
                "auto" => ("Auto mode", theme().attention),
                "plan" => ("Plan mode", theme().info),
                "acceptEdits" => ("Accepts edits", theme().ready),
                "bypassPermissions" => ("Asks for nothing", theme().danger),
                "dontAsk" => ("Refuses what isn't allowed", theme().text_secondary),
                "default" => ("Asks first", theme().text_secondary),
                other => (other, theme().text_secondary),
            };
            part(text.into(), colour)
        });
        let context = self.context.map(|used| {
            let nearly_full = window.is_some_and(|window| used * 100 >= window * 80);
            let colour = if nearly_full {
                theme().warning
            } else {
                theme().text_secondary
            };
            part(context_label(used, window), colour)
        });
        let id = self.session_id.clone().map(|id| {
            let short: String = id.chars().take(8).collect();
            part(short, theme().text_dim)
                .id("vitals-session-id")
                .cursor_pointer()
                .hover(|s| s.text_color(theme().text_primary))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _event, _window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(id.clone()));
                        this.say_copied(cx);
                    }),
                )
        });
        div()
            .w_full()
            .min_w_0()
            .h(px(26.0))
            .flex_shrink_0()
            .px(px(20.0))
            .pb(px(6.0))
            .flex()
            .items_center()
            .gap(px(16.0))
            .overflow_hidden()
            .bg(theme().bg_sunken)
            .font_family(crate::theme::FONT_MONO)
            .text_size(px(font_size - 2.0))
            .children(mode)
            .children(
                self.model
                    .as_deref()
                    .map(|model| part(model_label(model), theme().text_secondary)),
            )
            .children(context)
            .children(
                self.branch
                    .as_deref()
                    .map(|branch| part(shorten(branch, 40), theme().text_secondary)),
            )
            .children(id)
    }
}

/// The end of a long branch name tells more than its start.
fn shorten(branch: &str, most: usize) -> String {
    let count = branch.chars().count();
    if count <= most {
        return branch.into();
    }
    let end: String = branch.chars().skip(count + 1 - most).collect();
    format!("…{end}")
}

/// "claude-opus-5-6" → "Opus 5.6". A name of another shape stays as it is.
fn model_label(model: &str) -> String {
    let Some(name) = model.strip_prefix("claude-") else {
        return model.into();
    };
    let name = name.split('[').next().unwrap_or(name);
    let mut parts = name.split('-');
    let family = parts.next().unwrap_or_default();
    let version: Vec<&str> = parts
        // A release date is no part of the version.
        .filter(|part| part.len() < 8)
        .collect();
    let numeric = |part: &&str| part.chars().all(|c| c.is_ascii_digit());
    if family.is_empty() || version.is_empty() || !version.iter().all(numeric) {
        return model.into();
    }
    let (first, rest) = family.split_at(1);
    format!("{}{rest} {}", first.to_uppercase(), version.join("."))
}

/// Counts, not a percentage: Claude Code's own percentage is of the size at
/// which it compacts, which it gives to nothing but its status line.
fn context_label(used: u64, window: Option<u64>) -> String {
    match window.filter(|window| *window > 0) {
        Some(window) => format!("Context {} of {}", tokens(used), tokens(window)),
        None => format!("Context {} tokens", tokens(used)),
    }
}

fn tokens(count: u64) -> String {
    if count >= 1_000_000 {
        let tenths = count / 100_000;
        if tenths.is_multiple_of(10) {
            format!("{}M", tenths / 10)
        } else {
            format!("{}.{}M", tenths / 10, tenths % 10)
        }
    } else if count >= 1000 {
        format!("{}k", count / 1000)
    } else {
        count.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{context_label, model_label, shorten, Vitals};

    const REPLY: &str = r#"{"type":"assistant","sessionId":"s1","gitBranch":"feature/x","message":{"model":"claude-opus-5-6","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":8,"cache_read_input_tokens":90,"output_tokens":7}}}"#;

    #[test]
    fn a_reply_says_the_model_the_branch_and_what_was_sent() {
        let vitals = Vitals::read(REPLY).unwrap();
        assert_eq!(vitals.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(vitals.branch.as_deref(), Some("feature/x"));
        assert_eq!(vitals.session_id.as_deref(), Some("s1"));
        assert_eq!(vitals.context, Some(100));
        assert_eq!(vitals.mode, None);
    }

    #[test]
    fn newer_facts_win_and_missing_ones_change_nothing() {
        let mut now = Vitals::read(REPLY).unwrap();
        let mode = r#"{"type":"permission-mode","permissionMode":"auto","sessionId":"s1"}"#;
        now.update(Vitals::read(mode).unwrap());
        assert_eq!(now.mode.as_deref(), Some("auto"));
        assert_eq!(now.context, Some(100));
        let asked = r#"{"type":"user","permissionMode":"plan","gitBranch":"main","message":{"role":"user","content":"go"}}"#;
        now.update(Vitals::read(asked).unwrap());
        assert_eq!(now.mode.as_deref(), Some("plan"));
        assert_eq!(now.branch.as_deref(), Some("main"));
        assert_eq!(now.model.as_deref(), Some("claude-opus-5-6"));
    }

    #[test]
    fn a_later_skill_list_adds_to_the_first() {
        let list = |skills: &str| {
            let attachment = serde_json::json!({ "type": "skill_listing", "content": skills });
            let line = serde_json::json!({ "type": "attachment", "attachment": attachment });
            Vitals::read(&line.to_string()).unwrap()
        };
        let mut now = list("- a: One.\n- b: Two.");
        now.update(list("- b: Two again.\n- c: Three."));
        let known: Vec<_> = now.commands.iter().map(|c| c.about.as_str()).collect();
        assert_eq!(known, ["One.", "Two again.", "Three."]);
    }

    #[test]
    fn an_error_and_a_subagent_say_nothing_about_the_model() {
        let error = REPLY.replace("claude-opus-5-6", "<synthetic>");
        let vitals = Vitals::read(&error).unwrap();
        assert_eq!((vitals.model, vitals.context), (None, None));
        let aside = REPLY.replace("{\"type\"", "{\"isSidechain\":true,\"type\"");
        assert_eq!(Vitals::read(&aside), None);
    }

    #[test]
    fn labels_are_short_and_never_guess() {
        assert_eq!(model_label("claude-opus-5-6"), "Opus 5.6");
        assert_eq!(model_label("claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(model_label("claude-opus-4-6[1m]"), "Opus 4.6");
        assert_eq!(model_label("gpt-x"), "gpt-x");
        assert_eq!(shorten("feature/x", 9), "feature/x");
        assert_eq!(shorten("feature/x-1", 9), "…ture/x-1");
        assert_eq!(context_label(190_824, None), "Context 190k tokens");
        assert_eq!(
            context_label(190_824, Some(1_000_000)),
            "Context 190k of 1M"
        );
    }
}
