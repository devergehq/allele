//! What Claude Code suggests saying next, for the Session tab (DEV-1961).
//!
//! In a session somebody types in, Claude Code only draws the suggestion, as
//! faint text in its prompt line. So it is read off the terminal's screen, and
//! again each time the terminal draws.

use gpui::{Context, EntityId, Subscription};

use crate::app_state::AppState;
use crate::session::SessionStatus;
use crate::terminal::input_box;

#[derive(Default)]
pub(crate) struct Suggested {
    /// What the active session's screen offers now.
    text: Option<String>,
    /// One that was just sent. It stays on the screen until the terminal has
    /// taken the message, and must not be sent twice.
    sent: Option<String>,
    /// The terminal being watched.
    watching: Option<(EntityId, Subscription)>,
}

impl AppState {
    /// The suggestion to show, from now on kept up to date.
    pub(crate) fn follow_suggestion(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let terminal = self.active_session().and_then(|s| s.terminal_view.clone());
        let id = terminal.as_ref().map(|t| t.entity_id());
        if self.rich.suggested.watching.as_ref().map(|(id, _)| *id) != id {
            self.rich.suggested = Suggested {
                watching: terminal.map(|terminal| {
                    let watch = cx.observe(&terminal, |this: &mut Self, _terminal, cx| {
                        let before = this.rich.suggested.text.clone();
                        if this.read_suggestion(cx) != before {
                            cx.notify();
                        }
                    });
                    (terminal.entity_id(), watch)
                }),
                ..Default::default()
            };
        }
        self.read_suggestion(cx)
    }

    fn read_suggestion(&mut self, cx: &Context<Self>) -> Option<String> {
        let on_screen = self
            .active_session()
            // While it works the line can hold hints that are no suggestion.
            .filter(|s| {
                !matches!(
                    s.status,
                    SessionStatus::Running
                        | SessionStatus::AwaitingInput
                        | SessionStatus::Suspended
                )
            })
            .and_then(|s| s.terminal_view.as_ref())
            .and_then(|view| input_box::suggestion(&view.read(cx).pty()?.term.lock()));
        let suggested = &mut self.rich.suggested;
        if suggested.sent != on_screen {
            suggested.sent = None;
        }
        suggested.text = on_screen.filter(|text| suggested.sent.as_ref() != Some(text));
        suggested.text.clone()
    }

    /// Send the suggestion the user clicked, unless it is no longer offered.
    pub(crate) fn send_suggestion(&mut self, clicked: &str, cx: &mut Context<Self>) {
        if self.read_suggestion(cx).as_deref() == Some(clicked) {
            self.rich.suggested.sent = Some(clicked.to_string());
            self.scratch_pad_send(clicked.to_string(), Vec::new(), cx);
        }
        cx.notify();
    }
}
