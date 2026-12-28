//! Document model — the stateful tree that RichEvents mutate and the renderer reads.
//!
//! Inspired by observability-trace models: each block is a "span" with an optional
//! parent (for subagent nesting). The tree is append-heavy with rare in-place updates
//! (status changes on existing nodes).

use super::shell_writes;
use super::worked::Worked;
use crate::rich::narrative::{without_classification, Annotation, NarrativeProjector};
use crate::rich::permissions::{DecisionLog, PermissionAction, PermissionRequest};
use crate::rich::tool_rail::{classify_tool, default_collapsed, RoutineRailSummary};
use crate::stream::{NoticeKind, Prompt, RichEvent, Said, Sender, ToolOutput};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Unique identifier for a block in the document.
pub type BlockId = usize;

/// A single block in the activity feed.
#[derive(Debug, Clone)]
pub struct Block {
    pub id: BlockId,
    pub kind: BlockKind,
    /// If this block belongs to a subagent, the tool_use_id of the Agent call.
    pub parent_agent_id: Option<String>,
    /// Visual state — collapsed, expanded, etc.
    pub collapsed: bool,
    /// Cached layout height in pixels (set during render, used for virtual scroll).
    pub cached_height: Option<f32>,
}

/// The content variants — each gets a distinct visual treatment.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum BlockKind {
    /// Streaming or complete text from the assistant.
    Text {
        content: String,
        /// True if content is still being appended (streaming).
        streaming: bool,
    },

    /// Thinking/reasoning block — lightest visual weight.
    Thinking { content: String },

    /// A tool call with structured input.
    ToolCall {
        tool_use_id: String,
        tool_name: String,
        input_summary: String,
        /// Full input JSON for expansion.
        input_full: serde_json::Value,
        /// Result once available.
        result: Option<ToolCallResult>,
    },

    /// Specialised: Edit tool call rendered as a diff.
    Diff {
        tool_use_id: String,
        file_path: String,
        old_string: String,
        new_string: String,
        /// Result once available.
        result: Option<ToolCallResult>,
    },

    /// Session completed.
    SessionEnd {
        duration_ms: u64,
        cost_usd: f64,
        num_turns: u32,
        is_error: bool,
        result_text: Option<String>,
    },

    /// Something Claude was asked, and by whom.
    UserPrompt { prompt: Prompt },

    /// A compact one-line session annotation — PR opened, artifact published,
    /// file edited outside Claude, plan accepted, hook error (DEV-321).
    Notice {
        kind: NoticeKind,
        content: String,
        link: Option<String>,
    },

    /// Transient "thinking" indicator shown while the CLI is processing
    /// but hasn't produced any output blocks yet. Removed when the first
    /// real block arrives or when the session ends.
    AwaitingResponse,

    /// Permission prompt — Claude is blocked waiting for user approval.
    /// Injected by the parent when the hook system detects AwaitingInput,
    /// removed when the session transitions out of that state.
    PermissionRequest {
        tool_name: Option<String>,
        summary: Option<String>,
        /// Raw tool input, when known — drives the risk/purpose card (DEV-34).
        input: Option<serde_json::Value>,
    },
}

#[derive(Debug, Clone)]
pub struct ToolCallResult {
    pub output: ToolOutput,
    pub is_error: bool,
}

/// Whether a tool only looks. Anything not known to is taken to change
/// something, so a turn is never left out by mistake.
fn only_looks(tool_name: &str, input: &serde_json::Value) -> bool {
    match tool_name {
        "Read" | "Grep" | "Glob" | "LS" | "NotebookRead" | "WebFetch" | "WebSearch"
        | "ToolSearch" => true,
        // Reading and answering on the Floor itself. One command only: more
        // could follow a separator.
        "Bash" => input
            .get("command")
            .and_then(|v| v.as_str())
            .is_some_and(|c| {
                c.trim_start().starts_with("floor ")
                    && !c.contains(['\n', ';', '&', '|', '>', '`', '$'])
            }),
        name => name.starts_with("mcp__") && name.contains("__floor_"),
    }
}

/// The questions in `text`, one entry each, without case, punctuation or
/// Markdown, so the same question asked again is the same entry.
fn questions(text: &str) -> impl Iterator<Item = String> + '_ {
    let mut rest = text;
    let sentences = std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let ends = |(at, c): (usize, char)| {
            let after = at + c.len_utf8();
            let breaks = rest[after..].chars().next().is_none_or(char::is_whitespace);
            (c == '\n' || (matches!(c, '.' | '!' | '?' | ':') && breaks)).then_some(after)
        };
        let end = rest.char_indices().find_map(ends).unwrap_or(rest.len());
        let (sentence, after) = rest.split_at(end);
        rest = after;
        Some(sentence)
    });
    let asks = |s: &&str| {
        let end = s.trim_end().trim_end_matches(['*', '_', ')', '"', '”']);
        end.ends_with('?')
    };
    sentences.filter(asks).map(|sentence| {
        let words = sentence.split(|c: char| !c.is_alphanumeric());
        let words: Vec<_> = words.filter(|w| !w.is_empty()).collect();
        words.join(" ").to_lowercase()
    })
}

/// Whether an event is worth keeping a Floor turn for: it changed something,
/// failed, or is of a kind not known to be idle. Questions are the document's
/// to judge: it knows which were asked before.
fn is_consequential(event: &RichEvent) -> bool {
    match event {
        RichEvent::TextBlock { .. }
        | RichEvent::TextDelta { .. }
        | RichEvent::ThinkingBlock { .. }
        | RichEvent::Init { .. }
        | RichEvent::HookStatus { .. }
        | RichEvent::AgentStatus { .. } => false,
        RichEvent::ToolUse {
            tool_name, input, ..
        } => !only_looks(tool_name, input),
        RichEvent::ToolResult { is_error, .. } | RichEvent::SessionResult { is_error, .. } => {
            *is_error
        }
        RichEvent::EditDiff { .. } | RichEvent::Notice { .. } | RichEvent::Fallback { .. } => true,
    }
}

/// What came of a notice from the Floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Came {
    /// Read, and nothing to do. Its turn is left out of the conversation.
    Nothing,
    /// The session did, asked or failed at something.
    Something,
    /// It arrived in the middle of other work, so nobody can tell.
    DuringWork,
}

/// A notice from the Floor, and what the session said to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FloorNotice {
    /// The block that shows the notice.
    pub id: BlockId,
    pub came: Came,
    pub notice: String,
    /// Empty for one that arrived during other work.
    pub reply: String,
}

/// The document model — an append-only list of blocks with index lookups.
pub struct RichDocument {
    /// Turns that began with a notice from the Floor, oldest first (DEV-1911).
    floor_turns: BTreeMap<usize, Came>,
    /// What Claude has asked since the last prompt that could answer it.
    /// Replies to the Floor often repeat what is still open (DEV-1984).
    asked: HashSet<String>,
    /// Whether a text is a reply or a note, for each that says.
    said: HashMap<BlockId, Said>,
    /// The files each shell command wrote.
    written: HashMap<BlockId, BTreeSet<String>>,
    /// Finished work, by its first block (DEV-2048).
    worked: BTreeMap<BlockId, Worked>,
    /// Lines for messages you sent that still wait to be delivered.
    waiting: Vec<BlockId>,
    /// The same once delivered: the message itself is there now (DEV-2044).
    delivered: HashSet<BlockId>,
    blocks: Vec<Block>,
    /// Map from tool_use_id → block index, for attaching results to calls.
    tool_use_index: HashMap<String, BlockId>,
    /// Current text block being streamed into (if any).
    current_text_block: Option<BlockId>,
    /// Index of the active AwaitingResponse placeholder block (if any).
    awaiting_block: Option<BlockId>,
    /// Index of the active PermissionRequest block (if any).
    permission_block: Option<BlockId>,
    /// The text Claude is writing, always the last block (DEV-1931).
    live_block: Option<BlockId>,
    next_id: BlockId,
    /// When what is being added was written, if the transcript says.
    clock: Option<u64>,
    /// When each block was written, in seconds since 1970 (DEV-1919).
    times: HashMap<BlockId, u64>,
    /// Streaming narrative projector (DEV-29) — recognises Locus phases,
    /// conversational turns, and narrative roles as events arrive.
    projector: NarrativeProjector,
    /// Per-block narrative annotation, keyed by stable BlockId.
    annotations: HashMap<BlockId, Annotation>,
    /// Retained history of resolved permission decisions (DEV-34).
    decisions: DecisionLog,
    /// Per-tool rail visibility overrides (DEV-81), keyed by tool name.
    /// `true` = force collapsed, `false` = force expanded.
    tool_visibility: HashMap<String, bool>,
}

impl RichDocument {
    pub fn new() -> Self {
        Self {
            floor_turns: BTreeMap::new(),
            asked: HashSet::new(),
            said: HashMap::new(),
            written: HashMap::new(),
            worked: BTreeMap::new(),
            waiting: Vec::new(),
            delivered: HashSet::new(),
            blocks: Vec::new(),
            tool_use_index: HashMap::new(),
            current_text_block: None,
            awaiting_block: None,
            permission_block: None,
            live_block: None,
            next_id: 0,
            clock: None,
            times: HashMap::new(),
            projector: NarrativeProjector::new(),
            annotations: HashMap::new(),
            decisions: DecisionLog::new(),
            tool_visibility: HashMap::new(),
        }
    }

    /// Set the per-tool rail visibility overrides (DEV-81). Applied to tool
    /// calls created after this point.
    pub fn set_tool_visibility(&mut self, overrides: HashMap<String, bool>) {
        self.tool_visibility = overrides;
    }

    /// Narrative annotation for a block, if one was recorded.
    /// The routine-tool run containing `ix`, as `(start, len)` (DEV-575).
    ///
    /// `None` when this block is not part of a run worth aggregating. Most
    /// tool calls in a session are routine reads and shell probes —
    /// individually low-signal, collectively loud enough to bury the prose
    /// that carries the turn's meaning. A run of them collapses to one line.
    ///
    /// Same grouping shape as [`RichDocument::run_len_at`] over a different
    /// predicate, deliberately: one mechanism for "these adjacent blocks draw
    /// as one thing", not two.
    ///
    /// A run of one is not a run. Aggregating a single call into "1 read"
    /// costs a click and saves nothing.
    pub fn rail_run_at(&self, ix: usize) -> Option<(usize, usize)> {
        if !self.rails_at(ix) {
            return None;
        }
        let mut start = ix;
        while start > 0 && self.rails_with(start - 1, start) {
            start -= 1;
        }
        let mut end = ix + 1;
        while end < self.blocks.len() && self.rails_with(end - 1, end) {
            end += 1;
        }
        (end - start > 1).then_some((start, end - start))
    }

    /// Whether the block at `ix` can join a rail: a routine tool call that has
    /// not errored.
    ///
    /// An error leaves the rail the moment its result lands. Grouping is
    /// recomputed from current state on every render, so that happens on its
    /// own — a failure is never hidden behind a summary line.
    fn rails_at(&self, ix: usize) -> bool {
        let Some(block) = self.blocks.get(ix) else {
            return false;
        };
        let BlockKind::ToolCall {
            tool_name, result, ..
        } = &block.kind
        else {
            return false;
        };
        // A picture leaves it too: a thumbnail is worth more than a count.
        if result
            .as_ref()
            .is_some_and(|r| r.is_error || !r.output.pictures.is_empty())
        {
            return false;
        }
        classify_tool(tool_name).is_routine()
    }

    /// Whether two adjacent blocks belong to the same rail run: both railable,
    /// same turn, same owning agent.
    fn rails_with(&self, a: usize, b: usize) -> bool {
        if !self.rails_at(a) || !self.rails_at(b) {
            return false;
        }
        let (Some(ba), Some(bb)) = (self.blocks.get(a), self.blocks.get(b)) else {
            return false;
        };
        if ba.parent_agent_id != bb.parent_agent_id {
            return false;
        }
        self.annotation(ba.id).map(|a| a.turn) == self.annotation(bb.id).map(|a| a.turn)
    }

    /// One-line summary of the rail run at `start`, e.g.
    /// "6 reads, 2 shell · parser.rs, ledger.rs, …", with the number of calls
    /// it stands for.
    ///
    /// The count comes from the summary rather than the run length so the
    /// number the reader sees is the number of calls actually folded in.
    pub fn rail_summary(&self, start: usize, len: usize) -> (String, u32) {
        let mut summary = RoutineRailSummary::new();
        for block in self.blocks.iter().skip(start).take(len) {
            if let BlockKind::ToolCall {
                tool_name,
                input_summary,
                ..
            } = &block.kind
            {
                let target = (!input_summary.trim().is_empty()).then_some(input_summary.as_str());
                summary.record(tool_name, target);
                summary.wrote(self.written_by(block.id));
            }
        }
        (summary.headline(3), summary.total())
    }

    /// How many blocks starting at `ix` render as a single unit (DEV-574).
    ///
    /// `1` for anything that renders on its own. `0` means this block was
    /// already absorbed by a run that started earlier, so the renderer should
    /// emit nothing for it. Greater than 1 is a run of settled text blocks
    /// that belong to one turn and render as one markdown document.
    ///
    /// Merging is a *view* concern, which is why this reports a grouping
    /// rather than rewriting the blocks. The ledger, the jump index and the
    /// search index all address the same blocks they always did, and a run
    /// that is still growing does not have to rewrite history as it streams.
    ///
    /// A run only ever covers **adjacent** text blocks. That is what makes it
    /// safe: merging across an intervening tool call would move prose that
    /// came after the call to before it.
    pub fn run_len_at(&self, ix: usize) -> usize {
        if !self.merges_at(ix) {
            return 1;
        }
        if ix > 0 && self.merges_with(ix - 1, ix) {
            return 0; // absorbed by the run that started earlier
        }
        let mut end = ix + 1;
        while end < self.blocks.len() && self.merges_with(end - 1, end) {
            end += 1;
        }
        end - ix
    }

    /// Whether the block at `ix` is the kind that can join a run: settled
    /// prose. A streaming block never merges — it changes on every token, and
    /// absorbing it would re-measure the whole run each time (DEV-574).
    fn merges_at(&self, ix: usize) -> bool {
        matches!(
            self.blocks.get(ix).map(|b| &b.kind),
            Some(BlockKind::Text {
                streaming: false,
                ..
            })
        )
    }

    /// Whether two adjacent blocks belong to the same run: both settled prose,
    /// same conversational turn, same owning agent.
    fn merges_with(&self, a: usize, b: usize) -> bool {
        if !self.merges_at(a) || !self.merges_at(b) {
            return false;
        }
        let (Some(ba), Some(bb)) = (self.blocks.get(a), self.blocks.get(b)) else {
            return false;
        };
        if ba.parent_agent_id != bb.parent_agent_id || self.is_note(ba.id) != self.is_note(bb.id) {
            return false;
        }
        self.annotation(ba.id).map(|a| a.turn) == self.annotation(bb.id).map(|a| a.turn)
    }

    /// The markdown source for the run starting at `ix`, joined so that a
    /// construct split across blocks — a heading in one and its paragraph in
    /// the next — parses as one document with one spacing context.
    ///
    /// A blank line is the separator because it is the one join that cannot
    /// fuse two block-level constructs into a single one.
    pub fn run_content(&self, ix: usize, len: usize) -> String {
        self.blocks
            .iter()
            .skip(ix)
            .take(len)
            .filter_map(|b| match &b.kind {
                BlockKind::Text { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// The files a shell command wrote.
    pub fn written_by(&self, id: BlockId) -> impl Iterator<Item = &str> {
        self.written
            .get(&id)
            .into_iter()
            .flatten()
            .map(String::as_str)
    }

    /// When a prompt was sent or a reply given, if the transcript says.
    pub fn when(&self, id: BlockId) -> Option<u64> {
        match &self.block(id)?.kind {
            BlockKind::UserPrompt { prompt } => prompt.at,
            _ if self.said(id) == Said::Reply => self.time_of(id),
            _ => None,
        }
    }

    /// Fold the work before a reply that just came.
    pub fn fold_work(&mut self, reply: BlockId) {
        let found = super::worked::before(self, reply);
        self.worked.extend(found);
    }

    /// The finished work `id` is part of, and its first block.
    pub fn worked_at(&self, id: BlockId) -> Option<(BlockId, &Worked)> {
        let (start, worked) = self.worked.range(..=id).next_back()?;
        (id < worked.end).then_some((*start, worked))
    }

    pub fn said(&self, id: BlockId) -> Said {
        self.said.get(&id).copied().unwrap_or_default()
    }

    /// Whether a text was said on the way to a tool call (DEV-2045).
    pub fn is_note(&self, id: BlockId) -> bool {
        self.said(id) == Said::Note
    }

    /// Something came of the turn `id` is in, if the Floor started it.
    pub fn keep_turn_of(&mut self, id: BlockId) {
        let turn = self.annotation(id).map(|a| a.turn);
        if let Some(came @ Came::Nothing) = turn.and_then(|t| self.floor_turns.get_mut(&t)) {
            *came = Came::Something;
        }
    }

    /// Whether a block shows a line Allele could not read.
    pub fn is_unread_event(&self, id: BlockId) -> bool {
        use crate::rich::narrative::NarrativeRole;
        self.annotation(id)
            .is_some_and(|a| a.role == NarrativeRole::Unsupported)
    }

    /// Whether the text at `ix` has its speaker's name above it.
    ///
    /// Each reply does, and no note (DEV-2045). Where nothing says which it
    /// is, the first text of the turn that isn't a note does: a name on each
    /// stuttered down the left edge (DEV-572, DEV-574).
    pub fn names_speaker(&self, ix: usize) -> bool {
        let Some(block) = self.blocks.get(ix) else {
            return false;
        };
        if !matches!(block.kind, BlockKind::Text { .. }) {
            return false;
        }
        if block.parent_agent_id.is_some() {
            // Subagents are attributed once per run by their own header.
            return false;
        }
        match self.said.get(&block.id) {
            Some(Said::Note) => return false,
            // Unless it goes on from the text above.
            Some(Said::Reply) => return ix == 0 || !self.merges_with(ix - 1, ix),
            _ => {}
        }
        let turn = self.annotation(block.id).map(|a| a.turn);
        // Turns only go up, so an earlier turn's block ends the search. Without
        // that, a turn's first prose looks through the whole conversation.
        !self.blocks[..ix]
            .iter()
            .rev()
            .map(|earlier| (earlier, self.annotation(earlier.id).map(|a| a.turn)))
            .take_while(|(_, t)| t.is_none() || *t >= turn)
            .any(|(earlier, t)| {
                t == turn
                    && earlier.parent_agent_id.is_none()
                    && matches!(earlier.kind, BlockKind::Text { .. })
                    && !self.is_note(earlier.id)
            })
    }

    /// Whether a block belongs to a Floor turn that came to nothing, or only
    /// said that a message waited which has come since.
    pub fn is_left_out(&self, id: BlockId) -> bool {
        let turn = self.annotation(id).map(|a| a.turn);
        self.delivered.contains(&id)
            || turn.is_some_and(|turn| self.floor_turns.get(&turn) == Some(&Came::Nothing))
    }

    /// How many Floor turns are left out.
    pub fn left_out_count(&self) -> usize {
        let came = self.floor_turns.values();
        came.filter(|came| **came == Came::Nothing).count()
    }

    /// What came of the Floor notice this block shows, if it shows one.
    pub fn came_of(&self, id: BlockId) -> Option<Came> {
        let turn = self.annotation(id)?.turn;
        self.floor_turns.get(&turn).copied()
    }

    /// When the lines that come next were written.
    pub fn set_clock(&mut self, at: Option<u64>) {
        self.clock = at;
    }

    pub fn time_of(&self, id: BlockId) -> Option<u64> {
        self.times.get(&id).copied()
    }

    /// Where the block that draws the one at `ix` is, with nothing folded: text
    /// shown as one piece is drawn by the first of its blocks.
    pub fn drawn_at(&self, ix: usize) -> usize {
        (0..=ix)
            .rev()
            .find(|ix| self.run_len_at(*ix) > 0)
            .unwrap_or(ix)
    }

    /// What came of each notice from the Floor, oldest first.
    pub fn floor_came(&self) -> Vec<Came> {
        self.floor_turns.values().copied().collect()
    }

    /// Every notice from the Floor with the reply to it, oldest first. It
    /// looks through the whole conversation.
    pub fn floor_notices(&self) -> Vec<FloorNotice> {
        let mut found: BTreeMap<usize, FloorNotice> = BTreeMap::new();
        for block in &self.blocks {
            let Some(turn) = self.annotation(block.id).map(|a| a.turn) else {
                continue;
            };
            let Some(came) = self.floor_turns.get(&turn) else {
                continue;
            };
            match &block.kind {
                BlockKind::UserPrompt { prompt } => {
                    let notice = FloorNotice {
                        id: block.id,
                        came: *came,
                        notice: prompt.text.clone(),
                        reply: String::new(),
                    };
                    found.insert(turn, notice);
                }
                BlockKind::Text { content, .. }
                    if block.parent_agent_id.is_none() && *came != Came::DuringWork =>
                {
                    if let Some(notice) = found.get_mut(&turn) {
                        if !notice.reply.is_empty() {
                            notice.reply.push_str("\n\n");
                        }
                        notice.reply.push_str(content.trim());
                    }
                }
                _ => {}
            }
        }
        found.into_values().collect()
    }

    pub fn annotation(&self, id: BlockId) -> Option<&Annotation> {
        self.annotations.get(&id)
    }

    /// Append a UserPrompt block (echoed when the user submits via ComposeBar).
    ///
    /// If an AwaitingResponse indicator exists it is moved to AFTER the new
    /// prompt so it always sits at the tail of the block list. This keeps
    /// `sync_list_state` splices position-accurate: when the awaiting block
    /// is later cleared it is always the last item, so the height accounting
    /// in GPUI's virtual list stays correct. Incorrect positions cause the
    /// viewport's total-height estimate to be wrong, which hides new content
    /// behind a scroll-track that's shorter than the actual content.
    pub fn push_user_prompt(&mut self, prompt: Prompt) -> BlockId {
        // Temporarily remove any awaiting indicator so it ends up AFTER
        // the new prompt (always the last block in the list).
        let had_awaiting = self.awaiting_block.is_some();
        if had_awaiting {
            self.clear_awaiting_indicator();
        }
        self.close_text_stream();
        let annotation = self.projector.on_user_prompt();
        // One that arrived mid-turn is followed by the work it interrupted, so
        // it stays, and so does that.
        if !matches!(prompt.sender, Sender::Floor | Sender::ClaudeCode) {
            self.asked.clear();
        }
        if prompt.sender == Sender::You {
            self.delivered.extend(self.waiting.drain(..));
        }
        if prompt.sender == Sender::Floor {
            let came = if prompt.mid_turn {
                Came::DuringWork
            } else {
                Came::Nothing
            };
            self.floor_turns.insert(annotation.turn, came);
        }
        // What others say is one line (DEV-2049). Not a picture, and not what
        // the session was started for.
        let collapsed =
            prompt.sender != Sender::You && prompt.pictures.is_empty() && self.next_id > 0;
        let id = self.push_block(Block {
            id: self.next_id,
            kind: BlockKind::UserPrompt { prompt },
            parent_agent_id: None,
            collapsed,
            cached_height: None,
        });
        self.annotations.insert(id, annotation);
        if had_awaiting {
            // Re-add at the end so awaiting is always the tail block.
            let awaiting_id = self.push_block(Block {
                id: self.next_id,
                kind: BlockKind::AwaitingResponse,
                parent_agent_id: None,
                collapsed: false,
                cached_height: None,
            });
            self.awaiting_block = Some(awaiting_id);
        }
        id
    }

    /// Show the "thinking" indicator while waiting for the CLI to produce output.
    /// No-op if one is already shown.
    pub fn push_awaiting_indicator(&mut self) {
        if self.awaiting_block.is_some() {
            return;
        }
        let id = self.push_block(Block {
            id: self.next_id,
            kind: BlockKind::AwaitingResponse,
            parent_agent_id: None,
            collapsed: false,
            cached_height: None,
        });
        self.awaiting_block = Some(id);
    }

    /// Show `text` as the reply being written. The transcript's own block
    /// takes its place later, so it is in no index and changes no turn.
    pub fn push_live(&mut self, text: String) {
        self.clear_live();
        let text = without_classification(&text).to_string();
        if text.is_empty() {
            return;
        }
        let id = self.push_block(Block {
            id: self.next_id,
            kind: BlockKind::Text {
                content: text,
                streaming: true,
            },
            parent_agent_id: None,
            collapsed: false,
            cached_height: None,
        });
        self.annotations.insert(id, self.projector.now());
        self.live_block = Some(id);
    }

    pub fn clear_live(&mut self) {
        if let Some(id) = self.live_block.take() {
            self.annotations.remove(&id);
            if let Some(at) = self.index_of(id) {
                self.blocks.remove(at);
            }
        }
    }

    pub fn live_block(&self) -> Option<BlockId> {
        self.live_block
    }

    /// Remove the "thinking" indicator (call when first real output arrives).
    pub fn clear_awaiting_indicator(&mut self) {
        if let Some(id) = self.awaiting_block.take() {
            if let Some(pos) = self.index_of(id) {
                self.blocks.remove(pos);
            }
        }
    }

    /// Show a permission request block (Claude is blocked on a prompt).
    /// Replaces any existing permission block. Always positioned at the
    /// tail of the block list so it's immediately visible.
    pub fn push_permission_request(
        &mut self,
        tool_name: Option<String>,
        summary: Option<String>,
        input: Option<serde_json::Value>,
    ) -> BlockId {
        self.clear_permission_request();
        let id = self.push_block(Block {
            id: self.next_id,
            kind: BlockKind::PermissionRequest {
                tool_name,
                summary,
                input,
            },
            parent_agent_id: None,
            collapsed: false,
            cached_height: None,
        });
        self.permission_block = Some(id);
        id
    }

    /// Record the user's decision on the active permission prompt into the
    /// durable decision log (DEV-34). No-op if there is no active prompt or it
    /// carries no tool name.
    pub fn record_permission_decision(&mut self, action: PermissionAction) {
        let built = self.permission_block.and_then(|id| {
            let block = self.block(id)?;
            if let BlockKind::PermissionRequest {
                tool_name: Some(name),
                input,
                ..
            } = &block.kind
            {
                let value = input.clone().unwrap_or(serde_json::Value::Null);
                Some((PermissionRequest::from_tool(name, &value), id))
            } else {
                None
            }
        });
        if let Some((request, id)) = built {
            self.decisions.record(request, action, id);
        }
    }

    /// The retained permission decision log. Consumed by the audit UI
    /// (follow-up); retained here so the history survives prompt dismissal.
    #[allow(dead_code)]
    pub fn decision_log(&self) -> &DecisionLog {
        &self.decisions
    }

    /// Remove the permission request block (session left AwaitingInput).
    pub fn clear_permission_request(&mut self) {
        if let Some(id) = self.permission_block.take() {
            if let Some(pos) = self.index_of(id) {
                self.blocks.remove(pos);
            }
        }
    }

    /// Take the permission request out, for another document to show.
    pub fn take_permission_request(&mut self) -> Option<BlockKind> {
        let id = self.permission_block.take()?;
        let at = self.index_of(id)?;
        Some(self.blocks.remove(at).kind)
    }

    pub fn has_permission_block(&self) -> bool {
        self.permission_block.is_some()
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Look up a block by its stable id.
    ///
    /// `BlockId` is a monotonic counter assigned at creation; it is NOT a
    /// vec index. Any `remove()` on `self.blocks` (e.g. clearing the
    /// awaiting-indicator) shifts indices but leaves ids untouched, so
    /// `blocks.get(id)` returns the wrong block. Always route id-based
    /// lookups through these helpers.
    ///
    /// Ids only grow and blocks are only appended or removed, so the list is
    /// always in id order.
    pub fn index_of(&self, id: BlockId) -> Option<usize> {
        self.blocks.binary_search_by_key(&id, |b| b.id).ok()
    }

    /// Where the block with this id is, or else the first one after it.
    pub fn first_from(&self, id: BlockId) -> usize {
        self.blocks.partition_point(|b| b.id < id)
    }

    pub fn block(&self, id: BlockId) -> Option<&Block> {
        self.blocks.get(self.index_of(id)?)
    }

    pub fn next_id(&self) -> BlockId {
        self.next_id
    }

    fn block_mut_by_id(&mut self, id: BlockId) -> Option<&mut Block> {
        let idx = self.index_of(id)?;
        self.blocks.get_mut(idx)
    }

    /// The last status frame a producer sent, if any.
    pub fn agent_status(&self) -> Option<&crate::rich::locus_status::StatusFrame> {
        self.projector.status()
    }

    /// Apply a RichEvent to the document, mutating in place.
    /// Returns the index of any newly created block (for scroll-to-bottom).
    pub fn apply_event(&mut self, mut event: RichEvent) -> Option<BlockId> {
        if let RichEvent::TextBlock { text, .. } = &mut event {
            let said = without_classification(text);
            if said.is_empty() {
                self.clear_awaiting_indicator();
                self.skip_block();
                return None;
            }
            if said.len() < text.len() {
                *text = said.to_string();
            }
        }
        // Advance the narrative projection (phase/turn/role) for this event
        // before it is consumed by the match below (DEV-29).
        let refused = self.projector.degraded_badge();
        let annotation = self.projector.on_event(&event);
        let new_question = match &event {
            RichEvent::TextBlock { text, .. } => {
                let mut new = false;
                for question in questions(text) {
                    new |= self.asked.insert(question);
                }
                new
            }
            // Pieces of a text, so a question can't be told from its words.
            RichEvent::TextDelta { text, .. } => text.contains('?'),
            _ => false,
        };
        if let Some(came @ Came::Nothing) = self.floor_turns.get_mut(&annotation.turn) {
            if new_question || is_consequential(&event) {
                *came = Came::Something;
            }
        }

        // Any incoming content event means the CLI is producing output —
        // clear the "thinking" indicator.
        match &event {
            RichEvent::TextDelta { .. }
            | RichEvent::TextBlock { .. }
            | RichEvent::ThinkingBlock { .. }
            | RichEvent::ToolUse { .. }
            | RichEvent::ToolResult { .. }
            | RichEvent::EditDiff { .. }
            | RichEvent::SessionResult { .. } => {
                self.clear_awaiting_indicator();
            }
            _ => {}
        }

        let created = match event {
            RichEvent::TextDelta {
                text,
                parent_agent_id,
            } => {
                // Append to current streaming text block, or create one
                if let Some(block_id) = self.current_text_block {
                    if let Some(block) = self.block_mut_by_id(block_id) {
                        if let BlockKind::Text { content, .. } = &mut block.kind {
                            content.push_str(&text);
                            block.cached_height = None; // invalidate
                            return None; // no new block
                        }
                    }
                }
                // Create new streaming text block
                let id = self.push_block(Block {
                    id: self.next_id,
                    kind: BlockKind::Text {
                        content: text,
                        streaming: true,
                    },
                    parent_agent_id,
                    collapsed: false,
                    cached_height: None,
                });
                self.current_text_block = Some(id);
                Some(id)
            }

            RichEvent::TextBlock {
                text,
                said,
                parent_agent_id,
            } => {
                // Complete text block — close any streaming block first
                self.close_text_stream();
                let id = self.push_block(Block {
                    id: self.next_id,
                    kind: BlockKind::Text {
                        content: text,
                        streaming: false,
                    },
                    parent_agent_id,
                    collapsed: false,
                    cached_height: None,
                });
                if said != Said::Unknown {
                    self.said.insert(id, said);
                }
                Some(id)
            }

            RichEvent::ThinkingBlock {
                thinking,
                parent_agent_id,
            } => {
                self.close_text_stream();
                let id = self.push_block(Block {
                    id: self.next_id,
                    kind: BlockKind::Thinking { content: thinking },
                    parent_agent_id,
                    // Open: it says where the work is going (DEV-1936).
                    collapsed: false,
                    cached_height: None,
                });
                Some(id)
            }

            RichEvent::ToolUse {
                tool_use_id,
                tool_name,
                input,
                parent_agent_id,
            } => {
                self.close_text_stream();
                let summary = summarise_tool_input(&tool_name, &input);
                // Routine reads/searches/shell collapse into the rail; mutations
                // and notable calls stay expanded (DEV-35). Classify before the
                // name is moved into the block.
                // DEV-81: a per-tool visibility override wins over the
                // routine/mutation default (errored results still auto-expand
                // later, in the ToolResult arm).
                let collapsed = self
                    .tool_visibility
                    .get(&tool_name)
                    .copied()
                    .unwrap_or_else(|| default_collapsed(classify_tool(&tool_name), false));
                let id = self.push_block(Block {
                    id: self.next_id,
                    kind: BlockKind::ToolCall {
                        tool_use_id: tool_use_id.clone(),
                        tool_name,
                        input_summary: summary,
                        input_full: input,
                        result: None,
                    },
                    parent_agent_id,
                    collapsed,
                    cached_height: None,
                });
                if let Some(BlockKind::ToolCall {
                    tool_name,
                    input_full,
                    ..
                }) = self.blocks.last().map(|b| &b.kind)
                {
                    let command = input_full.get("command").and_then(|c| c.as_str());
                    let command = command.filter(|_| matches!(tool_name.as_str(), "Bash" | "bash"));
                    let files = command.map(shell_writes::files).unwrap_or_default();
                    if !files.is_empty() {
                        self.written.insert(id, files);
                    }
                }
                self.tool_use_index.insert(tool_use_id, id);
                Some(id)
            }

            RichEvent::EditDiff {
                tool_use_id,
                file_path,
                old_string,
                new_string,
                parent_agent_id,
            } => {
                self.close_text_stream();
                let id = self.push_block(Block {
                    id: self.next_id,
                    kind: BlockKind::Diff {
                        tool_use_id: tool_use_id.clone(),
                        file_path,
                        old_string,
                        new_string,
                        result: None,
                    },
                    parent_agent_id,
                    // Collapsed by default — header shows path + line deltas;
                    // click expands to the old/new body. A noisy edit turn
                    // should look like a short list of file names, not a
                    // wall of coloured lines.
                    collapsed: true,
                    cached_height: None,
                });
                self.tool_use_index.insert(tool_use_id, id);
                Some(id)
            }

            RichEvent::ToolResult {
                tool_use_id,
                output,
                is_error,
                ..
            } => {
                // Attach result to existing tool call block
                if let Some(&block_id) = self.tool_use_index.get(&tool_use_id) {
                    if let Some(block) = self.block_mut_by_id(block_id) {
                        let result = ToolCallResult { output, is_error };
                        match &mut block.kind {
                            BlockKind::ToolCall { result: r, .. } => *r = Some(result),
                            BlockKind::Diff { result: r, .. } => *r = Some(result),
                            _ => {}
                        }
                        // Auto-expand failures so an error is never hidden in
                        // the collapsed routine rail (DEV-35).
                        if is_error {
                            block.collapsed = false;
                        }
                        block.cached_height = None; // invalidate
                    }
                }
                None
            }

            RichEvent::SessionResult {
                duration_ms,
                cost_usd,
                num_turns,
                is_error,
                result_text,
            } => {
                self.close_text_stream();
                let id = self.push_block(Block {
                    id: self.next_id,
                    kind: BlockKind::SessionEnd {
                        duration_ms,
                        cost_usd,
                        num_turns,
                        is_error,
                        result_text,
                    },
                    parent_agent_id: None,
                    collapsed: false,
                    cached_height: None,
                });
                Some(id)
            }

            RichEvent::Notice {
                kind,
                text,
                link,
                parent_agent_id,
            } => {
                self.close_text_stream();
                let id = self.push_block(Block {
                    id: self.next_id,
                    kind: BlockKind::Notice {
                        kind,
                        content: text,
                        link,
                    },
                    parent_agent_id,
                    collapsed: false,
                    cached_height: None,
                });
                if kind == NoticeKind::Queued {
                    self.waiting.push(id);
                }
                Some(id)
            }

            RichEvent::Fallback {
                raw,
                reason,
                parent_agent_id,
            } => {
                // An event we couldn't normalise. Render it collapsed so it
                // stays inspectable without cluttering the narrative — the
                // full raw payload is one click away.
                //
                // The Claude JSONL path no longer produces these for unknown
                // top-level types (DEV-321); they now come only from genuinely
                // corrupt lines and from other agent adapters, so the volume is
                // low enough for a raw dump to be the right call.
                self.close_text_stream();
                let id = self.push_block(Block {
                    id: self.next_id,
                    kind: BlockKind::Text {
                        content: format!("⚠ unsupported event ({reason})\n{raw}"),
                        streaming: false,
                    },
                    parent_agent_id,
                    collapsed: true,
                    cached_height: None,
                });
                Some(id)
            }

            // An accepted frame drives the sticky stage indicator via the
            // narrative projector and produces no block of its own. A frame
            // Allele *cannot* read becomes a visible notice instead — silence
            // here would look exactly like "no producer running" (DEV-514).
            RichEvent::AgentStatus { outcome } => match outcome {
                crate::rich::locus_status::FrameOutcome::Accepted(_) => None,
                // A producer sends the same thing after each tool call: once is enough.
                crate::rich::locus_status::FrameOutcome::Unsupported(reason)
                    if refused.as_ref() == Some(&reason.badge_text()) =>
                {
                    None
                }
                crate::rich::locus_status::FrameOutcome::Unsupported(reason) => {
                    tracing::warn!("allele: agent status ignored: {}", reason.badge_text());
                    self.close_text_stream();
                    let id = self.push_block(Block {
                        id: self.next_id,
                        kind: BlockKind::Notice {
                            kind: NoticeKind::StatusUnsupported,
                            content: format!(
                                "Locus status frame not understood: {}. Update Allele, \
                                 or the producer, to a matching contract version.",
                                reason.badge_text()
                            ),
                            link: None,
                        },
                        parent_agent_id: None,
                        collapsed: false,
                        cached_height: None,
                    });
                    Some(id)
                }
            },
            RichEvent::Init { .. } | RichEvent::HookStatus { .. } => None,
        };

        // Attach the narrative annotation to whatever block this event created.
        if let Some(id) = created {
            self.annotations.insert(id, annotation);
        }
        created
    }

    /// The block that shows a tool call.
    pub fn call_block(&self, tool_use_id: &str) -> Option<BlockId> {
        self.tool_use_index.get(tool_use_id).copied()
    }

    pub fn rewrite(&mut self, id: BlockId, text: String) {
        if let Some(BlockKind::Text { content, .. }) = self.block_mut_by_id(id).map(|b| &mut b.kind)
        {
            *content = text;
        }
    }

    /// Make a reply one line, unless it answers you.
    pub fn fold_reply(&mut self, id: BlockId) {
        let before = self.blocks.iter().rev().skip_while(|b| b.id != id);
        let asked_by = before.filter_map(|b| match &b.kind {
            BlockKind::UserPrompt { prompt } => Some(&prompt.sender),
            _ => None,
        });
        if asked_by.take(1).any(|sender| *sender != Sender::You) && self.said(id) == Said::Reply {
            if let Some(block) = self.block_mut_by_id(id) {
                block.collapsed = true;
            }
        }
    }

    /// Whether a reply is one line. Only a reply can be: a line Allele could
    /// not read is a text as well.
    pub fn is_folded_reply(&self, id: BlockId) -> bool {
        self.said(id) == Said::Reply && self.block(id).is_some_and(|b| b.collapsed)
    }

    /// Open a message that is one line.
    pub fn open_message(&mut self, id: BlockId) {
        if let Some(block) = self.block_mut_by_id(id) {
            if matches!(
                block.kind,
                BlockKind::UserPrompt { .. } | BlockKind::Text { .. }
            ) {
                block.collapsed = false;
            }
        }
    }

    /// Toggle collapsed state of a block.
    pub fn toggle_collapsed(&mut self, block_id: BlockId) {
        if let Some(block) = self.block_mut_by_id(block_id) {
            block.collapsed = !block.collapsed;
            block.cached_height = None;
        }
    }

    /// Invalidate all cached heights (e.g. on resize).
    #[allow(dead_code)]
    pub fn invalidate_heights(&mut self) {
        for block in &mut self.blocks {
            block.cached_height = None;
        }
    }

    // ── Private ───────────────────────────────────────────────────

    fn push_block(&mut self, mut block: Block) -> BlockId {
        let id = self.next_id;
        block.id = id;
        self.next_id += 1;
        self.blocks.push(block);
        self.times.extend(self.clock.map(|at| (id, at)));
        id
    }

    /// Leave out what would have been the next block, but use up its id: two
    /// readings of the same lines give their blocks ids a fixed distance
    /// apart, even when only one of them has seen why this one is left out.
    pub fn skip_block(&mut self) {
        self.close_text_stream();
        self.next_id += 1;
    }

    fn close_text_stream(&mut self) {
        if let Some(block_id) = self.current_text_block.take() {
            if let Some(block) = self.block_mut_by_id(block_id) {
                if let BlockKind::Text { streaming, .. } = &mut block.kind {
                    *streaming = false;
                }
            }
        }
    }
}

/// Create a short human-readable summary of a tool's input.
/// One line saying what a call does: what the call says about itself, or else
/// its main input.
fn summarise_tool_input(tool_name: &str, input: &serde_json::Value) -> String {
    let said = input
        .get("description")
        .and_then(|v| v.as_str())
        .filter(|said| !said.trim().is_empty());
    let summary = match said {
        Some(said) => said.to_string(),
        None => main_input(tool_name, input),
    };
    summary.trim().lines().next().unwrap_or("").to_string()
}

fn main_input(tool_name: &str, input: &serde_json::Value) -> String {
    match tool_name {
        "Read" | "read_file" => input
            .get("file_path")
            .and_then(|v| v.as_str())
            .map(short_path)
            .unwrap_or_else(|| "?".into()),
        "Edit" | "edit_file" => input
            .get("file_path")
            .and_then(|v| v.as_str())
            .map(short_path)
            .unwrap_or_else(|| "?".into()),
        "Write" | "write_file" => input
            .get("file_path")
            .and_then(|v| v.as_str())
            .map(short_path)
            .unwrap_or_else(|| "?".into()),
        "Bash" => input
            .get("command")
            .and_then(|v| v.as_str())
            .map(|c| {
                if c.len() > 60 {
                    format!("{}…", truncate_to_char_boundary(c, 57))
                } else {
                    c.to_string()
                }
            })
            .unwrap_or_else(|| "?".into()),
        "Grep" => {
            let pattern = input.get("pattern").and_then(|v| v.as_str()).unwrap_or("?");
            let path = input
                .get("path")
                .and_then(|v| v.as_str())
                .map(short_path)
                .unwrap_or_default();
            format!("/{pattern}/ {path}")
        }
        "Glob" => input
            .get("pattern")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
            .to_string(),
        "SendUserFile" => super::sent_files::sending(tool_name, input)
            .map(|sent| sent.summary())
            .unwrap_or_default(),
        "Agent" => input
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("subagent")
            .to_string(),
        _ => {
            // Generic: show first string field value
            if let Some(obj) = input.as_object() {
                for (_, val) in obj.iter().take(1) {
                    if let Some(s) = val.as_str() {
                        return if s.len() > 50 {
                            format!("{}…", truncate_to_char_boundary(s, 47))
                        } else {
                            s.to_string()
                        };
                    }
                }
            }
            String::new()
        }
    }
}

/// Truncate `s` to at most `max_bytes`, backing up to the nearest UTF-8
/// character boundary so the slice can never panic. Fixed-byte-index
/// truncation previously aborted the app when a multi-byte character
/// straddled the cut (DEV-15).
pub fn truncate_to_char_boundary(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Shorten a file path to just the last 2 components.
pub fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.rsplit('/').take(2).collect();
    if parts.len() == 2 {
        format!("{}/{}", parts[1], parts[0])
    } else {
        parts.first().unwrap_or(&"?").to_string()
    }
}

#[cfg(test)]
mod truncate_tests {
    use super::truncate_to_char_boundary;

    #[test]
    fn shorter_than_max_is_unchanged() {
        assert_eq!(truncate_to_char_boundary("hello", 10), "hello");
    }

    #[test]
    fn ascii_cuts_exactly_at_max() {
        assert_eq!(truncate_to_char_boundary("hello world", 5), "hello");
    }

    #[test]
    fn backs_up_when_cut_lands_inside_a_multibyte_char() {
        // "a—b": '—' is 3 bytes starting at index 1; cutting at 2 or 3
        // would split it (the DEV-15 crash), so we back up to 1.
        let s = "a\u{2014}b";
        assert_eq!(truncate_to_char_boundary(s, 2), "a");
        assert_eq!(truncate_to_char_boundary(s, 3), "a");
        assert_eq!(truncate_to_char_boundary(s, 4), "a\u{2014}");
    }

    #[test]
    fn emoji_heavy_input_never_panics() {
        let s = "🧬🧬🧬🧬🧬"; // 4 bytes each
        for max in 0..=s.len() {
            let t = truncate_to_char_boundary(s, max);
            assert!(t.len() <= max);
            assert!(s.starts_with(t));
        }
    }
}

#[cfg(test)]
mod permission_wiring_tests {
    use super::*;
    use crate::rich::permissions::{PermissionAction, RiskLevel};

    #[test]
    fn permission_decision_recorded_with_assessed_risk() {
        let mut doc = RichDocument::new();
        doc.push_permission_request(
            Some("Bash".into()),
            Some("rm -rf build".into()),
            Some(serde_json::json!({ "command": "rm -rf build" })),
        );
        doc.record_permission_decision(PermissionAction::Allow);

        let log = doc.decision_log();
        assert_eq!(log.len(), 1);
        let d = &log.decisions()[0];
        assert_eq!(d.action, PermissionAction::Allow);
        assert_eq!(d.request.tool_name, "Bash");
        assert_eq!(
            d.request.risk,
            RiskLevel::High,
            "rm -rf must assess as high risk"
        );
    }

    #[test]
    fn no_decision_recorded_without_active_prompt() {
        let mut doc = RichDocument::new();
        doc.record_permission_decision(PermissionAction::Allow);
        assert!(doc.decision_log().is_empty());
    }

    #[test]
    fn reject_and_open_terminal_actions_are_recorded() {
        for action in [PermissionAction::Reject, PermissionAction::OpenTerminal] {
            let mut doc = RichDocument::new();
            doc.push_permission_request(
                Some("Write".into()),
                Some("/etc/hosts".into()),
                Some(serde_json::json!({ "file_path": "/etc/hosts" })),
            );
            doc.record_permission_decision(action);
            let log = doc.decision_log();
            assert_eq!(log.len(), 1);
            assert_eq!(log.decisions()[0].action, action);
            assert_eq!(log.decisions()[0].request.tool_name, "Write");
        }
    }
}

#[cfg(test)]
mod narrative_wiring_tests {
    use super::*;
    use crate::rich::narrative::NarrativeRole;

    #[test]
    fn phase_header_block_is_annotated() {
        let mut doc = RichDocument::new();
        let id = doc
            .apply_event(RichEvent::TextBlock {
                text: "Phase 1: OBSERVE (1/7)".into(),
                said: Default::default(),
                parent_agent_id: None,
            })
            .unwrap();
        let ann = doc.annotation(id).expect("annotation attached");
        let NarrativeRole::PhaseHeader(stage) = &ann.role else {
            panic!("expected a stage header, got {:?}", ann.role);
        };
        assert_eq!(stage.display_label().as_deref(), Some("OBSERVE"));
    }

    #[test]
    fn user_prompt_and_following_text_share_turn_and_phase() {
        let mut doc = RichDocument::new();
        let prompt = doc.push_user_prompt("do the thing".into());
        assert_eq!(doc.annotation(prompt).unwrap().role, NarrativeRole::Prompt);
        assert_eq!(doc.annotation(prompt).unwrap().turn, 1);

        doc.apply_event(RichEvent::TextBlock {
            text: "## PLAN".into(),
            said: Default::default(),
            parent_agent_id: None,
        });
        let prose = doc
            .apply_event(RichEvent::TextBlock {
                text: "sequencing the work".into(),
                said: Default::default(),
                parent_agent_id: None,
            })
            .unwrap();
        let ann = doc.annotation(prose).unwrap();
        assert_eq!(
            ann.phase
                .as_ref()
                .and_then(|s| s.display_label())
                .as_deref(),
            Some("PLAN")
        );
        assert_eq!(ann.turn, 1);
    }
}

#[cfg(test)]
mod rail_tests {
    use super::*;

    fn tool_use(id: &str, name: &str) -> RichEvent {
        RichEvent::ToolUse {
            tool_use_id: id.into(),
            tool_name: name.into(),
            input: serde_json::json!({"file_path": "/tmp/x.rs"}),
            parent_agent_id: None,
        }
    }

    fn collapsed_of(doc: &RichDocument, id: BlockId) -> bool {
        doc.blocks().iter().find(|b| b.id == id).unwrap().collapsed
    }

    #[test]
    fn routine_tool_starts_collapsed_mutation_expanded() {
        let mut doc = RichDocument::new();
        let read_id = doc.apply_event(tool_use("t1", "Read")).unwrap();
        let write_id = doc.apply_event(tool_use("t2", "Write")).unwrap();
        assert!(
            collapsed_of(&doc, read_id),
            "routine Read should collapse into the rail"
        );
        assert!(
            !collapsed_of(&doc, write_id),
            "Write is a mutation and stays prominent"
        );
    }

    #[test]
    fn errored_routine_result_auto_expands() {
        let mut doc = RichDocument::new();
        let read_id = doc.apply_event(tool_use("t1", "Read")).unwrap();
        assert!(collapsed_of(&doc, read_id));
        doc.apply_event(RichEvent::ToolResult {
            tool_use_id: "t1".into(),
            output: "No such file".into(),
            is_error: true,
            parent_agent_id: None,
        });
        assert!(
            !collapsed_of(&doc, read_id),
            "an errored routine call must auto-expand"
        );
    }

    #[test]
    fn a_message_that_waits_has_a_line_until_it_comes() {
        let mut doc = RichDocument::new();
        let line = doc.apply_event(RichEvent::Notice {
            kind: NoticeKind::Queued,
            text: "slice it".into(),
            link: None,
            parent_agent_id: None,
        });
        let line = line.unwrap();
        assert!(!doc.is_left_out(line));
        let mut other = Prompt::from("news");
        other.sender = Sender::Session(None);
        doc.push_user_prompt(other);
        assert!(!doc.is_left_out(line), "yours has not come yet");
        let mut yours = Prompt::from("slice it");
        yours.mid_turn = true;
        let yours = doc.push_user_prompt(yours);
        assert!(doc.is_left_out(line));
        assert!(!doc.is_left_out(yours));
        assert_eq!(doc.left_out_count(), 0, "that counts the Floor's");
    }

    #[test]
    fn a_reply_is_shown_without_its_classification_line() {
        let mut doc = RichDocument::new();
        assert_eq!(doc.apply_event(says("**Classification: Trivial**")), None);
        let id = doc.apply_event(says("**Classification: Trivial**\n\nDone."));
        // The one that is left out used up an id all the same.
        assert_eq!(id, Some(1));
        doc.push_live("**Classification: Trivial**\n\nBaking".into());
        let said: Vec<_> = doc.blocks().iter().map(|b| &b.kind).collect();
        assert!(matches!(said[..], [
            BlockKind::Text { content: a, .. },
            BlockKind::Text { content: b, .. },
        ] if a == "Done." && b == "Baking"));
    }

    /// How many turns are left out once a Floor notice is followed by `events`.
    fn left_out_after(events: Vec<RichEvent>) -> usize {
        let mut doc = RichDocument::new();
        let mut notice = Prompt::from("news");
        notice.sender = Sender::Floor;
        doc.push_user_prompt(notice);
        for event in events {
            doc.apply_event(event);
        }
        // What you ask next is never part of it.
        let yours = doc.push_user_prompt("go".into());
        assert!(!doc.is_left_out(yours));
        let first = doc.blocks()[0].id;
        assert_eq!(doc.is_left_out(first), doc.left_out_count() == 1);
        doc.left_out_count()
    }

    fn says(text: &str) -> RichEvent {
        RichEvent::TextBlock {
            text: text.into(),
            said: Default::default(),
            parent_agent_id: None,
        }
    }

    fn bash(command: &str) -> RichEvent {
        RichEvent::ToolUse {
            tool_use_id: "t1".into(),
            tool_name: "Bash".into(),
            input: serde_json::json!({"command": command}),
            parent_agent_id: None,
        }
    }

    #[test]
    fn a_floor_turn_that_came_to_nothing_is_left_out_and_counted() {
        assert_eq!(left_out_after(vec![says("Nothing here concerns me.")]), 1);
        assert_eq!(
            left_out_after(vec![tool_use("t1", "Read"), says("Noted.")]),
            1
        );
        assert_eq!(left_out_after(vec![bash("floor read 7")]), 1);
        assert_eq!(
            left_out_after(vec![tool_use("t1", "mcp__millryte__floor_read")]),
            1
        );
    }

    #[test]
    fn a_floor_turn_that_did_asked_or_failed_stays() {
        for (why, events) in [
            ("wrote a file", vec![tool_use("t1", "Write")]),
            ("ran a command", vec![bash("cargo test")]),
            ("ran two", vec![bash("floor read 7 && rm x")]),
            ("unknown tool", vec![tool_use("t1", "mcp__x__y")]),
            ("asked", vec![says("Shall I change it?")]),
            (
                "failed",
                vec![
                    tool_use("t1", "Read"),
                    RichEvent::ToolResult {
                        tool_use_id: "t1".into(),
                        output: "No such file".into(),
                        is_error: true,
                        parent_agent_id: None,
                    },
                ],
            ),
        ] {
            assert_eq!(left_out_after(events), 0, "{why}");
        }
    }

    #[test]
    fn a_question_asked_before_the_notice_does_not_count_again() {
        let mut doc = RichDocument::new();
        let floor = |doc: &mut RichDocument, reply: &str| {
            let mut notice = Prompt::from("news");
            notice.sender = Sender::Floor;
            doc.push_user_prompt(notice);
            doc.apply_event(says(reply));
            doc.floor_came().pop().unwrap()
        };
        doc.push_user_prompt("go".into());
        doc.apply_event(says("All green.\n\nDo you want me to merge `12`?"));

        let again = "Not for me.\n\nStill open: do you want me to **merge 12**?";
        assert_eq!(floor(&mut doc, again), Came::Nothing, "repeated");
        let new = "This changes the plan. Shall I wait?";
        assert_eq!(floor(&mut doc, new), Came::Something, "new");
        assert_eq!(floor(&mut doc, new), Came::Nothing, "that one again");
        let link = "See https://example.com/?q=1 for more.";
        assert_eq!(floor(&mut doc, link), Came::Nothing, "no question");

        // You answered, so asking the same again is a new question.
        doc.push_user_prompt("not yet".into());
        doc.apply_event(says("Fine."));
        assert_eq!(floor(&mut doc, again), Came::Something);
    }

    #[test]
    fn only_the_floor_is_ever_left_out() {
        let mut doc = RichDocument::new();
        let mut mid_turn = Prompt::from("news");
        mid_turn.sender = Sender::Floor;
        mid_turn.mid_turn = true;
        let mut session = Prompt::from("hi");
        session.sender = Sender::Session(None);
        for prompt in ["go".into(), mid_turn, session] {
            doc.push_user_prompt(prompt);
            doc.apply_event(says("Done."));
        }
        assert_eq!(doc.left_out_count(), 0);
        assert_eq!(doc.floor_came(), [Came::DuringWork]);
        assert_eq!(doc.floor_notices()[0].reply, "", "that was other work");
    }

    #[test]
    fn every_notice_can_be_found_with_its_reply() {
        let mut doc = RichDocument::new();
        for (text, reply) in [("one", says("Not mine.")), ("two", bash("cargo test"))] {
            let mut notice = Prompt::from(text);
            notice.sender = Sender::Floor;
            doc.push_user_prompt(notice);
            doc.apply_event(reply);
            doc.push_user_prompt("go".into());
            doc.apply_event(says("Mine."));
        }
        let found = doc.floor_notices();
        let shown: Vec<_> = found
            .iter()
            .map(|n| (n.notice.as_str(), n.reply.as_str(), n.came))
            .collect();
        assert_eq!(
            shown,
            [
                ("one", "Not mine.", Came::Nothing),
                ("two", "", Came::Something)
            ]
        );
        // The same line is drawn here and in the conversation.
        for notice in found {
            assert_eq!(doc.is_left_out(notice.id), notice.came == Came::Nothing);
        }
    }

    #[test]
    fn thinking_is_open_until_the_reader_folds_it() {
        let mut doc = RichDocument::new();
        let thought = RichEvent::ThinkingBlock {
            thinking: "First the test, then the fix.".into(),
            parent_agent_id: None,
        };
        let id = doc.apply_event(thought).unwrap();
        assert!(!collapsed_of(&doc, id));
        doc.toggle_collapsed(id);
        assert!(collapsed_of(&doc, id));
    }

    #[test]
    fn an_unknown_tool_is_one_line_until_opened() {
        let mut doc = RichDocument::new();
        let id = doc.apply_event(tool_use("t1", "mcp__x__y")).unwrap();
        assert!(collapsed_of(&doc, id));
    }

    #[test]
    fn a_call_is_summed_up_by_its_own_description() {
        let input = serde_json::json!({"command": "cargo test", "description": "Run the tests"});
        assert_eq!(summarise_tool_input("Bash", &input), "Run the tests");
        let input = serde_json::json!({"command": "cd a\ncargo test", "description": " "});
        assert_eq!(summarise_tool_input("Bash", &input), "cd a");
        let input = serde_json::json!({"title": "One\nTwo"});
        assert_eq!(summarise_tool_input("mcp__x__y", &input), "One");
    }

    #[test]
    fn a_picture_is_not_hidden_in_a_rail() {
        let mut doc = RichDocument::new();
        doc.apply_event(tool_use("t1", "Read"));
        doc.apply_event(tool_use("t2", "Read"));
        assert_eq!(doc.rail_run_at(0), Some((0, 2)));
        doc.apply_event(RichEvent::ToolResult {
            tool_use_id: "t2".into(),
            output: ToolOutput {
                text: String::new(),
                pictures: vec![crate::stream::ToolPicture::Unreadable("why")],
            },
            is_error: false,
            parent_agent_id: None,
        });
        assert_eq!(doc.rail_run_at(1), None);
    }

    #[test]
    fn tool_visibility_override_wins_over_default() {
        let mut doc = RichDocument::new();
        let mut prefs = HashMap::new();
        prefs.insert("Read".to_string(), false); // force a routine read expanded
        prefs.insert("Write".to_string(), true); // force a mutation collapsed
        doc.set_tool_visibility(prefs);

        let read_id = doc.apply_event(tool_use("t1", "Read")).unwrap();
        let write_id = doc.apply_event(tool_use("t2", "Write")).unwrap();
        assert!(!collapsed_of(&doc, read_id), "Read overridden to expanded");
        assert!(
            collapsed_of(&doc, write_id),
            "Write overridden to collapsed"
        );

        // A tool with no override still uses the classification default.
        let grep_id = doc.apply_event(tool_use("t3", "Grep")).unwrap();
        assert!(
            collapsed_of(&doc, grep_id),
            "Grep (routine, no override) collapses"
        );

        // An error still auto-expands, even a force-collapsed tool.
        doc.apply_event(RichEvent::ToolResult {
            tool_use_id: "t2".into(),
            output: "denied".into(),
            is_error: true,
            parent_agent_id: None,
        });
        assert!(
            !collapsed_of(&doc, write_id),
            "error overrides the force-collapse pref"
        );
    }
}

#[cfg(test)]
mod turn_grouping_tests {
    use super::*;

    fn text(s: &str) -> RichEvent {
        RichEvent::TextBlock {
            text: s.into(),
            said: Default::default(),
            parent_agent_id: None,
        }
    }

    fn subagent_text(s: &str, agent: &str) -> RichEvent {
        RichEvent::TextBlock {
            text: s.into(),
            said: Default::default(),
            parent_agent_id: Some(agent.into()),
        }
    }

    fn tool(id: &str) -> RichEvent {
        RichEvent::ToolUse {
            tool_use_id: id.into(),
            tool_name: "Read".into(),
            input: serde_json::json!({}),
            parent_agent_id: None,
        }
    }

    /// The run lengths for every index, which is the whole grouping decision
    /// in one readable line per test.
    fn runs(doc: &RichDocument) -> Vec<usize> {
        (0..doc.blocks().len()).map(|i| doc.run_len_at(i)).collect()
    }

    #[test]
    fn adjacent_prose_in_one_turn_becomes_a_single_run() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(text("# Heading"));
        doc.apply_event(text("The paragraph under it."));
        // prompt renders alone; the two text blocks render as one, and the
        // second reports 0 because the first already covers it.
        assert_eq!(runs(&doc), vec![1, 2, 0]);
    }

    #[test]
    fn a_split_heading_and_paragraph_share_one_document() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(text("# Heading"));
        doc.apply_event(text("The paragraph under it."));
        let merged = doc.run_content(1, 2);
        assert_eq!(merged, "# Heading\n\nThe paragraph under it.");
        assert!(
            merged.contains("\n\n"),
            "a blank line is the only join that cannot fuse two constructs"
        );
    }

    #[test]
    fn a_tool_call_breaks_the_run() {
        // Merging across a tool call would move prose that came AFTER the call
        // to before it. Adjacency is what makes merging safe.
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(text("before"));
        doc.apply_event(tool("t1"));
        doc.apply_event(text("after"));
        assert_eq!(runs(&doc), vec![1, 1, 1, 1]);
    }

    #[test]
    fn a_run_never_crosses_a_turn_boundary() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("first".into());
        doc.apply_event(text("a"));
        doc.push_user_prompt("second".into());
        doc.apply_event(text("b"));
        assert_eq!(runs(&doc), vec![1, 1, 1, 1]);
    }

    #[test]
    fn a_run_never_crosses_an_agent_boundary() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(text("main"));
        doc.apply_event(subagent_text("delegated", "toolu_1"));
        assert_eq!(runs(&doc), vec![1, 1, 1]);
    }

    #[test]
    fn two_subagents_do_not_merge_into_each_other() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(subagent_text("from a", "toolu_a"));
        doc.apply_event(subagent_text("from b", "toolu_b"));
        assert_eq!(runs(&doc), vec![1, 1, 1]);
    }

    #[test]
    fn a_streaming_tail_is_never_absorbed() {
        // If the in-flight block joined the run, every token would re-measure
        // a screen-tall element in the virtual list.
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(text("settled"));
        doc.apply_event(RichEvent::TextDelta {
            text: "still arriving".into(),
            parent_agent_id: None,
        });
        assert_eq!(runs(&doc), vec![1, 1, 1]);
    }

    #[test]
    fn a_long_run_reports_its_full_length_once() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        for i in 0..4 {
            doc.apply_event(text(&format!("part {i}")));
        }
        assert_eq!(runs(&doc), vec![1, 4, 0, 0, 0]);
        assert_eq!(
            doc.run_content(1, 4),
            "part 0\n\npart 1\n\npart 2\n\npart 3"
        );
    }

    #[test]
    fn the_speaker_is_named_once_per_turn() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(text("first"));
        doc.apply_event(tool("t1"));
        doc.apply_event(text("second"));
        let anchors: Vec<bool> = (0..doc.blocks().len())
            .map(|i| doc.names_speaker(i))
            .collect();
        assert_eq!(
            anchors,
            vec![false, true, false, false],
            "only the turn's first prose block names the speaker"
        );
    }

    #[test]
    fn each_reply_is_named_and_kept_apart_from_the_notes() {
        let said = |text: &str, said| RichEvent::TextBlock {
            text: text.into(),
            said,
            parent_agent_id: None,
        };
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(said("I'll look.", Said::Note));
        doc.apply_event(tool("t1"));
        doc.apply_event(said("And there.", Said::Note));
        doc.apply_event(said("It is baked.", Said::Reply));
        doc.apply_event(said("Eat it warm.", Said::Reply));
        // Something else woke it, without a prompt.
        doc.apply_event(tool("t2"));
        doc.apply_event(said("It is sliced.", Said::Reply));
        doc.push_live("Now I".into());
        let named: Vec<_> = (0..doc.block_count())
            .filter(|ix| doc.names_speaker(*ix))
            .collect();
        assert_eq!(named, [4, 7]);
        assert_eq!(doc.run_len_at(3), 1, "a note does not join a reply");
        assert_eq!(doc.run_len_at(4), 2);
        assert_ne!(
            doc.annotation(1).unwrap().role,
            crate::rich::narrative::NarrativeRole::Decision
        );
    }

    #[test]
    fn a_text_being_written_is_named_after_notes_only() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(RichEvent::TextBlock {
            text: "I'll look.".into(),
            said: Said::Note,
            parent_agent_id: None,
        });
        doc.push_live("It is".into());
        assert!(!doc.names_speaker(1));
        assert!(doc.names_speaker(2));
    }

    #[test]
    fn each_turn_names_its_speaker_again() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("one".into());
        doc.apply_event(text("a"));
        doc.push_user_prompt("two".into());
        doc.apply_event(text("b"));
        assert!(doc.names_speaker(1));
        assert!(doc.names_speaker(3), "a new turn is named again");
    }

    #[test]
    fn a_turn_with_no_prose_names_nobody() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(tool("t1"));
        assert!((0..doc.blocks().len()).all(|i| !doc.names_speaker(i)));
    }

    #[test]
    fn subagent_prose_is_not_labelled_as_the_main_agent() {
        // `render_agent_header` attributes a delegated run once, on its own.
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(subagent_text("delegated", "toolu_1"));
        assert!(!doc.names_speaker(1));
    }

    #[test]
    fn an_absorbed_block_still_holds_its_list_slot() {
        // Runs are a view grouping, not a model rewrite: the block count is
        // unchanged, so every index the jump and search indexes hold stays
        // valid.
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(text("a"));
        doc.apply_event(text("b"));
        assert_eq!(doc.blocks().len(), 3, "no block is removed by merging");
    }
}

#[cfg(test)]
mod rail_grouping_tests {
    use super::*;

    fn tool(id: &str, name: &str, target: &str) -> RichEvent {
        RichEvent::ToolUse {
            tool_use_id: id.into(),
            tool_name: name.into(),
            input: serde_json::json!({ "file_path": target }),
            parent_agent_id: None,
        }
    }

    fn subagent_tool(id: &str, name: &str, agent: &str) -> RichEvent {
        RichEvent::ToolUse {
            tool_use_id: id.into(),
            tool_name: name.into(),
            input: serde_json::json!({ "file_path": "/tmp/x.rs" }),
            parent_agent_id: Some(agent.into()),
        }
    }

    fn text(s: &str) -> RichEvent {
        RichEvent::TextBlock {
            text: s.into(),
            said: Default::default(),
            parent_agent_id: None,
        }
    }

    fn failed(id: &str) -> RichEvent {
        RichEvent::ToolResult {
            tool_use_id: id.into(),
            output: "No such file".into(),
            is_error: true,
            parent_agent_id: None,
        }
    }

    /// The rail run each index belongs to, as `(start, len)`, which puts the
    /// whole grouping decision on one readable line per test.
    fn rails(doc: &RichDocument) -> Vec<Option<(usize, usize)>> {
        (0..doc.blocks().len())
            .map(|i| doc.rail_run_at(i))
            .collect()
    }

    #[test]
    fn a_run_of_routine_calls_becomes_one_rail() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(tool("t1", "Read", "/a.rs"));
        doc.apply_event(tool("t2", "Read", "/b.rs"));
        doc.apply_event(tool("t3", "Bash", "cargo test"));
        assert_eq!(
            rails(&doc),
            vec![None, Some((1, 3)), Some((1, 3)), Some((1, 3))]
        );
    }

    #[test]
    fn the_summary_counts_by_kind() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(tool("t1", "Read", "/a.rs"));
        doc.apply_event(tool("t2", "Read", "/b.rs"));
        doc.apply_event(tool("t3", "Bash", "cargo test"));
        let (summary, count) = doc.rail_summary(1, 3);
        assert!(summary.contains("2 reads"), "got {summary}");
        assert!(summary.contains("1 shell"), "got {summary}");
        assert_eq!(count, 3, "the count is what was folded in, not the span");
    }

    #[test]
    fn a_single_routine_call_is_not_railed() {
        // Aggregating one call into "1 read" costs a click and saves nothing.
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(tool("t1", "Read", "/a.rs"));
        assert_eq!(rails(&doc), vec![None, None]);
    }

    #[test]
    fn a_mutation_never_joins_a_rail() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(tool("t1", "Read", "/a.rs"));
        doc.apply_event(tool("t2", "Write", "/b.rs"));
        doc.apply_event(tool("t3", "Read", "/c.rs"));
        assert_eq!(rails(&doc), vec![None, None, None, None]);
    }

    #[test]
    fn a_notable_call_never_joins_a_rail() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(tool("t1", "Read", "/a.rs"));
        doc.apply_event(tool("t2", "Task", "delegate"));
        doc.apply_event(tool("t3", "Read", "/c.rs"));
        assert_eq!(rails(&doc), vec![None, None, None, None]);
    }

    #[test]
    fn an_errored_call_leaves_the_rail_and_splits_it() {
        // A failure must never sit behind a summary line. When the result
        // lands the run is recomputed and the error stands on its own.
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(tool("t1", "Read", "/a.rs"));
        doc.apply_event(tool("t2", "Read", "/missing.rs"));
        doc.apply_event(tool("t3", "Read", "/c.rs"));
        assert_eq!(
            rails(&doc)[1],
            Some((1, 3)),
            "all three rail together while none has failed"
        );
        doc.apply_event(failed("t2"));
        assert_eq!(
            rails(&doc),
            vec![None, None, None, None],
            "the failure splits the run, leaving two runs of one — neither railed"
        );
    }

    #[test]
    fn prose_between_two_groups_breaks_the_run() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(tool("t1", "Read", "/a.rs"));
        doc.apply_event(tool("t2", "Read", "/b.rs"));
        doc.apply_event(text("some prose"));
        doc.apply_event(tool("t3", "Read", "/c.rs"));
        doc.apply_event(tool("t4", "Read", "/d.rs"));
        assert_eq!(
            rails(&doc),
            vec![
                None,
                Some((1, 2)),
                Some((1, 2)),
                None,
                Some((4, 2)),
                Some((4, 2))
            ]
        );
    }

    #[test]
    fn a_rail_never_crosses_a_turn_boundary() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("first".into());
        doc.apply_event(tool("t1", "Read", "/a.rs"));
        doc.push_user_prompt("second".into());
        doc.apply_event(tool("t2", "Read", "/b.rs"));
        assert_eq!(rails(&doc), vec![None, None, None, None]);
    }

    #[test]
    fn a_rail_never_crosses_an_agent_boundary() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(tool("t1", "Read", "/a.rs"));
        doc.apply_event(subagent_tool("t2", "Read", "toolu_x"));
        assert_eq!(rails(&doc), vec![None, None, None]);
    }

    #[test]
    fn two_subagents_do_not_rail_together() {
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        doc.apply_event(subagent_tool("t1", "Read", "toolu_a"));
        doc.apply_event(subagent_tool("t2", "Read", "toolu_b"));
        assert_eq!(rails(&doc), vec![None, None, None]);
    }

    #[test]
    fn every_member_reports_the_same_run() {
        // The view relies on this: a block asks which run it is in, and only
        // the start draws the summary.
        let mut doc = RichDocument::new();
        doc.push_user_prompt("go".into());
        for i in 0..5 {
            doc.apply_event(tool(&format!("t{i}"), "Read", &format!("/{i}.rs")));
        }
        for ix in 1..6 {
            assert_eq!(doc.rail_run_at(ix), Some((1, 5)), "index {ix}");
        }
    }
}

#[cfg(test)]
mod status_contract_tests {
    use super::*;
    use crate::rich::locus_status::parse_stdout;

    fn status_event(json: &str) -> RichEvent {
        RichEvent::AgentStatus {
            outcome: parse_stdout(json).expect("an outcome"),
        }
    }

    #[test]
    fn an_accepted_frame_adds_no_block() {
        let mut doc = RichDocument::new();
        let before = doc.blocks().len();
        doc.apply_event(status_event(
            r#"{"agent.status":{"contract":"agent.status/1","run":{"stage":{"label":"OBSERVE"}}}}"#,
        ));
        assert_eq!(doc.blocks().len(), before, "a good frame is not a block");
    }

    #[test]
    fn an_unsupported_frame_is_visible_in_the_transcript() {
        // The acceptance criterion: a version mismatch degrades *visibly*.
        let mut doc = RichDocument::new();
        doc.apply_event(status_event(
            r#"{"agent.status":{"contract":"agent.status/2"}}"#,
        ));
        let notice = doc
            .blocks()
            .iter()
            .find_map(|b| match &b.kind {
                BlockKind::Notice { kind, content, .. } => Some((*kind, content.clone())),
                _ => None,
            })
            .expect("an unreadable frame must produce a visible notice");
        assert_eq!(notice.0, NoticeKind::StatusUnsupported);
        assert!(notice.0.is_error());
        assert!(notice.1.contains("v2 unsupported"), "{}", notice.1);

        // A producer sends one after each step. Saying it once is enough.
        let before = doc.blocks().len();
        doc.apply_event(status_event(
            r#"{"agent.status":{"contract":"agent.status/2"}}"#,
        ));
        assert_eq!(doc.blocks().len(), before);
        assert!(doc.agent_status().is_none(), "and none of it is shown");
    }
}
