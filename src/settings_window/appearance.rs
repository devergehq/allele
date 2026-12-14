//! Settings → Appearance (frame S3): the terminal font size with a live
//! preview, the two sidebar choices that otherwise live only in sidebar
//! menus (DEV-1511), and the theme.

use gpui::*;

use super::row::{group, stepper, switch, SettingRow, Source};
use super::{push, SettingsWindowState};
use crate::settings::Settings;
use crate::terminal::{clamp_font_size, DEFAULT_FONT_SIZE, MAX_FONT_SIZE, MIN_FONT_SIZE};
use crate::theme::{theme, FONT_MONO, TEXT_SM};
use crate::{AppState, SettingsAction};

/// Mirrors the Appearance settings.
pub(super) struct AppearanceSection {
    font_size: f32,
    sidebar_machines_on_top: bool,
    sidebar_active_only: bool,
    defaults: Settings,
}

impl AppearanceSection {
    pub(super) fn new(settings: &Settings) -> Self {
        Self {
            font_size: clamp_font_size(settings.font_size),
            sidebar_machines_on_top: settings.sidebar_machines_on_top,
            sidebar_active_only: settings.sidebar_active_only,
            defaults: Settings::default(),
        }
    }

    pub(super) fn changed_count(&self) -> usize {
        self.sources().iter().filter(|s| s.is_changed()).count()
    }

    /// Font size, machines on top, active only.
    fn sources(&self) -> [Source; 3] {
        [
            font_source(self.font_size),
            Source::of_bool(
                self.sidebar_machines_on_top,
                self.defaults.sidebar_machines_on_top,
            ),
            Source::of_bool(self.sidebar_active_only, self.defaults.sidebar_active_only),
        ]
    }

    fn set_font_size(
        &mut self,
        size: f32,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let size = clamp_font_size(size);
        if (size - self.font_size).abs() < f32::EPSILON {
            return;
        }
        self.font_size = size;
        push(SettingsAction::UpdateFontSize(size), app, cx);
    }

    pub(super) fn render(&self, cx: &mut Context<SettingsWindowState>) -> impl IntoElement {
        let [font, machines_on_top, active_only] = self.sources();
        let size = self.font_size;

        let font_row = SettingRow::new("font-size", "Font size")
            .help(
                "Every terminal, sessions and drawer tabs, changes live. \u{2318}= / \u{2318}- / \
                 \u{2318}0 change the same value from inside a terminal.",
            )
            .key("font_size")
            .control(stepper(
                "font-size",
                format!("{size:.0} pt"),
                size > MIN_FONT_SIZE + f32::EPSILON,
                size < MAX_FONT_SIZE - f32::EPSILON,
                cx.listener(|this, _, _, cx| {
                    let next = this.appearance.font_size - 1.0;
                    this.appearance.set_font_size(next, &this.app, cx);
                }),
                cx.listener(|this, _, _, cx| {
                    let next = this.appearance.font_size + 1.0;
                    this.appearance.set_font_size(next, &this.app, cx);
                }),
            ))
            .body(preview(size))
            .source(font)
            .on_reset(cx.listener(|this, _, _, cx| {
                this.appearance
                    .set_font_size(DEFAULT_FONT_SIZE, &this.app, cx);
            }))
            .into_any_element();

        let sidebar = vec![
            sidebar_row(
                "machines-on-top",
                "Show machines above projects",
                "Paired Macs and their sessions are listed first.",
                "sidebar_machines_on_top",
                self.sidebar_machines_on_top,
                machines_on_top,
                |s| &mut s.sidebar_machines_on_top,
                self.defaults.sidebar_machines_on_top,
                SettingsAction::SetSidebarMachinesOnTop,
                cx,
            ),
            sidebar_row(
                "active-only",
                "Show only active sessions",
                "Hides sessions that are resting or archived. The sidebar's filter button \
                 flips the same value.",
                "sidebar_active_only",
                self.sidebar_active_only,
                active_only,
                |s| &mut s.sidebar_active_only,
                self.defaults.sidebar_active_only,
                SettingsAction::SetSidebarActiveOnly,
                cx,
            ),
        ];

        let theme_row = SettingRow::new("theme", "Theme")
            .help("Catppuccin Mocha. Light and follow-system are not built yet.")
            .control(
                div()
                    .w(px(132.0))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(theme().border_subtle)
                    .bg(theme().bg_sunken)
                    .text_size(px(TEXT_SM))
                    .text_color(theme().text_faint)
                    .child("Dark"),
            )
            .into_any_element();

        super::row::pane(
            "appearance-pane",
            "Appearance",
            "Text size and what the sidebar shows. Allele has one theme today.",
            super::settings_file_link(cx),
        )
        .child(group("Terminal", vec![font_row]))
        .child(group("Sidebar", sidebar))
        .child(group("Theme", vec![theme_row]))
    }
}

/// A font size row's source.
fn font_source(size: f32) -> Source {
    if (size - DEFAULT_FONT_SIZE).abs() < f32::EPSILON {
        Source::Default
    } else {
        Source::Changed {
            default: format!("{DEFAULT_FONT_SIZE:.0} pt").into(),
        }
    }
}

/// A few terminal lines drawn at `size`, so 13 against 14 pt can be judged
/// without opening a session.
fn preview(size: f32) -> Div {
    let line = |text: &'static str, color: Hsla| {
        div()
            .text_size(px(size))
            .line_height(px(size * 1.4))
            .font_family(FONT_MONO)
            .text_color(color)
            .child(text)
    };
    div()
        .flex()
        .flex_col()
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(theme().border_subtle)
        .bg(theme().bg_sunken)
        .overflow_hidden()
        .child(line("\u{276f} claude --continue", theme().text_primary))
        .child(line(
            "\u{25cf} Reading src/settings_window/sessions.rs",
            theme().text_secondary,
        ))
        .child(line("  Edited 2 files \u{b7} 14 lines", theme().success))
}

#[allow(clippy::too_many_arguments)]
fn sidebar_row(
    id: &'static str,
    label: &'static str,
    help: &'static str,
    key: &'static str,
    value: bool,
    source: Source,
    field: fn(&mut AppearanceSection) -> &mut bool,
    default: bool,
    action: fn(bool) -> SettingsAction,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    let set =
        move |this: &mut SettingsWindowState, next: bool, cx: &mut Context<SettingsWindowState>| {
            *field(&mut this.appearance) = next;
            push(action(next), &this.app, cx);
        };
    SettingRow::new(id, label)
        .help(help)
        .key(key)
        .new_here()
        .control(switch(
            id,
            value,
            cx.listener(move |this, _, _, cx| {
                let next = !*field(&mut this.appearance);
                set(this, next, cx);
            }),
        ))
        .source(source)
        .on_reset(cx.listener(move |this, _, _, cx| set(this, default, cx)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in `gpui::test`, which shadows `#[test]`.
    use super::{font_source, Source, DEFAULT_FONT_SIZE};

    #[test]
    fn the_default_font_size_is_default() {
        assert_eq!(font_source(DEFAULT_FONT_SIZE), Source::Default);
    }

    #[test]
    fn a_changed_font_size_names_the_default() {
        let source = font_source(DEFAULT_FONT_SIZE + 1.0);
        assert_eq!(source.chip_text().as_ref(), "Changed \u{b7} default 13 pt");
    }
}
