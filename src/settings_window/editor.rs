//! Settings → Editor: the command behind the file tree's "Open in External
//! Editor" (DEV-1511 moves it onto a row).

use gpui::*;

use super::row::{pane, spec_groups, text_field, SettingRow, Source};
use super::search::SettingSpec;
use super::{push, SettingsWindowState};
use crate::settings::DEFAULT_EXTERNAL_EDITOR;
use crate::text_input::{TextInput, TextInputEvent};
use crate::SettingsAction;

const EDITOR: SettingSpec = SettingSpec {
    id: "external-editor",
    group: "External editor",
    label: "Editor command",
    help: "Runs for \u{201c}Open in External Editor\u{201d} in the file tree. A command on your \
           PATH (subl, code, mate) or an absolute path. Blank uses Sublime Text's subl.",
    key: Some("external_editor_command"),
    keywords: &[
        "editor", "external", "subl", "sublime", "zed", "vscode", "code", "open in",
    ],
};

/// Every Editor row, in pane order (DEV-1513).
pub(super) const SETTINGS: &[SettingSpec] = &[EDITOR];

/// Owns the external-editor input and pushes edits back to settings.
pub(super) struct EditorSection {
    input: Entity<TextInput>,
}

impl EditorSection {
    pub(super) fn new(cx: &mut Context<SettingsWindowState>, initial: String) -> Self {
        let input = cx.new(|cx| TextInput::new(cx, initial, DEFAULT_EXTERNAL_EDITOR));
        cx.subscribe(&input, |this, input, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                let value = input.read(cx).text().to_string();
                push(SettingsAction::UpdateExternalEditor(value), &this.app, cx);
            }
        })
        .detach();
        Self { input }
    }

    /// The row `id` names, built as the pane shows it.
    pub(super) fn setting(
        &self,
        id: &str,
        cx: &mut Context<SettingsWindowState>,
    ) -> Option<SettingRow> {
        if id != EDITOR.id {
            return None;
        }
        let typed = self.input.read(cx).text().trim().to_string();
        let input = self.input.clone();
        Some(
            SettingRow::of(&EDITOR)
                .control(text_field(self.input.clone()))
                .source(blank_is_default(&typed, DEFAULT_EXTERNAL_EDITOR))
                .on_reset(cx.listener(move |this, _, _, cx| {
                    input.update(cx, |i, cx| i.set_text_silent("", cx));
                    push(
                        SettingsAction::UpdateExternalEditor(String::new()),
                        &this.app,
                        cx,
                    );
                    cx.notify();
                })),
        )
    }

    pub(super) fn render(&self, cx: &mut Context<SettingsWindowState>) -> impl IntoElement {
        let pane = pane(
            "editor-pane",
            "Editor",
            "The app the file tree opens a file in.",
            super::settings_file_link(cx),
        );
        spec_groups(pane, SETTINGS, |spec| self.setting(spec.id, cx))
    }
}

/// A text setting where blank means the default: changed once something
/// other than the default is typed.
pub(super) fn blank_is_default(typed: &str, default: &str) -> Source {
    let value = if typed.is_empty() { default } else { typed };
    Source::of(value, default, |d| d.to_string())
}

#[cfg(test)]
mod tests {
    use super::blank_is_default;

    #[test]
    fn blank_or_the_default_is_not_a_change() {
        assert!(!blank_is_default("", "subl").is_changed());
        assert!(!blank_is_default("subl", "subl").is_changed());
        assert!(blank_is_default("code", "subl").is_changed());
    }
}
