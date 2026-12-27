//! Drawing what goes into a tool and what comes out: folded text, and pictures
//! (DEV-576, DEV-1910).

use std::collections::HashMap;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::document::{truncate_to_char_boundary, BlockId};
use super::rich_view::strip_ansi;
use super::RichView;
use crate::stream::{Picture, ToolPicture};
use crate::theme::{theme, with_alpha};

/// The parts of a tool call the reader can open and close.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Part {
    Input,
    Output,
    Picture(usize),
}

/// What the reader opened or closed, where that differs from the default.
///
/// An override rather than a set of open parts, because the default is not
/// uniform: a failed call opens by default and everything else folds, and the
/// reader must be able to reverse either.
#[derive(Default)]
pub(super) struct Opened(HashMap<(BlockId, Part), bool>);

impl Opened {
    fn get(&self, block: BlockId, part: Part) -> Option<bool> {
        self.0.get(&(block, part)).copied()
    }

    /// The same parts, in a conversation whose ids are `by` higher.
    pub(super) fn shift(&mut self, by: usize) {
        self.0 = self
            .0
            .drain()
            .map(|((block, part), open)| ((block + by, part), open))
            .collect();
    }

    fn set(&mut self, block: BlockId, part: Part, open: bool) {
        self.0.insert((block, part), open);
    }
}

// ── Text ─────────────────────────────────────────────────────────

/// Lines shown before text folds.
///
/// About a third of a screen: enough to see what a command did, short enough
/// that a noisy turn stays readable.
const FOLD_LINES: usize = 14;

/// Bytes shown before text folds. Lines alone are not enough: one line can be
/// as long as a whole file (DEV-1910). About as much as [`FOLD_LINES`] full
/// lines.
const FOLD_BYTES: usize = 2_000;

/// A failure opens by default up to this size. Past it the start is shown and
/// the rest is a click away, so one failure cannot fill the conversation.
const OPEN_FAILURE_BYTES: usize = 8_000;

/// How a piece of text is shown.
#[derive(Debug, PartialEq, Eq)]
enum Fold {
    /// Short enough that there is nothing to fold.
    Fits,
    Open,
    /// Only the first `shown` bytes; `more` says what is left.
    Folded {
        shown: usize,
        more: String,
    },
}

/// The one place that decides whether text folds.
fn fold(text: &str, is_error: bool, reader: Option<bool>) -> Fold {
    // Where the first FOLD_LINES lines end, if there are more lines than that.
    let text = text.trim_end_matches('\n');
    let lines_end = text
        .match_indices('\n')
        .nth(FOLD_LINES - 1)
        .map(|(at, _)| at);
    let head = &text[..lines_end.unwrap_or(text.len())];
    if lines_end.is_none() && head.len() <= FOLD_BYTES {
        return Fold::Fits;
    }
    if reader.unwrap_or(is_error && text.len() <= OPEN_FAILURE_BYTES) {
        return Fold::Open;
    }
    let shown = truncate_to_char_boundary(head, FOLD_BYTES).len();
    let more = if shown < head.len() {
        format!("Show {} more characters", text[shown..].chars().count())
    } else {
        match text[shown..].matches('\n').count() {
            1 => "Show 1 more line".to_string(),
            n => format!("Show {n} more lines"),
        }
    };
    Fold::Folded { shown, more }
}

/// Text a tool was given or gave back, folded when it is long.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_text(
    block: BlockId,
    part: Part,
    text: &str,
    colour: Hsla,
    is_error: bool,
    opened: &Opened,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Div {
    let code_size = font_size - 2.0;
    let cleaned = strip_ansi(text);
    let state = fold(&cleaned, is_error, opened.get(block, part));
    let visible = match &state {
        Fold::Folded { shown, .. } => &cleaned[..*shown],
        Fold::Fits | Fold::Open => cleaned.as_str(),
    };

    let surface = with_alpha(theme().bg_hover, 0.3);
    let mut body = div()
        .w_full()
        .min_w_0()
        .px(px(8.0))
        .py(px(6.0))
        .text_color(colour)
        .text_size(px(code_size))
        .font_family(crate::theme::FONT_MONO);
    for line in visible.lines() {
        body = body.child(div().w_full().min_w_0().child(line.to_string()));
    }

    let mut drawn = div()
        .w_full()
        .min_w_0()
        .mt(px(8.0))
        .rounded(px(6.0))
        .overflow_hidden()
        .bg(surface)
        // `relative` so the fade can sit over the last lines. Folded text is
        // shorter rather than scrolling: a scroll region nested inside the
        // scrolling feed costs the reader their place in the outer scroll.
        .relative()
        .child(body);

    let (label, open) = match state {
        Fold::Fits => return drawn,
        Fold::Open => ("Show less".to_string(), true),
        Fold::Folded { more, .. } => (more, false),
    };
    if !open {
        drawn = drawn.child(
            div()
                .absolute()
                .bottom(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .h(px(code_size * 2.5))
                // Purely decorative. A plain div registers no mouse handlers,
                // so it does not intercept the click on the control below it.
                .bg(linear_gradient(
                    180.0,
                    linear_color_stop(with_alpha(surface, 0.0), 0.0),
                    linear_color_stop(surface, 1.0),
                )),
        );
    }
    drawn.child(
        div()
            .id(ElementId::Name(format!("fold-{block}-{part:?}").into()))
            .w_full()
            .px(px(8.0))
            .py(px(3.0))
            .cursor(CursorStyle::PointingHand)
            .text_color(theme().accent)
            .text_size(px(code_size))
            .child(label)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.opened.set(block, part, !open);
                    cx.notify();
                }),
            ),
    )
}

// ── Pictures ─────────────────────────────────────────────────────

/// The box a thumbnail fits in, in points.
const THUMBNAIL: (f32, f32) = (240.0, 120.0);
/// The box an opened picture fits in. It also shrinks to the column.
const OPENED: (f32, f32) = (900.0, 900.0);

/// The size a `width` by `height` picture is drawn at inside `bounds`: its own
/// shape, never enlarged.
fn fit(width: u32, height: u32, bounds: (f32, f32)) -> (f32, f32) {
    let (width, height) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (bounds.0 / width).min(bounds.1 / height).min(1.0);
    ((width * scale).max(1.0), (height * scale).max(1.0))
}

/// A picture decoded no larger than it is drawn.
///
/// GPUI's own loader decodes at full size and keeps the result for as long as
/// the app runs: a screenshot is about 15 MB that way, and a session can hold
/// dozens.
#[derive(Clone, Hash)]
struct Scaled {
    picture: Arc<Picture>,
    width: u32,
    height: u32,
}

impl Scaled {
    /// Two pixels to a point, for a Retina display.
    fn new(picture: Arc<Picture>, bounds: (f32, f32)) -> Self {
        let (width, height) = fit(
            picture.width,
            picture.height,
            (bounds.0 * 2.0, bounds.1 * 2.0),
        );
        Self {
            picture,
            width: width.round() as u32,
            height: height.round() as u32,
        }
    }

    fn decode(&self) -> Result<Arc<RenderImage>, ImageCacheError> {
        let picture = image::load_from_memory(&self.picture.bytes)
            .map_err(|e| ImageCacheError::Image(Arc::new(e)))?;
        let mut pixels = if (picture.width(), picture.height()) == (self.width, self.height) {
            picture.into_rgba8()
        } else {
            picture
                .resize_exact(
                    self.width,
                    self.height,
                    image::imageops::FilterType::Triangle,
                )
                .into_rgba8()
        };
        // GPUI draws BGRA.
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        Ok(Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])))
    }
}

enum DecodeScaled {}

impl Asset for DecodeScaled {
    type Source = Scaled;
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    // Runs on a background thread.
    // An `async fn` would hold `_cx` across threads, which it cannot cross.
    #[allow(clippy::manual_async_fn)]
    fn load(
        source: Scaled,
        _cx: &mut App,
    ) -> impl std::future::Future<Output = Self::Output> + Send + 'static {
        async move { source.decode() }
    }
}

fn unreadable(why: &'static str, font_size: f32) -> Div {
    div()
        .text_color(theme().text_faint)
        .text_size(px(font_size - 2.0))
        .child(why)
}

/// The pictures a tool gave back: thumbnails, each opening larger on a click.
pub(super) fn render_pictures(
    block: BlockId,
    pictures: &[ToolPicture],
    opened: &Opened,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Div {
    let mut row = div()
        .w_full()
        .min_w_0()
        .mt(px(8.0))
        .flex()
        .flex_wrap()
        .items_start()
        .gap(px(8.0));
    for (ix, picture) in pictures.iter().enumerate() {
        let picture = match picture {
            ToolPicture::Picture(picture) => picture.clone(),
            ToolPicture::Unreadable(why) => {
                row = row.child(unreadable(why, font_size));
                continue;
            }
        };
        let part = Part::Picture(ix);
        let open = opened.get(block, part).unwrap_or(false);
        let bounds = if open { OPENED } else { THUMBNAIL };
        let (width, height) = fit(picture.width, picture.height, bounds);
        let scaled = Scaled::new(picture, bounds);
        let source = scaled.clone();
        row = row.child(
            div()
                .id(ElementId::Name(format!("picture-{block}-{ix}").into()))
                .cursor(CursorStyle::PointingHand)
                .w(px(width))
                .max_w_full()
                // Its place is kept while it loads, so nothing jumps, and it
                // keeps its shape when the column is narrower.
                .map(|mut place| {
                    place.style().aspect_ratio = Some(width / height);
                    place
                })
                .child(
                    img(move |window: &mut Window, cx: &mut App| {
                        window.use_asset::<DecodeScaled>(&source, cx)
                    })
                    .size_full()
                    .object_fit(ObjectFit::ScaleDown)
                    .rounded(px(4.0))
                    .with_fallback(move || {
                        unreadable("Picture not shown: it could not be read", font_size)
                            .into_any_element()
                    }),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _event, window, cx| {
                        if open {
                            release(&scaled, window, cx);
                        }
                        this.opened.set(block, part, !open);
                        cx.notify();
                    }),
                ),
        );
    }
    row
}

/// Let go of an opened picture's pixels once it is closed.
fn release(scaled: &Scaled, window: &mut Window, cx: &mut App) {
    if let Some(Ok(pixels)) = window.use_asset::<DecodeScaled>(scaled, cx) {
        cx.drop_image(pixels, Some(window));
    }
    cx.remove_asset::<DecodeScaled>(scaled);
}

#[cfg(test)]
mod tests {
    // Imported by name rather than with a glob: this module's `use gpui::*`
    // brings in gpui's own `test` attribute macro, which shadows the built-in
    // one and sends `#[test]` into infinite expansion.
    use super::{fit, fold, Fold, FOLD_LINES, OPEN_FAILURE_BYTES, THUMBNAIL};

    fn lines(n: usize) -> String {
        "x\n".repeat(n)
    }

    fn is_folded(text: &str, is_error: bool, reader: Option<bool>) -> bool {
        matches!(fold(text, is_error, reader), Fold::Folded { .. })
    }

    #[test]
    fn short_output_never_folds() {
        for n in 0..=FOLD_LINES {
            for reader in [None, Some(false), Some(true)] {
                // Nothing is hidden, so a control would promise something it
                // cannot deliver.
                assert_eq!(fold(&lines(n), false, reader), Fold::Fits, "{n} lines");
                assert_eq!(fold(&lines(n), true, reader), Fold::Fits, "{n} lines");
            }
        }
    }

    #[test]
    fn long_output_folds_and_says_how_much_is_left() {
        let Fold::Folded { shown, more } = fold(&lines(20), false, None) else {
            panic!("20 lines fold");
        };
        assert_eq!(lines(20)[..shown].lines().count(), FOLD_LINES);
        assert_eq!(more, "Show 6 more lines");
        assert!(is_folded(&lines(FOLD_LINES + 1), false, None));
    }

    #[test]
    fn one_enormous_line_folds_and_can_be_opened() {
        let text = "é".repeat(100_000);
        let Fold::Folded { shown, more } = fold(&text, false, None) else {
            panic!("a line of 100,000 characters folds");
        };
        assert_eq!(shown, 2_000);
        assert_eq!(more, "Show 99000 more characters");
        assert_eq!(fold(&text, false, Some(true)), Fold::Open);
    }

    #[test]
    fn a_failed_call_opens_by_default_within_the_size_limit() {
        // The usual reason to read a tool result at all is that it went wrong.
        assert_eq!(fold(&lines(500), true, None), Fold::Open);
        let enormous = "x".repeat(OPEN_FAILURE_BYTES + 1);
        assert!(is_folded(&enormous, true, None));
        assert_eq!(fold(&enormous, true, Some(true)), Fold::Open);
    }

    #[test]
    fn the_reader_can_reverse_either_default() {
        assert!(is_folded(&lines(5_000), true, Some(false)));
        assert_eq!(fold(&lines(5_000), false, Some(true)), Fold::Open);
    }

    #[test]
    fn a_picture_keeps_its_shape_and_is_never_enlarged() {
        assert_eq!(fit(2400, 1200, THUMBNAIL), (240.0, 120.0));
        assert_eq!(fit(1200, 2400, THUMBNAIL), (60.0, 120.0));
        assert_eq!(fit(20, 10, THUMBNAIL), (20.0, 10.0));
    }
}
