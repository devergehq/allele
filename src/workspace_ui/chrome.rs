//! The look the workspace dialogs share (W3, W6, W7, W8): a dimmed
//! backdrop, a raised card, a title, buttons and a workspace's letter on its
//! colour.

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use crate::icon::{icon, name as icons};
use crate::theme::theme;

/// The full-window layer a dialog sits on. A click on it, outside the card,
/// is left to the caller (usually: dismiss).
pub(crate) fn backdrop(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .bg(theme().backdrop)
        .flex()
        .items_center()
        .justify_center()
        .font_family(crate::theme::FONT_UI)
}

/// The card itself, `width` wide. Clicks inside it stay inside it.
pub(crate) fn card(id: &'static str, width: f32) -> Stateful<Div> {
    let t = theme();
    div()
        .id(id)
        .w(px(width))
        .max_w(relative(0.92))
        .flex()
        .flex_col()
        .bg(t.bg_surface)
        .border_1()
        .border_color(t.border_default)
        .rounded(px(10.0))
        .shadow_lg()
        .overflow_hidden()
        .text_color(t.text_primary)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// A card's heading.
pub(crate) fn title(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(15.0))
        .font_weight(FontWeight::BOLD)
        .text_color(theme().text_primary)
        .child(text.into())
}

/// The footer band: a muted strip along the card's bottom edge.
pub(crate) fn footer() -> Div {
    let t = theme();
    div()
        .w_full()
        .px(px(18.0))
        .py(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .bg(t.bg_sunken)
        .border_t_1()
        .border_color(t.border_subtle)
}

/// A footer button: `primary` fills it with the accent.
pub(crate) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
) -> Stateful<Div> {
    let t = theme();
    div()
        .id(id)
        .px(px(12.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .text_size(px(12.0))
        .cursor_pointer()
        .when(primary, |d| {
            d.bg(t.accent)
                .text_color(t.text_on_accent)
                .font_weight(FontWeight::MEDIUM)
                .hover(|s| s.opacity(0.9))
        })
        .when(!primary, |d| {
            d.bg(t.bg_raised)
                .text_color(t.text_primary)
                .hover(|s| s.bg(t.bg_hover))
        })
        .child(label.into())
}

/// A button that cannot be pressed yet.
pub(crate) fn button_disabled(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    let t = theme();
    div()
        .id(id)
        .px(px(12.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .text_size(px(12.0))
        .bg(t.bg_raised)
        .text_color(t.text_faint)
        .child(label.into())
}

/// A text link in the accent colour ("+ Choose folders…").
pub(crate) fn link(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    let t = theme();
    div()
        .id(id)
        .text_size(px(11.0))
        .text_color(t.accent)
        .cursor_pointer()
        .hover(|s| s.opacity(0.8))
        .child(label.into())
}

/// A search or name field around `input`, with an optional leading icon.
pub(crate) fn field(input: AnyView, search: bool, focused: bool) -> Div {
    let t = theme();
    div()
        .w_full()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .bg(t.bg_base)
        .border_1()
        .border_color(if focused { t.accent } else { t.border_default })
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .text_size(px(13.0))
        .when(search, |d| d.child(icon(icons::SEARCH, 13.0, t.text_muted)))
        .child(div().flex_1().min_w_0().child(input))
}

/// A small error line.
pub(crate) fn error(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.0))
        .text_color(theme().danger)
        .child(text.into())
}

/// A workspace's letter on its colour, `size` px square.
pub(crate) fn avatar(name: &str, colour: Option<u32>, size: f32) -> Div {
    let t = theme();
    let letter = name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded(px(size / 4.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(colour.map_or(t.bg_raised, |c| rgb(c).into()))
        .text_size(px(size * 0.45))
        .font_weight(FontWeight::BOLD)
        .text_color(if colour.is_some() {
            t.bg_base
        } else {
            t.text_secondary
        })
        .child(letter)
}

/// A workspace's colour as a dot, `size` px across; grey when it has none.
pub(crate) fn dot(colour: Option<u32>, size: f32) -> Div {
    let t = theme();
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded_full()
        .bg(colour.map_or(t.text_faint, |c| rgb(c).into()))
}

/// `n` and `word`, pluralised with an "s": "1 project", "3 projects".
pub(crate) fn count(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// `path` with the home folder shown as `~`.
pub(crate) fn tilde(path: &std::path::Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(&home).ok().map(|p| p.to_path_buf())) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{count, tilde};

    #[test]
    fn counts_are_pluralised() {
        assert_eq!(count(0, "project"), "0 projects");
        assert_eq!(count(1, "project"), "1 project");
        assert_eq!(count(18, "project"), "18 projects");
    }

    #[test]
    fn a_path_under_home_reads_from_the_tilde() {
        let home = dirs::home_dir().expect("a home folder");
        assert_eq!(tilde(&home.join("Sites/x")), "~/Sites/x");
        assert_eq!(tilde(std::path::Path::new("/opt/x")), "/opt/x");
    }
}
