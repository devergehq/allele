//! The line above the message field that says what the session is doing
//! (DEV-1930).

use gpui::*;

use crate::catch_up::facts::{duration_short, TerminalAsk, WantsNow};
use crate::icon::{icon, name as icons};
use crate::theme::theme;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Working {
    pub text: String,
    /// When it began to work (Unix seconds). `None` while it waits for a
    /// person, and then nothing moves.
    pub since: Option<u64>,
}

impl Working {
    pub fn of_session(session: &crate::session::Session) -> Option<Self> {
        use crate::catch_up::gather::{doing_now, epoch_secs, wants_from_session};
        let mut working = Self::of(&wants_from_session(session), doing_now(session))?;
        // The state's own age starts again after every permission.
        if let (Some(_), Some(turn)) = (working.since, session.turn_started_at) {
            working.since = Some(epoch_secs(turn));
        }
        Some(working)
    }

    /// `doing` is what the tool that runs right now does. `None` when the
    /// session has finished its turn.
    pub fn of(wants: &WantsNow, doing: Option<String>) -> Option<Self> {
        let waits = |text: String| Some(Self { text, since: None });
        match wants {
            WantsNow::Nothing { .. } => None,
            WantsNow::Working { since, .. } => Some(Self {
                // Between two tools nobody outside can tell which.
                text: doing.unwrap_or_else(|| "Thinking or writing".into()),
                since: Some(*since),
            }),
            WantsNow::Permission { purpose, .. } => {
                waits(format!("Waiting for you: Claude wants to {purpose}"))
            }
            WantsNow::TerminalOnly { ask } => waits(format!(
                "Waiting for you in the Claude tab: {}",
                match ask {
                    TerminalAsk::Plan => "approve the plan",
                    TerminalAsk::Question => "answer a question",
                }
            )),
            WantsNow::Interrupted { .. } => {
                waits("Stopped when Allele quit. Tell it to continue.".into())
            }
        }
    }

    /// `stop` is what stops it, drawn at the end of the line while it works.
    /// `None` for a session on another Mac, which can't be stopped from here.
    pub(super) fn render(
        &self,
        now: u64,
        font_size: f32,
        stop: Option<Stateful<Div>>,
    ) -> AnyElement {
        let colour = if self.since.is_some() {
            theme().text_secondary
        } else {
            theme().attention
        };
        let mark = icon(
            if self.since.is_some() {
                icons::LOADER
            } else {
                icons::ALERT_TRIANGLE
            },
            font_size,
            theme().attention,
        );
        let mark = if self.since.is_some() {
            let turn = Animation::new(std::time::Duration::from_millis(1400)).repeat();
            mark.with_animation("working-mark", turn, |mark, delta| {
                mark.with_transformation(Transformation::rotate(percentage(delta)))
            })
            .into_any_element()
        } else {
            mark.into_any_element()
        };
        let time = self
            .since
            .map(|since| duration_short(now.saturating_sub(since)));
        div()
            .w_full()
            .flex_shrink_0()
            .px(px(14.0))
            .py(px(7.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .border_t_1()
            .border_color(theme().border_subtle)
            .font_family(crate::theme::FONT_MONO)
            .text_size(px(font_size - 1.0))
            .text_color(colour)
            .child(div().flex_shrink_0().child(mark))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(self.text.clone()),
            )
            .children(time.map(|time| {
                div()
                    .flex_shrink_0()
                    .text_color(theme().text_dim)
                    .child(time)
            }))
            .child(div().flex_1())
            .children(stop.filter(|_| self.since.is_some()))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's own `test` would come with it.
    use super::{TerminalAsk, WantsNow, Working};

    fn working() -> WantsNow {
        WantsNow::Working {
            activity: Some("Running export A=1".into()),
            since: 40,
        }
    }

    #[test]
    fn it_says_what_runs_and_never_a_stale_tool() {
        let line = Working::of(&working(), Some("Run every test".into())).unwrap();
        assert_eq!(
            (line.text.as_str(), line.since),
            ("Run every test", Some(40))
        );
        let between = Working::of(&working(), None).unwrap();
        assert_eq!(between.text, "Thinking or writing");
    }

    #[test]
    fn waiting_for_a_person_never_looks_like_working() {
        let permission = WantsNow::Permission {
            tool: "Bash".into(),
            purpose: "run a shell command".into(),
            target: None,
        };
        let menu = WantsNow::TerminalOnly {
            ask: TerminalAsk::Question,
        };
        let quit = WantsNow::Interrupted { quit_at: None };
        for wants in [permission, menu, quit] {
            // The tool it asks about is still on record.
            let line = Working::of(&wants, Some("Run every test".into())).unwrap();
            assert_eq!(line.since, None, "{line:?}");
            assert!(!line.text.contains("Run every test"), "{line:?}");
        }
    }

    fn session() -> crate::session::Session {
        let now = std::time::SystemTime::now();
        crate::session::Session::suspended_from_persisted(
            "s1".into(),
            "s1".into(),
            now,
            now,
            std::time::Duration::ZERO,
            None,
            crate::session::Orchestration::Full,
        )
    }

    fn tool(name: &str, by_subagent: bool) -> crate::hooks::HookPayload {
        crate::hooks::HookPayload {
            message: None,
            tool_name: Some("Bash".into()),
            tool_input: Some(serde_json::json!({ "command": "x", "description": name })),
            by_subagent,
            context_window: None,
        }
    }

    #[test]
    fn it_names_the_tool_that_still_runs() {
        let mut s = session();
        s.set_status(crate::session::SessionStatus::Running);
        let says = |s: &crate::session::Session| Working::of_session(s).unwrap().text;
        s.note_tool_event("pre_tool_use", Some(&tool("Build", false)));
        s.note_tool_event("pre_tool_use", Some(&tool("Test", false)));
        s.note_tool_event("pre_tool_use", Some(&tool("Look around", true)));
        assert_eq!(says(&s), "Test", "a subagent's tool is not the session's");
        s.note_tool_event("post_tool_use", Some(&tool("Test", false)));
        assert_eq!(says(&s), "Build", "one of two is still running");
        // It failed, so no post_tool_use comes for it.
        s.note_tool_event("post_tool_batch", None);
        assert_eq!(says(&s), "Thinking or writing");
    }

    #[test]
    fn the_time_counts_from_the_start_of_the_turn() {
        use crate::session::SessionStatus;
        let mut s = session();
        s.set_status(SessionStatus::Running);
        let start = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000);
        s.turn_started_at = Some(start);
        s.set_status(SessionStatus::AwaitingInput);
        s.set_status(SessionStatus::Running);
        assert_eq!(Working::of_session(&s).unwrap().since, Some(1000));
    }

    #[test]
    fn a_finished_turn_has_no_line() {
        let nothing = WantsNow::Nothing { finished_at: None };
        assert_eq!(Working::of(&nothing, Some("Run every test".into())), None);
    }
}
