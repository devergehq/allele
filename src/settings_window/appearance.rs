//! Settings → Appearance (frame S3): the terminal font size with a live
//! preview, the two sidebar choices that otherwise live only in sidebar
//! menus (DEV-1511), and the theme.

use gpui::*;

use super::row::{group, stepper, switch, SettingRow, Source};
use super::search::{grouped, SettingSpec};
use super::{push, SettingsWindowState};
use crate::settings::Settings;
use crate::terminal::{clamp_font_size, DEFAULT_FONT_SIZE, MAX_FONT_SIZE, MIN_FONT_SIZE};
use crate::theme::{theme, FONT_MONO, TEXT_SM};
use crate::{AppState, SettingsAction};

const FONT_SIZE: SettingSpec = SettingSpec {
    id: "font-size",
    group: "Terminal",
    label: "Font size",
    help: "Every terminal, sessions and drawer tabs, changes live. \u{2318}= / \u{2318}- / \
           \u{2318}0 change the same value from inside a terminal.",
    key: Some("font_size"),
    keywords: &[
        "text size",
        "font size",
        "preview",
        "zoom",
        "bigger",
        "smaller",
    ],
};
const MACHINES_ON_TOP: SettingSpec = SettingSpec {
    id: "machines-on-top",
    group: "Sidebar",
    label: "Show machines above projects",
    help: "Paired Macs and their sessions are listed first.",
    key: Some("sidebar_machines_on_top"),
    keywords: &["machines on top", "order"],
};
const ACTIVE_ONLY: SettingSpec = SettingSpec {
    id: "active-only",
    group: "Sidebar",
    label: "Show only active sessions",
    help: "Hides sessions that are resting or archived. The sidebar's filter button \
           flips the same value.",
    key: Some("sidebar_active_only"),
    keywords: &["filter", "hide"],
};
const THEME: SettingSpec = SettingSpec {
    id: "theme",
    group: "Theme",
    label: "Theme",
    help: "Catppuccin Mocha. Light and follow-system are not built yet.",
    key: None,
    keywords: &["colour", "color", "dark", "light", "appearance"],
};

/// Every Appearance row, in pane order (DEV-1513).
pub(super) const SETTINGS: &[SettingSpec] = &[FONT_SIZE, MACHINES_ON_TOP, ACTIVE_ONLY, THEME];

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

    /// The row `id` names, built as the pane shows it.
    pub(super) fn setting(
        &self,
        id: &str,
        cx: &mut Context<SettingsWindowState>,
    ) -> Option<SettingRow> {
        let [font, machines_on_top, active_only] = self.sources();
        let size = self.font_size;
        let row = match id {
            id if id == FONT_SIZE.id => SettingRow::of(&FONT_SIZE)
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
                })),
            id if id == MACHINES_ON_TOP.id => sidebar_row(
                &MACHINES_ON_TOP,
                self.sidebar_machines_on_top,
                machines_on_top,
                |s| &mut s.sidebar_machines_on_top,
                self.defaults.sidebar_machines_on_top,
                SettingsAction::SetSidebarMachinesOnTop,
                cx,
            ),
            id if id == ACTIVE_ONLY.id => sidebar_row(
                &ACTIVE_ONLY,
                self.sidebar_active_only,
                active_only,
                |s| &mut s.sidebar_active_only,
                self.defaults.sidebar_active_only,
                SettingsAction::SetSidebarActiveOnly,
                cx,
            ),
            id if id == THEME.id => SettingRow::of(&THEME).control(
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
            ),
            _ => return None,
        };
        Some(row)
    }

    pub(super) fn render(&self, cx: &mut Context<SettingsWindowState>) -> impl IntoElement {
        let pane = super::row::pane(
            "appearance-pane",
            "Appearance",
            "Text size and what the sidebar shows. Allele has one theme today.",
            super::settings_file_link(cx),
        );
        grouped(SETTINGS)
            .into_iter()
            .fold(pane, |pane, (heading, specs)| {
                let rows = specs
                    .iter()
                    .filter_map(|spec| self.setting(spec.id, cx))
                    .map(IntoElement::into_any_element)
                    .collect();
                pane.child(group(heading, rows))
            })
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

fn sidebar_row(
    spec: &'static SettingSpec,
    value: bool,
    source: Source,
    field: fn(&mut AppearanceSection) -> &mut bool,
    default: bool,
    action: fn(bool) -> SettingsAction,
    cx: &mut Context<SettingsWindowState>,
) -> SettingRow {
    let set =
        move |this: &mut SettingsWindowState, next: bool, cx: &mut Context<SettingsWindowState>| {
            *field(&mut this.appearance) = next;
            push(action(next), &this.app, cx);
        };
    SettingRow::of(spec)
        .new_here()
        .control(switch(
            spec.id,
            value,
            cx.listener(move |this, _, _, cx| {
                let next = !*field(&mut this.appearance);
                set(this, next, cx);
            }),
        ))
        .source(source)
        .on_reset(cx.listener(move |this, _, _, cx| set(this, default, cx)))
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
