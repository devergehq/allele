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

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use alacritty_terminal::term::Term;

use super::input_box::{self, InputBox};

/// How long after Escape the prompt may take to come back. Text that appears
/// later came from something else.
const WINDOW: Duration = Duration::from_secs(5);

/// How long the text has to stay, without a spinner, before it counts.
const SETTLE: Duration = Duration::from_millis(500);

const ESCAPE: &[u8] = b"\x1b";

/// An Escape that went into an empty input box.
#[derive(Debug)]
struct Escape {
    at: Instant,
    /// A person pressed another key since, so text in the box may be theirs.
    typed_since: bool,
    /// When text nobody typed was first seen in the box.
    back_since: Option<Instant>,
}

/// The last Escape of one terminal, and what its screen showed since.
#[derive(Debug, Default)]
pub struct PutBack(Mutex<Option<Escape>>);

impl PutBack {
    /// `bytes` are about to go to the agent: from a person's keyboard, or an
    /// interrupt from Allele. Call it before writing them, because it reads
    /// the screen that they act on.
    pub fn note_input<T>(&self, term: &Term<T>, bytes: &[u8], now: Instant) {
        let escape = bytes == ESCAPE;
        // A second Escape finds the prompt already back. The first one counts.
        let into_empty_box = escape && input_box::read(term) == InputBox::Empty;
        let mut last = self.lock();
        if into_empty_box {
            *last = Some(Escape {
                at: now,
                typed_since: false,
                back_since: None,
            });
        } else if let Some(last) = last.as_mut().filter(|_| !escape) {
            last.typed_since = true;
        }
    }

    /// Whether the last Escape put the prompt back, so that no turn runs.
    ///
    /// Ask a few times a second. Any doubt is a no: a session that is wrongly
    /// taken for idle gets other agents' messages typed into it.
    pub fn seen<T>(&self, term: &Term<T>, now: Instant) -> bool {
        let mut last = self.lock();
        let Some(escape) = last.as_mut() else {
            return false;
        };
        if now.duration_since(escape.at) > WINDOW {
            *last = None;
            return false;
        }
        let back = input_box::read(term) == InputBox::Draft && !input_box::shows_spinner(term);
        match escape.back_since {
            Some(since) if back => now.duration_since(since) >= SETTLE,
            // It was sent again, or Claude works after all.
            Some(_) => {
                *last = None;
                false
            }
            None => {
                if back && !escape.typed_since {
                    escape.back_since = Some(now);
                }
                false
            }
        }
    }

    /// The Escape has been acted on. What runs next is another turn.
    pub fn forget(&self) {
        *self.lock() = None;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Escape>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::super::input_box::screens::{
        with_box, working, EMPTY, PUT_BACK, STREAMING_WITH_DRAFT,
    };
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    /// A terminal whose clock and screen the test sets.
    struct Screen {
        put_back: PutBack,
        term: Term<VoidListener>,
        start: Instant,
    }

    impl Screen {
        fn new(screen: &str) -> Self {
            let term = Term::new(Config::default(), &TermSize::new(80, 12), VoidListener);
            let mut new = Screen {
                put_back: PutBack::default(),
                term,
                start: Instant::now(),
            };
            new.draw(screen);
            new
        }

        fn draw(&mut self, screen: &str) {
            Processor::<StdSyncHandler>::new().advance(&mut self.term, screen.as_bytes());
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
