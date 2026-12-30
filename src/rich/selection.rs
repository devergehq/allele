//! Selecting text in the conversation with the mouse, and copying it
//! (DEV-1948).
//!
//! Every piece of text that can be selected is wrapped by [`text`]. As it is
//! painted it notes where it is, so a press can be traced back to a character.
//! A position is a block, a piece of text in it and a byte, and those sort in
//! reading order, so a selection is two positions and may span blocks that
//! are scrolled out of view.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui::*;

use super::document::{Block, BlockId, BlockKind};
use super::rich_view::RichView;
use crate::theme::theme;

pub const KEY_CONTEXT: &str = "Transcript";

actions!(transcript, [Copy, PreviousMessage, NextMessage]);

/// A place in the conversation. The order of the fields is the reading order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    block: BlockId,
    piece: usize,
    byte: usize,
}

/// What a press selects, and what a drag then grows by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Character,
    Word,
    Piece,
}

struct Selected {
    /// What the press took. The selection never becomes less than this.
    pressed: Range<Place>,
    range: Range<Place>,
    unit: Unit,
}

/// A piece of text as it was last painted.
struct Painted {
    block: BlockId,
    piece: usize,
    text: SharedString,
    layout: TextLayout,
}

#[derive(Clone)]
struct Kept {
    text: SharedString,
    /// What stands between this piece and the one before it in its block.
    gap: &'static str,
}

#[derive(Default)]
struct State {
    painted: Vec<Painted>,
    /// Where each block was put in this frame, also those just out of sight.
    placed: BTreeMap<BlockId, Bounds<Pixels>>,
    /// The pieces seen since the selection began, for what is scrolled away.
    kept: BTreeMap<(BlockId, usize), Kept>,
    selected: Option<Selected>,
    dragging: bool,
    /// Scrolls while the mouse is held past an edge.
    scrolling: Option<Task<()>>,
}

/// The selection of one conversation.
#[derive(Clone, Default)]
pub(super) struct Selection(Rc<RefCell<State>>);

/// The block being painted, and what of it was painted so far.
struct Painting {
    selection: Selection,
    block: BlockId,
    pieces: usize,
    /// The bottom of the current row, and whether it began with a bullet.
    row: Option<(Pixels, bool)>,
}

thread_local! {
    // The pieces of a block are built far from the view, by code that also
    // draws outside a conversation. There they find nothing here.
    static PAINTING: RefCell<Option<Painting>> = const { RefCell::new(None) };
}

impl Selection {
    /// Whether any text is selected.
    pub(super) fn any(&self) -> bool {
        let state = self.0.borrow();
        state.selected.as_ref().is_some_and(|s| !s.range.is_empty())
    }

    /// Forget where things were: the conversation is about to be drawn.
    pub(super) fn new_frame(&self) {
        let mut state = self.0.borrow_mut();
        state.painted.clear();
        state.placed.clear();
    }

    /// The first block of which something is below `y`.
    pub(super) fn first_below(&self, y: Pixels) -> Option<BlockId> {
        let state = self.0.borrow();
        let mut placed = state.placed.iter();
        placed.find(|(_, at)| at.bottom() > y).map(|(id, _)| *id)
    }

    pub(super) fn starts_above(&self, block: BlockId, y: Pixels) -> bool {
        let state = self.0.borrow();
        state.placed.get(&block).is_some_and(|at| at.top() < y)
    }

    /// Whether any of `block` can be seen in `list`.
    pub(super) fn shows(&self, block: BlockId, list: &ListState) -> bool {
        let state = self.0.borrow();
        let window = list.viewport_bounds();
        let at = state.placed.get(&block);
        at.is_some_and(|at| at.bottom() > window.top() && at.top() < window.bottom())
    }

    pub(super) fn clear(&self) {
        let mut state = self.0.borrow_mut();
        state.selected = None;
        state.dragging = false;
        state.scrolling = None;
        state.kept.clear();
    }

    /// The same selection, in a conversation whose ids are `by` higher.
    pub(super) fn shift(&self, by: usize) {
        let mut state = self.0.borrow_mut();
        state.kept = std::mem::take(&mut state.kept)
            .into_iter()
            .map(|((block, piece), kept)| ((block + by, piece), kept))
            .collect();
        if let Some(selected) = &mut state.selected {
            for range in [&mut selected.pressed, &mut selected.range] {
                range.start.block += by;
                range.end.block += by;
            }
        }
    }

    /// What is selected, as it reads on screen. `unseen` gives the text of a
    /// block that was scrolled past without ever being drawn.
    pub(super) fn copied(
        &self,
        blocks: &[Block],
        unseen: impl Fn(usize) -> Option<String>,
    ) -> Option<String> {
        let state = self.0.borrow();
        let range = &state.selected.as_ref()?.range;
        let mut parts: BTreeMap<BlockId, String> = BTreeMap::new();
        for (&(block, piece), kept) in &state.kept {
            let Some(bytes) = covered(range, block, piece, &kept.text) else {
                continue;
            };
            match parts.get_mut(&block) {
                Some(part) => {
                    part.push_str(kept.gap);
                    part.push_str(&kept.text[bytes]);
                }
                None => {
                    parts.insert(block, kept.text[bytes].to_string());
                }
            }
        }
        for (ix, block) in blocks.iter().enumerate() {
            let inside = range.start.block < block.id && block.id < range.end.block;
            let seen = || {
                let pieces = (block.id, 0)..=(block.id, usize::MAX);
                state.kept.range(pieces).next().is_some()
            };
            if inside && !seen() {
                if let Some(text) = unseen(ix) {
                    parts.insert(block.id, text);
                }
            }
        }
        let parts: Vec<String> = parts.into_values().filter(|p| !p.is_empty()).collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// A press at `at`. Three presses in a row take the whole piece.
    fn press(&self, at: Point<Pixels>, clicks: usize, extend: bool) {
        let mut state = self.0.borrow_mut();
        let state = &mut *state;
        state.scrolling = None;
        if extend && state.selected.is_some() {
            state.dragging = true;
            state.drag(at);
            return;
        }
        let unit = match clicks {
            0 | 1 => Unit::Character,
            2 => Unit::Word,
            _ => Unit::Piece,
        };
        state.kept.clear();
        state.selected = state.at(at, unit).map(|pressed| Selected {
            range: pressed.clone(),
            pressed,
            unit,
        });
        state.dragging = state.selected.is_some();
    }
}

impl State {
    /// The unit of text at `at`, or at the text closest to it.
    fn at(&self, at: Point<Pixels>, unit: Unit) -> Option<Range<Place>> {
        let outside =
            |from: Pixels, to: Pixels, x: Pixels| f32::from((from - x).max(x - to).max(px(0.0)));
        let distance = |piece: &Painted| {
            let b = piece.layout.bounds();
            (
                outside(b.top(), b.bottom(), at.y),
                outside(b.left(), b.right(), at.x),
            )
        };
        let piece = self.painted.iter().min_by(|a, b| {
            let (a, b) = (distance(a), distance(b));
            a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
        })?;
        let bytes = match unit {
            Unit::Character => {
                let byte = byte_at(piece, at);
                byte..byte
            }
            Unit::Word => word_at(&piece.text, under(piece, at)),
            Unit::Piece => 0..piece.text.len(),
        };
        let place = |byte| Place {
            block: piece.block,
            piece: piece.piece,
            byte,
        };
        Some(place(bytes.start)..place(bytes.end))
    }

    fn drag(&mut self, at: Point<Pixels>) {
        let Some(unit) = self.selected.as_ref().map(|s| s.unit) else {
            return;
        };
        let Some(here) = self.at(at, unit) else {
            return;
        };
        if let Some(selected) = &mut self.selected {
            selected.range =
                selected.pressed.start.min(here.start)..selected.pressed.end.max(here.end);
        }
    }
}

/// The byte under `at`. Past the end of a shortened text is past all of it.
fn under(piece: &Painted, at: Point<Pixels>) -> usize {
    let (Ok(byte) | Err(byte)) = piece.layout.index_for_position(at);
    if byte >= piece.layout.text().len() {
        return piece.text.len();
    }
    boundary(&piece.text, byte)
}

/// The gap between two characters that is closest to `at`.
fn byte_at(piece: &Painted, at: Point<Pixels>) -> usize {
    let byte = under(piece, at);
    let Some(next) = piece.text[byte..].chars().next() else {
        return byte;
    };
    let after = byte + next.len_utf8();
    let sides = (
        piece.layout.position_for_index(byte),
        piece.layout.position_for_index(after),
    );
    match sides {
        (Some(left), Some(right)) if left.y == right.y && at.x - left.x > right.x - at.x => after,
        _ => byte,
    }
}

fn boundary(text: &str, byte: usize) -> usize {
    super::document::truncate_to_char_boundary(text, byte.min(text.len())).len()
}

/// The word at `byte`, or the run of spaces or signs there.
fn word_at(text: &str, byte: usize) -> Range<usize> {
    let kind = |c: char| match c {
        c if c.is_alphanumeric() || c == '_' => 0,
        c if c.is_whitespace() => 1,
        _ => 2,
    };
    let Some(here) = text[byte..].chars().next().map(kind) else {
        return byte..byte;
    };
    let before = text[..byte].chars().rev().take_while(|c| kind(*c) == here);
    let after = text[byte..].chars().take_while(|c| kind(*c) == here);
    byte - before.map(char::len_utf8).sum::<usize>()
        ..byte + after.map(char::len_utf8).sum::<usize>()
}

/// The bytes of a piece that `range` covers. A piece may have changed since,
/// so they are cut to what it says now.
fn covered(range: &Range<Place>, block: BlockId, piece: usize, text: &str) -> Option<Range<usize>> {
    let key = (block, piece);
    let (start, end) = (range.start, range.end);
    if range.is_empty() || key < (start.block, start.piece) || key > (end.block, end.piece) {
        return None;
    }
    let from = if key == (start.block, start.piece) {
        boundary(text, start.byte)
    } else {
        0
    };
    let to = if key == (end.block, end.piece) {
        boundary(text, end.byte)
    } else {
        text.len()
    };
    Some(from..to.max(from))
}

// ── Drawing ──────────────────────────────────────────────────────

/// `styled` as text that can be selected.
pub(super) fn styled(text: SharedString, styled: StyledText) -> AnyElement {
    let layout = styled.layout().clone();
    around(text, layout, styled.into_any_element())
}

/// Plain `text`, in the style around it, that can be selected.
pub(super) fn text(text: impl Into<SharedString>) -> AnyElement {
    let text = text.into();
    styled(text.clone(), StyledText::new(text))
}

/// `child`, which draws `text` with `layout`, as text that can be selected.
pub(super) fn around(text: SharedString, layout: TextLayout, child: AnyElement) -> AnyElement {
    Piece {
        text,
        layout,
        child,
    }
    .into_any_element()
}

struct Piece {
    text: SharedString,
    layout: TextLayout,
    child: AnyElement,
}

impl Piece {
    /// Note where this piece is, and give the bytes of it that are selected.
    fn note(&self) -> Option<Range<usize>> {
        PAINTING.with_borrow_mut(|painting| {
            let painting = painting.as_mut()?;
            let bounds = self.layout.bounds();
            let gap = match painting.row {
                None => "",
                Some((bottom, bullet)) if bounds.top() < bottom - px(1.0) => {
                    if bullet {
                        " "
                    } else {
                        "\t"
                    }
                }
                // Paragraphs have an empty line between them, rows do not.
                Some((bottom, _)) if bounds.top() - bottom > self.layout.line_height() * 0.9 => {
                    "\n\n"
                }
                Some(_) => "\n",
            };
            let same_row = matches!(gap, " " | "\t");
            let bottom = match painting.row {
                Some((bottom, _)) if same_row => bottom.max(bounds.bottom()),
                _ => bounds.bottom(),
            };
            painting.row = Some((bottom, !same_row && is_bullet(&self.text)));

            let (block, piece) = (painting.block, painting.pieces);
            painting.pieces += 1;
            let mut state = painting.selection.0.borrow_mut();
            state.painted.push(Painted {
                block,
                piece,
                text: self.text.clone(),
                layout: self.layout.clone(),
            });
            let range = state.selected.as_ref()?.range.clone();
            let kept = Kept {
                text: self.text.clone(),
                gap,
            };
            state.kept.insert((block, piece), kept);
            covered(&range, block, piece, &self.text).filter(|bytes| !bytes.is_empty())
        })
    }

    /// Colour `bytes`, over the text because code has a colour behind it.
    fn highlight(&self, bytes: Range<usize>, window: &mut Window) {
        let shown = self.layout.text();
        let end = |byte: usize| match byte >= self.text.len() {
            true => shown.len(),
            false => boundary(&shown, byte),
        };
        let from = self.layout.position_for_index(end(bytes.start));
        let to = self.layout.position_for_index(end(bytes.end));
        let (Some(from), Some(to)) = (from, to) else {
            return;
        };
        let (bounds, height) = (self.layout.bounds(), self.layout.line_height());
        let mut colour = |left: Pixels, right: Pixels, top: Pixels, bottom: Pixels| {
            let area = Bounds::from_corners(point(left, top), point(right, bottom));
            window.paint_quad(fill(area, theme().selection));
        };
        if from.y == to.y {
            colour(from.x, to.x, from.y, from.y + height);
            return;
        }
        colour(from.x, bounds.right(), from.y, from.y + height);
        colour(bounds.left(), bounds.right(), from.y + height, to.y);
        colour(bounds.left(), to.x, to.y, to.y + height);
    }
}

/// Whether `text` is what stands before an item in a list.
fn is_bullet(text: &str) -> bool {
    matches!(text, "•" | "☑" | "☐")
        || text
            .strip_suffix('.')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

impl IntoElement for Piece {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Piece {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        if let Some(bytes) = self.note() {
            self.highlight(bytes, window);
        }
    }
}

/// The drawn `child` of block `block`, whose text belongs to `selection`.
pub(super) fn in_block(selection: &Selection, block: BlockId, child: AnyElement) -> AnyElement {
    InBlock {
        selection: selection.clone(),
        block,
        child,
    }
    .into_any_element()
}

struct InBlock {
    selection: Selection,
    block: BlockId,
    child: AnyElement,
}

impl IntoElement for InBlock {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for InBlock {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut state = self.selection.0.borrow_mut();
        state.placed.insert(self.block, bounds);
        drop(state);
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        // Closing a block leaves fewer pieces in it.
        let block = self.block;
        let mut state = self.selection.0.borrow_mut();
        state.kept.retain(|(of, _), _| *of != block);
        drop(state);
        PAINTING.set(Some(Painting {
            selection: self.selection.clone(),
            block,
            pieces: 0,
            row: None,
        }));
        self.child.paint(window, cx);
        PAINTING.set(None);
    }
}

// ── The mouse ────────────────────────────────────────────────────

/// Lies under the conversation and follows the mouse over it. Under it, so
/// that what takes a press for itself, such as a picture, comes first.
pub(super) fn surface(
    selection: &Selection,
    list: &ListState,
    cx: &mut Context<RichView>,
) -> impl IntoElement {
    let (selection, list) = (selection.clone(), list.clone());
    let view = cx.entity().downgrade();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, _| {
            window.on_mouse_event({
                let (selection, view) = (selection.clone(), view.clone());
                move |event: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || event.button != MouseButton::Left
                        || !hitbox.is_hovered(window)
                    {
                        return;
                    }
                    selection.press(event.position, event.click_count, event.modifiers.shift);
                    let _ = view.update(cx, |_, cx| cx.notify());
                }
            });
            window.on_mouse_event({
                let (selection, view) = (selection.clone(), view.clone());
                // In the capture phase: the mouse may be over anything by now.
                move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || !selection.0.borrow().dragging {
                        return;
                    }
                    if event.pressed_button != Some(MouseButton::Left) {
                        let mut state = selection.0.borrow_mut();
                        state.dragging = false;
                        state.scrolling = None;
                        return;
                    }
                    let at = event.position;
                    selection.0.borrow_mut().drag(at);
                    let task = past_edge(at, bounds)
                        .map(|by| scroll(by, at, selection.clone(), list.clone(), &view, cx));
                    selection.0.borrow_mut().scrolling = task;
                    let _ = view.update(cx, |_, cx| cx.notify());
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, _| {
                if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                    let mut state = selection.0.borrow_mut();
                    state.dragging = false;
                    state.scrolling = None;
                }
            });
        },
    )
    .absolute()
    .size_full()
}

/// How far to scroll at a time with the mouse at `at`: further the further it
/// is past the edge.
fn past_edge(at: Point<Pixels>, bounds: Bounds<Pixels>) -> Option<Pixels> {
    let past = if at.y < bounds.top() {
        at.y - bounds.top()
    } else if at.y > bounds.bottom() {
        at.y - bounds.bottom()
    } else {
        return None;
    };
    Some((past * 0.3).clamp(px(-40.0), px(40.0)))
}

fn scroll(
    by: Pixels,
    at: Point<Pixels>,
    selection: Selection,
    list: ListState,
    view: &WeakEntity<RichView>,
    cx: &mut App,
) -> Task<()> {
    let view = view.clone();
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
        // A list that shows its end says it is past the last item, a whole
        // window below what is at the top.
        if list.logical_scroll_top().item_ix < list.item_count() {
            list.scroll_by(by);
        } else if by < px(0.0) {
            list.scroll_by(by - list.viewport_bounds().size.height);
        }
        selection.0.borrow_mut().drag(at);
        if view.update(cx, |_, cx| cx.notify()).is_err() {
            return;
        }
    })
}

/// The text of a block that was never drawn.
pub(super) fn plain(block: &Block) -> Option<String> {
    match &block.kind {
        BlockKind::Text { content, .. } | BlockKind::Thinking { content } => Some(content.clone()),
        BlockKind::UserPrompt { prompt } => Some(prompt.text.clone()),
        BlockKind::Notice { content, .. } => Some(content.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        point, px, size, Entity, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
        MouseUpEvent, Pixels, Point, TestAppContext, VisualTestContext,
    };

    use super::word_at;
    use crate::rich::{RichView, RichViewEvent};
    use crate::stream::{Prompt, RichEvent, Said, ToolOutput};

    fn text(text: &str) -> RichEvent {
        RichEvent::TextBlock {
            text: text.into(),
            said: Default::default(),
            parent_agent_id: None,
        }
    }

    fn show(
        cx: &mut TestAppContext,
        height: f32,
        events: Vec<RichEvent>,
    ) -> (Entity<RichView>, &mut VisualTestContext) {
        cx.update(|cx| {
            let copy = gpui::KeyBinding::new("cmd-c", super::Copy, Some(super::KEY_CONTEXT));
            cx.bind_keys([copy]);
        });
        let (view, cx) = cx.add_window_view(|_, cx| {
            let kind = crate::settings::AgentKind::Claude;
            RichView::new(cx, "s".into(), 13.0, Default::default(), kind).without_compose()
        });
        cx.simulate_resize(size(px(700.0), px(height)));
        view.update(cx, |view, cx| {
            for event in events {
                view.apply_event(event, cx);
            }
        });
        cx.run_until_parked();
        (view, cx)
    }

    /// The middle of the character at `byte` of the piece that contains
    /// `needle`, counted from where the needle starts.
    fn at(view: &Entity<RichView>, cx: &mut VisualTestContext, needle: &str) -> Point<Pixels> {
        view.read_with(cx, |view, _| {
            let state = view.selection.0.borrow();
            let (piece, byte) = state
                .painted
                .iter()
                .find_map(|p| Some((p, p.text.find(needle)?)))
                .unwrap_or_else(|| panic!("{needle:?} is not on screen"));
            let place = piece.layout.position_for_index(byte).unwrap();
            place + point(px(1.0), piece.layout.line_height() / 2.0)
        })
    }

    fn press(cx: &mut VisualTestContext, position: Point<Pixels>, click_count: usize) {
        cx.simulate_event(MouseDownEvent {
            position,
            click_count,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            first_mouse: false,
        });
    }

    fn drag_to(cx: &mut VisualTestContext, position: Point<Pixels>) {
        cx.simulate_event(MouseMoveEvent {
            position,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        });
    }

    fn let_go(cx: &mut VisualTestContext, position: Point<Pixels>, click_count: usize) {
        cx.simulate_event(MouseUpEvent {
            position,
            click_count,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        });
    }

    fn drag(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
        press(cx, from, 1);
        drag_to(cx, to);
        let_go(cx, to, 1);
    }

    /// What Cmd+C puts on the clipboard, if anything.
    fn copy(cx: &mut VisualTestContext) -> String {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("nothing".into()));
        cx.simulate_keystrokes("cmd-c");
        cx.read_from_clipboard().unwrap().text().unwrap()
    }

    #[gpui::test]
    fn a_drag_copies_the_words_it_covers(cx: &mut TestAppContext) {
        let (view, cx) = show(cx, 400.0, vec![text("One **two** three four")]);
        let (from, to) = (at(&view, cx, "two"), at(&view, cx, " four"));
        drag(cx, from, to);
        assert_eq!(copy(cx), "two three");
        // Backwards is the same.
        drag(cx, to, from);
        assert_eq!(copy(cx), "two three");
        // A click lets go of it.
        cx.simulate_click(from, Modifiers::default());
        assert_eq!(copy(cx), "nothing");
    }

    #[gpui::test]
    fn blocks_paragraphs_lists_and_tables_stay_apart(cx: &mut TestAppContext) {
        let reply = "First\n\nSecond\n\n- a one\n- b two\n\n| h1 | h2 |\n|--|--|\n| c1 | c2 |\n\n\
                     ```\nlet a;\n\nlet b;\n```";
        let thinking = RichEvent::ThinkingBlock {
            thinking: "Hm, yes".into(),
            parent_agent_id: None,
        };
        let (view, cx) = show(cx, 900.0, vec![text(reply), thinking]);
        let (from, to) = (at(&view, cx, "rst"), at(&view, cx, ", yes"));
        drag(cx, from, to);
        assert_eq!(
            copy(cx),
            "rst\n\nSecond\n\n• a one\n• b two\n\nh1\th2\nc1\tc2\n\nlet a;\n\nlet b;\n\nHm"
        );
    }

    #[gpui::test]
    fn two_clicks_take_a_word_and_three_the_paragraph(cx: &mut TestAppContext) {
        let (view, cx) = show(cx, 400.0, vec![text("One two_x, three")]);
        let on = at(&view, cx, "o_x");
        press(cx, on, 2);
        let_go(cx, on, 2);
        assert_eq!(copy(cx), "two_x");
        // And a drag from there goes on by words.
        press(cx, on, 2);
        let to = at(&view, cx, "ree");
        drag_to(cx, to);
        let_go(cx, to, 2);
        assert_eq!(copy(cx), "two_x, three");
        press(cx, on, 3);
        let_go(cx, on, 3);
        assert_eq!(copy(cx), "One two_x, three");
    }

    #[gpui::test]
    fn a_drag_past_the_edge_scrolls_and_keeps_what_it_passed(cx: &mut TestAppContext) {
        let line = |n: usize| format!("Paragraph number {n}.");
        let all: Vec<String> = (0..80).map(line).collect();
        let (view, cx) = show(cx, 300.0, vec![text("Zero"), text(&all.join("\n\n"))]);
        let from = at(&view, cx, " number 79.");
        press(cx, from, 1);
        drag_to(cx, point(px(30.0), px(-80.0)));
        for _ in 0..600 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(16));
            cx.run_until_parked();
        }
        let_go(cx, point(px(30.0), px(-80.0)), 1);
        let copied = copy(cx);
        assert!(copied.contains(&all[..79].join("\n\n")), "{copied}");
        assert!(copied.ends_with("\n\nParagraph"), "{copied}");
    }

    #[gpui::test]
    fn a_drag_over_a_link_selects_and_a_click_opens(cx: &mut TestAppContext) {
        let (view, cx) = show(cx, 400.0, vec![text("See https://a.b/some/page now")]);
        let opened = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = opened.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &RichViewEvent, _| {
                if matches!(event, RichViewEvent::OpenLink { .. }) {
                    count.set(count.get() + 1);
                }
            })
            .detach();
        });
        let (from, to) = (at(&view, cx, "a.b"), at(&view, cx, "/page"));
        drag(cx, from, to);
        assert_eq!((copy(cx).as_str(), opened.get()), ("a.b/some", 0));
        cx.simulate_click(from, Modifiers::default());
        assert_eq!(opened.get(), 1);
    }

    #[gpui::test]
    fn a_header_opens_on_a_click_and_not_after_a_drag(cx: &mut TestAppContext) {
        let edit = RichEvent::EditDiff {
            tool_use_id: "t".into(),
            file_path: "/w/src/some/file.rs".into(),
            old_string: "before".into(),
            new_string: "after".into(),
            parent_agent_id: None,
        };
        let failed = RichEvent::ToolResult {
            tool_use_id: "u".into(),
            output: ToolOutput {
                text: "went wrong\nbadly".into(),
                ..Default::default()
            },
            is_error: true,
            parent_agent_id: None,
        };
        let run = RichEvent::ToolUse {
            tool_use_id: "u".into(),
            tool_name: "Bash".into(),
            input: serde_json::json!({ "command": "make it so" }),
            parent_agent_id: None,
        };
        let (view, cx) = show(cx, 700.0, vec![text("Now"), edit, run, failed]);
        let folded = |view: &Entity<RichView>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                let state = view.selection.0.borrow();
                !state.painted.iter().any(|p| p.text == "after")
            })
        };
        let was = folded(&view, cx);
        let (from, to) = (at(&view, cx, "Edit"), at(&view, cx, "it"));
        drag(cx, from, to);
        assert_eq!((copy(cx).as_str(), folded(&view, cx)), ("Ed", was));
        cx.simulate_click(from, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(folded(&view, cx), !was);

        let (from, to) = (at(&view, cx, "wrong"), at(&view, cx, "ly"));
        drag(cx, from, to);
        assert_eq!(copy(cx), "wrong\nbad");
    }

    #[gpui::test]
    fn the_lines_that_stand_for_folded_work_can_be_selected(cx: &mut TestAppContext) {
        let read = |n: usize| RichEvent::ToolUse {
            tool_use_id: n.to_string(),
            tool_name: "Read".into(),
            input: serde_json::json!({ "file_path": format!("/w/loaf{n}.rs") }),
            parent_agent_id: None,
        };
        let said = |text: &str, said| RichEvent::TextBlock {
            text: text.into(),
            said,
            parent_agent_id: None,
        };
        // Still going on, it is a line of calls. With the reply it is work done.
        let calls = vec![said("Before", Said::Reply), read(1), read(2)];
        let mut done = calls.clone();
        done.push(said("After", Said::Reply));
        for (events, line) in [(calls, "2 reads"), (done, "Worked · 2 calls")] {
            let (view, cx) = show(cx, 400.0, events);
            let shown = |view: &Entity<RichView>, cx: &mut VisualTestContext| {
                view.read_with(cx, |view, _| view.selection.0.borrow().painted.len())
            };
            let closed = shown(&view, cx);
            let from = at(&view, cx, line);
            let to = from + point(px(200.0), px(0.0));
            drag(cx, from, to);
            cx.run_until_parked();
            let copied = copy(cx);
            assert!(copied.starts_with(&line[..7]), "{copied}");
            assert_eq!(shown(&view, cx), closed, "a drag leaves {line:?} closed");

            // From the words above it, the line comes along.
            let above = at(&view, cx, "Before");
            drag(cx, above, to);
            let copied = copy(cx);
            assert!(
                copied.starts_with(&format!("Before\n\n{}", &line[..7])),
                "{copied}"
            );

            for open in [true, false] {
                let on = at(&view, cx, line);
                cx.simulate_click(on, Modifiers::default());
                cx.run_until_parked();
                let shown = shown(&view, cx);
                assert_eq!(
                    shown > closed,
                    open,
                    "{shown} of {closed}, {line:?} at {on:?}"
                );
            }
        }
    }

    #[gpui::test]
    fn a_selection_stays_on_its_words(cx: &mut TestAppContext) {
        let (view, cx) = show(cx, 400.0, vec![text("One two three")]);
        let (from, to) = (at(&view, cx, "two"), at(&view, cx, " three"));
        drag(cx, from, to);
        view.update(cx, |view, cx| {
            view.push_user_prompt(Prompt::from("More"), cx);
            view.apply_event(text(&"Long\n\n".repeat(40)), cx);
        });
        cx.run_until_parked();
        assert_eq!(copy(cx), "two");
    }

    #[test]
    fn a_word_is_letters_or_spaces_or_signs() {
        let text = "é été_1 -- x";
        for (from, word) in [(3, "été_1"), (2, " "), (11, "--"), (14, "x")] {
            assert_eq!(&text[word_at(text, from)], word);
        }
        assert_eq!(word_at(text, text.len()), text.len()..text.len());
    }
}
