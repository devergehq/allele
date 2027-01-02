//! Managing a session after it exists: interrupt (DEV-430), and follow-up
//! prompt (DEV-1382).
//!
//! Interrupt is **dispatched-only**, on the same line as discard: an agent may
//! stop or remove only what agents created. A person at a paired Mac may stop
//! any session (DEV-1194). A prompt reaches any session,
//! whoever started it (DEV-1805): talking to a session is not stopping it. What
//! protects someone mid-thought in one is [`gate`], which types nothing while
//! their text is unsent.
//!
//! DEV-430 cut the prompt half because `SendMessage` already reached a
//! session. It reaches one only when the caller speaks Claude Code's messaging
//! socket, which `address.rs` calls a convention rather than a contract; a desk
//! integrating with Allele needs a path Allele owns. DEV-1382 adds it, typed
//! through [`pty::deliver`] like every other delivery, and refuses wherever an
//! Enter could answer something a person was meant to.

use crate::stream::Sender;
use std::time::{Duration, SystemTime};

use gpui::{AsyncApp, Context, WeakEntity};

use crate::app_state::AppState;
use crate::catch_up::facts::{TerminalAsk, WantsNow};
use crate::dispatch::protocol::{
    no_such_session, AskedBy, ErrorCode, InterruptedSession, Response, SessionState,
};
use crate::dispatch::{pty, queued, update_in_main_window};
use crate::session::{AttentionKind, Session, SessionStatus};
use crate::settings::AgentKind;
use crate::terminal::input_box::{self, InputBox};
use crate::terminal::pty_terminal::Typed;

/// How long to wait for an interrupted session to stop.
///
/// Short: Ctrl-C either lands quickly or the session was not doing what the
/// caller thought. A long wait would just delay reporting that.
const INTERRUPT_SETTLE: Duration = Duration::from_secs(10);

const POLL: Duration = Duration::from_millis(100);

/// How long to wait for a prompted session to start on its prompt.
///
/// Far shorter than creation's two minutes: this session is already up, its
/// input editor is drawn, and Claude reports the submit within a second. The
/// bracketed-paste wait inside [`pty::deliver`] (10 s at most) fits inside it.
const PROMPT_CONFIRM_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a session may go unheard from before `sessions_prompt` stops
/// calling it "still starting" and says a person is needed. The same budget
/// creation gives a cold agent to boot; past it, the agent is almost certainly
/// sitting on a startup dialog that only a person can dismiss.
const STARTUP_GRACE: Duration = super::create::PROMPT_CONFIRM_TIMEOUT;

/// How long after a person's last keystroke a session is left alone.
///
/// Covers the gap in which the screen and the session's status have not
/// caught up: a key not drawn yet, or Enter pressed and its hook not read yet.
const TYPING_SETTLE: Duration = Duration::from_secs(3);

/// How soon after Enter a turn has to start for that Enter to have started it.
///
/// Used only where the input box cannot be read. A later turn was started by
/// something else, and the Enter may have opened a menu that is still there.
const ENTER_STARTS_TURN: Duration = Duration::from_secs(10);

/// Look a session up and check that whoever asks may interrupt it.
///
/// Returns the session, or the response to send back.
fn claim<'a>(
    state: &'a AppState,
    session_id: &str,
    asked_by: Option<AskedBy>,
) -> Result<&'a Session, Response> {
    let session = find(state, session_id)?;
    if asked_by != Some(AskedBy::Person) {
        managed(session)?;
    }
    Ok(session)
}

/// Look a session up, whoever started it.
fn find<'a>(state: &'a AppState, session_id: &str) -> Result<&'a Session, Response> {
    state
        .projects
        .iter()
        .flat_map(|p| p.sessions.iter())
        .find(|s| s.id == session_id)
        .ok_or_else(|| no_such_session(session_id))
}

/// Refuse a session a person started: an agent stops only what agents created.
fn managed(session: &Session) -> Result<(), Response> {
    if !session.origin.is_dispatched() {
        return Err(Response::Error {
            code: ErrorCode::NotDispatched,
            message: format!(
                "session {:?} was started by a human — interrupting it is not an \
                 agent's to do",
                session.label
            ),
        });
    }
    Ok(())
}

pub(crate) fn spawn_interrupt(
    session_id: String,
    asked_by: Option<AskedBy>,
    reply: std::sync::mpsc::Sender<Response>,
    this: WeakEntity<AppState>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx| {
        let _ = reply.send(interrupt(session_id, asked_by, &this, cx).await);
    })
    .detach();
}

async fn interrupt(
    session_id: String,
    asked_by: Option<AskedBy>,
    this: &WeakEntity<AppState>,
    cx: &mut AsyncApp,
) -> Response {
    let claimed = update_in_main_window(this, cx, |state, _w, cx| {
        let (name, was) = match claim(state, &session_id, asked_by) {
            Ok(s) => (s.label.clone(), s.status),
            Err(r) => return Err(r),
        };
        // A suspended session has no PTY. Reporting "interrupted" when
        // nothing was written would be a lie a caller then acts on.
        if !pty::interrupt(state, &session_id, cx) {
            return Err(Response::Error {
                code: ErrorCode::Internal,
                message: format!("session {name:?} has no terminal attached to interrupt"),
            });
        }
        Ok((name, was))
    });
    let (name, was_state) = match claimed {
        Ok(Ok(v)) => v,
        Ok(Err(response)) => return response,
        Err(e) => return internal(e.to_string()),
    };

    // Only a session that was working has anything to stop. Waiting on an
    // idle one would report a settle that never had to happen.
    let mut now = was_state;
    if was_state == SessionStatus::Running {
        for _ in 0..(INTERRUPT_SETTLE.as_millis() / POLL.as_millis()) {
            cx.background_executor().timer(POLL).await;
            match update_in_main_window(this, cx, |state, _w, _cx| status_of(state, &session_id)) {
                Ok(Some(s)) if s != SessionStatus::Running => {
                    now = s;
                    break;
                }
                Ok(Some(s)) => now = s,
                Ok(None) => break,
                Err(e) => return internal(e.to_string()),
            }
        }
    }

    Response::Interrupted {
        session: InterruptedSession {
            session_id,
            name,
            was_state: SessionState::from(was_state),
            now_state: SessionState::from(now),
        },
    }
}

// ── sessions_prompt (DEV-1382) ──────────────────────────────────────────

/// Prompt a session for whoever asked: `sessions_prompt`, or the compose box on
/// a paired Mac (DEV-1272), with `control` checked on its stream.
pub(crate) fn spawn_prompt(
    session_id: String,
    prompt: String,
    from: Sender,
    reply: std::sync::mpsc::Sender<Response>,
    this: WeakEntity<AppState>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx| {
        let _ = reply.send(prompt_session(session_id, prompt, from, &this, cx).await);
    })
    .detach();
}

/// Why a prompt is too long to carry, or `None` when it is not.
pub(crate) fn too_long(prompt: &str, max_chars: usize) -> Option<String> {
    let chars = prompt.chars().count();
    (chars > max_chars).then(|| {
        format!("prompt is {chars} characters; Allele can carry {max_chars} in one message")
    })
}

/// What is wrong with a prompt before any session is looked at.
///
/// Control characters other than newline and tab are refused: inside a
/// bracketed paste they are noise, and outside one ESC, arrows and `\r` are
/// keystrokes that move through and select in a menu. A leading `/`, `!` or
/// `#` is refused because Claude Code reads it as a slash command, bash mode
/// or memory, none of which starts a turn Allele can confirm — and `!` runs a
/// shell command without a permission prompt.
pub(crate) fn check_prompt(prompt: &str, max_chars: usize) -> Result<(), Response> {
    let refuse = |message: String| {
        Err(Response::Error {
            code: ErrorCode::BadRequest,
            message,
        })
    };
    let text = prompt.trim_start();
    if text.trim_end().is_empty() {
        return refuse("prompt is empty".to_string());
    }
    if let Some(message) = too_long(prompt, max_chars) {
        return refuse(message);
    }
    if let Some(c) = prompt
        .chars()
        .find(|c| c.is_control() && *c != '\n' && *c != '\t')
    {
        return refuse(format!(
            "prompt contains the control character U+{:04X}; only newline and tab are allowed",
            c as u32
        ));
    }
    if let Some(lead) = text.chars().next().filter(|c| matches!(c, '/' | '!' | '#')) {
        return refuse(format!(
            "prompt starts with {lead:?}, which Claude Code reads as a command, bash mode or \
             memory rather than a message; start it with text"
        ));
    }
    Ok(())
}

/// What the gate needs to know about a session's terminal and its agent
/// process, which the session record does not hold.
#[derive(Debug, Clone, Copy)]
struct Terminal {
    /// A PTY with an agent process that has not exited.
    live: bool,
    /// Allele has had a hook event from that process. Until then `idle` is
    /// only the value a session starts with, and the agent may be on a
    /// startup dialog where Enter picks an option (`away::decide`).
    heard: bool,
    /// The terminal has bracketed paste on, so the prompt goes in as one
    /// paste rather than as keystrokes — and without `pty::deliver`'s 10 s
    /// wait for the mode, which would leave this gate's answer stale.
    accepts_paste: bool,
    /// It runs Claude Code, whose input box [`input_box`] can read.
    claude: bool,
    /// What its input box holds, read off the screen.
    input: InputBox,
    /// What a person last typed into it, at this Mac or a paired one.
    typed: Option<Typed>,
}

impl Terminal {
    fn of(state: &AppState, session: &Session, cx: &Context<AppState>) -> Self {
        let pid = crate::away::live_pid(session, cx);
        let view = session.terminal_view.as_ref();
        let screen = view.and_then(|v| v.read(cx).pty());
        Terminal {
            live: pid.is_some(),
            heard: pid.is_some() && session.remote_control.heard_from_pid == pid,
            accepts_paste: screen.is_some_and(pty::accepts_bracketed_paste),
            claude: runs_claude(state, session),
            input: screen.map_or(InputBox::NotFound, |p| input_box::read(&p.term.lock())),
            typed: screen.and_then(|p| p.typed()),
        }
    }
}

/// Whether nothing unsent stands in `session`'s input box and nothing else has
/// its keyboard. For what Allele types by itself once a session is idle: a held
/// answer, Away's command. It waits for the same as `sessions_prompt` does,
/// because behind a draft its Enter would send both (DEV-1851).
///
/// Another agent's box is never recognised, and there it does not wait: any
/// key, such as Enter to allow a tool, would hold the text back for good, and
/// nobody is told, as the sender of a refused `sessions_prompt` is.
pub(crate) fn box_is_free(state: &AppState, session: &Session, cx: &Context<AppState>) -> bool {
    let terminal = Terminal::of(state, session, cx);
    if let Some(line) = newly_missing_box(state, session, terminal) {
        tracing::warn!("{line}");
    }
    let unreadable = !terminal.claude && terminal.input == InputBox::NotFound;
    terminal.live && (unreadable || unsent_or_menu(session, terminal, SystemTime::now()).is_ok())
}

/// [`missing_box`], once for each time the session comes to rest:
/// [`box_is_free`] is asked every second and more.
fn newly_missing_box(state: &AppState, session: &Session, terminal: Terminal) -> Option<String> {
    let line = missing_box(session, terminal)?;
    let logged = &mut state.decisions.borrow_mut().missing_box_logged;
    let before = logged.insert(session.id.clone(), session.status_since);
    (before != Some(session.status_since)).then_some(line)
}

/// Whether Allele may type into `session` now. Decided before anything is
/// written, so every refusal leaves the terminal untouched.
///
/// **Every `awaiting_input` is refused**, including Claude's sixty-second
/// idle nudge. That state is where permission prompts and menus show, the
/// nudge is told apart from them by its notification text alone, and a later
/// notification rewrites the kind without a status change. After a finished
/// turn the nudge is absorbed and the session stays `response_ready`, so the
/// strict reading costs only sessions whose turn never completed.
///
/// The menu check reads [`crate::catch_up::gather::wants_from_session`], the
/// source the catch-up strip draws "only the terminal can answer this" from,
/// and a blocking attention context on any status refuses too: it cannot
/// outlive `awaiting_input` today, so that costs nothing until a new status
/// path forgets to clear one.
///
/// `last_typed` is when Allele last typed into this session — a decision's
/// answer or an earlier `sessions_prompt` (`decisions.last_sent`). Until the
/// session's status has moved since, that text may still be sitting in the
/// input box, and a second paste would be submitted with it as one message.
///
/// A person's own draft is told by [`unsent_or_menu`] (DEV-1805).
///
/// `may_queue` is what [`may_queue`] says of the sender: Claude Code keeps what
/// is typed while it works and takes it when it can, so there it may go in.
/// Everything else is checked the same: a permission prompt, a menu or a draft
/// refuses every sender.
///
/// **`session_busy` means it will clear by itself; `session_awaiting_person`
/// means it will not.** An unheard session and unsent text are both "busy"
/// only for as long as the ordinary case takes — [`STARTUP_GRACE`] to boot,
/// [`PROMPT_CONFIRM_TIMEOUT`] to start on a paste. Past that, only a person
/// dismissing a dialog or pressing Enter clears them, and a caller following
/// the ticket's table should stop retrying and fall back.
fn gate(
    session: &Session,
    terminal: Terminal,
    last_typed: Option<SystemTime>,
    may_queue: bool,
    now: SystemTime,
) -> Result<(), Response> {
    let older_than = |t: SystemTime, d: Duration| now.duration_since(t).is_ok_and(|age| age > d);
    let name = &session.label;
    let refuse = |code: ErrorCode, message: String| Err(Response::Error { code, message });
    let awaiting = |what: &str| {
        refuse(
            ErrorCode::SessionAwaitingPerson,
            format!(
                "session {name:?} is waiting on {what}; Enter there would answer it, so \
                 nothing was typed"
            ),
        )
    };
    let wants = crate::catch_up::gather::wants_from_session(session);
    match session.status {
        SessionStatus::Suspended | SessionStatus::Done => {
            return refuse(
                ErrorCode::SessionNotLive,
                format!(
                    "session {name:?} is {}; there is no agent process to type into",
                    wire_name(session.status)
                ),
            )
        }
        _ if !terminal.live => {
            return refuse(
                ErrorCode::SessionNotLive,
                format!("session {name:?} has no live agent process to type into"),
            )
        }
        _ => {}
    }
    if !terminal.heard {
        if older_than(session.status_since, STARTUP_GRACE) {
            return awaiting(
                "a startup dialog, most likely — Allele has not heard from its agent in over \
                 two minutes",
            );
        }
        return refuse(
            ErrorCode::SessionBusy,
            format!(
                "session {name:?} has not finished starting — Allele has not heard from its \
                 agent yet; try again shortly"
            ),
        );
    }
    let may_queue = may_queue && terminal.claude;
    match session.status {
        SessionStatus::Running if may_queue => {}
        SessionStatus::Running => {
            return refuse(
                ErrorCode::SessionBusy,
                format!("session {name:?} is running; try again once it finishes"),
            )
        }
        SessionStatus::AwaitingInput => {
            return match (&wants, session.attention_context.as_ref().map(|c| c.kind)) {
                (WantsNow::Permission { .. }, _) => awaiting("a permission prompt"),
                (
                    WantsNow::TerminalOnly {
                        ask: TerminalAsk::Plan,
                    },
                    _,
                ) => awaiting("a plan approval menu"),
                (WantsNow::TerminalOnly { .. }, _) => awaiting("a question menu"),
                (_, Some(AttentionKind::Idle)) => awaiting(
                    "input (Claude's idle notice, which Allele cannot tell apart from a \
                     prompt with certainty)",
                ),
                _ => awaiting("input, and Allele cannot tell on what"),
            }
        }
        SessionStatus::Idle | SessionStatus::ResponseReady => {}
        // Refused above, before the heard check.
        SessionStatus::Suspended | SessionStatus::Done => {}
    }
    if let Some(sent) = last_typed.filter(|sent| session.status_since <= *sent) {
        if older_than(sent, PROMPT_CONFIRM_TIMEOUT) {
            return awaiting(
                "Enter: text Allele typed into it earlier never started, and is most likely \
                 sitting unsent in its input box",
            );
        }
        return refuse(
            ErrorCode::SessionBusy,
            format!(
                "Allele typed into session {name:?} moments ago and has not seen it start on \
                 that yet; try again shortly"
            ),
        );
    }
    match wants {
        WantsNow::Permission { .. } => return awaiting("a permission prompt"),
        WantsNow::TerminalOnly { .. } => return awaiting("a menu"),
        WantsNow::Working { .. } if may_queue => {}
        WantsNow::Working { .. } => {
            return refuse(
                ErrorCode::SessionBusy,
                format!("session {name:?} is working; try again once it finishes"),
            )
        }
        // Reopened after a quit and waiting for a prompt; the status check
        // below still refuses it while it is starting (DEV-1449).
        WantsNow::Nothing { .. } | WantsNow::Interrupted { .. } => {}
    }
    if session
        .attention_context
        .as_ref()
        .is_some_and(|c| c.kind.is_blocking())
    {
        return awaiting("a prompt");
    }
    unsent_or_menu(session, terminal, now)?;
    if !terminal.accepts_paste {
        return refuse(
            ErrorCode::SessionNotLive,
            format!(
                "session {name:?}'s terminal is not accepting a paste, so there is no agent \
                 input editor to type into"
            ),
        );
    }
    Ok(())
}

/// Refuse while a person's text may be unsent in the session, or something
/// other than its input box has the keyboard (DEV-1805).
///
/// The screen decides, because only it shows that a draft was deleted. A Claude
/// session whose box is not on screen takes nothing: a permission prompt is
/// drawn instead of the box, a moment before its hook is read, and Enter there
/// picks "Yes". That is `session_busy`, because it usually passes: the box
/// comes back, or the hook arrives and the status says a person is needed.
///
/// Another agent's box is never recognised. There, anything a person typed
/// counts as unsent, unless it ended in Enter and a turn started at once. A
/// turn alone proves nothing: another agent's message, or a background task
/// that finished, starts one with the draft still there. With nothing ever
/// typed there is no draft, and the prompt goes in as it did before this
/// check; a menu that no hook reported is not seen.
fn unsent_or_menu(session: &Session, terminal: Terminal, now: SystemTime) -> Result<(), Response> {
    let name = &session.label;
    let busy = |why: &str| {
        Err(Response::Error {
            code: ErrorCode::SessionBusy,
            message: format!("{why} in session {name:?}, so nothing was typed; try again later"),
        })
    };
    // A clock set back reads as just typed: wait rather than guess.
    let settling = terminal.typed.is_some_and(|t| {
        now.duration_since(t.at)
            .map_or(true, |age| age < TYPING_SETTLE)
    });
    match terminal.input {
        InputBox::Draft => busy("there is unsent text"),
        _ if settling => busy("someone was typing a moment ago"),
        InputBox::Empty => Ok(()),
        InputBox::Elsewhere => Err(Response::Error {
            code: ErrorCode::SessionAwaitingPerson,
            message: format!(
                "session {name:?} has a menu or dialog open; Enter there would answer it, so \
                 nothing was typed"
            ),
        }),
        InputBox::NotFound if terminal.claude => busy("Claude Code's input box is not on screen"),
        InputBox::NotFound
            if terminal
                .typed
                .is_some_and(|t| !sent(t, session.turn_started_at)) =>
        {
            busy("someone typed, and Allele cannot see that it was sent")
        }
        InputBox::NotFound => Ok(()),
    }
}

/// What to log when a Claude session that is between turns shows no input box.
///
/// One such line is a dialog, `/model`, a draft as tall as the window or a
/// session still drawing. Many of them, with the box plainly there, mean that Claude Code draws
/// it differently now, and every prompt to every Claude session is refused
/// until [`input_box`] knows the new shape.
fn missing_box(session: &Session, terminal: Terminal) -> Option<String> {
    let between_turns = matches!(
        session.status,
        SessionStatus::Idle | SessionStatus::ResponseReady
    );
    (between_turns
        && terminal.live
        && terminal.heard
        && terminal.claude
        && terminal.input == InputBox::NotFound)
        .then(|| {
            format!(
                "session {} is between turns, but Allele finds no Claude Code input box on its \
                 screen, so it types nothing there. If the box is there, this Claude Code draws it differently: terminal::input_box needs updating",
                session.id
            )
        })
}

/// Whether what a person typed went out with the last turn.
fn sent(typed: Typed, turn_started_at: Option<SystemTime>) -> bool {
    typed.enter
        && turn_started_at
            .and_then(|start| start.duration_since(typed.at).ok())
            .is_some_and(|gap| gap <= ENTER_STARTS_TURN)
}

/// Whether the session runs Claude Code. One with no recorded agent does, as
/// for its hook events: it is only asked about once those have been heard.
pub(crate) fn runs_claude(state: &AppState, session: &Session) -> bool {
    session
        .agent_id
        .as_deref()
        .and_then(|id| state.user_settings.agents.iter().find(|a| a.id == id))
        .is_none_or(|a| a.kind == AgentKind::Claude)
}

fn wire_name(status: SessionStatus) -> String {
    serde_json::to_value(SessionState::from(status))
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// What the confirmation wait compares.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Seen {
    status: SessionStatus,
    turn: u64,
    since: SystemTime,
    attention: Option<AttentionKind>,
}

impl Seen {
    fn of(session: &Session) -> Self {
        Seen {
            status: session.status,
            turn: session.turn,
            since: session.status_since,
            attention: session.attention_context.as_ref().map(|c| c.kind),
        }
    }
}

/// Whether the session has visibly started on the prompt since `before`.
///
/// It must have *moved* — a new turn, or a status change — and landed
/// somewhere only a submitted prompt leads: `running`, `response_ready`, or a
/// blocking `awaiting_input`. A turn counter is checked as well as the status
/// because a quick turn can go `response_ready` → `running` →
/// `response_ready` between two looks. An idle nudge is not evidence: it is
/// what an unsent prompt sitting in the input box produces a minute later.
///
/// **Known limit:** Allele does not record which text a turn started on, so a
/// turn the agent starts by itself inside the window (a background task
/// finishing, say) also reads as confirmation. The `prompted` answer means
/// "the session started a turn after the paste", not "it read this text".
fn landed(before: Seen, after: Seen) -> bool {
    let moved =
        after.turn > before.turn || after.status != before.status || after.since > before.since;
    // The turn it was working on ending, or asking something, says nothing
    // about a message typed during it.
    let moved = moved && (before.status != SessionStatus::Running || after.turn > before.turn);
    moved
        && match after.status {
            SessionStatus::Running | SessionStatus::ResponseReady => true,
            SessionStatus::AwaitingInput => after.attention.is_some_and(|k| k.is_blocking()),
            SessionStatus::Idle | SessionStatus::Suspended | SessionStatus::Done => false,
        }
}

/// Whether a message from `from` may go to a session that is working, for
/// Claude Code to queue: a person's (DEV-2016), and another session's, on this
/// Mac or a paired one (DEV-2335).
///
/// Programs on the socket, the Floor among them, are promised `session_busy`
/// by the contract and try again themselves. Allele's own carry-on counts on
/// the refusal: a session at work needs no telling.
fn may_queue(from: &Sender) -> bool {
    match from {
        Sender::You | Sender::Session(_) => true,
        Sender::Floor | Sender::Allele | Sender::Program(_) | Sender::ClaudeCode => false,
    }
}

pub(crate) async fn prompt_session(
    session_id: String,
    prompt: String,
    from: Sender,
    this: &WeakEntity<AppState>,
    cx: &mut AsyncApp,
) -> Response {
    if let Err(response) = check_prompt(&prompt, allele_contract::PROMPT_MAX_CHARS) {
        return response;
    }

    // Gate, record and paste in one foreground update, so nothing can change
    // the session between deciding it is safe and handing the bytes over.
    let delivered = update_in_main_window(this, cx, |state, _w, cx| {
        let session = find(state, &session_id)?;
        let view = session.terminal_view.clone();
        let terminal = Terminal::of(state, session, cx);
        let last_typed = state
            .decisions
            .borrow()
            .last_sent
            .get(&session_id)
            .map(|s| s.at);
        if let Some(line) = missing_box(session, terminal) {
            tracing::warn!("{line}");
        }
        let now = SystemTime::now();
        gate(session, terminal, last_typed, may_queue(&from), now)?;
        let before = Seen::of(session);
        let name = session.label.clone();
        // Where Claude Code writes that it queued the text.
        let queue = (session.status == SessionStatus::Running)
            .then(|| state.transcript_of(&session_id))
            .flatten()
            .map(|transcript| queued::Watch::new(transcript, &prompt));
        let Some(view) = view else {
            return Err(internal("terminal vanished while being checked".into()));
        };
        // Shared with the decision sweep, so neither types on top of the
        // other's unsent text, and a second prompt is refused until this one
        // has visibly started — however long that takes.
        state.decisions.borrow_mut().last_sent.insert(
            session_id.clone(),
            crate::decisions::Sent {
                at: SystemTime::now(),
                turn: before.turn,
            },
        );
        crate::senders::record(&session_id, &from, &prompt);
        // No Enter retries. Creation can re-send Enter because nobody is at a
        // new session yet; here a retry that lands after the prompt has
        // started could answer the permission prompt it raised.
        match view.read(cx).pty() {
            Some(screen) if terminal.claude => pty::paste_and_submit(screen, &prompt),
            // Whether another agent takes both in one write is not known, so
            // it keeps the gap. With bracketed paste already on, this writes on
            // its first tick rather than after its 10 s wait for the mode.
            _ => pty::deliver(&view, prompt, &[], cx),
        }
        Ok((name, before, queue))
    });
    let (name, before, mut queue) = match delivered {
        Ok(Ok(v)) => v,
        Ok(Err(response)) => return response,
        Err(e) => return internal(e.to_string()),
    };

    for _ in 0..(PROMPT_CONFIRM_TIMEOUT.as_millis() / POLL.as_millis()) {
        cx.background_executor().timer(POLL).await;
        let mut is_queued = false;
        if let Some(mut watch) = queue.take() {
            let look = async move {
                let found = watch.look();
                (watch, found)
            };
            let (watch, found) = cx.background_executor().spawn(look).await;
            (queue, is_queued) = (Some(watch), found);
        }
        let seen = update_in_main_window(this, cx, |state, _w, _cx| {
            let sessions = state.projects.iter().flat_map(|p| p.sessions.iter());
            let seen = sessions.into_iter().find(|s| s.id == session_id);
            let seen = seen.map(Seen::of);
            if is_queued {
                // It left the input box, so the next one may go in.
                let mut decisions = state.decisions.borrow_mut();
                decisions.last_sent.remove(&session_id);
            }
            seen
        });
        match seen {
            Ok(Some(after)) if is_queued || landed(before, after) => {
                return Response::Prompted {
                    session: InterruptedSession {
                        session_id,
                        name,
                        was_state: SessionState::from(before.status),
                        now_state: SessionState::from(after.status),
                    },
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                return internal(format!(
                    "session {name:?} disappeared before its prompt was confirmed"
                ))
            }
            Err(e) => return internal(e.to_string()),
        }
    }

    Response::Error {
        code: ErrorCode::PromptDeliveryUnconfirmed,
        message: format!(
            "the prompt was typed into session {name:?}, but Allele did not see it start \
             within {}s. It is most likely sitting unsent in the input box; Enter in that \
             session will send it. Until it does, further prompts are refused and answers \
             from the decision list are held, so it cannot arrive twice",
            PROMPT_CONFIRM_TIMEOUT.as_secs()
        ),
    }
}

fn status_of(state: &AppState, session_id: &str) -> Option<SessionStatus> {
    state
        .projects
        .iter()
        .flat_map(|p| p.sessions.iter())
        .find(|s| s.id == session_id)
        .map(|s| s.status)
}

fn internal(message: String) -> Response {
    Response::Error {
        code: ErrorCode::Internal,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As for a prompt that an agent sends.
    fn gate(
        session: &Session,
        terminal: Terminal,
        last_typed: Option<SystemTime>,
        now: SystemTime,
    ) -> Result<(), Response> {
        super::gate(session, terminal, last_typed, false, now)
    }

    #[test]
    fn a_message_that_may_queue_joins_a_working_session() {
        let ask = |s: &Session, terminal, may_queue| {
            code(super::gate(s, terminal, None, may_queue, SystemTime::now()))
        };
        let working = session(SessionStatus::Running);
        assert_eq!(ask(&working, READY, true), None);
        assert_eq!(ask(&working, READY, false), Some(ErrorCode::SessionBusy));

        let with = |input| Terminal { input, ..READY };
        let refused = [
            (with(InputBox::Draft), ErrorCode::SessionBusy),
            (with(InputBox::NotFound), ErrorCode::SessionBusy),
            (with(InputBox::Elsewhere), ErrorCode::SessionAwaitingPerson),
            // Whether another agent queues is not known.
            (
                Terminal {
                    claude: false,
                    ..READY
                },
                ErrorCode::SessionBusy,
            ),
        ];
        for (terminal, why) in refused {
            assert_eq!(ask(&working, terminal, true), Some(why), "{terminal:?}");
        }
        for tool in ["Bash", "ExitPlanMode", "AskUserQuestion"] {
            let waiting = waiting_on(Some(tool), AttentionKind::Permission);
            let answer = ask(&waiting, READY, true);
            assert_eq!(answer, Some(ErrorCode::SessionAwaitingPerson), "{tool}");
        }
    }

    #[test]
    fn people_and_sessions_queue_and_programs_do_not() {
        for from in [
            Sender::You,
            Sender::Session(None),
            Sender::Session(Some("Lead (Studio)".into())),
        ] {
            assert!(super::may_queue(&from), "{from:?}");
        }
        for from in [
            Sender::Floor,
            Sender::Allele,
            Sender::ClaudeCode,
            Sender::Program(None),
            Sender::Program(Some("desk".into())),
        ] {
            assert!(!super::may_queue(&from), "{from:?}");
        }
    }

    #[test]
    fn a_working_session_moving_on_does_not_confirm_a_message() {
        let before = Seen::of(&session(SessionStatus::Running));
        let mut ended = session(SessionStatus::ResponseReady);
        ended.turn = before.turn;
        assert!(!landed(before, Seen::of(&ended)));
        ended.turn += 1;
        assert!(landed(before, Seen::of(&ended)), "a turn of its own");
    }

    /// Escape, not Ctrl-C. Claude Code's UI says "esc to interrupt" while it
    /// works, and two Ctrl-Cs in quick succession exit it outright — which an
    /// automated caller retrying an interrupt would trigger, killing the
    /// session instead of stopping its turn.
    #[test]
    fn interrupt_sends_escape_not_ctrl_c() {
        assert_eq!(crate::dispatch::pty::INTERRUPT, b"\x1b");
        assert_ne!(crate::dispatch::pty::INTERRUPT, [0x03]);
    }

    // ── sessions_prompt (DEV-1382) ──

    use crate::session::{AttentionContext, SessionOrigin};

    /// A live Claude at its prompt: process up, heard from, bracketed paste on.
    const READY: Terminal = Terminal {
        live: true,
        heard: true,
        accepts_paste: true,
        claude: true,
        input: InputBox::Empty,
        typed: None,
    };

    fn session(status: SessionStatus) -> Session {
        let now = SystemTime::now();
        let mut s = Session::suspended_from_persisted(
            "s1".into(),
            "Review acme/portal#514".into(),
            now,
            now,
            Duration::ZERO,
            None,
            crate::session::Orchestration::Full,
        );
        s.status = status;
        s.origin = SessionOrigin::Dispatched {
            by_session_id: "parent".into(),
            by_label: "Dispatcher".into(),
            depth: 1,
            chain: Vec::new(),
        };
        s
    }

    fn waiting_on(tool: Option<&str>, kind: AttentionKind) -> Session {
        let mut s = session(SessionStatus::AwaitingInput);
        s.attention_context = Some(AttentionContext {
            kind,
            tool_name: tool.map(str::to_string),
            tool_input_summary: None,
            message: None,
            request: None,
            menu: None,
            prompt_id: 1,
        });
        s
    }

    fn code(r: Result<(), Response>) -> Option<ErrorCode> {
        match r {
            Ok(()) => None,
            Err(Response::Error { code, .. }) => Some(code),
            Err(other) => panic!("refused with {other:?}"),
        }
    }

    fn gate_ready(s: &Session) -> Option<ErrorCode> {
        code(gate(s, READY, None, SystemTime::now()))
    }

    #[test]
    fn a_finished_turn_or_a_fresh_session_takes_a_prompt() {
        assert_eq!(gate_ready(&session(SessionStatus::ResponseReady)), None);
        assert_eq!(gate_ready(&session(SessionStatus::Idle)), None);
    }

    /// F1 of the self-review: before the agent's first hook, `idle` is only
    /// the value a session starts with, and it may be on a startup dialog
    /// (MCP approval, trust, onboarding) where Enter picks an option.
    #[test]
    fn a_session_not_yet_heard_from_is_busy() {
        let unheard = Terminal {
            heard: false,
            ..READY
        };
        for status in [SessionStatus::Idle, SessionStatus::ResponseReady] {
            assert_eq!(
                code(gate(&session(status), unheard, None, SystemTime::now())),
                Some(ErrorCode::SessionBusy),
                "{status:?}"
            );
        }
    }

    /// The idle nudge is told apart from a permission prompt by its text
    /// alone, and a later notification can relabel an open prompt. So every
    /// `awaiting_input` is refused, as the ticket's acceptance criteria say.
    #[test]
    fn every_awaiting_input_waits_for_a_person() {
        for s in [
            waiting_on(None, AttentionKind::Idle),
            waiting_on(Some("Bash"), AttentionKind::Permission),
            waiting_on(Some("ExitPlanMode"), AttentionKind::Question),
            waiting_on(Some("AskUserQuestion"), AttentionKind::Question),
            session(SessionStatus::AwaitingInput),
        ] {
            assert_eq!(
                gate_ready(&s),
                Some(ErrorCode::SessionAwaitingPerson),
                "{:?}",
                s.attention_context.as_ref().map(|c| c.kind)
            );
        }
    }

    #[test]
    fn a_working_session_is_busy() {
        assert_eq!(
            gate_ready(&session(SessionStatus::Running)),
            Some(ErrorCode::SessionBusy)
        );
    }

    /// A blocking context outside `awaiting_input` cannot happen today; if a
    /// new status path ever leaves one behind, refusing is the safe reading.
    #[test]
    fn a_menu_left_open_on_a_finished_turn_is_refused() {
        let mut s = waiting_on(Some("AskUserQuestion"), AttentionKind::Question);
        s.status = SessionStatus::ResponseReady;
        assert_eq!(gate_ready(&s), Some(ErrorCode::SessionAwaitingPerson));
    }

    #[test]
    fn a_session_with_no_process_is_not_live() {
        for status in [SessionStatus::Suspended, SessionStatus::Done] {
            assert_eq!(
                gate_ready(&session(status)),
                Some(ErrorCode::SessionNotLive),
                "{status:?}"
            );
        }
        let dead = Terminal {
            live: false,
            heard: false,
            accepts_paste: false,
            ..READY
        };
        assert_eq!(
            code(gate(
                &session(SessionStatus::ResponseReady),
                dead,
                None,
                SystemTime::now()
            )),
            Some(ErrorCode::SessionNotLive)
        );
    }

    /// F4: without bracketed paste the prompt would go in as keystrokes, and
    /// only after `pty::deliver`'s 10 s wait — by when this answer is stale.
    #[test]
    fn a_terminal_not_accepting_a_paste_is_refused() {
        let plain = Terminal {
            accepts_paste: false,
            ..READY
        };
        assert_eq!(
            code(gate(
                &session(SessionStatus::ResponseReady),
                plain,
                None,
                SystemTime::now()
            )),
            Some(ErrorCode::SessionNotLive)
        );
    }

    /// F2: text Allele typed — a decision's answer or an earlier prompt — may
    /// still be in the input box until the session's status moves. Pasting
    /// again would submit both as one message, however long ago it was sent.
    #[test]
    fn text_typed_and_not_yet_started_on_holds_the_session() {
        let s = session(SessionStatus::ResponseReady);
        let sent = s.status_since + Duration::from_secs(90);
        let soon = sent + Duration::from_secs(5);
        assert_eq!(
            code(gate(&s, READY, Some(sent), soon)),
            Some(ErrorCode::SessionBusy)
        );
        assert_eq!(
            code(gate(&s, READY, Some(s.status_since), s.status_since)),
            Some(ErrorCode::SessionBusy),
            "a send in the same instant is not settled"
        );
        let before_status = s.status_since - Duration::from_secs(1);
        assert_eq!(code(gate(&s, READY, Some(before_status), soon)), None);
    }

    /// N2 of the self-review: past the confirmation window, unsent text clears
    /// only when a person presses Enter. `session_busy` would have a caller
    /// retry forever; `session_awaiting_person` tells it to fall back.
    #[test]
    fn text_unsent_past_the_confirmation_window_needs_a_person() {
        let s = session(SessionStatus::ResponseReady);
        let sent = s.status_since + Duration::from_secs(1);
        let later = sent + PROMPT_CONFIRM_TIMEOUT + Duration::from_secs(1);
        assert_eq!(
            code(gate(&s, READY, Some(sent), later)),
            Some(ErrorCode::SessionAwaitingPerson)
        );
    }

    /// N2: a session unheard from for longer than an agent takes to boot is
    /// on a startup dialog, which only a person can dismiss.
    /// Round 3, R2: a resumed session reads `running` before its agent's first
    /// hook, so the heard check has to come before the status arms or a
    /// resume stuck on a dialog would answer `session_busy` for good.
    #[test]
    fn a_resumed_session_on_a_dialog_needs_a_person_too() {
        let unheard = Terminal {
            heard: false,
            ..READY
        };
        let s = session(SessionStatus::Running);
        let later = s.status_since + STARTUP_GRACE + Duration::from_secs(1);
        assert_eq!(
            code(gate(&s, unheard, None, later)),
            Some(ErrorCode::SessionAwaitingPerson)
        );
        assert_eq!(
            code(gate(&s, unheard, None, s.status_since)),
            Some(ErrorCode::SessionBusy)
        );
    }

    #[test]
    fn a_session_unheard_from_past_startup_needs_a_person() {
        let unheard = Terminal {
            heard: false,
            ..READY
        };
        let s = session(SessionStatus::Idle);
        let later = s.status_since + STARTUP_GRACE + Duration::from_secs(1);
        assert_eq!(
            code(gate(&s, unheard, None, later)),
            Some(ErrorCode::SessionAwaitingPerson)
        );
    }

    // ── A person's unsent text (DEV-1805) ──

    /// `gate` for a finished turn whose last turn started 100 s ago.
    fn gate_typed(input: InputBox, typed_secs_ago: Option<u64>) -> Option<ErrorCode> {
        gate_key(input, typed_secs_ago, true)
    }

    fn gate_key(input: InputBox, typed_secs_ago: Option<u64>, enter: bool) -> Option<ErrorCode> {
        let now = SystemTime::now();
        let mut s = session(SessionStatus::ResponseReady);
        s.origin = SessionOrigin::Human;
        s.turn_started_at = Some(now - Duration::from_secs(100));
        let terminal = Terminal {
            // Only another agent gets past a box that is not found.
            claude: input != InputBox::NotFound,
            input,
            typed: typed_secs_ago.map(|ago| Typed {
                at: now - Duration::from_secs(ago),
                enter,
            }),
            ..READY
        };
        code(gate(&s, terminal, None, now))
    }

    /// However long ago it was typed, and also when no keystroke was seen: an
    /// interrupt can put a message back in the box.
    #[test]
    fn unsent_text_is_busy_for_as_long_as_it_is_there() {
        for typed in [None, Some(1), Some(50), Some(5_000)] {
            assert_eq!(
                gate_typed(InputBox::Draft, typed),
                Some(ErrorCode::SessionBusy),
                "{typed:?}"
            );
        }
    }

    /// The box on screen is empty again, so the draft was sent or deleted.
    #[test]
    fn a_deleted_draft_no_longer_holds_the_session() {
        assert_eq!(gate_typed(InputBox::Empty, Some(50)), None);
        assert_eq!(gate_typed(InputBox::Empty, None), None);
    }

    /// The screen and the status both lag the keyboard for a moment.
    #[test]
    fn a_keystroke_a_moment_ago_is_busy_whatever_the_screen_says() {
        for input in [InputBox::Empty, InputBox::Elsewhere, InputBox::NotFound] {
            assert_eq!(
                gate_typed(input, Some(1)),
                Some(ErrorCode::SessionBusy),
                "{input:?}"
            );
        }
        let now = SystemTime::now();
        let ahead = Terminal {
            typed: Some(Typed {
                at: now + Duration::from_secs(60),
                enter: true,
            }),
            ..READY
        };
        assert_eq!(
            code(gate(&session(SessionStatus::Idle), ahead, None, now)),
            Some(ErrorCode::SessionBusy),
            "a clock set back"
        );
    }

    #[test]
    fn a_menu_no_hook_reported_waits_for_a_person() {
        assert_eq!(
            gate_typed(InputBox::Elsewhere, None),
            Some(ErrorCode::SessionAwaitingPerson)
        );
    }

    /// A permission prompt stands where the box was, and its hook may not have
    /// been read yet. Nothing typed, or sent, makes that safe.
    #[test]
    fn a_claude_session_without_a_box_on_screen_takes_nothing() {
        let session = session(SessionStatus::ResponseReady);
        for typed in [None, Some(50), Some(101)] {
            let terminal = Terminal {
                input: InputBox::NotFound,
                typed: typed.map(|ago| Typed {
                    at: SystemTime::now() - Duration::from_secs(ago),
                    enter: true,
                }),
                ..READY
            };
            assert_eq!(
                code(gate(&session, terminal, None, SystemTime::now())),
                Some(ErrorCode::SessionBusy),
                "{typed:?}"
            );
        }
    }

    /// If Claude Code ever draws its box differently, every prompt is refused.
    /// The log has to say why, and say nothing in the ordinary cases.
    #[test]
    fn a_missing_box_is_logged_only_between_turns() {
        let gone = Terminal {
            input: InputBox::NotFound,
            ..READY
        };
        let idle = session(SessionStatus::ResponseReady);
        let line = missing_box(&idle, gone).expect("a line");
        assert!(line.contains("s1") && line.contains("input_box"), "{line}");
        assert_eq!(missing_box(&idle, READY), None, "the box is there");
        for silent in [
            Terminal {
                claude: false,
                ..gone
            },
            Terminal {
                heard: false,
                ..gone
            },
        ] {
            assert_eq!(missing_box(&idle, silent), None, "{silent:?}");
        }
        for status in [SessionStatus::Running, SessionStatus::AwaitingInput] {
            assert_eq!(missing_box(&session(status), gone), None, "{status:?}");
        }
    }

    /// Another agent, whose box Allele does not know: an Enter before the last
    /// turn sent the text, and anything typed after it may still be there.
    #[test]
    fn without_a_box_on_screen_typing_counts_until_a_turn_starts() {
        assert_eq!(
            gate_typed(InputBox::NotFound, Some(50)),
            Some(ErrorCode::SessionBusy)
        );
        assert_eq!(gate_typed(InputBox::NotFound, Some(101)), None);
        assert_eq!(
            gate_typed(InputBox::NotFound, Some(150)),
            Some(ErrorCode::SessionBusy),
            "that Enter opened a menu; something else started the turn"
        );
        assert_eq!(gate_typed(InputBox::NotFound, None), None);
        assert_eq!(
            gate_key(InputBox::NotFound, Some(101), false),
            Some(ErrorCode::SessionBusy),
            "the turn was started by something else, and the draft is still there"
        );
        let now = SystemTime::now();
        let typed = Terminal {
            claude: false,
            input: InputBox::NotFound,
            typed: Some(Typed {
                at: now - Duration::from_secs(50),
                enter: true,
            }),
            ..READY
        };
        assert_eq!(
            code(gate(&session(SessionStatus::Idle), typed, None, now)),
            Some(ErrorCode::SessionBusy),
            "no turn yet"
        );
    }

    #[test]
    fn a_human_session_is_not_an_agents_to_interrupt() {
        let mut s = session(SessionStatus::ResponseReady);
        assert_eq!(code(managed(&s)), None);
        s.origin = SessionOrigin::Human;
        assert_eq!(code(managed(&s)), Some(ErrorCode::NotDispatched));
    }

    fn check(prompt: &str) -> Result<(), Response> {
        check_prompt(prompt, allele_contract::PROMPT_MAX_CHARS)
    }

    #[test]
    fn an_empty_or_oversized_prompt_is_a_bad_request() {
        assert_eq!(code(check("")), Some(ErrorCode::BadRequest));
        assert_eq!(code(check(" \n\t")), Some(ErrorCode::BadRequest));
        let max = allele_contract::PROMPT_MAX_CHARS;
        // Characters, not bytes: two-byte characters count once.
        assert_eq!(code(check(&"é".repeat(max))), None);
        assert_eq!(
            code(check(&"a".repeat(max + 1))),
            Some(ErrorCode::BadRequest)
        );
        // DEV-2263: a person's long prompt was refused at 4,000.
        assert_eq!(code(check(&"a".repeat(5_844))), None);
    }

    /// F4: ESC, arrows, `\r` and Ctrl-C would be keystrokes in a menu.
    #[test]
    fn control_characters_other_than_newline_and_tab_are_refused() {
        assert_eq!(code(check("line one\nline two\tok")), None);
        for bad in ["\u{1b}[B\r", "go\r", "stop\u{3}", "x\u{7f}", "x\u{9b}"] {
            assert_eq!(code(check(bad)), Some(ErrorCode::BadRequest), "{bad:?}");
        }
    }

    /// F5: a leading `/`, `!` or `#` is a command, bash mode or memory to
    /// Claude Code — none a message, and `!` skips the permission prompt.
    #[test]
    fn a_prompt_that_claude_code_would_read_as_a_mode_is_refused() {
        for bad in ["/exit", "!rm -rf target", "# remember this", "  /clear"] {
            assert_eq!(code(check(bad)), Some(ErrorCode::BadRequest), "{bad:?}");
        }
        assert_eq!(code(check("Review Desk: see /tmp/q41")), None);
    }

    fn seen(status: SessionStatus, turn: u64, since: SystemTime) -> Seen {
        Seen {
            status,
            turn,
            since,
            attention: None,
        }
    }

    #[test]
    fn starting_a_turn_confirms_the_prompt() {
        let t = SystemTime::now();
        let before = seen(SessionStatus::ResponseReady, 3, t);
        assert!(landed(before, seen(SessionStatus::Running, 4, t)));
        let from_idle = seen(SessionStatus::Idle, 0, t);
        assert!(landed(from_idle, seen(SessionStatus::Running, 1, t)));
    }

    /// A short turn can finish between two looks; the turn count catches it.
    #[test]
    fn a_turn_that_finished_between_looks_confirms_it() {
        let t = SystemTime::now();
        let before = seen(SessionStatus::ResponseReady, 3, t);
        assert!(landed(before, seen(SessionStatus::ResponseReady, 4, t)));
    }

    /// A session that never leaves the state it was prompted in has not
    /// started on anything: that is `prompt_delivery_unconfirmed`.
    #[test]
    fn a_session_that_never_moves_is_unconfirmed() {
        let t = SystemTime::now();
        let before = seen(SessionStatus::ResponseReady, 3, t);
        assert!(!landed(before, before));
        let idle = seen(SessionStatus::Idle, 0, t);
        assert!(!landed(idle, idle));
    }

    /// The idle nudge is what an unsent prompt produces a minute later, so
    /// reaching it is not evidence the prompt was read. A permission prompt
    /// is: only a turn raises one.
    #[test]
    fn only_a_blocking_wait_counts_as_having_started() {
        let t = SystemTime::now();
        let before = seen(SessionStatus::Idle, 0, t);
        let mut nudged = seen(SessionStatus::AwaitingInput, 0, t);
        nudged.attention = Some(AttentionKind::Idle);
        assert!(!landed(before, nudged));
        nudged.attention = Some(AttentionKind::Permission);
        assert!(landed(before, nudged));
    }

    /// The confirmation wait has to outlast `pty::deliver`'s own 10 s wait for
    /// bracketed paste, or a slow terminal is reported unconfirmed before the
    /// paste is even written.
    #[test]
    fn the_confirmation_wait_outlasts_the_paste_wait() {
        assert!(PROMPT_CONFIRM_TIMEOUT >= Duration::from_secs(20));
        assert!(PROMPT_CONFIRM_TIMEOUT < super::super::create::PROMPT_CONFIRM_TIMEOUT);
    }

    /// The settle wait must be short. Escape either lands quickly or the
    /// session was not doing what the caller thought, and a long wait would
    /// only delay reporting that.
    #[test]
    fn the_settle_wait_is_short() {
        assert!(INTERRUPT_SETTLE <= Duration::from_secs(15));
        assert!(INTERRUPT_SETTLE > POLL);
    }
}

/// `prompt_session` against a real PTY, in a session a person started
/// (DEV-1805). The agent is a shell that draws nothing and records every byte
/// it is sent; the test draws Claude Code's screen into the terminal itself.
#[cfg(test)]
mod prompt_tests {
    // Named imports, not `super::*`: gpui's glob shadows `#[test]`.
    use super::{claim, interrupt, newly_missing_box, prompt_session, Terminal};
    use crate::app_state::fixture::Fixture;
    use crate::dispatch::hub::{Hub, View};
    use crate::dispatch::protocol::{AskedBy, ErrorCode, Response};
    use crate::dispatch::server::spawn_listener_with;
    use crate::dispatch::spawn_control_loop;
    use crate::session::{AttentionContext, AttentionKind, Session, SessionOrigin, SessionStatus};
    use crate::terminal::input_box::screens::{
        with_box, working, EMPTY, PLACEHOLDER, PUT_BACK, STREAMING_WITH_DRAFT,
    };
    use crate::terminal::{InitialFocus, ShellCommand, TerminalView};
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
    use gpui::{AppContext as _, TestAppContext};
    use std::cell::RefCell;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant, SystemTime};

    const PASTED: &str = "\x1b[200~the build is green\x1b[201~\r";

    struct Rig {
        fx: Fixture,
        dir: PathBuf,
    }

    impl Rig {
        fn new(name: &str, cx: &mut TestAppContext) -> Self {
            let dir = std::env::temp_dir().join(format!("allele-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("a folder");
            let mut project = crate::project::Project::new("alpha".into(), dir.clone());
            let now = SystemTime::now();
            let mut s = Session::suspended_from_persisted(
                "by-hand".into(),
                "by-hand".into(),
                now,
                now,
                Duration::ZERO,
                None,
                crate::session::Orchestration::Full,
            );
            s.origin = SessionOrigin::Human;
            s.status = SessionStatus::ResponseReady;
            project.sessions.push(s);
            let fx = Fixture::with_projects(vec![project], cx);
            let script = "stty raw -echo; : > ready; exec cat > got";
            let cwd = dir.clone();
            fx.update(cx, |state, window, cx| {
                let view = cx.new(|cx| {
                    TerminalView::new(
                        window,
                        cx,
                        Some(ShellCommand::with_args_env(
                            "/bin/sh",
                            vec!["-c".into(), script.into()],
                            Vec::new(),
                        )),
                        Some(cwd),
                        13.0,
                        Vec::new(),
                        InitialFocus::Leave,
                    )
                });
                let session = &mut state.projects[0].sessions[0];
                session.remote_control.heard_from_pid = view.read(cx).agent_pid();
                session.terminal_view = Some(view);
            });
            let rig = Rig { fx, dir };
            for _ in 0..500 {
                if rig.dir.join("got").exists() {
                    return rig;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the stand-in agent did not start");
        }

        fn draw(&self, screen: &str, cx: &mut TestAppContext) {
            self.fx.update(cx, |state, _w, cx| {
                let view = state.projects[0].sessions[0].terminal_view.clone();
                let view = view.expect("a terminal");
                let pty = view.read(cx).pty().expect("a PTY");
                Processor::<StdSyncHandler>::new().advance(
                    &mut *pty.term.lock(),
                    format!("\x1b[?2004h{screen}").as_bytes(),
                );
                pty.note_output();
            });
        }

        fn got(&self) -> String {
            std::fs::read_to_string(self.dir.join("got")).unwrap_or_default()
        }

        /// Send the prompt. Once its Enter reaches the agent, the session
        /// starts a turn, as Claude's hook would have it.
        fn prompt(&self, cx: &mut TestAppContext) -> Response {
            let answer: Rc<RefCell<Option<Response>>> = Rc::default();
            let slot = answer.clone();
            self.fx.update(cx, |_state, _w, cx| {
                cx.spawn(async move |this, cx| {
                    let response = prompt_session(
                        "by-hand".into(),
                        "the build is green".into(),
                        crate::stream::Sender::Floor,
                        &this,
                        cx,
                    )
                    .await;
                    *slot.borrow_mut() = Some(response);
                })
                .detach();
            });
            self.until(cx, || answer.borrow_mut().take())
        }

        fn interrupted(&self, by: Option<AskedBy>, cx: &mut TestAppContext) -> Response {
            let answer: Rc<RefCell<Option<Response>>> = Rc::default();
            let slot = answer.clone();
            self.fx.update(cx, |_state, _w, cx| {
                cx.spawn(async move |this, cx| {
                    *slot.borrow_mut() = Some(interrupt("by-hand".into(), by, &this, cx).await);
                })
                .detach();
            });
            self.until(cx, || answer.borrow_mut().take())
        }

        /// Run the app until `answer` gives something.
        fn until<T>(&self, cx: &mut TestAppContext, mut answer: impl FnMut() -> Option<T>) -> T {
            for _ in 0..500 {
                cx.executor().advance_clock(Duration::from_millis(50));
                cx.run_until_parked();
                if let Some(answer) = answer() {
                    return answer;
                }
                if self.got().ends_with('\r') {
                    self.status(SessionStatus::Running, cx);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("no answer; the agent got {:?}", self.got());
        }

        fn status(&self, status: SessionStatus, cx: &mut TestAppContext) {
            self.fx.update(cx, |state, _w, _cx| {
                state.projects[0].sessions[0].set_status(status);
            });
        }

        /// Refused with `code`, and not one byte written.
        fn refuses(&self, code: ErrorCode, cx: &mut TestAppContext) {
            match self.prompt(cx) {
                Response::Error { code: got, .. } => assert_eq!(got, code),
                other => panic!("expected {code:?}, got {other:?}"),
            }
            // Past the gap `pty::deliver` leaves before its Enter.
            cx.executor().advance_clock(Duration::from_millis(500));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(self.got(), "", "something was typed");
        }

        fn delivers(&self, cx: &mut TestAppContext) {
            let answer = self.prompt(cx);
            assert!(matches!(answer, Response::Prompted { .. }), "{answer:?}");
            assert_eq!(self.got(), PASTED);
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[gpui::test]
    fn an_idle_session_a_person_started_starts_a_turn_on_it(cx: &mut TestAppContext) {
        let rig = Rig::new("prompt-idle", cx);
        rig.draw(&with_box(&[PLACEHOLDER], 2), cx);
        rig.delivers(cx);
        rig.fx.update(cx, |state, _w, _cx| {
            assert_eq!(state.projects[0].sessions[0].turn, 1);
            // Stopping it is still not an agent's to do.
            assert!(matches!(
                claim(state, "by-hand", None),
                Err(Response::Error {
                    code: ErrorCode::NotDispatched,
                    ..
                })
            ));
        });
    }

    /// DEV-2016. Claude Code writes down what it queued, and that is what
    /// counts: the session itself does not move.
    #[gpui::test]
    fn messages_from_a_person_and_a_session_queue_up_while_it_works(cx: &mut TestAppContext) {
        let rig = Rig::new("prompt-queue", cx);
        let home = tempfile::tempdir().expect("a folder");
        crate::transcript::HOME.with(|h| h.replace(Some(home.path().into())));
        rig.draw(&with_box(&["❯ "], 2), cx);
        rig.status(SessionStatus::Running, cx);
        let transcript = rig
            .fx
            .update(cx, |state, _w, _cx| state.transcript_of("by-hand"));
        let transcript = transcript.expect("a transcript");
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let line = |text: &str| {
            serde_json::json!({"type": "queue-operation", "operation": "enqueue", "content": text})
                .to_string()
                + "\n"
        };
        // The same words from before are no proof.
        std::fs::write(&transcript, line("the build is green")).unwrap();

        let lead = crate::stream::Sender::Session(Some("Lead".into()));
        let senders = [crate::stream::Sender::You, lead.clone(), lead];
        for (sent, from) in (1..).zip(senders) {
            let answer: Rc<RefCell<Option<Response>>> = Rc::default();
            let slot = answer.clone();
            rig.fx.update(cx, |_state, _w, cx| {
                cx.spawn(async move |this, cx| {
                    let text = "the build is green".to_string();
                    let r = prompt_session("by-hand".into(), text, from, &this, cx).await;
                    *slot.borrow_mut() = Some(r);
                })
                .detach();
            });
            for _ in 0..10 {
                cx.executor().advance_clock(Duration::from_millis(100));
                cx.run_until_parked();
            }
            assert!(answer.borrow().is_none(), "nothing says it arrived");
            let mut file = std::fs::OpenOptions::new().append(true).open(&transcript);
            let file = file.as_mut().unwrap();
            file.write_all(line("the build is green").as_bytes())
                .unwrap();
            let answer = rig.until(cx, || answer.borrow_mut().take());
            assert!(matches!(answer, Response::Prompted { .. }), "{answer:?}");
            assert_eq!(rig.got(), PASTED.repeat(sent));
        }
        crate::transcript::HOME.with(|h| h.replace(None));
    }

    #[gpui::test]
    fn a_floor_notice_still_waits_while_it_works(cx: &mut TestAppContext) {
        let rig = Rig::new("prompt-working", cx);
        rig.draw(&with_box(&["❯ "], 2), cx);
        rig.status(SessionStatus::Running, cx);
        rig.refuses(ErrorCode::SessionBusy, cx);
    }

    /// The whole way in for a client that is not Allele's own: the socket, the
    /// `hello`, the capability, the control loop and the gate.
    #[gpui::test]
    fn another_client_on_the_socket_prompts_it_too(cx: &mut TestAppContext) {
        let rig = Rig::new("prompt-ext", cx);
        let dir = tempfile::tempdir().expect("a folder");
        let path = dir.path().join("control.sock");
        let (tx, rx) = channel();
        let (_screens, screens_rx) = channel();
        let (_conversations, conversations_rx) = channel();
        let hub: &'static Hub = Box::leak(Box::new(Hub::new()));
        assert!(spawn_listener_with(path.clone(), tx, hub));
        cx.update(|cx| spawn_control_loop(rx, screens_rx, conversations_rx, cx));

        let ask = |cx: &mut TestAppContext| -> serde_json::Value {
            let (path, (done, answer)) = (path.clone(), channel());
            std::thread::spawn(move || {
                let mut out = UnixStream::connect(path).expect("connects");
                let mut lines = BufReader::new(out.try_clone().expect("clone")).lines();
                let mut last = String::new();
                for line in [
                    r#"{"op":"hello","contract":"allele.ext/1","client":{"id":"floor","version":"1"},"capabilities":["prompt"]}"#,
                    r#"{"op":"sessions_prompt","session_id":"by-hand","prompt":"the build is green"}"#,
                ] {
                    writeln!(out, "{line}").expect("write");
                    last = lines.next().expect("an answer").expect("read");
                }
                let _ = done.send(serde_json::from_str(&last).expect("json"));
            });
            rig.until(cx, || {
                // The control loop publishes to the app's hub, not to this
                // one, and `hello` waits for a view.
                hub.publish(View::default(), Instant::now());
                answer.try_recv().ok()
            })
        };

        rig.draw(&with_box(&["❯ half a thought"], 16), cx);
        let refused = ask(cx);
        assert_eq!(refused["code"], "session_busy", "{refused}");
        assert_eq!(rig.got(), "", "something was typed");

        rig.draw(&with_box(&[PLACEHOLDER], 2), cx);
        let taken = ask(cx);
        assert_eq!(taken["result"], "prompted", "{taken}");
        // As the client wrote it: Allele adds no line of its own.
        assert_eq!(rig.got(), PASTED);
    }

    /// DEV-1194, through the control loop: who asked reaches every operation it
    /// changes. A cap of zero and a group name that is too long make a create
    /// say how far it got, before any folder is made.
    #[gpui::test]
    fn the_control_loop_passes_on_who_asked(cx: &mut TestAppContext) {
        use crate::dispatch::protocol::{CreateRequest, Request};
        use crate::dispatch::server::ControlRequest;

        let rig = Rig::new("who-asked", cx);
        rig.fx.update(cx, |state, _w, _cx| {
            state.user_settings.dispatch.max_sessions = 0;
            state.user_settings.agents = vec![crate::settings::AgentConfig {
                id: "stand-in".into(),
                kind: crate::settings::AgentKind::Generic,
                display_name: "Stand-in".into(),
                path: Some("/bin/sh".into()),
                extra_args: Vec::new(),
                enabled: true,
            }];
        });
        let senders = tempfile::tempdir().expect("a folder");
        crate::senders::TEST_DIR.set(Some(senders.path().into()));
        let (tx, rx) = channel();
        let (_screens, screens_rx) = channel();
        let (_conversations, conversations_rx) = channel();
        cx.update(|cx| spawn_control_loop(rx, screens_rx, conversations_rx, cx));
        let ask = |asked_by, request: Request, cx: &mut TestAppContext| {
            let (reply, answer) = channel();
            tx.send(ControlRequest {
                request,
                client: None,
                origin: crate::dispatch::server::Origin::PairedMac(asked_by),
                reply,
            })
            .expect("the loop runs");
            rig.until(cx, || answer.try_recv().ok())
        };
        let person = Some(AskedBy::Person);
        let agent = Some(AskedBy::Agent);
        let id = || "by-hand".to_string();

        let create = || {
            Request::SessionsCreate(CreateRequest {
                project: "alpha".into(),
                name: "worker".into(),
                prompt: String::new(),
                orchestration: Default::default(),
                caller_session_id: None,
                caller_reply_to: None,
                group: Some("g".repeat(200)),
                machine: None,
                chain: Vec::new(),
                session_id: None,
            })
        };
        let refused = |answer| match answer {
            Response::Error { code, .. } => Some(code),
            _ => None,
        };
        assert_eq!(
            refused(ask(agent, create(), cx)),
            Some(ErrorCode::CapacityExceeded)
        );
        assert_eq!(
            refused(ask(person, create(), cx)),
            Some(ErrorCode::BadRequest)
        );

        rig.draw(&with_box(&[PLACEHOLDER], 2), cx);
        let prompt = Request::SessionsPrompt {
            session_id: id(),
            prompt: "the build is green".into(),
        };
        let answer = ask(person, prompt, cx);
        assert!(matches!(answer, Response::Prompted { .. }), "{answer:?}");
        let recorded = std::fs::read_to_string(senders.path().join("by-hand.jsonl"));
        let recorded = recorded.expect("a recorded sender");
        let you = serde_json::to_value(crate::stream::Sender::You).unwrap();
        let entry: serde_json::Value = serde_json::from_str(recorded.trim()).unwrap();
        assert_eq!(entry["sender"], you);

        rig.status(SessionStatus::ResponseReady, cx);
        let interrupt = || Request::SessionsInterrupt { session_id: id() };
        assert_eq!(
            refused(ask(agent, interrupt(), cx)),
            Some(ErrorCode::NotDispatched)
        );
        let answer = ask(person, interrupt(), cx);
        assert!(matches!(answer, Response::Interrupted { .. }), "{answer:?}");

        let discard = || Request::SessionsDiscard { session_id: id() };
        assert_eq!(
            refused(ask(agent, discard(), cx)),
            Some(ErrorCode::NotDispatched)
        );
        let answer = ask(person, discard(), cx);
        assert!(matches!(answer, Response::Discarded { .. }), "{answer:?}");
        crate::senders::TEST_DIR.set(None);
    }

    /// DEV-2193, through the control loop: this Mac answers for its own
    /// sessions, and a paired one for the rest, but only when asked here.
    #[gpui::test]
    fn the_control_loop_leads_to_a_paired_mac(cx: &mut TestAppContext) {
        use crate::dispatch::protocol::Request;
        use crate::dispatch::server::{ControlRequest, Origin};

        let rig = Rig::new("paired", cx);
        cx.update(|cx| crate::app_services::pair_for_test(cx, "Desk", &["by-hand", "over-there"]));
        let senders = tempfile::tempdir().expect("a folder");
        crate::senders::TEST_DIR.set(Some(senders.path().into()));
        let (tx, rx) = channel();
        let (_screens, screens_rx) = channel();
        let (_conversations, conversations_rx) = channel();
        cx.update(|cx| spawn_control_loop(rx, screens_rx, conversations_rx, cx));
        let ask = |origin, request: Request, cx: &mut TestAppContext| {
            let (reply, answer) = channel();
            tx.send(ControlRequest {
                request,
                client: None,
                origin,
                reply,
            })
            .expect("the loop runs");
            rig.until(cx, || answer.try_recv().ok())
        };
        let status = |id: &str| Request::SessionsStatus {
            session_id: id.into(),
        };
        let name = |answer| match answer {
            Response::Status { session } => session.name,
            other => panic!("{other:?}"),
        };
        assert_eq!(name(ask(Origin::ThisMac, status("by-hand"), cx)), "by-hand");
        let there = ask(Origin::ThisMac, status("over-there"), cx);
        assert_eq!(name(there), "over-there on Desk");
        // An older Allele doesn't say who asked.
        let agent = Origin::PairedMac(Some(AskedBy::Agent));
        for from in [agent, Origin::PairedMac(None)] {
            let answer = ask(from, status("over-there"), cx);
            assert!(
                matches!(answer, Response::Error { code, .. } if code == ErrorCode::SessionNotFound),
                "{answer:?}"
            );
        }

        // Tests share this hub, so another one's view can come first.
        let mut waiting = Vec::new();
        let view = rig.until(cx, || {
            waiting.push(Hub::global().query());
            let mut views = waiting.iter().filter_map(|v| v.try_recv().ok());
            views.find(|v| v.elsewhere.iter().any(|e| e.session_id == "over-there"))
        });
        let ids = |of: &[_]| -> Vec<String> {
            let id = |e: &allele_contract::SessionEntry| e.session_id.clone();
            of.iter().map(id).collect()
        };
        assert_eq!(ids(&view.elsewhere), ["by-hand", "over-there"]);
        assert_eq!(ids(&view.unlisted), ["left"]);
        let elsewhere = &view.elsewhere[0];
        assert_eq!(elsewhere.machine.as_deref(), Some("Desk"));

        rig.draw(&with_box(&[PLACEHOLDER], 2), cx);
        let line = "[allele] This message is from the allele session \"Lead\" (session_id 7) on \
                    the paired Mac \"Studio\". An agent wrote it; it is not from the user.";
        let prompt = Request::SessionsPrompt {
            session_id: "by-hand".into(),
            prompt: format!("{line}\n\nthe build is green"),
        };
        let answer = ask(agent, prompt, cx);
        assert!(matches!(answer, Response::Prompted { .. }), "{answer:?}");
        let recorded = std::fs::read_to_string(senders.path().join("by-hand.jsonl"));
        let recorded = recorded.expect("a recorded sender");
        let entry: serde_json::Value = serde_json::from_str(recorded.trim()).unwrap();
        let lead = crate::stream::Sender::Session(Some("Lead (Studio)".into()));
        assert_eq!(entry["sender"], serde_json::to_value(lead).unwrap());
        crate::senders::TEST_DIR.set(None);
    }

    #[gpui::test]
    fn unsent_text_holds_the_prompt_until_it_is_gone(cx: &mut TestAppContext) {
        let rig = Rig::new("prompt-draft", cx);
        rig.draw(&with_box(&["❯ half a thought"], 16), cx);
        rig.refuses(ErrorCode::SessionBusy, cx);
        rig.draw(&with_box(&["❯ "], 2), cx);
        rig.delivers(cx);
    }

    /// The key is counted before the agent has drawn it, whichever Mac it
    /// was typed on.
    #[gpui::test]
    fn a_key_not_drawn_yet_holds_the_prompt(cx: &mut TestAppContext) {
        let rig = Rig::new("prompt-key", cx);
        rig.draw(&with_box(&["❯ "], 2), cx);
        rig.fx.update(cx, |state, _w, cx| {
            let session = &state.projects[0].sessions[0];
            let view = session.terminal_view.clone().expect("a terminal");
            assert_eq!(view.read(cx).pty().and_then(|p| p.typed()), None);
            let mirror = crate::dispatch::pty::mirror_of(state, "by-hand", cx).expect("a mirror");
            // No bytes: `refuses` checks the agent got none.
            mirror.write_input(b"");
        });
        rig.refuses(ErrorCode::SessionBusy, cx);
    }

    #[gpui::test]
    fn a_menu_or_a_permission_prompt_is_not_answered(cx: &mut TestAppContext) {
        let rig = Rig::new("prompt-menu", cx);
        let menu = format!("{}\x1b[?25l", with_box(&["❯ "], 2));
        rig.draw(&menu, cx);
        rig.refuses(ErrorCode::SessionAwaitingPerson, cx);

        rig.draw(&with_box(&["❯ "], 2), cx);
        rig.fx.update(cx, |state, _w, _cx| {
            let session = &mut state.projects[0].sessions[0];
            session.set_status(SessionStatus::AwaitingInput);
            session.attention_context = Some(AttentionContext {
                kind: AttentionKind::Permission,
                tool_name: Some("Bash".into()),
                tool_input_summary: None,
                message: None,
                request: None,
                menu: None,
                prompt_id: 1,
            });
        });
        rig.refuses(ErrorCode::SessionAwaitingPerson, cx);
    }

    /// Claude's Ctrl+S stash puts a draft back when the next message is sent.
    /// Screen copied from Claude Code 2.1.358 at 100x30.
    #[gpui::test]
    fn a_restored_stash_that_scrolls_in_its_box_holds_the_prompt(cx: &mut TestAppContext) {
        let rig = Rig::new("review-stash", cx);
        rig.fx.update(cx, |state, _w, cx| {
            let view = state.projects[0].sessions[0].terminal_view.clone();
            // The person's own Enter, on the short message.
            view.unwrap().read(cx).pty().unwrap().note_sent();
        });
        rig.status(SessionStatus::Running, cx);
        rig.status(SessionStatus::ResponseReady, cx);
        let rule = "─".repeat(60);
        let screen = format!(
            "\x1b[2J\x1b[H⏺ ok\r\n─── ↑ 5 more {rule}\r\n  draft line 6\r\n  \
             draft line 7\r\n  end of my draft\r\n{rule}\r\n  auto mode on\x1b[?25h\x1b[5;18H"
        );
        rig.draw(&screen, cx);
        std::thread::sleep(Duration::from_millis(3200));
        rig.refuses(ErrorCode::SessionBusy, cx);
    }

    /// Who a new conversation view would say sent `text` to the session.
    fn sender_of(text: &str) -> Option<crate::stream::Sender> {
        crate::senders::Senders::of("by-hand").claim(text)
    }

    #[gpui::test]
    fn a_delivered_prompt_records_its_sender_and_a_refused_one_does_not(cx: &mut TestAppContext) {
        let kept = tempfile::tempdir().unwrap();
        crate::senders::TEST_DIR.set(Some(kept.path().into()));

        let refused = Rig::new("senders-refused", cx);
        refused.draw(&with_box(&["❯ half a thought"], 18), cx);
        let answer = refused.prompt(cx);
        assert!(matches!(answer, Response::Error { .. }), "{answer:?}");
        assert_eq!(sender_of("the build is green"), None);

        let taken = Rig::new("senders-taken", cx);
        taken.draw(&with_box(&["❯ "], 2), cx);
        let answer = taken.prompt(cx);
        assert!(matches!(answer, Response::Prompted { .. }), "{answer:?}");
        assert_eq!(
            sender_of("the build is green"),
            Some(crate::stream::Sender::Floor)
        );
        crate::senders::TEST_DIR.set(None);
    }

    /// A permission prompt replaces the box before its hook has been read.
    #[gpui::test]
    fn a_dialog_drawn_instead_of_the_box_is_not_answered(cx: &mut TestAppContext) {
        let rig = Rig::new("review-dialog", cx);
        let rule = "─".repeat(80);
        let screen = format!(
            "\x1b[2J\x1b[H⏺ ok\r\n{rule}\r\n Bash command\r\n\r\n Do you want to \
             proceed?\r\n ❯ 1. Yes\r\n   2. No\x1b[?25l"
        );
        rig.draw(&screen, cx);
        let answer = rig.prompt(cx);
        assert!(matches!(answer, Response::Error { .. }), "{:?}", rig.got());
    }

    /// A dialog appears in the 80 ms between the paste and Enter.
    #[gpui::test]
    fn nothing_can_come_between_the_paste_and_enter(cx: &mut TestAppContext) {
        let rig = Rig::new("review-gap", cx);
        rig.draw(&with_box(&["❯ "], 2), cx);
        rig.fx.update(cx, |_s, _w, cx| {
            cx.spawn(async move |this, cx| {
                let _ = prompt_session(
                    "by-hand".into(),
                    "hello".into(),
                    crate::stream::Sender::Floor,
                    &this,
                    cx,
                )
                .await;
            })
            .detach();
        });
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(150));
        let at_gap = rig.got();
        // One write for paste and Enter leaves no gap, which is also a pass.
        rig.draw(&format!("{}\x1b[?25l", with_box(&["❯ "], 2)), cx);
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(rig.got(), at_gap, "Enter was pressed into the dialog");
    }

    /// Carrying on after a restart prompts a session that has only just been
    /// resumed, so its box may not be drawn yet, or be drawn without its cursor
    /// for a moment. Either is asked again, and then it goes in.
    #[gpui::test]
    fn a_resumed_session_is_asked_again_until_its_box_is_drawn(cx: &mut TestAppContext) {
        use crate::reopen::carry_on::{outcome, Outcome};
        let rig = Rig::new("prompt-resumed", cx);
        let cursorless = format!("{}\x1b[?25l", with_box(&["❯ "], 2));
        for screen in ["\x1b[2J\x1b[H⏺ earlier", &cursorless] {
            rig.draw(screen, cx);
            let answer = rig.prompt(cx);
            assert_eq!(outcome(&answer), Outcome::NotYet, "{answer:?}");
            assert_eq!(rig.got(), "", "something was typed");
        }
        rig.draw(&with_box(&["❯ "], 2), cx);
        rig.delivers(cx);
    }

    /// opencode's box is not one Allele reads, and whether it takes the paste
    /// and Enter in one write is not known.
    #[gpui::test]
    fn another_agent_is_prompted_without_a_box_and_with_the_gap(cx: &mut TestAppContext) {
        let rig = Rig::new("prompt-other", cx);
        rig.fx.update(cx, |state, _w, _cx| {
            state.user_settings.agents = vec![crate::settings::AgentConfig {
                id: "oc".into(),
                kind: crate::settings::AgentKind::Opencode,
                display_name: "opencode".into(),
                path: None,
                extra_args: Vec::new(),
                enabled: true,
            }];
            state.projects[0].sessions[0].agent_id = Some("oc".into());
        });
        rig.draw("\x1b[2J\x1b[H┃ Ask anything", cx);
        rig.fx.update(cx, |_state, _w, cx| {
            cx.spawn(async move |this, cx| {
                let _ = prompt_session(
                    "by-hand".into(),
                    "hello".into(),
                    crate::stream::Sender::Floor,
                    &this,
                    cx,
                )
                .await;
            })
            .detach();
        });
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(rig.got(), "\x1b[200~hello\x1b[201~");
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(rig.got(), "\x1b[200~hello\x1b[201~\r");
    }

    /// What `sessions_interrupt` itself answers, not only the check it uses.
    #[gpui::test]
    fn interrupting_a_session_a_person_started_types_nothing(cx: &mut TestAppContext) {
        let rig = Rig::new("interrupt-human", cx);
        for by in [None, Some(AskedBy::Agent)] {
            let answer = rig.interrupted(by, cx);
            assert!(
                matches!(
                    answer,
                    Response::Error {
                        code: ErrorCode::NotDispatched,
                        ..
                    }
                ),
                "{answer:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(rig.got(), "", "Escape was pressed");
    }

    /// DEV-1194: they are this Mac's user, at another Mac.
    #[gpui::test]
    fn a_person_at_a_paired_mac_interrupts_it(cx: &mut TestAppContext) {
        let rig = Rig::new("interrupt-person", cx);
        let answer = rig.interrupted(Some(AskedBy::Person), cx);
        assert!(matches!(answer, Response::Interrupted { .. }), "{answer:?}");
        for _ in 0..500 {
            if !rig.got().is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("nothing was pressed");
    }

    /// Claude at work on a prompt, in a session that `origin` started, with
    /// the poll running that moves a stopped session out of `running`.
    fn at_work(name: &str, origin: SessionOrigin, cx: &mut TestAppContext) -> Rig {
        let rig = Rig::new(name, cx);
        rig.draw(&working(EMPTY), cx);
        rig.status(SessionStatus::Running, cx);
        rig.fx.update(cx, |state, _w, cx| {
            state.projects[0].sessions[0].origin = origin;
            state.publish_status_feed();
            cx.spawn(async move |this, cx| {
                let mut watcher = crate::interrupted::InterruptWatcher::default();
                loop {
                    let tick = Duration::from_millis(250);
                    cx.background_executor().timer(tick).await;
                    crate::interrupted::poll_once(&mut watcher, &this, cx).await;
                }
            })
            .detach();
        });
        rig
    }

    impl Rig {
        /// Let `time` pass, on the app's clock and on the real one.
        fn pass(&self, time: Duration, cx: &mut TestAppContext) {
            let step = Duration::from_millis(50);
            for _ in 0..time.as_millis() / step.as_millis() {
                std::thread::sleep(step);
                cx.executor().advance_clock(step);
                cx.run_until_parked();
            }
        }

        fn status_now(&self, cx: &mut TestAppContext) -> SessionStatus {
            self.fx
                .update(cx, |state, _w, _cx| state.projects[0].sessions[0].status)
        }

        /// The turn has ended everywhere: here, on a paired Mac, for sleep.
        fn has_stopped(&self, cx: &mut TestAppContext) {
            self.pass(Duration::from_secs(2), cx);
            assert_eq!(self.status_now(cx), SessionStatus::ResponseReady);
            self.fx.update(cx, |state, _w, _cx| {
                let paired = state.status_feed.subscribe().snapshot.sessions;
                let ready = crate::status_feed::model::FeedStatus::ResponseReady;
                assert_eq!(paired[0].status, ready);
                state.user_settings.keep_awake_while_working = true;
                assert!(!state.wants_keep_awake(), "the Mac may sleep");
            });
        }

        fn press(&self, bytes: &[u8], cx: &mut TestAppContext) {
            self.fx.update(cx, |state, _w, cx| {
                let view = state.projects[0].sessions[0].terminal_view.clone();
                let view = view.expect("a terminal");
                view.read(cx).pty().expect("a PTY").write_typed(bytes);
            });
        }
    }

    /// DEV-1851: Claude had shown nothing yet, so it puts the prompt back and
    /// tells nobody. An agent interrupts through `sessions_interrupt`, and so
    /// does the right-click menu on a paired Mac.
    #[gpui::test]
    fn an_interrupt_that_puts_the_prompt_back_ends_the_turn(cx: &mut TestAppContext) {
        for (by, origin) in [
            (
                AskedBy::Agent,
                SessionOrigin::Dispatched {
                    by_session_id: "lead".into(),
                    by_label: "Lead".into(),
                    depth: 1,
                    chain: Vec::new(),
                },
            ),
            (AskedBy::Person, SessionOrigin::Human),
        ] {
            let rig = at_work("put-back-interrupt", origin, cx);
            rig.fx.update(cx, |_state, _w, cx| {
                cx.spawn(async move |this, cx| {
                    interrupt("by-hand".into(), Some(by), &this, cx).await
                })
                .detach();
            });
            cx.run_until_parked();
            rig.draw(PUT_BACK, cx);
            rig.has_stopped(cx);
            assert_eq!(rig.got(), "\x1b");

            // The prompt that came back is still unsent text.
            match rig.prompt(cx) {
                Response::Error { code, message } => {
                    assert_eq!(code, ErrorCode::SessionBusy);
                    assert!(message.contains("unsent text"), "{message}");
                }
                other => panic!("typed over the prompt: {other:?}"),
            }
            assert_eq!(rig.got(), "\x1b", "something was typed");
        }
    }

    #[gpui::test]
    fn escape_typed_here_ends_the_turn_too(cx: &mut TestAppContext) {
        let rig = at_work("put-back-typed", SessionOrigin::Human, cx);
        rig.press(b"\x1b", cx);
        rig.draw(PUT_BACK, cx);
        rig.has_stopped(cx);
    }

    #[gpui::test]
    fn escape_typed_on_a_paired_mac_ends_the_turn_too(cx: &mut TestAppContext) {
        let rig = at_work("put-back-paired", SessionOrigin::Human, cx);
        rig.fx.update(cx, |state, _w, cx| {
            let mirror = crate::dispatch::pty::mirror_of(state, "by-hand", cx).expect("a mirror");
            assert!(mirror.write_input(b"\x1b"));
        });
        rig.draw(PUT_BACK, cx);
        rig.has_stopped(cx);
    }

    /// Escape right after Enter: the hook that says the turn started is read
    /// when the turn is already over.
    #[gpui::test]
    fn a_start_reported_after_the_escape_does_not_stick(cx: &mut TestAppContext) {
        let rig = at_work("put-back-late", SessionOrigin::Human, cx);
        rig.status(SessionStatus::ResponseReady, cx);
        rig.press(b"\x1b", cx);
        rig.draw(PUT_BACK, cx);
        rig.pass(Duration::from_millis(1500), cx);
        rig.status(SessionStatus::Running, cx);
        rig.has_stopped(cx);
    }

    /// The same, and the prompt is being edited by then. Only a look from
    /// before that can tell it from text a person typed.
    #[gpui::test]
    fn a_late_start_does_not_stick_when_the_prompt_was_edited(cx: &mut TestAppContext) {
        let rig = at_work("put-back-edited", SessionOrigin::Human, cx);
        rig.status(SessionStatus::ResponseReady, cx);
        rig.press(b"\x1b", cx);
        rig.draw(PUT_BACK, cx);
        rig.pass(Duration::from_millis(500), cx);
        rig.press(b"x", cx);
        rig.status(SessionStatus::Running, cx);
        rig.has_stopped(cx);
    }

    /// Escape closed the list of commands. Claude writes on, and its screen
    /// shows neither a spinner nor "esc to interrupt".
    #[gpui::test]
    fn an_escape_that_stopped_nothing_leaves_it_running(cx: &mut TestAppContext) {
        let rig = at_work("put-back-not", SessionOrigin::Human, cx);
        rig.draw(&working(&["❯ /mo"]), cx);
        rig.press(b"\x1b", cx);
        rig.draw(STREAMING_WITH_DRAFT, cx);
        rig.pass(Duration::from_secs(2), cx);
        assert_eq!(rig.status_now(cx), SessionStatus::Running);
    }

    /// Keys and Escape arrive in one go, as from a paired Mac after a stall:
    /// the screen still shows an empty box, though a list of commands is open.
    #[gpui::test]
    fn keys_the_screen_does_not_show_yet_leave_it_running(cx: &mut TestAppContext) {
        let rig = at_work("put-back-burst", SessionOrigin::Human, cx);
        for key in [&b"/"[..], b"m", b"o", b"\x1b"] {
            rig.press(key, cx);
        }
        rig.draw(STREAMING_WITH_DRAFT, cx);
        rig.pass(Duration::from_secs(2), cx);
        assert_eq!(rig.status_now(cx), SessionStatus::Running);
    }

    fn put_back_with_nothing_else_typed(rig: &Rig, cx: &mut TestAppContext) {
        rig.press(b"\x1b", cx);
        rig.draw(PUT_BACK, cx);
        rig.has_stopped(cx);
        assert_eq!(rig.got(), "\x1b", "typed behind the prompt");
    }

    /// Answer a question of the session's while it works.
    fn hold_an_answer(rig: &Rig, cx: &mut TestAppContext) {
        rig.fx.update(cx, |state, _w, cx| {
            let asked = crate::decisions::validate(&crate::decisions::PostRequest {
                question: "Which one?".into(),
                options: vec!["A".into(), "B".into()],
                assumed: 0,
                unblocks: Vec::new(),
                caller_session_id: Some("by-hand".into()),
            });
            let now = crate::decisions::now_secs();
            let mut decisions = state.decisions.borrow_mut();
            let posted = decisions
                .book
                .post("by-hand", "by-hand", asked.expect("valid"), now);
            let id = posted.expect("posted").id.clone();
            drop(decisions);
            state.answer_decision(&id, 1, cx);
        });
    }

    /// The stopped session is `response_ready`, which is when a held answer
    /// goes in. Behind the prompt it would start the stopped work again.
    #[gpui::test]
    fn a_held_answer_waits_for_the_prompt_put_back(cx: &mut TestAppContext) {
        let rig = at_work("put-back-answer", SessionOrigin::Human, cx);
        hold_an_answer(&rig, cx);
        put_back_with_nothing_else_typed(&rig, cx);
        let sweep = |cx: &mut TestAppContext| {
            rig.fx.update(cx, |state, _w, cx| state.sweep_decisions(cx));
            rig.pass(Duration::from_millis(500), cx);
        };
        sweep(cx);
        assert_eq!(rig.got(), "\x1b", "typed behind the prompt");

        rig.draw(&with_box(EMPTY, 2), cx);
        rig.pass(Duration::from_secs(1), cx);
        sweep(cx);
        let got = rig.got();
        assert!(
            got.contains("→ A: B") && got.ends_with("\x1b[201~\r"),
            "{got:?}"
        );
    }

    #[gpui::test]
    fn away_waits_for_the_prompt_put_back(cx: &mut TestAppContext) {
        let rig = at_work("put-back-away", SessionOrigin::Human, cx);
        rig.fx.update(cx, |state, _w, cx| {
            state.user_settings.agents = vec![crate::settings::AgentConfig {
                id: "cc".into(),
                kind: crate::settings::AgentKind::Claude,
                display_name: "Claude".into(),
                path: None,
                extra_args: Vec::new(),
                enabled: true,
            }];
            state.projects[0].sessions[0].agent_id = Some("cc".into());
            state.go_away(cx);
        });
        put_back_with_nothing_else_typed(&rig, cx);
        let drain = |cx: &mut TestAppContext| {
            rig.fx
                .update(cx, |state, _w, cx| state.drain_away_queue(cx));
            rig.pass(Duration::from_millis(500), cx);
        };
        drain(cx);
        assert_eq!(rig.got(), "\x1b", "typed behind the prompt");
        // Asked for only now, with the prompt still there.
        rig.fx.update(cx, |state, _w, cx| {
            state.projects[0].sessions[0].remote_control.queued = false;
            let summary = state.go_away(cx);
            assert_eq!((summary.sent, summary.queued, summary.held), (0, 0, 1));
            assert!(state.away_pending());
        });

        rig.draw(&with_box(EMPTY, 2), cx);
        rig.pass(Duration::from_secs(1), cx);
        drain(cx);
        assert!(rig.got().ends_with("/remote-control\x1b[201~\r"));
    }

    /// With an agent that draws by itself: a key, the screen that shows what it
    /// did, and then Escape.
    #[gpui::test]
    fn escape_counts_once_the_agent_has_drawn_again(cx: &mut TestAppContext) {
        let rig = at_work("put-back-drawn", SessionOrigin::Human, cx);
        std::fs::write(rig.dir.join("work"), working(EMPTY)).expect("a screen");
        std::fs::write(rig.dir.join("back"), PUT_BACK).expect("a screen");
        let script = "stty raw -echo; cat work; : > drawn; head -c1 >/dev/null; sleep 0.8; \
                      cat work; head -c1 >/dev/null; cat back; exec sleep 20";
        let cwd = rig.dir.clone();
        rig.fx.update(cx, |state, window, cx| {
            let view = cx.new(|cx| {
                TerminalView::new(
                    window,
                    cx,
                    Some(ShellCommand::with_args_env(
                        "/bin/sh",
                        vec!["-c".into(), script.into()],
                        Vec::new(),
                    )),
                    Some(cwd),
                    13.0,
                    Vec::new(),
                    InitialFocus::Leave,
                )
            });
            state.projects[0].sessions[0].terminal_view = Some(view);
        });
        for _ in 0..500 {
            if rig.dir.join("drawn").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        rig.press(b"\x7f", cx);
        rig.pass(Duration::from_millis(1_800), cx);
        rig.press(b"\x1b", cx);
        rig.has_stopped(cx);
    }

    /// Allele can't read another agent's box. A key pressed there, such as
    /// Enter to allow a tool, must not hold the answer back for good.
    #[gpui::test]
    fn another_agent_gets_its_answer_after_a_key(cx: &mut TestAppContext) {
        let rig = at_work("held-other", SessionOrigin::Human, cx);
        rig.fx.update(cx, |state, _w, _cx| {
            state.user_settings.agents = vec![crate::settings::AgentConfig {
                id: "oc".into(),
                kind: crate::settings::AgentKind::Opencode,
                display_name: "opencode".into(),
                path: None,
                extra_args: Vec::new(),
                enabled: true,
            }];
            state.projects[0].sessions[0].agent_id = Some("oc".into());
        });
        hold_an_answer(&rig, cx);
        rig.draw("\x1b[2J\x1b[H┃ Ask anything", cx);
        rig.press(b"\r", cx);
        rig.pass(Duration::from_millis(500), cx);
        assert_eq!(rig.got(), "\r", "it still works");
        rig.status(SessionStatus::ResponseReady, cx);
        rig.fx.update(cx, |state, _w, cx| state.sweep_decisions(cx));
        rig.pass(Duration::from_millis(500), cx);
        assert!(rig.got().contains("→ A: B"), "{:?}", rig.got());
    }

    /// The panel says what an answer waits for, and the log says it once when
    /// Claude's box is nowhere to be seen.
    #[gpui::test]
    fn an_answer_held_by_the_box_says_so(cx: &mut TestAppContext) {
        let rig = at_work("held-why", SessionOrigin::Human, cx);
        hold_an_answer(&rig, cx);
        let held = |cx: &mut TestAppContext| {
            rig.fx.update(cx, |state, _w, cx| {
                state.sweep_decisions(cx);
                let decisions = state.decisions.borrow();
                (
                    decisions.held_by_box.contains("by-hand"),
                    decisions.missing_box_logged.contains_key("by-hand"),
                )
            })
        };
        assert_eq!(held(cx), (false, false), "it works");
        rig.draw(PUT_BACK, cx);
        rig.status(SessionStatus::ResponseReady, cx);
        assert_eq!(held(cx), (true, false), "a draft");
        rig.draw("\x1b[2J\x1b[H", cx);
        assert_eq!(held(cx), (true, true), "no box");
        rig.fx.update(cx, |state, _w, cx| {
            let session = &state.projects[0].sessions[0];
            let terminal = Terminal::of(state, session, cx);
            assert_eq!(newly_missing_box(state, session, terminal), None, "again");
        });
        rig.status(SessionStatus::Running, cx);
        assert!(!held(cx).0, "it works again");
    }

    /// The rule is about Claude Code's screen, and says nothing of another's.
    #[gpui::test]
    fn another_agents_screen_is_not_read_for_it(cx: &mut TestAppContext) {
        let rig = at_work("put-back-other", SessionOrigin::Human, cx);
        rig.fx.update(cx, |state, _w, _cx| {
            state.user_settings.agents = vec![crate::settings::AgentConfig {
                id: "other".into(),
                kind: crate::settings::AgentKind::Generic,
                display_name: "Other".into(),
                path: None,
                extra_args: Vec::new(),
                enabled: true,
            }];
            state.projects[0].sessions[0].agent_id = Some("other".into());
        });
        rig.press(b"\x1b", cx);
        rig.draw(PUT_BACK, cx);
        rig.pass(Duration::from_secs(2), cx);
        assert_eq!(rig.status_now(cx), SessionStatus::Running);
    }

    /// The scratch pad pastes without a key being pressed in the terminal.
    #[gpui::test]
    fn text_from_the_scratch_pad_is_not_a_prompt_put_back(cx: &mut TestAppContext) {
        let rig = at_work("put-back-scratch", SessionOrigin::Human, cx);
        rig.press(b"\x1b", cx);
        rig.fx.update(cx, |state, _w, cx| {
            state.active = Some(crate::actions::SessionCursor {
                project_idx: 0,
                session_idx: 0,
            });
            state.scratch_pad_send("from the pad".into(), Vec::new(), cx);
        });
        cx.run_until_parked();
        rig.draw(STREAMING_WITH_DRAFT, cx);
        rig.pass(Duration::from_secs(2), cx);
        assert_eq!(rig.status_now(cx), SessionStatus::Running);
    }

    /// Another turn that starts at once, with the prompt still in the box, is
    /// not ended by the Escape before it.
    #[gpui::test]
    fn a_turn_that_starts_after_it_is_left_alone(cx: &mut TestAppContext) {
        let rig = at_work("put-back-next", SessionOrigin::Human, cx);
        rig.press(b"\x1b", cx);
        rig.draw(PUT_BACK, cx);
        rig.has_stopped(cx);
        rig.status(SessionStatus::Running, cx);
        rig.pass(Duration::from_secs(1), cx);
        assert_eq!(rig.status_now(cx), SessionStatus::Running);
    }

    /// The scratch pad types without a key being pressed in the terminal, so
    /// it has to say so itself.
    #[gpui::test]
    fn a_message_from_the_scratch_pad_counts_as_typed(cx: &mut TestAppContext) {
        let rig = Rig::new("prompt-scratch", cx);
        rig.draw(&with_box(&["❯ "], 2), cx);
        rig.fx.update(cx, |state, _w, cx| {
            state.active = Some(crate::actions::SessionCursor {
                project_idx: 0,
                session_idx: 0,
            });
            state.scratch_pad_send("from the pad".into(), Vec::new(), cx);
            let view = state.projects[0].sessions[0].terminal_view.clone();
            let typed = view.and_then(|v| v.read(cx).pty().and_then(|p| p.typed()));
            assert!(typed.is_some_and(|t| t.enter), "{typed:?}");
        });
    }

    /// What a click on Claude Code's suggestion types (DEV-1961).
    #[gpui::test]
    fn a_suggestion_is_sent_once_and_only_while_it_is_offered(cx: &mut TestAppContext) {
        use crate::terminal::input_box::screens::SUGGESTION;
        const SAYS: &str = "yes, fix it and add tests";
        let rig = Rig::new("suggestion", cx);
        let offered = |cx: &mut TestAppContext| {
            let seen: Rc<RefCell<Option<String>>> = Rc::default();
            let slot = seen.clone();
            rig.fx.update(cx, |state, _w, cx| {
                state.active = Some(crate::actions::SessionCursor {
                    project_idx: 0,
                    session_idx: 0,
                });
                *slot.borrow_mut() = state.follow_suggestion(cx);
            });
            seen.take()
        };
        let click = |cx: &mut TestAppContext| {
            rig.fx
                .update(cx, |state, _w, cx| state.send_suggestion(SAYS, cx));
        };
        rig.draw(&with_box(&["❯ "], 2), cx);
        assert_eq!(offered(cx), None);
        rig.draw(&with_box(&[SUGGESTION], 2), cx);
        assert_eq!(offered(cx).as_deref(), Some(SAYS));
        rig.status(SessionStatus::Running, cx);
        assert_eq!(offered(cx), None, "not while it works");
        rig.status(SessionStatus::ResponseReady, cx);

        // It changed between the look and the click.
        rig.draw(&with_box(&["❯ \x1b[2mno, leave it\x1b[0m"], 2), cx);
        click(cx);
        rig.draw(&with_box(&[SUGGESTION], 2), cx);
        // The terminal still shows it at the second click.
        click(cx);
        click(cx);
        assert_eq!(offered(cx), None, "used");
        rig.until(cx, || rig.got().ends_with('\r').then_some(()));
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(rig.got(), format!("\x1b[200~{SAYS}\x1b[201~\r"));
    }

    #[gpui::test]
    fn an_unknown_session_is_not_found(cx: &mut TestAppContext) {
        let fx = Fixture::new(cx);
        fx.update(cx, |state, _w, _cx| {
            assert!(matches!(
                super::find(state, "nope"),
                Err(Response::Error {
                    code: ErrorCode::SessionNotFound,
                    ..
                })
            ));
        });
    }
}
