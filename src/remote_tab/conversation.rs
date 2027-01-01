//! The conversation inside a remote tab (DEV-1272, R2-8 / R2-9): a session
//! on another Mac, laid out for this window.
//!
//! ```text
//!   The conversation, laid out for this window. The terminal stays on Studio.
//!   ↳ You asked  …                                         2h 14m ago
//!   ┌ the conversation (RichView), scrolls ──────────────────────────┐
//!   └────────────────────────────────────────────────────────────────┘
//!   WHAT CHANGED SINCE YOU LOOKED                  +181 −6 · not committed
//!   🔒 Wants to run a command   cargo test …   [Allow once] [Deny] Answer on its screen
//!   [ compose box — locked, saying why, while it can't send ]
//! ```
//!
//! The conversation is drawn by the same [`RichView`] a local session uses,
//! fed by the same per-line code ([`LineFeeds`]) from the raw lines the host
//! sends, so it wraps to this window and re-wraps as it resizes. Nothing here
//! changes the size of the session's terminal on the host.
//!
//! The parts around it are DEV-1353's, drawn from the host's own
//! [`CatchUpFacts`](crate::catch_up::facts::CatchUpFacts).

use std::time::{Duration, Instant, SystemTime};

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::loading::{self, Loading};
use crate::catch_up::facts::WantsNow;
use crate::catch_up::{gather, parts};
use crate::dispatch::protocol::{ErrorCode, Response};
use crate::remote::conversation::Feed;
use crate::remote::conversation_client::{ConversationPhase, RemoteConversation};
use crate::remote::files::Outgoing;
use crate::rich::attachments::Attachment;
use crate::rich::column::framed;
use crate::rich::compose_bar::{ComposeBar, ComposeBarEvent};
use crate::rich::{Conversation, RichView, RichViewEvent};
use crate::session_panel::plan::Draft;
use crate::settings::AgentKind;
use crate::theme::{theme, with_alpha};
use crate::transcript::{LineFeeds, TranscriptEvent};

/// How long a notice (a refused click, a prompt that did not go) stays up.
const NOTICE_FOR: Duration = Duration::from_secs(8);

/// Why the compose box cannot send right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    /// This Mac has `view` but not `control`.
    ViewOnly,
    /// No live stream to the host.
    NotConnected,
    /// A prompt from here is on its way.
    Sending,
    /// Waiting on a permission or something only its terminal can answer:
    /// a prompt typed now would land on that.
    Blocked,
}

impl Lock {
    pub fn text(self, host: &str) -> String {
        match self {
            Lock::ViewOnly => {
                format!("View only. {host} hasn't given this Mac control of its sessions.")
            }
            Lock::NotConnected => format!("Not connected to {host}. You can send once it's back."),
            Lock::Sending => "Sending…".into(),
            Lock::Blocked => "It's waiting on you. Answer that before sending a prompt.".into(),
        }
    }
}

/// Whether, and why not, the compose box may send. `wants` is what the
/// session last said it wants (`None` before the host has said).
pub fn compose_lock(
    can_control: bool,
    live: bool,
    sending: bool,
    wants: Option<&WantsNow>,
) -> Option<Lock> {
    if !can_control {
        return Some(Lock::ViewOnly);
    }
    if !live {
        return Some(Lock::NotConnected);
    }
    if sending {
        return Some(Lock::Sending);
    }
    match wants? {
        WantsNow::Permission { .. } | WantsNow::TerminalOnly { .. } => Some(Lock::Blocked),
        // Claude Code queues what it gets while it works (DEV-2016).
        WantsNow::Working { .. } | WantsNow::Nothing { .. } | WantsNow::Interrupted { .. } => None,
    }
}

/// What the empty message box says.
fn placeholder(host: &str, works: bool) -> String {
    let what = if works {
        "Queue a message for"
    } else {
        "Message"
    };
    format!("{what} the session on {host}…   (⏎ to send, ⇧⏎ for a new line)")
}

/// What a prompt's answer from the host means for this Mac: `None` when it
/// went, else what to say. `host` leads.
pub fn prompt_complaint(host: &str, result: &Response) -> Option<String> {
    match result {
        Response::Prompted { .. } => None,
        Response::Error {
            code: ErrorCode::PermissionDenied,
            ..
        } => Some(format!(
            "{host} hasn't given this Mac control, so the prompt wasn't sent."
        )),
        Response::Error {
            code: ErrorCode::SessionAwaitingPerson,
            ..
        } => Some(format!(
            "{host} is waiting on you for something else, so the prompt wasn't typed."
        )),
        Response::Error {
            code: ErrorCode::SessionBusy,
            ..
        } => Some(format!(
            "{host}'s session is busy, so the prompt wasn't typed. Try again when it finishes."
        )),
        Response::Error {
            code: ErrorCode::PromptDeliveryUnconfirmed,
            ..
        } => Some(format!(
            "The prompt was typed on {host}, but it hasn't started on it yet. It is most likely \
             waiting in the input box there."
        )),
        Response::Error { message, .. } => {
            Some(format!("{host} didn't take the prompt: {message}"))
        }
        _ => None,
    }
}

/// What stands over the conversation, and whether it offers the screen.
///
/// An ended session is said even while the stream is live: one that ended
/// before its first turn has no conversation, and the pane would be blank
/// (DEV-2211). Its screen is still there and shows why.
fn banner(host: &str, phase: ConversationPhase, ended: bool) -> Option<(String, bool)> {
    Some(match phase {
        ConversationPhase::Live if ended => (format!("This session has ended on {host}."), true),
        ConversationPhase::Live => return None,
        ConversationPhase::Connecting => (format!("Connecting to {host}…"), false),
        ConversationPhase::Unreachable => (
            format!(
                "{host} is unreachable. Showing what arrived; it carries on by itself when it's \
                 back."
            ),
            false,
        ),
        ConversationPhase::Unavailable(message) => (
            format!("{host} isn't showing this conversation: {message}"),
            true,
        ),
        ConversationPhase::Unsupported => (
            format!(
                "Allele on {host} is too old to show the conversation here. Update Allele on \
                 {host}; its screen still works."
            ),
            true,
        ),
    })
}

/// What the pane asks the tab to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConversationEvent {
    /// "Answer on its screen" / "Open its terminal": show the mirror.
    ShowScreen,
}

struct Sending {
    text: String,
    attachments: Vec<Attachment>,
    /// What the user said about the plan, when that is what it says.
    draft: Option<Draft>,
    /// The stream it went on, which is the one that answers.
    stream: u64,
}

pub struct ConversationPane {
    pub(super) conversation: RemoteConversation,
    pub(super) host_name: SharedString,
    font_size: f32,
    tool_visibility: std::collections::HashMap<String, bool>,
    pub(super) rich: Entity<RichView>,
    feeds: Option<LineFeeds>,
    /// Lines go here, out of sight, until all there was has arrived.
    loading: Option<Loading>,
    /// What arrived while the last of those were being read.
    after: Option<Vec<Feed>>,
    _shown: Task<()>,
    pub(super) compose: Entity<ComposeBar>,
    /// The host said, in its hello, that this Mac holds `control`.
    pub(super) can_control: bool,
    /// Its agent's process ended there, as the session list says.
    pub(super) ended: bool,
    /// Whether the side panel belongs on screen: this tab is, the user wants
    /// the panel and there is room.
    pub(super) panel_shown: bool,
    pub(super) panel_ui: crate::session_panel::draw::Ui,
    /// How wide the side panel may get.
    pub(super) panel_widest: f32,
    pub(super) draft: Draft,
    /// A prompt on its way, put back if it does not go.
    sending: Option<Sending>,
    /// The file a click asked for, and the one on screen.
    pub(super) wanted: Option<super::file::Wanted>,
    pub(super) file: Option<super::file::OpenFile>,
    pub(super) _reading: Task<()>,
    notice: Option<(SharedString, Instant)>,
    _redraw: Task<()>,
    _clock: Task<()>,
}

impl Sending {
    /// The other Mac has its files now.
    fn forget(self) {
        let paths: Vec<_> = self.attachments.into_iter().map(|a| a.path).collect();
        crate::remote::files::remove(&paths);
    }
}

impl EventEmitter<ConversationEvent> for ConversationPane {}

impl ConversationPane {
    pub fn new(
        conversation: RemoteConversation,
        host_name: String,
        font_size: f32,
        tool_visibility: std::collections::HashMap<String, bool>,
        cx: &mut Context<Self>,
    ) -> Self {
        // Files wait in a folder of their own until they are sent. The
        // session's id comes from the other Mac, so it names no folder.
        let waiting = uuid::Uuid::new_v4().to_string();
        let folder = waiting.clone();
        cx.on_release(move |_, _| crate::rich::attachments::cleanup_session(&folder))
            .detach();
        let compose = cx.new(|cx| {
            let mut bar = ComposeBar::new(cx, font_size, waiting)
                .with_largest_file(crate::remote::files::MAX_FILE_BYTES);
            bar.allow_attachments(false, cx);
            bar.set_placeholder(placeholder(&host_name, false));
            bar
        });
        cx.subscribe(
            &compose,
            |this: &mut Self, _bar, event: &ComposeBarEvent, cx| match event {
                ComposeBarEvent::Submit { text, attachments } => {
                    this.send_prompt(text.clone(), attachments.clone(), cx)
                }
            },
        )
        .detach();

        let mut ticks = conversation.ticks();
        // Everything the host sends, and every phase change, is taken in as
        // it arrives, not when the pane is next drawn: a hidden tab keeps
        // up too. Skipped under test, like the mirror's: its wakes come
        // from the service's runtime threads.
        let redraw = if cfg!(test) {
            Task::ready(())
        } else {
            cx.spawn(async move |this, cx| {
                while ticks.changed().await.is_ok() {
                    if this.update(cx, |v, cx| v.take_in(cx)).is_err() {
                        break;
                    }
                }
            })
        };
        // "3m 40s so far" while it works.
        let clock = if cfg!(test) {
            Task::ready(())
        } else {
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let working = this.update(cx, |v, cx| {
                    v.watch_panel(cx);
                    v.show_if_loaded(cx);
                    // How old it is, too, once it is.
                    let working = v.conversation.live_until().is_some()
                        || v.conversation
                            .status()
                            .is_some_and(|s| matches!(s.facts.wants, WantsNow::Working { .. }));
                    if working {
                        cx.notify();
                    }
                });
                if working.is_err() {
                    break;
                }
            })
        };
        let rich = Self::new_rich(
            &host_name,
            font_size,
            &tool_visibility,
            AgentKind::Claude,
            cx,
        );
        Self {
            conversation,
            host_name: host_name.into(),
            font_size,
            tool_visibility,
            rich,
            feeds: None,
            loading: None,
            after: None,
            _shown: Task::ready(()),
            compose,
            can_control: false,
            ended: false,
            panel_shown: false,
            panel_ui: Default::default(),
            panel_widest: 0.0,
            draft: Draft::default(),
            sending: None,
            wanted: None,
            file: None,
            _reading: Task::ready(()),
            notice: None,
            _redraw: redraw,
            _clock: clock,
        }
    }

    fn new_rich(
        host_name: &str,
        font_size: f32,
        tool_visibility: &std::collections::HashMap<String, bool>,
        agent: AgentKind,
        cx: &mut Context<Self>,
    ) -> Entity<RichView> {
        let empty = loading::message(host_name, &Default::default());
        let visibility = tool_visibility.clone();
        let rich = cx.new(|cx| {
            // The id scopes attachment storage, unused without a compose bar.
            RichView::new(cx, String::new(), font_size, visibility, agent)
                .without_compose()
                .with_empty_message(empty)
        });
        cx.subscribe(
            &rich,
            |this: &mut Self, _rich, event: &RichViewEvent, cx| {
                let url = match event {
                    RichViewEvent::OpenLink { url } => url,
                    RichViewEvent::OpenPlan => {
                        this.panel_ui.view = crate::session_panel::draw::View::Plan;
                        return cx.notify();
                    }
                    _ => return,
                };
                this.open_link(url, None, cx);
            },
        )
        .detach();
        rich
    }

    pub fn set_ended(&mut self, ended: bool, cx: &mut Context<Self>) {
        if self.ended != ended {
            self.ended = ended;
            cx.notify();
        }
    }

    pub fn set_titles(&mut self, host_name: &str, can_control: bool) {
        if self.host_name.as_ref() != host_name {
            self.host_name = host_name.to_string().into();
        }
        self.can_control = can_control;
    }

    pub fn show_panel(&mut self, shown: bool, widest: f32, cx: &App) {
        self.panel_widest = widest;
        if shown && !self.panel_shown {
            self.panel_ui.opened();
        }
        self.panel_shown = shown;
        self.watch_panel(cx);
    }

    /// The host gathers for the panel only while somebody can see it.
    fn watch_panel(&self, cx: &App) {
        let seen = self.panel_shown && cx.active_window().is_some();
        self.conversation.watch_panel(seen);
    }

    pub fn phase(&self) -> ConversationPhase {
        self.conversation.phase()
    }

    pub fn path(&self) -> Option<crate::remote::transport::PathInfo> {
        self.conversation.path()
    }

    pub fn compose_focus(&self, cx: &App) -> FocusHandle {
        self.compose.read(cx).focus_handle(cx)
    }

    pub(super) fn show_notice(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some((text.into(), Instant::now()));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_FOR).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    /// Take in what the host sent: lines into the conversation, answers to
    /// clicks and prompts as notices.
    pub fn take_in(&mut self, cx: &mut Context<Self>) {
        let feed = self.conversation.take_feed();
        if !feed.is_empty() {
            self.apply(feed, cx);
        }
        self.show_if_loaded(cx);
        for (_, outcome) in self.conversation.take_answers() {
            if let Some(complaint) = outcome.complaint() {
                self.show_notice(format!("{} {complaint}.", self.host_name), cx);
            }
        }
        for outcome in self.conversation.take_panel_answers() {
            if let Some(complaint) = outcome.complaint() {
                self.show_notice(format!("{} {complaint}.", self.host_name), cx);
            }
        }
        self.take_files(cx);
        for result in self.conversation.take_prompt_results() {
            let sent = self.sending.take();
            if let Some(complaint) = prompt_complaint(&self.host_name, &result) {
                // Not typed there (or not seen to start): give the words back.
                let unconfirmed = matches!(
                    result,
                    Response::Error {
                        code: ErrorCode::PromptDeliveryUnconfirmed,
                        ..
                    }
                );
                match sent {
                    Some(sent) if !unconfirmed => self.give_back(sent, cx),
                    Some(sent) => sent.forget(),
                    None => {}
                }
                self.show_notice(complaint, cx);
            } else if let Some(sent) = sent {
                sent.forget();
            }
        }
        let live = self.conversation.phase() == ConversationPhase::Live;
        let stream = self.conversation.stream();
        let lost = |s: &mut Sending| !live || s.stream != stream;
        if let Some(sent) = self.sending.take_if(lost) {
            self.give_back(sent, cx);
            let host = &self.host_name;
            let text = format!(
                "The link to {host} was lost before it said your message arrived. \
                 See if it is in the conversation before you send it again."
            );
            self.show_notice(text, cx);
        }
        let takes_files = self.conversation.offers_files();
        self.compose
            .update(cx, |bar, cx| bar.allow_attachments(takes_files, cx));
        cx.notify();
    }

    fn apply(&mut self, feed: Vec<Feed>, cx: &mut Context<Self>) {
        let agent = self.conversation.agent().unwrap_or(AgentKind::Claude);
        let mut events: Vec<TranscriptEvent> = Vec::new();
        let mut lines = Vec::new();
        for item in feed {
            match item {
                Feed::Clear => {
                    // Flush what came before the clear into the old view; it
                    // is about to be replaced anyway.
                    events.clear();
                    lines.clear();
                    self.after = None;
                    self._shown = Task::ready(());
                    self.loading = Some(Loading::start(agent, self.tool_visibility.clone(), cx));
                    self.rich = Self::new_rich(
                        &self.host_name,
                        self.font_size,
                        &self.tool_visibility,
                        agent,
                        cx,
                    );
                }
                Feed::Line {
                    file,
                    end,
                    text,
                    sender,
                } if self.loading.is_some() => {
                    lines.push(loading::Line {
                        file,
                        end,
                        text,
                        sender,
                    });
                }
                Feed::End {
                    lines: end,
                    read_to,
                } => self.show_end(end, read_to, agent, cx),
                line if self.after.is_some() => self.after.get_or_insert_default().push(line),
                Feed::Line {
                    file, text, sender, ..
                } => {
                    let feeds = self.feeds.get_or_insert_with(|| LineFeeds::new(agent));
                    events.extend(feeds.apply(&file, &text, sender));
                }
            }
        }
        if let Some(loading) = self.loading.as_ref().filter(|_| !lines.is_empty()) {
            loading.add(lines);
        }
        if events.is_empty() {
            return;
        }
        self.rich.update(cx, |rv, cx| {
            for event in events {
                // Nothing answers an interruption.
                let gets_a_reply = matches!(&event, TranscriptEvent::UserPrompt(prompt)
                    if !prompt.text.starts_with(crate::interrupted::MARKER));
                rv.add(event, cx);
                if gets_a_reply {
                    rv.show_awaiting(cx);
                }
            }
        });
    }

    /// Show the end of a long conversation while the whole of it arrives.
    fn show_end(&mut self, end: Vec<Feed>, read_to: u64, agent: AgentKind, cx: &mut Context<Self>) {
        let Some(loading) = &mut self.loading else {
            return;
        };
        let mut feeds = LineFeeds::new(agent);
        let mut conversation = Conversation::new(self.tool_visibility.clone());
        for line in end {
            if let Feed::Line {
                file, text, sender, ..
            } = line
            {
                conversation.add(feeds.apply(&file, &text, sender));
            }
        }
        let next_id = conversation.next_id();
        loading.shows_end(loading::End { read_to, next_id });
        self.rich
            .update(cx, |rv, cx| rv.replace(conversation, None, cx));
    }

    /// Show the conversation, at its end, once what there was has arrived.
    /// Until then, how much has.
    fn show_if_loaded(&mut self, cx: &mut Context<Self>) {
        let received = self.conversation.received();
        let Some(loading) = self.loading.take_if(|l| l.is_over(&received)) else {
            if self.loading.is_some() {
                let text = loading::message(&self.host_name, &received);
                self.rich
                    .update(cx, |rv, cx| rv.set_empty_message(text, cx));
            }
            return;
        };
        self.after = Some(Vec::new());
        let built = loading.finish();
        // Replaced, and so stopped, if the conversation starts again.
        self._shown = cx.spawn(async move |this, cx| {
            let built = built.await;
            let _ = this.update(cx, |this, cx| {
                let host = &this.host_name;
                let empty =
                    format!("Nothing in this conversation yet. It shows here as {host} writes it.");
                this.rich.update(cx, |rv, cx| {
                    rv.set_empty_message(empty, cx);
                    rv.replace(built.conversation, built.moved, cx);
                });
                this.feeds = Some(built.feeds);
                let after = this.after.take().unwrap_or_default();
                this.apply(after, cx);
                cx.notify();
            });
        });
    }

    fn lock(&self) -> Option<Lock> {
        let status = self.conversation.status();
        compose_lock(
            self.can_control,
            self.conversation.phase() == ConversationPhase::Live,
            self.sending.is_some(),
            status.as_ref().map(|s| &s.facts.wants),
        )
    }

    fn give_back(&mut self, sent: Sending, cx: &mut Context<Self>) {
        if let Some(draft) = sent.draft {
            self.draft.give_back(draft);
            return cx.notify();
        }
        self.compose.update(cx, |bar, cx| {
            bar.restore(&sent.text, cx);
            bar.restore_attachments(sent.attachments, cx);
        });
    }

    fn send_prompt(&mut self, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        self.send(text, attachments, None, cx);
    }

    /// Whether it is on its way. If not, it was given back.
    pub(super) fn send(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        draft: Option<Draft>,
        cx: &mut Context<Self>,
    ) -> bool {
        let sending = Sending {
            text,
            attachments,
            draft,
            stream: self.conversation.stream(),
        };
        // The box refuses to submit while locked; this is the last word.
        if self.lock().is_some() {
            self.give_back(sending, cx);
            return false;
        }
        let files = sending.attachments.iter().map(|a| Outgoing {
            path: a.path.clone(),
            number: a.number,
        });
        let files: Vec<_> = files.collect();
        let went = if files.is_empty() {
            self.conversation.send_prompt(&sending.text)
        } else {
            let text = sending.text.clone();
            self.conversation.send_with_files(text, files)
        };
        let is_sent = went.is_ok();
        match went {
            Ok(()) => self.sending = Some(sending),
            Err(e) => {
                self.give_back(sending, cx);
                self.show_notice(format!("Not sent: {e}."), cx);
            }
        }
        cx.notify();
        is_sent
    }

    /// As if a message about the plan were on its way.
    #[cfg(test)]
    pub(super) fn sent_for_test(&mut self, text: &str, draft: Draft) {
        self.sending = Some(Sending {
            text: text.into(),
            attachments: Vec::new(),
            draft: Some(draft),
            stream: self.conversation.stream(),
        });
    }

    pub(super) fn answer(&mut self, allow: bool, cx: &mut Context<Self>) {
        let Some(prompt_id) = self.conversation.status().and_then(|s| s.prompt_id) else {
            return;
        };
        if !self.can_control {
            let text = format!(
                "View only. {} hasn't given this Mac control, so it can't answer.",
                self.host_name
            );
            self.show_notice(text, cx);
            return;
        }
        if let Err(e) = self.conversation.answer(prompt_id, allow) {
            self.show_notice(format!("Not sent: {e}."), cx);
        }
    }

    fn actions(&self, cx: &mut Context<Self>) -> parts::WantsActions {
        let weak = cx.entity().downgrade();
        let (w1, w2) = (weak.clone(), weak.clone());
        parts::WantsActions {
            allow_once: std::rc::Rc::new(move |_w, cx| {
                let _ = w1.update(cx, |this, cx| this.answer(true, cx));
            }),
            deny: std::rc::Rc::new(move |_w, cx| {
                let _ = w2.update(cx, |this, cx| this.answer(false, cx));
            }),
            open_terminal: std::rc::Rc::new(move |_w, cx| {
                let _ = weak.update(cx, |_, cx| cx.emit(ConversationEvent::ShowScreen));
            }),
        }
    }

    /// Over the conversation, when the session ended or the stream is not
    /// live: why, keeping what arrived on screen.
    fn render_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (text, show_screen) = banner(&self.host_name, self.conversation.phase(), self.ended)?;
        let text = match self.conversation.live_until() {
            Some(at) => format!(
                "{text} This is from {}.",
                crate::decisions::ago(gather::epoch_secs(at))
            ),
            None => text,
        };
        Some(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(12.0))
                .py(px(5.0))
                .bg(theme().tint_warning_soft)
                .text_size(px(12.0))
                .text_color(theme().text_secondary)
                .child(div().flex_1().min_w(px(0.0)).child(text))
                .when(show_screen, |d| {
                    d.child(
                        div()
                            .id("conversation-banner-screen")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_color(theme().info)
                            .hover(|s| s.underline())
                            .child("Show its screen")
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(ConversationEvent::ShowScreen)),
                            ),
                    )
                })
                .into_any_element(),
        )
    }
}

impl Render for ConversationPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = gather::epoch_secs(SystemTime::now());
        let status = self.conversation.status();
        let lock = self.lock();
        let lock_text = lock.map(|l| SharedString::from(l.text(&self.host_name)));
        let works = status.as_ref().map(|s| &s.facts.wants);
        let works = matches!(works, Some(WantsNow::Working { .. }));
        let hint = placeholder(&self.host_name, works);
        self.compose.update(cx, |bar, cx| {
            bar.set_placeholder(hint);
            bar.set_lock(lock_text, cx)
        });
        let font_size = self.font_size;
        // The panel says what the rows around the conversation would.
        let panel = self.render_side_panel(cx);
        let around = panel.is_none();
        let live = self.conversation.phase() == ConversationPhase::Live;
        // The host's own words. An old one would count on for ever.
        let working = self.conversation.panel().and_then(|facts| facts.working);
        let working = working.filter(|_| live && !around);
        let plan = self.plan_card(cx).filter(|_| !around);
        self.rich.update(cx, |rich, cx| {
            rich.set_working(working, cx);
            rich.set_plan(plan, cx);
        });

        let caption = div()
            .text_size(px(11.5))
            .text_color(theme().text_faint)
            .child(format!(
                "The conversation, laid out for this window. The terminal stays on {}.",
                self.host_name
            ));
        let mut top = div().flex().flex_col().gap(px(6.0)).child(caption);
        if let Some(prompt) = status.as_ref().and_then(|s| s.facts.prompt.as_ref()) {
            top = top.child(parts::prompt_line(prompt, now));
        }

        let mut bottom = div().flex().flex_col().gap(px(8.0));
        let mut has_bottom = false;
        if let Some(status) = &status {
            let working = matches!(status.facts.wants, WantsNow::Working { .. });
            if let Some(summary) = status
                .facts
                .changes
                .as_ref()
                .filter(|_| around)
                .and_then(|c| parts::change_summary(c, working))
            {
                bottom = bottom.child(summary);
                has_bottom = true;
            }
            // Finished wants nothing, and says so by leaving the row out,
            // as the pop-over does.
            let in_panel = matches!(
                status.facts.wants,
                WantsNow::Permission { .. }
                    | WantsNow::TerminalOnly { .. }
                    | WantsNow::Working { .. }
            );
            let wants = !matches!(status.facts.wants, WantsNow::Nothing { .. });
            if wants && (around || !in_panel) {
                let actions = self.actions(cx);
                // View only, or not connected: the row reads, but offers only
                // the screen, which works either way.
                let actions = if self.can_control && live {
                    actions
                } else {
                    parts::WantsActions {
                        allow_once: std::rc::Rc::new(|_, _| {}),
                        deny: std::rc::Rc::new(|_, _| {}),
                        open_terminal: actions.open_terminal,
                    }
                };
                let answerable = self.can_control && live;
                let row =
                    if answerable || !matches!(status.facts.wants, WantsNow::Permission { .. }) {
                        parts::wants_now_row_fit(
                            &status.facts.wants,
                            now,
                            Some(&actions),
                            parts::RowFit::OTHER_MAC,
                        )
                    } else {
                        parts::wants_now_row_fit(
                            &status.facts.wants,
                            now,
                            None,
                            parts::RowFit::OTHER_MAC,
                        )
                    };
                bottom = bottom.child(row);
                has_bottom = true;
            }
        }

        let notice = self
            .notice
            .as_ref()
            .filter(|(_, at)| at.elapsed() < NOTICE_FOR)
            .map(|(text, _)| {
                div()
                    .px(px(12.0))
                    .py(px(4.0))
                    .bg(with_alpha(theme().attention, 0.10))
                    .text_size(px(12.0))
                    .text_color(theme().text_secondary)
                    .child(text.clone())
            });

        let rest = self.loading.as_ref().filter(|l| l.has_end()).map(|_| {
            div()
                .flex_shrink_0()
                .px(px(12.0))
                .py(px(4.0))
                .text_size(px(12.0))
                .text_color(theme().text_dim)
                .child(loading::rest_message(&self.conversation.received()))
        });

        let fetching = self.conversation.fetching().map(|path| {
            div()
                .flex_shrink_0()
                .px(px(12.0))
                .py(px(4.0))
                .text_size(px(12.0))
                .text_color(theme().text_dim)
                .child(format!("Getting {path} from {}…", self.host_name))
        });
        let shown = match self.render_file(font_size, cx) {
            Some(file) => file,
            None => self.rich.clone().into_any_element(),
        };

        let conversation = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .when(around, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .px(px(12.0))
                        .pt(px(10.0))
                        .pb(px(4.0))
                        .child(framed(font_size, top)),
                )
            })
            .child(div().flex_1().min_h(px(0.0)).overflow_hidden().child(shown))
            .when(has_bottom, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .px(px(12.0))
                        .pt(px(6.0))
                        .pb(px(8.0))
                        .border_t_1()
                        .border_color(theme().border_subtle)
                        .child(framed(font_size, bottom)),
                )
            })
            .child(self.compose.clone());
        div()
            .id("remote-conversation")
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .bg(theme().bg_base)
            .children(self.render_banner(cx))
            .children(rest)
            .children(fetching)
            .children(notice)
            .child(
                div()
                    // Or text as wide as the panel is laid out as no width at
                    // all: one letter to a line (DEV-2013).
                    .w_full()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_row()
                    .child(conversation)
                    .children(panel),
            )
    }
}

#[cfg(test)]
mod tests {
    // Named imports, not `super::*`: gpui's glob shadows `#[test]`.
    use super::{banner, compose_lock, prompt_complaint, ConversationPhase, Lock};
    use crate::catch_up::facts::{TerminalAsk, WantsNow};
    use crate::dispatch::protocol::{ErrorCode, Response};

    fn permission() -> WantsNow {
        WantsNow::Permission {
            tool: "Bash".into(),
            purpose: "run a command".into(),
            target: Some("cargo test".into()),
        }
    }

    /// One that ended before its first turn was a blank pane (DEV-2211).
    #[test]
    fn an_ended_session_says_so_and_offers_its_screen() {
        let said = banner("Desk", ConversationPhase::Live, true);
        assert_eq!(said, Some(("This session has ended on Desk.".into(), true)));
        assert_eq!(banner("Desk", ConversationPhase::Live, false), None);
        let (text, _) = banner("Desk", ConversationPhase::Unreachable, true).unwrap();
        assert!(text.contains("unreachable"), "what was last heard is old");
    }

    #[test]
    fn a_view_only_mac_cannot_send() {
        let nothing = WantsNow::Nothing { finished_at: None };
        assert_eq!(
            compose_lock(false, true, false, Some(&nothing)),
            Some(Lock::ViewOnly)
        );
        assert!(Lock::ViewOnly.text("Studio").contains("View only"));
    }

    #[test]
    fn compose_is_refused_while_blocked_on_a_permission() {
        assert_eq!(
            compose_lock(true, true, false, Some(&permission())),
            Some(Lock::Blocked)
        );
    }

    #[test]
    fn compose_is_refused_while_blocked_on_a_menu() {
        let menu = WantsNow::TerminalOnly {
            ask: TerminalAsk::Plan,
        };
        assert_eq!(
            compose_lock(true, true, false, Some(&menu)),
            Some(Lock::Blocked)
        );
    }

    #[test]
    fn a_message_can_be_sent_while_it_works() {
        let working = WantsNow::Working {
            activity: None,
            since: 0,
        };
        assert_eq!(compose_lock(true, true, false, Some(&working)), None);
        // One at a time, and never without control.
        let sending = compose_lock(true, true, true, Some(&working));
        assert_eq!(sending, Some(Lock::Sending));
        let watching = compose_lock(false, true, false, Some(&working));
        assert_eq!(watching, Some(Lock::ViewOnly));
        assert!(super::placeholder("Studio", true).starts_with("Queue"));
        assert!(super::placeholder("Studio", false).starts_with("Message"));
    }

    #[test]
    fn a_finished_or_interrupted_session_takes_a_prompt() {
        let finished = WantsNow::Nothing { finished_at: None };
        let interrupted = WantsNow::Interrupted { quit_at: None };
        assert_eq!(compose_lock(true, true, false, Some(&finished)), None);
        assert_eq!(compose_lock(true, true, false, Some(&interrupted)), None);
    }

    #[test]
    fn nothing_is_sent_while_disconnected_or_already_sending() {
        let finished = WantsNow::Nothing { finished_at: None };
        assert_eq!(
            compose_lock(true, false, false, Some(&finished)),
            Some(Lock::NotConnected)
        );
        assert_eq!(
            compose_lock(true, true, true, Some(&finished)),
            Some(Lock::Sending)
        );
    }

    #[test]
    fn before_the_host_says_what_it_wants_the_box_is_open() {
        // The host refuses anything it cannot take, so a box that opens a
        // moment early costs nothing.
        assert_eq!(compose_lock(true, true, false, None), None);
    }

    #[test]
    fn the_panel_says_why_it_takes_no_answer() {
        let cannot = |live, control| super::super::panel::cannot_answer(live, control, "Studio");
        assert_eq!(cannot(true, true), None);
        assert!(cannot(true, false).unwrap().contains("View only"));
        assert!(cannot(false, true).unwrap().contains("Not connected"));
    }

    #[test]
    fn a_prompt_that_went_says_nothing() {
        let ok = Response::Prompted {
            session: crate::dispatch::protocol::InterruptedSession {
                session_id: "s".into(),
                name: "n".into(),
                was_state: crate::dispatch::protocol::SessionState::ResponseReady,
                now_state: crate::dispatch::protocol::SessionState::Running,
            },
        };
        assert_eq!(prompt_complaint("Studio", &ok), None);
        let refused = Response::Error {
            code: ErrorCode::PermissionDenied,
            message: "x".into(),
        };
        assert!(prompt_complaint("Studio", &refused)
            .unwrap()
            .contains("hasn't given this Mac control"));
    }
}
