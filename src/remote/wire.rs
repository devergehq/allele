//! The remote protocol on the wire: length-prefixed JSON, one frame at a time.
//!
//! ```text
//!   u32 big-endian length | JSON body
//! ```
//!
//! **One framing for everything** — pairing (DEV-1160) and the control stream
//! (DEV-1161) share [`Frame`]. Later streams (status, DEV-1162; screens,
//! DEV-1165) add variants here rather than a second encoding.
//!
//! The length is checked **before** the body is read. How much a peer may
//! make the host buffer depends on who it is:
//!
//! | reader | limit | why |
//! | -- | -- | -- |
//! | [`read_frame`] | [`MAX_FRAME`] (4 KiB) | an unpaired stranger, or the first frame on any stream |
//! | [`read_frame_within`] | [`MAX_PEER_FRAME`] (1 MiB) | an admitted peer's control stream, after its hello |
//!
//! ## Frame set (protocol 1)
//!
//! ```text
//!   pairing (any peer, while a code is live)
//!     client → host  pair_hello { v, secret, machine_name }
//!     host → client  pair_approved { machine_name } | pair_refused { reason }
//!     client → host  pair_ack
//!
//!   control stream (trusted peers; one per connection, client-opened)
//!     client → host  hello    { protocol: 1, machine_name }
//!     host → client  hello    { protocol: 1, machine_name, permissions }
//!                  | refused  { code, message }        then the host waits for
//!                                                      the client to hang up
//!     client → host  request  { id, by?, op: <dispatch Request> }
//!     host → client  response { id, result: <dispatch Response> }
//!
//!   status feed (DEV-1162; same control stream, needs `view`)
//!     client → host  subscribe_status                  again to resync
//!     host → client  status_snapshot { seq, sessions } replaces everything
//!                  | status_refused  { message }       no `view`, or it was revoked
//!     host → client  status_delta    { seq, change }   seq = previous + 1
//!
//!     client → host  attach   { attach_id, session_id }   needs view (DEV-1165)
//!                  | detach   { session_id }
//!     host → client  attach_failed { attach_id, session_id, code, message }
//!
//!   screen stream (one per attached session; HOST-opened, DEV-1165)
//!     host → client  screen_open { attach_id, session_id }   first frame
//!     host → client  screen { frame: snapshot | diff | scrollback }
//!     client → host  scrollback_request { start, count } | resync
//!     client → host  input { text, paste? }            needs control (DEV-1166)
//!     host → client  input_refused { code, message }   input dropped, not written
//!
//!   resizing (DEV-1167; retired by DEV-1272: still read, then ignored)
//!     client → host  resize { session_id, columns, lines }
//!
//!   conversation stream (DEV-1272; CLIENT-opened, one per watched session)
//!     client → host  watch_conversation { session_id }   first frame; needs view
//!     client → host  resume_from { cursor? }
//!     host → client  conversation_refused { code, message }   then the stream ends
//!                  | conversation_open { transcript, agent, started_at_ms, fresh, panel? }
//!     host → client  conversation_status { status }    on open and on change
//!     host → client  transcript_lines { lines }        complete lines, or pieces
//!     host → client  transcript_reset { transcript, started_at_ms }
//!     client → host  answer_permission { prompt_id, allow }   needs control
//!     host → client  permission_answered { prompt_id, outcome }
//!     client → host  send_prompt { text }                     needs control
//!     host → client  prompt_sent { result: <dispatch Response> }
//!     client → host  request_file { id, path }   needs control; only if offered
//!     host → client  file_piece { piece } | file_refused { id, message }
//!     client → host  watch_panel { on }          only if conversation_open had `panel`
//!     host → client  conversation_panel { panel }     while watched, on change
//!     client → host  answer_panel { answer }                  needs control
//!     host → client  panel_answered { outcome }
//! ```
//!
//! `op` and `result` are `crate::dispatch::protocol`'s own types, nested
//! unchanged — so `control.sock` and the remote listener cannot drift apart on
//! what an operation means. `by` says who asked, `person` or `agent` (DEV-1194);
//! an Allele from before that leaves it out, and ignores it. Responses may arrive out of order; `id` pairs them.

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::dispatch::protocol::{AskedBy, ErrorCode, Request, Response};
use crate::errors::{AlleleError, Result};
use crate::terminal::mirror::ScreenFrame;

use super::peers::PeerPermissions;
use crate::status_feed::{SessionEntry, StatusChange, StatusDelta, StatusSnapshot};

/// Largest frame read from a peer that has not yet said who it is. A pairing
/// hello is a ~16-byte secret and a ≤64-character name; 4 KiB is generous and
/// still bounds what a stranger can make us hold.
pub const MAX_FRAME: usize = 4 * 1024;

/// Largest frame on an admitted peer's control stream, in either direction.
/// A `sessions_list` for a busy host runs to tens of KiB; a `sessions_create`
/// prompt is a few. 1 MiB is far above both and still a bound.
pub const MAX_PEER_FRAME: usize = 1024 * 1024;

/// The pairing protocol version carried in the pairing hello.
pub const PAIRING_VERSION: u32 = 1;

/// The control-stream protocol version carried in [`Frame::Hello`].
pub const PROTOCOL_VERSION: u32 = 1;

/// Why the host refused, as the client is told. Deliberately coarse: a wrong
/// secret and a contested code look alike from outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    /// The host user clicked Decline.
    Declined,
    /// The code is more than five minutes old.
    Expired,
    /// The code was already used, or used by two machines at once.
    Used,
    /// The code is wrong.
    Invalid,
    /// Nobody answered on the host in time.
    TimedOut,
}

impl RefusalCode {
    /// What the client shows.
    pub fn message(self) -> &'static str {
        match self {
            Self::Declined => "The other Mac declined the pairing.",
            Self::Expired => "That code has expired. Make a new one on the other Mac.",
            Self::Used => {
                "That code was already used. If you did not use it, someone else may \
                 have seen it — make a new one on the other Mac."
            }
            Self::Invalid => "That code is not valid. Make a new one on the other Mac.",
            Self::TimedOut => "Nobody approved the pairing on the other Mac in time.",
        }
    }
}

/// Why the host refused a control stream. `message` in [`Frame::Refused`] is
/// what the client shows; the code is for a client that wants to branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamRefusal {
    /// The client's `protocol` is not one this host speaks.
    UnsupportedProtocol,
    /// The first frame was not a hello, or the stream broke the protocol.
    BadHello,
    /// This connection already has a control stream.
    AlreadyOpen,
    /// The peer was removed from this host's trusted list.
    NotPaired,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Frame {
    // ── pairing (DEV-1160) ────────────────────────────────────────────────
    /// Client → host: "I have your code."
    PairHello {
        v: u32,
        /// The code's secret, base32.
        secret: String,
        machine_name: String,
    },
    /// Host → client: the host user approved.
    PairApproved { machine_name: String },
    /// Host → client: no.
    PairRefused { reason: RefusalCode },
    /// Client → host: "I have saved you." The host saves the client only on
    /// this, so a pairing that breaks half-way leaves the host trusting
    /// nobody new.
    PairAck,

    // ── control stream (DEV-1161) ─────────────────────────────────────────
    /// Both ways, once, to open a control stream. The client sends it without
    /// `permissions`; the host answers with what the client may do *right
    /// now*, and sends it again when that changes. Every request is checked
    /// again, so a client should treat this as a hint for its UI.
    Hello {
        protocol: u32,
        machine_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permissions: Option<PeerPermissions>,
    },
    /// Host → client: the control stream is not going ahead.
    Refused {
        code: StreamRefusal,
        message: String,
    },
    /// Client → host: one dispatch call.
    Request {
        id: u64,
        /// Who asked. Not part of `op`, so nothing on `control.sock` can say it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<AskedBy>,
        op: Request,
    },
    /// Host → client: the answer to request `id`. Exactly one per request.
    Response { id: u64, result: Response },

    // ── adding a project (DEV-2030) ───────────────────────────────────────
    /// Host → client: where the add of `repository` is, after a
    /// `projects_add` for it. Sent only on a stream that asked, because an
    /// Allele from before this ends the stream on a frame it doesn't know.
    /// Ends with `added` or `failed`.
    ProjectAdd {
        repository: String,
        update: crate::project_adds::AddUpdate,
    },

    // ── screens (DEV-1165) ────────────────────────────────────────────────
    /// Client → host, on the control stream: mirror this session's screen.
    /// Needs `view`. The host answers by opening a screen stream, or with
    /// [`Frame::AttachFailed`].
    ///
    /// `attach_id` is the client's own number for this attach; the host
    /// echoes it in `screen_open` or `attach_failed`, so an answer can never
    /// be taken for a different attach of the same session.
    Attach { attach_id: u64, session_id: String },
    /// Client → host, on the control stream: stop mirroring this session.
    /// Closing the screen stream does the same.
    Detach { session_id: String },
    /// Host → client, on the control stream: the attach is not going ahead,
    /// or an attached stream stopped (session gone, `view` revoked).
    AttachFailed {
        attach_id: u64,
        session_id: String,
        code: ErrorCode,
        message: String,
    },
    /// Host → client: the first frame on a host-opened screen stream.
    ScreenOpen { attach_id: u64, session_id: String },
    /// Host → client, on a screen stream: a snapshot, diff or scrollback page.
    Screen { frame: ScreenFrame },
    /// Client → host, on a screen stream: send scrollback rows
    /// `start..start + count` (0 = the line just above the screen).
    ScrollbackRequest { start: u32, count: u32 },
    /// Client → host, on a screen stream: the mirror lost track (a frame it
    /// could not apply); send a full snapshot.
    Resync,

    // ── remote input (DEV-1166) ───────────────────────────────────────────
    /// Client → host, on a screen stream: type into the attached session.
    /// Needs `control`, read live for every frame. `text` is what the
    /// client's keymap produced for a keystroke (exactly the bytes local
    /// typing would write), or the pasted text when `paste` is set; the host
    /// adds the bracketed-paste markers itself, because only the host knows
    /// whether its terminal asked for them. At most
    /// [`MAX_INPUT_BYTES`](super::screen::MAX_INPUT_BYTES) of text.
    Input {
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        paste: bool,
    },
    /// Host → client, on a screen stream: input was dropped and not written.
    /// The mirror carries on. `code` is `permission_denied` (no `control`),
    /// `bad_request` (too large) or `session_not_found` (the terminal went).
    InputRefused { code: ErrorCode, message: String },

    /// Retired (DEV-1272): "Fit to this window" (DEV-1167) asked the host to
    /// resize a session's terminal to the client's window. Still decoded, so
    /// an older Mac sending it does not break the control stream; ignored.
    Resize {
        session_id: String,
        columns: u16,
        lines: u16,
    },

    // ── conversation (DEV-1272; a client-opened stream, needs `view`) ─────
    /// Client → host, the first frame of a conversation stream: show me
    /// this session's conversation.
    WatchConversation { session_id: String },
    /// Client → host, right after `watch_conversation`: where this Mac is up
    /// to, from an earlier stream. `None` the first time. Its own frame
    /// because the first frame of a stream is held to the stranger-sized
    /// limit, and a cursor naming many subagent files can be larger.
    ResumeFrom {
        cursor: Option<crate::remote::conversation::TranscriptCursor>,
        /// This Mac understands `transcript_end`, which an older one doesn't.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        end_first: bool,
    },
    /// Host → client: the stream is going ahead. `fresh`: the lines that
    /// follow start from the beginning, so drop anything shown so far.
    ConversationOpen {
        transcript: String,
        agent: crate::settings::AgentKind,
        started_at_ms: u64,
        fresh: bool,
        /// This host can send what the side panel shows, and understands
        /// `watch_panel`. An Allele from before that ends the stream on a
        /// frame it doesn't know, so none is sent to one that didn't say.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        panel: bool,
        /// How long the transcript is now, so the other Mac can say how much
        /// of it has arrived. An older host doesn't say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes: Option<u64>,
        /// This host takes files with a prompt, and understands `send_file`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        files: bool,
        /// This host sends files the session names, and understands
        /// `request_file`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        fetch: bool,
    },
    /// Host → client: what the session is doing and wants, on open and
    /// whenever it changes.
    ConversationStatus {
        status: crate::remote::conversation::ConversationStatus,
    },
    /// Host → client: transcript lines, in order.
    TranscriptLines {
        lines: Vec<crate::remote::conversation::WireLine>,
    },
    /// Host → client, if it asked: the end of a long transcript, to show until
    /// the whole of it, sent next, has arrived. `last`: that was all of it.
    TranscriptEnd {
        lines: Vec<crate::remote::conversation::WireLine>,
        last: bool,
    },
    /// Host → client: the transcript changed under us (a `/clear`, or a
    /// file was rewritten). Drop everything; lines start again from here.
    TranscriptReset {
        transcript: String,
        started_at_ms: u64,
    },
    /// Host → client: no conversation (no `view`, no such session), or it
    /// stopped. The stream ends.
    ConversationRefused { code: ErrorCode, message: String },
    /// Client → host, on a conversation stream: Allow once (`allow`) or Deny
    /// the permission prompt `prompt_id`. Needs `control`, read now.
    AnswerPermission { prompt_id: u64, allow: bool },
    /// Host → client: what happened to that answer.
    PermissionAnswered {
        prompt_id: u64,
        outcome: crate::remote::conversation::AnswerOutcome,
    },
    /// Client → host, on a conversation stream: type this prompt into the
    /// session and submit it. Needs `control`, read now. Refused, with
    /// nothing typed, while the session is blocked on a prompt. While it works
    /// the message is queued; an Allele before DEV-2016 refuses it as busy.
    SendPrompt {
        text: String,
        /// The files that go with it, all sent before it (DEV-2018).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<super::files::SentFile>,
    },
    /// Client → host, on a conversation stream: a piece of a file for the next
    /// prompt. Needs `control`, read for every piece. Only to a host that
    /// offered it. Whatever is wrong with it is in the prompt's answer.
    SendFile { piece: super::files::Piece },
    /// Client → host, on a conversation stream: send the file that the
    /// conversation calls `path` (DEV-2198). Needs `control`, read for every
    /// piece. Only to a host that offered it. A new one ends the one before.
    RequestFile { id: String, path: String },
    /// Host → client: a piece of that file.
    FilePiece { piece: super::files::Piece },
    /// Host → client: why that file, or the rest of it, isn't coming.
    FileRefused { id: String, message: String },
    /// Host → client: how the prompt went — `prompted` once the session has
    /// visibly started on it or queued it, or an error saying why nothing was sent.
    PromptSent { result: Response },
    /// Client → host, on a conversation stream: its side panel is on screen,
    /// or no longer (DEV-1920). Only to a host that offered it.
    WatchPanel { on: bool },
    /// Host → client: what the side panel shows, when it is first watched
    /// and whenever it changes. Only to a client that watches it.
    ConversationPanel {
        panel: crate::remote::conversation::PanelFacts,
    },
    /// Client → host: an answer given in the side panel. Needs `control`,
    /// read now.
    AnswerPanel {
        answer: crate::remote::conversation::PanelAnswer,
    },
    /// Host → client: what happened to that answer.
    PanelAnswered {
        outcome: crate::remote::conversation::AnswerOutcome,
    },
    // ── status feed (DEV-1162) ────────────────────────────────────────────
    /// Client → host: send me every session, then every change. Sent again
    /// after a gap, it replaces the subscription with a fresh snapshot.
    SubscribeStatus,
    /// Host → client: every session, as of change `seq`.
    StatusSnapshot {
        seq: u64,
        sessions: Vec<SessionEntry>,
    },
    /// Host → client: change number `seq`, always the previous one plus one.
    StatusDelta { seq: u64, change: StatusChange },
    /// Host → client: no feed — the peer lacks `view`, or lost it. The
    /// control stream itself carries on.
    StatusRefused { message: String },
}

impl From<StatusSnapshot> for Frame {
    fn from(s: StatusSnapshot) -> Self {
        Frame::StatusSnapshot {
            seq: s.seq,
            sessions: s.sessions,
        }
    }
}

impl From<StatusDelta> for Frame {
    fn from(d: StatusDelta) -> Self {
        Frame::StatusDelta {
            seq: d.seq,
            change: d.change,
        }
    }
}

/// Write one frame. Refuses a frame larger than [`MAX_PEER_FRAME`]; the
/// reader may hold the writer to less.
pub async fn write_frame<W: AsyncWrite + Unpin + ?Sized>(w: &mut W, frame: &Frame) -> Result<()> {
    write_body(w, &encode(frame)?).await
}

/// Write a body [`encode`] produced.
pub async fn write_body<W: AsyncWrite + Unpin + ?Sized>(w: &mut W, body: &[u8]) -> Result<()> {
    w.write_all(&(body.len() as u32).to_be_bytes()).await?;
    w.write_all(body).await?;
    w.flush().await?;
    Ok(())
}

/// Encode a frame's body, refusing one over [`MAX_PEER_FRAME`]. Split out so
/// a caller can find out a reply is too large *before* it is half-written.
pub fn encode(frame: &Frame) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(frame)
        .map_err(|e| AlleleError::Remote(format!("could not encode a frame: {e}")))?;
    if body.len() > MAX_PEER_FRAME {
        return Err(AlleleError::Remote(format!(
            "frame of {} bytes exceeds the {MAX_PEER_FRAME}-byte limit",
            body.len()
        )));
    }
    Ok(body)
}

/// Read one frame of at most [`MAX_FRAME`] bytes — the limit for anyone who
/// has not yet been admitted.
pub async fn read_frame<R: AsyncRead + Unpin + ?Sized>(r: &mut R) -> Result<Frame> {
    read_frame_within(r, MAX_FRAME).await
}

/// Read one frame of at most `limit` bytes. The length is checked before the
/// body is read or allocated.
pub async fn read_frame_within<R: AsyncRead + Unpin + ?Sized>(
    r: &mut R,
    limit: usize,
) -> Result<Frame> {
    decode(&read_body_within(r, limit).await?)
}

/// Read one frame's body, undecoded, so a caller can still answer a request
/// it cannot decode (see [`request_id`]).
pub async fn read_body_within<R: AsyncRead + Unpin + ?Sized>(
    r: &mut R,
    limit: usize,
) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len > limit {
        return Err(AlleleError::Remote(format!(
            "frame of {len} bytes exceeds the {limit}-byte limit"
        )));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(body)
}

pub fn decode(body: &[u8]) -> Result<Frame> {
    serde_json::from_slice(body)
        .map_err(|e| AlleleError::Remote(format!("could not decode a frame: {e}")))
}

/// The `id` of a body that is shaped like a request but did not decode — an
/// op this Allele does not know, say — so it can still be answered.
pub fn request_id(body: &[u8]) -> Option<u64> {
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "type")]
        kind: String,
        id: u64,
    }
    let env: Envelope = serde_json::from_slice(body).ok()?;
    (env.kind == "request").then_some(env.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::protocol::ErrorCode;

    #[tokio::test]
    async fn frames_round_trip() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        let hello = Frame::PairHello {
            v: PAIRING_VERSION,
            secret: "ABC".into(),
            machine_name: "Laptop".into(),
        };
        write_frame(&mut a, &hello).await.unwrap();
        write_frame(&mut a, &Frame::PairAck).await.unwrap();
        assert_eq!(read_frame(&mut b).await.unwrap(), hello);
        assert_eq!(read_frame(&mut b).await.unwrap(), Frame::PairAck);
    }

    /// Keystrokes are JSON strings, not arrays of numbers: a control byte
    /// costs six bytes, a printable one costs one. `paste` is left out when
    /// false, so a keystroke frame stays small.
    #[test]
    fn input_frames_encode_as_text() {
        let key = Frame::Input {
            text: "\u{3}".into(),
            paste: false,
        };
        let body = String::from_utf8(encode(&key).unwrap()).unwrap();
        assert_eq!(body, r#"{"type":"input","text":"\u0003"}"#);
        assert_eq!(decode(body.as_bytes()).unwrap(), key);

        let paste = Frame::Input {
            text: "a\nb".into(),
            paste: true,
        };
        assert_eq!(decode(&encode(&paste).unwrap()).unwrap(), paste);

        let refused = Frame::InputRefused {
            code: ErrorCode::PermissionDenied,
            message: "read only".into(),
        };
        let body = String::from_utf8(encode(&refused).unwrap()).unwrap();
        assert!(body.contains(r#""type":"input_refused""#), "{body}");
        assert!(body.contains(r#""code":"permission_denied""#), "{body}");
    }

    #[tokio::test]
    async fn an_oversized_length_is_refused_before_the_body_is_read() {
        let (mut a, mut b) = tokio::io::duplex(64);
        // Claim 1 GiB and send nothing more: the reader must fail on the
        // length alone rather than wait for, or allocate, the body.
        a.write_all(&(1u32 << 30).to_be_bytes()).await.unwrap();
        let err = read_frame(&mut b).await.unwrap_err().to_string();
        assert!(err.contains("exceeds"), "{err}");
    }

    /// A stranger is held to 4 KiB even though an admitted peer may send 1 MiB.
    #[tokio::test]
    async fn the_stranger_limit_is_the_default() {
        let (mut a, mut b) = tokio::io::duplex(64 * 1024);
        let big = Frame::PairHello {
            v: 1,
            secret: "A".repeat(MAX_FRAME),
            machine_name: String::new(),
        };
        write_frame(&mut a, &big).await.unwrap();
        write_frame(&mut a, &big).await.unwrap();
        assert!(read_frame(&mut b).await.is_err());

        let (mut a, mut b) = tokio::io::duplex(64 * 1024);
        write_frame(&mut a, &big).await.unwrap();
        assert_eq!(
            read_frame_within(&mut b, MAX_PEER_FRAME).await.unwrap(),
            big
        );
    }

    #[test]
    fn a_frame_over_the_peer_limit_is_not_encoded() {
        let huge = Frame::Refused {
            code: StreamRefusal::BadHello,
            message: "x".repeat(MAX_PEER_FRAME),
        };
        assert!(encode(&huge).is_err());
    }

    #[test]
    fn an_unknown_op_still_yields_its_request_id() {
        let body = br#"{"type":"request","id":42,"op":{"op":"sessions_teleport"}}"#;
        assert!(decode(body).is_err());
        assert_eq!(request_id(body), Some(42));
        assert_eq!(request_id(br#"{"type":"hello","id":1}"#), None);
        assert_eq!(request_id(b"not json"), None);
    }

    #[test]
    fn refusals_serialise_as_snake_case() {
        let json = serde_json::to_string(&Frame::PairRefused {
            reason: RefusalCode::TimedOut,
        })
        .unwrap();
        assert_eq!(json, r#"{"type":"pair_refused","reason":"timed_out"}"#);
    }

    /// The shapes in the ticket and the module docs, pinned: a client written
    /// against them must keep working.
    #[test]
    fn control_frames_have_the_documented_shape() {
        let client_hello = Frame::Hello {
            protocol: 1,
            machine_name: "Laptop".into(),
            permissions: None,
        };
        assert_eq!(
            serde_json::to_string(&client_hello).unwrap(),
            r#"{"type":"hello","protocol":1,"machine_name":"Laptop"}"#
        );
        let host_hello = Frame::Hello {
            protocol: 1,
            machine_name: "Studio".into(),
            permissions: Some(PeerPermissions::NEW_PEER),
        };
        assert_eq!(
            serde_json::to_string(&host_hello).unwrap(),
            r#"{"type":"hello","protocol":1,"machine_name":"Studio","permissions":{"view":true,"control":false,"agents":true}}"#
        );
        let request = Frame::Request {
            id: 7,
            by: None,
            op: Request::SessionsList,
        };
        assert_eq!(
            serde_json::to_string(&request).unwrap(),
            r#"{"type":"request","id":7,"op":{"op":"sessions_list"}}"#
        );
        // DEV-1194. The form above is what an older Allele sends.
        let by_agent = r#"{"type":"request","id":7,"by":"agent","op":{"op":"sessions_list"}}"#;
        let Frame::Request { id, op, .. } = request else {
            unreachable!()
        };
        let request = Frame::Request {
            id,
            by: Some(AskedBy::Agent),
            op,
        };
        assert_eq!(serde_json::to_string(&request).unwrap(), by_agent);
        assert_eq!(serde_json::from_str::<Frame>(by_agent).unwrap(), request);
        // Someone this Allele doesn't know is refused, not taken for one that
        // didn't say. The number is there to answer to.
        let by_other = by_agent.replace("agent", "robot");
        assert!(decode(by_other.as_bytes()).is_err());
        assert_eq!(request_id(by_other.as_bytes()), Some(7));
        let response = Frame::Response {
            id: 7,
            result: Response::Error {
                code: ErrorCode::PermissionDenied,
                message: "no".into(),
            },
        };
        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"type":"response","id":7,"result":{"result":"error","code":"permission_denied","message":"no"}}"#
        );
    }

    #[test]
    fn status_frames_have_the_documented_shape() {
        assert_eq!(
            serde_json::to_string(&Frame::SubscribeStatus).unwrap(),
            r#"{"type":"subscribe_status"}"#
        );
        let delta: Frame = StatusDelta {
            seq: 4,
            change: StatusChange::Removed { id: "s1".into() },
        }
        .into();
        assert_eq!(
            serde_json::to_string(&delta).unwrap(),
            r#"{"type":"status_delta","seq":4,"change":{"kind":"removed","id":"s1"}}"#
        );
        let snapshot: Frame = StatusSnapshot {
            seq: 3,
            sessions: vec![],
        }
        .into();
        let json = serde_json::to_vec(&snapshot).unwrap();
        assert_eq!(serde_json::from_slice::<Frame>(&json).unwrap(), snapshot);
    }

    #[test]
    fn a_create_request_round_trips_nested() {
        let frame = Frame::Request {
            id: 1,
            by: Some(AskedBy::Person),
            op: Request::SessionsCreate(crate::dispatch::protocol::CreateRequest {
                project: "allele".into(),
                name: "x".into(),
                prompt: "do it".into(),
                orchestration: crate::session::Orchestration::Nothing,
                caller_session_id: None,
                caller_reply_to: None,
                group: None,
                machine: None,
                chain: Vec::new(),
                session_id: None,
            }),
        };
        let json = serde_json::to_vec(&frame).unwrap();
        assert_eq!(serde_json::from_slice::<Frame>(&json).unwrap(), frame);
    }
}
