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
//! | a client that doesn't ask gets no panel | `an_older_viewer_is_never_sent_a_panel` |
//! | the panel follows the session while watched | `the_panel_is_sent_while_it_is_watched` |
//! | an answer in the panel needs `control` | `an_answer_in_the_panel_needs_control` |
//! | an older host's opening still reads | `an_older_hosts_messages_still_read` |
//! | the client asks again on a new link | `the_viewer_asks_for_the_panel_on_every_link` |
//! | the client sends an older host nothing new | `an_older_host_is_never_asked_for_a_panel_or_sent_a_file` |
//! | who sent a prompt crosses the link | `who_sent_a_prompt_crosses_the_link` |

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
use crate::remote::conversation_client::{ConversationPhase, RemoteConversation};
use crate::remote::follow::ScreenLink;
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
use crate::stream::Sender;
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
            Feed::Clear | Feed::End { .. } => None,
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
        Frame::ResumeFrom {
            cursor: None,
            end_first: false,
        },
        Frame::TranscriptEnd {
            lines: Vec::new(),
            last: true,
        },
        Frame::ResumeFrom {
            end_first: true,
            cursor: Some(cursor),
        },
        Frame::ConversationOpen {
            transcript: "abc".into(),
            agent: AgentKind::Claude,
            started_at_ms: 42,
            fresh: true,
            panel: true,
            bytes: Some(9),
            files: true,
            fetch: true,
        },
        Frame::RequestFile {
            id: "a".into(),
            path: "~/loaf.md".into(),
        },
        Frame::FileRefused {
            id: "a".into(),
            message: "it isn't there".into(),
        },
        Frame::WatchPanel { on: true },
        Frame::ConversationPanel { panel: panel() },
        Frame::AnswerPanel {
            answer: PanelAnswer::Menu {
                prompt_id: 7,
                option: 1,
            },
        },
        Frame::PanelAnswered {
            outcome: AnswerOutcome::NotOnScreen,
        },
        Frame::ConversationStatus { status },
        Frame::TranscriptLines {
            lines: vec![
                WireLine {
                    file: MAIN_FILE.into(),
                    end: 0,
                    text: "half".into(),
                    more: true,
                    sender: None,
                },
                WireLine {
                    file: MAIN_FILE.into(),
                    end: 9,
                    text: " a line".into(),
                    more: false,
                    sender: None,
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
            files: Vec::new(),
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
        sender: None,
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
            sender: None,
        }]);
        assert!(feed.is_empty(), "piece {i}");
    }
    let feed = viewer.lines(vec![
        WireLine {
            file: MAIN_FILE.into(),
            end: 1_000,
            text: "tail".into(),
            more: false,
            sender: None,
        },
        WireLine {
            file: MAIN_FILE.into(),
            end: 1_010,
            text: line(2),
            more: false,
            sender: None,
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
    panel: Mutex<PanelFacts>,
    /// How often the panel was asked for.
    panel_asks: std::sync::atomic::AtomicUsize,
    panel_answers: Mutex<Vec<PanelAnswer>>,
}

/// Everything a panel can hold.
fn panel() -> PanelFacts {
    serde_json::from_value(serde_json::json!({
        "purpose": "Bake bread",
        "ended": false,
        "working": {"text": "Run the tests", "since": 9},
        "menu": {"prompt_id": 7, "menu": {"question": "Which?", "options": ["Rye", "Wheat"], "more": 0}},
        "questions": [{"id": "d1", "session_id": "s-1", "session_label": "bread", "question": "Salt?",
            "options": ["Yes", "No"], "assumed": 0, "posted_at": 5, "state": "open"}],
        "made": {
            "rows": [{"label": "Pull request 1", "value": "Merged", "tone": "Good",
                "opens": {"Url": "https://github.com/o/r/pull/1"}}],
            "posts": {"Known": {"count": 1, "newest": [{"id": 1, "kind": "Post", "body": "warm"}]}}
        },
        "plan": {"path": "/plans/bread.md", "written_at": 5, "text": "# Bread"}
    }))
    .unwrap()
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

    async fn panel(&self, _: &str) -> Result<Option<PanelFacts>> {
        self.panel_asks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Some(self.panel.lock().unwrap().clone()))
    }

    async fn answer_panel(&self, _: &str, answer: PanelAnswer) -> Result<AnswerOutcome> {
        self.panel_answers.lock().unwrap().push(answer);
        Ok(AnswerOutcome::Answered)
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
    async fn call(&self, _: Request, _: Option<crate::dispatch::protocol::AskedBy>) -> Response {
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
                root: Some(dir.path().into()),
                agent: AgentKind::Claude,
                status: status(finished(), None),
            },
        );
        let control = ControlContext {
            project_adds: crate::project_adds::ProjectAdds::unavailable(),
            ready_checks: crate::ready::ReadyChecks::unavailable(),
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
    add_projects: false,
    agents: false,
};
const NOTHING: PeerPermissions = PeerPermissions {
    view: false,
    control: false,
    add_projects: false,
    agents: false,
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
    write_frame(
        &mut stream.send,
        &Frame::ResumeFrom {
            cursor,
            end_first: false,
        },
    )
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
    panels: Vec<PanelFacts>,
    panel_answers: Vec<AnswerOutcome>,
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
            panels: Vec::new(),
            panel_answers: Vec::new(),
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
                Feed::End { .. } => panic!("not asked for"),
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
            Frame::ConversationPanel { panel } => self.panels.push(panel),
            Frame::PanelAnswered { outcome } => self.panel_answers.push(outcome),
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
    let frame = Frame::SendPrompt {
        text: text.into(),
        files: Vec::new(),
    };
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

/// DEV-2263: the longest prompt Allele takes fits the link, also when every
/// character is as large as one gets. One longer never leaves this Mac.
#[tokio::test]
async fn the_longest_prompt_arrives_whole() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, CONTROL).await;
    let watching = Watching::start(conn);
    watching.until("a status", |r| r.status().is_some()).await;

    let longest = "🍞".repeat(allele_contract::PROMPT_MAX_CHARS);
    let refused = watching.remote.send_prompt(&format!("{longest}🍞"));
    assert!(refused.is_err(), "too large for the link");
    watching.remote.send_prompt(&longest).unwrap();
    watching
        .until("its answer", |r| !r.take_prompt_results().is_empty())
        .await;
    let asked = host.sessions.prompted.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].1 == longest, "it arrived whole");
}

/// The real viewing side sends a file with a prompt, and what is asked of the
/// session names a copy of it.
#[tokio::test]
async fn a_file_goes_with_a_prompt_only_with_control() {
    let kept = crate::rich::attachments::attachments_dir("s-1").unwrap();
    let count = || std::fs::read_dir(&kept).map_or(0, |d| d.count());
    let before = count();
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("loaf.png");
    std::fs::write(&path, vec![7; 900_000]).unwrap();
    let file = crate::remote::files::Outgoing {
        path,
        number: Some(2),
    };
    let menu = WantsNow::TerminalOnly {
        ask: TerminalAsk::Plan,
    };
    for (refused, permissions) in [
        (Some(ErrorCode::PermissionDenied), VIEW),
        (Some(ErrorCode::SessionAwaitingPerson), CONTROL),
        (None, CONTROL),
    ] {
        let net = MemNet::new();
        let host = Host::start(&net);
        if refused == Some(ErrorCode::SessionAwaitingPerson) {
            host.sessions.set_status("s-1", status(menu.clone(), None));
        }
        let (_laptop, conn, _control) = host.peer(&net, permissions).await;
        let watching = Watching::start(conn);
        let (text, files) = ("look".to_string(), vec![file.clone()]);
        let early = watching.remote.send_with_files(text.clone(), files.clone());
        assert!(early.is_err(), "the host has not said it takes them");
        watching.until("the offer", |r| r.offers_files()).await;
        watching.remote.send_with_files(text, files).unwrap();
        let answered = std::cell::RefCell::new(Vec::new());
        let answer = |r: &RemoteConversation| {
            answered.borrow_mut().extend(r.take_prompt_results());
            !answered.borrow().is_empty()
        };
        watching.until("the answer", answer).await;
        let answer = answered.borrow()[0].clone();
        let asked = host.sessions.prompted.lock().unwrap().clone();
        if let Some(refused) = refused {
            assert!(matches!(answer, Response::Error { code, .. } if code == refused));
            assert!(asked.is_empty());
            assert_eq!(count(), before, "nothing was kept");
            continue;
        }
        assert!(matches!(answer, Response::Prompted { .. }), "{answer:?}");
        let (name, text) = asked[0].1.split_once(": @").unwrap();
        let (copy, text) = text.split_once('\n').unwrap();
        assert_eq!((name, text), ("Image 2", "look"));
        assert_eq!(std::fs::read(copy).unwrap(), vec![7; 900_000]);
        std::fs::remove_file(copy).unwrap();
    }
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

// ── the side panel (DEV-1920) ────────────────────────────────────────────

async fn watch_panel(stream: &mut PeerStream, on: bool) {
    let frame = Frame::WatchPanel { on };
    write_frame(&mut stream.send, &frame).await.unwrap();
}

/// An older Allele ends the stream on a frame it doesn't know.
#[tokio::test]
async fn an_older_viewer_is_never_sent_a_panel() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    for n in 1..=5 {
        append_lines(&host.path, n..=n);
        viewer
            .until(&mut stream, "a line", |v| v.shown.len() == n as usize)
            .await;
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    assert!(viewer.panels.is_empty());
    let asks = &host.sessions.panel_asks;
    assert_eq!(asks.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_panel_is_sent_while_it_is_watched() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    watch_panel(&mut stream, true).await;
    viewer
        .until(&mut stream, "a panel", |v| v.panels.len() == 1)
        .await;

    *host.sessions.panel.lock().unwrap() = panel();
    viewer
        .until(&mut stream, "the change", |v| v.panels.len() == 2)
        .await;
    assert_eq!(viewer.panels[1], panel());

    // Off: nothing more, and nobody asks the tools either.
    watch_panel(&mut stream, false).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let asks = || {
        let asks = &host.sessions.panel_asks;
        asks.load(std::sync::atomic::Ordering::SeqCst)
    };
    let before = asks();
    *host.sessions.panel.lock().unwrap() = PanelFacts::default();
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(asks(), before);

    // Back on screen: sent whole, changed or not.
    *host.sessions.panel.lock().unwrap() = panel();
    watch_panel(&mut stream, true).await;
    viewer
        .until(&mut stream, "it again", |v| v.panels.len() == 3)
        .await;
}

#[tokio::test]
async fn a_panel_too_large_to_send_leaves_the_conversation_going() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let mut viewer = Viewer::new();
    let mut stream = watch(&conn, None).await;
    host.sessions.panel.lock().unwrap().purpose = Some("x".repeat(MAX_PEER_FRAME));
    watch_panel(&mut stream, true).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    append_lines(&host.path, 1..=2);
    viewer
        .until(&mut stream, "the lines", |v| v.shown.len() == 2)
        .await;
    assert!(viewer.panels.is_empty());
}

#[tokio::test]
async fn an_answer_in_the_panel_needs_control() {
    let answer = PanelAnswer::Question {
        id: "d1".into(),
        choice: 1,
    };
    for (permissions, outcome, taken) in [
        (VIEW, AnswerOutcome::NeedsControl, vec![]),
        (CONTROL, AnswerOutcome::Answered, vec![answer.clone()]),
    ] {
        let net = MemNet::new();
        let host = Host::start(&net);
        let (_laptop, conn, _control) = host.peer(&net, permissions).await;
        let mut viewer = Viewer::new();
        let mut stream = watch(&conn, None).await;
        let frame = Frame::AnswerPanel {
            answer: answer.clone(),
        };
        write_frame(&mut stream.send, &frame).await.unwrap();
        viewer
            .until(&mut stream, "what came of it", |v| {
                !v.panel_answers.is_empty()
            })
            .await;
        assert_eq!(viewer.panel_answers, [outcome]);
        assert_eq!(*host.sessions.panel_answers.lock().unwrap(), taken);
    }
}

#[test]
fn an_older_hosts_messages_still_read() {
    let open = r#"{"type":"conversation_open","transcript":"abc","agent":"claude",
        "started_at_ms":1,"fresh":true}"#;
    let Ok(Frame::ConversationOpen { panel, bytes, .. }) = serde_json::from_str(open) else {
        panic!("not read")
    };
    assert!(!panel, "it offers no panel");
    assert_eq!(bytes, None);
    let lines = r#"{"type":"transcript_lines","lines":[{"file":"","end":3,"text":"{}"}]}"#;
    let Ok(Frame::TranscriptLines { lines }) = serde_json::from_str(lines) else {
        panic!("not read")
    };
    assert_eq!(lines[0].sender, None);
    // A newer one may know more about a panel than this one does.
    let facts: PanelFacts = serde_json::from_str(r#"{"ended":true,"weather":"rain"}"#).unwrap();
    assert!(facts.ended && facts.made.is_none());
}

impl Watching {
    /// What comes of asking for `path`.
    async fn fetched(&self, path: &str) -> std::result::Result<PathBuf, String> {
        self.until("the offer", |r| r.offers_fetch()).await;
        self.remote.fetch(path).unwrap();
        self.came().await
    }

    async fn came(&self) -> std::result::Result<PathBuf, String> {
        let came = std::cell::RefCell::new(Vec::new());
        self.until("the file", |r| {
            came.borrow_mut().extend(r.take_fetched());
            !came.borrow().is_empty()
        })
        .await;
        came.into_inner().remove(0).file
    }
}

/// DEV-2198: a file the session names arrives whole, also from outside its
/// folder, and a later one that isn't there says so.
#[tokio::test]
async fn a_file_the_session_names_comes_over() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, CONTROL).await;
    let watching = Watching::start(conn);

    let elsewhere = tempfile::tempdir().unwrap();
    let report = elsewhere.path().join("report.md");
    let bytes: Vec<u8> = (0..1_300_000).map(|b| (b % 251) as u8).collect();
    std::fs::write(&report, &bytes).unwrap();
    let copy = watching.fetched(report.to_str().unwrap()).await.unwrap();
    assert_ne!(copy, report, "a copy, not the path on this Mac");
    assert!(copy.ends_with("report.md"));
    assert!(std::fs::read(&copy).unwrap() == bytes);

    std::fs::write(host.dir.path().join("loaf.md"), "rye").unwrap();
    let beside = watching.fetched("loaf.md").await.unwrap();
    assert_eq!(std::fs::read(&beside).unwrap(), b"rye");
    for copy in [copy, beside] {
        std::fs::remove_dir_all(copy.parent().unwrap()).unwrap();
    }

    let gone = watching.fetched("gone.md").await;
    assert!(gone.unwrap_err().contains("isn't there"));
}

#[tokio::test]
async fn a_file_needs_control() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let watching = Watching::start(conn);
    std::fs::write(host.dir.path().join("loaf.md"), "rye").unwrap();
    let refused = watching.fetched("loaf.md").await;
    assert!(refused.unwrap_err().contains("no control"));
}

/// The link goes while the file is on its way: the wait ends, and says why.
#[tokio::test]
async fn a_lost_link_ends_the_wait_for_a_file() {
    let net = MemNet::new();
    let host = Host::start(&net);
    let (_laptop, conn, _control) = host.peer(&net, CONTROL).await;
    let watching = Watching::start(conn);
    watching.until("the offer", |r| r.offers_fetch()).await;
    let large = std::fs::File::create(host.dir.path().join("large.bin")).unwrap();
    large.set_len(30 * 1024 * 1024).unwrap();
    watching.remote.fetch("large.bin").unwrap();
    watching.links.send(None).unwrap();
    assert!(watching.came().await.unwrap_err().contains("lost"));
    assert_eq!(watching.remote.fetching(), None);
}

/// The real viewing side, on a link this test holds.
struct Watching {
    remote: RemoteConversation,
    links: tokio::sync::watch::Sender<Option<Arc<ScreenLink>>>,
}

impl Watching {
    fn start(conn: Arc<dyn PeerConnection>) -> Self {
        let (links, rx) = tokio::sync::watch::channel(Some(ScreenLink::over(conn)));
        let rt = tokio::runtime::Handle::current();
        let remote = RemoteConversation::open(&rt, rx, "s-1");
        Self { remote, links }
    }

    async fn until(&self, what: &str, done: impl Fn(&RemoteConversation) -> bool) {
        let waited = timeout(WAIT, async {
            while !done(&self.remote) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        assert!(waited.await.is_ok(), "timed out: {what}");
    }
}

#[tokio::test]
async fn the_viewer_asks_for_the_panel_on_every_link() {
    let net = MemNet::new();
    let host = Host::start(&net);
    *host.sessions.panel.lock().unwrap() = panel();
    let (_laptop, conn, _control) = host.peer(&net, CONTROL).await;
    let watching = Watching::start(conn);
    // Before the stream is open, as when the tab has just been opened.
    watching.remote.watch_panel(true);
    let first = |r: &RemoteConversation| r.panel() == Some(panel());
    watching.until("the panel", first).await;
    assert_eq!(watching.remote.live_until(), None);

    watching.links.send_replace(None);
    let gone = |r: &RemoteConversation| r.phase() == ConversationPhase::Unreachable;
    watching.until("the link to go", gone).await;
    assert_eq!(watching.remote.panel(), Some(panel()), "still shown");
    assert!(watching.remote.live_until().is_some(), "and how old it is");

    host.sessions.panel.lock().unwrap().purpose = Some("Eat bread".into());
    let (_laptop, conn, _control) = host.peer(&net, CONTROL).await;
    watching.links.send_replace(Some(ScreenLink::over(conn)));
    let changed = |r: &RemoteConversation| {
        r.panel()
            .is_some_and(|p| p.purpose.as_deref() == Some("Eat bread"))
    };
    watching.until("the change", changed).await;
    assert_eq!(watching.remote.live_until(), None);

    let menu = PanelAnswer::Menu {
        prompt_id: 7,
        option: 1,
    };
    watching.remote.answer_panel(menu.clone()).unwrap();
    let taken = |_: &RemoteConversation| !host.sessions.panel_answers.lock().unwrap().is_empty();
    watching.until("the answer", taken).await;
    assert_eq!(*host.sessions.panel_answers.lock().unwrap(), [menu]);
}

#[tokio::test]
async fn an_older_host_is_never_asked_for_a_panel_or_sent_a_file() {
    let net = MemNet::new();
    let (host, laptop) = (net.endpoint(), net.endpoint());
    let dialled = laptop.dial_mem(host.local_id()).await;
    let accepted = host.accept().await.unwrap();
    let watching = Watching::start(dialled);
    watching.remote.watch_panel(true);

    let mut stream = accepted.accept_stream().await.unwrap();
    for _ in 0..2 {
        read(&mut stream).await; // watch_conversation, resume_from
    }
    let open = r#"{"type":"conversation_open","transcript":"abc","agent":"claude",
        "started_at_ms":1,"fresh":true}"#;
    let open: Frame = serde_json::from_str(open).unwrap();
    write_frame(&mut stream.send, &open).await.unwrap();
    let live = |r: &RemoteConversation| r.phase() == ConversationPhase::Live;
    watching.until("it to be live", live).await;

    watching.remote.watch_panel(false);
    watching.remote.watch_panel(true);
    let answer = PanelAnswer::Menu {
        prompt_id: 1,
        option: 0,
    };
    assert!(watching.remote.answer_panel(answer).is_err());
    let file = crate::remote::files::Outgoing {
        path: file!().into(),
        number: None,
    };
    let sent = watching.remote.send_with_files("x".into(), vec![file]);
    assert!(sent.is_err());
    let sent = read_frame_within(&mut stream.recv, MAX_PEER_FRAME);
    let sent = timeout(Duration::from_millis(400), sent).await;
    assert!(sent.is_err(), "sent {sent:?}");
    assert_eq!(watching.remote.panel(), None);
}

#[test]
fn who_sent_a_prompt_crosses_the_link() {
    let dir = tempfile::tempdir().unwrap();
    let senders = dir.path().join("senders");
    crate::senders::TEST_DIR.set(Some(senders));
    let baker = Sender::Program(Some("baker".into()));
    crate::senders::record("s-1", &baker, "bake it");
    let path = transcript(dir.path(), "abc");
    let said = |text: &str| {
        format!(r#"{{"type":"user","message":{{"role":"user","content":"{text}"}}}}"#) + "\n"
    };
    append(&path, &(said("bake it") + &said("eat it")));

    let host = HostTranscript::open(path, None).0;
    let mut host = host.with_senders(crate::senders::Senders::of("s-1"));
    crate::senders::TEST_DIR.set(None);
    let mut viewer = ViewerTranscript::default();
    viewer.open("abc", 0, true);
    let mut feeds = crate::transcript::LineFeeds::new(AgentKind::Claude);
    let mut from = Vec::new();
    for feed in viewer.lines(read_all(&mut host)) {
        let Feed::Line {
            file, text, sender, ..
        } = feed
        else {
            continue;
        };
        for event in feeds.apply(&file, &text, sender) {
            if let crate::transcript::TranscriptEvent::UserPrompt(prompt) = event {
                from.push((prompt.text, prompt.sender));
            }
        }
    }
    let expected = [("bake it", baker), ("eat it", Sender::You)];
    assert_eq!(from, expected.map(|(text, who)| (text.to_string(), who)));
}

/// A hundred lines, two megabytes.
fn append_long(path: &Path) {
    let long = |n: u32| format!("{{\"n\":{n},\"pad\":\"{}\"}}\n", "x".repeat(20_000));
    append(path, &(1..=100).map(long).collect::<String>());
}

#[tokio::test]
async fn an_older_viewer_is_never_sent_the_end_first() {
    let net = MemNet::new();
    let host = Host::start(&net);
    append_long(&host.path);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let mut stream = watch(&conn, None).await;
    let mut viewer = Viewer::new();
    // It fails on a frame it doesn't know.
    let whole = |v: &Viewer| v.shown.len() == 100;
    viewer.until(&mut stream, "the whole", whole).await;
}

#[tokio::test]
async fn a_long_conversation_sends_its_end_first_to_a_mac_that_asks() {
    let net = MemNet::new();
    let host = Host::start(&net);
    append_long(&host.path);
    let (_laptop, conn, _control) = host.peer(&net, VIEW).await;
    let watching = Watching::start(conn);
    let feed = std::cell::RefCell::new(Vec::new());
    let whole = |r: &RemoteConversation| {
        let mut feed = feed.borrow_mut();
        feed.extend(r.take_feed());
        shown(&feed).len() == 100
    };
    watching.until("the whole", whole).await;
    let feed = feed.into_inner();
    let [Feed::Clear, Feed::End { lines, read_to }, rest @ ..] = &feed[..] else {
        panic!("the end is not first")
    };
    let (end, rest) = (shown(lines), shown(rest));
    assert!((40..60).contains(&end.len()), "{}", end.len());
    assert_eq!(rest[100 - end.len()..], end);
    assert_eq!(*read_to, watching.remote.received().bytes);
}
