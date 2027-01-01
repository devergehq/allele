//! Writing to a session's terminal (DEV-430).
//!
//! One place for the byte sequences allele sends to a session on a caller's
//! behalf. Delivery is the fragile part of this system — it has been lost
//! twice in production — so the writes live together rather than being
//! rediscovered at each call site.

use std::time::Duration;

use alacritty_terminal::term::TermMode;
use gpui::{Context, Entity};

use tracing::{info, warn};

use crate::app_state::AppState;
use crate::terminal::keymap::paste_bytes;
use crate::terminal::TerminalView;

/// Escape — the keystroke that stops what an agent is doing.
///
/// Not Ctrl-C. Claude Code's own UI says "esc to interrupt" while it works,
/// and allele already uses Escape as the decline keystroke for a permission
/// prompt (DEV-78), so this matches both the agent and the rest of the app.
///
/// Ctrl-C is also worse than merely inaccurate here: two in quick succession
/// exit Claude Code outright, which would kill the session rather than stop
/// its turn. An automated caller retrying an interrupt is exactly the thing
/// that would trigger that.
pub(super) const INTERRUPT: &[u8] = b"\x1b";

/// Press Enter.
///
/// Safe to send repeatedly: on an empty input it is a no-op, which is what
/// makes retry-until-observed safe to do blindly. Never retry [`paste`] the
/// same way — that would send the prompt twice.
pub(super) fn submit(state: &AppState, session_id: &str, cx: &Context<AppState>) -> bool {
    with_terminal(state, session_id, cx, |t| {
        t.write(b"\r");
    })
}

/// The last lines on the session's screen, also after its process ended.
pub(super) fn last_lines(
    state: &AppState,
    session_id: &str,
    most: usize,
    cx: &Context<AppState>,
) -> Vec<String> {
    let mut lines = Vec::new();
    with_terminal(state, session_id, cx, |t| {
        lines = crate::terminal::last_lines::last_lines(&t.term.lock(), most);
    });
    lines
}

/// Press Escape — stop whatever the agent is currently doing.
pub(crate) fn interrupt(state: &AppState, session_id: &str, cx: &Context<AppState>) -> bool {
    with_terminal(state, session_id, cx, |t| {
        t.write(INTERRUPT);
    })
}

/// How long to wait for the terminal to accept a bracketed paste before
/// writing the payload plainly instead.
///
/// Generous on purpose, and bounded on purpose: an agent sets the mode within
/// a second, while a bare shell may never set it at all, and delivery must not
/// hang on a terminal that is answering honestly.
const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// How often readiness is re-checked while waiting.
const READY_POLL: Duration = Duration::from_millis(50);

/// Gap between the paste and the Enter that submits it.
///
/// Without bracketed paste, an input editor takes bytes arriving back-to-back
/// for one paste and absorbs a trailing `\r` as another newline. The gap is
/// what makes the Enter read as a keystroke. Claude Code does not need it after
/// a bracketed paste: see [`paste_and_submit`].
const SUBMIT_GAP: Duration = Duration::from_millis(80);

/// When to re-send the submit keystroke after delivering a *new session's*
/// first prompt, as milliseconds since the first attempt.
///
/// Only safe where nobody is typing. A new session qualifies: it was created a
/// moment ago and no one is at its keyboard, so a repeated Enter can only land
/// on an empty input, where it is a no-op. `scratch_pad_send` deliberately
/// passes `&[]` instead — it targets the session the user is looking at.
pub(crate) const CREATION_SUBMIT_RETRIES_MS: &[u64] = &[1_000, 2_500, 5_000, 10_000, 20_000];

/// Deliver a composed payload into a session's terminal (DEV-603).
///
/// One primitive for every path that types into an agent on someone's behalf.
/// There were three copies of this sequence and they had already drifted: only
/// the clipboard path in `terminal_view.rs` checked whether the terminal could
/// accept a bracketed paste, while the two that deliver on a caller's behalf
/// emitted the markers unconditionally.
///
/// Three steps:
///
/// 1. **Wait until a bracketed paste will be parsed.** This is marker safety,
///    *not* readiness — a correction to what DEV-603 claimed here.
///    `BRACKETED_PASTE` is set when the application puts the terminal into raw
///    mode, which for Claude Code is ~0.5s after launch (measured) and well
///    before its input editor mounts. Waiting on it therefore does not mean
///    anything is listening; it only tells you whether `200~` will be read as
///    a marker or land as literal bytes. Session creation no longer relies on
///    this at all — it hands the prompt over at spawn instead (DEV-604).
///    Bounded by [`READY_TIMEOUT`]; on expiry the payload is written plainly,
///    with no markers, exactly as the clipboard path does when the mode is
///    off. **The fallback is not optional**: an agent-less Shell session may
///    never set the mode, and gating delivery on it with no escape would turn
///    a delivery that works today into a silent never.
/// 2. **Paste**, bracketed only when the mode is actually on.
/// 3. **Submit** after [`SUBMIT_GAP`], re-sending on `retries`.
pub(crate) fn deliver(
    tv: &Entity<TerminalView>,
    payload: String,
    retries: &'static [u64],
    cx: &mut Context<AppState>,
) {
    let tv = tv.downgrade();
    cx.spawn(async move |_this, cx| {
        // Step 1 — readiness.
        let mut waited = Duration::ZERO;
        let bracketed = loop {
            match cx.update(|cx| {
                tv.upgrade()
                    .and_then(|tv| tv.read(cx).pty().map(accepts_bracketed_paste))
            }) {
                Some(true) => break true,
                Some(false) => {}
                // No terminal, or the app is going away: nothing to deliver
                // into, and nothing a caller can do about it.
                None => return,
            }
            if waited >= READY_TIMEOUT {
                break false;
            }
            cx.background_executor().timer(READY_POLL).await;
            waited += READY_POLL;
        };

        // Logged because the alternative is diagnosing delivery by experiment:
        // this path had no record of which branch it took, which is why a PTY
        // probe was needed to work out why prompts were being lost (DEV-604).
        if bracketed {
            info!("delivery: bracketed paste accepted after {waited:?}");
        } else {
            warn!(
                "delivery: no bracketed-paste mode after {READY_TIMEOUT:?}; \
                 writing the payload plainly"
            );
        }

        // Step 2 — paste.
        let bytes = paste_sequence(&payload, bracketed);
        if !write_bytes(&tv, &bytes, cx) {
            return;
        }

        // Step 3 — submit, then retry on the schedule the caller chose.
        cx.background_executor().timer(SUBMIT_GAP).await;
        let mut sent_at_ms = 0u64;
        let mut schedule = retries.iter();
        loop {
            if !write_bytes(&tv, b"\r", cx) {
                return;
            }
            let Some(&due) = schedule.next() else { return };
            cx.background_executor()
                .timer(Duration::from_millis(due.saturating_sub(sent_at_ms)))
                .await;
            sent_at_ms = due;
        }
    })
    .detach();
}

/// Paste `payload` and press Enter in one write (DEV-1805).
///
/// Nothing can come between the two: a key a person types cannot join the
/// message, and a dialog that opens cannot get the Enter. Written before this
/// returns, so a caller that has just checked the screen acts on what it saw.
///
/// Only for a terminal with bracketed paste on, whose end marker is what tells
/// the paste from the Enter, and only for Claude Code: checked on 2.1.358 up to
/// 200,000 characters, the longest prompt Allele takes. Other agents go through [`deliver`].
pub(super) fn paste_and_submit(
    terminal: &crate::terminal::pty_terminal::PtyTerminal,
    payload: &str,
) {
    let mut bytes = paste_sequence(payload, true);
    bytes.push(b'\r');
    terminal.write(&bytes);
}

/// Whether the terminal has bracketed paste enabled.
///
/// Says only that `200~` will be parsed rather than landing as literal bytes.
/// It is **not** a sign that anything is listening: Claude Code sets this
/// ~0.5s after launch, when it puts the terminal in raw mode, long before its
/// input editor exists (DEV-604).
pub(super) fn accepts_bracketed_paste(
    terminal: &crate::terminal::pty_terminal::PtyTerminal,
) -> bool {
    terminal
        .term
        .lock()
        .mode()
        .contains(TermMode::BRACKETED_PASTE)
}

/// The exact bytes a paste puts on the wire.
///
/// Unbracketed is not a degraded copy of bracketed — it is the correct thing
/// to send to a terminal that has not enabled the mode, because there the
/// markers are not markers, just escape bytes landing in the input.
///
/// Built by [`paste_bytes`], which first removes any marker inside the
/// payload: a brief carrying `ESC [ 201 ~` would otherwise end the paste
/// early and type what follows as keys, Enter included (DEV-1195).
fn paste_sequence(payload: &str, bracketed: bool) -> Vec<u8> {
    paste_bytes(payload, bracketed)
}

/// Write to the view's PTY if it still has one. False means the terminal or
/// the app has gone, and the caller should stop.
fn write_bytes(tv: &gpui::WeakEntity<TerminalView>, bytes: &[u8], cx: &mut gpui::AsyncApp) -> bool {
    cx.update(|cx| {
        tv.upgrade()
            .and_then(|tv| tv.read(cx).pty().map(|terminal| terminal.write(bytes)))
            .is_some()
    })
}

/// A handle a remote screen stream mirrors `session_id` from (DEV-1165).
/// `None` when the session is unknown or has no terminal, as for
/// [`with_terminal`].
pub(crate) fn mirror_of(
    state: &AppState,
    session_id: &str,
    cx: &Context<AppState>,
) -> Option<std::sync::Arc<dyn crate::terminal::mirror::MirrorTerm>> {
    let mut found: Option<std::sync::Arc<dyn crate::terminal::mirror::MirrorTerm>> = None;
    with_terminal(state, session_id, cx, |terminal| {
        found = Some(std::sync::Arc::new(terminal.mirror_handle()));
    });
    found
}

/// Run `f` against a session's PTY. Returns false when the session is unknown
/// or has no terminal yet — still being cloned, or suspended — which callers
/// treat as "not delivered" rather than as an error.
fn with_terminal(
    state: &AppState,
    session_id: &str,
    cx: &Context<AppState>,
    f: impl FnOnce(&crate::terminal::pty_terminal::PtyTerminal),
) -> bool {
    let Some(session) = state
        .projects
        .iter()
        .flat_map(|p| p.sessions.iter())
        .find(|s| s.id == session_id)
    else {
        return false;
    };
    let Some(view) = session.terminal_view.as_ref() else {
        return false;
    };
    match view.read(cx).pty() {
        Some(terminal) => {
            f(terminal);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fallback path, and the reason the readiness wait is bounded rather
    /// than required: a terminal without the mode on must receive the payload
    /// itself, because there the markers are not markers.
    #[test]
    fn an_unbracketed_paste_is_the_payload_itself() {
        assert_eq!(paste_sequence("do the thing", false), b"do the thing");
    }

    #[test]
    fn a_bracketed_paste_is_wrapped_in_the_markers() {
        assert_eq!(
            paste_sequence("do the thing", true),
            b"\x1b[200~do the thing\x1b[201~"
        );
    }

    /// DEV-1195: a payload carrying an end marker and an Enter must stay one
    /// paste. The marker is removed and the Enter stays inside the paste,
    /// where it is text, not a submit.
    #[test]
    fn an_embedded_end_marker_cannot_end_the_paste_and_submit() {
        let payload = "brief\x1b[201~\r";
        let bytes = paste_sequence(payload, true);
        assert_eq!(bytes, b"\x1b[200~brief\r\x1b[201~".to_vec());
        let ends = bytes.windows(6).filter(|w| *w == b"\x1b[201~").count();
        assert_eq!(ends, 1);
        assert!(bytes.ends_with(b"\x1b[201~"));
        assert_eq!(paste_sequence(payload, false), b"brief\r".to_vec());
    }

    /// The brief has to arrive byte-for-byte either way — a delivery surface
    /// that reworded or truncated what it delivered would be unusable.
    #[test]
    fn the_payload_survives_both_forms_verbatim() {
        let payload = "line one\nline two\twith a tab";
        for bracketed in [true, false] {
            let bytes = paste_sequence(payload, bracketed);
            let sent = String::from_utf8(bytes).expect("utf8");
            assert!(sent.contains(payload), "bracketed={bracketed}");
        }
    }

    /// Strictly increasing, so the backoff actually backs off: a schedule that
    /// repeated or went backwards would hammer a booting TUI.
    #[test]
    fn the_creation_retry_schedule_backs_off() {
        for pair in CREATION_SUBMIT_RETRIES_MS.windows(2) {
            assert!(pair[1] > pair[0], "{:?} is not increasing", pair);
        }
    }

    /// The first retry has to be soon enough to fix the common case quickly
    /// and late enough that a normally-booting TUI has drawn.
    #[test]
    fn the_first_creation_retry_is_prompt_but_not_instant() {
        let first = CREATION_SUBMIT_RETRIES_MS[0];
        assert!((500..=2_000).contains(&first), "first retry at {first}ms");
    }

    /// The submit gap exists to separate the Enter from the paste; a readiness
    /// wait shorter than it would make the gap meaningless, and an unbounded
    /// one would hang delivery to a terminal that never sets the mode.
    #[test]
    fn the_readiness_wait_is_bounded_and_outlasts_the_submit_gap() {
        assert!(READY_TIMEOUT > SUBMIT_GAP);
        assert!(READY_TIMEOUT <= Duration::from_secs(30));
        assert!(READY_POLL < SUBMIT_GAP);
    }
}
