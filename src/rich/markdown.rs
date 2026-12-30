//! Markdown rendering for Rich Mode text blocks.
//!
//! Parses the assistant's markdown output with `pulldown-cmark` and produces a
//! GPUI tree. Block elements (paragraphs, headings, code blocks, lists) become
//! sibling divs. Inline elements (bold, italic, inline code, links) become
//! `TextRun`s inside a `StyledText` line.
//!
//! Pure function: `render(content, streaming, type_style, id_seed, links) -> Div`.
//! No memoisation, no `Window` parameter — fonts are constructed inline.
//!
//! Links are inert unless the caller passes a [`LinkSink`]. With one, each
//! link's text becomes clickable and hovering it shows the link's full
//! destination, so `[Review Desk](https://evil.example)` cannot pass for a
//! local link (DEV-1252). What a click is allowed to open is the sink's
//! business: rich mode routes it as an agent-origin deep link.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash as _, Hasher as _};
use std::ops::Range;
use std::rc::Rc;

use super::{links, selection};
use crate::rich::column::{mono_width, prose_width, scroll_x, terminal_prose_width};
use crate::syntax::{self, HlLine, TokenColors};
use crate::theme::{theme, with_alpha};
use gpui::{
    div, px, AnyElement, App, Div, ElementId, Font, FontFeatures, FontStyle, FontWeight, Hsla,
    ParentElement as _, SharedString, Styled as _, StyledText, TextRun, UnderlineStyle, Window,
};
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

// ── Palette (Catppuccin Mocha — matches rich_view.rs) ─────────────

const MONO_FAMILY: &str = crate::theme::FONT_MONO;

/// Vertical space between consecutive paragraphs. Heading margins are set
/// against this — a heading that does not clear it separates nothing.
const PARAGRAPH_GAP: f32 = 8.0;

/// The Reader's body face. Named, not left empty: an empty name resolves to
/// GPUI's fallback, which is this same face but only ever its regular weight,
/// so bold text lost its bold (DEV-1909).
const DOCUMENT_FAMILY: &str = "Helvetica";

/// How a render is set: the face and the space around each block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TypeStyle {
    /// A previewed file in the Reader: proportional, headings in larger sizes.
    Document { size: f32 },
    /// The conversation: the terminal's face, size and line height, with one
    /// empty line between blocks (DEV-1909).
    ///
    /// Every block keeps half a line above and below itself, so any two of
    /// them are a full line apart, whichever kinds they are and whether or not
    /// they come from the same message.
    Terminal { size: f32 },
}

impl TypeStyle {
    fn size(self) -> f32 {
        match self {
            Self::Document { size } | Self::Terminal { size } => size,
        }
    }

    /// Half a line in the conversation; `document` pixels in the Reader.
    fn margin(self, document: f32) -> f32 {
        match self {
            Self::Document { .. } => document,
            Self::Terminal { size } => half_line(size),
        }
    }

    /// Code and tables: a point smaller in the Reader, on the grid in the
    /// conversation.
    fn code_size(self) -> f32 {
        match self {
            Self::Document { size } => size - 1.0,
            Self::Terminal { size } => size,
        }
    }

    fn measure(self) -> gpui::Pixels {
        match self {
            Self::Document { size } => prose_width(size),
            Self::Terminal { size } => terminal_prose_width(size),
        }
    }

    fn is_terminal(self) -> bool {
        matches!(self, Self::Terminal { .. })
    }
}

/// Half the empty line between two blocks of the conversation.
pub fn half_line(font_size: f32) -> f32 {
    crate::terminal::line_height(font_size) / 2.0
}

fn body_font(bold: bool, italic: bool) -> Font {
    Font {
        family: DOCUMENT_FAMILY.into(),
        weight: if bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
        features: FontFeatures::default(),
        fallbacks: None,
    }
}

fn mono_font(bold: bool, italic: bool) -> Font {
    Font {
        family: MONO_FAMILY.into(),
        weight: if bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
        features: FontFeatures::disable_ligatures(),
        fallbacks: None,
    }
}

// ── Inline style flags ────────────────────────────────────────────

#[derive(Clone, Copy, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    code: bool,
    link: bool,
    strike: bool,
}

impl InlineStyle {
    fn to_run(self, len: usize, base_color: Hsla, type_style: TypeStyle) -> TextRun {
        let color = if self.link {
            theme().accent
        } else {
            base_color
        };
        let font = if self.code || type_style.is_terminal() {
            mono_font(self.bold, self.italic)
        } else {
            body_font(self.bold, self.italic)
        };
        let background = if self.code {
            Some(with_alpha(theme().bg_raised, 0.6))
        } else {
            None
        };
        let underline = if self.link { Some(link_line()) } else { None };
        let strikethrough = if self.strike {
            Some(gpui::StrikethroughStyle {
                color: Some(base_color),
                thickness: px(1.0),
            })
        } else {
            None
        };
        TextRun {
            len,
            font,
            color,
            background_color: background,
            underline,
            strikethrough,
        }
    }
}

/// A list item's bullet, number or checkbox.
///
/// Held apart from the item's content rather than pushed into the same
/// `StyledText`, so a wrapped line hangs under the text instead of under the
/// marker, and so nesting can be real indentation rather than leading spaces.
/// Both matter much more since DEV-571 narrowed the prose measure: list items
/// wrap far more often than they used to.
#[derive(Clone)]
struct ListMarker {
    text: String,
    color: Hsla,
}

/// Build the marker for the item starting now, advancing an ordered list's
/// counter. `None` for an item with no enclosing list, which malformed
/// markdown can produce.
fn list_marker(list_stack: &mut [Option<u64>], base_color: Hsla) -> Option<ListMarker> {
    match list_stack.last_mut() {
        Some(Some(n)) => {
            let text = format!("{n}.");
            *n += 1;
            Some(ListMarker {
                text,
                color: base_color,
            })
        }
        Some(None) => Some(ListMarker {
            text: "•".to_string(),
            color: base_color,
        }),
        None => None,
    }
}

/// One rendered table cell: its inline text and runs, or `None` when empty.
type TableCell = Option<InlineText>;

/// Accumulates a table's cells as pulldown-cmark walks it.
///
/// The subtlety this exists to hold: **pulldown-cmark wraps the header cells in
/// `TableHead` directly and emits no `TableRow` for them.** Committing the
/// header only on `End(TableRow)` therefore dropped it on the floor, and every
/// table rendered headerless. Alternating row backgrounds used to disguise
/// that; a single hairline rule does not.
#[derive(Default)]
struct TableBuilder {
    in_head: bool,
    current: Vec<TableCell>,
    header: Vec<TableCell>,
    body: Vec<Vec<TableCell>>,
}

impl TableBuilder {
    fn start_table(&mut self) {
        *self = Self::default();
    }

    fn start_head(&mut self) {
        self.in_head = true;
        self.current.clear();
    }

    /// Commit the header here, because no `TableRow` end will arrive for it.
    fn end_head(&mut self) {
        if !self.current.is_empty() {
            self.header = std::mem::take(&mut self.current);
        }
        self.in_head = false;
    }

    fn start_row(&mut self) {
        self.current.clear();
    }

    /// Kept branching on `in_head` as well: a parser that *does* emit a row
    /// inside the head must not push the header into the body.
    fn end_row(&mut self) {
        let row = std::mem::take(&mut self.current);
        if self.in_head {
            self.header = row;
        } else {
            self.body.push(row);
        }
    }

    fn push_cell(&mut self, cell: TableCell) {
        self.current.push(cell);
    }

    fn finish(&mut self) -> (Vec<TableCell>, Vec<Vec<TableCell>>) {
        (
            std::mem::take(&mut self.header),
            std::mem::take(&mut self.body),
        )
    }
}

/// Receives the raw destination of a clicked markdown link.
pub type LinkSink = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// One paragraph/heading/cell's finished inline content.
struct InlineText {
    text: SharedString,
    runs: Vec<TextRun>,
    /// Byte ranges of link text in `text`, each with its destination.
    links: Vec<(Range<usize>, SharedString)>,
    /// Byte ranges of `text` that are set as code.
    code: Vec<Range<usize>>,
}

/// Per-render link state: the caller's sink (if any) and a serial so every
/// interactive text element in the render gets its own id.
struct LinkCtx {
    sink: Option<LinkSink>,
    seed: u64,
    serial: Cell<u64>,
}

impl LinkCtx {
    /// One line of a code block.
    fn line(&self, text: SharedString, runs: Vec<TextRun>, files: bool) -> AnyElement {
        let inline = InlineText {
            text,
            runs,
            links: Vec::new(),
            code: Vec::new(),
        };
        match &self.sink {
            Some(_) => self.element(with_plain_links(inline, files), false),
            None => self.element(inline, false),
        }
    }

    /// Build the text element for `inline`: plain `StyledText` when there is
    /// nothing to click, otherwise an `InteractiveText` whose link ranges
    /// call the sink and show their destination on hover.
    fn element(&self, inline: InlineText, find: bool) -> AnyElement {
        let Some(sink) = self.sink.clone() else {
            let styled = StyledText::new(inline.text.clone()).with_runs(inline.runs);
            return selection::styled(inline.text, styled);
        };
        let inline = if find {
            with_plain_links(inline, true)
        } else {
            inline
        };
        let styled = StyledText::new(inline.text.clone()).with_runs(inline.runs);
        if inline.links.is_empty() {
            return selection::styled(inline.text, styled);
        }
        let ix = self.serial.get();
        self.serial.set(ix + 1);
        let id = ElementId::Name(format!("md-links-{}-{ix}", self.seed).into());
        links::live(id, inline.text, styled, inline.links, sink)
    }
}

/// Add the addresses, and with `files` the files, that are written out rather
/// than linked (DEV-1942).
fn with_plain_links(mut inline: InlineText, files: bool) -> InlineText {
    for (at, target) in links::find(&inline.text, files, &inline.code) {
        let taken = |link: &Range<usize>| link.start < at.end && at.start < link.end;
        if inline.links.iter().any(|(link, _)| taken(link)) {
            continue;
        }
        inline.runs = underlined(inline.runs, &at);
        inline.links.push((at, target));
    }
    inline
}

/// `runs` with the bytes of `at` in the look of a link.
fn underlined(runs: Vec<TextRun>, at: &Range<usize>) -> Vec<TextRun> {
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut start = 0;
    for run in runs {
        let end = start + run.len;
        let (from, to) = (at.start.clamp(start, end), at.end.clamp(start, end));
        for (len, inside) in [(from - start, false), (to - from, true), (end - to, false)] {
            if len == 0 {
                continue;
            }
            let mut part = TextRun { len, ..run.clone() };
            if inside {
                part.color = theme().accent;
                part.underline = Some(link_line());
            }
            out.push(part);
        }
        start = end;
    }
    out
}

fn link_line() -> UnderlineStyle {
    UnderlineStyle {
        color: Some(theme().accent),
        thickness: px(1.0),
        wavy: false,
    }
}

/// Accumulates a single paragraph/heading's worth of inline text + runs.
struct InlineBuilder {
    type_style: TypeStyle,
    text: String,
    runs: Vec<TextRun>,
    style: InlineStyle,
    /// The link being written, as (start byte, destination).
    open_link: Option<(usize, SharedString)>,
    links: Vec<(Range<usize>, SharedString)>,
    code: Vec<Range<usize>>,
}

impl InlineBuilder {
    fn new(type_style: TypeStyle) -> Self {
        Self {
            type_style,
            text: String::new(),
            runs: Vec::new(),
            style: InlineStyle::default(),
            open_link: None,
            links: Vec::new(),
            code: Vec::new(),
        }
    }

    fn begin_link(&mut self, dest: &str) {
        self.style.link = true;
        self.open_link = Some((self.text.len(), SharedString::from(dest.to_string())));
    }

    fn end_link(&mut self) {
        self.style.link = false;
        if let Some((start, dest)) = self.open_link.take() {
            if self.text.len() > start {
                self.links.push((start..self.text.len(), dest));
            }
        }
    }

    fn push(&mut self, segment: &str, base_color: Hsla) {
        if segment.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(segment);
        let len = self.text.len() - start;
        if self.style.code {
            self.code.push(start..self.text.len());
        }
        self.runs
            .push(self.style.to_run(len, base_color, self.type_style));
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn finish(mut self) -> Option<InlineText> {
        if self.text.is_empty() {
            return None;
        }
        // Streaming: a link whose closing bracket has not arrived yet still
        // covers what has been written so far.
        self.end_link();
        debug_assert_eq!(
            self.runs.iter().map(|r| r.len).sum::<usize>(),
            self.text.len(),
            "TextRun len sum must equal text byte length"
        );
        Some(InlineText {
            text: self.text.into(),
            runs: self.runs,
            links: self.links,
            code: self.code,
        })
    }
}

// ── Public API ────────────────────────────────────────────────────

/// Close off whatever inline content has accumulated and append it to
/// `container`, as a list item when we are inside a list and a paragraph
/// otherwise. `marker` is consumed, so the second paragraph of a loose list
/// item indents to match its first without repeating the bullet.
fn flush_inline(
    container: Div,
    inline: &mut InlineBuilder,
    list_depth: usize,
    marker: &mut Option<ListMarker>,
    type_style: TypeStyle,
    links: &LinkCtx,
) -> Div {
    let Some(text) = std::mem::replace(inline, InlineBuilder::new(type_style)).finish() else {
        return container;
    };
    let text = links.element(text, true);
    if list_depth > 0 {
        container.child(list_item_element(
            marker.take(),
            list_depth,
            text,
            type_style,
        ))
    } else {
        container.child(paragraph_element(text, type_style))
    }
}

/// Render markdown-formatted text as a GPUI div tree. Pure function — safe to
/// re-call every frame; pulldown-cmark parses at hundreds of MB/s for the sizes
/// involved here.
///
/// `id_seed` distinguishes this call's code fences from every other call's.
/// Fences scroll horizontally (DEV-577) and GPUI keys a scroll offset by the
/// element's id path, so two blocks sharing a seed would share a scroll
/// position. Callers pass something stable and unique per block.
///
/// `link_sink`, when given, makes links clickable and shows each link's full
/// destination on hover. Without it links are styled but inert.
pub fn render(
    content: &str,
    base_color: Hsla,
    type_style: TypeStyle,
    id_seed: u64,
    link_sink: Option<LinkSink>,
) -> Div {
    let links = LinkCtx {
        sink: link_sink,
        seed: id_seed,
        serial: Cell::new(0),
    };
    let font_size = type_style.size();

    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_TASKLISTS);
    let parser = Parser::new_ext(content, opts);

    let mut container = div().flex().flex_col();
    if type_style.is_terminal() {
        container = container
            .font_family(MONO_FAMILY)
            .line_height(px(crate::terminal::line_height(font_size)));
    }
    // Parent containers while inside blockquotes: on BlockQuote start we swap
    // `container` for a fresh body and push the parent here; on end we wrap the
    // body and append it back to the popped parent. Supports nesting.
    let mut parents: Vec<Div> = Vec::new();

    // Image capture: alt text arrives as Text events between Start/End(Image).
    let mut in_image = false;
    let mut image_alt = String::new();
    let mut image_dest = String::new();

    let mut inline = InlineBuilder::new(type_style);
    let mut current_heading: Option<HeadingLevel> = None;
    let mut in_code_block = false;
    let mut code_buffer = String::new();
    let mut code_lang = String::new();
    // Serial number for this render's code fences, so each gets its own
    // scroll container rather than sharing one.
    let mut fence_ix: u64 = 0;
    // list_stack entries: Some(n) = ordered list with next-number n, None = unordered.
    let mut list_stack: Vec<Option<u64>> = Vec::new();
    // The current item's marker, held until its content is flushed so
    // TaskListMarker can replace a bullet with a checkbox first. It is never
    // pushed into `inline` — that is what cost the hanging indent.
    let mut pending_marker: Option<ListMarker> = None;

    let mut table = TableBuilder::default();

    for event in parser {
        match event {
            Event::Start(Tag::Paragraph) => {
                // No-op: paragraph content accumulates into `inline`.
            }
            Event::End(TagEnd::Paragraph) => {
                container = flush_inline(
                    container,
                    &mut inline,
                    list_stack.len(),
                    &mut pending_marker,
                    type_style,
                    &links,
                );
            }
            Event::Start(Tag::Heading { level, .. }) => {
                container = flush_inline(
                    container,
                    &mut inline,
                    list_stack.len(),
                    &mut pending_marker,
                    type_style,
                    &links,
                );
                current_heading = Some(level);
                inline.style.bold = true;
            }
            Event::End(TagEnd::Heading(_)) => {
                let level = current_heading.take().unwrap_or(HeadingLevel::H6);
                inline.style.bold = false;
                if let Some(text) =
                    std::mem::replace(&mut inline, InlineBuilder::new(type_style)).finish()
                {
                    container = container.child(heading_element(
                        level,
                        links.element(text, true),
                        type_style,
                    ));
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                container = flush_inline(
                    container,
                    &mut inline,
                    list_stack.len(),
                    &mut pending_marker,
                    type_style,
                    &links,
                );
                in_code_block = true;
                code_buffer.clear();
                code_lang = match kind {
                    CodeBlockKind::Fenced(lang) if !lang.is_empty() => lang.to_string(),
                    _ => String::new(),
                };
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = false;
                container = container.child(code_block_element(
                    std::mem::take(&mut code_buffer),
                    std::mem::take(&mut code_lang),
                    type_style,
                    fence_id(id_seed, &mut fence_ix),
                    &links,
                ));
            }
            Event::Start(Tag::List(first_number)) => {
                container = flush_inline(
                    container,
                    &mut inline,
                    list_stack.len(),
                    &mut pending_marker,
                    type_style,
                    &links,
                );
                if list_stack.is_empty() {
                    container = list_edge(container, type_style);
                }
                list_stack.push(first_number);
            }
            Event::End(TagEnd::List(_)) => {
                list_stack.pop();
                if list_stack.is_empty() {
                    container = list_edge(container, type_style);
                }
            }
            Event::Start(Tag::Item) => {
                pending_marker = list_marker(&mut list_stack, base_color);
            }
            Event::End(TagEnd::Item) => {
                // Tight items flush here. A loose item flushed at its paragraph
                // end, which consumed the marker, so this is a no-op for those
                // and for an item with no content at all.
                container = flush_inline(
                    container,
                    &mut inline,
                    list_stack.len(),
                    &mut pending_marker,
                    type_style,
                    &links,
                );
                pending_marker = None;
            }
            // ── Task list checkboxes ──────────────────────────────
            Event::TaskListMarker(checked) => {
                // The checkbox replaces the bullet outright.
                pending_marker = Some(if checked {
                    ListMarker {
                        text: "☑".to_string(),
                        color: theme().success,
                    }
                } else {
                    ListMarker {
                        text: "☐".to_string(),
                        color: with_alpha(theme().text_secondary, 0.6),
                    }
                });
            }
            Event::Start(Tag::Emphasis) => inline.style.italic = true,
            Event::End(TagEnd::Emphasis) => inline.style.italic = false,
            Event::Start(Tag::Strong) => inline.style.bold = true,
            Event::End(TagEnd::Strong) => inline.style.bold = false,
            Event::Start(Tag::Strikethrough) => inline.style.strike = true,
            Event::End(TagEnd::Strikethrough) => inline.style.strike = false,
            Event::Start(Tag::Link { dest_url, .. }) => inline.begin_link(&dest_url),
            Event::End(TagEnd::Link) => inline.end_link(),
            Event::Code(s) => {
                let was = inline.style.code;
                inline.style.code = true;
                inline.push(&s, base_color);
                inline.style.code = was;
            }
            Event::Text(s) => {
                if in_image {
                    // Alt text — collected for the image placeholder, not body.
                    image_alt.push_str(&s);
                } else if in_code_block {
                    code_buffer.push_str(&s);
                } else {
                    inline.push(&s, base_color);
                }
            }
            Event::SoftBreak => {
                if !in_code_block {
                    inline.push(" ", base_color);
                }
            }
            Event::HardBreak => {
                if !in_code_block {
                    inline.push("\n", base_color);
                }
            }
            Event::Rule => {
                container = flush_inline(
                    container,
                    &mut inline,
                    list_stack.len(),
                    &mut pending_marker,
                    type_style,
                    &links,
                );
                container = container.child(
                    div()
                        .my(px(type_style.margin(6.0)))
                        .h(px(1.0))
                        .bg(with_alpha(theme().text_secondary, 0.25)),
                );
            }
            // ── Tables ────────────────────────────────────────────
            Event::Start(Tag::Table(_)) => {
                container = flush_inline(
                    container,
                    &mut inline,
                    list_stack.len(),
                    &mut pending_marker,
                    type_style,
                    &links,
                );
                table.start_table();
            }
            Event::End(TagEnd::Table) => {
                let (header, rows) = table.finish();
                container = container.child(table_element(header, rows, type_style, &links));
            }
            Event::Start(Tag::TableHead) => table.start_head(),
            Event::End(TagEnd::TableHead) => table.end_head(),
            Event::Start(Tag::TableRow) => table.start_row(),
            Event::End(TagEnd::TableRow) => table.end_row(),
            Event::Start(Tag::TableCell) => {
                inline = InlineBuilder::new(type_style);
            }
            Event::End(TagEnd::TableCell) => {
                let cell = std::mem::replace(&mut inline, InlineBuilder::new(type_style)).finish();
                table.push_cell(cell);
            }
            // ── Blockquotes ───────────────────────────────────────
            Event::Start(Tag::BlockQuote(_)) => {
                container = flush_inline(
                    container,
                    &mut inline,
                    list_stack.len(),
                    &mut pending_marker,
                    type_style,
                    &links,
                );
                // Start a fresh body for the quote; remember the parent.
                parents.push(std::mem::replace(&mut container, div().flex().flex_col()));
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                container = flush_inline(
                    container,
                    &mut inline,
                    list_stack.len(),
                    &mut pending_marker,
                    type_style,
                    &links,
                );
                let body = std::mem::replace(&mut container, div());
                let parent = parents.pop().unwrap_or_else(|| div().flex().flex_col());
                let quoted = div()
                    .my(px(quote_margin(type_style)))
                    .pl(px(12.0))
                    .border_l_2()
                    .border_color(with_alpha(theme().text_secondary, 0.4))
                    .child(body);
                container = parent.child(quoted);
            }
            // ── Images ────────────────────────────────────────────
            Event::Start(Tag::Image { dest_url, .. }) => {
                in_image = true;
                image_alt.clear();
                image_dest = dest_url.to_string();
            }
            Event::End(TagEnd::Image) => {
                in_image = false;
                // Flush any inline text before the image sits on its own line.
                container = flush_inline(
                    container,
                    &mut inline,
                    list_stack.len(),
                    &mut pending_marker,
                    type_style,
                    &links,
                );
                container = container.child(image_element(
                    std::mem::take(&mut image_alt),
                    std::mem::take(&mut image_dest),
                    font_size,
                ));
            }
            _ => {
                // Ignore still-unhandled events (footnotes, inline HTML, …).
            }
        }
    }

    // Flush any trailing inline content (streaming: last paragraph may not be
    // terminated yet because the assistant is still generating).
    if !inline.is_empty() {
        if let Some(text) = inline.finish() {
            container = container.child(paragraph_element(links.element(text, true), type_style));
        }
    }

    // Flush any trailing code block content that never got an End event
    // (streaming: the closing ``` has not arrived yet).
    if in_code_block && !code_buffer.is_empty() {
        container = container.child(code_block_element(
            code_buffer,
            std::mem::take(&mut code_lang),
            type_style,
            fence_id(id_seed, &mut fence_ix),
            &links,
        ));
    }

    // Unwind any unterminated blockquotes (streaming: closing not seen yet).
    while let Some(parent) = parents.pop() {
        let body = std::mem::replace(&mut container, div());
        let quoted = div()
            .my(px(quote_margin(type_style)))
            .pl(px(12.0))
            .border_l_2()
            .border_color(with_alpha(theme().text_secondary, 0.4))
            .child(body);
        container = parent.child(quoted);
    }

    container
}

/// Placeholder for an image (we don't fetch/decode image data): an icon plus
/// the alt text, with the destination shown muted when both are present.
fn image_element(alt: String, dest: String, font_size: f32) -> Div {
    let has_alt = !alt.trim().is_empty();
    let primary = if has_alt {
        alt
    } else if !dest.is_empty() {
        dest.clone()
    } else {
        "image".to_string()
    };
    let mut row = div()
        .my(px(6.0))
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .bg(with_alpha(theme().bg_raised, 0.5))
        .border_1()
        .border_color(with_alpha(theme().text_secondary, 0.25))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .text_size(px(font_size - 1.0))
        .child(div().text_color(theme().text_secondary).child("🖼"))
        .child(div().text_color(theme().text_secondary).child(primary));
    if has_alt && !dest.is_empty() {
        row = row.child(
            div()
                .text_size(px((font_size - 3.0).max(9.0)))
                .text_color(with_alpha(theme().text_secondary, 0.6))
                .child(dest),
        );
    }
    row
}

// ── Block builders ────────────────────────────────────────────────

/// Space between a list and what is around it. Its items sit on consecutive
/// lines, so in the conversation the list carries the half line, not the item.
fn list_edge(container: Div, type_style: TypeStyle) -> Div {
    match type_style {
        TypeStyle::Document { .. } => container,
        TypeStyle::Terminal { size } => container.child(div().h(px(half_line(size)))),
    }
}

/// The paragraphs inside a quote bring their own half line in the conversation.
fn quote_margin(type_style: TypeStyle) -> f32 {
    match type_style {
        TypeStyle::Document { .. } => 8.0,
        TypeStyle::Terminal { .. } => 0.0,
    }
}

fn paragraph_element(text: AnyElement, type_style: TypeStyle) -> Div {
    // DEV-571: running text wraps at the prose measure, not the block frame.
    // Code blocks and tables deliberately keep the full frame — their width is
    // determined by their content, and clamping them loses information.
    div()
        .max_w(type_style.measure())
        .py(px(type_style.margin(PARAGRAPH_GAP / 2.0)))
        .text_size(px(type_style.size()))
        .child(text)
}

/// Type size and vertical margins for a heading level, as
/// `(size, margin_top, margin_bottom)`.
///
/// DEV-573: paragraphs sit [`PARAGRAPH_GAP`] apart, so the old 10px heading
/// top-margin separated nothing — hierarchy did not read at all. Top space now
/// clearly exceeds inter-paragraph space, and stays larger than the bottom, so
/// a heading binds to the text it introduces rather than to the text above it.
///
/// The conversation has one size, as the terminal does: bold carries the
/// heading, and the space around it is the same as around anything else.
fn heading_spacing(level: HeadingLevel, type_style: TypeStyle) -> (f32, f32, f32) {
    let font_size = match type_style {
        TypeStyle::Document { size } => size,
        TypeStyle::Terminal { size } => return (size, half_line(size), half_line(size)),
    };
    match level {
        HeadingLevel::H1 => (font_size + 8.0, 22.0, 6.0),
        HeadingLevel::H2 => (font_size + 5.0, 18.0, 5.0),
        HeadingLevel::H3 => (font_size + 3.0, 14.0, 4.0),
        HeadingLevel::H4 => (font_size + 2.0, 11.0, 3.0),
        HeadingLevel::H5 => (font_size + 1.0, 9.0, 3.0),
        HeadingLevel::H6 => (font_size, 9.0, 2.0),
    }
}

fn heading_element(level: HeadingLevel, text: AnyElement, type_style: TypeStyle) -> Div {
    let (size, top, bottom) = heading_spacing(level, type_style);
    let text_div = div()
        .max_w(type_style.measure())
        .text_size(px(size))
        .child(text);

    // No left accent bar: DEV-29 uses a left bar to mark narrative roles
    // (decisions, outcomes), and the same token cannot mean two things in one
    // column. Size and space carry the hierarchy on their own.
    div().mt(px(top)).mb(px(bottom)).child(text_div)
}

/// Cache of highlighted fences, keyed by content + language + palette.
///
/// `render` is documented as safe to call every frame, and GPUI does exactly
/// that for every visible block. Only the tree-sitter *configuration* is
/// cached upstream (`syntax::tree_sitter`) — `Highlighter::highlight` still
/// reparses the whole fence on each call, so without this a screenful of code
/// would be reparsed at frame rate. The palette is part of the key because
/// token colours are baked into the cached `TextRun`s, so a theme change must
/// miss rather than serve stale colours.
///
/// Thread-local because highlighting runs on the render thread, matching the
/// grammar cache it sits in front of.
///
/// Deliberately kept here rather than moved into `syntax` with the highlighter
/// (DEV-578). The bound is a number of ENTRIES, which is only a safe bound
/// because a fence is small. `syntax`'s other consumer is the Reader, whose
/// inputs are whole files — the same cache there would be an unbounded amount
/// of memory wearing a bounded-looking limit.
type FenceCache = HashMap<u64, Rc<Vec<HlLine>>>;

thread_local! {
    static FENCE_CACHE: RefCell<FenceCache> = RefCell::new(HashMap::new());
}

/// Entries retained before the cache is dropped wholesale. A transcript shows
/// far fewer distinct fences than this at once; the bound exists so a very long
/// session cannot grow it without limit.
const FENCE_CACHE_CAPACITY: usize = 128;

fn fence_key(code: &str, ext: &str, colors: &TokenColors) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut hasher);
    ext.hash(&mut hasher);
    // Hsla is not Hash; its bit patterns identify the palette well enough to
    // detect a theme swap.
    for c in [colors.text, colors.comment, colors.keyword, colors.string] {
        c.h.to_bits().hash(&mut hasher);
        c.s.to_bits().hash(&mut hasher);
        c.l.to_bits().hash(&mut hasher);
        c.a.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

/// Highlight a fence, reusing the previous frame's result when nothing changed.
fn highlighted_fence(code: &str, ext: &str, colors: TokenColors) -> Rc<Vec<HlLine>> {
    let key = fence_key(code, ext, &colors);
    FENCE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(hit) = cache.get(&key) {
            return Rc::clone(hit);
        }
        if cache.len() >= FENCE_CACHE_CAPACITY {
            cache.clear();
        }
        let lines = Rc::new(syntax::highlight(code, ext, colors));
        cache.insert(key, Rc::clone(&lines));
        lines
    })
}

/// Map a fence's language tag to the file extension the highlighter keys on.
/// Anything not listed renders as plain monospace rather than being guessed at.
fn ext_for_fence_lang(lang: &str) -> Option<&'static str> {
    Some(match lang.trim().to_ascii_lowercase().as_str() {
        "rust" | "rs" => "rs",
        "typescript" | "ts" => "ts",
        "tsx" | "jsx" | "javascript" | "js" => "tsx",
        "python" | "py" => "py",
        "go" | "golang" => "go",
        "json" => "json",
        "bash" | "sh" | "shell" | "zsh" | "console" => "sh",
        "php" => "php",
        _ => return None,
    })
}

/// A unique element id for the next code fence in this render.
///
/// Both halves matter: the seed separates one block's fences from another's,
/// and the serial separates fences within a block. GPUI keys scroll offsets by
/// the id path, so a repeat would make two fences scroll together.
fn fence_id(seed: u64, ix: &mut u64) -> ElementId {
    let id = ElementId::Name(format!("md-fence-{seed}-{ix}").into());
    *ix += 1;
    id
}

fn code_block_element(
    code: String,
    lang: String,
    type_style: TypeStyle,
    id: ElementId,
    links: &LinkCtx,
) -> Div {
    let font_size = type_style.size();
    let code_size = type_style.code_size();
    let trimmed = if code.ends_with('\n') {
        &code[..code.len() - 1]
    } else {
        &code
    };

    // DEV-573: the surface tint alone says "this is code". The old block also
    // spent a peach left border and a peach language label saying the same
    // thing, and painted every token one flat green — three colour channels
    // encoding a single bit, with none left over for syntax. Highlighting
    // needs those channels back.
    let mut block = div()
        .my(px(type_style.margin(10.0)))
        .rounded(px(6.0))
        .bg(with_alpha(theme().bg_raised, 0.6))
        .flex()
        .flex_col();

    let has_lang = !lang.is_empty();
    if has_lang {
        block = block.child(
            div()
                .px(px(10.0))
                .pt(px(5.0))
                .pb(px(1.0))
                .text_size(px(font_size - 3.0).max(px(9.0)))
                .text_color(theme().text_faint)
                .font_family(MONO_FAMILY)
                .child(lang.clone()),
        );
    }

    let padding_top = if has_lang { px(3.0) } else { px(6.0) };

    if trimmed.is_empty() {
        block = block.child(
            div()
                .px(px(10.0))
                .pt(padding_top)
                .pb(px(6.0))
                .text_size(px(code_size))
                .h(px(code_size + 4.0))
                .text_color(with_alpha(theme().text_secondary, 0.5))
                .child(""),
        );
        return block;
    }

    // DEV-577: the lines size to themselves and the body scrolls sideways
    // inside the block, rather than wrapping. Wrapping does not shorten a code
    // line, it just breaks it across rows and loses the indentation that says
    // where you are. `flex_col` with the default stretch alignment then sizes
    // the column to its widest line, so every line's background — and any
    // future selection highlight — spans the full scrolled width instead of
    // stopping where that particular line happens to end.
    // An explicit content width, computed from the longest line, is what gives
    // the scroller something to scroll — see `column::mono_width`. `min_w` at
    // 100% keeps a short fence from being narrower than its own block.
    let widest = trimmed
        .split('\n')
        .map(str::chars)
        .map(Iterator::count)
        .max();
    let mut content = div()
        .w(mono_width(widest.unwrap_or(0), code_size))
        .min_w(gpui::relative(1.0))
        .px(px(10.0))
        .pt(padding_top)
        .pb(px(6.0))
        .flex()
        .flex_col()
        // `items_start` is load-bearing, not cosmetic: width is the CROSS axis
        // of a flex column, so the default stretch alignment sizes every line
        // to the container. The text then overflows the line while the column
        // stays container-width, and the scroller sees nothing to scroll.
        // Start-aligned, each line sizes to its own content and the column to
        // its widest, which is the overflow the scroller acts on.
        .items_start()
        // And the line that stops the wrap in the first place. `flex_shrink_0` keeps a line
        // from being squeezed, but GPUI measures text against the width it is
        // offered and wraps to it regardless; only a nowrap text style makes a
        // line keep its full length and overflow the scroller.
        .whitespace_nowrap();

    // A recognised fence language goes through the Reader's highlighter
    // (DEV-73), sharing its token palette so the same class is the same colour
    // everywhere. An unrecognised or absent tag renders as plain monospace —
    // guessing a grammar colours code wrongly, which is worse than not at all.
    match ext_for_fence_lang(&lang) {
        Some(ext) => {
            for line in highlighted_fence(trimmed, ext, syntax::theme_colors()).iter() {
                content = content.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(code_size))
                        // A name in quotes is an import more often than a file to
                        // open, so code has addresses only.
                        .child(links.line(line.text.clone(), line.runs.clone(), false)),
                );
            }
        }
        None => {
            for line in trimmed.split('\n') {
                let run = TextRun {
                    len: line.len(),
                    font: mono_font(false, false),
                    color: theme().text_body,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                content = content.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(code_size))
                        .child(links.line(line.to_string().into(), vec![run], true)),
                );
            }
        }
    }
    block.child(scroll_x(id, content))
}

/// One list item: marker in its own cell, content in a flexible one beside it.
///
/// The two-cell layout is what gives a wrapped line its hanging indent — the
/// content column starts to the right of the marker and stays there. Nesting is
/// left padding rather than leading spaces, for the same reason: spaces live
/// inside the text run and vanish the moment it wraps.
///
/// `marker` is `None` for the second and later paragraphs of a loose item,
/// which align with the item's text but do not repeat its bullet.
fn list_item_element(
    marker: Option<ListMarker>,
    depth: usize,
    text: AnyElement,
    type_style: TypeStyle,
) -> Div {
    let font_size = type_style.size();
    let (gap_above, gap_below) = match type_style {
        TypeStyle::Document { .. } => (1.0, 1.0),
        // Without a marker this is a later paragraph of the same item.
        TypeStyle::Terminal { size } if marker.is_none() => {
            (crate::terminal::line_height(size), 0.0)
        }
        TypeStyle::Terminal { .. } => (0.0, 0.0),
    };
    // At least this wide. A longer number takes the room it needs, on one line.
    let marker_w = px(font_size * 1.7);
    let indent = px(depth.saturating_sub(1) as f32 * font_size * 1.2);

    div()
        .max_w(type_style.measure())
        .pt(px(gap_above))
        .pb(px(gap_below))
        .pl(indent)
        .flex()
        .items_start()
        .child(match marker {
            Some(m) => div()
                .flex_shrink_0()
                .min_w(marker_w)
                .pr(px(font_size * 0.6))
                .whitespace_nowrap()
                .text_size(px(font_size))
                .text_color(m.color)
                .child(selection::text(m.text)),
            None => div().flex_shrink_0().w(marker_w),
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(font_size))
                .child(text),
        )
}

fn table_element(
    header: Vec<TableCell>,
    rows: Vec<Vec<TableCell>>,
    type_style: TypeStyle,
    links: &LinkCtx,
) -> Div {
    let cell_size = type_style.code_size();

    // DEV-573: rows are separated by a hairline rule, not by alternating
    // backgrounds. Row parity carries almost no signal at transcript density,
    // and striping spends a lot of ink to convey it. The rule does the same
    // separating job for a fraction of the weight.
    // 0.35, not the 0.2 this started at: once a cell wraps to two lines a
    // near-invisible rule stops associating the row, and a value can be read
    // against the wrong record.
    let rule = with_alpha(theme().text_faint, 0.35);

    let mut table = div()
        .my(px(type_style.margin(8.0)))
        .w_full()
        .min_w_0()
        .rounded(px(6.0))
        .overflow_hidden()
        .flex()
        .flex_col();

    if !header.is_empty() {
        let mut row = div()
            .w_full()
            .min_w_0()
            .flex()
            .border_b_1()
            .border_color(with_alpha(theme().text_faint, 0.45));
        for cell in header {
            let content = if let Some(text) = cell {
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(8.0))
                    .py(px(5.0))
                    .text_size(px(cell_size))
                    .text_color(theme().text_secondary)
                    .font_weight(FontWeight::BOLD)
                    .child(links.element(text, true))
            } else {
                div().flex_1().min_w_0().px(px(8.0)).py(px(5.0))
            };
            row = row.child(content);
        }
        table = table.child(row);
    }

    let last = rows.len().saturating_sub(1);
    for (i, row_cells) in rows.into_iter().enumerate() {
        let mut row = div().w_full().min_w_0().flex();
        if i != last {
            row = row.border_b_1().border_color(rule);
        }
        for cell in row_cells {
            let content = if let Some(text) = cell {
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_size(px(cell_size))
                    .text_color(theme().text_primary)
                    .child(links.element(text, true))
            } else {
                div().flex_1().min_w_0().px(px(8.0)).py(px(4.0))
            };
            row = row.child(content);
        }
        table = table.child(row);
    }

    table
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: TypeStyle = TypeStyle::Document { size: 14.0 };
    const TERMINAL: TypeStyle = TypeStyle::Terminal { size: 13.0 };

    /// The font of a run in `type_style`, bold or not.
    fn run_font(type_style: TypeStyle, bold: bool) -> Font {
        let style = InlineStyle {
            bold,
            ..Default::default()
        };
        style.to_run(1, theme().text_primary, type_style).font
    }

    /// DEV-1909: both faces are named. An empty family falls back to a face
    /// that only ever comes in its regular weight.
    #[test]
    fn prose_names_its_face_and_keeps_bold() {
        assert_eq!(run_font(TERMINAL, false).family, crate::theme::FONT_MONO);
        assert_eq!(run_font(DOC, false).family, DOCUMENT_FAMILY);
        for type_style in [TERMINAL, DOC] {
            assert_eq!(run_font(type_style, true).weight, FontWeight::BOLD);
            assert_ne!(run_font(type_style, true).family, "");
        }
    }

    #[test]
    fn a_conversation_heading_has_the_size_and_space_of_a_paragraph() {
        let line = crate::terminal::line_height(13.0);
        for level in [HeadingLevel::H1, HeadingLevel::H3, HeadingLevel::H6] {
            let (size, top, bottom) = heading_spacing(level, TERMINAL);
            assert_eq!(size, 13.0);
            assert_eq!(top + bottom, line, "one empty line, split in two");
        }
        assert_eq!(TERMINAL.margin(PARAGRAPH_GAP) * 2.0, line);
        assert_eq!(TERMINAL.code_size(), 13.0, "code stays on the grid");
    }

    #[test]
    fn the_conversation_setting_leaves_the_reader_alone() {
        assert_eq!(DOC.margin(PARAGRAPH_GAP / 2.0), 4.0);
        assert_eq!(DOC.code_size(), 13.0);
        assert_eq!(DOC.measure(), prose_width(14.0));
    }

    /// A table cell with plain text and no links.
    fn cell(text: &str) -> InlineText {
        InlineText {
            text: SharedString::from(text.to_string()),
            runs: vec![],
            links: vec![],
            code: Vec::new(),
        }
    }

    /// Drive the parser with a representative sample covering every event type
    /// we handle. The debug_asserts inside `InlineBuilder::finish` fire on any
    /// TextRun-length drift, so a successful run here proves the invariant
    /// holds across nested and edge-case markdown.
    #[test]
    fn parses_representative_markdown_without_panic() {
        let sample = r#"# Heading One

A paragraph with **bold**, *italic*, `inline code`, ~~strike~~, and a [link](https://example.com).

## H2

### H3

Nested styles: **bold with *italic inside***.

```rust
fn main() {
    println!("hello");
}
```

```
```

- bullet one
- bullet **two**
  - nested
- [link](x)

- [ ] unchecked task
- [x] completed task
- [ ] another open item

1. first
2. second

| Name | Region | Status |
|------|--------|--------|
| prod | us-east-1 | **running** |
| uat  | ap-southeast-2 | stopped |

---

Mid-stream **unterminated
"#;
        // Streaming = true, then false. Both paths must not panic.
        let _ = render(sample, theme().text_body, DOC, 0, None);
        let _ = render(sample, theme().text_body, DOC, 0, None);
    }

    #[test]
    fn heading_top_margin_clears_the_paragraph_gap() {
        // A heading whose top margin does not exceed the space between two
        // paragraphs is invisible as a separator — the DEV-573 bug.
        for level in [
            HeadingLevel::H1,
            HeadingLevel::H2,
            HeadingLevel::H3,
            HeadingLevel::H4,
            HeadingLevel::H5,
            HeadingLevel::H6,
        ] {
            let (_, top, _) = heading_spacing(level, DOC);
            assert!(
                top > PARAGRAPH_GAP,
                "{level:?} top margin {top} must exceed the {PARAGRAPH_GAP}px paragraph gap"
            );
        }
    }

    #[test]
    fn headings_bind_downward_to_the_text_they_introduce() {
        for level in [
            HeadingLevel::H1,
            HeadingLevel::H2,
            HeadingLevel::H3,
            HeadingLevel::H4,
            HeadingLevel::H5,
            HeadingLevel::H6,
        ] {
            let (_, top, bottom) = heading_spacing(level, DOC);
            assert!(
                top > bottom,
                "{level:?} must sit closer to what follows it than to what precedes it"
            );
        }
    }

    #[test]
    fn heading_hierarchy_is_monotonic() {
        let levels = [
            HeadingLevel::H1,
            HeadingLevel::H2,
            HeadingLevel::H3,
            HeadingLevel::H4,
            HeadingLevel::H5,
            HeadingLevel::H6,
        ];
        for pair in levels.windows(2) {
            let (size_a, top_a, _) = heading_spacing(pair[0], DOC);
            let (size_b, top_b, _) = heading_spacing(pair[1], DOC);
            assert!(size_a >= size_b, "type size must not grow as depth grows");
            assert!(top_a >= top_b, "top margin must not grow as depth grows");
        }
    }

    #[test]
    fn known_fence_languages_map_to_a_highlighted_extension() {
        assert_eq!(ext_for_fence_lang("rust"), Some("rs"));
        assert_eq!(ext_for_fence_lang("Python"), Some("py"));
        assert_eq!(ext_for_fence_lang("  BASH  "), Some("sh"));
        assert_eq!(ext_for_fence_lang("js"), Some("tsx"));
    }

    #[test]
    fn unknown_fence_languages_are_not_guessed_at() {
        // Guessing a grammar colours code wrongly, which is worse than
        // rendering it plain.
        assert_eq!(ext_for_fence_lang(""), None);
        assert_eq!(ext_for_fence_lang("brainfuck"), None);
        assert_eq!(ext_for_fence_lang("text"), None);
    }

    #[test]
    fn highlighted_and_plain_fences_both_render() {
        let highlighted = "```rust\nfn main() { let x = \"hi\"; }\n```\n";
        let plain = "```brainfuck\n+++++[->+++<]\n```\n";
        let untagged = "```\nno language tag\n```\n";
        for sample in [highlighted, plain, untagged] {
            let _ = render(sample, theme().text_body, DOC, 0, None);
            let _ = render(sample, theme().text_body, DOC, 0, None);
        }
    }

    #[test]
    fn identical_fences_reuse_the_cached_highlight() {
        // The whole point of the cache: a fence that has not changed must not
        // be reparsed on the next frame.
        let first = highlighted_fence("fn main() { let x = 1; }", "rs", syntax::theme_colors());
        let second = highlighted_fence("fn main() { let x = 1; }", "rs", syntax::theme_colors());
        assert!(
            Rc::ptr_eq(&first, &second),
            "an unchanged fence must be served from the cache"
        );
    }

    #[test]
    fn a_different_palette_misses_the_cache() {
        // Token colours are baked into the cached runs, so a theme swap has to
        // miss rather than serve stale colours.
        let colors = syntax::theme_colors();
        let mut swapped = colors;
        swapped.keyword = colors.string;
        assert_ne!(
            fence_key("fn main() {}", "rs", &colors),
            fence_key("fn main() {}", "rs", &swapped),
            "a palette change must change the cache key"
        );
    }

    #[test]
    fn the_fence_cache_stays_bounded() {
        for i in 0..(FENCE_CACHE_CAPACITY * 2) {
            let _ = highlighted_fence(&format!("let x{i} = {i};"), "rs", syntax::theme_colors());
        }
        FENCE_CACHE.with(|cache| {
            assert!(
                cache.borrow().len() <= FENCE_CACHE_CAPACITY,
                "the cache must not grow without bound across a long session"
            );
        });
    }

    #[test]
    fn unordered_items_all_get_the_same_marker() {
        let mut stack = vec![None];
        let c = theme().text_primary;
        for _ in 0..3 {
            assert_eq!(list_marker(&mut stack, c).unwrap().text, "•");
        }
    }

    #[test]
    fn ordered_items_count_up() {
        let mut stack = vec![Some(1)];
        let c = theme().text_primary;
        let seen: Vec<String> = (0..3)
            .map(|_| list_marker(&mut stack, c).unwrap().text)
            .collect();
        assert_eq!(seen, vec!["1.", "2.", "3."]);
    }

    #[test]
    fn an_ordered_list_can_start_anywhere() {
        let mut stack = vec![Some(7)];
        assert_eq!(
            list_marker(&mut stack, theme().text_primary).unwrap().text,
            "7."
        );
    }

    #[test]
    fn an_item_outside_any_list_has_no_marker() {
        // Malformed markdown can emit Item without List; it must not panic.
        let mut stack: Vec<Option<u64>> = Vec::new();
        assert!(list_marker(&mut stack, theme().text_primary).is_none());
    }

    #[test]
    fn markers_carry_no_layout_in_their_text() {
        // The marker used to be a padded string ("  • ") because indentation
        // and spacing lived inside the text run — which is exactly why a
        // wrapped line lost its hanging indent. Both are layout now.
        let mut stack = vec![None, None, None];
        let m = list_marker(&mut stack, theme().text_primary).unwrap();
        assert_eq!(m.text.trim(), m.text, "no padding inside the marker text");
        assert!(!m.text.contains(' '), "no spacing inside the marker text");
    }

    #[test]
    fn nested_and_wrapping_lists_render() {
        let sample = "- a very long bullet that will certainly wrap at any sane \
prose measure and must hang under its own text\n  - nested\n    - deeper\n\n\
1. one\n2. two\n\n- [ ] open\n- [x] done\n\n\
- loose item\n\n  second paragraph of the same item\n";
        let _ = render(sample, theme().text_body, DOC, 0, None);
        let _ = render(sample, theme().text_body, DOC, 0, None);
    }

    #[test]
    fn a_table_header_survives_pulldown_cmarks_event_shape() {
        // pulldown-cmark wraps header cells in TableHead and emits NO TableRow
        // for them. Committing the header only on end_row dropped it entirely,
        // and every table rendered headerless.
        let mut t = TableBuilder::default();
        t.start_table();
        t.start_head();
        t.push_cell(Some(cell("Element")));
        t.push_cell(Some(cell("Before")));
        t.end_head();
        t.start_row();
        t.push_cell(Some(cell("code fence")));
        t.push_cell(Some(cell("flat green")));
        t.end_row();
        let (header, body) = t.finish();
        assert_eq!(header.len(), 2, "the header row must survive");
        assert_eq!(body.len(), 1, "and must not be counted as a body row");
    }

    #[test]
    fn a_header_row_is_still_handled_if_one_is_emitted() {
        // Defensive: a parser that does emit a TableRow inside the head must
        // not push the header into the body.
        let mut t = TableBuilder::default();
        t.start_table();
        t.start_head();
        t.start_row();
        t.push_cell(Some(cell("Element")));
        t.end_row();
        t.end_head();
        let (header, body) = t.finish();
        assert_eq!(header.len(), 1);
        assert!(body.is_empty());
    }

    #[test]
    fn a_headerless_table_keeps_every_row_in_the_body() {
        let mut t = TableBuilder::default();
        t.start_table();
        for _ in 0..3 {
            t.start_row();
            t.push_cell(Some(cell("x")));
            t.end_row();
        }
        let (header, body) = t.finish();
        assert!(header.is_empty());
        assert_eq!(body.len(), 3);
    }

    #[test]
    fn each_table_starts_clean() {
        let mut t = TableBuilder::default();
        t.start_table();
        t.start_head();
        t.push_cell(Some(cell("stale")));
        t.end_head();
        t.start_table();
        let (header, body) = t.finish();
        assert!(
            header.is_empty(),
            "a new table must not inherit the last one"
        );
        assert!(body.is_empty());
    }

    #[test]
    fn every_fence_gets_its_own_scroll_id() {
        // GPUI keys a scroll offset by the element id path, so a repeat would
        // make two fences scroll together.
        let mut ix = 0;
        let a = fence_id(7, &mut ix);
        let b = fence_id(7, &mut ix);
        assert_ne!(a, b, "two fences in one block must not share an id");
    }

    #[test]
    fn fences_in_different_blocks_do_not_collide() {
        let (mut i, mut j) = (0, 0);
        assert_ne!(fence_id(1, &mut i), fence_id(2, &mut j));
    }

    #[test]
    fn the_fence_serial_advances_once_per_fence() {
        let mut ix = 0;
        for _ in 0..3 {
            let _ = fence_id(0, &mut ix);
        }
        assert_eq!(ix, 3);
    }

    #[test]
    fn empty_input_does_not_panic() {
        let _ = render("", theme().text_body, DOC, 0, None);
        let _ = render("", theme().text_body, DOC, 0, None);
    }

    #[test]
    fn plain_text_does_not_panic() {
        let _ = render(
            "Just some normal text without any markdown.",
            theme().text_body,
            DOC,
            0,
            None,
        );
    }

    /// DEV-1252: a link's text range carries its full destination, which is
    /// what the hover tooltip shows — so "[Review Desk](https://evil…)" reads
    /// as the URL it really is.
    #[test]
    fn a_link_records_its_text_range_and_full_destination() {
        let mut b = InlineBuilder::new(TERMINAL);
        let base = theme().text_primary;
        b.push("See ", base);
        b.begin_link("https://evil.example/review-desk?x=1");
        b.push("Review Desk", base);
        b.end_link();
        b.push(" now.", base);
        let text = b.finish().unwrap();
        assert_eq!(text.links.len(), 1);
        let range = text.links[0].0.clone();
        assert_eq!(&text.text[range.clone()], "Review Desk");
        let (ranges, dests): (Vec<_>, Vec<_>) = text.links.into_iter().unzip();
        let hovered = links::link_at(&ranges, &dests, range.start + 3);
        assert_eq!(
            hovered.as_ref().map(|d| d.as_ref()),
            Some("https://evil.example/review-desk?x=1"),
            "hovering the link text shows the whole URL"
        );
        assert_eq!(
            links::link_at(&ranges, &dests, 0),
            None,
            "plain text has no tooltip"
        );
    }

    #[test]
    fn a_link_still_streaming_covers_what_has_arrived() {
        let mut b = InlineBuilder::new(TERMINAL);
        b.begin_link("https://example.com");
        b.push("partial", theme().text_primary);
        let text = b.finish().unwrap();
        assert_eq!(text.links.len(), 1);
        assert_eq!(text.links[0].0, 0..7);
    }

    #[test]
    fn links_render_with_a_sink_without_panicking() {
        let sink: LinkSink = Rc::new(|_url, _w, _cx| {});
        let md = "A [link](https://example.com) and [file](src/main.rs:10).\n\n\
                  - [item](x)\n\n| a | b |\n|---|---|\n| [c](y) | d |\n\n# [H](z)\n";
        let _ = render(md, theme().text_body, DOC, 0, Some(sink.clone()));
        let _ = render(md, theme().text_body, DOC, 0, Some(sink));
    }

    #[test]
    fn task_list_does_not_panic() {
        let _ = render(
            "- [ ] open\n- [x] done\n- [ ] another\n",
            theme().text_body,
            DOC,
            0,
            None,
        );
        let _ = render(
            "- [ ] streaming\n- [x] done\n",
            theme().text_body,
            DOC,
            0,
            None,
        );
    }
}
