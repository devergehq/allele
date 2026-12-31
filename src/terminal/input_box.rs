//! What is in an agent's input box right now, read off the screen (DEV-1805).
//!
//! `sessions_prompt` must not type into a session holding text a person has
//! not sent: the paste would land behind their draft and Enter would send
//! both. Keystrokes alone cannot say whether a draft is still there, because
//! they do not show that it was deleted, recalled from history or restored by
//! an interrupt. The screen does.
//!
//! Claude Code draws its box as a `❯` in the first column between two rules,
//! with the text from the third column on. Measured on 2.1.358:
//!
//! - typed text and `[Pasted text #1]` are drawn normally; the placeholder and
//!   the suggested next prompt are dim;
//! - `!` replaces the `❯` in shell mode, even with nothing typed yet;
//! - the cursor is visible and in the box only while the box has the keyboard,
//!   and it is in the third column while nothing is typed;
//!   A dialog above it, `/model`, the transcript and the background task list
//!   all hide the cursor or move it out, and some leave an empty box on screen;
//! - with `"tui": "fullscreen"`, a draft taller than about half the window
//!   scrolls inside the box: the upper rule reads `─── ↑ 5 more ───`, the lower
//!   one can read `─── ↓ 3 more ───`, and the `❯` may be out of view;
//! - without it the box grows instead, until a draft as tall as the window
//!   pushes the upper rule off the screen.
//!
//! That last one, a dialog drawn instead of the box, and other agents' boxes
//! all read as [`InputBox::NotFound`], which therefore never means "empty".

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputBox {
    /// On screen, has the keyboard, holds nothing.
    Empty,
    /// Holds text nobody has sent, if only spaces, or is in shell mode, where a
    /// paste would run as a command.
    Draft,
    /// On screen and empty, but something else has the keyboard: a dialog or a
    /// list, where Enter picks an option.
    Elsewhere,
    /// No box this module recognises.
    NotFound,
}

/// Columns the `❯` and the space after it take.
const TEXT_START: usize = 2;

/// The shapes Claude Code's spinner goes through.
const SPINNER: &str = "·✢✳✶✻✽*";

/// Read the box off `term`'s live screen, wherever the view is scrolled to.
pub fn read<T>(term: &Term<T>) -> InputBox {
    let grid = term.grid();
    let (lines, columns) = (grid.screen_lines() as i32, grid.columns());
    if columns <= TEXT_START {
        return InputBox::NotFound;
    }
    let first = |line: i32| grid[Line(line)][Column(0)].c;
    // A rule can carry a label further along, so only its start is checked.
    // Conversation text never starts a line with one: it is indented.
    let is_rule = |line: i32| (0..=TEXT_START).all(|c| grid[Line(line)][Column(c)].c == '─');
    let has_prompt = |line: i32| matches!(first(line), '❯' | '!');
    let is_scrolled = |rule: i32| {
        let text: String = (0..columns)
            .map(|c| grid[Line(rule)][Column(c)].c)
            .collect();
        says_more_above(&text)
    };

    // Bottom up: the live box is below anything quoted in the conversation.
    let Some(top) = (1..lines)
        .rev()
        .find(|&l| is_rule(l - 1) && (has_prompt(l) || is_scrolled(l - 1)))
    else {
        return InputBox::NotFound;
    };
    let Some(end) = (top + 1..lines).find(|&l| is_rule(l)) else {
        return InputBox::NotFound;
    };
    // Only text scrolls, whatever the rows still in view hold.
    if is_scrolled(top - 1) {
        return InputBox::Draft;
    }

    let has_text = (top..end).any(|l| {
        (TEXT_START..columns).any(|c| {
            let cell = &grid[Line(l)][Column(c)];
            !cell.c.is_whitespace() && cell.c != '\0' && !cell.flags.contains(Flags::DIM)
        })
    });
    if has_text || first(top) == '!' || end - top > 1 {
        return InputBox::Draft;
    }
    let cursor = grid.cursor.point;
    if !term.mode().contains(TermMode::SHOW_CURSOR) || cursor.line.0 != top {
        InputBox::Elsewhere
    } else if cursor.column.0 != TEXT_START {
        // Spaces look like nothing, but they moved the cursor.
        InputBox::Draft
    } else {
        InputBox::Empty
    }
}

/// What Claude Code suggests saying next, if its box offers something.
///
/// Its own hint, `Try "fix the tests"`, is drawn the same way and is no
/// suggestion. One as long as the row may be cut off, so it is left out: what
/// is shown here gets sent.
pub fn suggestion<T>(term: &Term<T>) -> Option<String> {
    if read(term) != InputBox::Empty {
        return None;
    }
    // An empty box has the cursor on its only row.
    let row = &term.grid()[term.grid().cursor.point.line];
    let columns = term.grid().columns();
    let is_blank = |c: char| c.is_whitespace() || c == '\0';
    if !is_blank(row[Column(columns - 1)].c) {
        return None;
    }
    let text: String = (TEXT_START..columns)
        .map(|c| &row[Column(c)])
        // The second half of a wide character holds nothing of its own.
        .filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER))
        .map(|cell| cell.c)
        .collect();
    let text = text.trim_matches(is_blank);
    let offered = !text.is_empty() && !text.starts_with("Try \"") && !text.ends_with('…');
    offered.then(|| text.to_string())
}

/// Whether Claude Code's spinner is on screen: `✻ Pondering… (4s · thinking)`.
///
/// It says that a turn runs. **Its absence says nothing**: it goes while an
/// answer streams in, and scrolls out of view. A finished turn leaves
/// `✻ Cooked for 4s` there, without the dots.
///
/// With reduced motion it is `● Pondering…`. Elsewhere than on a Mac that is
/// also how an answer starts, so there only that exact shape counts.
pub fn shows_spinner<T>(term: &Term<T>) -> bool {
    (0..term.grid().screen_lines() as i32).any(|line| {
        let text = row_text(term, line);
        let mut rest = text.chars();
        let shape = rest.next();
        let Some(says) = rest.as_str().strip_prefix(' ') else {
            return false;
        };
        match shape {
            Some('●') => says.split_once('…').is_some_and(|(word, after)| {
                !word.is_empty()
                    && word.chars().all(|c| c.is_alphabetic() || c == '-')
                    && (after.trim().is_empty() || after.starts_with(" ("))
            }),
            Some(shape) => SPINNER.contains(shape) && says.contains('…'),
            None => false,
        }
    })
}

/// Whether the box has outgrown the window, as it does on the classic screen:
/// its text fills everything above the lower rule, and the cursor is in it.
///
/// [`read`] calls that [`InputBox::NotFound`]. A dialog drawn in place of the
/// box hides the cursor, and a conversation has the box's upper rule below it.
pub fn fills_screen<T>(term: &Term<T>) -> bool {
    let lines = term.grid().screen_lines() as i32;
    let mut rules = (0..lines).filter(|&l| row_text(term, l).starts_with("───"));
    let (Some(rule), None) = (rules.next(), rules.next()) else {
        return false;
    };
    let cursor = term.grid().cursor.point.line.0;
    term.mode().contains(TermMode::SHOW_CURSOR)
        && cursor < rule
        && (0..rule).all(|l| {
            let text = row_text(term, l);
            text.starts_with("  ") || text.starts_with("❯ ")
        })
}

fn row_text<T>(term: &Term<T>, line: i32) -> String {
    let row = &term.grid()[Line(line)];
    (0..term.grid().columns())
        .map(|c| row[Column(c)].c)
        .collect()
}

/// Whether a rule carries Claude's `↑ 5 more`: rows of the box above the ones
/// in view.
fn says_more_above(rule: &str) -> bool {
    rule.split_once('↑').is_some_and(|(_, after)| {
        let after = after.trim_start();
        let count = after.trim_start_matches(|c: char| c.is_ascii_digit());
        count.len() < after.len() && count.trim_start().starts_with("more")
    })
}

/// Claude Code's screens, for tests here and in `dispatch::manage`.
#[cfg(test)]
pub(crate) mod screens {
    /// The bottom of the screen, `rows` between the two rules, cursor at
    /// `column` of the first of them.
    pub(crate) fn with_box(rows: &[&str], column: usize) -> String {
        let rule = "─".repeat(80);
        format!(
            "\x1b[2J\x1b[H⏺ ok\r\n\x1b[38;5;244m{rule}\x1b[39m\r\n{}\r\n\
             \x1b[38;5;244m{rule}\x1b[39m\r\n  auto mode on (shift+tab to cycle)\
             \x1b[?25h\x1b[3;{}H",
            rows.join("\r\n"),
            column + 1
        )
    }

    /// The same while Claude thinks: its spinner is above the box.
    pub(crate) fn working(rows: &[&str]) -> String {
        let column = rows[0].chars().count().max(2);
        with_box(rows, column).replace("⏺ ok", "✻ Pondering… (4s · thinking)")
    }

    pub(crate) const EMPTY: &[&str] = &["❯ "];
    /// After Escape: the prompt is unsent text again. Shortened from 2.1.358.
    pub(crate) const PUT_BACK: &str = "\x1b[2J\x1b[H\r\n\
        ────────────────────────────────────────\r\n❯ think hard\r\n\
        ────────────────────────────────────────\r\n  auto mode on (shift+tab to cycle)\
        \x1b[?25h\x1b[3;13H";
    /// Claude writes its answer while a draft is in the box: no spinner, and
    /// no "esc to interrupt" either. Shortened from 2.1.358.
    pub(crate) const STREAMING_WITH_DRAFT: &str = "\x1b[2J\x1b[H⏺ 2^61 + 5 is not\r\n\
        ────────────────────────────────────────\r\n❯ /mo\r\n\
        ────────────────────────────────────────\r\n  auto mode on (shift+tab to cycle)\
        \x1b[?25h\x1b[3;6H";

    /// A prompt that came back on the classic screen and is taller than the
    /// window of 12 rows. Shortened from 2.1.358.
    pub(crate) const TALLER_THAN_WINDOW: &str = "\x1b[2J\x1b[H\
        \u{20} Rule 31: be careful.\r\n  Rule 32: be careful.\r\n  Rule 33: be careful.\r\n\
        \u{20} Rule 34: be careful.\r\n\r\n  Rule 36: be careful.\r\n  Rule 37: be careful.\r\n\
        \u{20} Rule 38: be careful.\r\n  Rule 39: be careful.\r\n  Rule 40: be careful.\r\n\
        ────────────────────────────────────────\r\n  auto mode on (shift+tab to cycle)\
        \x1b[?25h\x1b[10;23H";

    pub(crate) const SUGGESTION: &str = "❯ \x1b[2myes, fix it and add tests\x1b[0m";
    pub(crate) const PLACEHOLDER: &str = "❯ \x1b[2mTry \"fix the tests\"\x1b[0m";
}

#[cfg(test)]
mod tests {
    use super::screens::{with_box, PLACEHOLDER, SUGGESTION, TALLER_THAN_WINDOW};
    use super::{fills_screen, read, shows_spinner, suggestion, InputBox};
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::grid::Scroll;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    fn term(bytes: &str) -> Term<VoidListener> {
        let mut term = Term::new(Config::default(), &TermSize::new(80, 12), VoidListener);
        Processor::<StdSyncHandler>::new().advance(&mut term, bytes.as_bytes());
        term
    }

    fn shows(bytes: &str) -> InputBox {
        read(&term(bytes))
    }

    #[test]
    fn a_bare_prompt_or_a_dim_placeholder_is_empty() {
        assert_eq!(shows(&with_box(&["❯ "], 2)), InputBox::Empty);
        assert_eq!(shows(&with_box(&[PLACEHOLDER], 2)), InputBox::Empty);
    }

    #[test]
    fn a_suggestion_is_read_whole_or_not_at_all() {
        let offers = |row: &str, column| suggestion(&term(&with_box(&[row], column)));
        assert_eq!(
            offers(SUGGESTION, 2).as_deref(),
            Some("yes, fix it and add tests")
        );
        assert_eq!(
            offers("❯ \x1b[2m看看 it\x1b[0m", 2).as_deref(),
            Some("看看 it")
        );
        assert_eq!(offers(PLACEHOLDER, 2), None, "Claude Code's own hint");
        assert_eq!(offers("❯ ", 2), None);
        assert_eq!(offers("❯ yes, fix it", 13), None, "typed");
        let long = format!("❯ \x1b[2m{}\x1b[0m", "x".repeat(78));
        assert_eq!(offers(&long, 2), None, "perhaps cut off");
        assert_eq!(offers("❯ \x1b[2myes, fix it and…\x1b[0m", 2), None);
        let without_keyboard = format!("{}\x1b[?25l", with_box(&[SUGGESTION], 2));
        assert_eq!(suggestion(&term(&without_keyboard)), None);
    }

    #[test]
    fn typed_and_pasted_text_is_a_draft() {
        assert_eq!(shows(&with_box(&["❯ half a tho"], 12)), InputBox::Draft);
        assert_eq!(
            shows(&with_box(&["❯ [Pasted text #1 +11 lines]"], 28)),
            InputBox::Draft
        );
        // Text only on the second line, and a second line with nothing on it.
        assert_eq!(shows(&with_box(&["❯ ", "  two"], 2)), InputBox::Draft);
        assert_eq!(shows(&with_box(&["❯ ", "  "], 2)), InputBox::Draft);
    }

    #[test]
    fn typed_spaces_are_a_draft() {
        assert_eq!(shows(&with_box(&["❯    "], 5)), InputBox::Draft);
    }

    /// A paste into shell mode would run as a command, so it is never empty.
    #[test]
    fn shell_mode_is_a_draft_even_with_nothing_typed() {
        assert_eq!(
            shows(&with_box(&["! \x1b[2mTry \"fix\"\x1b[0m"], 2)),
            InputBox::Draft
        );
    }

    /// Claude Code can open a dialog above an empty box and send no hook.
    #[test]
    fn an_empty_box_without_the_keyboard_is_elsewhere() {
        let empty = with_box(&["❯ "], 2);
        assert_eq!(shows(&format!("{empty}\x1b[?25l")), InputBox::Elsewhere);
        assert_eq!(shows(&format!("{empty}\x1b[1;3H")), InputBox::Elsewhere);
    }

    #[test]
    fn a_screen_without_the_box_is_not_found() {
        assert_eq!(shows(""), InputBox::NotFound);
        assert_eq!(shows("  ❯ 1. Yes\r\n    2. No"), InputBox::NotFound);
        // A sent message in the conversation has no rule above it.
        assert_eq!(shows("❯ earlier message\r\n⏺ ok"), InputBox::NotFound);
    }

    /// The classic screen lets the box grow past the window, which leaves only
    /// its lower rule in view.
    #[test]
    fn a_draft_that_outgrew_the_window_is_not_found_rather_than_empty() {
        let rows = "  line\r\n".repeat(14);
        let screen = format!("❯ line\r\n{rows}{}\r\n  auto mode on", "─".repeat(80));
        assert_eq!(shows(&screen), InputBox::NotFound);
    }

    /// The fullscreen one scrolls it inside the box, and the `❯` is out of view.
    #[test]
    fn a_draft_scrolled_inside_the_box_is_a_draft() {
        let rule = "─".repeat(60);
        let scrolled = |label: &str, rows: &str| {
            shows(&format!(
                "⏺ ok\r\n───{label}{rule}\r\n{rows}\r\n{rule}\r\n  auto mode on"
            ))
        };
        assert_eq!(
            scrolled(" ↑ 5 more ", "  line 6\r\n  line 7"),
            InputBox::Draft
        );
        assert_eq!(scrolled(" ↑ 12 more ", "  "), InputBox::Draft, "blank rows");
        // The cursor at the top of the draft: the rest is below.
        assert_eq!(
            shows(&format!(
                "{rule}\r\n❯ line 1\r\n  line 2\r\n─── ↓ 5 more {rule}"
            )),
            InputBox::Draft
        );
        // Another label on a rule says nothing about a draft.
        assert_eq!(scrolled(" Bash command ", "  ls"), InputBox::NotFound);
        assert_eq!(scrolled(" ↑ more ", "  ls"), InputBox::NotFound);
    }

    #[test]
    fn only_a_running_turn_shows_a_spinner() {
        let spins = |row: &str| shows_spinner(&term(&format!("⏺ ok\r\n{row}\r\n")));
        for shape in super::SPINNER.chars() {
            assert!(spins(&format!("{shape} Pondering…")), "{shape}");
        }
        assert!(spins("✢ Pondering… (running UserPromptSubmit hook · 0s)"));
        assert!(!spins("✻ Cooked for 4s · done 5:28 pm"));
        assert!(!spins("  · one of three points…"), "an answer is indented");
        assert!(!spins("❯ · Pondering…"), "a prompt");
        // Reduced motion, and answers that begin the same.
        assert!(spins("● Lollygagging…"));
        assert!(spins("● Sock-hopping… (4s · thinking)"));
        assert!(!spins("● Reading the file… and then the next"));
        assert!(!spins("● Wait… what?"));
    }

    #[test]
    fn only_a_box_that_outgrew_the_window_fills_the_screen() {
        let fills = |bytes: &str| fills_screen(&term(bytes));
        assert!(fills(TALLER_THAN_WINDOW));
        assert_eq!(shows(TALLER_THAN_WINDOW), InputBox::NotFound);
        assert!(
            !fills(&format!("{TALLER_THAN_WINDOW}\x1b[?25l")),
            "a dialog"
        );
        assert!(
            !fills(&format!("{TALLER_THAN_WINDOW}\x1b[12;1H")),
            "elsewhere"
        );
        assert!(!fills(&format!(
            "{TALLER_THAN_WINDOW}\x1b[1;1H⏺ ok\x1b[10;1H"
        )));
        assert!(!fills(&with_box(&["❯ "], 2)), "a box with both rules");
        assert!(!fills(""));
    }

    #[test]
    fn scrolling_back_does_not_change_the_answer() {
        let history = "line\r\n".repeat(40);
        let mut term = term(&format!("{history}{}", with_box(&["❯ draft"], 7)));
        term.scroll_display(Scroll::Top);
        assert_ne!(term.grid().display_offset(), 0);
        assert_eq!(read(&term), InputBox::Draft);
    }
}
