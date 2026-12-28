//! The message box's text as it is on screen: wrapped into rows (DEV-2015).
//! Offsets are bytes in the text, points are from its top left.

use gpui::{point, px, Pixels, Point, SharedString, TextRun, Window, WrappedLine};
use std::ops::Range;

struct Row {
    /// Which `\n`-separated line it is in, and how many rows of it are above.
    line: usize,
    within: usize,
    range: Range<usize>,
}

pub(super) struct Rows {
    text: SharedString,
    lines: Vec<WrappedLine>,
    line_starts: Vec<usize>,
    rows: Vec<Row>,
    pub line_height: Pixels,
}

impl Rows {
    pub fn new(
        text: SharedString,
        runs: &[TextRun],
        font_size: Pixels,
        width: Option<Pixels>,
        window: &Window,
    ) -> Self {
        let shaped = window
            .text_system()
            .shape_text(text.clone(), font_size, runs, width, None);
        let lines: Vec<WrappedLine> = match shaped {
            Ok(lines) => lines.into_vec(),
            Err(e) => {
                tracing::warn!("compose: could not lay out the text: {e}");
                Vec::new()
            }
        };
        let (mut line_starts, mut rows, mut at) = (Vec::new(), Vec::new(), 0);
        for (ix, line) in lines.iter().enumerate() {
            line_starts.push(at);
            let breaks = line.wrap_boundaries().iter().map(|b| {
                let glyph = &line.runs()[b.run_ix].glyphs[b.glyph_ix];
                at + glyph.index
            });
            let mut from = at;
            for (within, to) in breaks.chain([at + line.len()]).enumerate() {
                rows.push(Row {
                    line: ix,
                    within,
                    range: from..to,
                });
                from = to;
            }
            at += line.len() + 1; // the \n
        }
        Self {
            text,
            lines,
            line_starts,
            rows,
            line_height: window.line_height(),
        }
    }

    pub fn is_of(&self, text: &str) -> bool {
        self.text.as_ref() == text
    }

    pub fn height(&self) -> Pixels {
        self.line_height * self.rows.len().max(1) as f32
    }

    /// Where a row was broken is the start of the next.
    fn row_of(&self, offset: usize) -> usize {
        let after = self.rows.partition_point(|r| r.range.start <= offset);
        after.saturating_sub(1)
    }

    /// The top of the caret at `offset`.
    pub fn position(&self, offset: usize) -> Point<Pixels> {
        let ix = self.row_of(offset);
        let y = self.line_height * ix as f32;
        let x = self.rows.get(ix).filter(|r| r.range.start < offset);
        let x = x.and_then(|row| {
            let within = offset - self.line_starts[row.line];
            self.lines[row.line].position_for_index(within, self.line_height)
        });
        point(x.map_or(px(0.0), |p| p.x), y)
    }

    pub fn closest(&self, at: Point<Pixels>) -> usize {
        if at.y < px(0.0) {
            return 0;
        }
        let ix = (at.y / self.line_height) as usize;
        let Some(row) = self.rows.get(ix) else {
            return self.text.len();
        };
        let y = self.line_height * (row.within as f32 + 0.5);
        let line = &self.lines[row.line];
        let within = line.closest_index_for_position(point(at.x, y), self.line_height);
        let offset = self.line_starts[row.line] + within.unwrap_or_else(|nearest| nearest);
        let offset = offset.clamp(row.range.start, row.range.end);
        let goes_on = self.rows.get(ix + 1).is_some_and(|r| r.line == row.line);
        if goes_on && offset == row.range.end {
            // That is the start of the next row; stay on this one.
            let last = self.text[row.range.clone()].chars().next_back();
            return offset - last.map_or(0, char::len_utf8);
        }
        offset
    }

    /// The same distance across, `by` rows down, or `None` past either end.
    pub fn beside(&self, offset: usize, across: Pixels, by: isize) -> Option<usize> {
        let ix = self.row_of(offset).checked_add_signed(by)?;
        let y = self.line_height * (ix as f32 + 0.5);
        (ix < self.rows.len()).then(|| self.closest(point(across, y)))
    }

    /// Left and right edges to mark on each row that `selected` touches.
    pub fn marked(&self, selected: &Range<usize>) -> Vec<(Point<Pixels>, Pixels)> {
        let first = self.row_of(selected.start);
        let last = self.row_of(selected.end);
        let rows = self.rows.iter().enumerate();
        rows.skip(first)
            .take(last + 1 - first)
            .map(|(ix, row)| {
                let start = self.position(selected.start.max(row.range.start));
                let y = self.line_height * ix as f32;
                let end = if ix == last {
                    self.position(selected.end).x
                } else {
                    // A little past the text, so an empty line shows too.
                    let within = row.range.end - self.line_starts[row.line];
                    let line = &self.lines[row.line];
                    let end = line.position_for_index(within, self.line_height);
                    end.map_or(px(0.0), |p| p.x) + px(6.0)
                };
                (point(start.x, y), end)
            })
            .collect()
    }

    /// Each line with where it starts.
    pub fn lines(&self) -> impl Iterator<Item = (Pixels, &WrappedLine)> {
        let first = self.rows.iter().enumerate().filter(|(_, r)| r.within == 0);
        first.map(|(ix, r)| (self.line_height * ix as f32, &self.lines[r.line]))
    }
}
