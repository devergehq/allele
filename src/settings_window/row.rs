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
//! [`Source`] only knows *default* and *changed* today. Scopes (DEV-1512) add
//! the places a value can come from — "From PropertyNow", "Overrides Allele:
//! 24 hours", "From allele.json" — as further variants; the row renders
//! whatever chip text and [`ChipTone`] a source gives it, so it needs no
//! change when they arrive.

use gpui::prelude::FluentBuilder;
use gpui::*;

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
    source: Option<Source>,
    on_reset: Option<ResetHandler>,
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
            source: None,
            on_reset: None,
        }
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
        self.source = Some(source);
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
        let mut title = div().flex().flex_row().items_center().gap(px(6.0)).child(
            div()
                .text_size(px(TEXT_SM))
                .text_color(theme().text_primary)
                .child(self.label),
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
            .child(title);
        if let Some(help) = self.help {
            text = text.child(
                div()
                    .text_size(px(TEXT_XS))
                    .text_color(theme().text_muted)
                    .child(help),
            );
        }
        if let Some(key) = self.key {
            text = text.child(
                div()
                    .text_size(px(10.0))
                    .font_family(FONT_MONO)
                    .text_color(theme().text_ghost)
                    .child(key),
            );
        }

        let changed = self.source.as_ref().is_some_and(Source::is_changed);
        let chip = div()
            .w(px(CHIP_COLUMN))
            .flex_shrink_0()
            .flex()
            .justify_center()
            .children(self.source.as_ref().map(source_chip));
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
            .child(chip)
            .child(reset);

        div()
            .id(self.id)
            .flex()
            .flex_col()
            .w_full()
            .min_w(px(0.0))
            .gap(px(8.0))
            .px(px(14.0))
            .py(px(10.0))
            .child(top)
            .children(self.body)
    }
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

/// The chip in the source column.
fn source_chip(source: &Source) -> Div {
    let text = source.chip_text();
    match source.tone() {
        ChipTone::Plain => div()
            .text_size(px(TEXT_XS))
            .text_color(theme().text_faint)
            .child(text),
        ChipTone::Accent => div()
            .px(px(8.0))
            .py(px(2.0))
            .rounded_full()
            .bg(with_alpha(theme().accent, 0.18))
            .text_size(px(TEXT_XS))
            .text_color(theme().accent)
            .child(text),
    }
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
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme().text_faint)
                .child(heading.to_uppercase()),
        )
        .child(card)
}

/// A clickable on/off switch for a row's control column.
pub(crate) fn switch(
    id: impl Into<SharedString>,
    enabled: bool,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    div()
        .id(id.clone())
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
    description: &'static str,
    file: Option<AnyElement>,
) -> Stateful<Div> {
    div()
        .id(id)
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
                        .child(description),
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
