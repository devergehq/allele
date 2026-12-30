//! Transcript tailer — read-only consumer of Claude Code's session JSONL.
//!
//! Claude Code writes every user prompt, assistant message, thinking
//! block, tool call, tool result, and subagent turn to disk as it runs
//! interactively in the PTY. This module watches those files and
//! produces `TranscriptEvent`s for the Rich Sidecar to render.
//!
//! Layout on disk (per Claude Code, macOS/Linux):
//!   ~/.claude/projects/<dashed-cwd>/<session-uuid>.jsonl        ← main turns
//!   ~/.claude/projects/<dashed-cwd>/<session-uuid>/subagents/
//!     agent-<id>.jsonl                                          ← subagent turns
//!
//! `<dashed-cwd>` is the absolute working directory with every `/` and
//! `.` replaced by `-` (see `dash_cwd`).
//!
//! The tailer is poll-based: call `poll()` on an interval (~100ms works
//! well) and it returns only events appended since the last call. No
//! programmatic interaction with the `claude` binary happens here or
//! anywhere the sidecar touches.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::rich::vitals::Vitals;
use crate::senders::Senders;
use crate::settings::AgentKind;
use crate::stream::Sender;
use crate::stream::{
    normalizer_for, EventSource, NormalizingAdapter, Prompt, RichEvent, SessionLedger,
};

/// Emitted for every new line parsed from a transcript.
pub enum TranscriptEvent {
    /// Something Claude was asked, by whoever asked it. These precede the
    /// assistant turn they kick off.
    UserPrompt(Prompt),
    /// Any event from the stream parser (text/thinking/tool_use/
    /// tool_result/edit_diff/session_result). Already carries a
    /// `parent_agent_id` stamp for subagent records.
    Rich(RichEvent),
    /// What the session runs on, when a line said something new about it.
    Vitals(Vitals),
    /// When the events that follow were written, in seconds since 1970, or
    /// `None` when their line doesn't say.
    At(Option<u64>),
}

/// Convert an absolute cwd path into Claude Code's dashed form used as
/// the project directory name under `~/.claude/projects/`.
///
/// Rule (verified empirically on the active machine): any non-alphanumeric
/// character (`/`, `.`, etc.) is mapped to `-`. A leading `/` therefore
/// becomes a leading `-`, and `.allele/` becomes `--allele-`.
pub fn dash_cwd(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[cfg(test)]
thread_local! {
    /// The home folder a test looks for transcripts in.
    pub(crate) static HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// The home folder Claude Code keeps its files under.
pub(crate) fn home() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(home) = HOME.with_borrow(Clone::clone) {
        return Some(home);
    }
    dirs::home_dir()
}

/// Return the path where Claude Code WILL write (or is writing) this
/// session's JSONL, whether or not the file exists yet. The caller can
/// construct a `TranscriptTailer` from this path immediately — the
/// tailer silently no-ops on a missing file and picks up content from
/// byte 0 the moment `claude` creates it on its first turn.
pub fn expected_session_jsonl(cwd: &Path, session_id: &str) -> Option<PathBuf> {
    let home = home()?;
    let dashed = dash_cwd(cwd);
    Some(
        home.join(".claude")
            .join("projects")
            .join(dashed)
            .join(format!("{session_id}.jsonl")),
    )
}

/// One complete line read from a transcript file, and the byte position just
/// after it (its `\n`). That position is where the next read starts, so it
/// is also what a paired Mac sends back to resume without a gap or a
/// duplicate (DEV-1272).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLine {
    pub end: u64,
    /// The line without its `\n` (or `\r\n`).
    pub text: String,
}

/// What one read of a transcript file found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RawRead {
    /// The file is shorter than where the last read stopped: it was
    /// rewritten. Reading restarted from byte 0, and `lines` are from there.
    pub restarted: bool,
    pub lines: Vec<RawLine>,
}

/// Reads one append-only transcript file a complete line at a time.
///
/// Only complete lines are returned. A line still being written stays on
/// disk until its `\n` arrives and is read whole next time, so the position
/// never stops part-way through a line.
#[derive(Debug)]
pub struct RawTail {
    path: PathBuf,
    /// Byte position of the next unread line.
    offset: u64,
}

impl RawTail {
    pub fn new(path: PathBuf) -> Self {
        Self::from(path, 0)
    }

    /// Start reading at `offset`, the end of a line already read.
    pub fn from(path: PathBuf, offset: u64) -> Self {
        Self { path, offset }
    }

    /// Read the complete lines appended since the last read, up to about
    /// `budget` bytes of them (at least one line, however long, so a huge
    /// line is never stuck). A missing file reads as nothing yet.
    pub fn read(&mut self, budget: u64) -> RawRead {
        let mut out = RawRead::default();
        let Ok(mut file) = File::open(&self.path) else {
            return out;
        };
        let Ok(size) = file.metadata().map(|m| m.len()) else {
            return out;
        };
        if size < self.offset {
            self.offset = 0;
            out.restarted = true;
        }
        if size == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return out;
        }
        let mut reader = BufReader::new(file);
        let mut taken = 0u64;
        let mut buf = Vec::new();
        while taken < budget {
            buf.clear();
            let Ok(read) = reader.read_until(b'\n', &mut buf) else {
                break;
            };
            if read == 0 || buf.last() != Some(&b'\n') {
                // End of file, or a line still being written: leave it.
                break;
            }
            self.offset += read as u64;
            taken += read as u64;
            let body = &buf[..buf.len() - 1];
            let body = body.strip_suffix(b"\r").unwrap_or(body);
            out.lines.push(RawLine {
                end: self.offset,
                text: String::from_utf8_lossy(body).into_owned(),
            });
        }
        out
    }
}

/// Turns one transcript file's lines into what the conversation view shows.
///
/// The one place a line becomes events: the local tailer feeds it lines it
/// reads from disk, and a paired Mac's conversation view (DEV-1272) feeds it
/// the raw lines the host sent, so both lay a session out the same way.
pub struct LineFeed {
    /// Per-file normalizing adapter, chosen by agent kind (DEV-32) — keeps
    /// per-file init/session state, just as the concrete parser did.
    adapter: Box<dyn NormalizingAdapter>,
    /// Agent kind this file is parsed as, so the adapter can be rebuilt on
    /// truncation/rotation.
    kind: AgentKind,
    /// Where this file's lines originate, used to tag ledger entries and to
    /// stamp emitted events with the owning subagent id.
    source: EventSource,
    /// When `false`, lines are still ingested into the ledger (lossless) but
    /// not surfaced as live `TranscriptEvent`s. Used for historical subagent
    /// files so their content is retained without anchoring the viewport in
    /// the past.
    emit_live: bool,
    /// Who sent the prompts that Allele typed (DEV-1911).
    senders: Senders,
    /// Who sent the next line, when the Mac it comes from said so.
    told: Option<Sender>,
    /// What was last said about the session, so only news is passed on.
    vitals: Vitals,
}

impl LineFeed {
    pub fn new(source: EventSource, emit_live: bool, kind: AgentKind) -> Self {
        Self {
            adapter: normalizer_for(kind),
            kind,
            source,
            emit_live,
            senders: Senders::default(),
            told: None,
            vitals: Vitals::default(),
        }
    }

    /// The file was rewritten: forget what the adapter learned from it.
    pub fn restart(&mut self) {
        self.adapter = normalizer_for(self.kind);
        self.vitals = Vitals::default();
    }

    /// Agent id to stamp on emitted events, or `None` for the main transcript.
    fn agent_id(&self) -> Option<String> {
        match &self.source {
            EventSource::Main => None,
            EventSource::Subagent { agent_id, .. } => Some(agent_id.clone()),
        }
    }

    pub fn process_line(
        &mut self,
        line: &str,
        ledger: &mut SessionLedger,
        out: &mut Vec<TranscriptEvent>,
    ) {
        let told = self.told.take();
        if line.is_empty() {
            return;
        }

        // Ingest EVERY line into the ledger first — this is the lossless
        // record and must include user-prompt lines, which the live view
        // renders via the fast path below rather than as Rich events. The
        // JSONL records are a superset of stream-json (extra uuid, parentUuid,
        // timestamp, isSidechain, sessionId fields are ignored by the wire
        // types); the ledger retains those raw regardless.
        let events = ledger.ingest(&mut *self.adapter, self.source.clone(), line);

        // Historical/quiet files are recorded but not shown live.
        if !self.emit_live {
            return;
        }

        let agent = self.agent_id();
        if let Some(said) = Vitals::read(line).filter(|_| agent.is_none()) {
            let mut now = self.vitals.clone();
            now.update(said);
            if now != self.vitals {
                self.vitals = now.clone();
                out.push(TranscriptEvent::Vitals(now));
            }
        }
        if let Some(prompt) = Prompt::read(line) {
            // A subagent's prompt was written by Claude, and its Agent call
            // already shows it.
            if agent.is_none() {
                let recorded = told.or_else(|| self.senders.claim(&prompt.text));
                out.push(TranscriptEvent::At(written_at(line)));
                out.push(TranscriptEvent::UserPrompt(prompt.sent_by(recorded)));
            }
            return;
        }

        // A subagent's frame is about the subagent, not about the session.
        let shown =
            |event: &RichEvent| agent.is_none() || !matches!(event, RichEvent::AgentStatus { .. });
        let mut events = events.into_iter().filter(shown).peekable();
        if events.peek().is_some() {
            out.push(TranscriptEvent::At(written_at(line)));
        }
        for mut event in events {
            if let Some(agent) = &agent {
                stamp_parent_agent(&mut event, agent.clone());
            }
            out.push(TranscriptEvent::Rich(event));
        }
    }
}

/// When a line was written. Only its own field counts: what it quotes has times
/// of its own.
fn written_at(line: &str) -> Option<u64> {
    #[derive(serde::Deserialize)]
    struct Stamped<'a> {
        #[serde(borrow)]
        timestamp: Option<std::borrow::Cow<'a, str>>,
    }
    let stamped: Stamped = serde_json::from_str(line).ok()?;
    crate::catch_up::gather::parse_rfc3339(&stamped.timestamp?)
}

/// The subagent id in an `agent-<id>.jsonl` file name.
pub fn subagent_id(file_name: &str) -> String {
    file_name
        .strip_suffix(".jsonl")
        .unwrap_or(file_name)
        .strip_prefix("agent-")
        .unwrap_or("unknown")
        .to_string()
}

/// Lines from another Mac's transcript, turned into events by the same
/// [`LineFeed`] a local tailer uses (DEV-1272). `file` names which file a line
/// came from: empty for the main transcript, else the subagent file's name.
pub struct LineFeeds {
    kind: AgentKind,
    ledger: SessionLedger,
    feeds: HashMap<String, LineFeed>,
}

impl LineFeeds {
    pub fn new(kind: AgentKind) -> Self {
        Self {
            kind,
            ledger: SessionLedger::new(),
            feeds: HashMap::new(),
        }
    }

    /// The events one complete line makes, exactly as a local session's.
    /// `sender` is who sent it, when the Mac it comes from knows.
    pub fn apply(
        &mut self,
        file: &str,
        line: &str,
        sender: Option<Sender>,
    ) -> Vec<TranscriptEvent> {
        let kind = self.kind;
        let feed = self.feeds.entry(file.to_string()).or_insert_with(|| {
            let source = if file.is_empty() {
                EventSource::Main
            } else {
                // Only current subagent files are sent at all; the host
                // keeps an earlier invocation's to itself, as a local tailer
                // keeps them out of the view.
                EventSource::Subagent {
                    agent_id: subagent_id(file),
                    historical: false,
                }
            };
            LineFeed::new(source, true, kind)
        });
        let mut out = Vec::new();
        feed.told = sender;
        feed.process_line(line, &mut self.ledger, &mut out);
        out
    }
}

/// State for one watched JSONL file (main or subagent).
struct TailedFile {
    tail: RawTail,
    feed: LineFeed,
}

impl TailedFile {
    fn new(path: PathBuf, source: EventSource, emit_live: bool, kind: AgentKind) -> Self {
        Self {
            tail: RawTail::new(path),
            feed: LineFeed::new(source, emit_live, kind),
        }
    }

    /// Read newly-appended lines, up to about `budget` bytes, ingest every one
    /// into the ledger, and return the events to render (none when `emit_live`
    /// is off).
    fn read_new(&mut self, budget: u64, ledger: &mut SessionLedger) -> NewLines {
        let read = self.tail.read(budget);
        // Handle rotation/truncation: the file is now shorter than our last
        // offset, so it was read again from 0 with a fresh adapter.
        if read.restarted {
            self.feed.restart();
        }
        let lines = read
            .lines
            .into_iter()
            .map(|line| {
                let mut events = Vec::new();
                self.feed.process_line(&line.text, ledger, &mut events);
                (line.end, events)
            })
            .collect();
        NewLines {
            restarted: read.restarted,
            lines,
        }
    }
}

/// What the lines appended to one file make.
pub struct NewLines {
    /// The file was rewritten, and these lines are from its start again.
    pub restarted: bool,
    /// Where each line ends in the file, and the events it makes.
    pub lines: Vec<(u64, Vec<TranscriptEvent>)>,
}

fn stamp_parent_agent(event: &mut RichEvent, agent: String) {
    let a = Some(agent);
    match event {
        RichEvent::TextDelta {
            parent_agent_id, ..
        }
        | RichEvent::TextBlock {
            parent_agent_id, ..
        }
        | RichEvent::ThinkingBlock {
            parent_agent_id, ..
        }
        | RichEvent::ToolUse {
            parent_agent_id, ..
        }
        | RichEvent::ToolResult {
            parent_agent_id, ..
        }
        | RichEvent::EditDiff {
            parent_agent_id, ..
        }
        | RichEvent::Notice {
            parent_agent_id, ..
        }
        | RichEvent::Fallback {
            parent_agent_id, ..
        } => {
            *parent_agent_id = a;
        }
        // A status frame describes the stream it arrived on, so it is never
        // re-attributed to a parent agent (DEV-514, contract "Attribution").
        RichEvent::Init { .. }
        | RichEvent::SessionResult { .. }
        | RichEvent::HookStatus { .. }
        | RichEvent::AgentStatus { .. } => {}
    }
}

/// Watches a main session JSONL plus every `agent-*.jsonl` found under
/// its sibling `subagents/` directory. Call `poll()` on a timer.
pub struct TranscriptTailer {
    main: TailedFile,
    /// Path to the `<session>/subagents/` directory to scan on each poll.
    subagents_dir: PathBuf,
    /// Keyed by absolute subagent file path so re-polls are idempotent.
    subagents: HashMap<PathBuf, TailedFile>,
    /// Wall-clock time when this tailer was created. Subagent files last
    /// modified before this time are historical (from a previous agent
    /// invocation): their lines are ingested into the ledger but not surfaced
    /// live, so they don't get appended after current events and anchor the
    /// viewport in the past.
    created_at: std::time::SystemTime,
    /// Agent kind whose transcript format this tailer normalises (DEV-32).
    kind: AgentKind,
    /// Lossless record of every line seen across the main file and all
    /// subagent files (current and historical).
    ledger: SessionLedger,
}

impl TranscriptTailer {
    /// Name the senders of prompts that Allele typed.
    pub fn with_senders(mut self, senders: Senders) -> Self {
        self.main.feed.senders = senders;
        self
    }

    /// Create a tailer for the JSONL at `session_jsonl`, parsed with the
    /// adapter for `kind`. The subagents directory is derived by stripping the
    /// `.jsonl` extension.
    pub fn new(session_jsonl: PathBuf, kind: AgentKind) -> Self {
        let subagents_dir = session_jsonl.with_extension("").join("subagents");
        Self {
            main: TailedFile::new(session_jsonl, EventSource::Main, true, kind),
            subagents_dir,
            subagents: HashMap::new(),
            created_at: std::time::SystemTime::now(),
            kind,
            ledger: SessionLedger::new(),
        }
    }

    /// The lossless event ledger backing this tailer.
    #[allow(dead_code)]
    pub fn ledger(&self) -> &SessionLedger {
        &self.ledger
    }

    /// Count the lines read without keeping them.
    pub fn without_record(mut self) -> Self {
        self.ledger = SessionLedger::counting();
        self
    }

    /// Start reading the main file at `offset`, the start of a line.
    pub fn starting_at(mut self, offset: u64) -> Self {
        self.main.tail.offset = offset;
        self
    }

    /// Return new events since the last call. Empty vec if nothing changed.
    #[cfg(test)]
    pub fn poll(&mut self) -> Vec<TranscriptEvent> {
        let main = self.poll_main(u64::MAX).lines;
        let mut out: Vec<_> = main.into_iter().flat_map(|(_, events)| events).collect();
        out.extend(self.poll_subagents());
        out
    }

    /// New lines of the main transcript, up to about `budget` bytes of them.
    pub fn poll_main(&mut self, budget: u64) -> NewLines {
        self.main.read_new(budget, &mut self.ledger)
    }

    /// New events from subagents. Scans for new files each call (they appear
    /// mid-session when the agent is first spawned).
    pub fn poll_subagents(&mut self) -> Vec<TranscriptEvent> {
        let mut out = Vec::new();

        // Discover subagent files (each `agent-<id>.jsonl` appears when
        // the agent's first turn is written).
        if self.subagents_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&self.subagents_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                        continue;
                    }
                    if self.subagents.contains_key(&path) {
                        continue;
                    }

                    // Subagent files that predate this tailer are historical
                    // (a previous agent invocation). Rather than skip them —
                    // which lost their output entirely (DEV-33 observed defect)
                    // — we ingest them into the ledger but do not emit them
                    // live, so the viewport stays anchored to current work. If
                    // we can't determine the mtime, treat as current.
                    let is_current = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .map(|t| t > self.created_at)
                        .unwrap_or(true);

                    let agent_id =
                        subagent_id(path.file_name().and_then(|s| s.to_str()).unwrap_or(""));
                    let source = EventSource::Subagent {
                        agent_id,
                        historical: !is_current,
                    };
                    self.subagents.insert(
                        path.clone(),
                        TailedFile::new(path, source, is_current, self.kind),
                    );
                }
            }
        }

        // Drain each known subagent file (historical ones ingest silently).
        for (_, tail) in self.subagents.iter_mut() {
            let new = tail.read_new(u64::MAX, &mut self.ledger);
            out.extend(new.lines.into_iter().flat_map(|(_, events)| events));
        }
        out
    }

    #[allow(dead_code)]
    pub fn main_path(&self) -> &Path {
        &self.main.tail.path
    }
}

/// Whether a session can be revived with its prior conversation: its clone is
/// still on disk *and* Claude has a history jsonl for it.
///
/// Both halves touch the filesystem, so this is answered on the background
/// executor and cached in `Session::resumable`. It must never be called from
/// render — that is the defect DEV-602 exists to fix.
pub(crate) fn session_is_resumable(clone_path: Option<&std::path::Path>, session_id: &str) -> bool {
    clone_path.is_some_and(|p| p.exists()) && claude_session_history_exists(session_id)
}

/// Check whether Claude Code has on-disk history for a given session ID.
///
/// Claude stores each conversation at `~/.claude/projects/<slug>/<id>.jsonl`,
/// where `<slug>` is the cwd encoded with `/` → `-`. This does not assume the
/// slug format — it scans the `projects` directory for any matching filename,
/// which is why it is expensive and why [`expected_session_jsonl`] above is
/// preferred wherever the workspace is known (DEV-609).
///
/// Returns `false` on any IO error so the caller falls back to `--session-id`
/// (fresh session, same UUID) rather than failing into "Session ended".
pub(crate) fn claude_session_history_exists(session_id: &str) -> bool {
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    let projects_dir = home.join(".claude").join("projects");
    let needle = format!("{session_id}.jsonl");
    let Ok(entries) = std::fs::read_dir(&projects_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let sub = entry.path();
        if !sub.is_dir() {
            continue;
        }
        if sub.join(&needle).exists() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dash_cwd_matches_claude_code_convention() {
        let p = Path::new("/Users/someone/.allele/workspaces/allele/e95d96e2");
        let d = dash_cwd(p);
        assert_eq!(d, "-Users-someone--allele-workspaces-allele-e95d96e2");
    }

    #[test]
    fn dash_cwd_simple_root() {
        assert_eq!(dash_cwd(Path::new("/foo/bar")), "-foo-bar");
    }

    #[test]
    fn a_subagents_prompt_is_not_shown_as_yours() {
        let line = r#"{"type":"user","message":{"role":"user","content":"look into it"}}"#;
        let mut feeds = LineFeeds::new(AgentKind::Claude);
        assert!(feeds.apply("agent-a1.jsonl", line, None).is_empty());
        assert_eq!(feeds.apply("", line, None).len(), 2, "its time and itself");
    }

    #[test]
    fn a_subagents_status_is_not_the_sessions() {
        let line = r#"{"type":"attachment","attachment":{"type":"hook_success","stdout":"{\"agent.status\":{\"contract\":\"agent.status/1\"}}"}}"#;
        let mut feeds = LineFeeds::new(AgentKind::Claude);
        assert!(feeds.apply("agent-a1.jsonl", line, None).is_empty());
        assert_eq!(feeds.apply("", line, None).len(), 2, "its time and itself");
    }

    #[test]
    fn tailer_reads_appended_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        std::fs::write(
            &path,
            r#"{"type":"user","message":{"role":"user","content":"first"}}
"#,
        )
        .unwrap();
        let mut tailer = TranscriptTailer::new(path.clone(), AgentKind::Claude);
        let events = tailer.poll();
        assert_eq!(events.len(), 2, "its time and itself");
        match &events[1] {
            TranscriptEvent::UserPrompt(prompt) => assert_eq!(*prompt, "first".into()),
            _ => panic!("expected UserPrompt"),
        }

        // Second poll with no changes — empty.
        let events = tailer.poll();
        assert!(events.is_empty());

        // Append another line.
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"reply"}}]}}}}"#
        ).unwrap();
        drop(f);

        let events = tailer.poll();
        assert_eq!(events.len(), 2, "its time and itself");
        match &events[1] {
            TranscriptEvent::Rich(RichEvent::TextBlock { text, .. }) => assert_eq!(text, "reply"),
            _ => panic!("expected Rich TextBlock"),
        }
    }
}
