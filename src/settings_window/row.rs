//! The one settings row (DEV-1511, frame S1).
//!
//! Every row in an Allele-scope pane reads the same way, left to right:
//!
//! ```text
//! | Label                       | control | source chip      | Reset |
//! | help text under the label   |         | "Default" / …    |       |
//! ```
//!
//! What the setting does, the control, whether the value is still the
//! default, and a way back to it. The help text sits directly under its own
//! label rather than in a paragraph between cards.
//!
//! Search (DEV-1513) shows these same rows as its results: a pane describes
//! each row once as a [`SettingSpec`] and builds it with [`SettingRow::of`],
//! and a result adds a breadcrumb and marks the words that matched. A row
//! opened from a result is highlighted and scrolled to through [`PaneFocus`].
//!
//! [`Source`] only knows *default* and *changed* today. Scopes (DEV-1512) add
//! the places a value can come from — "From PropertyNow", "Overrides Allele:
//! 24 hours", "From allele.json" — as further variants; the row renders
//! whatever chip text and [`ChipTone`] a source gives it, so it needs no
//! change when they arrive.

use std::cell::RefCell;

use gpui::prelude::FluentBuilder;
use gpui::*;

use super::search::{highlight_ranges, SettingSpec};
use crate::theme::{theme, with_alpha, FONT_MONO, TEXT_SM, TEXT_XS};

/// Width of the source-chip column, so chips line up down a pane.
const CHIP_COLUMN: f32 = 176.0;
/// Width of the Reset column, kept even when a row has nothing to reset.
const RESET_COLUMN: f32 = 44.0;

/// Where a row's value comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// Allele's default, untouched.
    Default,
    /// Set to something other than Allele's default. Carries the default,
    /// worded as the chip shows it ("Off", "13 pt", "24 hours").
    Changed { default: SharedString },
}

/// How a source chip is drawn. A tone, not a source, so new sources can share
/// the existing looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChipTone {
    /// Faint text, no fill: nothing to notice.
    Plain,
    /// Accent fill: this value was chosen here.
    Accent,
    /// Teal fill: the value comes from a versioned file in the repo.
    Teal,
    /// Danger fill: the value's source is broken.
    Danger,
}

impl Source {
    /// `Default` when `value == default`, otherwise `Changed`, with the
    /// default worded by `describe`.
    pub(crate) fn of<T: PartialEq + ?Sized>(
        value: &T,
        default: &T,
        describe: impl FnOnce(&T) -> String,
    ) -> Self {
        if value == default {
            Source::Default
        } else {
            Source::Changed {
                default: describe(default).into(),
            }
        }
    }

    /// For an on/off setting.
    pub(crate) fn of_bool(value: bool, default: bool) -> Self {
        Self::of(&value, &default, |d| on_off(*d).to_string())
    }

    /// The words on the chip.
    pub(crate) fn chip_text(&self) -> SharedString {
        match self {
            Source::Default => "Default".into(),
            Source::Changed { default } => format!("Changed \u{b7} default {default}").into(),
        }
    }

    pub(crate) fn tone(&self) -> ChipTone {
        match self {
            Source::Default => ChipTone::Plain,
            Source::Changed { .. } => ChipTone::Accent,
        }
    }

    /// Whether Reset has somewhere to go.
    pub(crate) fn is_changed(&self) -> bool {
        matches!(self, Source::Changed { .. })
    }
}

/// "On" / "Off", as chips and readouts word a switch.
pub(crate) fn on_off(value: bool) -> &'static str {
    if value {
        "On"
    } else {
        "Off"
    }
}

type ResetHandler = Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>;

/// One settings row. Build it, then use it as an element.
pub(crate) struct SettingRow {
    id: ElementId,
    label: SharedString,
    help: Option<SharedString>,
    key: Option<&'static str>,
    new_here: bool,
    control: Option<AnyElement>,
    body: Option<AnyElement>,
    chip: Option<(SharedString, ChipTone)>,
    changed: bool,
    on_reset: Option<ResetHandler>,
    breadcrumb: Option<AnyElement>,
    query: Option<String>,
    selected: bool,
}

impl SettingRow {
    pub(crate) fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            help: None,
            key: None,
            new_here: false,
            control: None,
            body: None,
            chip: None,
            changed: false,
            on_reset: None,
            breadcrumb: None,
            query: None,
            selected: false,
        }
    }

    /// The row `spec` describes: its id, label, help and key. Panes on rows
    /// build every row this way, so search and the pane say the same thing.
    pub(crate) fn of(spec: &'static SettingSpec) -> Self {
        let row = Self::new(spec.id, spec.label).help(spec.help);
        match spec.key {
            Some(key) => row.key(key),
            None => row,
        }
    }

    /// Where the row lives ("Sessions › Archives"), above the label. Search
    /// results carry one, since they are shown away from their pane.
    pub(crate) fn breadcrumb(mut self, breadcrumb: impl IntoElement) -> Self {
        self.breadcrumb = Some(breadcrumb.into_any_element());
        self
    }

    /// Mark the words of `query` (normalised) in the label and help.
    pub(crate) fn matching(mut self, query: &str) -> Self {
        self.query = Some(query.to_string());
        self
    }

    /// Draw the row as the keyboard's current result.
    pub(crate) fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// One or two sentences under the label: what it does, not how.
    pub(crate) fn help(mut self, help: impl Into<SharedString>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// The `settings.json` key, shown small under the help so a row can be
    /// matched to the file.
    pub(crate) fn key(mut self, key: &'static str) -> Self {
        self.key = Some(key);
        self
    }

    /// Tag a setting that had no UI before this pane gave it a row.
    pub(crate) fn new_here(mut self) -> Self {
        self.new_here = true;
        self
    }

    /// The control, in the column after the label.
    pub(crate) fn control(mut self, control: impl IntoElement) -> Self {
        self.control = Some(control.into_any_element());
        self
    }

    /// Full-width content under the label and help (a list of paths, a
    /// preview), for controls too wide for the control column.
    pub(crate) fn body(mut self, body: impl IntoElement) -> Self {
        self.body = Some(body.into_any_element());
        self
    }

    /// Where the value comes from. Rows without one (an action, a read-only
    /// fact) leave the chip column empty.
    pub(crate) fn source(mut self, source: Source) -> Self {
        self.changed = source.is_changed();
        self.chip = Some((source.chip_text(), source.tone()));
        self
    }

    /// A chip that is not a value's source, such as a project's summary
    /// ("3 of its own"). Reset stays hidden.
    pub(crate) fn chip(mut self, text: impl Into<SharedString>, tone: ChipTone) -> Self {
        self.chip = Some((text.into(), tone));
        self
    }

    /// What Reset does. Shown only while the source says the value changed.
    pub(crate) fn on_reset(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_reset = Some(Box::new(handler));
        self
    }

    fn build(self) -> Stateful<Div> {
        let query = self.query.as_deref();
        let mut title = div().flex().flex_row().items_center().gap(px(6.0)).child(
            div()
                .text_size(px(TEXT_SM))
                .text_color(theme().text_primary)
                .child(marked(self.label, query)),
        );
        if self.new_here {
            title = title.child(tag("new here"));
        }

        let mut text = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .gap(px(2.0))
            .children(self.breadcrumb)
            .child(title);
        if let Some(help) = self.help {
            text = text.child(
                div()
                    .text_size(px(TEXT_XS))
                    .text_color(theme().text_muted)
                    .child(marked(help, query)),
            );
        }
        if let Some(key) = self.key {
            text = text.child(
                div()
                    .text_size(px(10.0))
                    .font_family(FONT_MONO)
                    .text_color(theme().text_ghost)
                    .child(marked(key.into(), query)),
            );
        }

        let changed = self.changed;
        let chip_column = div()
            .w(px(CHIP_COLUMN))
            .flex_shrink_0()
            .flex()
            .justify_center()
            .children(self.chip.map(|(text, tone)| chip(text, tone)));
        let reset_id = SharedString::from(format!("{}-reset", element_id_text(&self.id)));
        let reset = div()
            .w(px(RESET_COLUMN))
            .flex_shrink_0()
            .flex()
            .justify_end();
        let reset = match (changed, self.on_reset) {
            (true, Some(handler)) => reset.child(
                div()
                    .id(reset_id)
                    .cursor_pointer()
                    .text_size(px(TEXT_XS))
                    .text_color(theme().text_muted)
                    .hover(|s| s.text_color(theme().text_primary))
                    .child("Reset")
                    .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        cx.stop_propagation();
                        handler(event, window, cx);
                    }),
            ),
            _ => reset,
        };

        let top = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .child(text)
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .children(self.control),
            )
            .child(chip_column)
            .child(reset);

        let focused = PANE_FOCUS.with(|focus| {
            let focus = focus.borrow();
            focus
                .as_ref()
                .filter(|f| {
                    f.row.as_ref().map(|r| r.as_ref()) == Some(element_id_text(&self.id).as_str())
                })
                .map(|f| f.anchor.clone())
        });
        // Opened from search: stronger than the keyboard cursor's tint, and
        // no border, so nothing shifts when the highlight fades.
        let tint = if focused.is_some() {
            Some(0.18)
        } else if self.selected {
            Some(0.10)
        } else {
            None
        };

        div()
            .id(self.id)
            .flex()
            .flex_col()
            .w_full()
            .min_w(px(0.0))
            .gap(px(8.0))
            .px(px(14.0))
            .py(px(10.0))
            .when_some(tint, |d, alpha| d.bg(with_alpha(theme().accent, alpha)))
            .anchor_scroll(focused)
            .child(top)
            .children(self.body)
    }
}

/// `text` with the words of `query` marked, or plain when there is no query.
fn marked(text: SharedString, query: Option<&str>) -> AnyElement {
    let ranges = query
        .map(|q| highlight_ranges(&text, q))
        .unwrap_or_default();
    if ranges.is_empty() {
        return text.into_any_element();
    }
    let style = HighlightStyle {
        background_color: Some(with_alpha(theme().warning, 0.4)),
        color: Some(theme().text_primary),
        ..Default::default()
    };
    StyledText::new(text)
        .with_highlights(ranges.into_iter().map(|r| (r, style)))
        .into_any_element()
}

/// A row a pane should highlight and scroll to, set while that pane renders.
///
/// Opening a search result shows the row's pane with the row highlighted
/// (DEV-1513). Every pane builds its rows with [`SettingRow`] and its frame
/// with [`pane`], so the highlight is applied here, once, rather than threaded
/// through each pane's `render`: a pane that moves onto rows gets it free.
#[derive(Clone)]
pub(crate) struct PaneFocus {
    /// The scroll state of the pane the row is in.
    pub scroll: ScrollHandle,
    /// Where the highlighted row was last laid out, to scroll it into view.
    pub anchor: ScrollAnchor,
    /// The highlighted row's element id, while the highlight lasts.
    pub row: Option<SharedString>,
}

impl PaneFocus {
    pub(crate) fn new(row: &'static str) -> Self {
        let scroll = ScrollHandle::new();
        Self {
            anchor: ScrollAnchor::for_handle(scroll.clone()),
            scroll,
            row: Some(row.into()),
        }
    }
}

thread_local! {
    static PANE_FOCUS: RefCell<Option<PaneFocus>> = const { RefCell::new(None) };
}

/// Run `render` with `focus` applied to the pane and rows it builds.
pub(crate) fn with_focus<R>(focus: Option<&PaneFocus>, render: impl FnOnce() -> R) -> R {
    struct Reset(Option<PaneFocus>);
    impl Drop for Reset {
        fn drop(&mut self) {
            let previous = self.0.take();
            PANE_FOCUS.with(|f| *f.borrow_mut() = previous);
        }
    }
    let previous = PANE_FOCUS.with(|f| std::mem::replace(&mut *f.borrow_mut(), focus.cloned()));
    let _reset = Reset(previous);
    render()
}

impl IntoElement for SettingRow {
    type Element = Stateful<Div>;

    fn into_element(self) -> Self::Element {
        self.build()
    }
}

fn element_id_text(id: &ElementId) -> String {
    match id {
        ElementId::Name(name) => name.to_string(),
        other => format!("{other:?}"),
    }
}

/// A chip in `tone`: plain text, or a tinted pill.
pub(crate) fn chip(text: impl Into<SharedString>, tone: ChipTone) -> Div {
    let text = text.into();
    let color = match tone {
        ChipTone::Plain => {
            return div()
                .text_size(px(TEXT_XS))
                .text_color(theme().text_faint)
                .child(text)
        }
        ChipTone::Accent => theme().accent,
        ChipTone::Teal => theme().teal,
        ChipTone::Danger => theme().danger,
    };
    div()
        .px(px(8.0))
        .py(px(2.0))
        .rounded_full()
        .bg(with_alpha(color, 0.18))
        .text_size(px(TEXT_XS))
        .text_color(color)
        .child(text)
}

/// Small green tag beside a label or nav item ("new here", "new").
pub(crate) fn tag(text: &'static str) -> Div {
    div()
        .px(px(5.0))
        .rounded_full()
        .bg(with_alpha(theme().success, 0.16))
        .text_size(px(9.0))
        .text_color(theme().success)
        .child(text)
}

/// A group of rows under an uppercase heading, in one card with a divider
/// between rows.
pub(crate) fn group(heading: &'static str, rows: Vec<AnyElement>) -> Div {
    group_with(heading.to_uppercase(), None, rows)
}

/// [`group`] with any heading text, and something on the heading's right
/// (the file a scope's results are saved in, or "peers.json").
pub(crate) fn group_with(
    heading: impl Into<SharedString>,
    extra: Option<AnyElement>,
    rows: Vec<AnyElement>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme().text_faint)
                        .child(heading.into()),
                )
                .children(extra),
        )
        .child(rows_card(rows))
}

/// Rows in one card with a divider between them.
pub(crate) fn rows_card(rows: Vec<AnyElement>) -> Div {
    let mut card = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w(px(0.0))
        .rounded(px(crate::theme::RADIUS_LG))
        .bg(with_alpha(theme().bg_raised, 0.4))
        .border_1()
        .border_color(with_alpha(theme().border_subtle, 0.6));
    for (i, row) in rows.into_iter().enumerate() {
        card = card.child(
            div()
                .when(i > 0, |d| {
                    d.border_t_1()
                        .border_color(with_alpha(theme().border_subtle, 0.6))
                })
                .child(row),
        );
    }
    card
}

/// A clickable on/off switch for a row's control column.
pub(crate) fn switch(
    id: impl Into<SharedString>,
    enabled: bool,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.to_string();
    div()
        .id(id.clone())
        .debug_selector(|| selector)
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx);
        })
        .child(super::widgets::toggle_switch(format!("{id}-knob"), enabled))
}

/// `−  readout  +`, each button live only when it can move the value.
pub(crate) fn stepper(
    id: &'static str,
    readout: impl Into<SharedString>,
    can_decrease: bool,
    can_increase: bool,
    on_decrease: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    on_increase: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let button = |suffix: &str, label: &'static str, enabled: bool| {
        let base = div()
            .id(SharedString::from(format!("{id}-{suffix}")))
            .debug_selector(|| format!("{id}-{suffix}"))
            .w(px(24.0))
            .h(px(22.0))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.0))
            .text_color(if enabled {
                theme().text_primary
            } else {
                theme().text_dim
            })
            .child(label);
        if enabled {
            base.cursor_pointer().hover(|s| s.bg(theme().bg_raised))
        } else {
            base
        }
    };
    let minus = button("minus", "\u{2212}", can_decrease);
    let minus = if can_decrease {
        minus.on_mouse_down(MouseButton::Left, move |e, w, cx| {
            cx.stop_propagation();
            on_decrease(e, w, cx);
        })
    } else {
        minus
    };
    let plus = button("plus", "+", can_increase);
    let plus = if can_increase {
        plus.on_mouse_down(MouseButton::Left, move |e, w, cx| {
            cx.stop_propagation();
            on_increase(e, w, cx);
        })
    } else {
        plus
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(theme().border_default)
        .bg(theme().bg_sunken)
        .overflow_hidden()
        .child(minus)
        .child(
            div()
                .min_w(px(72.0))
                .h(px(22.0))
                .px(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .border_l_1()
                .border_r_1()
                .border_color(theme().border_default)
                .text_size(px(TEXT_SM))
                .text_color(theme().text_primary)
                .child(readout.into()),
        )
        .child(plus)
}

/// A small bordered button for a row's control column.
pub(crate) fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .cursor_pointer()
        .px(px(10.0))
        .py(px(3.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(theme().border_default)
        .bg(theme().bg_sunken)
        .text_size(px(TEXT_XS))
        .text_color(theme().text_primary)
        .hover(|s| s.bg(theme().bg_raised))
        .child(label.into())
        .on_mouse_down(MouseButton::Left, move |e, w, cx| {
            cx.stop_propagation();
            on_click(e, w, cx);
        })
}

/// A text field sized for a row's control column. A bare `input_frame` is
/// `flex_1` with a zero basis, so it collapses without a sized parent.
pub(crate) fn text_field(input: Entity<crate::text_input::TextInput>) -> Div {
    div()
        .w(px(180.0))
        .flex()
        .child(super::widgets::input_frame(input))
}

/// `pane` with one group per heading of `specs`, each row built by `build`
/// (the pane's `setting`). A row `build` declines is left out, and so is a
/// group left with none.
pub(crate) fn spec_groups(
    pane: Stateful<Div>,
    specs: &'static [SettingSpec],
    mut build: impl FnMut(&'static SettingSpec) -> Option<SettingRow>,
) -> Stateful<Div> {
    super::search::grouped(specs)
        .into_iter()
        .fold(pane, |pane, (heading, specs)| {
            let rows: Vec<AnyElement> = specs
                .into_iter()
                .filter_map(&mut build)
                .map(IntoElement::into_any_element)
                .collect();
            if rows.is_empty() {
                pane
            } else {
                pane.child(group(heading, rows))
            }
        })
}

/// The next value on `ladder` above (`up`) or below the current one. A value
/// that is not on the ladder (a hand edit) moves to its nearest neighbour in
/// that direction; past either end it stays put.
pub(crate) fn step_ladder(ladder: &[u64], current: u64, up: bool) -> u64 {
    if up {
        ladder
            .iter()
            .copied()
            .find(|v| *v > current)
            .unwrap_or(current)
    } else {
        ladder
            .iter()
            .rev()
            .copied()
            .find(|v| *v < current)
            .unwrap_or(current)
    }
}

/// The scroll contract every pane shares (DEV-399), with the title and a
/// one-line description of what the pane is for.
pub(crate) fn pane(
    id: &'static str,
    title: &'static str,
    description: impl Into<SharedString>,
    file: Option<AnyElement>,
) -> Stateful<Div> {
    let scroll = PANE_FOCUS.with(|f| f.borrow().as_ref().map(|f| f.scroll.clone()));
    div()
        .id(id)
        .when_some(scroll, |d, scroll| d.track_scroll(&scroll))
        // Fill and scroll inside the window. Without `min_h`, `min-height:
        // auto` stops this flex item shrinking below its content, leaving the
        // lower rows clipped and unreachable (DEV-399).
        .h_full()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.0))
        .overflow_x_hidden()
        .overflow_y_scroll()
        .p(px(20.0))
        .gap(px(14.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(super::widgets::section_title(title))
                        .children(file),
                )
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(theme().text_secondary)
                        .child(description.into()),
                ),
        )
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in `gpui::test`, which shadows `#[test]`.
    use super::{step_ladder, ChipTone, Source};

    #[test]
    fn a_value_equal_to_its_default_is_default() {
        assert_eq!(Source::of_bool(true, true), Source::Default);
        assert_eq!(Source::of(&24u64, &24, |d| format!("{d}")), Source::Default);
    }

    #[test]
    fn a_changed_value_names_the_default_it_replaced() {
        let source = Source::of_bool(false, true);
        assert!(source.is_changed());
        assert_eq!(source.chip_text().as_ref(), "Changed \u{b7} default On");
        assert_eq!(source.tone(), ChipTone::Accent);
    }

    #[test]
    fn the_default_chip_is_plain() {
        assert_eq!(Source::Default.chip_text().as_ref(), "Default");
        assert_eq!(Source::Default.tone(), ChipTone::Plain);
        assert!(!Source::Default.is_changed());
    }

    #[test]
    fn the_ladder_steps_to_its_neighbours() {
        let ladder = [0, 1, 2, 4, 8];
        assert_eq!(step_ladder(&ladder, 2, true), 4);
        assert_eq!(step_ladder(&ladder, 2, false), 1);
    }

    #[test]
    fn the_ladder_stops_at_its_ends() {
        let ladder = [0, 1, 2];
        assert_eq!(step_ladder(&ladder, 0, false), 0);
        assert_eq!(step_ladder(&ladder, 2, true), 2);
    }

    #[test]
    fn a_hand_edited_value_steps_to_its_nearest_rung() {
        let ladder = [0, 4, 8, 12];
        assert_eq!(step_ladder(&ladder, 6, true), 8);
        assert_eq!(step_ladder(&ladder, 6, false), 4);
        // Above the top, down lands on the top rung, up stays put.
        assert_eq!(step_ladder(&ladder, 40, false), 12);
        assert_eq!(step_ladder(&ladder, 40, true), 40);
    }
}
