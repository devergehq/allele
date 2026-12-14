//! Settings → Browser: linking each session to a Chrome tab (DEV-1511 moves
//! it onto a row).

use gpui::*;

use super::row::{pane, spec_groups, switch, SettingRow, Source};
use super::search::SettingSpec;
use super::{push, SettingsWindowState};
use crate::SettingsAction;

const CHROME: SettingSpec = SettingSpec {
    id: "browser-integration",
    group: "Chrome",
    label: "Link sessions to Chrome tabs",
    help: "Switching sessions brings its tab forward, and a new session opens a tab at the \
           project's allele.json preview URL. Uses AppleScript against your Chrome; the first \
           use asks for Automation permission. Off, preview URLs open in your default browser.",
    key: Some("browser_integration_enabled"),
    keywords: &[
        "browser",
        "chrome",
        "tab",
        "preview",
        "applescript",
        "automation",
    ],
};

/// Every Browser row, in pane order (DEV-1513).
pub(super) const SETTINGS: &[SettingSpec] = &[CHROME];

/// Owns the mirrored browser-integration toggle.
pub(super) struct BrowserSection {
    enabled: bool,
}

impl BrowserSection {
    pub(super) fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    fn set(
        &mut self,
        enabled: bool,
        app: &WeakEntity<crate::AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        self.enabled = enabled;
        push(SettingsAction::UpdateBrowserIntegration(enabled), app, cx);
        cx.notify();
    }

    /// The row `id` names, built as the pane shows it.
    pub(super) fn setting(
        &self,
        id: &str,
        cx: &mut Context<SettingsWindowState>,
    ) -> Option<SettingRow> {
        if id != CHROME.id {
            return None;
        }
        let enabled = self.enabled;
        Some(
            SettingRow::of(&CHROME)
                .control(switch(
                    "browser-toggle",
                    enabled,
                    cx.listener(move |this, _, _, cx| {
                        let app = this.app.clone();
                        this.browser.set(!enabled, &app, cx);
                    }),
                ))
                .source(Source::of_bool(enabled, false))
                .on_reset(cx.listener(|this, _, _, cx| {
                    let app = this.app.clone();
                    this.browser.set(false, &app, cx);
                })),
        )
    }

    pub(super) fn render(&self, cx: &mut Context<SettingsWindowState>) -> impl IntoElement {
        let pane = pane(
            "browser-pane",
            "Browser",
            "Keep each session beside its own browser tab.",
            super::settings_file_link(cx),
        );
        spec_groups(pane, SETTINGS, |spec| self.setting(spec.id, cx))
    }
}
