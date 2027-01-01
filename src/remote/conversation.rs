//! Conversation streams: a paired Mac showing a session's conversation, laid
//! out for its own window (DEV-1272).
//!
//! ```text
//!   client (viewing Mac)                           host
//!   ────────────────────                           ────
//!   opens a stream:
//!     watch_conversation {session_id}   ───►      trusted? view? (read now)
//!     resume_from {cursor?}             ───►      session?
//!                                       ◄───      conversation_refused {…}, end
//!                                       ◄───    | conversation_open {transcript, agent,
//!                                                                    started_at_ms, fresh}
//!                                       ◄───      conversation_status {facts, prompt_id}
//!                                       ◄───      transcript_lines {lines} …
//!                                       ◄───      conversation_status … (on change)
//!                                       ◄───      transcript_reset {…}  (a /clear, a rewrite)
//!   answer_permission {prompt_id, allow} ───►     control? (read now) still that prompt?
//!                                       ◄───      permission_answered {prompt_id, outcome}
//!   send_file {piece} …                 ───►      only if the open offered it (DEV-2018)
//!   send_prompt {text, files}           ───►      control? (read now) → type and confirm
//!                                       ◄───      prompt_sent {result}
//!   watch_panel {on}                    ───►      only if the open offered it (DEV-1920)
//!                                       ◄───      conversation_panel {…} (while on, on change)
//!   answer_panel {answer}               ───►      control? (read now) still asked?
//!                                       ◄───      panel_answered {outcome}
//!   close the stream                    ───►      stops
//! ```
//!
//! **Raw lines cross the link** (decided 3 Dec 2026). The host reads Claude
//! Code's transcript files a complete line at a time and sends each line as
//! written; the viewing Mac turns them into events with the same
//! [`LineFeed`](crate::transcript::LineFeed) a local session uses, so the two
//! cannot lay a session out differently.
//!
//! **Resuming.** Every line carries which file it came from and the byte
//! position just after it. The viewing Mac keeps the last position per file
//! ([`TranscriptCursor`]) and sends it back when the link comes up again, so
//! the host starts exactly after the last line received: no gap, no
//! duplicate. Byte positions are on disk, so they survive the host
//! restarting. If the transcript changed underneath (a `/clear` starts a new
//! file; a file got shorter) the host says so and the view starts again.
//!
//! **A line larger than a frame** (images in tool output can run to
//! megabytes; a frame is at most 1 MiB) is sent in pieces and counted as
//! received only when its last piece arrives, so a link lost part-way
//! through resends it whole.
//!
//! **Answering** names the prompt (decided 3 Dec 2026). Each permission
//! prompt the host sees gets a fresh id; Allow or Deny from the viewing Mac
//! says which id it answers, and the host answers through the same path as
//! its own buttons only while the session is still waiting on that one.
//!
//! **Sending a prompt** runs the host's `sessions_prompt` code: the same
//! checks (nothing is typed over a waiting prompt or a running turn), the
//! same paste, the same wait to see the session start on it, so a prompt
//! arrives once. A Mac with `control` may prompt any session, as typing into
//! its screen from there already could (DEV-1166).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio::time::{interval, timeout, MissedTickBehavior};

use super::control::{allows, Need};
use super::files::Inbox;
use super::registry::PeerRegistry;
use super::screen::AbortOnDrop;
use super::transport::{PeerConnection, PeerStream};
use super::wire::{encode, read_frame_within, write_body, write_frame, Frame, MAX_PEER_FRAME};
use crate::dispatch::protocol::{ErrorCode, Response};
use crate::errors::{AlleleError, Result};
use crate::senders::Senders;
use crate::stream::{Prompt, Sender};
use crate::transcript::{RawLine, RawTail};
use crate::transcript_reader::{last_lines_from, END_BYTES};

/// The name a line's file goes by on the wire: empty for the main transcript,
/// else the subagent file's own name (`agent-<id>.jsonl`).
pub const MAIN_FILE: &str = "";

/// Most text in one line piece. JSON can escape a byte to six (`\u0001`), so
/// even a worst-case piece stays well inside [`MAX_PEER_FRAME`].
pub const PIECE_BYTES: usize = 128 * 1024;

/// Most line text in one `transcript_lines` frame. The same bound as a
/// piece, for the same reason.
pub const FRAME_TEXT_BYTES: usize = PIECE_BYTES;

/// Longest line the viewing Mac will put back together. Anything longer is
/// dropped (and counted as received, so it is not asked for again).
pub const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;

/// How often the host looks for new lines. A reply shows on the other Mac
/// within this plus one round trip (the ticket asks for 1 s on a direct link).
const LINE_POLL: Duration = Duration::from_millis(100);

/// How often the host re-reads what the session wants, in line polls.
const STATUS_EVERY: u32 = 3;

/// Frames of lines sent per poll before the host looks at requests and the
/// session again, so a long first load does not hold up an Allow click.
const FRAMES_PER_POLL: usize = 16;

/// How long the host waits for `resume_from` after `watch_conversation`.
const RESUME_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the host waits for the foreground thread.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the host waits for a prompt to be typed and seen to start. The
/// foreground gives up at 30 s and answers; this only bounds a lost answer.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60);

// ── on the wire ──────────────────────────────────────────────────────────

// Owned by `dispatch::server`, next to `ScreenLookup`: what the foreground
// drain answers about this Mac's own sessions.
pub use crate::dispatch::server::{
    AnswerOutcome, ConversationCall, ConversationStatus, PanelAnswer, PanelFacts, SessionLook,
};

/// Where the viewing Mac is up to in one transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptCursor {
    /// Which transcript: Claude Code's session id, the main file's name.
    pub transcript: String,
    /// When the host started sending it (Unix ms). Subagent files last
    /// written before then are an earlier invocation's and are not sent —
    /// the same rule the local tailer applies when it is created.
    pub started_at_ms: u64,
    /// The position after the last line received, per file ([`MAIN_FILE`]
    /// or a subagent file's name). A file not listed starts at 0.
    pub files: BTreeMap<String, u64>,
}

/// One transcript line, or one piece of a long one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireLine {
    /// [`MAIN_FILE`] or a subagent file's name.
    pub file: String,
    /// The byte position just after this line in its file. Only meaningful
    /// on a line's last piece.
    pub end: u64,
    pub text: String,
    /// More of this line follows in the next piece for the same file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
    /// Who sent this prompt, when the host typed it and wrote that down: the
    /// line itself doesn't say. On the last piece.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<Sender>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ── host: reading the transcript ─────────────────────────────────────────

/// What one read found.
#[derive(Debug, PartialEq, Eq)]
pub enum Batch {
    /// New lines (possibly none), in order, long ones already in pieces.
    Lines(Vec<WireLine>),
    /// A file is shorter than where it was read to: it was rewritten, and
    /// the whole transcript must be sent again from the start.
    Rewritten,
}

/// The host's reader for one session's transcript: the main file and its
/// subagent files, each from where the viewing Mac is up to.
pub struct HostTranscript {
    id: String,
    started_at_ms: u64,
    main: RawTail,
    subagents_dir: PathBuf,
    /// Current subagent files by name; `None` for an earlier invocation's,
    /// which are not sent.
    subagents: BTreeMap<String, Option<RawTail>>,
    /// Where the viewing Mac said it was, for subagent files not seen yet.
    resume: BTreeMap<String, u64>,
    /// Who sent the prompts that this Mac typed.
    senders: Senders,
}

impl HostTranscript {
    /// Read `main` (Claude's `<session>.jsonl`), resuming from `cursor` when
    /// it is for this transcript. Returns the reader and whether it starts
    /// afresh (the viewing Mac must clear what it has).
    pub fn open(main: PathBuf, cursor: Option<&TranscriptCursor>) -> (Self, bool) {
        let id = main
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let subagents_dir = main.with_extension("").join("subagents");
        match cursor.filter(|c| c.transcript == id) {
            Some(c) => {
                let at = c.files.get(MAIN_FILE).copied().unwrap_or(0);
                let mut resume = c.files.clone();
                resume.remove(MAIN_FILE);
                (
                    Self {
                        id,
                        started_at_ms: c.started_at_ms,
                        main: RawTail::from(main, at),
                        subagents_dir,
                        subagents: BTreeMap::new(),
                        resume,
                        senders: Senders::default(),
                    },
                    false,
                )
            }
            None => (
                Self {
                    id,
                    started_at_ms: now_ms(),
                    main: RawTail::new(main),
                    subagents_dir,
                    subagents: BTreeMap::new(),
                    resume: BTreeMap::new(),
                    senders: Senders::default(),
                },
                true,
            ),
        }
    }

    /// Name the senders of prompts that this Mac typed.
    pub fn with_senders(mut self, senders: Senders) -> Self {
        self.senders = senders;
        self
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn started_at_ms(&self) -> u64 {
        self.started_at_ms
    }

    /// How long the main file is now.
    pub fn bytes(&self) -> Option<u64> {
        std::fs::metadata(self.main_path()).ok().map(|m| m.len())
    }

    /// The same transcript read again from the start (it was rewritten).
    pub fn restart(&self) -> Self {
        Self::open(self.main_path(), None).0
    }

    fn main_path(&self) -> PathBuf {
        self.subagents_dir
            .parent()
            .map(|p| p.with_extension("jsonl"))
            .unwrap_or_default()
    }

    /// Notice subagent files that appeared since the last read.
    fn discover(&mut self) {
        let Ok(entries) = std::fs::read_dir(&self.subagents_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()).map(String::from) else {
                continue;
            };
            if self.subagents.contains_key(&name) {
                continue;
            }
            // As the local tailer: a file last written before we started is
            // a previous invocation's. Unknown mtime counts as current.
            let current = entry
                .metadata()
                .and_then(|m| m.modified())
                .map(|t| {
                    t.duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0)
                        > self.started_at_ms
                })
                .unwrap_or(true);
            let tail = current.then(|| {
                let at = self.resume.get(&name).copied().unwrap_or(0);
                RawTail::from(path, at)
            });
            self.subagents.insert(name, tail);
        }
    }

    /// Read what was appended since the last read, up to about `budget`
    /// bytes, main file first, then each subagent file.
    pub fn read(&mut self, budget: u64) -> Batch {
        let mut lines = Vec::new();
        let main = self.main.read(budget);
        if main.restarted {
            return Batch::Rewritten;
        }
        let mut taken: u64 = 0;
        for line in main.lines {
            taken += line.text.len() as u64;
            push_main(&mut lines, line, &mut self.senders);
        }
        self.discover();
        for (name, tail) in self.subagents.iter_mut() {
            let Some(tail) = tail else { continue };
            if taken >= budget {
                break;
            }
            let read = tail.read(budget - taken);
            if read.restarted {
                return Batch::Rewritten;
            }
            for line in read.lines {
                taken += line.text.len() as u64;
                push_pieces(&mut lines, name, line.end, line.text);
            }
        }
        Batch::Lines(lines)
    }
}

/// Add a line of the main file, and who sent it when this Mac typed it.
fn push_main(out: &mut Vec<WireLine>, line: RawLine, senders: &mut Senders) {
    let prompt = Prompt::read(&line.text);
    let sender = prompt.and_then(|p| senders.claim(&p.text));
    push_pieces(out, MAIN_FILE, line.end, line.text);
    if let Some(last) = out.last_mut() {
        last.sender = sender;
    }
}

/// The last lines of a transcript. None when it is short enough to send whole
/// just as quickly.
fn end_of(main: PathBuf, mut senders: Senders) -> Vec<WireLine> {
    let mut lines = Vec::new();
    if let Some(from) = last_lines_from(&main, END_BYTES) {
        for line in RawTail::from(main, from).read(u64::MAX).lines {
            push_main(&mut lines, line, &mut senders);
        }
    }
    lines
}

/// Add `text` as one line, or as pieces of at most [`PIECE_BYTES`] when it
/// is longer, cut on character boundaries.
pub(super) fn push_pieces(out: &mut Vec<WireLine>, file: &str, end: u64, text: String) {
    if text.len() <= PIECE_BYTES {
        out.push(WireLine {
            file: file.to_string(),
            end,
            text,
            more: false,
            sender: None,
        });
        return;
    }
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let mut cut = rest.len().min(PIECE_BYTES);
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let (piece, tail) = rest.split_at(cut);
        out.push(WireLine {
            file: file.to_string(),
            end: if tail.is_empty() { end } else { 0 },
            text: piece.to_string(),
            more: !tail.is_empty(),
            sender: None,
        });
        rest = tail;
    }
}

/// Group lines into frames of at most [`FRAME_TEXT_BYTES`] of text each.
pub fn frames(lines: Vec<WireLine>) -> Vec<Vec<WireLine>> {
    let mut out: Vec<Vec<WireLine>> = Vec::new();
    let mut size = 0usize;
    for line in lines {
        let len = line.text.len();
        match out.last_mut() {
            Some(frame) if size + len <= FRAME_TEXT_BYTES => {
                size += len;
                frame.push(line);
            }
            _ => {
                size = len;
                out.push(vec![line]);
            }
        }
    }
    out
}

// ── viewer: putting lines back together ──────────────────────────────────

/// What the viewing Mac's conversation view should do next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Feed {
    /// Start again: forget every line shown so far.
    Clear,
    /// The end of a long transcript, to show until the lines that follow,
    /// which start from the beginning, have reached `read_to`.
    End { lines: Vec<Feed>, read_to: u64 },
    /// One complete line from `file`, and who sent it when the host knows.
    Line {
        file: String,
        /// The position after it in its file.
        end: u64,
        text: String,
        sender: Option<Sender>,
    },
}

/// The viewing Mac's record of where it is up to, and pieces of a line
/// still arriving. Lives as long as the view, across reconnects.
#[derive(Debug, Default)]
pub struct ViewerTranscript {
    cursor: Option<TranscriptCursor>,
    partial: HashMap<String, String>,
    /// A line too long to keep is being skipped until its last piece.
    skipping: HashMap<String, bool>,
}

impl ViewerTranscript {
    /// What to send in `resume_from`.
    pub fn resume(&self) -> Option<TranscriptCursor> {
        self.cursor.clone()
    }

    /// How far into the main file the lines received go.
    pub fn main_bytes(&self) -> u64 {
        let files = self.cursor.as_ref().map(|c| &c.files);
        files.and_then(|f| f.get(MAIN_FILE)).copied().unwrap_or(0)
    }

    /// The host opened (or reopened) the stream. A line half-received
    /// before is sent again whole, so its pieces are dropped.
    pub fn open(&mut self, transcript: &str, started_at_ms: u64, fresh: bool) -> Vec<Feed> {
        self.partial.clear();
        self.skipping.clear();
        let same = self
            .cursor
            .as_ref()
            .is_some_and(|c| c.transcript == transcript);
        if fresh || !same {
            self.cursor = Some(TranscriptCursor {
                transcript: transcript.to_string(),
                started_at_ms,
                files: BTreeMap::new(),
            });
            return vec![Feed::Clear];
        }
        Vec::new()
    }

    /// The transcript changed under the host: start again.
    pub fn reset(&mut self, transcript: &str, started_at_ms: u64) -> Vec<Feed> {
        self.open(transcript, started_at_ms, true)
    }

    /// Lines from the host, in order. Returns the complete ones to show.
    ///
    /// A line at or before a file's recorded position was already received
    /// and is dropped: whatever the host sends, a line is shown at most once.
    pub fn lines(&mut self, lines: Vec<WireLine>) -> Vec<Feed> {
        let mut out = Vec::new();
        let Some(cursor) = self.cursor.as_mut() else {
            return out; // lines before an open: protocol error, ignore
        };
        for line in lines {
            if self.skipping.get(&line.file).copied().unwrap_or(false) {
                if !line.more {
                    self.skipping.remove(&line.file);
                    cursor.files.insert(line.file, line.end);
                }
                continue;
            }
            let buf = self.partial.entry(line.file.clone()).or_default();
            if buf.len() + line.text.len() > MAX_LINE_BYTES {
                tracing::warn!(
                    "remote: a transcript line over {MAX_LINE_BYTES} bytes was left out"
                );
                buf.clear();
                if line.more {
                    self.skipping.insert(line.file, true);
                } else {
                    cursor.files.insert(line.file, line.end);
                }
                continue;
            }
            buf.push_str(&line.text);
            if line.more {
                continue;
            }
            let text = std::mem::take(buf);
            let seen = cursor.files.get(&line.file).copied().unwrap_or(0);
            if line.end <= seen {
                continue; // already shown
            }
            cursor.files.insert(line.file.clone(), line.end);
            out.push(Feed::Line {
                file: line.file,
                end: line.end,
                text,
                sender: line.sender,
            });
        }
        out
    }
}

// ── host: finding the session ────────────────────────────────────────────

/// The session side of a conversation stream. Production asks the
/// foreground thread; tests serve sessions from a map.
#[async_trait]
pub trait ConversationSource: Send + Sync {
    /// `Ok(None)` when there is no such session.
    async fn look(&self, session_id: &str) -> Result<Option<SessionLook>>;

    /// Answer the permission prompt `prompt_id`, if the session is still
    /// waiting on it.
    async fn answer(&self, session_id: &str, prompt_id: u64, allow: bool) -> Result<AnswerOutcome>;

    /// Type `text` into the session and submit it, as a person would.
    async fn prompt(&self, session_id: &str, text: String) -> Result<Response>;

    /// What the side panel shows. `Ok(None)` when there is no such session.
    async fn panel(&self, session_id: &str) -> Result<Option<PanelFacts>>;

    /// Take an answer given in the side panel, if the session still waits
    /// for it.
    async fn answer_panel(&self, session_id: &str, answer: PanelAnswer) -> Result<AnswerOutcome>;
}

/// No sessions at all (fixtures).
#[cfg(test)]
pub struct NoConversations;

#[cfg(test)]
#[async_trait]
impl ConversationSource for NoConversations {
    async fn look(&self, _: &str) -> Result<Option<SessionLook>> {
        Ok(None)
    }
    async fn answer(&self, _: &str, _: u64, _: bool) -> Result<AnswerOutcome> {
        Ok(AnswerOutcome::Gone)
    }
    async fn prompt(&self, _: &str, _: String) -> Result<Response> {
        Err(AlleleError::Remote("no sessions".into()))
    }
    async fn panel(&self, _: &str) -> Result<Option<PanelFacts>> {
        Ok(None)
    }
    async fn answer_panel(&self, _: &str, _: PanelAnswer) -> Result<AnswerOutcome> {
        Ok(AnswerOutcome::Gone)
    }
}

/// The production [`ConversationSource`]: the foreground drain.
pub struct ConversationQueue {
    tx: std::sync::mpsc::Sender<ConversationCall>,
}

impl ConversationQueue {
    pub fn new(tx: std::sync::mpsc::Sender<ConversationCall>) -> Self {
        Self { tx }
    }

    async fn ask<T: Send + 'static>(
        &self,
        wait: Duration,
        call: impl FnOnce(std::sync::mpsc::Sender<T>) -> ConversationCall + Send + 'static,
    ) -> Result<T> {
        let tx = self.tx.clone();
        let busy = || AlleleError::Remote("the other Mac is busy; try again".into());
        tokio::task::spawn_blocking(move || {
            let (reply, answer) = std::sync::mpsc::channel();
            tx.send(call(reply)).map_err(|_| busy())?;
            answer.recv_timeout(wait).map_err(|_| busy())
        })
        .await
        .map_err(|_| busy())?
    }
}

#[async_trait]
impl ConversationSource for ConversationQueue {
    async fn look(&self, session_id: &str) -> Result<Option<SessionLook>> {
        let session_id = session_id.to_string();
        self.ask(LOOKUP_TIMEOUT, move |reply| ConversationCall::Look {
            session_id,
            reply,
        })
        .await
    }

    async fn answer(&self, session_id: &str, prompt_id: u64, allow: bool) -> Result<AnswerOutcome> {
        let session_id = session_id.to_string();
        self.ask(LOOKUP_TIMEOUT, move |reply| ConversationCall::Answer {
            session_id,
            prompt_id,
            allow,
            reply,
        })
        .await
    }

    async fn prompt(&self, session_id: &str, text: String) -> Result<Response> {
        let session_id = session_id.to_string();
        self.ask(PROMPT_TIMEOUT, move |reply| ConversationCall::Prompt {
            session_id,
            text,
            reply,
        })
        .await
    }

    async fn panel(&self, session_id: &str) -> Result<Option<PanelFacts>> {
        let session_id = session_id.to_string();
        self.ask(LOOKUP_TIMEOUT, move |reply| ConversationCall::Panel {
            session_id,
            reply,
        })
        .await
    }

    async fn answer_panel(&self, session_id: &str, answer: PanelAnswer) -> Result<AnswerOutcome> {
        let session_id = session_id.to_string();
        self.ask(LOOKUP_TIMEOUT, move |reply| ConversationCall::AnswerPanel {
            session_id,
            answer,
            reply,
        })
        .await
    }
}

// ── host: the stream ─────────────────────────────────────────────────────

/// Serve a conversation stream whose first frame, `watch_conversation
/// {session_id}`, has been read.
pub async fn serve(
    conn: &Arc<dyn PeerConnection>,
    mut stream: PeerStream,
    session_id: String,
    registry: &PeerRegistry,
    source: Arc<dyn ConversationSource>,
) {
    let peer = conn.remote_id();
    let (resume, end_first) = match timeout(
        RESUME_TIMEOUT,
        read_frame_within(&mut stream.recv, MAX_PEER_FRAME),
    )
    .await
    {
        Ok(Ok(Frame::ResumeFrom { cursor, end_first })) => (cursor, end_first),
        _ => {
            tracing::debug!("{} watched a conversation and sent no resume", peer.short());
            return;
        }
    };
    let viewable = || {
        registry
            .permissions(peer)
            .is_some_and(|p| allows(p, Need::View))
    };
    tracing::info!(
        "remote: {} watch conversation {} {}",
        peer.short(),
        session_id,
        if viewable() {
            "allowed"
        } else {
            "refused: needs view"
        }
    );
    let refuse = |code: ErrorCode, message: &str| Frame::ConversationRefused {
        code,
        message: message.to_string(),
    };
    if !viewable() {
        let _ = write_frame(
            &mut stream.send,
            &refuse(
                ErrorCode::PermissionDenied,
                "seeing a session needs view permission; grant it to this Mac in the other \
                 Mac's Settings → Machines",
            ),
        )
        .await;
        let _ = stream.send.shutdown().await;
        return;
    }
    let look = match source.look(&session_id).await {
        Ok(Some(look)) => look,
        Ok(None) => {
            let message = format!("no session with id {session_id}");
            let _ = write_frame(
                &mut stream.send,
                &refuse(ErrorCode::SessionNotFound, &message),
            )
            .await;
            let _ = stream.send.shutdown().await;
            return;
        }
        Err(e) => {
            let _ = write_frame(
                &mut stream.send,
                &refuse(ErrorCode::Internal, &e.to_string()),
            )
            .await;
            let _ = stream.send.shutdown().await;
            return;
        }
    };
    if let Some(end) = Watch::new(peer, session_id, registry.clone(), source)
        .run(stream, look, resume, end_first)
        .await
    {
        tracing::debug!(
            "remote: conversation stream to {} ended: {end}",
            peer.short()
        );
    }
}

struct Watch {
    peer: super::transport::PeerId,
    session_id: String,
    registry: PeerRegistry,
    source: Arc<dyn ConversationSource>,
}

impl Watch {
    fn new(
        peer: super::transport::PeerId,
        session_id: String,
        registry: PeerRegistry,
        source: Arc<dyn ConversationSource>,
    ) -> Self {
        Self {
            peer,
            session_id,
            registry,
            source,
        }
    }

    fn permitted(&self, need: Need) -> bool {
        self.registry
            .permissions(self.peer)
            .is_some_and(|p| allows(p, need))
    }

    /// Run until the client hangs up, the session ends or `view` goes.
    /// Returns why it stopped.
    async fn run(
        self,
        stream: PeerStream,
        look: SessionLook,
        resume: Option<TranscriptCursor>,
        end_first: bool,
    ) -> Option<String> {
        let PeerStream { mut send, recv } = stream;
        let (mut reader, fresh) = self.open_transcript(look.transcript.clone(), resume.as_ref());
        let open = Frame::ConversationOpen {
            transcript: reader
                .as_ref()
                .map(|r| r.id().to_string())
                .unwrap_or_default(),
            agent: look.agent,
            started_at_ms: reader.as_ref().map(|r| r.started_at_ms()).unwrap_or(0),
            fresh,
            panel: true,
            bytes: reader.as_ref().and_then(HostTranscript::bytes),
            files: true,
            fetch: true,
        };
        write_frame(&mut send, &open).await.ok()?;
        let mut status = look.status;
        let mut transcript = look.transcript;
        write_frame(
            &mut send,
            &Frame::ConversationStatus {
                status: status.clone(),
            },
        )
        .await
        .ok()?;

        if let Some(main) = reader.as_ref().filter(|_| fresh && end_first) {
            let main = main.main_path();
            let senders = Senders::of(&self.session_id);
            let end = tokio::task::spawn_blocking(move || end_of(main, senders)).await;
            let mut frames = frames(end.ok()?).into_iter().peekable();
            while let Some(lines) = frames.next() {
                let last = frames.peek().is_none();
                write_frame(&mut send, &Frame::TranscriptEnd { lines, last })
                    .await
                    .ok()?;
            }
        }

        // Requests from the client, read in a task of their own so the
        // (not cancel-safe) frame read stays out of the select below.
        let (requests_tx, mut requests) = mpsc::channel::<Frame>(4);
        let _reader = AbortOnDrop(tokio::spawn(async move {
            let mut recv = recv;
            while let Ok(frame) = read_frame_within(&mut recv, MAX_PEER_FRAME).await {
                if matches!(
                    frame,
                    Frame::AnswerPermission { .. }
                        | Frame::SendPrompt { .. }
                        | Frame::SendFile { .. }
                        | Frame::RequestFile { .. }
                        | Frame::WatchPanel { .. }
                        | Frame::AnswerPanel { .. }
                ) && requests_tx.send(frame).await.is_err()
                {
                    return;
                }
            }
        }));
        // A prompt waits seconds to see the session start on it; lines keep
        // flowing meanwhile, and its answer comes back through here.
        let (sent_tx, mut sent) = mpsc::channel::<Response>(1);
        let mut prompting: Option<AbortOnDrop> = None;
        let mut inbox = Inbox::new(&self.session_id);
        // A file the client asked for, by the id it gave, read in a task of
        // its own. One piece waits here at most.
        let (pieces_tx, mut pieces) = mpsc::channel::<Frame>(1);
        let mut fetching: Option<(String, AbortOnDrop)> = None;
        let no_file = |id| Frame::FileRefused {
            id,
            message: "this Mac has no control of its sessions".into(),
        };

        let mut tick = interval(LINE_POLL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut polls: u32 = 0;
        // What the client's side panel shows, while it is on screen.
        let mut panel_on = false;
        let mut panel: Option<PanelFacts> = None;
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                request = requests.recv() => match request? { // `None`: the client hung up
                    Frame::AnswerPermission { prompt_id, allow } => {
                        let outcome = self.answer(prompt_id, allow).await;
                        write_frame(&mut send, &Frame::PermissionAnswered { prompt_id, outcome })
                            .await
                            .ok()?;
                        // Show the answer's effect at once rather than next poll.
                        polls = STATUS_EVERY - 1;
                    }
                    // Without control there is nothing to keep it for.
                    Frame::SendFile { .. } if !self.permitted(Need::Control) => inbox.clear(),
                    Frame::SendFile { piece } => inbox.take(piece),
                    Frame::SendPrompt { text, files } => {
                        if prompting.as_ref().is_some_and(|t| !t.0.is_finished()) {
                            inbox.clear();
                            let busy = Response::Error {
                                code: ErrorCode::SessionBusy,
                                message: "a prompt from this Mac is still being sent".into(),
                            };
                            write_frame(&mut send, &Frame::PromptSent { result: busy }).await.ok()?;
                        } else {
                            let message = inbox.message(text, &files);
                            prompting = Some(self.prompt(message, sent_tx.clone()));
                        }
                    }
                    Frame::RequestFile { id, path: _ } if !self.permitted(Need::Control) => {
                        write_frame(&mut send, &no_file(id)).await.ok()?;
                    }
                    Frame::RequestFile { id, path } => {
                        tracing::info!("remote: {} opens {path}", self.peer.short());
                        let (root, out) = (look.root.clone(), pieces_tx.clone());
                        let task = super::fetch::answer(id.clone(), path, root, out);
                        fetching = Some((id, AbortOnDrop(tokio::spawn(task))));
                    }
                    Frame::WatchPanel { on } => {
                        panel_on = on;
                        // Sent whole when it comes back on screen.
                        panel = None;
                        polls = STATUS_EVERY - 1;
                    }
                    Frame::AnswerPanel { answer } => {
                        let outcome = self.answer_panel(answer).await;
                        write_frame(&mut send, &Frame::PanelAnswered { outcome }).await.ok()?;
                        polls = STATUS_EVERY - 1;
                    }
                    _ => {}
                },
                Some(piece) = pieces.recv() => {
                    if self.permitted(Need::Control) {
                        write_frame(&mut send, &piece).await.ok()?;
                    } else if let Some((id, _)) = fetching.take() {
                        write_frame(&mut send, &no_file(id)).await.ok()?;
                    }
                }
                Some(result) = sent.recv() => {
                    write_frame(&mut send, &Frame::PromptSent { result }).await.ok()?;
                    polls = STATUS_EVERY - 1;
                }
            }
            if !self.permitted(Need::View) {
                let refused = Frame::ConversationRefused {
                    code: ErrorCode::PermissionDenied,
                    message: "this Mac no longer has view permission".into(),
                };
                let _ = write_frame(&mut send, &refused).await;
                return Some("view revoked".into());
            }

            polls += 1;
            if polls >= STATUS_EVERY {
                polls = 0;
                let look = match self.source.look(&self.session_id).await {
                    Ok(Some(look)) => look,
                    Ok(None) => {
                        let ended = Frame::ConversationRefused {
                            code: ErrorCode::SessionNotFound,
                            message: "the session has ended".into(),
                        };
                        let _ = write_frame(&mut send, &ended).await;
                        return Some("session ended".into());
                    }
                    // Busy foreground: try again next time.
                    Err(_) => continue,
                };
                if look.transcript != transcript {
                    // A `/clear`: a new transcript file. Start again on it.
                    transcript = look.transcript.clone();
                    reader = self.open_transcript(transcript.clone(), None).0;
                    let reset = Frame::TranscriptReset {
                        transcript: reader
                            .as_ref()
                            .map(|r| r.id().to_string())
                            .unwrap_or_default(),
                        started_at_ms: reader.as_ref().map(|r| r.started_at_ms()).unwrap_or(0),
                    };
                    write_frame(&mut send, &reset).await.ok()?;
                }
                if look.status != status {
                    status = look.status;
                    write_frame(
                        &mut send,
                        &Frame::ConversationStatus {
                            status: status.clone(),
                        },
                    )
                    .await
                    .ok()?;
                }
                // A busy foreground, or no session: the look says so next.
                let now = match panel_on {
                    true => self.source.panel(&self.session_id).await.ok().flatten(),
                    false => None,
                };
                if now.is_some() && now != panel {
                    panel = now.clone();
                    let frame = now.map(|panel| Frame::ConversationPanel { panel });
                    // One too large to send must not end the conversation.
                    match frame.as_ref().map(encode) {
                        Some(Ok(body)) => write_body(&mut send, &body).await.ok()?,
                        Some(Err(e)) => tracing::warn!("remote: panel not sent: {e}"),
                        None => {}
                    }
                }
            }

            for _ in 0..FRAMES_PER_POLL {
                let Some(r) = reader.take() else { break };
                let (r, batch) = tokio::task::spawn_blocking(move || {
                    let mut r = r;
                    let batch = r.read(FRAME_TEXT_BYTES as u64);
                    (r, batch)
                })
                .await
                .ok()?;
                match batch {
                    Batch::Rewritten => {
                        let fresh = r.restart().with_senders(Senders::of(&self.session_id));
                        let reset = Frame::TranscriptReset {
                            transcript: fresh.id().to_string(),
                            started_at_ms: fresh.started_at_ms(),
                        };
                        reader = Some(fresh);
                        write_frame(&mut send, &reset).await.ok()?;
                    }
                    Batch::Lines(lines) if lines.is_empty() => {
                        reader = Some(r);
                        break;
                    }
                    Batch::Lines(lines) => {
                        reader = Some(r);
                        for lines in frames(lines) {
                            write_frame(&mut send, &Frame::TranscriptLines { lines })
                                .await
                                .ok()?;
                        }
                    }
                }
            }
        }
    }

    /// A prompt from the client: needs `control`, read now. Runs on a task
    /// of its own, answering on `done`.
    fn prompt(
        &self,
        message: std::result::Result<(String, Vec<PathBuf>), String>,
        done: mpsc::Sender<Response>,
    ) -> AbortOnDrop {
        let permitted = self.permitted(Need::Control);
        tracing::info!(
            "remote: {} prompt for {} {}",
            self.peer.short(),
            self.session_id,
            if permitted {
                "allowed"
            } else {
                "refused: needs control"
            }
        );
        let source = Arc::clone(&self.source);
        let session_id = self.session_id.clone();
        AbortOnDrop(tokio::spawn(async move {
            let error = |code, message| Response::Error { code, message };
            let result = match message {
                _ if !permitted => {
                    let why = "sending a prompt needs control permission";
                    error(ErrorCode::PermissionDenied, why.into())
                }
                Err(why) => error(ErrorCode::BadRequest, why),
                Ok((text, files)) => {
                    let result = source.prompt(&session_id, text).await;
                    let result =
                        result.unwrap_or_else(|e| error(ErrorCode::Internal, e.to_string()));
                    // Refused, it was not typed, and is sent anew if it is
                    // tried again. With the others the session may have it.
                    let refused = matches!(
                        &result,
                        Response::Error { code, .. }
                            if !matches!(code, ErrorCode::PromptDeliveryUnconfirmed | ErrorCode::Internal)
                    );
                    if refused {
                        super::files::remove(&files);
                    }
                    result
                }
            };
            let _ = done.send(result).await;
        }))
    }

    /// Allow or Deny from the client: needs `control`, read now; the host
    /// side decides whether it is still that prompt.
    async fn answer(&self, prompt_id: u64, allow: bool) -> AnswerOutcome {
        let permitted = self.permitted(Need::Control);
        let outcome = if permitted {
            self.source
                .answer(&self.session_id, prompt_id, allow)
                .await
                .unwrap_or(AnswerOutcome::Stale)
        } else {
            AnswerOutcome::NeedsControl
        };
        tracing::info!(
            "remote: {} {} prompt {} of {}: {:?}",
            self.peer.short(),
            if allow { "allowed" } else { "denied" },
            prompt_id,
            self.session_id,
            outcome
        );
        outcome
    }

    /// An answer given in the client's side panel: needs `control`, read
    /// now, like every other answer.
    async fn answer_panel(&self, answer: PanelAnswer) -> AnswerOutcome {
        let outcome = if self.permitted(Need::Control) {
            let taken = self.source.answer_panel(&self.session_id, answer).await;
            taken.unwrap_or(AnswerOutcome::Stale)
        } else {
            AnswerOutcome::NeedsControl
        };
        tracing::info!(
            "remote: {} answered in the panel of {}: {:?}",
            self.peer.short(),
            self.session_id,
            outcome
        );
        outcome
    }

    fn open_transcript(
        &self,
        path: Option<PathBuf>,
        cursor: Option<&TranscriptCursor>,
    ) -> (Option<HostTranscript>, bool) {
        match path {
            Some(path) => {
                let (r, fresh) = HostTranscript::open(path, cursor);
                let senders = Senders::of(&self.session_id);
                (Some(r.with_senders(senders)), fresh)
            }
            None => (None, true),
        }
    }
}
