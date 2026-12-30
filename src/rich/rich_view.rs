//! RichView — GPUI view that renders the activity feed of a Claude Code
//! session as a READ-ONLY sidecar companion to the PTY terminal view.
//!
//! This view does NOT spawn, drive, or otherwise communicate with the
//! `claude` CLI. It renders events fed in from the outside (the caller
//! tails Claude Code's own JSONL transcript and pipes events in via
//! `apply_event`). User prompts composed here are emitted upward via
//! `RichViewEvent::Submit` for the caller to route through the existing
//! interactive PTY — the same path the Scratch Pad uses.
//!
//! Pattern:
//!   - Entity<RichView> is the view handle
//!   - Caller drives a file tailer and calls `apply_event` per new event
//!   - Caller calls `set_busy` to lock/unlock the ComposeBar
//!   - Render walks the document blocks and produces styled GPUI elements

use crate::theme::{theme, with_alpha};
use crate::transcript::TranscriptEvent;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use similar::{ChangeTag, TextDiff};

use super::column::{framed, mono_width, scroll_x, terminal_prose_width};
use super::compose_bar::{ComposeBar, ComposeBarEvent};
use super::conversation::Conversation;
use super::document::{short_path, truncate_to_char_boundary, Block, BlockId, BlockKind};
use super::links;
use super::locus_status::Stage;
use super::markdown::{half_line, TypeStyle};
use super::narrative::{Annotation, NarrativeRole, StageSource};
use super::permissions::{PermissionAction, PermissionRequest, RiskLevel};
use super::reader::{JumpKind, UnreadTracker};
use super::scrollbar;
use super::selection::{self, Selection};
use super::sent_files;
use super::tool_output::{render_pictures, render_text, Opened, Part, THUMBNAIL};
use super::working::Working;
use crate::stream::{NoticeKind, Prompt, RichEvent, Sender};
use crate::text_input::{TextInput, TextInputEvent};

// ── Catppuccin Mocha palette (matching terminal) ──────────────────

// ── Events emitted to parent ──────────────────────────────────────

pub enum RichViewEvent {
    /// User pressed Enter in the compose bar. The parent is responsible
    /// for routing this into the PTY (via bracketed paste) using the same
    /// path the Scratch Pad uses. `attachments` is the list of files the
    /// user dragged/pasted/picked; the parent decides the on-wire format
    /// (e.g. `@path\n` prefix convention).
    Submit {
        text: String,
        attachments: Vec<super::attachments::Attachment>,
    },
    /// User clicked "Allow" on a permission request block. The parent
    /// should send Enter to the session's PTY to approve the tool call.
    AllowPermission,
    /// User clicked "Reject". The parent should send the decline keystroke
    /// (Escape) to the session's PTY so the tool call is refused (DEV-78).
    RejectPermission,
    /// User clicked "Open in terminal". The parent should switch to the
    /// terminal tab so the user can resolve the prompt manually (DEV-78).
    OpenTerminal,
    /// User clicked "Stop" beside what the session is doing.
    Stop,
    /// User clicked what Claude Code suggests saying next.
    SendSuggestion { text: String },
    /// User clicked a link in the agent's prose. `url` is the raw markdown
    /// destination. The parent routes it as an agent-origin deep link, which
    /// confines file targets to this session's clone (DEV-1252).
    OpenLink { url: String },
    /// User clicked the plan that waits for them. The side panel shows it.
    OpenPlan,
}

// ── View ──────────────────────────────────────────────────────────

pub struct RichView {
    focus_handle: FocusHandle,
    /// What is said. Everything else here is how it is shown.
    conversation: Conversation,
    compose_bar: Entity<ComposeBar>,
    font_size: f32,
    /// What the reader opened or closed inside tool calls (DEV-576).
    pub(super) opened: Opened,
    pub(super) selection: Selection,
    /// Rail runs the reader has opened (DEV-575), by the run's first block id.
    ///
    /// Kept here rather than on `Block.collapsed`: whether the rail is open is
    /// a different question from whether a given call's input JSON is
    /// expanded, and sharing one flag would answer both at once.
    expanded_rails: std::collections::HashSet<super::document::BlockId>,
    /// Finished work the reader opened, by its first block (DEV-2048).
    open_work: std::collections::HashSet<super::document::BlockId>,
    /// What to call the agent when a turn's prose is attributed (DEV-574).
    /// Derived from the session's configured agent, so an OpenCode session
    /// does not get labelled "Claude".
    agent_label: SharedString,
    /// Only Claude Code's commands are known.
    is_claude: bool,
    /// Whether the compose bar is locked because a turn is in flight.
    /// Driven externally via `set_busy` — the sidecar view itself never
    /// computes this, since busy state depends on the PTY/transcript
    /// observation loop the parent owns.
    busy: bool,
    /// GPUI virtual list state — only renders visible blocks + overdraw,
    /// giving O(visible) render cost instead of O(total).
    list_state: ListState,
    /// Seq (BlockId) most recently jumped to, so repeated clicks on a nav
    /// chip cycle through that category's targets (DEV-75).
    last_jump_seq: Option<usize>,
    /// "Since last viewed" tracker (DEV-76). Baselined on first non-empty
    /// render so pre-existing history counts as read; blocks that arrive
    /// afterwards are unread until acknowledged.
    unread: UnreadTracker,
    unread_baselined: bool,
    scrollbar: scrollbar::ScrollBar,
    /// Transcript search (DEV-75): embedded query input, whether the search
    /// bar is open, matching block seqs, and the current match position.
    search_input: Entity<TextInput>,
    search_open: bool,
    search_matches: Vec<usize>,
    search_pos: usize,
    /// What the session is doing, drawn above the compose bar.
    working: Option<Working>,
    /// What Claude Code suggests saying next, one click from being sent.
    suggestion: Option<SharedString>,
    pub(super) plan: Option<super::PlanCard>,
    /// How many tokens fit in the session's context, once Claude Code said.
    context_window: Option<u64>,
    pub(super) pictures: super::pictures::Pictures,
    /// The session id was just copied, and the line says so.
    copied: Option<Task<()>>,
    /// Draw the compose bar under the feed. Off where the parent draws its
    /// own below other parts (the remote conversation view, DEV-1272).
    compose_visible: bool,
    /// What an empty conversation says, when it is not waiting on a reply.
    empty_message: SharedString,
    /// Where the session works, if that is on this Mac.
    folder: Option<std::path::PathBuf>,
}

impl EventEmitter<RichViewEvent> for RichView {}

impl RichView {
    /// Create a new sidecar Rich view.
    ///
    /// `session_id` is used only for per-session attachment scoping
    /// (`~/.allele/attachments/<session_id>/`). The view does not start a
    /// CLI process and does not tail files itself — the caller drives both.
    pub fn new(
        cx: &mut Context<Self>,
        session_id: String,
        font_size: f32,
        tool_visibility: std::collections::HashMap<String, bool>,
        agent_kind: crate::settings::AgentKind,
    ) -> Self {
        let compose_bar = cx.new(|cx| Self::message_box(cx, session_id, font_size));
        Self::around(cx, compose_bar, font_size, tool_visibility, agent_kind)
    }

    /// The message box a view draws under its conversation.
    pub fn message_box(
        cx: &mut Context<ComposeBar>,
        session_id: String,
        font_size: f32,
    ) -> ComposeBar {
        ComposeBar::new(cx, font_size, session_id).above_a_line()
    }

    /// A view around a message box that was there before it, and may outlive it.
    pub fn around(
        cx: &mut Context<Self>,
        compose_bar: Entity<ComposeBar>,
        font_size: f32,
        tool_visibility: std::collections::HashMap<String, bool>,
        agent_kind: crate::settings::AgentKind,
    ) -> Self {
        let focus_handle = cx.focus_handle();

        // Re-emit compose bar submits upward so the parent can route to
        // the PTY. The view never writes to `claude`'s stdin directly.
        cx.subscribe(
            &compose_bar,
            |_this: &mut Self, _bar, event: &ComposeBarEvent, cx| match event {
                ComposeBarEvent::Submit { text, attachments } => {
                    cx.emit(RichViewEvent::Submit {
                        text: text.clone(),
                        attachments: attachments.clone(),
                    });
                }
            },
        )
        .detach();

        let list_state = ListState::new(0, ListAlignment::Bottom, px(200.0));

        // DEV-75: embedded search input. Changed → recompute matches;
        // Submitted (Enter) → advance to the next match.
        let search_input = cx.new(|cx| TextInput::new(cx, "", "Search transcript…"));
        cx.subscribe(
            &search_input,
            |this: &mut Self, _input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed => this.recompute_search(cx),
                TextInputEvent::Submitted => this.search_step(1, cx),
            },
        )
        .detach();

        cx.on_release(|this, cx| {
            let empty = Conversation::new(Default::default());
            drop_elsewhere(std::mem::replace(&mut this.conversation, empty), cx);
        })
        .detach();

        Self {
            focus_handle,
            conversation: Conversation::new(tool_visibility),
            compose_bar,
            font_size,
            opened: Opened::default(),
            selection: Selection::default(),
            expanded_rails: std::collections::HashSet::new(),
            open_work: std::collections::HashSet::new(),
            agent_label: agent_display_name(agent_kind).into(),
            is_claude: agent_kind == crate::settings::AgentKind::Claude,
            busy: false,
            working: None,
            suggestion: None,
            plan: None,
            context_window: None,
            pictures: Default::default(),
            copied: None,
            list_state,
            last_jump_seq: None,
            unread: UnreadTracker::new(),
            unread_baselined: false,
            scrollbar: Default::default(),
            search_input,
            search_open: false,
            search_matches: Vec::new(),
            search_pos: 0,
            compose_visible: true,
            empty_message: "Send a message to start.".into(),
            folder: None,
        }
    }

    /// Follow the terminal's font size setting while open.
    pub fn set_font_size(&mut self, font_size: f32, cx: &mut Context<Self>) {
        self.font_size = font_size;
        self.compose_bar
            .update(cx, |bar, cx| bar.set_font_size(font_size, cx));
        // Every block has a new height; the reader keeps their place.
        self.list_state.remeasure();
        cx.notify();
    }

    /// Leave the compose bar out: the parent draws one of its own.
    pub fn without_compose(mut self) -> Self {
        self.compose_visible = false;
        self
    }

    /// The session works in `folder` on this Mac, so the files it sends can be
    /// read here.
    pub fn with_files_in(mut self, folder: std::path::PathBuf) -> Self {
        self.folder = Some(folder);
        self
    }

    /// What an empty conversation says instead of "Send a message to start."
    #[cfg(test)]
    pub fn empty_message(&self) -> &str {
        &self.empty_message
    }

    /// The block at the top, unless the view is at its end.
    #[cfg(test)]
    pub fn top_block(&self) -> Option<BlockId> {
        let top = self.list_state.logical_scroll_top().item_ix;
        let blocks = self.conversation.document.blocks();
        blocks.get(top).map(|b| b.id)
    }

    #[cfg(test)]
    pub fn said(&self) -> Vec<(BlockId, String)> {
        self.conversation.said()
    }

    pub fn set_empty_message(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.empty_message = message.into();
        cx.notify();
    }

    pub(super) fn list_state(&self) -> &ListState {
        &self.list_state
    }

    pub fn with_empty_message(mut self, message: impl Into<SharedString>) -> Self {
        self.empty_message = message.into();
        self
    }

    /// Scroll the virtual list to the block with the given stable seq (BlockId).
    /// Open what `id` is folded into.
    fn unfold(&mut self, id: BlockId) {
        let document = &self.conversation.document;
        self.open_work
            .extend(document.worked_at(id).map(|(start, _)| start));
        let rail = document
            .index_of(id)
            .and_then(|ix| document.rail_run_at(ix));
        let rail = rail.and_then(|(start, _)| document.blocks().get(start));
        self.expanded_rails.extend(rail.map(|b| b.id));
        self.conversation.document.open_message(id);
    }

    /// The finished work that `id` is in and that is closed, by its first
    /// block.
    pub(super) fn closed_work(&self, id: BlockId) -> Option<BlockId> {
        let (start, _) = self.conversation.document.worked_at(id)?;
        (!self.open_work.contains(&start)).then_some(start)
    }

    fn scroll_to_seq(&mut self, seq: usize) {
        self.unfold(seq);
        let document = &self.conversation.document;
        if let Some(ix) = document.index_of(seq) {
            self.list_state.scroll_to_reveal_item(document.drawn_at(ix));
        }
    }

    /// Toggle the search bar; focus the input when opening, clear results when
    /// closing (DEV-75).
    fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = !self.search_open;
        if self.search_open {
            let fh = self.search_input.read(cx).focus_handle(cx);
            fh.focus(window, cx);
        } else {
            self.search_matches.clear();
            self.search_pos = 0;
        }
        cx.notify();
    }

    /// Recompute matches from the current query and jump to the first (DEV-75).
    fn recompute_search(&mut self, cx: &mut Context<Self>) {
        let query = self.search_input.read(cx).text().to_string();
        self.search_matches = self.conversation.index.search(&query);
        self.search_pos = 0;
        if let Some(&seq) = self.search_matches.first() {
            self.scroll_to_seq(seq);
        }
        cx.notify();
    }

    /// Advance the current match by `delta`, wrapping, and scroll to it.
    fn search_step(&mut self, delta: i32, cx: &mut Context<Self>) {
        let n = self.search_matches.len();
        if n == 0 {
            return;
        }
        self.search_pos = (self.search_pos as i32 + delta).rem_euclid(n as i32) as usize;
        let seq = self.search_matches[self.search_pos];
        self.scroll_to_seq(seq);
        cx.notify();
    }

    /// Highest block id currently in the document (its newest seq), if any.
    fn highest_seq(&self) -> Option<usize> {
        self.conversation.document.blocks().last().map(|b| b.id)
    }

    /// Number of unread *content* blocks (arrived since the baseline / last
    /// acknowledge). Transient blocks (thinking indicator, permission prompt)
    /// are excluded so they don't register as "new".
    fn unread_block_count(&self) -> usize {
        if !self.unread_baselined {
            return 0;
        }
        self.conversation
            .document
            .blocks()
            .iter()
            .filter(|b| {
                is_content_block(&b.kind)
                    && self.conversation.document.live_block() != Some(b.id)
                    && self.unread.is_unread(b.id)
                    && !self.conversation.document.is_left_out(b.id)
            })
            .count()
    }

    /// Scroll to the first unread block and mark everything read (DEV-76).
    fn jump_to_first_unread(&mut self, cx: &mut Context<Self>) {
        let first_unread = self
            .conversation
            .document
            .blocks()
            .iter()
            .filter(|b| {
                is_content_block(&b.kind)
                    && self.conversation.document.live_block() != Some(b.id)
                    && self.unread.is_unread(b.id)
                    && !self.conversation.document.is_left_out(b.id)
            })
            .map(|b| b.id)
            .min();
        if let Some(id) = first_unread {
            if let Some(ix) = self.conversation.document.index_of(id) {
                self.list_state.scroll_to_reveal_item(ix);
            }
        }
        if let Some(h) = self.highest_seq() {
            self.unread.mark_viewed(h);
        }
        cx.notify();
    }

    /// The blocks of one kind to go to, in order.
    pub(super) fn points(&self, kind: JumpKind) -> &[BlockId] {
        self.conversation.index.points(kind)
    }

    pub(super) fn document(&self) -> &super::document::RichDocument {
        &self.conversation.document
    }

    pub(super) fn selection(&self) -> &Selection {
        &self.selection
    }

    pub(crate) fn last_jump(&self) -> Option<BlockId> {
        self.last_jump_seq
    }

    /// Put a block at the top.
    pub(super) fn go_to(&mut self, id: BlockId) {
        self.unfold(id);
        let document = &self.conversation.document;
        if let Some(ix) = document.index_of(id) {
            self.last_jump_seq = Some(id);
            self.list_state.scroll_to(ListOffset {
                item_ix: document.drawn_at(ix),
                offset_in_item: px(0.0),
            });
        }
    }

    /// The pull requests the conversation names, oldest first.
    pub fn pull_requests(&self) -> &[String] {
        &self.conversation.pull_requests
    }

    /// What Claude has asked and you have not answered.
    pub fn asks(&self) -> super::asks::Asks {
        self.conversation.asks()
    }

    /// Take away one that needs no answer.
    pub fn dismiss_ask(&mut self, ask: &super::asks::Ask, cx: &mut Context<Self>) {
        self.conversation.dismiss(ask);
        cx.notify();
    }

    /// Put a block at the top, for the panel.
    pub fn show_from_top(&mut self, id: BlockId, cx: &mut Context<Self>) {
        self.go_to(id);
        cx.notify();
    }

    /// The last status the session's agent sent about itself, if any.
    pub fn agent_status(&self) -> Option<&super::locus_status::StatusFrame> {
        self.conversation.document.agent_status()
    }

    /// Say what the session is doing, or nothing once it has finished.
    pub fn set_working(&mut self, working: Option<Working>, cx: &mut Context<Self>) {
        if self.working != working {
            self.working = working;
            cx.notify();
        }
    }

    pub fn set_suggestion(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        let text = text.map(SharedString::from);
        if self.suggestion != text {
            self.suggestion = text;
            cx.notify();
        }
    }

    pub fn set_vitals(&mut self, now: super::vitals::Vitals, cx: &mut Context<Self>) {
        self.conversation.vitals = now;
        self.share_commands(cx);
        cx.notify();
    }

    pub fn compose_bar(&self) -> &Entity<ComposeBar> {
        &self.compose_bar
    }

    /// The folder whose files the message box offers after an `@`.
    pub fn set_files_root(&mut self, root: std::path::PathBuf, cx: &mut Context<Self>) {
        self.compose_bar
            .update(cx, |bar, _| bar.set_files_root(root));
    }

    fn share_commands(&mut self, cx: &mut Context<Self>) {
        if !self.is_claude {
            return;
        }
        let mut commands: Vec<_> = super::completion::built_in().collect();
        commands.extend(self.conversation.vitals.commands.iter().cloned());
        self.compose_bar
            .update(cx, |bar, _| bar.set_commands(commands));
    }

    pub fn set_context_window(&mut self, tokens: Option<u64>, cx: &mut Context<Self>) {
        if self.context_window != tokens {
            self.context_window = tokens;
            cx.notify();
        }
    }

    pub(super) fn say_copied(&mut self, cx: &mut Context<Self>) {
        self.copied = Some(cx.spawn(async move |this, cx| {
            let shown_for = std::time::Duration::from_millis(1500);
            cx.background_executor().timer(shown_for).await;
            let _ = this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_vitals(&self, cx: &mut Context<Self>) -> Div {
        let vitals = &self.conversation.vitals;
        let line = vitals.render(self.context_window, self.font_size, cx);
        line.when(self.copied.is_some(), |line| {
            line.child(div().text_color(theme().ready).child("Copied"))
        })
    }

    pub(super) fn font_size(&self) -> f32 {
        self.font_size
    }

    fn render_working(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let working = self.working.as_ref()?;
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let stop = div()
            .id("working-stop")
            .flex_shrink_0()
            .px(px(6.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(theme().bg_hover))
            .text_color(theme().text_secondary)
            .child("Stop")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _event, _window, cx| cx.emit(RichViewEvent::Stop)),
            );
        // A conversation without its own message field is another Mac's.
        let stop = self.compose_visible.then_some(stop);
        Some(working.render(unix.map_or(0, |d| d.as_secs()), self.font_size, stop))
    }

    fn render_suggestion(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let text = self.suggestion.clone()?;
        let sends = text.to_string();
        let button = div()
            .id("send-suggestion")
            .min_w_0()
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme().border_default)
            .bg(theme().bg_surface)
            .cursor_pointer()
            .hover(|s| s.bg(theme().bg_hover))
            .text_color(theme().text_primary)
            .child(text)
            .on_click(cx.listener(move |_this, _event, _window, cx| {
                cx.emit(RichViewEvent::SendSuggestion {
                    text: sends.clone(),
                })
            }));
        Some(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(8.0))
                .px(px(12.0))
                .py(px(4.0))
                .text_size(px(self.font_size - 1.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(theme().text_dim)
                        .child("Click to send"),
                )
                .child(button)
                .into_any_element(),
        )
    }

    /// What came of each notice from the Floor, oldest first.
    /// What this session and others said to each other.
    pub fn talks(&self) -> Vec<super::agents::Talk> {
        super::agents::talks(&self.conversation.document)
    }

    pub fn floor_came(&self) -> Vec<super::document::Came> {
        self.conversation.document.floor_came()
    }

    /// Every notice from the Floor with the reply to it, oldest first.
    pub fn floor_notices(&self) -> Vec<super::document::FloorNotice> {
        self.conversation.document.floor_notices()
    }

    /// What the next line of the transcript says.
    pub fn add(&mut self, event: TranscriptEvent, cx: &mut Context<Self>) {
        match event {
            TranscriptEvent::Rich(event) => self.apply_event(event, cx),
            TranscriptEvent::Vitals(now) => self.set_vitals(now, cx),
            TranscriptEvent::At(at) => self.conversation.set_clock(at),
            TranscriptEvent::UserPrompt(prompt) => self.push_user_prompt(prompt, cx),
        }
    }

    /// The moments worth going back to, newest first.
    pub fn milestones(&self) -> std::sync::Arc<[super::milestones::Milestone]> {
        self.conversation.milestones()
    }

    /// Bring a block of the conversation into view.
    pub fn show_block(&mut self, id: BlockId, cx: &mut Context<Self>) {
        self.scroll_to_seq(id);
        cx.notify();
    }

    /// Apply one event from the transcript tailer. The caller is
    /// responsible for watching `~/.claude/projects/<cwd>/<session>.jsonl`
    /// (+ `subagents/*.jsonl`) and feeding each parsed event in order.
    pub fn apply_event(&mut self, event: RichEvent, cx: &mut Context<Self>) {
        self.take_live_down();
        let old_count = self.conversation.document.block_count();
        self.conversation.apply_event(event);
        let new_count = self.conversation.document.block_count();
        self.sync_list_state(old_count, new_count);
        if new_count > old_count {
            self.keep_place_in_work(old_count);
        }
        cx.notify();
    }

    /// Work that just finished folds, unless the reader is in the middle of it.
    fn keep_place_in_work(&mut self, reply_ix: usize) {
        let document = &self.conversation.document;
        let top = self.list_state.logical_scroll_top().item_ix;
        let at_top = document.blocks().get(top).filter(|_| top < reply_ix);
        let work = at_top.and_then(|b| document.worked_at(b.id));
        let reply = document.blocks().get(reply_ix).map(|b| b.id);
        if let Some((start, _)) = work.filter(|(_, w)| Some(w.end) == reply) {
            self.open_work.insert(start);
        }
    }

    /// Show what Claude is writing below everything else, until the
    /// transcript has it (DEV-1931).
    pub fn set_live(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        self.take_live_down();
        if let Some(text) = text {
            // Two steps, so the slot of a waiting indicator isn't reused with
            // the height that one had.
            let old_count = self.conversation.document.block_count();
            self.conversation.document.clear_awaiting_indicator();
            let cleared = self.conversation.document.block_count();
            self.sync_list_state(old_count, cleared);
            self.conversation.document.push_live(text);
            let new_count = self.conversation.document.block_count();
            self.sync_list_state(cleared, new_count);
        }
        cx.notify();
    }

    /// Everything else is added at the end, where this is.
    fn take_live_down(&mut self) {
        let old_count = self.conversation.document.block_count();
        self.conversation.document.clear_live();
        let new_count = self.conversation.document.block_count();
        self.sync_list_state(old_count, new_count);
    }

    /// Show `next` in place of what is shown: the same conversation, read from
    /// further back or read again (DEV-1913).
    ///
    /// `moved` is how much higher its ids are for the blocks both have, and
    /// the reader keeps their place, what they opened and what they had read.
    /// `None` when the two have nothing in common, as after a rewrite.
    pub fn replace(
        &mut self,
        mut next: Conversation,
        moved: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        next.take_permission_from(&mut self.conversation);
        let old = std::mem::replace(&mut self.conversation, next);
        self.share_commands(cx);
        let document = &self.conversation.document;

        let top = self.list_state.logical_scroll_top();
        let reading = old.document.blocks().get(top.item_ix).map(|b| b.id);
        self.list_state.reset(document.block_count());
        if let Some(by) = moved {
            // At the end there is no block at the top, and the end is where a
            // reset list is.
            // A pull request's line may turn out to belong further up; what
            // came after it is then the place.
            let place = reading.map(|id| document.first_from(id + by));
            if let Some(item_ix) = place.filter(|ix| *ix < document.block_count()) {
                self.list_state.scroll_to(ListOffset {
                    item_ix,
                    offset_in_item: top.offset_in_item,
                });
            }
            self.opened.shift(by);
            self.selection.shift(by);
            self.expanded_rails = self.expanded_rails.iter().map(|id| id + by).collect();
            self.open_work = self.open_work.iter().map(|id| id + by).collect();
            self.last_jump_seq = self.last_jump_seq.map(|id| id + by);
            self.unread = UnreadTracker::restore(self.unread.last_viewed().map(|id| id + by));
        } else {
            self.opened = Opened::default();
            self.selection.clear();
            self.expanded_rails.clear();
            self.open_work.clear();
            self.last_jump_seq = None;
            self.unread = UnreadTracker::new();
            self.unread_baselined = false;
        }

        // The same search over more of the conversation, still on the same
        // match.
        let on = self.search_matches.get(self.search_pos).copied();
        let query = self.search_input.read(cx).text().to_string();
        if self.search_open {
            self.search_matches = self.conversation.index.search(&query);
        }
        self.search_pos = on
            .zip(moved)
            .and_then(|(id, by)| self.search_matches.iter().position(|m| *m == id + by))
            .unwrap_or(0);

        drop_elsewhere(old, cx);
        cx.notify();
    }

    /// Echo a user prompt into the document. The parent should call this
    /// after routing a ComposeBar submit into the PTY, so the user's text
    /// appears in the feed immediately without waiting for Claude Code to
    /// write it to the transcript.
    pub fn push_user_prompt(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        self.take_live_down();
        let old_count = self.conversation.document.block_count();
        self.conversation.push_user_prompt(prompt);
        let new_count = self.conversation.document.block_count();
        self.sync_list_state(old_count, new_count);
        cx.notify();
    }

    /// Say "Thinking…" at the end until something arrives. For a view that has
    /// no working line, which says more and knows when the work stops.
    pub fn show_awaiting(&mut self, cx: &mut Context<Self>) {
        let old_count = self.conversation.document.block_count();
        self.conversation.document.push_awaiting_indicator();
        let new_count = self.conversation.document.block_count();
        self.sync_list_state(old_count, new_count);
        cx.notify();
    }

    /// Show a permission request in the transcript. Called by the parent
    /// when the hook system detects the session entered AwaitingInput with
    /// a permission prompt. Replaces any prior permission block.
    pub fn push_permission_request(
        &mut self,
        tool_name: Option<String>,
        summary: Option<String>,
        input: Option<serde_json::Value>,
        cx: &mut Context<Self>,
    ) {
        let old_count = self.conversation.document.block_count();
        self.conversation
            .document
            .push_permission_request(tool_name, summary, input);
        let new_count = self.conversation.document.block_count();
        self.sync_list_state(old_count, new_count);
        cx.notify();
    }

    #[cfg(test)]
    pub fn shows_permission_card(&self) -> bool {
        self.conversation.document.has_permission_block()
    }

    /// Remove the permission request block. Called by the parent when
    /// the session leaves AwaitingInput.
    pub fn clear_permission_request(&mut self, cx: &mut Context<Self>) {
        if !self.conversation.document.has_permission_block() {
            return;
        }
        let old_count = self.conversation.document.block_count();
        self.conversation.document.clear_permission_request();
        let new_count = self.conversation.document.block_count();
        self.sync_list_state(old_count, new_count);
        cx.notify();
    }

    /// Open or close a block, unless the click was the end of a selection.
    fn toggle_block(&mut self, block: BlockId, cx: &mut Context<Self>) {
        if !self.selection.any() {
            self.conversation.document.toggle_collapsed(block);
            cx.notify();
        }
    }

    fn copy_selected(&mut self, _: &selection::Copy, _: &mut Window, cx: &mut Context<Self>) {
        let document = &self.conversation.document;
        let text = self.selection.copied(document.blocks(), |ix| {
            let block = document.blocks().get(ix)?;
            let hidden = document.is_left_out(block.id)
                || self.closed_work(block.id).is_some()
                || document.rail_run_at(ix).is_some();
            (!hidden).then(|| selection::plain(block))?
        });
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn sync_list_state(&mut self, old_count: usize, new_count: usize) {
        if new_count > old_count {
            self.list_state
                .splice(old_count..old_count, new_count - old_count);
        } else if new_count < old_count {
            self.list_state.splice(new_count..old_count, 0);
        }
    }

    fn render_block_at(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let font_size = self.font_size;
        // DEV-1911: left out, but it keeps its slot like the cases below.
        if self
            .conversation
            .document
            .blocks()
            .get(ix)
            .is_some_and(|b| self.conversation.document.is_left_out(b.id))
        {
            return div().into_any_element();
        }
        let mut work_header = None;
        let id = self.conversation.document.blocks().get(ix).map(|b| b.id);
        let work = id.and_then(|id| self.conversation.document.worked_at(id));
        if let Some((start, worked)) = work {
            let open = self.open_work.contains(&start);
            if !open && id != Some(start) {
                return div().into_any_element();
            }
            if id == Some(start) {
                let header = render_worked(start, worked, open, font_size, cx);
                if !open {
                    let line = framed(font_size, header).into_any_element();
                    return selection::in_block(&self.selection, start, line);
                }
                work_header = Some(header);
            }
        }
        // DEV-574: a run of settled text blocks in one turn renders as a single
        // markdown document. `run_len_at` reports 0 for a block an earlier run
        // already absorbed — it still occupies its list slot, so every index
        // the jump and search indexes hold stays valid, it just draws nothing.
        let run_len = self.conversation.document.run_len_at(ix);
        if run_len == 0 {
            return div().into_any_element();
        }

        // DEV-575: a run of routine calls draws as one line unless opened. When
        // it is opened the same line stays on as a header, so the run is still
        // legible as a group and there is somewhere to click to close it again.
        let mut rail_header = None;
        if let Some((start, len)) = self.conversation.document.rail_run_at(ix) {
            let Some(start_id) = self.conversation.document.blocks().get(start).map(|b| b.id)
            else {
                return div().into_any_element();
            };
            let open = self.expanded_rails.contains(&start_id);
            if !open && ix != start {
                return div().into_any_element();
            }
            if ix == start {
                let (summary, count) = self.conversation.document.rail_summary(start, len);
                let header = render_rail(start_id, &summary, count, open, font_size, cx);
                if !open {
                    let headers = div().children(work_header).child(header);
                    let line = framed(font_size, headers).into_any_element();
                    return selection::in_block(&self.selection, start_id, line);
                }
                rail_header = Some(header);
            }
        }
        let merged = (run_len > 1).then(|| self.conversation.document.run_content(ix, run_len));
        let speaker = self
            .conversation
            .document
            .names_speaker(ix)
            .then(|| self.agent_label.clone());
        let Some(block) = self.conversation.document.blocks().get(ix) else {
            return div().into_any_element();
        };
        let annotation = self.conversation.document.annotation(block.id);

        // DEV-77: label the start of a delegated-agent run so a block of
        // subagent output reads as one grouped unit rather than anonymous
        // indented lines.
        let cur_agent = block.parent_agent_id.as_deref();
        let prev_agent = ix
            .checked_sub(1)
            .and_then(|p| self.conversation.document.blocks().get(p))
            .and_then(|b| b.parent_agent_id.as_deref());
        let agent_header = starts_agent_run(prev_agent, cur_agent).then(|| {
            render_agent_header(cur_agent.map(short_agent).unwrap_or_default(), font_size)
        });

        let block_id = block.id;
        let folder = self.folder.as_deref();
        let sent = sent_files::render(block_id, &block.kind, folder, font_size, window, cx);
        let block_el = render_block(
            block,
            sent,
            annotation,
            font_size,
            merged,
            speaker,
            self.conversation.document.is_note(block_id),
            self.conversation.document.is_folded_reply(block_id),
            &self.opened,
            cx,
        );
        // DEV-571: every item shares one centred frame, so the whole feed
        // reads down a single column instead of stretching to the pane. The
        // frame goes here rather than inside `render_block` so that the
        // agent header, the run's left border and the role accent bars all
        // land inside the column with the content they belong to.
        let block_el = if let Some(header) = rail_header {
            div()
                .flex()
                .flex_col()
                .child(header)
                .child(block_el)
                .into_any_element()
        } else {
            block_el.into_any_element()
        };
        let content = if let Some(header) = agent_header {
            div()
                .flex()
                .flex_col()
                .child(header)
                .child(block_el)
                .into_any_element()
        } else {
            block_el.into_any_element()
        };
        let content = div()
            .w_full()
            .min_w_0()
            .children(work_header)
            .child(content);
        let content = framed(font_size, content).into_any_element();
        selection::in_block(&self.selection, block_id, content)
    }

    /// Back to the end, for someone who has scrolled up (DEV-2017).
    pub(super) fn render_latest(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        (!scrollbar::is_at_end(&self.list_state)).then(|| {
            div()
                .id("latest")
                .debug_selector(|| "latest".to_string())
                .absolute()
                .bottom(px(12.0))
                .right(px(24.0))
                .occlude()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(theme().border_subtle)
                .bg(theme().bg_raised)
                .hover(|s| s.bg(theme().bg_hover))
                .cursor_pointer()
                .text_size(px(self.font_size - 1.0))
                .text_color(theme().text_primary)
                .child("Latest ↓")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        scrollbar::to_end(&this.list_state);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
        })
    }
}

impl Render for RichView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font_size = self.font_size;
        let busy = self.busy;
        self.compose_bar
            .update(cx, |bar, cx| bar.set_busy(busy, cx));

        // Empty state — show placeholder instead of the virtual list.
        if self.conversation.document.block_count() == 0 {
            let message: SharedString = if busy {
                "Waiting for response...".into()
            } else {
                self.empty_message.clone()
            };
            return div()
                .track_focus(&self.focus_handle)
                .size_full()
                .overflow_hidden()
                .flex()
                .flex_col()
                .bg(theme().bg_base)
                .child(
                    div().flex_1().flex().items_center().justify_center().child(
                        div()
                            .text_color(theme().text_secondary)
                            .text_size(px(font_size))
                            .child(message),
                    ),
                )
                .children(self.render_working(cx))
                .when(self.compose_visible, |d| {
                    d.child(self.compose_bar.clone())
                        .child(self.render_vitals(cx))
                });
        }

        // DEV-76: baseline the "since last viewed" tracker on the first render
        // that has content, so pre-existing history counts as read and only
        // blocks arriving afterwards register as unread.
        if !self.unread_baselined {
            if let Some(h) = self.highest_seq() {
                self.unread.mark_viewed(h);
                self.unread_baselined = true;
            }
        }

        self.selection.new_frame();
        // Virtual list — only renders visible blocks + overdraw.
        let feed_list = list(self.list_state.clone(), cx.processor(Self::render_block_at))
            .with_sizing_behavior(ListSizingBehavior::Auto)
            .p(px(12.0))
            .size_full();

        let document = &self.conversation.document;
        let yours = self.points(JumpKind::Yours).iter();
        let marks = yours.filter_map(|id| document.index_of(*id)).collect();
        let scrollbar = scrollbar::is_needed(&self.list_state)
            .then(|| scrollbar::render(&self.scrollbar, &self.list_state, marks, cx));
        let latest = self.render_latest(cx);
        let unread = self.unread_block_count();

        let feed = div()
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .overflow_hidden()
            .child(selection::surface(&self.selection, &self.list_state, cx))
            .child(feed_list)
            .children(self.render_picture_menu(cx))
            .children(scrollbar)
            .children(latest);

        // `size_full()` is critical — see comment in previous version.
        // The internal flex-col distributes height between the feed
        // (`flex_1`) and compose bar (`flex_shrink_0`).
        div()
            .track_focus(&self.focus_handle)
            .key_context(selection::KEY_CONTEXT)
            .on_action(cx.listener(Self::copy_selected))
            .on_action(cx.listener(Self::previous_message))
            .on_action(cx.listener(Self::next_message))
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(theme().bg_base)
            // Navigation strip: search toggle (DEV-75) + "N new" jump chip
            // (DEV-76) + navigable-point chips (DEV-31/75). Always present in
            // the non-empty view so search is reachable.
            .child(self.render_nav_strip(unread, cx))
            // DEV-75 search bar, shown when toggled open.
            .children(self.search_open.then(|| self.render_search_bar(cx)))
            .child(self.under_pin(feed, cx))
            .children(self.render_picture_problem(cx))
            .children(self.render_plan(cx))
            .children(self.render_working(cx))
            .when(self.compose_visible, |d| {
                d.children(self.render_suggestion(cx))
                    .child(self.compose_bar.clone())
                    .child(self.render_vitals(cx))
            })
    }
}

/// Freeing a long conversation takes long enough to be felt, so it is done
/// away from the UI thread.
fn drop_elsewhere(conversation: Conversation, cx: &App) {
    cx.background_executor()
        .spawn(async move { drop(conversation) })
        .detach();
}

/// What to call the agent in a turn's speaker label (DEV-574).
///
/// Allele normalises Claude, OpenCode and generic agents into the same text
/// block, so the label has to come from the session's configuration. The
/// previous hardcoded "Claude" was simply wrong on every block of an OpenCode
/// session.
fn agent_display_name(kind: crate::settings::AgentKind) -> &'static str {
    match kind {
        crate::settings::AgentKind::Claude => "Claude",
        crate::settings::AgentKind::Opencode => "OpenCode",
        crate::settings::AgentKind::Generic => "Agent",
    }
}

// ── Block renderers ───────────────────────────────────────────────

fn render_block(
    block: &Block,
    // `sent`: Some when this block sends files, drawn as those files.
    sent: Option<Div>,
    annotation: Option<&Annotation>,
    font_size: f32,
    // `merged`: Some when this block starts a merged run (DEV-574) — the
    // joined markdown source for the whole run, replacing this block's own.
    // `speaker`: Some when the speaker's name goes above this block.
    merged: Option<String>,
    speaker: Option<SharedString>,
    // Said on the way to a tool call, so quieter than a reply (DEV-2045).
    is_note: bool,
    // A reply that is one line, because it tells you nothing new (DEV-2050).
    is_folded: bool,
    // What the reader opened or closed inside tool calls.
    opened: &Opened,
    cx: &mut Context<RichView>,
) -> Div {
    let indent = if block.parent_agent_id.is_some() {
        px(24.0)
    } else {
        px(0.0)
    };

    // `w_full()` + `min_w_0()` are load-bearing: without them the list's
    // `Auto` sizing lets each block grow to the intrinsic width of its
    // widest text run (long diff lines, stringified JSON, etc.) and the
    // viewport has no horizontal scroll — so text runs off the page.
    // Constrained here, long text wraps at the list's own width.
    let mut wrapper = div().w_full().min_w_0().pl(indent);
    // Half a line above and below every block, so any two are one empty line
    // apart (DEV-1909). Prose brings its own, from the markdown renderer.
    if !matches!(block.kind, BlockKind::Text { .. }) {
        wrapper = wrapper.py(px(half_line(font_size)));
    }

    // DEV-77: a faint left border groups a delegated-agent run visually. A
    // DEV-29 role accent (below) overrides it for decisions/outcomes.
    if block.parent_agent_id.is_some() {
        wrapper = wrapper
            .border_l_1()
            .border_color(with_alpha(theme().text_faint, 0.25));
    }

    // DEV-29 narrative emphasis: a left accent bar on salient roles
    // (decisions, outcomes) and a phase-divider pill above Locus phase
    // headers, so a reader's eye lands on the meaningful moments.
    let role = annotation.map(|a| &a.role);
    if let Some(color) = role.and_then(role_accent) {
        wrapper = wrapper
            .border_l_2()
            .border_color(color)
            .pl(indent + px(8.0));
    }
    if let Some(NarrativeRole::PhaseHeader(stage)) = role {
        let source = annotation
            .and_then(|a| a.stage_source)
            .unwrap_or(StageSource::Prose);
        wrapper = wrapper.child(phase_pill(stage, source, font_size));
    }

    let block_id = block.id;
    if let Some(sent) = sent {
        return wrapper.child(sent);
    }

    match &block.kind {
        BlockKind::Text { content, .. } if is_folded => {
            let content = merged.as_deref().unwrap_or(content);
            let name = div().child(selection::text("Claude"));
            wrapper = wrapper.child(one_line(block_id, name, content, font_size, cx));
        }
        BlockKind::Text { content, streaming } => {
            let content = merged.as_deref().unwrap_or(content);
            // Links in agent prose are clickable but routed as agent-origin:
            // the parent confines file targets to this session's clone.
            let sink = links::sink(cx);
            wrapper = wrapper.child(render_text_block(
                content, *streaming, is_note, font_size, block_id, speaker, sink,
            ));
        }
        BlockKind::Thinking { content } => {
            wrapper = wrapper.child(render_thinking_block(
                block_id,
                content,
                block.collapsed,
                font_size,
                cx,
            ));
        }
        BlockKind::ToolCall {
            tool_name,
            input_summary,
            input_full,
            result,
            ..
        } => {
            wrapper = wrapper.child(render_tool_call(
                block_id,
                tool_name,
                input_summary,
                input_full,
                block.collapsed,
                result.as_ref(),
                opened,
                font_size,
                cx,
            ));
        }
        BlockKind::Diff {
            file_path,
            old_string,
            new_string,
            result,
            ..
        } => {
            wrapper = wrapper.child(render_diff(
                block_id,
                file_path,
                old_string,
                new_string,
                block.collapsed,
                result.as_ref(),
                font_size,
                cx,
            ));
        }
        BlockKind::SessionEnd {
            duration_ms,
            cost_usd,
            num_turns,
            is_error,
            result_text,
        } => {
            wrapper = wrapper.child(render_session_end(
                *duration_ms,
                *cost_usd,
                *num_turns,
                *is_error,
                result_text.as_deref(),
                font_size,
            ));
        }
        BlockKind::UserPrompt { prompt } => {
            wrapper = wrapper.child(render_prompt(
                block_id,
                prompt,
                block.collapsed,
                opened,
                font_size,
                cx,
            ));
        }
        BlockKind::Notice {
            kind,
            content,
            link,
        } => {
            wrapper = wrapper.child(render_notice(
                block_id,
                *kind,
                content,
                link.as_deref(),
                font_size,
                cx,
            ));
        }
        BlockKind::AwaitingResponse => {
            wrapper = wrapper.child(render_awaiting(font_size));
        }
        BlockKind::PermissionRequest {
            tool_name,
            summary,
            input,
        } => {
            wrapper = wrapper.child(render_permission_request(
                tool_name.as_deref(),
                summary.as_deref(),
                input.as_ref(),
                font_size,
                cx,
            ));
        }
    }

    wrapper
}

/// The line that finished work folds into (DEV-2048).
fn render_worked(
    start: BlockId,
    worked: &super::worked::Worked,
    open: bool,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Stateful<Div> {
    div()
        .id(("worked", start))
        .debug_selector(move || format!("worked-{start}"))
        .w_full()
        .min_w_0()
        .px(px(10.0))
        .py(px(half_line(font_size)))
        .flex()
        .items_center()
        .gap(px(6.0))
        .whitespace_nowrap()
        .overflow_hidden()
        .cursor_pointer()
        .text_size(px(font_size - 1.0))
        .text_color(theme().text_secondary)
        .hover(|s| s.text_color(theme().text_primary))
        .child(chevron(!open))
        .child(selection::text(worked.line()))
        .children((worked.failed > 0).then(|| {
            div()
                .text_color(theme().danger)
                .child(selection::text(format!("· {} failed", worked.failed)))
        }))
        .on_click(cx.listener(move |this, _event, _window, cx| {
            // A drag that ends on the line selects it.
            if this.selection.any() {
                return;
            }
            if !this.open_work.remove(&start) {
                this.open_work.insert(start);
            }
            cx.notify();
        }))
}

/// The collapsed routine rail: one line standing in for a run of low-signal
/// calls (DEV-575).
///
/// Deliberately quieter than a tool card — no status border, no surface. The
/// point of the rail is that these calls stop competing with the prose; giving
/// the summary a card's weight would spend most of what the aggregation saved.
fn render_rail(
    start_id: super::document::BlockId,
    summary: &str,
    count: u32,
    open: bool,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Stateful<Div> {
    div()
        .id(ElementId::Name(format!("rail-{start_id}").into()))
        .w_full()
        .min_w_0()
        .px(px(10.0))
        .py(px(3.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        // One line, whatever the summary says. A tool target can be arbitrarily
        // long, and a rail that wraps to three lines gives back the space the
        // aggregation just saved.
        .whitespace_nowrap()
        .overflow_hidden()
        .cursor(gpui::CursorStyle::PointingHand)
        .child(chevron(!open))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_color(theme().text_faint)
                .text_size(px(font_size - 2.0))
                .child(selection::text(summary.to_string())),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_color(with_alpha(theme().text_faint, 0.6))
                .text_size(px(font_size - 3.0))
                .child(selection::text(format!("({count} calls)"))),
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            // A drag that ends on the line selects it.
            if this.selection.any() {
                return;
            }
            if !this.expanded_rails.remove(&start_id) {
                this.expanded_rails.insert(start_id);
            }
            cx.notify();
        }))
}

// ── Navigation strip (DEV-31) ─────────────────────────────────────

/// Whether this block begins a new delegated-agent run — i.e. it belongs to a
/// subagent and the previous block did not belong to the *same* one (DEV-77).
fn starts_agent_run(prev_agent: Option<&str>, cur_agent: Option<&str>) -> bool {
    cur_agent.is_some() && prev_agent != cur_agent
}

/// Shorten a subagent id (a tool_use_id) for a compact header label.
fn short_agent(id: &str) -> String {
    let core = id.strip_prefix("toolu_").unwrap_or(id);
    core.chars().take(6).collect()
}

/// Header shown above the first block of a delegated-agent run (DEV-77).
fn render_agent_header(agent: String, font_size: f32) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .pl(px(24.0))
        .pb(px(4.0))
        .child(
            div()
                .text_color(theme().text_faint)
                .text_size(px(font_size - 2.0))
                .font_weight(FontWeight::BOLD)
                .child(if agent.is_empty() {
                    "⟐ delegated agent".to_string()
                } else {
                    format!("⟐ delegated agent · {agent}")
                }),
        )
}

/// Whether a block is durable narrative content (vs. a transient UI block
/// like the thinking indicator or a permission prompt) — used to keep the
/// unread count meaningful (DEV-76).
fn is_content_block(kind: &BlockKind) -> bool {
    !matches!(
        kind,
        BlockKind::AwaitingResponse | BlockKind::PermissionRequest { .. }
    )
}

/// Extract (searchable text, artifact path) for the nav index from a block.
pub(super) fn block_index_text(kind: &BlockKind) -> String {
    match kind {
        BlockKind::Text { content, .. } => content.clone(),
        BlockKind::Thinking { content } => content.clone(),
        BlockKind::ToolCall {
            tool_name,
            input_summary,
            input_full,
            ..
        } => {
            // The summary may be what the call says about itself; the command
            // it ran stays findable.
            let command = input_full
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            format!("{tool_name} {input_summary} {command}")
        }
        BlockKind::Diff { file_path, .. } => file_path.clone(),
        BlockKind::UserPrompt { prompt } => prompt.text.clone(),
        BlockKind::Notice { content, .. } => content.clone(),
        BlockKind::SessionEnd { .. } => "session complete".to_string(),
        _ => String::new(),
    }
}

/// A compact tally of navigable points, shown above the feed.
impl RichView {
    /// The navigation strip: a DEV-76 "N new" jump chip plus DEV-31/75
    /// clickable category chips (phase / decision / outcome / error / file).
    fn render_nav_strip(&self, unread: usize, cx: &mut Context<Self>) -> Div {
        let fs = self.font_size;
        let mut row = div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(px(12.0))
            .items_center()
            .px(px(12.0))
            .py(px(4.0))
            .border_b_1()
            .border_color(with_alpha(theme().text_faint, 0.15))
            .bg(theme().bg_base);
        // DEV-75 search toggle.
        row = row.child(
            div()
                .id("nav-search")
                .px(px(6.0))
                .rounded(px(4.0))
                .cursor(gpui::CursorStyle::PointingHand)
                .text_color(if self.search_open {
                    theme().ready
                } else {
                    theme().text_faint
                })
                .text_size(px(fs - 2.0))
                .font_weight(FontWeight::BOLD)
                .child("⌕")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, window, cx| this.toggle_search(window, cx)),
                ),
        );
        // Your own messages first: they are what a reader looks for.
        let kinds = [
            (
                "nav-yours",
                JumpKind::Yours,
                "Your messages",
                theme().accent,
            ),
            ("nav-replies", JumpKind::Reply, "Replies", theme().ready),
            ("nav-failed", JumpKind::Failed, "Failed", theme().danger),
        ];
        for (id, kind, label, colour) in kinds {
            let n = self.points(kind).len();
            if n > 0 {
                row = row.child(nav_chip(id, n, label, colour, kind, fs, cx));
            }
        }
        let left_out = self.conversation.document.left_out_count();
        if left_out > 0 {
            row = row.child(
                div()
                    .text_color(theme().text_faint)
                    .text_size(px(fs - 2.0))
                    .child(format!("{left_out} from the Floor, nothing needed")),
            );
        }
        if unread > 0 {
            // "N new ↓" — jump to the first unread block and mark read.
            row = row.child(
                div()
                    .id("nav-unread")
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(6.0))
                    .rounded(px(4.0))
                    .bg(with_alpha(theme().attention, 0.15))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .text_color(theme().attention)
                    .text_size(px(fs - 3.0))
                    .font_weight(FontWeight::BOLD)
                    .child(format!("{unread} new ↓"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.jump_to_first_unread(cx);
                        }),
                    ),
            );
        }
        row
    }

    /// A single clickable navigation chip (count + label) that jumps to the
    /// next target of its category on click.
    /// The search bar (DEV-75): query input + match position + prev/next/close.
    fn render_search_bar(&self, cx: &mut Context<Self>) -> Div {
        let fs = self.font_size;
        let total = self.search_matches.len();
        let pos = if total == 0 { 0 } else { self.search_pos + 1 };
        div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(4.0))
            .border_b_1()
            .border_color(with_alpha(theme().text_faint, 0.15))
            .bg(theme().bg_base)
            .child(div().flex_1().min_w_0().child(self.search_input.clone()))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(theme().text_faint)
                    .text_size(px(fs - 2.0))
                    .child(format!("{pos}/{total}")),
            )
            .child(self.search_button("search-prev", "↑", -1, cx))
            .child(self.search_button("search-next", "↓", 1, cx))
            .child(
                div()
                    .id("search-close")
                    .flex_shrink_0()
                    .px(px(6.0))
                    .rounded(px(4.0))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .text_color(theme().text_faint)
                    .text_size(px(fs - 2.0))
                    .child("✕")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, window, cx| this.toggle_search(window, cx)),
                    ),
            )
    }

    /// A prev/next match button for the search bar.
    fn search_button(
        &self,
        id: &'static str,
        label: &'static str,
        delta: i32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let fs = self.font_size;
        div()
            .id(id)
            .flex_shrink_0()
            .px(px(6.0))
            .rounded(px(4.0))
            .cursor(gpui::CursorStyle::PointingHand)
            .text_color(theme().text_secondary)
            .text_size(px(fs - 2.0))
            .font_weight(FontWeight::BOLD)
            .child(label)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| this.search_step(delta, cx)),
            )
    }
}

// ── Narrative emphasis (DEV-29) ───────────────────────────────────

/// One count in the strip. A click goes back through what it counts.
fn nav_chip(
    id: &'static str,
    n: usize,
    label: &'static str,
    color: Hsla,
    kind: JumpKind,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(4.0))
        .cursor(gpui::CursorStyle::PointingHand)
        .child(
            div()
                .text_color(color)
                .text_size(px(font_size - 3.0))
                .font_weight(FontWeight::BOLD)
                .child(format!("{n}")),
        )
        .child(
            div()
                .text_color(theme().text_faint)
                .text_size(px(font_size - 3.0))
                .child(label),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| {
                this.jump_round(kind, cx);
            }),
        )
}

/// Accent colour for an emphasised narrative role, or `None` for roles that
/// need no left bar (prose, activity, and phase headers — the latter get a
/// pill instead).
fn role_accent(role: &NarrativeRole) -> Option<Hsla> {
    match role {
        NarrativeRole::Decision => Some(with_alpha(theme().attention, 0.85)),
        NarrativeRole::Outcome => Some(with_alpha(theme().success, 0.85)),
        _ => None,
    }
}

/// A small stage divider pill rendered above a stage-header block.
///
/// The label comes from the producer, not from an enum Allele owns (DEV-514),
/// and is already sanitised and length-capped by [`Stage::display_label`].
///
/// A stage inferred from prose is drawn dimmed with a hollow dot, so a guess
/// never looks like a fact. That attribution is the visible half of demoting
/// prose parsing to a fallback.
fn phase_pill(stage: &Stage, source: StageSource, font_size: f32) -> Div {
    let label = stage.display_label().unwrap_or_else(|| "STAGE".to_string());
    let ordinal = match (stage.ordinal, stage.total) {
        (Some(n), Some(total)) => format!(" ({n}/{total})"),
        (Some(n), None) => format!(" ({n})"),
        _ => String::new(),
    };
    let (color, dot) = match source {
        StageSource::Contract => (theme().ready, theme().ready),
        // Dimmed: an inference from prose, not a reported fact.
        StageSource::Prose => (with_alpha(theme().ready, 0.55), gpui::transparent_black()),
    };
    div()
        .mb(px(6.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .w(px(5.0))
                .h(px(5.0))
                .rounded_full()
                .bg(dot)
                .border_1()
                .border_color(color),
        )
        .child(
            div()
                .text_color(color)
                .text_size(px(font_size - 2.0))
                .font_weight(FontWeight::BOLD)
                .child(format!("LOCUS · {label}{ordinal}")),
        )
}

// ── Text block ────────────────────────────────────────────────────

fn render_text_block(
    content: &str,
    streaming: bool,
    is_note: bool,
    font_size: f32,
    block_id: super::document::BlockId,
    speaker: Option<SharedString>,
    links: super::markdown::LinkSink,
) -> Div {
    // Claude's prose IS the main content of the transcript — tool calls and
    // thinking are supporting context — so it carries no speaker chrome of its
    // own (DEV-572). A turn emits several text blocks, and a label on each one
    // stuttered down the left edge and stole width from the measure.
    //
    // `speaker` is set on each reply, and never on a note (DEV-574, DEV-2045). A label on EVERY block stuttered down the left edge and stole
    // width from the measure, which is what DEV-572 removed — but removing it
    // outright left a block reached by search with no visible owner, so it
    // comes back once per turn. The name is the session's configured agent, not
    // a hardcoded "Claude", which was wrong on every block of an OpenCode
    // session. Subagents are attributed separately by `render_agent_header`.
    div()
        .w_full()
        .min_w_0()
        .px(px(10.0))
        .flex()
        .flex_col()
        .child({
            let named = speaker.is_some();
            let prose = div().w_full().min_w_0().child(super::markdown::render(
                content,
                match (is_note, streaming) {
                    (true, _) => theme().text_secondary,
                    (_, true) => theme().text_body,
                    _ => theme().text_primary,
                },
                TypeStyle::Terminal { size: font_size },
                block_id as u64,
                Some(links),
            ));
            div()
                .w_full()
                .min_w_0()
                .children(speaker.map(|name| {
                    div()
                        .pt(px(half_line(font_size)))
                        .text_color(theme().ready)
                        .text_size(px(font_size))
                        .font_weight(FontWeight::BOLD)
                        .child(selection::text(name))
                }))
                // The name sits on the line directly above the text, so it
                // takes back the half line the first block brings.
                .child(if named {
                    prose.mt(px(-half_line(font_size)))
                } else {
                    prose
                })
        })
}

// ── Thinking block (open, quieter than a response) ────────────────

/// Chevron icon for collapsible blocks: right = collapsed, down = expanded.
fn chevron(collapsed: bool) -> gpui::Svg {
    crate::icon::icon(
        if collapsed {
            crate::icon::name::CHEVRON_RIGHT
        } else {
            crate::icon::name::CHEVRON_DOWN
        },
        10.0,
        theme().text_faint,
    )
}

fn render_thinking_block(
    block_id: super::document::BlockId,
    content: &str,
    collapsed: bool,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Div {
    let header = div()
        .id(ElementId::Name(
            format!("thinking-header-{block_id}").into(),
        ))
        .flex()
        .gap(px(6.0))
        .items_center()
        .cursor(gpui::CursorStyle::PointingHand)
        .child(
            div()
                .text_color(theme().text_faint)
                .text_size(px(font_size - 2.0))
                .child(chevron(collapsed)),
        )
        .child(
            div()
                .text_color(theme().text_faint)
                .text_size(px(font_size - 1.0))
                .child("Thinking"),
        )
        .on_click(cx.listener(move |this, _event, _window, cx| this.toggle_block(block_id, cx)));

    let mut block = div()
        .w_full()
        .min_w_0()
        .py(px(2.0))
        .pl(px(8.0))
        .border_l_2()
        .border_color(with_alpha(theme().text_faint, 0.3))
        .child(header);

    if !collapsed {
        block = block.child(
            div()
                .w_full()
                .min_w_0()
                .mt(px(2.0))
                // Read as text, so it keeps the prose's size. The bar, the
                // label and the softer colour tell it from a response.
                .text_color(theme().text_secondary)
                .text_size(px(font_size))
                .child(links::text(
                    format!("links-{block_id}-thinking"),
                    content.to_string(),
                    cx,
                )),
        );
    }

    block
}

// ── Tool call card ────────────────────────────────────────────────

fn render_tool_call(
    block_id: super::document::BlockId,
    tool_name: &str,
    input_summary: &str,
    input_full: &serde_json::Value,
    collapsed: bool,
    result: Option<&super::document::ToolCallResult>,
    opened: &Opened,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Div {
    let status_color = match result {
        Some(r) if r.is_error => theme().danger,
        Some(_) => theme().success,
        None => theme().attention, // still running
    };

    let mut card = div()
        .w_full()
        .min_w_0()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(6.0))
        .bg(with_alpha(theme().bg_raised, 0.6))
        .border_l_2()
        .border_color(status_color);

    let file = input_full.get("file_path").and_then(|v| v.as_str());
    let summary = match file {
        Some(path) => links::to_file(
            format!("links-{block_id}-file"),
            input_summary.to_string(),
            path.to_string(),
            cx,
        ),
        None => div()
            .min_w_0()
            .truncate()
            .child(selection::text(input_summary.to_string()))
            .into_any_element(),
    };

    // Header: chevron + tool name + summary (clickable).
    card = card.child(
        div()
            .id(ElementId::Name(
                format!("toolcall-header-{block_id}").into(),
            ))
            .w_full()
            .min_w_0()
            .flex()
            .gap(px(8.0))
            .items_center()
            .cursor(gpui::CursorStyle::PointingHand)
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(theme().text_secondary)
                    .text_size(px(font_size - 2.0))
                    .child(chevron(collapsed)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    // Blue is for what you said, and nothing else (DEV-2044).
                    .text_color(theme().text_body)
                    .text_size(px(font_size - 1.0))
                    .font_weight(FontWeight::BOLD)
                    .child(selection::text(tool_name.to_string())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .flex()
                    .text_color(theme().text_secondary)
                    .text_size(px(font_size - 1.0))
                    .child(summary),
            )
            .on_click(
                cx.listener(move |this, _event, _window, cx| this.toggle_block(block_id, cx)),
            ),
    );

    if !collapsed {
        card = card.child(render_tool_expanded_input(
            block_id, tool_name, input_full, opened, font_size, cx,
        ));
    }

    if let Some(r) = result {
        // A failure used to take a separate path that hard-truncated to 200
        // characters with no way to reach the rest — which made "an errored
        // result opens by default" mean almost nothing, since the part worth
        // reading was usually already gone. Both paths now clamp, which is
        // reversible (DEV-576).
        //
        // A failure also shows even while the card is collapsed: it is the one
        // thing a reader scanning a turn must not have to open a card to see.
        let show = r.is_error || (!collapsed && !r.output.text.trim().is_empty());
        if show {
            card = card.child(render_text(
                block_id,
                Part::Output,
                &r.output.text,
                if r.is_error {
                    theme().danger
                } else {
                    theme().text_secondary
                },
                r.is_error,
                opened,
                font_size,
                cx,
            ));
        }
        // Thumbnails are small, and show what a folded call cannot say.
        if !r.output.pictures.is_empty() {
            card = card.child(render_pictures(
                block_id,
                &r.output.pictures,
                THUMBNAIL,
                font_size,
                cx,
            ));
        }
    }

    card
}

// ── Tool expanded input (smart per-tool formatting) ──────────────

fn render_tool_expanded_input(
    block_id: BlockId,
    tool_name: &str,
    input: &serde_json::Value,
    opened: &Opened,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Div {
    let code_size = font_size - 2.0;
    let detail_id = format!("links-{block_id}-detail");
    match tool_name {
        "Bash" => {
            let command = input.get("command").and_then(|v| v.as_str()).unwrap_or("?");
            let description = input.get("description").and_then(|v| v.as_str());
            let mut block = div().w_full().min_w_0().mt(px(6.0));
            if let Some(desc) = description {
                block = block.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .mb(px(4.0))
                        .text_color(theme().text_secondary)
                        .text_size(px(code_size))
                        .child(selection::text(desc.to_string())),
                );
            }
            block.child(render_text(
                block_id,
                Part::Input,
                command,
                theme().success,
                false,
                opened,
                font_size,
                cx,
            ))
        }
        "Read" | "read_file" => {
            let path = input
                .get("file_path")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            let offset = input.get("offset").and_then(|v| v.as_u64());
            let limit = input.get("limit").and_then(|v| v.as_u64());
            let mut detail = path.to_string();
            if let Some(o) = offset {
                detail.push_str(&format!(" (from line {o}"));
                if let Some(l) = limit {
                    detail.push_str(&format!(", {l} lines"));
                }
                detail.push(')');
            } else if let Some(l) = limit {
                detail.push_str(&format!(" ({l} lines)"));
            }
            div()
                .w_full()
                .min_w_0()
                .mt(px(6.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(with_alpha(theme().bg_hover, 0.4))
                .text_color(theme().text_body)
                .text_size(px(code_size))
                .font_family(crate::theme::FONT_MONO)
                .child(links::text(detail_id, detail, cx))
        }
        "Write" | "write_file" => {
            let path = input
                .get("file_path")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            let content = input.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let line_count = content.lines().count();
            div()
                .w_full()
                .min_w_0()
                .mt(px(6.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(with_alpha(theme().bg_hover, 0.4))
                .text_color(theme().text_body)
                .text_size(px(code_size))
                .font_family(crate::theme::FONT_MONO)
                .child(links::text(
                    detail_id,
                    format!("{path} ({line_count} lines)"),
                    cx,
                ))
        }
        "Grep" => {
            let pattern = input.get("pattern").and_then(|v| v.as_str()).unwrap_or("?");
            let path = input
                .get("path")
                .and_then(|v| v.as_str())
                .map(super::document::short_path)
                .unwrap_or_default();
            let include = input.get("include").and_then(|v| v.as_str());
            let mut detail = format!("/{pattern}/");
            if !path.is_empty() {
                detail.push_str(&format!(" in {path}"));
            }
            if let Some(inc) = include {
                detail.push_str(&format!(" ({inc})"));
            }
            div()
                .w_full()
                .min_w_0()
                .mt(px(6.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(with_alpha(theme().bg_hover, 0.4))
                .text_color(theme().text_body)
                .text_size(px(code_size))
                .font_family(crate::theme::FONT_MONO)
                .child(links::text(detail_id, detail, cx))
        }
        "Agent" => {
            let desc = input
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("subagent");
            let prompt = input.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
            let mut block = div().w_full().min_w_0().mt(px(6.0));
            block = block.child(
                div()
                    .w_full()
                    .min_w_0()
                    .mb(px(4.0))
                    .text_color(theme().ready)
                    .text_size(px(code_size))
                    .font_weight(FontWeight::BOLD)
                    .child(selection::text(desc.to_string())),
            );
            if !prompt.is_empty() {
                let preview = if prompt.len() > 500 {
                    format!("{}…", truncate_to_char_boundary(prompt, 497))
                } else {
                    prompt.to_string()
                };
                block = block.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(with_alpha(theme().bg_hover, 0.4))
                        .text_color(theme().text_secondary)
                        .text_size(px(code_size))
                        .child(links::text(detail_id, preview, cx)),
                );
            }
            block
        }
        _ => {
            let pretty =
                serde_json::to_string_pretty(input).unwrap_or_else(|_| format!("{input:?}"));
            render_text(
                block_id,
                Part::Input,
                &pretty,
                theme().text_body,
                false,
                opened,
                font_size,
                cx,
            )
        }
    }
}

// ── Diff view ─────────────────────────────────────────────────────

fn render_diff(
    block_id: super::document::BlockId,
    file_path: &str,
    old_string: &str,
    new_string: &str,
    collapsed: bool,
    _result: Option<&super::document::ToolCallResult>,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Div {
    let code_size = font_size - 1.0;

    let text_diff = TextDiff::from_lines(old_string, new_string);
    let mut added = 0usize;
    let mut removed = 0usize;
    for change in text_diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => removed += 1,
            ChangeTag::Equal => {}
        }
    }

    let mut diff = div()
        .w_full()
        .min_w_0()
        .rounded(px(6.0))
        .bg(with_alpha(theme().bg_raised, 0.4))
        .overflow_hidden();

    // File path header (clickable — toggles collapsed state).
    // When collapsed, the header IS the whole card: chevron, "Edit"
    // verb, shortened path, then line-delta pills. When expanded the
    // before/after body follows below.
    let short = links::to_file(
        format!("links-{block_id}-file"),
        short_path(file_path),
        file_path.to_string(),
        cx,
    );
    diff = diff.child(
        div()
            .id(ElementId::Name(format!("diff-header-{block_id}").into()))
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .py(px(4.0))
            .bg(with_alpha(theme().bg_hover, 0.6))
            .cursor(gpui::CursorStyle::PointingHand)
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(theme().text_secondary)
                    .text_size(px(code_size - 1.0))
                    .child(chevron(collapsed)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(theme().attention)
                    .text_size(px(code_size))
                    .font_weight(FontWeight::BOLD)
                    .child(selection::text("Edit")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme().text_body)
                    .text_size(px(code_size))
                    .font_family(crate::theme::FONT_MONO)
                    .flex()
                    .child(short),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(theme().success)
                    .text_size(px(code_size - 1.0))
                    .font_family(crate::theme::FONT_MONO)
                    .child(format!("+{added}")),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(theme().danger)
                    .text_size(px(code_size - 1.0))
                    .font_family(crate::theme::FONT_MONO)
                    .child(format!("−{removed}")),
            )
            .on_click(
                cx.listener(move |this, _event, _window, cx| this.toggle_block(block_id, cx)),
            ),
    );

    if collapsed {
        return diff;
    }

    let text_diff = TextDiff::from_lines(old_string, new_string);
    let changes: Vec<_> = text_diff
        .iter_all_changes()
        .map(|c| (c.tag(), c.value().trim_end_matches('\n').to_string()))
        .collect();

    // DEV-577: the lines collect into a body that scrolls sideways as one.
    // One scroller for the whole diff, not one per line — per-line scrollers
    // would drift out of step with each other and make the diff unreadable.
    //
    // Three properties, each load-bearing:
    //   * `whitespace_nowrap` stops the wrap. GPUI measures text against the
    //     width it is offered, so without it a line re-wraps to the scroller's
    //     width however the flex item is sized.
    //   * an explicit `w` from the longest line gives the scroller a real
    //     content size. Nowrap text paints past its bounds without reporting a
    //     wider measured size, so without this the scroller sees content the
    //     size of its own viewport and clips instead of scrolling — which
    //     hides the end of a line with no way to reach it.
    //   * `items_start` lets each line size to itself; `min_w` on the lines
    //     then brings the short ones back up so the +/- backgrounds line up.
    const DIFF_LINE_CHROME: f32 = 10.0 + 10.0 + 10.0 + 6.0;
    let widest = changes
        .iter()
        .map(|(_, line)| line.chars().count())
        .max()
        .unwrap_or(0);

    let mut body = div()
        .w(mono_width(widest, code_size) + px(DIFF_LINE_CHROME))
        .min_w(relative(1.0))
        .flex()
        .flex_col()
        .items_start()
        .whitespace_nowrap();

    let mut i = 0;
    while i < changes.len() {
        // Try to pair consecutive Delete+Insert runs for intraline highlighting.
        let del_start = i;
        while i < changes.len() && changes[i].0 == ChangeTag::Delete {
            i += 1;
        }
        let del_end = i;
        let ins_start = i;
        while i < changes.len() && changes[i].0 == ChangeTag::Insert {
            i += 1;
        }
        let ins_end = i;

        let del_count = del_end - del_start;
        let ins_count = ins_end - ins_start;

        if del_count > 0 || ins_count > 0 {
            // Hunk-level similarity: compare the entire deleted block
            // against the entire inserted block. If they're structurally
            // different, render all reds then all greens (no interleaving).
            let del_block: String = (del_start..del_end)
                .map(|k| changes[k].1.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let ins_block: String = (ins_start..ins_end)
                .map(|k| changes[k].1.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let hunk_ratio = strsim_ratio(&del_block, &ins_block);

            if hunk_ratio < 0.4 {
                // Structural replacement — group reds then greens.
                for change in &changes[del_start..del_end] {
                    body = body.child(render_diff_line_plain(
                        "-",
                        &change.1,
                        code_size,
                        with_alpha(theme().danger, 0.8),
                        with_alpha(theme().danger, 0.1),
                    ));
                }
                for change in &changes[ins_start..ins_end] {
                    body = body.child(render_diff_line_plain(
                        "+",
                        &change.1,
                        code_size,
                        with_alpha(theme().success, 0.8),
                        with_alpha(theme().success, 0.1),
                    ));
                }
            } else {
                // Similar hunk — interleave with per-line intraline.
                let paired = del_count.min(ins_count);
                for j in 0..paired {
                    let del_line = &changes[del_start + j].1;
                    let ins_line = &changes[ins_start + j].1;
                    let ratio = strsim_ratio(del_line, ins_line);
                    if ratio > 0.4 {
                        body = body.child(render_diff_line_intraline(
                            "-", del_line, ins_line, true, code_size,
                        ));
                        body = body.child(render_diff_line_intraline(
                            "+", ins_line, del_line, false, code_size,
                        ));
                    } else {
                        body = body.child(render_diff_line_plain(
                            "-",
                            del_line,
                            code_size,
                            with_alpha(theme().danger, 0.8),
                            with_alpha(theme().danger, 0.1),
                        ));
                        body = body.child(render_diff_line_plain(
                            "+",
                            ins_line,
                            code_size,
                            with_alpha(theme().success, 0.8),
                            with_alpha(theme().success, 0.1),
                        ));
                    }
                }
                for j in paired..del_count {
                    body = body.child(render_diff_line_plain(
                        "-",
                        &changes[del_start + j].1,
                        code_size,
                        with_alpha(theme().danger, 0.8),
                        with_alpha(theme().danger, 0.1),
                    ));
                }
                for j in paired..ins_count {
                    body = body.child(render_diff_line_plain(
                        "+",
                        &changes[ins_start + j].1,
                        code_size,
                        with_alpha(theme().success, 0.8),
                        with_alpha(theme().success, 0.1),
                    ));
                }
            }
            continue;
        }

        // Equal line.
        if i < changes.len() && changes[i].0 == ChangeTag::Equal {
            body = body.child(render_diff_line_plain(
                " ",
                &changes[i].1,
                code_size,
                with_alpha(theme().text_secondary, 0.5),
                with_alpha(theme().bg_raised, 0.0),
            ));
            i += 1;
        }
    }

    diff.child(scroll_x(
        ElementId::Name(format!("diff-body-{block_id}").into()),
        body,
    ))
}

fn strsim_ratio(a: &str, b: &str) -> f64 {
    let diff = TextDiff::from_words(a, b);
    let matching: usize = diff
        .iter_all_changes()
        .filter(|c| c.tag() == ChangeTag::Equal)
        .map(|c| c.value().len())
        .sum();
    let total = a.len() + b.len();
    if total == 0 {
        return 1.0;
    }
    (2 * matching) as f64 / total as f64
}

fn render_diff_line_plain(
    prefix: &'static str,
    text: &str,
    code_size: f32,
    text_color: Hsla,
    bg_color: Hsla,
) -> Div {
    // No `w_full().min_w_0()` and no `flex_1` on the text: those are what made
    // a long line wrap, and a wrapped diff line renders its continuation
    // without the +/- that says which side it came from (DEV-577). The line
    // keeps its natural width; the body around it scrolls.
    div()
        .flex_shrink_0()
        // At least as wide as the body, so a short line's background reaches
        // the same right edge as a long one instead of stopping where its text
        // happens to end. Wider than the body when the line is longer — that is
        // what there is to scroll.
        .min_w(relative(1.0))
        .px(px(10.0))
        .py(px(1.0))
        .bg(bg_color)
        .flex()
        .gap(px(6.0))
        .child(
            div()
                .flex_shrink_0()
                .w(px(10.0))
                .text_color(text_color)
                .text_size(px(code_size))
                .font_family(crate::theme::FONT_MONO)
                .child(prefix),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_color(text_color)
                .text_size(px(code_size))
                .font_family(crate::theme::FONT_MONO)
                .child(selection::text(text.to_string())),
        )
}

fn render_diff_line_intraline(
    prefix: &'static str,
    this_line: &str,
    other_line: &str,
    is_delete: bool,
    code_size: f32,
) -> Div {
    let (base_color, bg_color, highlight_bg) = if is_delete {
        (
            with_alpha(theme().danger, 0.8),
            with_alpha(theme().danger, 0.1),
            with_alpha(theme().danger, 0.3),
        )
    } else {
        (
            with_alpha(theme().success, 0.8),
            with_alpha(theme().success, 0.1),
            with_alpha(theme().success, 0.3),
        )
    };

    let word_diff = TextDiff::from_words(other_line, this_line);
    let mono = Font {
        family: crate::theme::FONT_MONO.into(),
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
        features: FontFeatures::disable_ligatures(),
        fallbacks: None,
    };

    let mut full_text = String::new();
    let mut runs: Vec<TextRun> = Vec::new();

    for change in word_diff.iter_all_changes() {
        let val = change.value();
        match change.tag() {
            ChangeTag::Equal => {
                full_text.push_str(val);
                runs.push(TextRun {
                    len: val.len(),
                    font: mono.clone(),
                    color: base_color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                });
            }
            ChangeTag::Insert => {
                full_text.push_str(val);
                runs.push(TextRun {
                    len: val.len(),
                    font: mono.clone(),
                    color: base_color,
                    background_color: Some(highlight_bg),
                    underline: None,
                    strikethrough: None,
                });
            }
            ChangeTag::Delete => {
                // Words only in the other line — skip for this line's render.
            }
        }
    }

    // Merge adjacent runs with same styling to reduce render overhead.
    let mut merged: Vec<TextRun> = Vec::new();
    for run in runs {
        if let Some(last) = merged.last_mut() {
            if last.background_color == run.background_color {
                last.len += run.len;
                continue;
            }
        }
        merged.push(run);
    }

    let full_text = SharedString::from(full_text);
    let styled = StyledText::new(full_text.clone()).with_runs(merged);
    let styled = selection::styled(full_text, styled);

    // Sized to its content for the same reason as the plain line: the body
    // scrolls, the line does not wrap (DEV-577).
    div()
        .flex_shrink_0()
        .min_w(relative(1.0))
        .px(px(10.0))
        .py(px(1.0))
        .bg(bg_color)
        .flex()
        .gap(px(6.0))
        .child(
            div()
                .flex_shrink_0()
                .w(px(10.0))
                .text_color(base_color)
                .text_size(px(code_size))
                .font_family(crate::theme::FONT_MONO)
                .child(prefix),
        )
        .child(div().flex_shrink_0().text_size(px(code_size)).child(styled))
}

// ── Session end ───────────────────────────────────────────────────

fn render_session_end(
    duration_ms: u64,
    cost_usd: f64,
    _num_turns: u32,
    is_error: bool,
    result_text: Option<&str>,
    font_size: f32,
) -> Div {
    let color = if is_error {
        theme().danger
    } else {
        theme().teal
    };
    let secs = duration_ms / 1000;
    let duration = if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    };

    // Subtle inline stats after each turn (cost/duration), NOT a "session
    // complete" banner. The conversation isn't over — each claude -p
    // invocation is one turn, and the user can keep sending follow-ups.
    let label = if is_error { "Turn failed" } else { "Turn" };
    let mut block = div()
        .w_full()
        .min_w_0()
        .mt(px(4.0))
        .mb(px(4.0))
        .px(px(6.0))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(color)
                        .text_size(px(font_size - 2.0))
                        .child(label),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(with_alpha(theme().text_secondary, 0.7))
                        .text_size(px(font_size - 2.0))
                        .child(format!("{duration} · ${cost_usd:.4}")),
                ),
        );

    // Show error text if available
    if let Some(text) = result_text {
        if !text.is_empty() {
            let preview = if text.len() > 500 {
                format!("{}...", truncate_to_char_boundary(text, 497))
            } else {
                text.to_string()
            };
            block = block.child(
                div()
                    .w_full()
                    .min_w_0()
                    .mt(px(6.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(with_alpha(theme().bg_raised, 0.4))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_color(if is_error {
                                theme().danger
                            } else {
                                theme().text_secondary
                            })
                            .text_size(px(font_size - 1.0))
                            .child(preview),
                    ),
            );
        }
    }

    block
}

// ── Prompts ───────────────────────────────────────────────────────

fn sender_name(sender: &Sender) -> String {
    match sender {
        Sender::You => "You".to_string(),
        Sender::Floor => "From the Floor".to_string(),
        Sender::Allele => "From Allele".to_string(),
        Sender::Program(Some(name)) => format!("From {name}"),
        Sender::Program(None) => "From another program".to_string(),
        Sender::Session(Some(name)) => format!("From {name}"),
        Sender::Session(None) => "From another session".to_string(),
        Sender::ClaudeCode => "From Claude Code".to_string(),
    }
}

/// A message as one line: who said it and how it begins. A click opens it.
fn one_line(
    block_id: BlockId,
    name: impl Styled + IntoElement,
    text: &str,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> AnyElement {
    let begins = text.split_whitespace().take(40);
    let begins = begins.collect::<Vec<_>>().join(" ").replace("**", "");
    div()
        .w_full()
        .min_w_0()
        .px(px(10.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(px(font_size - 1.0))
        .text_color(theme().text_secondary)
        .child(chevron(true))
        .child(name.flex_shrink_0().font_weight(FontWeight::BOLD))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(selection::text(begins)),
        )
        .id(("message-line", block_id))
        .debug_selector(move || format!("line-{block_id}"))
        .cursor_pointer()
        .hover(|s| s.text_color(theme().text_primary))
        .on_click(
            cx.listener(move |this: &mut RichView, _: &ClickEvent, _, cx| {
                this.toggle_block(block_id, cx);
            }),
        )
        .into_any_element()
}

/// A prompt, headed by who sent it. Yours stands out and is shown whole; the
/// others are one line until you open them.
fn render_prompt(
    block_id: BlockId,
    prompt: &Prompt,
    collapsed: bool,
    opened: &Opened,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> AnyElement {
    let yours = prompt.sender == Sender::You;
    let name = div()
        .id(("prompt", block_id))
        .debug_selector(move || format!("prompt-{block_id}"))
        .child(selection::text(sender_name(&prompt.sender)));
    let toggle = cx.listener(move |this: &mut RichView, _: &ClickEvent, _, cx| {
        this.toggle_block(block_id, cx);
    });
    if collapsed {
        return one_line(block_id, name, &prompt.text, font_size, cx);
    }
    let name = match yours {
        true => name,
        false => name.cursor_pointer().on_click(toggle),
    };
    let colour = if yours {
        theme().accent
    } else {
        theme().text_secondary
    };
    let mut card = div()
        .w_full()
        .min_w_0()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(6.0))
        // Strong enough to find while scrolling. Solid blue would hide what is
        // selected in it (DEV-2046).
        .bg(with_alpha(colour, if yours { 0.24 } else { 0.05 }))
        .map(|card| match yours {
            true => card.border_l_4().border_color(colour),
            false => card.border_l_2().border_color(with_alpha(colour, 0.4)),
        })
        // Not a flex column: that measures the text at the card's full width,
        // and the narrower text then spills out of the card.
        .child(
            div()
                .text_color(colour)
                .text_size(px(font_size))
                .font_weight(FontWeight::BOLD)
                .flex()
                .justify_between()
                .child(name)
                .children(prompt.at.filter(|_| yours).map(|at| {
                    div()
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme().text_secondary)
                        .child(crate::catch_up::facts::clock_time(at))
                })),
        );
    if !prompt.text.is_empty() {
        card = card.child(if yours {
            div()
                .w_full()
                .min_w_0()
                .max_w(terminal_prose_width(font_size))
                .text_color(theme().text_primary)
                .text_size(px(font_size))
                .child(links::text(
                    format!("links-{block_id}-prompt"),
                    prompt.text.clone(),
                    cx,
                ))
        } else {
            render_text(
                block_id,
                Part::Input,
                &prompt.text,
                theme().text_body,
                false,
                opened,
                font_size,
                cx,
            )
        });
    }
    if !prompt.pictures.is_empty() {
        card = card.child(render_pictures(
            block_id,
            &prompt.pictures,
            THUMBNAIL,
            font_size,
            cx,
        ));
    }
    card.into_any_element()
}

// ── Notice (DEV-321) ──────────────────────────────────────────────

/// A single quiet line for a session event that carries signal but isn't
/// conversation — a PR opened, an artifact published, a file edited outside
/// Claude. Deliberately lighter than a tool call: these punctuate the
/// narrative, they don't compete with it.
fn render_notice(
    block_id: BlockId,
    kind: NoticeKind,
    content: &str,
    link: Option<&str>,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Div {
    let color = if kind.is_error() {
        theme().danger
    } else {
        theme().text_faint
    };
    let mut row = div()
        .w_full()
        .min_w_0()
        .my(px(2.0))
        .pl(px(24.0))
        .flex()
        .items_baseline()
        .gap(px(6.0))
        .text_size(px(font_size - 1.0))
        .text_color(color)
        .child(div().flex_shrink_0().child(kind.glyph()))
        .child(div().min_w_0().child(links::text(
            format!("links-{block_id}-notice"),
            content.to_string(),
            cx,
        )));

    if let Some(link) = link {
        row = row.child(
            div()
                .min_w_0()
                .text_color(with_alpha(color, 0.7))
                .child(links::text(
                    format!("links-{block_id}-target"),
                    link.to_string(),
                    cx,
                )),
        );
    }
    row
}

// ── Permission request ────────────────────────────────────────────

fn render_permission_request(
    tool_name: Option<&str>,
    summary: Option<&str>,
    input: Option<&serde_json::Value>,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Div {
    // DEV-34: build the normalized request so the card can show purpose,
    // target, and an assessed risk level rather than a bare tool name.
    let request = tool_name
        .map(|name| PermissionRequest::from_tool(name, input.unwrap_or(&serde_json::Value::Null)));

    let label = match tool_name {
        Some(name) => format!("{name} wants permission"),
        None => "Permission requested".to_string(),
    };

    let mut card = div()
        .w_full()
        .min_w_0()
        .my(px(8.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(6.0))
        .bg(with_alpha(theme().attention, 0.1))
        .border_l_2()
        .border_color(theme().attention);

    // Header row: icon + tool label + risk badge
    card = card.child(
        div()
            .w_full()
            .min_w_0()
            .flex()
            .gap(px(8.0))
            .items_center()
            .child(crate::icon::icon(
                crate::icon::name::PAUSE,
                font_size,
                theme().attention,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme().attention)
                    .text_size(px(font_size))
                    .font_weight(FontWeight::BOLD)
                    .child(label),
            )
            .children(request.as_ref().map(|r| risk_badge(r.risk, font_size))),
    );

    // Purpose line ("run a shell command", "modify a file", …).
    if let Some(req) = request.as_ref() {
        card = card.child(
            div()
                .w_full()
                .min_w_0()
                .mt(px(4.0))
                .pl(px(24.0))
                .text_color(theme().text_secondary)
                .text_size(px(font_size - 1.0))
                .child(req.purpose.clone()),
        );
    }

    // Summary line (command, file path, etc.)
    if let Some(text) = summary {
        card = card.child(
            div()
                .w_full()
                .min_w_0()
                .mt(px(4.0))
                .pl(px(24.0))
                .text_color(theme().text_body)
                .text_size(px(font_size - 1.0))
                .font_family(crate::theme::FONT_MONO)
                .child(selection::text(text.to_string())),
        );
    }

    // Action row: Allow / Reject / Open in terminal (DEV-78). The transcript
    // sidecar is always attached to a session with a terminal, so all three
    // apply here — `permissions::available_actions` gates this at the model
    // level for callers that may lack a terminal.
    card = card.child(
        div()
            .w_full()
            .min_w_0()
            .mt(px(8.0))
            .pl(px(24.0))
            .flex()
            .gap(px(8.0))
            .items_center()
            .child(permission_action_button(
                "permission-allow-btn",
                "Allow",
                theme().success,
                PermissionAction::Allow,
                font_size,
                cx,
            ))
            .child(permission_action_button(
                "permission-reject-btn",
                "Reject",
                theme().danger,
                PermissionAction::Reject,
                font_size,
                cx,
            ))
            .child(permission_action_button(
                "permission-open-terminal-btn",
                "Open in terminal",
                theme().text_secondary,
                PermissionAction::OpenTerminal,
                font_size,
                cx,
            )),
    );

    card
}

/// One permission-card action button. Records the decision into the ledger's
/// decision log, then emits the matching `RichViewEvent` for the parent to
/// route into the PTY / UI (DEV-78).
fn permission_action_button(
    id: &'static str,
    label: &'static str,
    color: Hsla,
    action: PermissionAction,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(12.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(with_alpha(color, 0.15))
        .text_color(color)
        .text_size(px(font_size - 1.0))
        .font_weight(FontWeight::BOLD)
        .cursor(gpui::CursorStyle::PointingHand)
        .child(label)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| {
                // Retain the decision before resolving (DEV-34/78).
                this.conversation
                    .document
                    .record_permission_decision(action);
                cx.emit(match action {
                    PermissionAction::Allow => RichViewEvent::AllowPermission,
                    PermissionAction::Reject => RichViewEvent::RejectPermission,
                    PermissionAction::OpenTerminal => RichViewEvent::OpenTerminal,
                });
            }),
        )
}

/// A small coloured risk badge ("LOW" / "MEDIUM" / "HIGH") for a permission
/// card (DEV-34).
fn risk_badge(risk: RiskLevel, font_size: f32) -> Div {
    let color = match risk {
        RiskLevel::Low => theme().success,
        RiskLevel::Medium => theme().attention,
        RiskLevel::High => theme().danger,
    };
    div()
        .flex_shrink_0()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(with_alpha(color, 0.15))
        .text_color(color)
        .text_size(px(font_size - 3.0))
        .font_weight(FontWeight::BOLD)
        .child(risk.label().to_uppercase())
}

// ── Awaiting response (thinking indicator) ────────────────────────

fn render_awaiting(font_size: f32) -> Div {
    div()
        .my(px(6.0))
        .px(px(10.0))
        .py(px(6.0))
        .flex()
        .gap(px(8.0))
        .items_center()
        .child(crate::icon::icon(
            crate::icon::name::CIRCLE_FILL,
            font_size - 4.0,
            theme().attention,
        ))
        .child(
            div()
                .text_color(theme().text_secondary)
                .text_size(px(font_size - 1.0))
                .child("Thinking…"),
        )
}

// ── ANSI escape stripping ────────────────────────────────────────

/// Strip ANSI escape sequences (CSI, OSC, simple ESC) from text.
/// Tool output (especially Bash/test runners) contains colour codes
/// that the transcript view should display as plain text.
pub(super) fn strip_ansi(input: &str) -> String {
    if !input.contains('\x1b') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.clone().next() {
                Some('[') => {
                    chars.next(); // consume '['
                                  // CSI: parameter bytes (0x30–0x3F), intermediate (0x20–0x2F), final (0x40–0x7E)
                    loop {
                        match chars.next() {
                            Some(ch) if ('@'..='~').contains(&ch) => break,
                            None => break,
                            _ => {}
                        }
                    }
                }
                Some(']') => {
                    chars.next(); // consume ']'
                                  // OSC: consume until BEL or ST (ESC \)
                    loop {
                        match chars.next() {
                            Some('\x07') => break,
                            Some('\x1b') => {
                                chars.next();
                                break;
                            }
                            None => break,
                            _ => {}
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                } // two-byte ESC sequence
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::strip_ansi;

    #[test]
    fn strip_sgr_codes() {
        let input = "\x1b[90mTests:\x1b[39m \x1b[33;1m2 deprecated\x1b[39;22m";
        assert_eq!(strip_ansi(input), "Tests: 2 deprecated");
    }

    #[test]
    fn strip_cursor_movement() {
        assert_eq!(
            strip_ansi("\x1b[1A\x1b[90mParallel:\x1b[39m 16"),
            "Parallel: 16"
        );
    }

    #[test]
    fn passthrough_clean_text() {
        let clean = "no escapes here";
        assert_eq!(strip_ansi(clean), clean);
    }

    #[test]
    fn preserves_utf8() {
        let input = "\x1b[32m✓ passed\x1b[0m — done";
        assert_eq!(strip_ansi(input), "✓ passed — done");
    }
}

#[cfg(test)]
mod agent_group_tests {
    use super::{short_agent, starts_agent_run};

    #[test]
    fn agent_run_starts_on_entering_or_switching_agents() {
        // main → subagent: starts a run.
        assert!(starts_agent_run(None, Some("a1")));
        // same subagent continues: no new header.
        assert!(!starts_agent_run(Some("a1"), Some("a1")));
        // switching subagents: new header.
        assert!(starts_agent_run(Some("a1"), Some("a2")));
        // subagent → main: not an agent run.
        assert!(!starts_agent_run(Some("a1"), None));
        // main → main: nothing.
        assert!(!starts_agent_run(None, None));
    }

    #[test]
    fn short_agent_trims_prefix_and_length() {
        assert_eq!(short_agent("toolu_0123456789"), "012345");
        assert_eq!(short_agent("abc"), "abc");
    }
}

#[cfg(test)]
mod unread_tests {
    use super::is_content_block;
    use crate::rich::document::RichDocument;
    use crate::rich::reader::UnreadTracker;
    use crate::stream::RichEvent;

    fn text(s: &str) -> RichEvent {
        RichEvent::TextBlock {
            text: s.into(),
            said: Default::default(),
            parent_agent_id: None,
        }
    }

    // Mirrors RichView's unread accounting (baseline highest → new content is
    // unread, transient blocks excluded) against a real document.
    #[test]
    fn baseline_then_new_content_is_unread_transient_excluded() {
        let mut doc = RichDocument::new();
        doc.apply_event(text("old history"));

        // Baseline: everything present is read.
        let mut unread = UnreadTracker::new();
        if let Some(h) = doc.blocks().iter().map(|b| b.id).max() {
            unread.mark_viewed(h);
        }
        let count = |doc: &RichDocument, u: &UnreadTracker| {
            doc.blocks()
                .iter()
                .filter(|b| is_content_block(&b.kind) && u.is_unread(b.id))
                .count()
        };
        assert_eq!(count(&doc, &unread), 0, "history is read after baseline");

        // New content arrives → unread.
        let new_id = doc.apply_event(text("brand new reply")).unwrap();
        // A transient thinking indicator must NOT count as unread.
        doc.push_awaiting_indicator();
        assert_eq!(count(&doc, &unread), 1, "only the new text block is unread");
        assert!(unread.is_unread(new_id));

        // Acknowledge → back to zero.
        if let Some(h) = doc.blocks().iter().map(|b| b.id).max() {
            unread.mark_viewed(h);
        }
        assert_eq!(count(&doc, &unread), 0, "acknowledging clears unread");
    }
}

#[cfg(test)]
mod replace_tests {
    use super::{block_index_text, Conversation, RichView};
    use crate::stream::{Prompt, RichEvent};
    // Not `gpui::*`: it has a `test` that hides the usual one.
    use gpui::{px, AppContext as _, Entity, ListOffset, TestAppContext};

    fn conversation(texts: std::ops::Range<usize>) -> Conversation {
        let mut conversation = Conversation::new(Default::default());
        for n in texts {
            conversation.apply_event(RichEvent::TextBlock {
                text: format!("said {n}"),
                said: Default::default(),
                parent_agent_id: None,
            });
        }
        conversation
    }

    fn view(cx: &mut TestAppContext) -> Entity<RichView> {
        cx.update(|cx| {
            cx.new(|cx| {
                let kind = crate::settings::AgentKind::Claude;
                RichView::new(cx, "s".into(), 13.0, Default::default(), kind)
            })
        })
    }

    fn at_top(view: &RichView) -> Option<String> {
        let ix = view.list_state.logical_scroll_top().item_ix;
        let block = view.conversation.document.blocks().get(ix)?;
        Some(block_index_text(&block.kind))
    }

    #[gpui::test]
    fn the_reader_keeps_their_place_when_the_rest_arrives(cx: &mut TestAppContext) {
        view(cx).update(cx, |view, cx| {
            view.replace(conversation(80..100), None, cx);
            view.list_state.scroll_to(ListOffset {
                item_ix: 5,
                offset_in_item: px(7.0),
            });
            view.expanded_rails.insert(5);
            view.unread.mark_viewed(12);
            view.unread_baselined = true;
            view.push_permission_request(Some("Bash".into()), None, None, cx);

            view.replace(conversation(0..100), Some(80), cx);

            assert_eq!(at_top(view).as_deref(), Some("said 85"));
            let top = view.list_state.logical_scroll_top();
            assert_eq!(top.offset_in_item, px(7.0));
            assert!(view.expanded_rails.contains(&85));
            assert_eq!(view.unread.last_viewed(), Some(92));
            assert!(view.conversation.document.has_permission_block());
            assert_eq!(view.list_state.item_count(), 101);
        });
    }

    #[gpui::test]
    fn a_reader_at_the_end_stays_at_the_end(cx: &mut TestAppContext) {
        view(cx).update(cx, |view, cx| {
            view.replace(conversation(80..100), None, cx);
            view.replace(conversation(0..100), Some(80), cx);
            assert_eq!(view.list_state.logical_scroll_top().item_ix, 100);
        });
    }

    #[gpui::test]
    fn nothing_carries_over_from_a_rewritten_conversation(cx: &mut TestAppContext) {
        view(cx).update(cx, |view, cx| {
            view.replace(conversation(0..20), None, cx);
            view.list_state.scroll_to(ListOffset {
                item_ix: 2,
                offset_in_item: px(0.0),
            });
            view.expanded_rails.insert(5);
            view.replace(conversation(0..20), None, cx);
            assert_eq!(view.list_state.logical_scroll_top().item_ix, 20);
            assert!(view.expanded_rails.is_empty());
        });
    }

    #[test]
    fn only_the_first_prose_of_a_turn_names_its_speaker() {
        let mut c = conversation(0..2);
        c.push_user_prompt(Prompt::from("go on"));
        c.apply_event(RichEvent::TextBlock {
            text: "a".into(),
            said: Default::default(),
            parent_agent_id: None,
        });
        c.apply_event(RichEvent::TextBlock {
            text: "b".into(),
            said: Default::default(),
            parent_agent_id: None,
        });
        let named: Vec<_> = (0..c.document.block_count())
            .filter(|ix| c.document.names_speaker(*ix))
            .collect();
        assert_eq!(named, [0, 3]);
    }
}
