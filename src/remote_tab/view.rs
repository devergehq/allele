//! The view inside a remote tab: a header naming the session and its host,
//! then the session's conversation laid out for this window (DEV-1272), or
//! on request the host's screen at the host's size (DEV-1167).
//!
//! ```text
//!   ┌ ▭ fix the build · on Desk · Live · direct · 4 ms        [Show its screen] [×] ┐
//!   │  the conversation, wrapped to this window (`ConversationPane`)               │
//!   └──────────────────────────────────────────────────────────────────────────────┘
//!
//!   ┌ ▭ fix the build · on Desk · Live · direct · 4 ms  [Show the conversation] [×] ┐
//!   │ ┌───────── host grid, host columns × host rows ─────────┐                    │
//!   │ │                                                       │ letterbox          │
//!   │ └───────────────────────────────────────────────────────┘                    │
//!   └──────────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! **Nothing here changes the host's terminal size.** "Fit to this window"
//! is gone (DEV-1272): the conversation is laid out here, so a mismatch in
//! size no longer needs fixing, and the fit blanked both Macs.
//!
//! The screen is opened only when asked for, and kept while the tab lives so
//! switching back is instant. A window smaller than the host grid scrolls it
//! (both axes; the grid is never reflowed). The wheel pans the grid first and
//! only scrolls into the host's history once the top edge is in view, so
//! neither gesture hides the other.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::conversation::{ConversationEvent, ConversationPane};
use crate::icon::{icon, name as icons};
use crate::remote::conversation_client::ConversationPhase;
use crate::remote::transport::{PathInfo, PathKind};
use crate::remote::{PeerId, RemoteScreen, RemoteService, ScreenPhase};
use crate::terminal::grid_source::{GridSource, GridView as _};
use crate::terminal::keymap::{self, AppAction, KeymapConfig};
use crate::terminal::TerminalGridElement;
use crate::theme::{theme, with_alpha};

/// How long an input notice stays up.
const NOTICE_FOR: std::time::Duration = std::time::Duration::from_secs(6);

/// How often the path indicator re-reads the link. A path switch sends no
/// frame, so nothing else would redraw it; at this rate the indicator follows
/// iroh's relay → direct switch within the 1 s DEV-1243 asks for.
const PATH_POLL: std::time::Duration = std::time::Duration::from_millis(500);

/// What the tab asks its owner to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteTabEvent {
    Close,
    /// Show or hide the side panel, here and in local sessions.
    TogglePanel,
}

/// What the tab is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Showing {
    /// The conversation, laid out here (the default).
    Conversation,
    /// The host's screen, at the host's size.
    Screen,
}

pub struct RemoteSessionView {
    service: RemoteService,
    peer: PeerId,
    session_id: String,
    showing: Showing,
    conversation: Entity<ConversationPane>,
    /// The mirror, once asked for.
    screen: Option<RemoteScreen>,
    host_name: SharedString,
    label: SharedString,
    pub focus_handle: FocusHandle,
    scroll: ScrollHandle,
    font_size: f32,
    cell_width: f32,
    cell_height: f32,
    /// Sub-line wheel travel not yet turned into a scrollback line.
    wheel_px: f32,
    /// Whether the host said this Mac holds `control`: may type, send and
    /// answer. The host checks again every time.
    can_control: bool,
    keymap: KeymapConfig,
    /// "View only" and other input problems, shown under the header until
    /// the next accepted keystroke or the notice times out.
    notice: Option<(SharedString, std::time::Instant)>,
    /// The link's path as last read: `direct · 4 ms`, `via relay · 900 ms`.
    path: Option<PathInfo>,
    panel_label: &'static str,
    _redraw: Option<Task<()>>,
    _path_poll: Task<()>,
}

impl EventEmitter<RemoteTabEvent> for RemoteSessionView {}

fn mono() -> Font {
    Font {
        family: crate::theme::FONT_MONO.into(),
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
        features: FontFeatures::disable_ligatures(),
        fallbacks: None,
    }
}

impl RemoteSessionView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        service: RemoteService,
        peer: PeerId,
        session_id: String,
        host_name: String,
        label: String,
        font_size: f32,
        tool_visibility: std::collections::HashMap<String, bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (w, h) = TerminalGridElement::measure_cell(window, &mono(), px(font_size));
        let remote = service.open_conversation(peer, &session_id);
        let conversation = cx.new(|cx| {
            ConversationPane::new(remote, host_name.clone(), font_size, tool_visibility, cx)
        });
        cx.subscribe(
            &conversation,
            |this: &mut Self, _pane, event: &ConversationEvent, cx| match event {
                ConversationEvent::ShowScreen => this.show(Showing::Screen, cx),
            },
        )
        .detach();
        // Skipped under test: a forever timer.
        let path_poll = if cfg!(test) {
            Task::ready(())
        } else {
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(PATH_POLL).await;
                if this.update(cx, |v, cx| v.refresh_path(cx)).is_err() {
                    break;
                }
            })
        };
        let path = conversation.read(cx).path();
        Self {
            service,
            peer,
            session_id,
            showing: Showing::Conversation,
            conversation,
            screen: None,
            host_name: host_name.into(),
            label: label.into(),
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            font_size,
            cell_width: f32::from(w),
            cell_height: f32::from(h),
            wheel_px: 0.0,
            can_control: false,
            keymap: KeymapConfig::default(),
            notice: None,
            path,
            panel_label: "",
            _redraw: None,
            _path_poll: path_poll,
        }
    }

    #[cfg(test)]
    pub fn showing(&self) -> Showing {
        self.showing
    }

    /// Switch between the conversation and the screen. The screen is opened
    /// (attached) the first time it is shown, and kept.
    pub fn show(&mut self, showing: Showing, cx: &mut Context<Self>) {
        if showing == Showing::Screen && self.screen.is_none() {
            let screen = self.service.open_screen(self.peer, &self.session_id);
            let mut ticks = screen.ticks();
            // Redraw on every frame the host sends and every phase change.
            // The channel is tokio's, which any executor can await; its wakes
            // come from the service's runtime threads. GPUI's test scheduler
            // rejects wakes from foreign threads, so tests run without it.
            if !cfg!(test) {
                self._redraw = Some(cx.spawn(async move |this, cx| {
                    while ticks.changed().await.is_ok() {
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                }));
            }
            self.screen = Some(screen);
        }
        self.showing = showing;
        self.refresh_path(cx);
        cx.notify();
    }

    /// Where the keyboard goes when the tab is shown: the compose box, or
    /// the screen (typing into it).
    pub fn focus_target(&self, cx: &App) -> FocusHandle {
        match self.showing {
            Showing::Conversation => self.conversation.read(cx).compose_focus(cx),
            Showing::Screen => self.focus_handle.clone(),
        }
    }

    /// Whether Claude has asked something that is still open.
    pub fn asks_you(&self, cx: &App) -> bool {
        self.conversation.read(cx).asks_you(cx)
    }

    /// Whether the side panel belongs on screen, and what its button says.
    pub fn show_panel(
        &mut self,
        shown: bool,
        widest: f32,
        label: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.panel_label = label;
        let shown = shown && self.showing == Showing::Conversation;
        self.conversation
            .update(cx, |pane, cx| pane.show_panel(shown, widest, cx));
    }

    /// Re-read the link's path; redraw only if what it says changed.
    fn refresh_path(&mut self, cx: &mut Context<Self>) {
        let now = match (&self.showing, &self.screen) {
            (Showing::Screen, Some(screen)) => screen.path(),
            _ => self.conversation.read(cx).path(),
        };
        if path_text(now) != path_text(self.path) {
            cx.notify();
        }
        self.path = now;
    }

    /// Keep the header in step with the host's feed (a rename, a re-pair
    /// under a new name) and with this peer's permissions.
    pub fn set_titles(
        &mut self,
        host_name: &str,
        label: &str,
        can_control: bool,
        cx: &mut Context<Self>,
    ) {
        if self.host_name.as_ref() != host_name {
            self.host_name = host_name.to_string().into();
        }
        if self.label.as_ref() != label {
            self.label = label.to_string().into();
        }
        self.can_control = can_control;
        self.conversation
            .update(cx, |pane, _| pane.set_titles(host_name, can_control));
    }

    /// Whether its agent's process ended there.
    pub fn set_ended(&mut self, ended: bool, cx: &mut Context<Self>) {
        self.conversation
            .update(cx, |pane, cx| pane.set_ended(ended, cx));
    }

    #[cfg(test)]
    pub fn has_ended(&self, cx: &App) -> bool {
        self.conversation.read(cx).ended
    }

    #[cfg(test)]
    pub fn host_name(&self) -> &str {
        &self.host_name
    }

    fn show_notice(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some((text.into(), std::time::Instant::now()));
        // Redraw once it has expired, so it goes away untouched.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_FOR).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    /// Hand something to the screen, if one is open.
    fn to_screen(
        &self,
        f: impl FnOnce(&RemoteScreen) -> crate::errors::Result<()>,
    ) -> crate::errors::Result<()> {
        match &self.screen {
            Some(screen) => f(screen),
            None => Err(crate::errors::AlleleError::Remote(
                "the screen isn't open".into(),
            )),
        }
    }

    fn send(&mut self, sent: crate::errors::Result<()>, cx: &mut Context<Self>) {
        if let Err(e) = sent {
            self.show_notice(e.to_string(), cx);
        }
    }

    /// Typing goes to the host session (DEV-1166), in the order the local
    /// terminal resolves keys: Allele's Cmd shortcuts first, then the keymap.
    /// Nothing typed here ever reaches a local PTY.
    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        // Only the screen takes typing; the conversation has its compose box.
        if self.showing != Showing::Screen || self.screen.is_none() {
            if mods.platform && keymap::app_action(key, mods) == Some(AppAction::CloseSession) {
                cx.emit(RemoteTabEvent::Close);
                cx.stop_propagation();
            }
            return;
        };
        if mods.platform {
            match keymap::app_action(key, mods) {
                Some(AppAction::CloseSession) => cx.emit(RemoteTabEvent::Close),
                Some(AppAction::Paste) if self.may_type(cx) => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        let sent = self.to_screen(|s| s.send_paste(&text));
                        self.send(sent, cx);
                    }
                }
                // No selection in a mirror: Cmd+C is Ctrl+C, as locally.
                Some(AppAction::Copy) if self.may_type(cx) => {
                    let sent = self.to_screen(|s| s.send_input(&[0x03]));
                    self.send(sent, cx);
                }
                Some(AppAction::SendBytes(bytes)) if self.may_type(cx) => {
                    let sent = self.to_screen(|s| s.send_input(bytes));
                    self.send(sent, cx);
                }
                // Other shortcuts act on this Mac, never on the host.
                _ => {}
            }
            cx.stop_propagation();
            return;
        }
        let key_char = event.keystroke.key_char.as_deref();
        let Some(bytes) = self.keymap.resolve(key, mods, key_char) else {
            return;
        };
        cx.stop_propagation();
        if self.may_type(cx) {
            let sent = self.to_screen(|s| s.send_input(&bytes));
            self.send(sent, cx);
        }
    }

    /// False, with the view-only notice, when the host's hello said this Mac
    /// has no `control`. The host would refuse anyway; this says so at once.
    fn may_type(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.can_control {
            let text = format!(
                "View only — {} hasn't given this Mac control of its sessions",
                self.host_name
            );
            self.show_notice(text, cx);
        }
        self.can_control
    }

    /// Wheel up pans until the grid's top edge is in view, then scrolls the
    /// host's history; wheel down leaves history first, then pans.
    fn on_wheel(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let delta = match event.delta {
            ScrollDelta::Pixels(d) => {
                if d.x.abs() > d.y.abs() {
                    return; // horizontal: the scroll container pans
                }
                self.wheel_px += f32::from(d.y);
                let whole = (self.wheel_px / self.cell_height).trunc();
                self.wheel_px -= whole * self.cell_height;
                whole as i32
            }
            ScrollDelta::Lines(d) => {
                self.wheel_px = 0.0;
                if d.x.abs() > d.y.abs() {
                    return;
                }
                d.y.round() as i32
            }
        };
        if delta == 0 {
            return;
        }
        let Some(screen) = self.screen.as_ref() else {
            return;
        };
        let at_top = f32::from(self.scroll.offset().y) >= 0.0;
        let in_history = screen
            .grid()
            .map(|g| g.lock().display_offset() > 0)
            .unwrap_or(false);
        let into_history = (delta > 0 && at_top) || (delta < 0 && in_history);
        if into_history {
            screen.scroll_display(delta);
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// The header's phase word and colour, for whichever view is shown.
    fn phase_text(&self, cx: &App) -> (&'static str, Hsla) {
        let live = |view_only: bool| {
            if view_only {
                ("Live · view only", theme().success)
            } else {
                ("Live", theme().success)
            }
        };
        match (&self.showing, &self.screen) {
            (Showing::Screen, Some(screen)) => match screen.phase() {
                ScreenPhase::Attaching => ("Connecting…", theme().text_faint),
                ScreenPhase::Live => live(!self.can_control),
                ScreenPhase::Unreachable => ("Unreachable", theme().warning),
                ScreenPhase::Unavailable(_) => ("Unavailable", theme().warning),
            },
            _ => match self.conversation.read(cx).phase() {
                ConversationPhase::Connecting => ("Connecting…", theme().text_faint),
                ConversationPhase::Live => live(!self.can_control),
                ConversationPhase::Unreachable => ("Unreachable", theme().warning),
                ConversationPhase::Unavailable(_) | ConversationPhase::Unsupported => {
                    ("Unavailable", theme().warning)
                }
            },
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (phase_text, phase_color) = self.phase_text(cx);
        let (switch_label, switch_to, switch_tip): (&str, Showing, SharedString) =
            match self.showing {
                Showing::Conversation => (
                    "Show its screen",
                    Showing::Screen,
                    format!(
                        "Show the terminal on {} as it is there, at its size",
                        self.host_name
                    )
                    .into(),
                ),
                Showing::Screen => (
                    "Show the conversation",
                    Showing::Conversation,
                    "Show the conversation, laid out for this window".into(),
                ),
            };
        let switch = div()
            .id("remote-switch")
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(4.0))
            .text_size(px(11.0))
            .border_1()
            .border_color(theme().border_default)
            .text_color(theme().text_secondary)
            .cursor_pointer()
            .hover(|s| s.bg(theme().bg_hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show(switch_to, cx);
                let target = this.focus_target(cx);
                target.focus(window, cx);
            }))
            .tooltip(move |_window, cx| {
                cx.new(|_| crate::SimpleTooltip {
                    text: switch_tip.clone(),
                })
                .into()
            })
            .child(switch_label);
        let close = div()
            .id("remote-close")
            .p(px(4.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(theme().bg_hover))
            .on_click(cx.listener(|_this, _, _window, cx| cx.emit(RemoteTabEvent::Close)))
            .tooltip(|_window, cx| {
                cx.new(|_| crate::SimpleTooltip {
                    text: "Close this tab. The session keeps running on the other Mac.".into(),
                })
                .into()
            })
            .child(icon(icons::X, 11.0, theme().text_muted));
        let has_panel = self.showing == Showing::Conversation
            && self.conversation.read(cx).has_panel()
            && !self.panel_label.is_empty();
        let toggle = has_panel.then(|| {
            div()
                .id("remote-panel-toggle")
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(4.0))
                .text_size(px(11.0))
                .text_color(theme().text_secondary)
                .cursor_pointer()
                .hover(|s| s.bg(theme().bg_hover))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(RemoteTabEvent::TogglePanel)))
                .child(self.panel_label)
        });
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(theme().border_subtle)
            .bg(theme().bg_surface)
            .child(icon(icons::MONITOR, 12.0, theme().text_muted))
            .child(
                div()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(13.0))
                    .text_color(theme().text_primary)
                    .child(self.label.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(12.0))
                    .text_color(theme().text_muted)
                    .child(format!("on {}", self.host_name)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.0))
                    .text_color(phase_color)
                    .child(phase_text),
            )
            .children(self.render_path())
            .child(div().flex_1())
            .children(toggle)
            .child(switch)
            .child(close)
    }

    /// `direct · 4 ms` or `via relay · 900 ms`, beside the phase. Relayed is
    /// in the warning colour: it is ~1 s a keystroke, and the usual answer to
    /// "why is typing slow".
    fn render_path(&self) -> Option<impl IntoElement> {
        let path = self.path?;
        let (color, tip): (_, SharedString) = match path.kind {
            PathKind::Direct => (
                theme().text_faint,
                "Connected straight to the other Mac. The time is one round trip.".into(),
            ),
            PathKind::Relay => (
                theme().warning,
                "Going through a relay server, so every keystroke makes a long round trip. \
                 New connections start here and usually switch to direct within a few seconds."
                    .into(),
            ),
        };
        Some(
            div()
                .id("remote-path")
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_color(color)
                .tooltip(move |_window, cx| {
                    cx.new(|_| crate::SimpleTooltip { text: tip.clone() })
                        .into()
                })
                .child(path.to_string()),
        )
    }

    /// Over the last frame: why it is not live. Nothing while live.
    fn render_overlay(&self) -> Option<AnyElement> {
        let screen = self.screen.as_ref()?;
        let (title, detail): (SharedString, SharedString) = match screen.phase() {
            ScreenPhase::Live => return None,
            ScreenPhase::Attaching if screen.grid().is_none() => (
                format!("Connecting to {}…", self.host_name).into(),
                "".into(),
            ),
            ScreenPhase::Attaching => (
                format!("Reconnecting to {}…", self.host_name).into(),
                "Showing the last screen received.".into(),
            ),
            ScreenPhase::Unreachable => (
                format!("{} is unreachable", self.host_name).into(),
                "Showing the last screen received. This tab reconnects on its own.".into(),
            ),
            ScreenPhase::Unavailable(message) => (
                format!("{} isn't showing this session", self.host_name).into(),
                message.into(),
            ),
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .bg(with_alpha(theme().bg_base, 0.72))
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(theme().text_primary)
                        .child(title),
                )
                .when(!detail.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme().text_muted)
                            .child(detail),
                    )
                })
                .into_any_element(),
        )
    }
}

/// What the indicator would say, to tell whether a re-read changed it.
fn path_text(path: Option<PathInfo>) -> Option<String> {
    path.map(|p| p.to_string())
}

impl Focusable for RemoteSessionView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RemoteSessionView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .id("remote-session")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme().bg_base)
            .on_key_down(
                cx.listener(|this, event: &KeyDownEvent, _window, cx| this.on_key(event, cx)),
            )
            .child(self.render_header(cx));
        if self.showing == Showing::Conversation {
            // A flex column, so the pane stretches to a width it knows; as a
            // block child its compose box shrank to its own text in a narrow
            // window.
            return root.child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(self.conversation.clone()),
            );
        }

        let live = self
            .screen
            .as_ref()
            .is_some_and(|s| s.phase() == ScreenPhase::Live);
        if let Some(refusal) = self.screen.as_ref().and_then(|s| s.take_refusal()) {
            self.show_notice(
                format!("{} refused the input: {refusal}", self.host_name),
                cx,
            );
        }
        let notice = self
            .notice
            .as_ref()
            .filter(|(_, at)| at.elapsed() < NOTICE_FOR)
            .map(|(text, _)| {
                div()
                    .px(px(12.0))
                    .py(px(4.0))
                    .bg(theme().tint_warning_soft)
                    .text_size(px(12.0))
                    .text_color(theme().text_secondary)
                    .child(text.clone())
            });
        let grid = self.screen.as_ref().and_then(|s| s.grid()).map(|grid| {
            let source: Arc<dyn GridSource> = grid;
            div().flex_shrink_0().bg(theme().bg_base).child(
                TerminalGridElement::new(
                    source,
                    mono(),
                    px(self.font_size),
                    px(self.cell_width),
                    px(self.cell_height),
                )
                .cursor_visible(live),
            )
        });
        let body = div()
            .id("remote-screen")
            .flex_1()
            .min_h(px(0.0))
            .overflow_scroll()
            .track_scroll(&self.scroll)
            // The letterbox around a grid smaller than the window.
            .bg(theme().bg_sunken)
            .child(
                div()
                    .id("remote-screen-content")
                    .min_w_full()
                    .min_h_full()
                    .flex()
                    .flex_col()
                    .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _w, cx| {
                        this.on_wheel(event, cx)
                    }))
                    .children(grid),
            );
        root.children(notice).child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .relative()
                .flex()
                .flex_col()
                .child(body)
                .children(self.render_overlay()),
        )
    }
}
