//! Noticing that Claude Code put a prompt back in its input box (DEV-1851).
//!
//! Escape before Claude has shown anything of its answer stops the turn, and
//! the prompt returns to the box as unsent text. No hook fires and the
//! transcript gets no "interrupted" line, so only the screen tells. Measured
//! on 2.1.358, in both of its screen modes:
//!
//! - with the box empty, Escape fills it with the prompt within a quarter of a
//!   second, and the spinner goes;
//! - with a draft in the box, the draft stays and the transcript does get the
//!   line, which `crate::interrupted` reads;
//! - an Escape that only closes `/model` or a list of commands leaves the box
//!   as it was, and Claude works on;
//! - messages that were queued do not come back while Claude works on.
//!
//! **A draft without a spinner does not mean that Claude stopped.** While its
//! answer streams in there is no spinner, and a draft hides "esc to interrupt".
//! So the sign is the change: the box was empty when Escape went in, and now
//! holds text that nobody typed.

//!
//! The screen can lag behind the keys: from a paired Mac after a stall, `/mo`
//! and Escape arrive together, and the box still looks empty. So an Escape
//! counts only once Claude has drawn something well after the last input.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::Term;

use super::input_box::{self, InputBox};

/// How long after Escape the prompt may take to come back. Text that appears
/// later came from something else.
const WINDOW: Duration = Duration::from_secs(5);

/// How long the text has to stay, without a spinner, before it counts.
const SETTLE: Duration = Duration::from_millis(500);

/// What Claude draws this long after an input shows what the input did.
const DRAWN: Duration = Duration::from_millis(500);

/// The same after Enter, which leaves the box empty and no list open, so that
/// an Escape after it stops the turn.
const DRAWN_AFTER_ENTER: Duration = Duration::from_millis(100);

const ESCAPE: &[u8] = b"\x1b";

/// An Escape that went into an empty input box.
#[derive(Debug)]
struct Escape {
    at: Instant,
    /// Something else was written since, so text in the box may be from that.
    input_since: bool,
    /// When text nobody typed was first seen in the box.
    back_since: Option<Instant>,
}

#[derive(Debug, Default)]
struct Keys {
    /// From when on Claude's output shows what the last input did.
    shown_from: Option<Instant>,
    escape: Option<Escape>,
}

/// The last Escape of one terminal, and what its screen showed since.
///
/// The terminal's lock is never taken while one of these is held.
#[derive(Debug, Default)]
pub struct PutBack {
    keys: Mutex<Keys>,
    /// When the terminal last got output.
    output: Mutex<Option<Instant>>,
}

impl PutBack {
    /// `bytes` are about to go to the agent, from whoever. Call it before
    /// writing them: it reads the screen that an Escape acts on. Only a lone
    /// Escape takes the terminal's lock.
    pub fn note_input<T>(&self, term: &FairMutex<Term<T>>, bytes: &[u8], now: Instant) {
        if is_mouse_report(bytes) {
            return;
        }
        if bytes != ESCAPE {
            let enter = bytes == b"\r" || bytes.ends_with(b"\x1b[201~\r");
            let drawn = if enter { DRAWN_AFTER_ENTER } else { DRAWN };
            let mut keys = lock(&self.keys);
            keys.shown_from = Some(now + drawn);
            if let Some(escape) = keys.escape.as_mut() {
                escape.input_since = true;
            }
            return;
        }
        let output = *lock(&self.output);
        let shown_from = lock(&self.keys).shown_from;
        let is_shown = shown_from.is_none_or(|from| output.is_some_and(|at| at >= from));
        // A second Escape finds the prompt already back. The first one counts.
        if is_shown && input_box::read(&term.lock()) == InputBox::Empty {
            lock(&self.keys).escape = Some(Escape {
                at: now,
                input_since: false,
                back_since: None,
            });
        }
    }

    /// The agent has drawn something.
    pub fn note_output(&self, now: Instant) {
        *lock(&self.output) = Some(now);
    }

    /// Whether the last Escape put the prompt back, so that no turn runs.
    ///
    /// Ask a few times a second: without a recent Escape it costs nothing. Any
    /// doubt is a no, because a session that is wrongly taken for idle gets
    /// other agents' messages typed into it.
    pub fn seen<T>(&self, term: &FairMutex<Term<T>>, now: Instant) -> bool {
        if lock(&self.keys).escape.is_none() {
            return false;
        }
        let back = {
            let term = term.lock();
            let has_text =
                input_box::read(&term) == InputBox::Draft || input_box::fills_screen(&term);
            has_text && !input_box::shows_spinner(&term)
        };
        let mut keys = lock(&self.keys);
        let Some(escape) = keys.escape.as_mut() else {
            return false;
        };
        if now.saturating_duration_since(escape.at) > WINDOW {
            keys.escape = None;
            return false;
        }
        match escape.back_since {
            Some(since) if back => now.saturating_duration_since(since) >= SETTLE,
            // It was sent again, or Claude works after all.
            Some(_) => {
                keys.escape = None;
                false
            }
            None => {
                if back && !escape.input_since {
                    escape.back_since = Some(now);
                }
                false
            }
        }
    }

    /// The Escape has been acted on. What runs next is another turn.
    pub fn forget(&self) {
        lock(&self.keys).escape = None;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The pointer moved or was clicked, which types nothing.
fn is_mouse_report(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x1b[<") || bytes.starts_with(b"\x1b[M")
}

#[cfg(test)]
mod tests {
    use super::super::input_box::screens::{
        with_box, working, EMPTY, PUT_BACK, STREAMING_WITH_DRAFT, TALLER_THAN_WINDOW,
    };
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    /// A terminal whose clock and screen the test sets.
    struct Screen {
        put_back: PutBack,
        term: FairMutex<Term<VoidListener>>,
        start: Instant,
    }

    impl Screen {
        fn new(screen: &str) -> Self {
            let term = Term::new(Config::default(), &TermSize::new(80, 12), VoidListener);
            let mut new = Screen {
                put_back: PutBack::default(),
                term: FairMutex::new(term),
                start: Instant::now(),
            };
            new.draw(screen);
            new
        }

        fn draw(&mut self, screen: &str) {
            Processor::<StdSyncHandler>::new().advance(&mut *self.term.lock(), screen.as_bytes());
        }

        fn at(&self, ms: u64) -> Instant {
            self.start + Duration::from_millis(ms)
        }

        fn press(&self, bytes: &[u8], ms: u64) {
            self.put_back.note_input(&self.term, bytes, self.at(ms));
        }

        /// Look every 250 ms over a span, as the poller does.
        fn seen(&self, from_ms: u64, to_ms: u64) -> bool {
            (from_ms..=to_ms).step_by(250).fold(false, |seen, ms| {
                self.put_back.seen(&self.term, self.at(ms)) || seen
            })
        }
    }

    #[test]
    fn a_prompt_put_back_by_escape_is_seen() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(ESCAPE, 0);
        assert!(!s.seen(0, 0), "Claude has not reacted yet");
        s.draw(PUT_BACK);
        assert!(!s.seen(250, 500), "it has to stay a moment");
        assert!(s.seen(750, 750));
    }

    /// The prompt of a session that another agent started is often longer
    /// than the window. Shortened from Claude Code 2.1.358.
    #[test]
    fn a_long_prompt_that_scrolls_in_its_box_is_seen() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(ESCAPE, 0);
        let rule = "─".repeat(60);
        s.draw(&format!(
            "\x1b[2J\x1b[H─── ↑ 31 more {rule}\r\n  Rule 39: be careful with step 39.\r\n  \
             Rule 40: be careful with step 40.\r\n{rule}\r\n  auto mode on\x1b[?25h\x1b[3;36H"
        ));
        assert!(s.seen(250, 750));
    }

    /// The trap: Escape closed the list of commands and Claude writes its
    /// answer. The screen is the same as after an interrupt.
    #[test]
    fn a_draft_that_was_there_before_escape_says_nothing() {
        let mut s = Screen::new(&working(&["❯ /mo"]));
        s.press(ESCAPE, 0);
        s.draw(STREAMING_WITH_DRAFT);
        assert!(!s.seen(250, 4_000));
    }

    /// What was typed before Escape has to be on the screen by then.
    #[test]
    fn an_escape_right_behind_other_keys_says_nothing() {
        // Claude's last output came: never, before the key, too soon after it.
        for output in [None, Some(50), Some(550)] {
            let mut s = Screen::new(&working(EMPTY));
            if let Some(ms) = output {
                s.put_back.note_output(s.at(ms));
            }
            s.press(b"/", 100);
            s.press(ESCAPE, 2_000);
            s.draw(STREAMING_WITH_DRAFT);
            assert!(!s.seen(2_250, 6_000), "{output:?}");
        }
    }

    #[test]
    fn an_escape_after_keys_that_were_deleted_again_is_seen() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(b"\x7f", 0);
        s.put_back.note_output(s.at(500));
        s.press(ESCAPE, 510);
        s.draw(PUT_BACK);
        assert!(s.seen(750, 1_250));
    }

    /// "Oops" right after sending: typed, or pasted by Allele.
    #[test]
    fn an_escape_soon_after_enter_is_seen() {
        for sent in [&b"\r"[..], b"\x1b[200~think hard\x1b[201~\r"] {
            let mut s = Screen::new(&working(EMPTY));
            s.press(sent, 0);
            s.put_back.note_output(s.at(100));
            s.press(ESCAPE, 110);
            s.draw(PUT_BACK);
            assert!(s.seen(250, 750));
        }
        // But not in one go with it.
        let mut s = Screen::new(&working(EMPTY));
        s.press(b"\r", 0);
        s.put_back.note_output(s.at(90));
        s.press(ESCAPE, 95);
        s.draw(PUT_BACK);
        assert!(!s.seen(250, 4_000));
    }

    #[test]
    fn moving_the_mouse_is_not_typing() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(b"\x1b[<35;10;5M", 0);
        s.press(ESCAPE, 10);
        s.press(b"\x1b[<35;11;5M", 20);
        s.draw(PUT_BACK);
        assert!(s.seen(250, 750));
    }

    /// Without Claude Code's fullscreen setting the box grows past the window.
    #[test]
    fn a_prompt_taller_than_the_window_is_seen() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(ESCAPE, 0);
        s.draw(TALLER_THAN_WINDOW);
        assert!(s.seen(250, 750));
    }

    #[test]
    fn text_typed_after_escape_says_nothing() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(ESCAPE, 0);
        s.press(b"/", 100);
        s.draw(STREAMING_WITH_DRAFT);
        assert!(!s.seen(250, 4_000));
    }

    #[test]
    fn editing_the_prompt_once_it_is_back_changes_nothing() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(ESCAPE, 0);
        s.draw(PUT_BACK);
        assert!(!s.seen(250, 250));
        s.press(b"x", 300);
        assert!(s.seen(500, 750));
    }

    #[test]
    fn pressing_escape_twice_is_seen_too() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(ESCAPE, 0);
        s.draw(PUT_BACK);
        s.press(ESCAPE, 150);
        assert!(s.seen(250, 750));
    }

    #[test]
    fn text_beside_a_spinner_says_nothing() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(ESCAPE, 0);
        s.draw(&working(&["❯ think hard"]));
        assert!(!s.seen(250, 4_000));
    }

    #[test]
    fn a_prompt_sent_again_at_once_says_nothing() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(ESCAPE, 0);
        s.draw(PUT_BACK);
        assert!(!s.seen(250, 250));
        s.press(b"\r", 300);
        s.draw(&working(EMPTY));
        assert!(!s.seen(500, 500));
        // And a draft typed while the new turn writes its answer.
        s.draw(STREAMING_WITH_DRAFT);
        assert!(!s.seen(750, 4_000));
    }

    #[test]
    fn text_that_appears_much_later_says_nothing() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(ESCAPE, 0);
        assert!(!s.seen(0, 5_000));
        s.draw(PUT_BACK);
        assert!(!s.seen(5_250, 9_000));
    }

    #[test]
    fn without_escape_text_in_the_box_says_nothing() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(b"x", 0);
        s.draw(PUT_BACK);
        assert!(!s.seen(250, 4_000));
    }

    #[test]
    fn once_acted_on_it_is_over() {
        let mut s = Screen::new(&working(EMPTY));
        s.press(ESCAPE, 0);
        s.draw(&with_box(&["❯ think hard"], 12));
        assert!(s.seen(250, 750));
        s.put_back.forget();
        assert!(!s.seen(1_000, 4_000));
    }
}
