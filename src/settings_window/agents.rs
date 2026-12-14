//! Coding-agents settings section — the agent registry (enable/disable, default,
//! path/args overrides, add/remove custom agents).

use gpui::*;

use super::row::{button, chip, group, pane, switch, ChipTone, SettingRow};
use super::search::SettingSpec;
use super::widgets::input_frame;
use super::SettingsWindowState;
use crate::agents;
use crate::settings::{AgentConfig, AgentKind};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::{theme, TEXT_SM};
use crate::AppState;

const AGENTS: SettingSpec = SettingSpec {
    id: "agents-list",
    group: "Coding agents",
    label: "Agents Allele can launch",
    help: "Each one below can be turned off. Extra args go after the ones Allele passes, \
           for flags like --dangerously-skip-permissions. Re-detect finds moved binaries.",
    key: Some("agents"),
    keywords: &[
        "agent",
        "coding agent",
        "claude",
        "opencode",
        "codex",
        "binary",
        "path",
        "args",
        "custom",
        "detect",
        "dangerously-skip-permissions",
        "registry",
        "command",
        "model",
        "cli",
    ],
};
const DEFAULT_AGENT: SettingSpec = SettingSpec {
    id: "default-agent",
    group: "Coding agents",
    label: "Default agent",
    help: "Every new session uses it. A project's allele.json can name its own with \
           \u{201c}agent\u{201d}. Choose it with Make default below.",
    key: Some("default_agent"),
    keywords: &["default", "agent", "allele.json"],
};

/// Every Agents row search knows, in pane order (DEV-1513).
pub(super) const SETTINGS: &[SettingSpec] = &[AGENTS, DEFAULT_AGENT];

/// Per-agent text-input bundle. Entities are persistent across renders so
/// cursor / selection / focus state survives every `notify`.
struct AgentInputs {
    id: String,
    name: Entity<TextInput>,
    path: Entity<TextInput>,
    args: Entity<TextInput>,
}

/// Owns the agents list, the default id, and the per-agent input entities.
pub(super) struct AgentsSection {
    list: Vec<AgentConfig>,
    default_agent: Option<String>,
    /// Per-agent input entities, kept in lockstep with `list` by
    /// [`Self::sync_inputs`], indexed by agent id.
    inputs: Vec<AgentInputs>,
}

impl AgentsSection {
    pub(super) fn new(list: Vec<AgentConfig>, default_agent: Option<String>) -> Self {
        Self {
            list,
            default_agent,
            inputs: Vec::new(),
        }
    }

    fn push(&self, app: &WeakEntity<AppState>, cx: &mut Context<SettingsWindowState>) {
        let agents = self.list.clone();
        let default_agent = self.default_agent.clone();
        app.update(cx, |state: &mut AppState, cx| {
            state.pending_action = Some(
                crate::SettingsAction::UpdateAgents {
                    agents,
                    default_agent,
                }
                .into(),
            );
            cx.notify();
        })
        .ok();
    }

    fn ensure_default_valid(&mut self) {
        let valid = self
            .default_agent
            .as_deref()
            .map(|id| self.list.iter().any(|a| a.id == id && a.enabled))
            .unwrap_or(false);
        if !valid {
            self.default_agent = self
                .list
                .iter()
                .find(|a| a.enabled && a.path.is_some())
                .or_else(|| self.list.iter().find(|a| a.enabled))
                .map(|a| a.id.clone());
        }
    }

    /// Reconcile `inputs` with `list`: keep entities for ids that still exist
    /// (preserves cursor/selection on unrelated rows when one is added or
    /// removed), create entities for new ids, drop entities for removed ids.
    /// Reorders to match `list`.
    pub(super) fn sync_inputs(&mut self, cx: &mut Context<SettingsWindowState>) {
        let mut next: Vec<AgentInputs> = Vec::with_capacity(self.list.len());
        for agent in &self.list {
            if let Some(pos) = self.inputs.iter().position(|a| a.id == agent.id) {
                let existing = self.inputs.remove(pos);
                // Defensive: if the underlying agent was edited from outside the
                // window (allele.json reload, etc.), refresh the input contents
                // without firing Changed.
                let name_text = existing.name.read(cx).text().to_string();
                if name_text != agent.display_name {
                    existing.name.update(cx, |i, cx| {
                        i.set_text_silent(agent.display_name.clone(), cx)
                    });
                }
                let path_text = existing.path.read(cx).text().to_string();
                let path_value = agent.path.clone().unwrap_or_default();
                if path_text != path_value {
                    existing
                        .path
                        .update(cx, |i, cx| i.set_text_silent(path_value, cx));
                }
                let args_text = existing.args.read(cx).text().to_string();
                let args_value = agent.extra_args.join(" ");
                if args_text != args_value {
                    existing
                        .args
                        .update(cx, |i, cx| i.set_text_silent(args_value, cx));
                }
                next.push(existing);
            } else {
                let agent_id = agent.id.clone();
                let name =
                    cx.new(|cx| TextInput::new(cx, agent.display_name.clone(), "Display name"));
                let path = cx.new(|cx| {
                    TextInput::new(
                        cx,
                        agent.path.clone().unwrap_or_default(),
                        "Path to binary (leave blank to auto-detect)",
                    )
                });
                let args = cx.new(|cx| {
                    TextInput::new(
                        cx,
                        agent.extra_args.join(" "),
                        "Extra args (space-separated, e.g. --dangerously-skip-permissions)",
                    )
                });
                let id_for_name = agent_id.clone();
                cx.subscribe(&name, move |this, input, event: &TextInputEvent, cx| {
                    if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                        let value = input.read(cx).text().to_string();
                        if let Some(a) = this.agents.list.iter_mut().find(|a| a.id == id_for_name) {
                            a.display_name = value;
                        }
                        this.agents.push(&this.app, cx);
                    }
                })
                .detach();
                let id_for_path = agent_id.clone();
                cx.subscribe(&path, move |this, input, event: &TextInputEvent, cx| {
                    if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                        let value = input.read(cx).text().to_string();
                        if let Some(a) = this.agents.list.iter_mut().find(|a| a.id == id_for_path) {
                            a.path = if value.is_empty() { None } else { Some(value) };
                        }
                        this.agents.push(&this.app, cx);
                    }
                })
                .detach();
                let id_for_args = agent_id.clone();
                cx.subscribe(&args, move |this, input, event: &TextInputEvent, cx| {
                    if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                        let value = input.read(cx).text().to_string();
                        if let Some(a) = this.agents.list.iter_mut().find(|a| a.id == id_for_args) {
                            a.extra_args = split_args(&value);
                        }
                        this.agents.push(&this.app, cx);
                    }
                })
                .detach();
                next.push(AgentInputs {
                    id: agent_id,
                    name,
                    path,
                    args,
                });
            }
        }
        self.inputs = next;
    }

    /// The row `id` names, built as the pane shows it. The agents
    /// themselves are data, drawn after these rows.
    pub(super) fn setting(
        &self,
        id: &str,
        cx: &mut Context<SettingsWindowState>,
    ) -> Option<SettingRow> {
        let row = match id {
            id if id == AGENTS.id => SettingRow::of(&AGENTS).control(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .child(button(
                        "agents-redetect",
                        "Re-detect",
                        cx.listener(|this, _, _, cx| {
                            this.agents.redetect();
                            this.agents.sync_inputs(cx);
                            this.agents.push(&this.app, cx);
                            cx.notify();
                        }),
                    ))
                    .child(button(
                        "agents-add-custom",
                        "Add custom",
                        cx.listener(|this, _, _, cx| {
                            this.agents.add_custom();
                            this.agents.sync_inputs(cx);
                            this.agents.push(&this.app, cx);
                            cx.notify();
                        }),
                    )),
            ),
            id if id == DEFAULT_AGENT.id => {
                let name = self
                    .default_agent
                    .as_deref()
                    .and_then(|id| self.list.iter().find(|a| a.id == id))
                    .map(|a| a.display_name.clone())
                    .unwrap_or_else(|| "None enabled".to_string());
                SettingRow::of(&DEFAULT_AGENT).control(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(theme().text_primary)
                        .child(name),
                )
            }
            _ => return None,
        };
        Some(row)
    }

    /// Fill in a missing or moved binary for each built-in agent.
    fn redetect(&mut self) {
        for agent in self.list.iter_mut() {
            if matches!(agent.kind, AgentKind::Generic) {
                continue;
            }
            let detected = agents::detect_path(agent.kind).map(|p| p.to_string_lossy().to_string());
            if agent.path.is_none() || agent.path.as_deref() == Some("") {
                agent.path = detected;
            } else if let Some(d) = detected {
                if !std::path::Path::new(agent.path.as_deref().unwrap_or("")).exists() {
                    agent.path = Some(d);
                }
            }
        }
    }

    /// Add a generic agent named "Custom", "Custom 2", ….
    fn add_custom(&mut self) {
        let mut n = 1;
        let id = loop {
            let candidate = if n == 1 {
                "custom".to_string()
            } else {
                format!("custom-{n}")
            };
            if !self.list.iter().any(|a| a.id == candidate) {
                break candidate;
            }
            n += 1;
        };
        let display_name = if n == 1 {
            "Custom".to_string()
        } else {
            format!("Custom {n}")
        };
        self.list.push(AgentConfig {
            id,
            kind: AgentKind::Generic,
            display_name,
            path: None,
            extra_args: Vec::new(),
            enabled: true,
        });
    }

    pub(super) fn render(&self, cx: &mut Context<SettingsWindowState>) -> impl IntoElement {
        let mut rows: Vec<AnyElement> = SETTINGS
            .iter()
            .filter_map(|spec| self.setting(spec.id, cx))
            .map(IntoElement::into_any_element)
            .collect();
        let default_id = self.default_agent.clone();
        for (idx, agent) in self.list.iter().enumerate() {
            let Some(inputs) = self.inputs.iter().find(|i| i.id == agent.id) else {
                continue;
            };
            let is_default = default_id.as_deref() == Some(agent.id.as_str());
            rows.push(agent_row(agent, idx, is_default, inputs, cx));
        }
        pane(
            "agents-pane-scroll",
            "Agents",
            "The coding agents a session can run, and which one new sessions use.",
            super::settings_file_link(cx),
        )
        .child(group(AGENTS.group, rows))
    }
}

/// One agent: on/off, default, and (for a custom one) delete, with its name,
/// binary and extra args under it.
fn agent_row(
    agent: &AgentConfig,
    idx: usize,
    is_default: bool,
    inputs: &AgentInputs,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    // The path is in its own field below; say only when there is none.
    let help = match agent.path.as_deref() {
        Some(p) if !p.is_empty() => format!("{:?}", agent.kind),
        _ => format!(
            "{:?} \u{b7} binary not found; set a path or Re-detect",
            agent.kind
        ),
    };
    let mut control = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(switch(
            SharedString::from(format!("agent-toggle-{idx}")),
            agent.enabled,
            cx.listener(move |this, _, _, cx| {
                if let Some(a) = this.agents.list.get_mut(idx) {
                    a.enabled = !a.enabled;
                }
                this.agents.ensure_default_valid();
                this.agents.push(&this.app, cx);
                cx.notify();
            }),
        ));
    control = if is_default {
        control.child(chip("Default", ChipTone::Accent))
    } else {
        control.child(button(
            SharedString::from(format!("agent-default-{idx}")),
            "Make default",
            cx.listener(move |this, _, _, cx| {
                if let Some(a) = this.agents.list.get(idx) {
                    this.agents.default_agent = Some(a.id.clone());
                    this.agents.push(&this.app, cx);
                    cx.notify();
                }
            }),
        ))
    };
    if matches!(agent.kind, AgentKind::Generic) {
        control = control.child(button(
            SharedString::from(format!("agent-delete-{idx}")),
            "Delete",
            cx.listener(move |this, _, _, cx| {
                if idx < this.agents.list.len() {
                    this.agents.list.remove(idx);
                }
                this.agents.ensure_default_valid();
                this.agents.sync_inputs(cx);
                this.agents.push(&this.app, cx);
                cx.notify();
            }),
        ));
    }

    let field = |label: &'static str, input: Entity<TextInput>| {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .w(px(44.0))
                    .text_size(px(11.0))
                    .text_color(theme().text_faint)
                    .child(label),
            )
            .child(input_frame(input))
    };
    SettingRow::new(("agent", idx), agent.display_name.clone())
        .help(help)
        .control(control)
        .body(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(field("Name", inputs.name.clone()))
                .child(field("Path", inputs.path.clone()))
                .child(field("Args", inputs.args.clone())),
        )
        .into_any_element()
}

/// Minimal shell-ish splitter. Splits on whitespace; preserves quoted spans so
/// `--flag="one two"` stays intact.
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    for c in s.chars() {
        match c {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}
