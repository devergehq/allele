//! The last lines on a terminal's screen, to say why a process ended (DEV-2211).

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::Term;

/// Up to `most` lines from the bottom of `term`'s screen, in their order. Lines
/// without text are left out.
pub(crate) fn last_lines<T>(term: &Term<T>, most: usize) -> Vec<String> {
    let grid = term.grid();
    let columns = grid.columns();
    let text = |line: i32| {
        let row = &grid[Line(line)];
        let cells = (0..columns).map(|c| &row[Column(c)]);
        // The second half of a wide character holds nothing of its own.
        let text: String = cells
            .filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER))
            .map(|cell| if cell.c == '\0' { ' ' } else { cell.c })
            .collect();
        text.trim().to_string()
    };
    let mut lines: Vec<String> = (0..grid.screen_lines() as i32)
        .rev()
        .map(text)
        .filter(|text| !text.is_empty())
        .take(most)
        .collect();
    lines.reverse();
    lines
}

#[cfg(test)]
mod tests {
    use super::last_lines;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    #[test]
    fn the_last_lines_with_text_come_in_their_order() {
        let mut term = Term::new(Config::default(), &TermSize::new(40, 10), VoidListener);
        let shown = "one\r\n\r\n  two\r\n看看 three\r\n\r\n";
        Processor::<StdSyncHandler>::new().advance(&mut term, shown.as_bytes());
        assert_eq!(last_lines(&term, 2), ["two", "看看 three"]);
        assert_eq!(last_lines(&term, 9), ["one", "two", "看看 three"]);
    }
}
