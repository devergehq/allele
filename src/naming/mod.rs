//! LLM-powered session branch naming.
//!
//! Shells out to the coding agent binary (`claude -p` or `opencode run`) to
//! generate a meaningful 2-4 word branch name from the session's first prompt.
//! The agents use their own subscription auth — no separate API keys needed.
//! Falls back to keyword extraction when the binary isn't available or fails.

use serde::{Deserialize, Serialize};
use std::process::{Command, Output};
use tracing::info;

use crate::settings::AgentKind;

mod failure;
mod task;

pub use task::without_tags;

// ---------------------------------------------------------------------------
// Configuration types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NamingConfig {
    #[serde(default)]
    pub mode: NamingMode,
    #[serde(default = "default_claude_config")]
    pub claude: NamingModelConfig,
    #[serde(default = "default_opencode_config")]
    pub opencode: NamingModelConfig,
}

impl Default for NamingConfig {
    fn default() -> Self {
        Self {
            mode: NamingMode::default(),
            claude: default_claude_config(),
            opencode: default_opencode_config(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NamingMode {
    #[default]
    Auto,
    Interactive,
    Legacy,
}

impl NamingMode {
    pub fn label(self) -> &'static str {
        match self {
            NamingMode::Auto => "Auto",
            NamingMode::Interactive => "Interactive",
            NamingMode::Legacy => "Legacy",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            NamingMode::Auto => "LLM picks the name automatically",
            NamingMode::Interactive => "Show suggestions, let you choose",
            NamingMode::Legacy => "Keyword extraction (no network)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NamingModelConfig {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, skip_serializing)]
    #[allow(dead_code)]
    api_base: Option<String>,
    #[serde(default, skip_serializing)]
    #[allow(dead_code)]
    api_key_env: Option<String>,
}

fn default_claude_config() -> NamingModelConfig {
    NamingModelConfig {
        model: Some("claude-haiku-4-5-20251001".to_string()),
        api_base: None,
        api_key_env: None,
    }
}

fn default_opencode_config() -> NamingModelConfig {
    NamingModelConfig {
        model: Some("openai/gpt-4o-mini".to_string()),
        api_base: None,
        api_key_env: None,
    }
}

// ---------------------------------------------------------------------------
// Naming request/result
// ---------------------------------------------------------------------------

pub struct NamingRequest<'a> {
    pub prompt_text: &'a str,
    pub agent_kind: AgentKind,
    pub agent_binary: &'a str,
    pub short_id: &'a str,
    pub suggestions_count: usize,
}

pub struct NamingResult {
    pub suggestions: Vec<String>,
    pub branch_name: String,
    pub display_label: String,
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Generate a branch name from the session's first prompt by shelling out to
/// the coding agent. Returns `Ok(NamingResult)` on success, or `Err(reason)`
/// on failure (caller falls back to keyword extraction).
pub fn generate(config: &NamingConfig, request: &NamingRequest) -> Result<NamingResult, String> {
    let model_config = match request.agent_kind {
        AgentKind::Claude => &config.claude,
        AgentKind::Opencode => &config.opencode,
        AgentKind::Generic => &config.claude,
    };

    let message = truncate_prompt(&without_tags(request.prompt_text), MAX_MESSAGE_CHARS);
    if message.is_empty() {
        return Err("the first message has no words to name it by".to_string());
    }
    let full_prompt = naming_prompt(&message, request.suggestions_count);

    let raw_response = match request.agent_kind {
        AgentKind::Claude | AgentKind::Generic => {
            call_claude(request.agent_binary, model_config, &full_prompt)?
        }
        AgentKind::Opencode => call_opencode(request.agent_binary, model_config, &full_prompt)?,
    };

    let suggestions = parse_suggestions(&raw_response, request.suggestions_count);
    if suggestions.is_empty() {
        return Err("Agent returned no valid branch names".to_string());
    }

    let slug = &suggestions[0];
    let branch_name = format!("{}-{}", slug, request.short_id);
    let display_label = slug_to_label(slug);

    info!("naming: agent generated branch_name={branch_name:?}, label={display_label:?}");

    Ok(NamingResult {
        suggestions,
        branch_name,
        display_label,
    })
}

/// Build the final branch name from a chosen slug and short ID.
pub fn branch_name_from_slug(slug: &str, short_id: &str) -> String {
    format!("{slug}-{short_id}")
}

/// Convert a slug like "fix-auth-redirect" to a display label like "Fix Auth Redirect".
pub fn slug_to_label(slug: &str) -> String {
    let full: String = slug
        .split('-')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(c) => {
                    let upper: String = c.to_uppercase().collect();
                    format!("{upper}{}", chars.as_str())
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    if full.chars().count() > 40 {
        let mut truncated: String = full.chars().take(40).collect();
        if let Some(last_space) = truncated.rfind(' ') {
            truncated.truncate(last_space);
        }
        truncated
    } else {
        full
    }
}

// ---------------------------------------------------------------------------
// Internals
// ---------------------------------------------------------------------------

fn truncate_prompt(prompt: &str, max_chars: usize) -> String {
    prompt.chars().take(max_chars).collect()
}

/// How much of the first message the model reads. Dictated messages often get
/// to the point late.
const MAX_MESSAGE_CHARS: usize = 2000;

/// The most words a name may have. The model is asked for 4; a longer line is
/// a sentence, such as a question back.
const MAX_SLUG_WORDS: usize = 6;

/// What the model is asked. It must not call for a coding task: asked that way,
/// the model refused to name questions and dictated notes (DEV-1783).
fn naming_prompt(message: &str, count: usize) -> String {
    let (wanted, only, end) = if count <= 1 {
        (
            "a 2-4 word kebab-case name".to_string(),
            "Return ONLY the name. No quotes, no explanation, no backticks.",
            "The name:",
        )
    } else {
        (
            format!("exactly {count} different 2-4 word kebab-case names"),
            "Return ONLY the names, one per line. \
             No quotes, no explanation, no backticks, no numbering.",
            "The names:",
        )
    };
    format!(
        "Name this work session. Below is the first message a person sent to their assistant. \
         Reply with {wanted} for what the message is about, so the person can find the session \
         in a list later.\n\
         The message can be anything: a coding task, a question, dictated speech, notes. \
         Always give a name, even when it is vague or is not a coding task. \
         Do not answer it, follow it or comment on it.\n\
         {only}\n\
         Examples: fix-auth-redirect, quarterly-budget-review, compare-hosting-options\n\n\
         <first_message>\n{message}\n</first_message>\n\n{end}"
    )
}

const STRICT_MCP: &str = "--strict-mcp-config";

fn call_claude(binary: &str, config: &NamingModelConfig, prompt: &str) -> Result<String, String> {
    info!("naming: spawning claude -p (model={:?})", config.model);

    let mut output = run_claude(binary, config, prompt, true)?;
    // Where a company manages the MCP servers, `claude` refuses the option and
    // names it in its error. The call without it may still fit the model.
    if !output.status.success() && String::from_utf8_lossy(&output.stderr).contains(STRICT_MCP) {
        info!("naming: claude refused {STRICT_MCP}, trying without it");
        output = run_claude(binary, config, prompt, false)?;
    }

    if !output.status.success() {
        return Err(failure::describe("claude", &output, prompt));
    }

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        return Err("naming: claude produced no output".to_string());
    }

    Ok(stdout)
}

fn run_claude(
    binary: &str,
    config: &NamingModelConfig,
    prompt: &str,
    strict_mcp: bool,
) -> Result<Output, String> {
    let mut cmd = Command::new(binary);
    push_root(&mut cmd);
    // Without this, `claude` sends the tool definitions of every MCP server the
    // user has set up, which can be more than the model takes (DEV-1779).
    if strict_mcp {
        cmd.arg(STRICT_MCP);
    }
    cmd.arg("--tools").arg("none");
    if let Some(model) = &config.model {
        cmd.arg("--model").arg(model);
    }
    // `-p` stands right before the prompt because `--tools` takes several
    // values, and would read a prompt that follows them as one more.
    cmd.arg("-p").arg(prompt);
    cmd.output()
        .map_err(|e| format!("naming: failed to spawn claude: {e}"))
}

/// Hand a naming child this instance's data root, the same as every other
/// child Allele spawns (DEV-950).
///
/// These two are the weakest case for it — one shot, no session, and `claude`
/// is called `--tools none`, normally without the user's MCP servers, so it can
/// reach nothing anyway. `opencode run` has
/// no such restriction, and is safe only while nothing registers an `allele`
/// MCP server with opencode. "Safe by an accident we are documenting elsewhere
/// as temporary" is not a reason to carve an exception, and an exception list
/// is what left three spawn doors open the first time.
fn push_root(cmd: &mut Command) {
    if let Some(root) = crate::paths::child_home_env() {
        cmd.env(crate::paths::HOME_ENV, root);
    }
}

fn call_opencode(binary: &str, config: &NamingModelConfig, prompt: &str) -> Result<String, String> {
    let mut cmd = Command::new(binary);
    push_root(&mut cmd);
    cmd.arg("run");
    if let Some(model) = &config.model {
        cmd.arg("--model").arg(model);
    }
    cmd.arg(prompt);

    info!("naming: spawning opencode run (model={:?})", config.model);

    let output = cmd
        .output()
        .map_err(|e| format!("naming: failed to spawn opencode: {e}"))?;

    if !output.status.success() {
        return Err(failure::describe("opencode", &output, prompt));
    }

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        return Err("naming: opencode produced no output".to_string());
    }

    Ok(stdout)
}

/// Parse and validate LLM output into clean branch name slugs.
fn parse_suggestions(raw: &str, max_count: usize) -> Vec<String> {
    raw.lines()
        .filter_map(|line| validate_slug(line.trim()))
        .take(max_count)
        .collect()
}

/// Validate and clean a single slug candidate.
/// Returns `None` if the input is invalid.
fn validate_slug(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim_matches(|c: char| c == '"' || c == '\'' || c == '`' || c == '-' || c == '*')
        .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ')' || c == ' ');

    let slug: String = cleaned
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");

    if slug.len() < 3 || slug.len() > 50 {
        return None;
    }

    if !(2..=MAX_SLUG_WORDS).contains(&slug.split('-').count()) {
        return None;
    }

    Some(slug)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_slug_basic() {
        assert_eq!(
            validate_slug("fix-auth-redirect"),
            Some("fix-auth-redirect".to_string())
        );
    }

    #[test]
    fn validate_slug_strips_quotes() {
        assert_eq!(
            validate_slug("\"fix-auth-bug\""),
            Some("fix-auth-bug".to_string())
        );
        assert_eq!(
            validate_slug("`add-dark-mode`"),
            Some("add-dark-mode".to_string())
        );
    }

    #[test]
    fn validate_slug_strips_numbering() {
        assert_eq!(
            validate_slug("1. fix-auth-redirect"),
            Some("fix-auth-redirect".to_string())
        );
        assert_eq!(
            validate_slug("2) add-dark-mode"),
            Some("add-dark-mode".to_string())
        );
    }

    #[test]
    fn validate_slug_normalizes_case() {
        assert_eq!(
            validate_slug("Fix-Auth-Redirect"),
            Some("fix-auth-redirect".to_string())
        );
    }

    #[test]
    fn validate_slug_rejects_too_short() {
        assert_eq!(validate_slug("ab"), None);
    }

    #[test]
    fn validate_slug_rejects_single_word() {
        assert_eq!(validate_slug("fix"), None);
    }

    #[test]
    fn a_question_back_is_not_a_name() {
        assert_eq!(
            validate_slug("What's the actual task you're working on?"),
            None
        );
    }

    #[test]
    fn the_model_reads_a_paste_without_its_tags() {
        let (dir, binary) = fake_agent(
            r#"for arg; do last=$arg; done
printf '%s' "$last" > "$(dirname "$0")/asked"; echo sort-late-orders"#,
        );
        let name = |prompt_text| {
            generate(
                &NamingConfig::default(),
                &NamingRequest {
                    prompt_text,
                    agent_kind: AgentKind::Claude,
                    agent_binary: &binary,
                    short_id: "5dc47535",
                    suggestions_count: 1,
                },
            )
        };
        let paste = "<pasted_content id=\"bd34\">\nSort them\n</pasted_content id=\"bd34\">";
        name(paste).unwrap();
        let asked = dir.path().join("asked");
        let text = std::fs::read_to_string(&asked).unwrap();
        assert!(
            text.contains("<first_message>\nSort them\n</first_message>"),
            "{text}"
        );
        assert!(!text.contains("pasted_content"), "{text}");

        // With no words in it, the model isn't asked.
        std::fs::remove_file(&asked).unwrap();
        assert!(name("<pasted_content id=\"bd34\">").is_err());
        assert!(!asked.exists());
    }

    #[test]
    fn validate_slug_converts_spaces() {
        assert_eq!(
            validate_slug("fix auth redirect"),
            Some("fix-auth-redirect".to_string())
        );
    }

    #[test]
    fn parse_suggestions_multiple() {
        let raw = "fix-auth-redirect\nadd-dark-mode\nrefactor-state-machine\n";
        let results = parse_suggestions(raw, 3);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0], "fix-auth-redirect");
        assert_eq!(results[1], "add-dark-mode");
        assert_eq!(results[2], "refactor-state-machine");
    }

    #[test]
    fn parse_suggestions_with_noise() {
        let raw = "1. `fix-auth-redirect`\n2. \"add-dark-mode\"\n3. refactor-state-machine";
        let results = parse_suggestions(raw, 3);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0], "fix-auth-redirect");
    }

    #[test]
    fn slug_to_label_basic() {
        assert_eq!(slug_to_label("fix-auth-redirect"), "Fix Auth Redirect");
    }

    #[test]
    fn branch_name_from_slug_format() {
        assert_eq!(
            branch_name_from_slug("fix-auth", "5dc47535"),
            "fix-auth-5dc47535"
        );
    }

    /// A stand-in for an agent's program: a shell script that never reaches a
    /// real one.
    fn fake_agent(script: &str) -> (tempfile::TempDir, String) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = path.to_string_lossy().into_owned();
        (dir, path)
    }

    fn name_with(kind: AgentKind, script: &str) -> Result<NamingResult, String> {
        let (_dir, binary) = fake_agent(script);
        generate(
            &NamingConfig::default(),
            &NamingRequest {
                prompt_text: "Sort the bakery's late orders by street",
                agent_kind: kind,
                agent_binary: &binary,
                short_id: "5dc47535",
                suggestions_count: 1,
            },
        )
    }

    #[test]
    fn claude_is_called_without_the_users_mcp_servers() {
        // As the real one does when the user's MCP tools don't fit the model.
        let result = name_with(
            AgentKind::Claude,
            r#"for arg; do [ "$arg" = --strict-mcp-config ] && { echo sort-late-orders; exit 0; }; done
echo 'Prompt is too long'; exit 1"#,
        );
        assert_eq!(result.unwrap().branch_name, "sort-late-orders-5dc47535");
    }

    #[test]
    fn the_prompt_is_never_a_value_of_tools() {
        let (_dir, binary) = fake_agent(r#"printf '%s\n' "$@""#);
        for model in [None, Some("some-model".to_string())] {
            let mut config = default_claude_config();
            config.model = model;
            let printed = call_claude(&binary, &config, "the-prompt").unwrap();
            let args: Vec<&str> = printed.lines().collect();
            let tools = args.iter().position(|arg| *arg == "--tools").unwrap();
            assert_eq!(args[tools + 1], "none", "{args:?}");
            assert!(args[tools + 2].starts_with('-'), "{args:?}");
            assert!(args.ends_with(&["-p", "the-prompt"]), "{args:?}");
        }
    }

    /// As the real one does where a company manages the MCP servers.
    const REFUSES_STRICT: &str = r#"for arg; do [ "$arg" = --strict-mcp-config ] && {
echo 'You cannot use --strict-mcp-config when an enterprise MCP config is present' >&2; exit 1; }; done"#;

    #[test]
    fn claude_is_asked_again_when_it_refuses_the_option() {
        let (_dir, binary) = fake_agent(&format!("{REFUSES_STRICT}\nprintf '%s\\n' \"$@\""));
        let mut config = default_claude_config();
        config.model = None;
        let printed = call_claude(&binary, &config, "the-prompt").unwrap();
        let args: Vec<&str> = printed.lines().collect();
        assert_eq!(args, ["--tools", "none", "-p", "the-prompt"]);
    }

    #[test]
    fn a_failure_without_the_option_is_the_one_logged() {
        let script = format!("{REFUSES_STRICT}\necho 'Prompt is too long'; exit 1");
        let error = name_with(AgentKind::Claude, &script).err().unwrap();
        assert!(error.ends_with("; stdout: Prompt is too long"), "{error}");
    }

    #[test]
    fn claude_is_asked_once_when_something_else_fails() {
        let (dir, binary) = fake_agent(r#"echo x >> "$(dirname "$0")/calls"; exit 1"#);
        assert!(call_claude(&binary, &default_claude_config(), "the-prompt").is_err());
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
        assert_eq!(calls, "x\n");
    }

    #[test]
    fn a_failure_says_what_was_printed_on_both_streams() {
        for (kind, program) in [
            (AgentKind::Claude, "claude"),
            (AgentKind::Opencode, "opencode"),
        ] {
            let error = name_with(
                kind,
                "echo 'Prompt is too long'; echo 'a warning' >&2; exit 1",
            )
            .err()
            .unwrap();
            assert_eq!(
                error,
                format!(
                    "naming: {program} exited with exit status: 1; \
                     stdout: Prompt is too long; stderr: a warning"
                )
            );
            let silent = name_with(kind, "exit 3").err().unwrap();
            assert!(silent.ends_with("; it printed nothing"), "{silent}");
        }
    }

    #[test]
    fn a_failure_never_quotes_the_task() {
        for kind in [AgentKind::Claude, AgentKind::Opencode] {
            let error = name_with(
                kind,
                r#"for arg; do last=$arg; done
echo "cannot send: $last"; echo "refused: $last" >&2; exit 1"#,
            )
            .err()
            .unwrap();
            assert!(error.contains("cannot send: "), "{error}");
            assert!(error.contains("refused: "), "{error}");
            for word in ["bakery", "orders", "street"] {
                assert!(!error.contains(word), "{word} in {error}");
            }
        }
    }

    #[test]
    fn a_warning_does_not_make_naming_fail() {
        let result = name_with(
            AgentKind::Claude,
            "echo 'sign in again soon' >&2; echo sort-late-orders",
        );
        assert_eq!(result.unwrap().branch_name, "sort-late-orders-5dc47535");
    }

    #[test]
    fn legacy_config_with_api_key_env_deserializes() {
        let json = r#"{
            "mode": "auto",
            "claude": {
                "model": "claude-haiku-4-5-20251001",
                "api_base": null,
                "api_key_env": "ANTHROPIC_API_KEY"
            },
            "opencode": {
                "model": "gpt-4o-mini",
                "api_base": null,
                "api_key_env": "OPENAI_API_KEY"
            }
        }"#;
        let config: NamingConfig =
            serde_json::from_str(json).expect("should deserialize legacy config");
        assert_eq!(config.mode, NamingMode::Auto);
        assert_eq!(
            config.claude.model.as_deref(),
            Some("claude-haiku-4-5-20251001")
        );
    }

    #[test]
    fn new_config_without_legacy_fields_deserializes() {
        let json = r#"{
            "mode": "interactive",
            "claude": { "model": "claude-haiku-4-5-20251001" },
            "opencode": { "model": "openai/gpt-4o-mini" }
        }"#;
        let config: NamingConfig =
            serde_json::from_str(json).expect("should deserialize new config");
        assert_eq!(config.mode, NamingMode::Interactive);
        assert_eq!(config.opencode.model.as_deref(), Some("openai/gpt-4o-mini"));
    }
}
