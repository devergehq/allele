//! Settings → Naming: how a new session's branch is named, and the model
//! each agent uses to name it (DEV-1511 moves them onto rows).

use gpui::*;

use super::row::{button, pane, spec_groups, text_field, SettingRow, Source};
use super::search::SettingSpec;
use super::{push, SettingsWindowState};
use crate::naming::{NamingConfig, NamingMode};
use crate::text_input::{TextInput, TextInputEvent};
use crate::{AppState, SettingsAction};

const MODE: SettingSpec = SettingSpec {
    id: "naming-mode",
    group: "Branch names",
    label: "How branches are named",
    help: "The coding agent names the branch from your first prompt. Without the agent's \
           binary, keywords from the prompt are used instead.",
    key: Some("naming.mode"),
    keywords: &[
        "naming",
        "branch",
        "branch name",
        "auto",
        "interactive",
        "legacy",
        "suggestions",
        "slug",
        "title",
        "auto-name",
    ],
};
const CLAUDE_MODEL: SettingSpec = SettingSpec {
    id: "naming-claude-model",
    group: "Model that names them",
    label: "Claude",
    help: "Used when the session's agent is Claude Code. Blank lets claude pick.",
    key: Some("naming.claude.model"),
    keywords: &["model", "haiku", "llm"],
};
const OPENCODE_MODEL: SettingSpec = SettingSpec {
    id: "naming-opencode-model",
    group: "Model that names them",
    label: "OpenCode",
    help: "Used when the session's agent is OpenCode. Blank lets opencode pick.",
    key: Some("naming.opencode.model"),
    keywords: &["model", "openai", "gpt", "llm"],
};

/// A blank model is stored as none, and the agent's CLI picks its own.
const AGENT_PICKS: &str = "Agent's own model";

/// Every Naming row, in pane order (DEV-1513).
pub(super) const SETTINGS: &[SettingSpec] = &[MODE, CLAUDE_MODEL, OPENCODE_MODEL];

#[derive(Clone, Copy)]
enum Agent {
    Claude,
    OpenCode,
}

impl Agent {
    fn default_model(self) -> String {
        let d = NamingConfig::default();
        match self {
            Agent::Claude => d.claude.model,
            Agent::OpenCode => d.opencode.model,
        }
        .unwrap_or_default()
    }
}

/// Owns the Claude/OpenCode naming-model inputs.
pub(super) struct NamingSection {
    claude_input: Entity<TextInput>,
    opencode_input: Entity<TextInput>,
    /// The config as the scope shown sees it; edits start from this, not
    /// from Allele's (DEV-1512).
    config: NamingConfig,
}

impl NamingSection {
    pub(super) fn new(cx: &mut Context<SettingsWindowState>, config: NamingConfig) -> Self {
        let claude_initial = config.claude.model.clone().unwrap_or_default();
        let opencode_initial = config.opencode.model.clone().unwrap_or_default();
        let claude_input = cx.new(|cx| TextInput::new(cx, claude_initial, AGENT_PICKS));
        let opencode_input = cx.new(|cx| TextInput::new(cx, opencode_initial, AGENT_PICKS));
        for (input, agent) in [
            (&claude_input, Agent::Claude),
            (&opencode_input, Agent::OpenCode),
        ] {
            cx.subscribe(input, move |this, input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                    let value = input.read(cx).text().to_string();
                    set_model(agent, value, this, cx);
                }
            })
            .detach();
        }
        Self {
            claude_input,
            opencode_input,
            config,
        }
    }

    /// The row `id` names, built as the pane shows it.
    pub(super) fn setting(
        &self,
        id: &str,
        _app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) -> Option<SettingRow> {
        let row = match id {
            id if id == MODE.id => {
                let mode = self.config.mode;
                SettingRow::of(&MODE)
                    .help(format!("{}. {}", mode.description(), MODE.help))
                    .control(button(
                        "naming-mode-toggle",
                        mode.label(),
                        cx.listener(move |this, _, _, cx| {
                            set_mode(next_mode(mode), this, cx);
                        }),
                    ))
                    .source(Source::of(&mode, &NamingMode::default(), |d| {
                        d.label().to_string()
                    }))
                    .on_reset(cx.listener(|this, _, _, cx| {
                        set_mode(NamingMode::default(), this, cx);
                    }))
            }
            id if id == CLAUDE_MODEL.id => {
                self.model_row(&CLAUDE_MODEL, Agent::Claude, &self.claude_input, cx)
            }
            id if id == OPENCODE_MODEL.id => {
                self.model_row(&OPENCODE_MODEL, Agent::OpenCode, &self.opencode_input, cx)
            }
            _ => return None,
        };
        Some(row)
    }

    fn model_row(
        &self,
        spec: &'static SettingSpec,
        agent: Agent,
        input: &Entity<TextInput>,
        cx: &mut Context<SettingsWindowState>,
    ) -> SettingRow {
        let typed = input.read(cx).text().trim().to_string();
        let default = agent.default_model();
        let for_reset = input.clone();
        SettingRow::of(spec)
            .control(text_field(input.clone()))
            .source(Source::of(typed.as_str(), default.as_str(), |d| {
                d.to_string()
            }))
            .on_reset(cx.listener(move |this, _, _, cx| {
                let model = agent.default_model();
                for_reset.update(cx, |i, cx| i.set_text_silent(model.clone(), cx));
                set_model(agent, model, this, cx);
                cx.notify();
            }))
    }

    pub(super) fn render(
        &self,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) -> impl IntoElement {
        let pane = pane(
            "naming-pane",
            "Naming",
            "How a new session's branch gets its name.",
            super::settings_file_link(cx),
        );
        spec_groups(pane, SETTINGS, |spec| self.setting(spec.id, app, cx))
    }
}

/// Auto → Interactive → Legacy → Auto, as the mode button steps.
fn next_mode(mode: NamingMode) -> NamingMode {
    match mode {
        NamingMode::Auto => NamingMode::Interactive,
        NamingMode::Interactive => NamingMode::Legacy,
        NamingMode::Legacy => NamingMode::Auto,
    }
}

/// Save the config with `edit` applied, starting from the scope's own.
fn update_config(
    this: &mut SettingsWindowState,
    cx: &mut Context<SettingsWindowState>,
    edit: impl FnOnce(&mut NamingConfig),
) {
    // At Allele scope start from the app's current config: another window
    // may have changed it since this pane was built.
    if this.scope.scope() == crate::workspace::resolve::Scope::Allele {
        if let Some(app) = this.app.upgrade() {
            this.naming.config = app.read(cx).user_settings.naming.clone();
        }
    }
    edit(&mut this.naming.config);
    let config = this.naming.config.clone();
    push(SettingsAction::UpdateNamingConfig(config), &this.app, cx);
    cx.notify();
}

fn set_mode(
    mode: NamingMode,
    this: &mut SettingsWindowState,
    cx: &mut Context<SettingsWindowState>,
) {
    update_config(this, cx, |c| c.mode = mode);
}

/// Blank stores no model, as before: naming then uses the default one.
fn set_model(
    agent: Agent,
    value: String,
    this: &mut SettingsWindowState,
    cx: &mut Context<SettingsWindowState>,
) {
    let model = (!value.trim().is_empty()).then(|| value.trim().to_string());
    update_config(this, cx, |c| match agent {
        Agent::Claude => c.claude.model = model,
        Agent::OpenCode => c.opencode.model = model,
    });
}

#[cfg(test)]
mod tests {
    use super::next_mode;
    use crate::naming::NamingMode;

    #[test]
    fn the_mode_button_steps_through_every_mode() {
        let mut mode = NamingMode::Auto;
        for _ in 0..3 {
            mode = next_mode(mode);
        }
        assert_eq!(mode, NamingMode::Auto);
        assert_eq!(next_mode(NamingMode::Auto), NamingMode::Interactive);
    }
}
