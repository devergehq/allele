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
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use similar::{ChangeTag, TextDiff};

use super::column::{framed, mono_width, scroll_x, terminal_prose_width};
use super::compose_bar::{ComposeBar, ComposeBarEvent};
use super::document::{
    short_path, truncate_to_char_boundary, Block, BlockId, BlockKind, RichDocument,
};
use super::locus_status::Stage;
use super::markdown::{half_line, TypeStyle};
use super::narrative::{Annotation, NarrativeRole, StageSource};
use super::permissions::{PermissionAction, PermissionRequest, RiskLevel};
use super::reader::{JumpKind, NarrativeIndex, NavCounts, UnreadTracker};
use crate::stream::{NoticeKind, RichEvent};
use crate::text_input::{TextInput, TextInputEvent};

// ── Catppuccin Mocha palette (matching terminal) ──────────────────

// ── Events emitted to parent ──────────────────────────────────────

pub enum RichViewEvent {
    /// User pressed Cmd+Enter in the compose bar. The parent is responsible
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
    /// User clicked a link in the agent's prose. `url` is the raw markdown
    /// destination. The parent routes it as an agent-origin deep link, which
    /// confines file targets to this session's clone (DEV-1252).
    OpenLink { url: String },
}

// ── View ──────────────────────────────────────────────────────────

pub struct RichView {
    focus_handle: FocusHandle,
    document: RichDocument,
    compose_bar: Entity<ComposeBar>,
    font_size: f32,
    /// Per-block override of whether a tool result is expanded (DEV-576).
    ///
    /// An override rather than a set of open blocks, because the default is not
    /// uniform: a failed call opens by default and everything else clamps, and
    /// the reader must be able to reverse either.
    output_open: std::collections::HashMap<super::document::BlockId, bool>,
    /// Rail runs the reader has opened (DEV-575), by the run's first block id.
    ///
    /// Kept here rather than on `Block.collapsed`: whether the rail is open is
    /// a different question from whether a given call's input JSON is
    /// expanded, and sharing one flag would answer both at once.
    expanded_rails: std::collections::HashSet<super::document::BlockId>,
    /// What to call the agent when a turn's prose is attributed (DEV-574).
    /// Derived from the session's configured agent, so an OpenCode session
    /// does not get labelled "Claude".
    agent_label: SharedString,
    /// Whether the compose bar is locked because a turn is in flight.
    /// Driven externally via `set_busy` — the sidecar view itself never
    /// computes this, since busy state depends on the PTY/transcript
    /// observation loop the parent owns.
    busy: bool,
    /// GPUI virtual list state — only renders visible blocks + overdraw,
    /// giving O(visible) render cost instead of O(total).
    list_state: ListState,
    /// Navigation index over the narrative (DEV-31): powers the jump strip
    /// and (later) search. Populated as blocks are added.
    index: NarrativeIndex,
    /// Seq (BlockId) most recently jumped to, so repeated clicks on a nav
    /// chip cycle through that category's targets (DEV-75).
    last_jump_seq: Option<usize>,
    /// "Since last viewed" tracker (DEV-76). Baselined on first non-empty
    /// render so pre-existing history counts as read; blocks that arrive
    /// afterwards are unread until acknowledged.
    unread: UnreadTracker,
    unread_baselined: bool,
    /// Transcript search (DEV-75): embedded query input, whether the search
    /// bar is open, matching block seqs, and the current match position.
    search_input: Entity<TextInput>,
    search_open: bool,
    search_matches: Vec<usize>,
    search_pos: usize,
    /// Draw the compose bar under the feed. Off where the parent draws its
    /// own below other parts (the remote conversation view, DEV-1272).
    compose_visible: bool,
    /// What an empty conversation says, when it is not waiting on a reply.
    empty_message: SharedString,
}

/// A navigable category selected from the navigation strip (DEV-75).
#[derive(Clone, Copy, PartialEq, Eq)]
enum JumpCategory {
    Phase,
    Decision,
    Outcome,
    Error,
    Artifact,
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
        let focus_handle = cx.focus_handle();

        let compose_bar = cx.new(|cx| ComposeBar::new(cx, font_size, session_id.clone()));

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

        let mut document = RichDocument::new();
        document.set_tool_visibility(tool_visibility);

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

        Self {
            focus_handle,
            document,
            compose_bar,
            font_size,
            output_open: std::collections::HashMap::new(),
            expanded_rails: std::collections::HashSet::new(),
            agent_label: agent_display_name(agent_kind).into(),
            busy: false,
            list_state,
            index: NarrativeIndex::new(),
            last_jump_seq: None,
            unread: UnreadTracker::new(),
            unread_baselined: false,
            search_input,
            search_open: false,
            search_matches: Vec::new(),
            search_pos: 0,
            compose_visible: true,
            empty_message: "Send a message to start.".into(),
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

    /// What an empty conversation says instead of "Send a message to start."
    pub fn with_empty_message(mut self, message: impl Into<SharedString>) -> Self {
        self.empty_message = message.into();
        self
    }

    /// Scroll the virtual list to the block with the given stable seq (BlockId).
    fn scroll_to_seq(&self, seq: usize) {
        if let Some(ix) = self.document.blocks().iter().position(|b| b.id == seq) {
            self.list_state.scroll_to_reveal_item(ix);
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
        self.search_matches = self.index.search(&query);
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
        self.document.blocks().iter().map(|b| b.id).max()
    }

    /// Number of unread *content* blocks (arrived since the baseline / last
    /// acknowledge). Transient blocks (thinking indicator, permission prompt)
    /// are excluded so they don't register as "new".
    fn unread_block_count(&self) -> usize {
        if !self.unread_baselined {
            return 0;
        }
        self.document
            .blocks()
            .iter()
            .filter(|b| is_content_block(&b.kind) && self.unread.is_unread(b.id))
            .count()
    }

    /// Scroll to the first unread block and mark everything read (DEV-76).
    fn jump_to_first_unread(&mut self, cx: &mut Context<Self>) {
        let first_unread = self
            .document
            .blocks()
            .iter()
            .filter(|b| is_content_block(&b.kind) && self.unread.is_unread(b.id))
            .map(|b| b.id)
            .min();
        if let Some(id) = first_unread {
            if let Some(ix) = self.document.blocks().iter().position(|b| b.id == id) {
                self.list_state.scroll_to_reveal_item(ix);
            }
        }
        if let Some(h) = self.highest_seq() {
            self.unread.mark_viewed(h);
        }
        cx.notify();
    }

    /// Scroll to the next navigable point of `cat`, cycling on repeat (DEV-75).
    fn jump_next_category(&mut self, cat: JumpCategory, cx: &mut Context<Self>) {
        let pred = |k: &JumpKind| match cat {
            JumpCategory::Phase => matches!(k, JumpKind::Phase(_)),
            JumpCategory::Decision => matches!(k, JumpKind::Decision),
            JumpCategory::Outcome => matches!(k, JumpKind::Outcome),
            JumpCategory::Error => matches!(k, JumpKind::Error),
            JumpCategory::Artifact => matches!(k, JumpKind::Artifact),
        };
        if let Some(target) = self.index.jump_after(self.last_jump_seq, pred) {
            self.last_jump_seq = Some(target.seq);
            // JumpTarget.seq is a stable BlockId; map it to the list index.
            if let Some(ix) = self
                .document
                .blocks()
                .iter()
                .position(|b| b.id == target.seq)
            {
                self.list_state.scroll_to_reveal_item(ix);
            }
            cx.notify();
        }
    }

    /// Record a freshly-created block into the navigation index (DEV-31).
    fn index_block(&mut self, id: BlockId) {
        let Some((text, artifact, annotation)) =
            self.document.blocks().iter().find(|b| b.id == id).map(|b| {
                let (text, artifact) = block_index_fields(&b.kind);
                (text, artifact, self.document.annotation(id).cloned())
            })
        else {
            return;
        };
        if let Some(annotation) = annotation {
            self.index
                .record(id, &annotation, &text, artifact.as_deref());
        }
    }

    /// Counts of navigable points, for the navigation strip.
    #[allow(dead_code)]
    pub fn nav_counts(&self) -> NavCounts {
        self.index.counts()
    }

    /// Apply one event from the transcript tailer. The caller is
    /// responsible for watching `~/.claude/projects/<cwd>/<session>.jsonl`
    /// (+ `subagents/*.jsonl`) and feeding each parsed event in order.
    pub fn apply_event(&mut self, event: RichEvent, cx: &mut Context<Self>) {
        let old_count = self.document.block_count();
        let created = self.document.apply_event(event);
        if let Some(id) = created {
            self.index_block(id);
        }
        let new_count = self.document.block_count();
        self.sync_list_state(old_count, new_count);
        cx.notify();
    }

    /// Echo a user prompt into the document. The parent should call this
    /// after routing a ComposeBar submit into the PTY, so the user's text
    /// appears in the feed immediately without waiting for Claude Code to
    /// write it to the transcript.
    pub fn push_user_prompt(&mut self, text: String, cx: &mut Context<Self>) {
        let old_count = self.document.block_count();
        let prompt_id = self.document.push_user_prompt(text);
        self.index_block(prompt_id);
        self.document.push_awaiting_indicator();
        let new_count = self.document.block_count();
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
        let old_count = self.document.block_count();
        self.document
            .push_permission_request(tool_name, summary, input);
        let new_count = self.document.block_count();
        self.sync_list_state(old_count, new_count);
        cx.notify();
    }

    /// Remove the permission request block. Called by the parent when
    /// the session leaves AwaitingInput.
    pub fn clear_permission_request(&mut self, cx: &mut Context<Self>) {
        if !self.document.has_permission_block() {
            return;
        }
        let old_count = self.document.block_count();
        self.document.clear_permission_request();
        let new_count = self.document.block_count();
        self.sync_list_state(old_count, new_count);
        cx.notify();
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
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let font_size = self.font_size;
        // DEV-574: a run of settled text blocks in one turn renders as a single
        // markdown document. `run_len_at` reports 0 for a block an earlier run
        // already absorbed — it still occupies its list slot, so every index
        // the jump and search indexes hold stays valid, it just draws nothing.
        let run_len = self.document.run_len_at(ix);
        if run_len == 0 {
            return div().into_any_element();
        }

        // DEV-575: a run of routine calls draws as one line unless opened. When
        // it is opened the same line stays on as a header, so the run is still
        // legible as a group and there is somewhere to click to close it again.
        let mut rail_header = None;
        if let Some((start, len)) = self.document.rail_run_at(ix) {
            let Some(start_id) = self.document.blocks().get(start).map(|b| b.id) else {
                return div().into_any_element();
            };
            let open = self.expanded_rails.contains(&start_id);
            if !open && ix != start {
                return div().into_any_element();
            }
            if ix == start {
                let (summary, count) = self.document.rail_summary(start, len);
                let header = render_rail(start_id, &summary, count, open, font_size, cx);
                if !open {
                    return framed(font_size, header).into_any_element();
                }
                rail_header = Some(header);
            }
        }
        let merged = (run_len > 1).then(|| self.document.run_content(ix, run_len));
        let speaker = self
            .document
            .starts_turn_prose(ix)
            .then(|| self.agent_label.clone());
        let Some(block) = self.document.blocks().get(ix) else {
            return div().into_any_element();
        };
        let annotation = self.document.annotation(block.id);

        // DEV-77: label the start of a delegated-agent run so a block of
        // subagent output reads as one grouped unit rather than anonymous
        // indented lines.
        let cur_agent = block.parent_agent_id.as_deref();
        let prev_agent = ix
            .checked_sub(1)
            .and_then(|p| self.document.blocks().get(p))
            .and_then(|b| b.parent_agent_id.as_deref());
        let agent_header = starts_agent_run(prev_agent, cur_agent).then(|| {
            render_agent_header(cur_agent.map(short_agent).unwrap_or_default(), font_size)
        });

        let output_open = self.output_open.get(&block.id).copied();
        let block_el = render_block(
            block,
            annotation,
            font_size,
            merged,
            speaker,
            output_open,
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
        framed(font_size, content).into_any_element()
    }

    fn render_scrollbar(&self) -> Div {
        let max_offset = self.list_state.max_offset_for_scrollbar().height;
        let current_offset = -self.list_state.scroll_px_offset_for_scrollbar().y;
        let viewport = self.list_state.viewport_bounds();
        let viewport_height = viewport.size.height;

        let show = max_offset > px(0.0) && viewport_height > px(0.0);

        if !show {
            return div();
        }

        let total_height = max_offset + viewport_height;
        let thumb_ratio = (viewport_height / total_height).min(1.0);
        let thumb_height = (viewport_height * thumb_ratio).max(px(20.0));
        let scroll_fraction = current_offset / max_offset;
        let thumb_top = (viewport_height - thumb_height) * scroll_fraction;

        div()
            .absolute()
            .right(px(1.0))
            .top(px(0.0))
            .bottom(px(0.0))
            .w(px(8.0))
            .child(
                div()
                    .absolute()
                    .right(px(1.0))
                    .w(px(6.0))
                    .h(thumb_height)
                    .top(thumb_top)
                    .rounded(px(6.0))
                    .bg(with_alpha(theme().text_primary, 0.25)),
            )
    }
}

impl Render for RichView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font_size = self.font_size;
        let busy = self.busy;
        self.compose_bar
            .update(cx, |bar, cx| bar.set_busy(busy, cx));

        // Empty state — show placeholder instead of the virtual list.
        if self.document.block_count() == 0 {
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
                .when(self.compose_visible, |d| d.child(self.compose_bar.clone()));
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

        // Virtual list — only renders visible blocks + overdraw.
        let feed_list = list(self.list_state.clone(), cx.processor(Self::render_block_at))
            .with_sizing_behavior(ListSizingBehavior::Auto)
            .p(px(12.0))
            .size_full();

        let scrollbar = self.render_scrollbar();
        let nav_counts = self.index.counts();
        let unread = self.unread_block_count();

        // `size_full()` is critical — see comment in previous version.
        // The internal flex-col distributes height between the feed
        // (`flex_1`) and compose bar (`flex_shrink_0`).
        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(theme().bg_base)
            // Navigation strip: search toggle (DEV-75) + "N new" jump chip
            // (DEV-76) + navigable-point chips (DEV-31/75). Always present in
            // the non-empty view so search is reachable.
            .child(self.render_nav_strip(nav_counts, unread, cx))
            // DEV-75 search bar, shown when toggled open.
            .children(self.search_open.then(|| self.render_search_bar(cx)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_hidden()
                    .font_family(crate::theme::FONT_MONO)
                    .line_height(px(crate::terminal::line_height(font_size)))
                    .child(feed_list)
                    .child(scrollbar),
            )
            .when(self.compose_visible, |d| d.child(self.compose_bar.clone()))
    }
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
    annotation: Option<&Annotation>,
    font_size: f32,
    // `merged`: Some when this block starts a merged run (DEV-574) — the
    // joined markdown source for the whole run, replacing this block's own.
    // `speaker`: Some when this block is the first prose of its turn, and so
    // the one place that turn's speaker is named.
    merged: Option<String>,
    speaker: Option<SharedString>,
    // `output_open`: the reader's override of this block's output clamp.
    output_open: Option<bool>,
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

    match &block.kind {
        BlockKind::Text { content, streaming } => {
            let content = merged.as_deref().unwrap_or(content);
            // Links in agent prose are clickable but routed as agent-origin:
            // the parent confines file targets to this session's clone.
            let view = cx.entity().downgrade();
            let sink: super::markdown::LinkSink = std::rc::Rc::new(move |url, _window, cx| {
                let url = url.to_string();
                let _ = view.update(cx, |_, cx| cx.emit(RichViewEvent::OpenLink { url }));
            });
            wrapper = wrapper.child(render_text_block(
                content, *streaming, font_size, block_id, speaker, sink,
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
                output_open,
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
        BlockKind::UserPrompt { content } => {
            wrapper = wrapper.child(render_user_prompt(content, font_size));
        }
        BlockKind::Notice {
            kind,
            content,
            link,
        } => {
            wrapper = wrapper.child(render_notice(*kind, content, link.as_deref(), font_size));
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
                .child(summary.to_string()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_color(with_alpha(theme().text_faint, 0.6))
                .text_size(px(font_size - 3.0))
                .child(format!("({count} calls)")),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| {
                if !this.expanded_rails.remove(&start_id) {
                    this.expanded_rails.insert(start_id);
                }
                cx.notify();
            }),
        )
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
fn block_index_fields(kind: &BlockKind) -> (String, Option<String>) {
    match kind {
        BlockKind::Text { content, .. } => (content.clone(), None),
        BlockKind::Thinking { content } => (content.clone(), None),
        BlockKind::ToolCall {
            tool_name,
            input_summary,
            ..
        } => (format!("{tool_name} {input_summary}"), None),
        BlockKind::Diff { file_path, .. } => (file_path.clone(), Some(file_path.clone())),
        BlockKind::UserPrompt { content } => (content.clone(), None),
        BlockKind::Notice { content, link, .. } => (content.clone(), link.clone()),
        BlockKind::SessionEnd { .. } => ("session complete".to_string(), None),
        _ => (String::new(), None),
    }
}

/// A compact tally of navigable points, shown above the feed.
impl RichView {
    /// The navigation strip: a DEV-76 "N new" jump chip plus DEV-31/75
    /// clickable category chips (phase / decision / outcome / error / file).
    fn render_nav_strip(&self, counts: NavCounts, unread: usize, cx: &mut Context<Self>) -> Div {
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
        if counts.phases > 0 {
            row = row.child(self.nav_chip(
                "nav-phases",
                counts.phases,
                "phases",
                theme().ready,
                JumpCategory::Phase,
                fs,
                cx,
            ));
        }
        if counts.decisions > 0 {
            row = row.child(self.nav_chip(
                "nav-decisions",
                counts.decisions,
                "decisions",
                theme().attention,
                JumpCategory::Decision,
                fs,
                cx,
            ));
        }
        if counts.outcomes > 0 {
            row = row.child(self.nav_chip(
                "nav-outcomes",
                counts.outcomes,
                "outcomes",
                theme().success,
                JumpCategory::Outcome,
                fs,
                cx,
            ));
        }
        if counts.errors > 0 {
            row = row.child(self.nav_chip(
                "nav-errors",
                counts.errors,
                "errors",
                theme().danger,
                JumpCategory::Error,
                fs,
                cx,
            ));
        }
        if counts.artifacts > 0 {
            row = row.child(self.nav_chip(
                "nav-files",
                counts.artifacts,
                "files",
                theme().text_secondary,
                JumpCategory::Artifact,
                fs,
                cx,
            ));
        }
        row
    }

    /// A single clickable navigation chip (count + label) that jumps to the
    /// next target of its category on click.
    #[allow(clippy::too_many_arguments)]
    fn nav_chip(
        &self,
        id: &'static str,
        n: usize,
        label: &'static str,
        color: Hsla,
        cat: JumpCategory,
        font_size: f32,
        cx: &mut Context<Self>,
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
                    this.jump_next_category(cat, cx);
                }),
            )
    }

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
    // `speaker` is set on the first prose block of a turn and nowhere else
    // (DEV-574). A label on EVERY block stuttered down the left edge and stole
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
                streaming,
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
                        .child(name)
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

// ── Thinking block (collapsed by default, subtle) ─────────────────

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
                .child("thinking"),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| {
                this.document.toggle_collapsed(block_id);
                cx.notify();
            }),
        );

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
                .mt(px(4.0))
                .text_color(with_alpha(theme().text_faint, 0.7))
                .text_size(px(font_size - 1.0))
                .child(content.to_string()),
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
    // The reader's override of this result's clamp, if they set one (DEV-576).
    output_open: Option<bool>,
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
                    .text_color(theme().accent)
                    .text_size(px(font_size - 1.0))
                    .font_weight(FontWeight::BOLD)
                    .child(tool_name.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme().text_secondary)
                    .text_size(px(font_size - 1.0))
                    .child(input_summary.to_string()),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.document.toggle_collapsed(block_id);
                    cx.notify();
                }),
            ),
    );

    if !collapsed {
        card = card.child(render_tool_expanded_input(tool_name, input_full, font_size));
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
        let show = r.is_error || (!collapsed && !r.content.trim().is_empty());
        if show {
            card = card.child(render_tool_result_output(
                block_id,
                &r.content,
                r.is_error,
                output_open,
                font_size,
                cx,
            ));
        }
    }

    card
}

// ── Tool expanded input (smart per-tool formatting) ──────────────

fn render_tool_expanded_input(tool_name: &str, input: &serde_json::Value, font_size: f32) -> Div {
    let code_size = font_size - 2.0;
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
                        .child(desc.to_string()),
                );
            }
            let mut code = div()
                .w_full()
                .min_w_0()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(with_alpha(theme().bg_hover, 0.4))
                .text_color(theme().success)
                .text_size(px(code_size))
                .font_family(crate::theme::FONT_MONO);
            for line in command.lines() {
                code = code.child(div().w_full().min_w_0().child(line.to_string()));
            }
            block.child(code)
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
                .child(detail)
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
                .child(format!("{path} ({line_count} lines)"))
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
                .child(detail)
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
                    .child(desc.to_string()),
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
                        .child(preview),
                );
            }
            block
        }
        _ => {
            let pretty =
                serde_json::to_string_pretty(input).unwrap_or_else(|_| format!("{input:?}"));
            let mut json_block = div()
                .w_full()
                .min_w_0()
                .mt(px(6.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(with_alpha(theme().bg_hover, 0.4))
                .text_color(theme().text_body)
                .text_size(px(code_size))
                .font_family(crate::theme::FONT_MONO);
            for line in pretty.lines().take(40) {
                json_block = json_block.child(div().w_full().min_w_0().child(line.to_string()));
            }
            let total_lines = pretty.lines().count();
            if total_lines > 40 {
                json_block = json_block.child(
                    div()
                        .mt(px(4.0))
                        .text_color(with_alpha(theme().text_faint, 0.7))
                        .child(format!("…{} more lines", total_lines - 40)),
                );
            }
            json_block
        }
    }
}

// ── Tool result output (shown when expanded) ─────────────────────

/// Lines of tool output shown before the block clamps (DEV-576).
///
/// The old value here was 80, and it did not clamp — it truncated, printing
/// "…N more lines" with no way to reach them. A `cargo test` run lost its tail
/// outright. 14 is about a third of a screen: enough to see what a command did,
/// short enough that a noisy turn stays readable, and now reversible.
const CLAMP_LINES: usize = 14;

/// Whether output of `line_count` lines should clamp, given whether the reader
/// has overridden the default and whether the call failed.
///
/// A failure opens by default — the whole reason to look at a tool result is
/// usually that it went wrong — but the reader can still close it, which is why
/// this takes an override rather than a plain "expanded" flag.
fn output_is_clamped(line_count: usize, is_error: bool, override_open: Option<bool>) -> bool {
    if line_count <= CLAMP_LINES {
        return false;
    }
    !override_open.unwrap_or(is_error)
}

fn render_tool_result_output(
    block_id: super::document::BlockId,
    content: &str,
    is_error: bool,
    override_open: Option<bool>,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Div {
    let code_size = font_size - 2.0;
    let cleaned = strip_ansi(content);
    let lines: Vec<&str> = cleaned.lines().collect();
    let clamped = output_is_clamped(lines.len(), is_error, override_open);
    let visible: &[&str] = if clamped {
        &lines[..CLAMP_LINES]
    } else {
        &lines
    };
    let hidden = lines.len() - visible.len();

    let surface = with_alpha(theme().bg_hover, 0.3);
    let mut body = div()
        .w_full()
        .min_w_0()
        .px(px(8.0))
        .py(px(6.0))
        .text_color(if is_error {
            theme().danger
        } else {
            theme().text_secondary
        })
        .text_size(px(code_size))
        .font_family(crate::theme::FONT_MONO);
    for line in visible {
        body = body.child(div().w_full().min_w_0().child(line.to_string()));
    }

    let mut block = div()
        .w_full()
        .min_w_0()
        .mt(px(8.0))
        .rounded(px(6.0))
        .overflow_hidden()
        .bg(surface)
        // `relative` so the fade can sit over the last lines. The clamp shows
        // fewer lines rather than scrolling: a scroll region nested inside the
        // scrolling feed costs the reader their place in the outer scroll.
        .relative()
        .child(body);

    if clamped {
        block = block.child(
            div()
                .absolute()
                .bottom(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .h(px(code_size * 2.5))
                // Purely decorative. A plain div registers no mouse handlers,
                // so it does not intercept the click on the control below it.
                .bg(linear_gradient(
                    180.0,
                    linear_color_stop(with_alpha(surface, 0.0), 0.0),
                    linear_color_stop(surface, 1.0),
                )),
        );
    }

    if lines.len() > CLAMP_LINES {
        let label = if clamped {
            format!("Show {hidden} more lines")
        } else {
            "Show less".to_string()
        };
        let now_open = !clamped;
        block = block.child(
            div()
                .id(ElementId::Name(format!("output-toggle-{block_id}").into()))
                .w_full()
                .px(px(8.0))
                .py(px(3.0))
                .cursor(gpui::CursorStyle::PointingHand)
                .text_color(theme().accent)
                .text_size(px(code_size))
                .child(label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _event, _window, cx| {
                        this.output_open.insert(block_id, !now_open);
                        cx.notify();
                    }),
                ),
        );
    }

    block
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
    let short = short_path(file_path);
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
                    .child("Edit"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme().text_body)
                    .text_size(px(code_size))
                    .font_family(crate::theme::FONT_MONO)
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
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.document.toggle_collapsed(block_id);
                    cx.notify();
                }),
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
                .child(text.to_string()),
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

    let styled = StyledText::new(SharedString::from(full_text)).with_runs(merged);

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

// ── User prompt (echoed when user submits) ────────────────────────

fn render_user_prompt(content: &str, font_size: f32) -> Div {
    div()
        .w_full()
        .min_w_0()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .bg(with_alpha(theme().accent, 0.12))
        .border_l_2()
        .border_color(with_alpha(theme().accent, 0.75))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_color(theme().accent)
                        .text_size(px(font_size))
                        .font_weight(FontWeight::BOLD)
                        .child("You"),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .max_w(terminal_prose_width(font_size))
                        .text_color(theme().text_primary)
                        .text_size(px(font_size))
                        .child(content.to_string()),
                ),
        )
}

// ── Notice (DEV-321) ──────────────────────────────────────────────

/// A single quiet line for a session event that carries signal but isn't
/// conversation — a PR opened, an artifact published, a file edited outside
/// Claude. Deliberately lighter than a tool call: these punctuate the
/// narrative, they don't compete with it.
fn render_notice(kind: NoticeKind, content: &str, link: Option<&str>, font_size: f32) -> Div {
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
        .child(div().min_w_0().child(content.to_string()));

    if let Some(link) = link {
        row = row.child(
            div()
                .min_w_0()
                .text_color(with_alpha(color, 0.7))
                .child(link.to_string()),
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
                .child(text.to_string()),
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
                this.document.record_permission_decision(action);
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
fn strip_ansi(input: &str) -> String {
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
    use super::{is_content_block, RichDocument};
    use crate::rich::reader::UnreadTracker;
    use crate::stream::RichEvent;

    fn text(s: &str) -> RichEvent {
        RichEvent::TextBlock {
            text: s.into(),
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
mod clamp_tests {
    // Imported by name rather than with a glob: this module's `use gpui::*`
    // brings in gpui's own `test` attribute macro, which shadows the built-in
    // one and sends `#[test]` into infinite expansion.
    use super::{output_is_clamped, CLAMP_LINES};

    #[test]
    fn short_output_never_clamps() {
        for lines in 0..=CLAMP_LINES {
            assert!(
                !output_is_clamped(lines, false, None),
                "{lines} lines fit and must gain no fade or control"
            );
        }
    }

    #[test]
    fn long_output_clamps_by_default() {
        assert!(output_is_clamped(CLAMP_LINES + 1, false, None));
        assert!(output_is_clamped(5_000, false, None));
    }

    #[test]
    fn a_failed_call_opens_by_default() {
        // The usual reason to read a tool result at all is that it went wrong.
        assert!(!output_is_clamped(5_000, true, None));
    }

    #[test]
    fn a_failed_call_can_still_be_collapsed() {
        // Which is why this takes an override rather than a plain flag: the
        // default is not uniform, and both directions must be reversible.
        assert!(output_is_clamped(5_000, true, Some(false)));
    }

    #[test]
    fn the_reader_can_open_a_long_successful_result() {
        assert!(!output_is_clamped(5_000, false, Some(true)));
    }

    #[test]
    fn an_override_cannot_clamp_output_that_already_fits() {
        // Nothing is hidden, so there is nothing to reveal — a control here
        // would promise something it cannot deliver.
        assert!(!output_is_clamped(3, false, Some(false)));
        assert!(!output_is_clamped(3, true, Some(false)));
    }
}
