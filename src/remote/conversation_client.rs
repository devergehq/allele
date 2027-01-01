//! A remote session's conversation held open in a tab (DEV-1272): the client
//! side that keeps one host session's conversation streaming for as long as
//! its tab exists.
//!
//! ```text
//!   no link ──► Unreachable ◄────────────── link dropped
//!      │ link up                                 ▲
//!      ▼                                         │
//!   Connecting ──watch──► Live ──stream ended──► (link still up?)
//!      │ refused                                 │ yes
//!      ▼                                         ▼
//!   Unavailable(msg) / Unsupported ◄─────────────┘
//!      └── retried every RETRY, and at once on a new link
//! ```
//!
//! Everything received stays: a dropped link keeps the conversation on
//! screen, and the next stream resumes from the last line received
//! ([`ViewerTranscript`]). Lines are handed to the view as [`Feed`]s, in
//! order, through [`RemoteConversation::take_feed`]; the view lays them out
//! with the same code a local session uses.
//!
//! Dropping a [`RemoteConversation`] closes the stream. It never touches the
//! session.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};

use super::conversation::{
    AnswerOutcome, ConversationStatus, Feed, PanelAnswer, PanelFacts, ViewerTranscript,
};
use super::fetch::{Arriving, Fetched};
use super::files::Outgoing;
use super::follow::ScreenLink;
use super::screen::AbortOnDrop;
use super::wire::{read_frame_within, write_frame, Frame, MAX_PEER_FRAME};
use crate::dispatch::protocol::Response;
use crate::errors::{AlleleError, Result};
use crate::settings::AgentKind;

/// How long to wait before watching again after the host refused or ended
/// the stream while the connection stayed up.
const RETRY: Duration = Duration::from_secs(3);

/// After a stream ends, how long to wait for the link to drop too before
/// deciding the host ended it on purpose. A dying connection ends its
/// streams a moment before the follower notices.
const SETTLE: Duration = Duration::from_millis(500);

/// How long opening a stream may take.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// How long to wait for the host's first answer. An Allele from before
/// DEV-1272 closes the stream at once, so this only bounds a stuck host.
const FIRST_ANSWER: Duration = Duration::from_secs(10);

/// What a remote conversation tab is showing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConversationPhase {
    /// Asking the host for the conversation.
    Connecting,
    /// Streaming.
    Live,
    /// No connection to the host; showing what was received.
    Unreachable,
    /// Connected, but the host would not show this session, or stopped: its
    /// message. Retried.
    Unavailable(String),
    /// The host's Allele is older than conversation streams. Its screen
    /// still works.
    Unsupported,
}

impl Shared {
    fn enter(&mut self, phase: ConversationPhase) {
        if phase == ConversationPhase::Live {
            self.live_until = None;
        } else if self.phase == Some(ConversationPhase::Live) {
            self.live_until = Some(SystemTime::now());
        }
        self.phase = Some(phase);
    }

    /// The file asked for is here, or won't be.
    fn end_fetch(&mut self, file: std::result::Result<PathBuf, String>) {
        if let Some(arriving) = self.arriving.take() {
            let asked = arriving.asked.clone();
            self.fetched.push(Fetched { asked, file });
        }
    }

    /// Whether `id` is the file asked for last. Another's is out of date.
    fn awaits(&self, id: &str) -> bool {
        self.arriving.as_ref().is_some_and(|a| a.id == id)
    }
}

/// How much of the transcript has arrived.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Received {
    pub bytes: u64,
    /// How long it was when the stream opened, from a host that says.
    pub of: Option<u64>,
    /// When some of it last arrived, also part of a line.
    pub at: Option<Instant>,
}

#[derive(Default)]
struct Shared {
    received: Received,
    /// The end of a long transcript, while it arrives.
    end: ViewerTranscript,
    end_lines: Vec<Feed>,
    phase: Option<ConversationPhase>,
    transcript: ViewerTranscript,
    agent: Option<AgentKind>,
    status: Option<ConversationStatus>,
    /// The host's Allele can send what the side panel shows (DEV-1920).
    panel_offered: bool,
    /// The host takes files with a prompt (DEV-2018).
    files_offered: bool,
    /// The host sends files that the session names (DEV-2198).
    fetch_offered: bool,
    /// The one asked for now, and those that came or didn't, not yet taken.
    arriving: Option<Arriving>,
    fetched: Vec<Fetched>,
    /// How many streams there have been.
    streams: u64,
    /// The panel is on screen here.
    panel_wanted: bool,
    panel: Option<PanelFacts>,
    panel_answers: Vec<AnswerOutcome>,
    /// When the stream stopped being live, so what is shown is from then.
    live_until: Option<SystemTime>,
    /// Lines and clears not yet taken by the view, in order.
    feed: Vec<Feed>,
    /// Answers to this tab's Allow / Deny clicks, not yet taken.
    answers: Vec<(u64, AnswerOutcome)>,
    /// Answers to this tab's prompts, not yet taken.
    prompts: Vec<Response>,
    /// Where an `answer_permission` goes while a stream is open.
    outbox: Option<mpsc::Sender<Frame>>,
}

/// One host session's conversation, kept streaming while this lives.
pub struct RemoteConversation {
    rt: tokio::runtime::Handle,
    tick: watch::Sender<u64>,
    /// The files being sent.
    sending: Mutex<Option<AbortOnDrop>>,
    shared: Arc<Mutex<Shared>>,
    ticks: watch::Receiver<u64>,
    links: watch::Receiver<Option<Arc<ScreenLink>>>,
    _task: AbortOnDrop,
}

impl RemoteConversation {
    /// Stream `session_id`'s conversation over whatever link `links` holds,
    /// now and after every reconnect. `links` is
    /// [`HostFeeds::screen_link`](super::follow::HostFeeds::screen_link).
    pub fn open(
        rt: &tokio::runtime::Handle,
        links: watch::Receiver<Option<Arc<ScreenLink>>>,
        session_id: &str,
    ) -> Self {
        let shared = Arc::new(Mutex::new(Shared {
            phase: Some(ConversationPhase::Connecting),
            ..Default::default()
        }));
        let (tick_tx, ticks) = watch::channel(0u64);
        let current = links.clone();
        let task = rt.spawn(run(
            links,
            session_id.to_string(),
            Arc::clone(&shared),
            tick_tx.clone(),
        ));
        Self {
            rt: rt.clone(),
            tick: tick_tx,
            sending: Mutex::new(None),
            shared,
            ticks,
            links: current,
            _task: AbortOnDrop(task),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn phase(&self) -> ConversationPhase {
        self.lock()
            .phase
            .clone()
            .unwrap_or(ConversationPhase::Connecting)
    }

    /// Which agent wrote the transcript, once the host has said.
    pub fn agent(&self) -> Option<AgentKind> {
        self.lock().agent
    }

    /// What the session is doing and wants, as last received.
    pub fn status(&self) -> Option<ConversationStatus> {
        self.lock().status.clone()
    }

    /// Lines and clears received since the last call, in order.
    pub fn take_feed(&self) -> Vec<Feed> {
        std::mem::take(&mut self.lock().feed)
    }

    /// The host's answers to Allow / Deny since the last call.
    pub fn take_answers(&self) -> Vec<(u64, AnswerOutcome)> {
        std::mem::take(&mut self.lock().answers)
    }

    /// The host's answers to prompts sent since the last call.
    pub fn take_prompt_results(&self) -> Vec<Response> {
        std::mem::take(&mut self.lock().prompts)
    }

    /// Send a prompt. The host types it only if this Mac has `control` and
    /// the session is free to take one; its answer arrives through
    /// [`Self::take_prompt_results`]. `Err` when nothing left this Mac.
    pub fn send_prompt(&self, text: &str) -> Result<()> {
        fits(text)?;
        self.send(Frame::SendPrompt {
            text: text.to_string(),
            files: Vec::new(),
        })
    }

    /// Whether the host takes files with a prompt.
    pub fn offers_files(&self) -> bool {
        self.lock().files_offered
    }

    /// Whether the host sends files that the session names.
    pub fn offers_fetch(&self) -> bool {
        self.lock().fetch_offered
    }

    /// Ask for the file the conversation calls `path`, in place of any asked
    /// for before. It arrives through [`Self::take_fetched`]. `Err` when
    /// nothing left this Mac.
    pub fn fetch(&self, path: &str) -> Result<()> {
        if !self.offers_fetch() {
            let old = "the other Mac's Allele can't send files yet; update it first";
            return Err(AlleleError::Remote(old.into()));
        }
        fits(path)?;
        let arriving = Arriving::new(path);
        let (id, path) = (arriving.id.clone(), path.to_string());
        // First, so that the answer finds it.
        self.lock().arriving = Some(arriving);
        let asked = self.send(Frame::RequestFile { id, path });
        if asked.is_err() {
            self.lock().arriving = None;
        }
        asked
    }

    /// The path of the file on its way here.
    pub fn fetching(&self) -> Option<String> {
        self.lock().arriving.as_ref().map(|a| a.asked.clone())
    }

    /// The files that came, and why others didn't, since the last call.
    pub fn take_fetched(&self) -> Vec<Fetched> {
        std::mem::take(&mut self.lock().fetched)
    }

    /// Which stream this is. A prompt sent on an earlier one gets no answer.
    pub fn stream(&self) -> u64 {
        self.lock().streams
    }

    /// Like [`Self::send_prompt`], with `files`, which go first.
    pub fn send_with_files(&self, text: String, files: Vec<Outgoing>) -> Result<()> {
        fits(&text)?;
        if !self.lock().files_offered {
            let old = "the other Mac's Allele can't take files yet; update it first";
            return Err(AlleleError::Remote(old.into()));
        }
        let outbox = self.lock().outbox.clone();
        let outbox =
            outbox.ok_or_else(|| AlleleError::Remote("not connected to the other Mac".into()))?;
        let (shared, ticks) = (Arc::clone(&self.shared), self.tick.clone());
        let task = self.rt.spawn(async move {
            let send = |frame| {
                let outbox = outbox.clone();
                async move { outbox.send(frame).await.is_ok() }
            };
            match super::files::send_all(files, send).await {
                Ok(files) => {
                    let _ = outbox.send(Frame::SendPrompt { text, files }).await;
                }
                // The end of the stream says it.
                Err(None) => {}
                Err(Some(message)) => update(&shared, &ticks, |s| {
                    let code = crate::dispatch::protocol::ErrorCode::BadRequest;
                    s.prompts.push(Response::Error { code, message })
                }),
            }
        });
        *self.sending.lock().unwrap_or_else(PoisonError::into_inner) = Some(AbortOnDrop(task));
        Ok(())
    }

    fn send(&self, frame: Frame) -> Result<()> {
        let outbox = self.lock().outbox.clone();
        let outbox =
            outbox.ok_or_else(|| AlleleError::Remote("not connected to the other Mac".into()))?;
        outbox
            .try_send(frame)
            .map_err(|_| AlleleError::Remote("the link to the other Mac isn't keeping up".into()))
    }

    /// What the side panel shows, as last received. `None` from a host whose
    /// Allele is too old to send it.
    pub fn panel(&self) -> Option<PanelFacts> {
        self.lock().panel.clone()
    }

    /// Whether the host can send what the side panel shows.
    pub fn offers_panel(&self) -> bool {
        self.lock().panel_offered
    }

    /// Say whether the side panel is on screen. The host gathers what it
    /// shows only meanwhile.
    pub fn watch_panel(&self, on: bool) {
        let mut shared = self.lock();
        if std::mem::replace(&mut shared.panel_wanted, on) == on || !shared.panel_offered {
            return;
        }
        // With no stream open, the next one starts by asking.
        if let Some(outbox) = &shared.outbox {
            if outbox.try_send(Frame::WatchPanel { on }).is_err() {
                shared.panel_wanted = !on; // asked again at the next call
            }
        }
    }

    /// Send an answer given in the side panel. What came of it arrives
    /// through [`Self::take_panel_answers`].
    pub fn answer_panel(&self, answer: PanelAnswer) -> Result<()> {
        if !self.lock().panel_offered {
            let old = "the other Mac's Allele can't take this answer";
            return Err(AlleleError::Remote(old.into()));
        }
        self.send(Frame::AnswerPanel { answer })
    }

    pub fn take_panel_answers(&self) -> Vec<AnswerOutcome> {
        std::mem::take(&mut self.lock().panel_answers)
    }

    /// When what is shown was last current. `None` while it is, and before
    /// anything arrived.
    pub fn live_until(&self) -> Option<SystemTime> {
        self.lock().live_until
    }

    pub fn received(&self) -> Received {
        let shared = self.lock();
        Received {
            bytes: shared.transcript.main_bytes(),
            ..shared.received.clone()
        }
    }

    /// As if the host had sent `frame`.
    #[cfg(test)]
    pub fn receive(&self, frame: Frame) {
        apply(frame, &self.shared, &watch::channel(0).0);
    }

    /// Ticks on everything received and every phase change.
    pub fn ticks(&self) -> watch::Receiver<u64> {
        self.ticks.clone()
    }

    /// Direct or relayed, and the RTT, right now.
    pub fn path(&self) -> Option<super::transport::PathInfo> {
        self.links.borrow().as_ref().and_then(|link| link.path())
    }

    /// Allow once (`allow`) or Deny the permission prompt `prompt_id`. The
    /// host answers only if the session is still waiting on that prompt.
    /// `Err` when nothing left this Mac.
    pub fn answer(&self, prompt_id: u64, allow: bool) -> Result<()> {
        self.send(Frame::AnswerPermission { prompt_id, allow })
    }
}

fn tick(ticks: &watch::Sender<u64>) {
    ticks.send_modify(|n| *n = n.wrapping_add(1));
}

/// A message too large for the link would end it, so it is refused here.
fn fits(text: &str) -> Result<()> {
    match crate::dispatch::manage::too_long(text, allele_contract::PROMPT_MAX_CHARS) {
        Some(why) => Err(AlleleError::Remote(why)),
        None => Ok(()),
    }
}

fn update(shared: &Mutex<Shared>, ticks: &watch::Sender<u64>, f: impl FnOnce(&mut Shared)) {
    f(&mut shared.lock().unwrap_or_else(PoisonError::into_inner));
    tick(ticks);
}

fn set_phase(shared: &Mutex<Shared>, ticks: &watch::Sender<u64>, phase: ConversationPhase) {
    let mut s = shared.lock().unwrap_or_else(PoisonError::into_inner);
    if s.phase.as_ref() != Some(&phase) {
        s.enter(phase);
        drop(s);
        tick(ticks);
    }
}

/// How one stream on one link ended.
enum Ended {
    /// A different link (or none) is current: start over on it.
    LinkChanged,
    /// The host refused, or ended the stream while the link stayed up.
    Host(ConversationPhase),
}

async fn run(
    mut links: watch::Receiver<Option<Arc<ScreenLink>>>,
    session_id: String,
    shared: Arc<Mutex<Shared>>,
    ticks: watch::Sender<u64>,
) {
    loop {
        let link = links.borrow_and_update().clone();
        let Some(link) = link else {
            set_phase(&shared, &ticks, ConversationPhase::Unreachable);
            if links.changed().await.is_err() {
                return;
            }
            continue;
        };
        let ended = watch_once(&link, &session_id, &shared, &ticks, &mut links).await;
        update(&shared, &ticks, |s| {
            s.outbox = None;
            s.end_fetch(Err("the link to it was lost".into()));
        });
        match ended {
            Ended::LinkChanged => {}
            Ended::Host(phase) => {
                set_phase(&shared, &ticks, phase);
                tokio::select! {
                    _ = sleep(RETRY) => {}
                    changed = links.changed() => if changed.is_err() { return },
                }
            }
        }
    }
}

async fn watch_once(
    link: &Arc<ScreenLink>,
    session_id: &str,
    shared: &Arc<Mutex<Shared>>,
    ticks: &watch::Sender<u64>,
    links: &mut watch::Receiver<Option<Arc<ScreenLink>>>,
) -> Ended {
    // A refusal stays on screen while a retry is in flight.
    let shown = shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .phase
        .clone();
    if !matches!(
        shown,
        Some(ConversationPhase::Unavailable(_) | ConversationPhase::Unsupported)
    ) {
        set_phase(shared, ticks, ConversationPhase::Connecting);
    }
    let conn = link.connection();
    let stream = tokio::select! {
        opened = timeout(OPEN_TIMEOUT, conn.open_stream()) => match opened {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) => return Ended::Host(ConversationPhase::Unavailable(e.to_string())),
            Err(_) => return Ended::Host(ConversationPhase::Unavailable(
                "the other Mac didn't answer in time".into(),
            )),
        },
        _ = links.changed() => return Ended::LinkChanged,
    };
    let super::transport::PeerStream { mut send, recv } = stream;
    let resume = shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .transcript
        .resume();
    let hello = [
        Frame::WatchConversation {
            session_id: session_id.to_string(),
        },
        Frame::ResumeFrom {
            cursor: resume,
            end_first: true,
        },
    ];
    for frame in &hello {
        if write_frame(&mut send, frame).await.is_err() {
            return settle(links, false).await;
        }
    }

    // Frames are read by a task of their own and forwarded, so waiting for
    // "a frame or a click to send" never cancels a half-read frame.
    let (frames_tx, mut frames) = mpsc::channel::<Frame>(16);
    let _reader = AbortOnDrop(tokio::spawn(async move {
        let mut recv = recv;
        while let Ok(frame) = read_frame_within(&mut recv, MAX_PEER_FRAME).await {
            if frames_tx.send(frame).await.is_err() {
                return;
            }
        }
    }));
    let (out_tx, mut out) = mpsc::channel::<Frame>(8);

    // The host's first answer: open, or refused. An Allele from before this
    // stream existed just closes it.
    let first = tokio::select! {
        first = timeout(FIRST_ANSWER, frames.recv()) => first,
        _ = links.changed() => return Ended::LinkChanged,
    };
    let opened = match first {
        Ok(Some(frame)) => frame,
        Ok(None) => return settle(links, false).await,
        Err(_) => {
            return Ended::Host(ConversationPhase::Unavailable(
                "the other Mac didn't answer in time".into(),
            ))
        }
    };
    if let Some(ended) = apply(opened, shared, ticks) {
        return ended;
    }
    {
        let mut s = shared.lock().unwrap_or_else(PoisonError::into_inner);
        if s.panel_offered && s.panel_wanted {
            // The channel is new, so there is room.
            let _ = out_tx.try_send(Frame::WatchPanel { on: true });
        }
        s.outbox = Some(out_tx);
    }

    loop {
        tokio::select! {
            frame = frames.recv() => match frame {
                Some(frame) => {
                    if let Some(ended) = apply(frame, shared, ticks) {
                        let _ = send.shutdown().await;
                        return ended;
                    }
                }
                None => return settle(links, true).await,
            },
            Some(frame) = out.recv() => {
                if write_frame(&mut send, &frame).await.is_err() {
                    return settle(links, true).await;
                }
            }
            _ = links.changed() => return Ended::LinkChanged,
        }
    }
}

/// Fold one frame from the host into what the view sees. `Some` when the
/// stream is over.
fn apply(frame: Frame, shared: &Mutex<Shared>, ticks: &watch::Sender<u64>) -> Option<Ended> {
    match frame {
        Frame::ConversationOpen {
            transcript,
            agent,
            started_at_ms,
            fresh,
            panel,
            bytes,
            files,
            fetch,
        } => update(shared, ticks, |s| {
            let feed = s.transcript.open(&transcript, started_at_ms, fresh);
            s.received.of = bytes;
            s.end.open(&transcript, started_at_ms, true);
            s.end_lines.clear();
            s.feed.extend(feed);
            s.agent = Some(agent);
            s.enter(ConversationPhase::Live);
            s.panel_offered = panel;
            s.files_offered = files;
            s.fetch_offered = fetch;
            s.streams += 1;
            if !panel {
                s.panel = None;
            }
        }),
        Frame::ConversationStatus { status } => update(shared, ticks, |s| s.status = Some(status)),
        Frame::TranscriptLines { lines } => update(shared, ticks, |s| {
            let feed = s.transcript.lines(lines);
            s.feed.extend(feed);
            s.received.at = Some(Instant::now());
        }),
        Frame::TranscriptEnd { lines, last } => update(shared, ticks, |s| {
            let feed = s.end.lines(lines);
            s.end_lines.extend(feed);
            if last {
                let lines = std::mem::take(&mut s.end_lines);
                let read_to = s.end.main_bytes();
                s.feed.push(Feed::End { lines, read_to });
            }
        }),
        Frame::TranscriptReset {
            transcript,
            started_at_ms,
        } => update(shared, ticks, |s| {
            let feed = s.transcript.reset(&transcript, started_at_ms);
            s.feed.extend(feed);
            s.received.of = None;
        }),
        Frame::PermissionAnswered { prompt_id, outcome } => {
            update(shared, ticks, |s| s.answers.push((prompt_id, outcome)))
        }
        Frame::ConversationPanel { panel } => update(shared, ticks, |s| s.panel = Some(panel)),
        Frame::PanelAnswered { outcome } => {
            update(shared, ticks, |s| s.panel_answers.push(outcome))
        }
        Frame::FilePiece { piece } => update(shared, ticks, |s| {
            let arriving = s.arriving.as_mut().filter(|a| a.id == piece.id);
            match arriving.map(|a| a.take(&piece)) {
                Some(Ok(Some(path))) => s.end_fetch(Ok(path)),
                Some(Err(why)) => s.end_fetch(Err(why)),
                Some(Ok(None)) | None => {}
            }
        }),
        Frame::FileRefused { id, message } => update(shared, ticks, |s| {
            if s.awaits(&id) {
                s.end_fetch(Err(message));
            }
        }),
        Frame::PromptSent { result } => update(shared, ticks, |s| s.prompts.push(result)),
        Frame::ConversationRefused { message, .. } => {
            return Some(Ended::Host(ConversationPhase::Unavailable(message)))
        }
        other => tracing::debug!("remote: unexpected frame on a conversation stream: {other:?}"),
    }
    None
}

/// The stream ended. If the link follows within [`SETTLE`], the connection
/// died; otherwise the host ended it. `opened`: it had been going, so the
/// host stopped it; otherwise the host never understood the request, which
/// is an Allele from before conversation streams.
async fn settle(links: &mut watch::Receiver<Option<Arc<ScreenLink>>>, opened: bool) -> Ended {
    tokio::select! {
        _ = links.changed() => Ended::LinkChanged,
        _ = sleep(SETTLE) => Ended::Host(if opened {
            ConversationPhase::Unavailable("the other Mac stopped showing this session".into())
        } else {
            ConversationPhase::Unsupported
        }),
    }
}
