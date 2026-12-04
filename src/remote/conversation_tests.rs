//! Conversation streams (DEV-1272): the host's transcript reader, the viewing
//! Mac's record of where it is up to, and the stream end to end over the
//! in-memory network with the real gate and listener.
//!
//! | criterion | test |
//! | -- | -- |
//! | every new frame survives JSON both ways | `every_conversation_frame_round_trips_through_json` |
//! | only complete lines are sent | `a_line_still_being_written_is_not_sent` |
//! | a long line is sent in pieces and put back together | `a_long_line_crosses_in_pieces_and_is_put_back_whole` |
//! | pieces are cut on character boundaries | `pieces_never_split_a_character` |
//! | a line already received is never shown twice | `a_line_at_or_before_the_recorded_position_is_dropped` |
//! | a line too long to keep is left out, the rest flow | `a_line_over_the_cap_is_left_out_and_the_next_one_shows` |
//! | a peer without `view` is refused | `a_peer_without_view_is_refused` |
//! | an unknown session is refused with its own code | `an_unknown_session_is_refused_with_session_not_found` |
//! | the stream opens with the conversation so far | `the_stream_sends_the_conversation_so_far_then_what_is_appended` |
//! | a resumed stream has no gap and no duplicate | `a_dropped_link_resumes_with_no_gap_and_no_duplicate` |
//! | a cursor for another transcript starts afresh | `a_cursor_for_another_transcript_starts_afresh` |
//! | a rewritten file starts the conversation again | `a_rewritten_transcript_is_sent_again_from_the_start` |
//! | a new transcript (`/clear`) starts it again | `a_new_transcript_resets_the_conversation` |
//! | the status follows the session | `the_status_is_sent_again_when_it_changes` |
//! | Allow answers the prompt it names | `allow_answers_the_prompt_it_names` |
//! | an out-of-date Allow is refused | `an_out_of_date_allow_is_refused_and_nothing_is_answered` |
//! | Allow without `control` is refused | `allow_from_a_view_only_mac_is_refused` |
//! | a prompt with `control` arrives once | `a_prompt_with_control_arrives_once` |
//! | a prompt without `control` is refused | `a_prompt_from_a_view_only_mac_is_refused_and_never_typed` |
//! | the host refuses a prompt while blocked | `a_prompt_while_blocked_is_refused_by_the_host` |

#![cfg(test)]

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::time::timeout;

use super::conversation::*;
use crate::catch_up::facts::{CatchUpFacts, TerminalAsk, WantsNow};
use crate::dispatch::protocol::{ErrorCode, InterruptedSession, Request, Response, SessionState};
use crate::errors::Result;
use crate::remote::control::{ControlContext, HostName, RemoteDispatch};
use crate::remote::listener::{self, Gate};
use crate::remote::pairing::HostPairing;
use crate::remote::peers::{PeerPermissions, TrustedPeer};
use crate::remote::registry::PeerRegistry;
use crate::remote::screen::ScreenSource;
use crate::remote::testing::{MemNet, MemTransport};
use crate::remote::transport::{PeerConnection, PeerStream, PeerTransport};
use crate::remote::viewers::Viewers;
use crate::remote::wire::{
    read_frame_within, write_frame, Frame, MAX_PEER_FRAME, PROTOCOL_VERSION,
};
use crate::repositories::fakes::InMemoryPeersRepository;
use crate::settings::AgentKind;
use crate::terminal::mirror::MirrorTerm;

const WAIT: Duration = Duration::from_secs(5);

// ── the transcript on disk ───────────────────────────────────────────────

fn transcript(dir: &Path, id: &str) -> PathBuf {
    let path = dir.join(format!("{id}.jsonl"));
    std::fs::File::create(&path).unwrap();
    path
}

fn append(path: &Path, text: &str) {
    let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    f.write_all(text.as_bytes()).unwrap();
}

fn line(n: u32) -> String {
    format!("{{\"n\":{n}}}")
}

fn shown(feed: &[Feed]) -> Vec<String> {
    feed.iter()
        .filter_map(|f| match f {
            Feed::Line { text, .. } => Some(text.clone()),
            Feed::Clear => None,
        })
        .collect()
}

fn read_all(reader: &mut HostTranscript) -> Vec<WireLine> {
    match reader.read(u64::MAX / 2) {
        Batch::Lines(lines) => lines,
        Batch::Rewritten => panic!("unexpected rewrite"),
    }
}

// ── wire ─────────────────────────────────────────────────────────────────

#[test]
fn every_conversation_frame_round_trips_through_json() {
    let cursor = TranscriptCursor {
        transcript: "abc".into(),
        started_at_ms: 42,
        files: BTreeMap::from([(MAIN_FILE.to_string(), 10), ("agent-x.jsonl".into(), 3)]),
    };
    let status = ConversationStatus {
        facts: CatchUpFacts {
            away_secs: None,
            prompt: None,
            changes: None,
            wants: WantsNow::Permission {
                tool: "Bash".into(),
                purpose: "run a command".into(),
                target: Some("cargo test".into()),
            },
        },
        prompt_id: Some(7),
    };
    let frames = vec![
        Frame::WatchConversation {
            session_id: "s-1".into(),
        },
        Frame::ResumeFrom { cursor: None },
        Frame::ResumeFrom {
            cursor: Some(cursor),
        },
        Frame::ConversationOpen {
            transcript: "abc".into(),
            agent: AgentKind::Claude,
            started_at_ms: 42,
            fresh: true,
        },
        Frame::ConversationStatus { status },
        Frame::TranscriptLines {
            lines: vec![
                WireLine {
                    file: MAIN_FILE.into(),
                    end: 0,
                    text: "half".into(),
                    more: true,
                },
                WireLine {
                    file: MAIN_FILE.into(),
                    end: 9,
                    text: " a line".into(),
                    more: false,
                },
            ],
        },
        Frame::TranscriptReset {
            transcript: "def".into(),
            started_at_ms: 43,
        },
        Frame::ConversationRefused {
            code: ErrorCode::PermissionDenied,
            message: "no".into(),
        },
        Frame::AnswerPermission {
            prompt_id: 7,
            allow: false,
        },
        Frame::PermissionAnswered {
            prompt_id: 7,
            outcome: AnswerOutcome::Stale,
        },
        Frame::SendPrompt {
            text: "go on".into(),
        },
        Frame::PromptSent {
            result: prompted("s-1"),
        },
    ];
    for frame in frames {
        let json = serde_json::to_string(&frame).unwrap();
        let back: Frame = serde_json::from_str(&json).unwrap();
        assert_eq!(back, frame, "{json}");
    }
}

#[test]
fn the_first_frame_of_a_conversation_stream_fits_the_stranger_limit() {
    let watch = Frame::WatchConversation {
        session_id: "x".repeat(64),
    };
    assert!(serde_json::to_vec(&watch).unwrap().len() < crate::remote::wire::MAX_FRAME);
}

// ── host reader and viewer record ────────────────────────────────────────

#[test]
fn a_line_still_being_written_is_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let path = transcript(dir.path(), "abc");
    append(&path, &format!("{}\n{{\"n\":2", line(1)));
    let (mut reader, fresh) = HostTranscript::open(path.clone(), None);
    assert!(fresh);
    let lines = read_all(&mut reader);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].text, line(1));

    append(&path, "}\n");
    let lines = read_all(&mut reader);
    assert_eq!(lines.len(), 1, "the rest of the line, once, whole");
    assert_eq!(lines[0].text, line(2));
}

#[test]
fn a_long_line_crosses_in_pieces_and_is_put_back_whole() {
    let dir = tempfile::tempdir().unwrap();
    let path = transcript(dir.path(), "abc");
    let long = format!("{{\"text\":\"{}\"}}", "é".repeat(PIECE_BYTES));
    append(&path, &format!("{long}\n{}\n", line(2)));
    let (mut reader, _) = HostTranscript::open(path, None);
    let lines = read_all(&mut reader);
    assert!(lines.len() > 2, "the long line went in pieces");
    assert!(lines.iter().all(|l| l.text.len() <= PIECE_BYTES));
    for frame in frames(lines.clone()) {
        let size: usize = frame.iter().map(|l| l.text.len()).sum();
        assert!(size <= FRAME_TEXT_BYTES || frame.len() == 1);
    }

    let mut viewer = ViewerTranscript::default();
    viewer.open("abc", 1, true);
    let feed = viewer.lines(lines);
    assert_eq!(shown(&feed), vec![long, line(2)]);
}

#[test]
fn pieces_never_split_a_character() {
    let mut out = Vec::new();
    // A three-byte character straddling the cut.
    let text = format!("{}€€€", "a".repeat(PIECE_BYTES - 1));
    push_pieces(&mut out, MAIN_FILE, 99, text.clone());
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].text.len(), PIECE_BYTES - 1);
    assert!(out[0].more && !out[1].more);
    assert_eq!(out[1].end, 99);
    assert_eq!(format!("{}{}", out[0].text, out[1].text), text);
}

#[test]
fn a_line_at_or_before_the_recorded_position_is_dropped() {
    let mut viewer = ViewerTranscript::default();
    viewer.open("abc", 1, true);
    let wire = |end: u64, text: &str| WireLine {
        file: MAIN_FILE.into(),
        end,
        text: text.into(),
        more: false,
    };
    let feed = viewer.lines(vec![wire(10, "one"), wire(20, "two")]);
    assert_eq!(shown(&feed), vec!["one", "two"]);
    // The host sends some of them again (a resume from an older position).
    let feed = viewer.lines(vec![wire(10, "one"), wire(20, "two"), wire(30, "three")]);
    assert_eq!(shown(&feed), vec!["three"]);
    assert_eq!(viewer.resume().unwrap().files[MAIN_FILE], 30);
}

#[test]
fn a_line_over_the_cap_is_left_out_and_the_next_one_shows() {
    let mut viewer = ViewerTranscript::default();
    viewer.open("abc", 1, true);
    let piece = "x".repeat(PIECE_BYTES);
    let pieces = MAX_LINE_BYTES / PIECE_BYTES + 1;
    for i in 0..pieces {
        let feed = viewer.lines(vec![WireLine {
            file: MAIN_FILE.into(),
            end: 0,
            text: piece.clone(),
            more: true,
        }]);
        assert!(feed.is_empty(), "piece {i}");
    }
    let feed = viewer.lines(vec![
        WireLine {
            file: MAIN_FILE.into(),
            end: 1_000,
            text: "tail".into(),
            more: false,
        },
        WireLine {
            file: MAIN_FILE.into(),
            end: 1_010,
            text: line(2),
            more: false,
        },
    ]);
    assert_eq!(shown(&feed), vec![line(2)]);
    assert_eq!(viewer.resume().unwrap().files[MAIN_FILE], 1_010);
}

// ── the stream, end to end ───────────────────────────────────────────────

fn prompted(session_id: &str) -> Response {
    Response::Prompted {
        session: InterruptedSession {
            session_id: session_id.into(),
            name: "fix the build".into(),
            was_state: SessionState::ResponseReady,
            now_state: SessionState::Running,
        },
    }
}

fn status(wants: WantsNow, prompt_id: Option<u64>) -> ConversationStatus {
    ConversationStatus {
        facts: CatchUpFacts {
            away_secs: None,
            prompt: None,
            changes: None,
            wants,
        },
        prompt_id,
    }
}

fn finished() -> WantsNow {
    WantsNow::Nothing { finished_at: None }
}

fn permission() -> WantsNow {
    WantsNow::Permission {
        tool: "Bash".into(),
        purpose: "run a command".into(),
        target: Some("cargo test".into()),
    }
}

/// Sessions by id, as the host app would hold them, with every answer and
/// prompt that reached them.
#[derive(Default)]
struct Sessions {
    looks: Mutex<HashMap<String, SessionLook>>,
    answered: Mutex<Vec<(String, u64, bool)>>,
    prompted: Mutex<Vec<(String, String)>>,
}

impl Sessions {
    fn set_status(&self, session_id: &str, status: ConversationStatus) {
        self.looks
            .lock()
            .unwrap()
            .get_mut(session_id)
            .unwrap()
            .status = status;
    }

    fn set_transcript(&self, session_id: &str, path: PathBuf) {
        self.looks
            .lock()
            .unwrap()
            .get_mut(session_id)
            .unwrap()
            .transcript = Some(path);
    }
}

#[async_trait]
impl ConversationSource for Sessions {
    async fn look(&self, session_id: &str) -> Result<Option<SessionLook>> {
        Ok(self.looks.lock().unwrap().get(session_id).cloned())
    }

    /// As the app does: only the prompt it is waiting on now.
    async fn answer(&self, session_id: &str, prompt_id: u64, allow: bool) -> Result<AnswerOutcome> {
        let mut looks = self.looks.lock().unwrap();
        let Some(look) = looks.get_mut(session_id) else {
            return Ok(AnswerOutcome::Gone);
        };
        if look.status.prompt_id != Some(prompt_id) {
            return Ok(AnswerOutcome::Stale);
        }
        self.answered
            .lock()
            .unwrap()
            .push((session_id.into(), prompt_id, allow));
        look.status = status(
            WantsNow::Working {
                activity: None,
                since: 0,
            },
            None,
        );
        Ok(AnswerOutcome::Answered)
    }

    /// As `sessions_prompt` does: nothing typed while it is blocked.
    async fn prompt(&self, session_id: &str, text: String) -> Result<Response> {
        let wants = self
            .looks
            .lock()
            .unwrap()
            .get(session_id)
            .map(|l| l.status.facts.wants.clone());
        match wants {
            Some(WantsNow::Permission { .. } | WantsNow::TerminalOnly { .. }) => {
                Ok(Response::Error {
                    code: ErrorCode::SessionAwaitingPerson,
                    message: "waiting on a person".into(),
                })
            }
            Some(_) => {
                self.prompted
                    .lock()
                    .unwrap()
                    .push((session_id.into(), text));
                Ok(prompted(session_id))
            }
            None => Ok(crate::dispatch::protocol::no_such_session(session_id)),
        }
    }
}

struct NoScreens;

#[async_trait]
impl ScreenSource for NoScreens {
    async fn find(&self, _: &str) -> Result<Option<Arc<dyn MirrorTerm>>> {
        Ok(None)
    }
}

struct NoRequests;

#[async_trait]
impl RemoteDispatch for NoRequests {
    async fn call(&self, _: Request) -> Response {
        Response::Sessions { sessions: vec![] }
    }
}

struct Host {
    t: Arc<MemTransport>,
    registry: PeerRegistry,
    sessions: Arc<Sessions>,
    dir: tempfile::TempDir,
    /// The one session's transcript, `s-1` → `abc.jsonl`.
    path: PathBuf,
}

impl Host {
    fn start(net: &Arc<MemNet>) -> Self {
        let t = net.endpoint();
        let registry = PeerRegistry::load(Arc::new(InMemoryPeersRepository::default()));
        let dir = tempfile::tempdir().unwrap();
        let path = transcript(dir.path(), "abc");
        let sessions = Arc::new(Sessions::default());
        sessions.looks.lock().unwrap().insert(
            "s-1".into(),
            SessionLook {
                transcript: Some(path.clone()),
                agent: AgentKind::Claude,
                status: status(finished(), None),
            },
        );
        let control = ControlContext {
            dispatch: Arc::new(NoRequests),
            host_name: HostName::new(Some("Studio".into()), || None),
            screens: Arc::new(NoScreens),
            status_feed: crate::status_feed::StatusFeed::new(),
            conversations: sessions.clone(),
            viewers: Viewers::default(),
        };
        let gate = Gate::new(
            registry.clone(),
            Arc::new(HostPairing::default()),
            Arc::new(AtomicBool::new(true)),
            control,
        );
        tokio::spawn(listener::run(t.clone() as Arc<dyn PeerTransport>, gate));
        Self {
            t,
            registry,
            sessions,
            dir,
            path,
        }
    }

    /// A trusted peer with `permissions`, connected, its hello exchanged.
    async fn peer(
        &self,
        net: &Arc<MemNet>,
        permissions: PeerPermissions,
    ) -> (Arc<MemTransport>, Arc<dyn PeerConnection>, PeerStream) {
        let laptop = net.endpoint();
        let mut peer = TrustedPeer::newly_paired(laptop.local_id(), "Laptop");
        peer.permissions = permissions;
        self.registry.add_paired(peer).unwrap();
        let conn = laptop.dial_mem(self.t.local_id()).await;
        let mut control = conn.open_stream().await.unwrap();
        let hello = Frame::Hello {
            protocol: PROTOCOL_VERSION,
            machine_name: "Laptop".into(),
            permissions: None,
        };
        write_frame(&mut control.send, &hello).await.unwrap();
        assert!(matches!(read(&mut control).await, Frame::Hello { .. }));
        (laptop, conn, control)
    }
}

const VIEW: PeerPermissions = PeerPermissions::NEW_PEER;
const CONTROL: PeerPermissions = PeerPermissions {
    view: true,
    control: true,
};
const NOTHING: PeerPermissions = PeerPermissions {
    view: false,
    control: false,
};

async fn read(stream: &mut PeerStream) -> Frame {
    timeout(WAIT, read_frame_within(&mut stream.recv, MAX_PEER_FRAME))
        .await
        .expect("a frame in time")
        .expect("a readable frame")
}

/// Open a conversation stream on `s-1` from `cursor`.
async fn watch(conn: &Arc<dyn PeerConnection>, cursor: Option<TranscriptCursor>) -> PeerStream {
    watch_session(conn, "s-1", cursor).await
}

async fn watch_session(
    conn: &Arc<dyn PeerConnection>,
    session_id: &str,
    cursor: Option<TranscriptCursor>,
) -> PeerStream {
    let mut stream = conn.open_stream().await.unwrap();
    let first = Frame::WatchConversation {
        session_id: session_id.into(),
    };
    write_frame(&mut stream.send, &first).await.unwrap();
    write_frame(&mut stream.send, &Frame::ResumeFrom { cursor })
        .await
        .unwrap();
    stream
}

/// The viewing Mac's side of a stream: the frames folded as the client
/// does, keeping what it would show.
struct Viewer {
    record: ViewerTranscript,
    shown: Vec<String>,
    clears: usize,
    status: Option<ConversationStatus>,
    answers: Vec<(u64, AnswerOutcome)>,
    prompts: Vec<Response>,
    fresh: Option<bool>,
}

impl Viewer {
    fn new() -> Self {
        Self {
            record: ViewerTranscript::default(),
            shown: Vec::new(),
            clears: 0,
            status: None,
            answers: Vec::new(),
            prompts: Vec::new(),
            fresh: None,
        }
    }

    fn take(&mut self, feed: Vec<Feed>) {
        for f in feed {
            match f {
                Feed::Clear => {
                    self.clears += 1;
                    self.shown.clear();
                }
                Feed::Line { text, .. } => self.shown.push(text),
            }
        }
    }

    fn apply(&mut self, frame: Frame) {
        match frame {
            Frame::ConversationOpen {
                transcript,
                started_at_ms,
                fresh,
                ..
            } => {
                self.fresh = Some(fresh);
                let feed = self.record.open(&transcript, started_at_ms, fresh);
                self.take(feed);
            }
            Frame::TranscriptReset {
                transcript,
                started_at_ms,
            } => {
                let feed = self.record.reset(&transcript, started_at_ms);
                self.take(feed);
            }
            Frame::TranscriptLines { lines } => {
                let feed = self.record.lines(lines);
                self.take(feed);
            }
            Frame::ConversationStatus { status } => self.status = Some(status),
            Frame::PermissionAnswered { prompt_id, outcome } => {
                self.answers.push((prompt_id, outcome))
            }
            Frame::PromptSent { result } => self.prompts.push(result),
            other => panic!("unexpected frame {other:?}"),
        }
    }

    /// Read frames until `done` holds.
    async fn until(&mut self, stream: &mut PeerStream, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while !done(self) {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let frame = timeout(left, read_frame_within(&mut stream.recv, MAX_PEER_FRAME))
                .await
                .unwrap_or_else(|_| panic!("timed out: {what}"))
                .unwrap_or_else(|e| panic!("stream ended before {what}: {e}"));
            self.apply(frame);
        }
    }
}

fn lines(range: std::ops::RangeInclusive<u32>) -> Vec<String> {
    range.map(line).collect()
}

fn append_lines(path: &Path, range: std::ops::RangeInclusive<u32>) {
    let text: String = range.map(|n| format!("{}\n", line(n))).collect();
    append(path, &text);
}

#[tokio::test]
async fn a_peer_without_view_is_refused() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, NOTHING).await;
    let mut stream = watch(&conn, None).await;
    match read(&mut stream).await {
        Frame::ConversationRefused { code, .. } => assert_eq!(code, ErrorCode::PermissionDenied),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn an_unknown_session_is_refused_with_session_not_found() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let mut stream = watch_session(&conn, "s-nope", None).await;
    match read(&mut stream).await {
        Frame::ConversationRefused { code, .. } => assert_eq!(code, ErrorCode::SessionNotFound),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn the_stream_sends_the_conversation_so_far_then_what_is_appended() {
    let net = MemNet::new();
    let host = Host::start(&net);
    append_lines(&host.path, 1..=3);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let mut stream = watch(&conn, None).await;
    let mut viewer = Viewer::new();
    viewer
        .until(&mut stream, "the first three", |v| v.shown.len() == 3)
        .await;
    assert_eq!(viewer.fresh, Some(true));
    assert_eq!(viewer.clears, 1);
    assert!(viewer.status.is_some(), "the status comes with the open");

    append_lines(&host.path, 4..=5);
    let started = std::time::Instant::now();
    viewer
        .until(&mut stream, "the appended two", |v| v.shown.len() == 5)
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "a new line arrives within a second: {:?}",
        started.elapsed()
    );
    assert_eq!(viewer.shown, lines(1..=5));
}

#[tokio::test]
async fn a_dropped_link_resumes_with_no_gap_and_no_duplicate() {
    let net = MemNet::new();
    let host = Host::start(&net);
    append_lines(&host.path, 1..=3);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;

    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, viewer.record.resume()).await;
    viewer
        .until(&mut stream, "three", |v| v.shown.len() == 3)
        .await;
    drop(stream); // the link goes

    // The host carries on while this Mac is away, including half a line.
    append_lines(&host.path, 4..=6);
    append(&host.path, "{\"n\":7");

    let mut stream = watch(&conn, viewer.record.resume()).await;
    viewer
        .until(&mut stream, "six", |v| v.shown.len() == 6)
        .await;
    assert_eq!(viewer.fresh, Some(false), "resumed, not started again");
    assert_eq!(viewer.clears, 1, "nothing on screen was cleared");

    append(&host.path, "}\n");
    viewer
        .until(&mut stream, "seven", |v| v.shown.len() == 7)
        .await;
    assert_eq!(viewer.shown, lines(1..=7), "no gap, no duplicate");
}

#[tokio::test]
async fn a_cursor_for_another_transcript_starts_afresh() {
    let net = MemNet::new();
    let host = Host::start(&net);
    append_lines(&host.path, 1..=2);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;

    let old = TranscriptCursor {
        transcript: "something-else".into(),
        started_at_ms: 1,
        files: BTreeMap::from([(MAIN_FILE.to_string(), 9_999)]),
    };
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, Some(old)).await;
    viewer
        .until(&mut stream, "both", |v| v.shown.len() == 2)
        .await;
    assert_eq!(viewer.fresh, Some(true));
    assert_eq!(viewer.shown, lines(1..=2));
}

#[tokio::test]
async fn a_rewritten_transcript_is_sent_again_from_the_start() {
    let net = MemNet::new();
    let host = Host::start(&net);
    append_lines(&host.path, 1..=3);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    viewer
        .until(&mut stream, "three", |v| v.shown.len() == 3)
        .await;

    std::fs::write(&host.path, format!("{}\n", line(9))).unwrap();
    viewer
        .until(&mut stream, "the rewrite", |v| v.shown == lines(9..=9))
        .await;
    assert_eq!(viewer.clears, 2);
}

#[tokio::test]
async fn a_new_transcript_resets_the_conversation() {
    let net = MemNet::new();
    let host = Host::start(&net);
    append_lines(&host.path, 1..=2);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    viewer
        .until(&mut stream, "two", |v| v.shown.len() == 2)
        .await;

    let next = transcript(host.dir.path(), "def");
    append_lines(&next, 5..=5);
    host.sessions.set_transcript("s-1", next);
    viewer
        .until(&mut stream, "the new one", |v| v.shown == lines(5..=5))
        .await;
    assert_eq!(viewer.record.resume().unwrap().transcript, "def");
}

#[tokio::test]
async fn the_status_is_sent_again_when_it_changes() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    viewer
        .until(&mut stream, "a status", |v| v.status.is_some())
        .await;

    host.sessions
        .set_status("s-1", status(permission(), Some(7)));
    viewer
        .until(&mut stream, "the permission", |v| {
            v.status.as_ref().and_then(|s| s.prompt_id) == Some(7)
        })
        .await;
    assert_eq!(viewer.status.unwrap().facts.wants, permission());
}

async fn answer(stream: &mut PeerStream, prompt_id: u64, allow: bool) {
    write_frame(
        &mut stream.send,
        &Frame::AnswerPermission { prompt_id, allow },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn allow_answers_the_prompt_it_names() {
    let net = MemNet::new();
    let host = Host::start(&net);
    host.sessions
        .set_status("s-1", status(permission(), Some(7)));
    let (_laptop, conn, _control) = host.peer(&net, CONTROL).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    viewer
        .until(&mut stream, "a status", |v| v.status.is_some())
        .await;

    answer(&mut stream, 7, true).await;
    viewer
        .until(&mut stream, "the answer", |v| !v.answers.is_empty())
        .await;
    assert_eq!(viewer.answers, vec![(7, AnswerOutcome::Answered)]);
    assert_eq!(
        *host.sessions.answered.lock().unwrap(),
        vec![("s-1".to_string(), 7, true)]
    );
}

#[tokio::test]
async fn an_out_of_date_allow_is_refused_and_nothing_is_answered() {
    let net = MemNet::new();
    let host = Host::start(&net);
    // It has moved on to prompt 8 since this Mac drew prompt 7.
    host.sessions
        .set_status("s-1", status(permission(), Some(8)));
    let (_laptop, conn, _control) = host.peer(&net, CONTROL).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    viewer
        .until(&mut stream, "a status", |v| v.status.is_some())
        .await;

    answer(&mut stream, 7, true).await;
    viewer
        .until(&mut stream, "the answer", |v| !v.answers.is_empty())
        .await;
    assert_eq!(viewer.answers, vec![(7, AnswerOutcome::Stale)]);
    assert!(host.sessions.answered.lock().unwrap().is_empty());
}

#[tokio::test]
async fn allow_from_a_view_only_mac_is_refused() {
    let net = MemNet::new();
    let host = Host::start(&net);
    host.sessions
        .set_status("s-1", status(permission(), Some(7)));
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    viewer
        .until(&mut stream, "a status", |v| v.status.is_some())
        .await;

    answer(&mut stream, 7, true).await;
    viewer
        .until(&mut stream, "the answer", |v| !v.answers.is_empty())
        .await;
    assert_eq!(viewer.answers, vec![(7, AnswerOutcome::NeedsControl)]);
    assert!(host.sessions.answered.lock().unwrap().is_empty());
}

async fn send_prompt(stream: &mut PeerStream, text: &str) {
    let frame = Frame::SendPrompt { text: text.into() };
    write_frame(&mut stream.send, &frame).await.unwrap();
}

#[tokio::test]
async fn a_prompt_with_control_arrives_once() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, CONTROL).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    viewer
        .until(&mut stream, "a status", |v| v.status.is_some())
        .await;

    send_prompt(&mut stream, "now the tests").await;
    viewer
        .until(&mut stream, "its answer", |v| !v.prompts.is_empty())
        .await;
    assert!(matches!(viewer.prompts[0], Response::Prompted { .. }));
    // Give a duplicate time to show, if there were one.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        *host.sessions.prompted.lock().unwrap(),
        vec![("s-1".to_string(), "now the tests".to_string())]
    );
}

#[tokio::test]
async fn a_prompt_from_a_view_only_mac_is_refused_and_never_typed() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    viewer
        .until(&mut stream, "a status", |v| v.status.is_some())
        .await;

    send_prompt(&mut stream, "now the tests").await;
    viewer
        .until(&mut stream, "its answer", |v| !v.prompts.is_empty())
        .await;
    assert!(matches!(
        viewer.prompts[0],
        Response::Error {
            code: ErrorCode::PermissionDenied,
            ..
        }
    ));
    assert!(host.sessions.prompted.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_prompt_while_blocked_is_refused_by_the_host() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let menu = WantsNow::TerminalOnly {
        ask: TerminalAsk::Plan,
    };
    host.sessions.set_status("s-1", status(menu, None));
    let (_laptop, conn, _control) = host.peer(&net, CONTROL).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    viewer
        .until(&mut stream, "a status", |v| v.status.is_some())
        .await;

    send_prompt(&mut stream, "now the tests").await;
    viewer
        .until(&mut stream, "its answer", |v| !v.prompts.is_empty())
        .await;
    assert!(matches!(
        viewer.prompts[0],
        Response::Error {
            code: ErrorCode::SessionAwaitingPerson,
            ..
        }
    ));
    assert!(host.sessions.prompted.lock().unwrap().is_empty());
}
