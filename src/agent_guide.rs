//! The generated guide for agents: `~/.allele/AGENTS.md` (DEV-1263).
//!
//! A Claude session asked to change something in Allele — a keybinding, a
//! setting, the editor command — used to have nothing to read, so it guessed.
//! On every launch Allele now writes a guide into its data root, generated
//! from the code rather than written by hand: every user setting with its
//! type and default, where the keymap lives and every action it can bind, the
//! MCP tools, and which files an agent may edit versus which are Allele's
//! private state.
//!
//! The guide is rewritten only when its content changed, so its modified time
//! is stable across launches of the same build.
//!
//! **Keeping it complete.** Commands cannot be undocumented: the command
//! table in `commands.rs` (DEV-1264) is the only way to make one bindable,
//! and every row carries a description. The guide lists every row. Settings are plain serde structs, so the tests below
//! read every struct's field list straight out of its `Deserialize` impl and
//! fail when a field has no row in [`SETTINGS`] (or a row names a field that
//! no longer exists). Adding a setting means adding a row here.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tracing::{info, warn};

use crate::settings::Settings;

// ── Documentation tables ──────────────────────────────────────────

/// One documented setting. `key` is the dotted path into the JSON file, with
/// `[]` marking an array element (`projects[].name`).
pub(crate) struct SettingDoc {
    pub key: &'static str,
    pub ty: &'static str,
    pub description: &'static str,
}

const fn doc(key: &'static str, ty: &'static str, description: &'static str) -> SettingDoc {
    SettingDoc {
        key,
        ty,
        description,
    }
}

/// Every field of `settings.json`, nested structs included.
pub(crate) const SETTINGS: &[SettingDoc] = &[
    // Window & layout
    doc("sidebar_width", "number", "Left sidebar width in points."),
    doc("font_size", "number", "Terminal and transcript font size in points."),
    doc("window_x", "number | null", "Last window x position. Written by Allele on move."),
    doc("window_y", "number | null", "Last window y position. Written by Allele on move."),
    doc("window_width", "number | null", "Last window width. Written by Allele on resize."),
    doc("window_height", "number | null", "Last window height. Written by Allele on resize."),
    doc("sidebar_visible", "bool", "Whether the left sidebar is shown."),
    doc("drawer_height", "number", "Bottom drawer height in points."),
    doc("drawer_visible", "bool", "Whether the bottom drawer is shown."),
    doc(
        "drawer_park_idle_mins",
        "integer",
        "Minutes a session must sit unfocused before its drawer terminals are killed to reclaim memory. `0` disables parking. Parking kills real processes (dev servers, workers).",
    ),
    doc(
        "rest_after_hours",
        "integer",
        "Hours without activity before a session's row shows what closing it would lose and starts to fade. `0` turns that off.",
    ),
    doc(
        "usage_counting_enabled",
        "bool",
        "Count locally how long each main tab, the Changes panel and the Scratch Pad are visible while the window is focused, in `~/.allele/tab-usage.json`. Nothing leaves the machine.",
    ),
    doc("right_sidebar_visible", "bool", "Whether the right sidebar is shown."),
    doc("right_sidebar_width", "number", "Right sidebar width in points."),
    // Attention
    doc("sound_on_awaiting_input", "bool", "Play a sound when a session starts waiting for input (a permission prompt)."),
    doc("sound_on_response_ready", "bool", "Play a sound when a session finishes a response."),
    doc("notifications_enabled", "bool", "Post a macOS notification on attention events."),
    doc(
        "alert_own_sessions",
        "\"everything\" | \"needs_answer\" | \"nothing\"",
        "Which events sound and notify for sessions a person started. `needs_answer` is a permission, a question or a plan to review.",
    ),
    doc(
        "alert_dispatched_sessions",
        "\"everything\" | \"needs_answer\" | \"nothing\"",
        "The same for sessions another session started. Default `needs_answer`.",
    ),
    doc(
        "alert_skip_visible_session",
        "bool",
        "No sound or notification for the session on screen in the front window while the keyboard or mouse is in use.",
    ),
    doc(
        "awaiting_input_sound_path",
        "string | null",
        "Sound file for awaiting-input. `null` means `/System/Library/Sounds/Hero.aiff`.",
    ),
    doc(
        "response_ready_sound_path",
        "string | null",
        "Sound file for response-ready. `null` means `/System/Library/Sounds/Glass.aiff`.",
    ),
    doc(
        "promote_attention_sessions",
        "bool",
        "Move sessions that need attention to the top of their project in the sidebar.",
    ),
    // Editor
    doc(
        "external_editor_command",
        "string | null",
        "Command for \"Open in External Editor\", run as `<cmd> <path>[:line[:col]]`; may include arguments (`code -g`). `null` means `subl`.",
    ),
    // Sessions
    doc(
        "session_cleanup_paths",
        "string[]",
        "Paths, relative to a session's clone, deleted right after cloning (stale sockets, pid files, path-dependent build caches) and again when a discarded session folder moves to trash, so trash keeps no rebuildable build output.",
    ),
    doc(
        "git_pull_before_new_session",
        "bool",
        "Run `git pull` in the project's source before cloning a new session. Failures are logged, not fatal.",
    ),
    doc(
        "git_remote",
        "string | null",
        "Remote for every project that does not set its own. `null` detects it: the repo's only remote, or none (\"Choose a remote\") when it has several.",
    ),
    doc(
        "git_base_branch",
        "string | null",
        "Base branch for every project that does not set its own. `null` detects it from `refs/remotes/<remote>/HEAD`, and leaves it unset when that is missing.",
    ),
    doc(
        "keep_awake_while_working",
        "bool",
        "Prevent idle system sleep while any session is running or awaiting input. The display still sleeps.",
    ),
    doc(
        "continue_interrupted_sessions",
        "bool",
        "When a quit or crash cut sessions off mid-task, the next launch prompts each reopened one to carry on once its agent is up, three at a time; a session you type into first is skipped. The ⌘Q banner can turn it off for one quit; Quit and update always continues. Default true. Also in Settings → Sessions.",
    ),
    doc(
        "discard_cleans_up",
        "bool",
        "Clean up what a discarded session leaves outside its workspace. On discard: the cargo build folder that only its workspace used (`build.build-dir`, `CARGO_TARGET_DIR`), and the build folders of app copies in its Claude Code scratch folder. When its archive is deleted or expires: the scratch folder itself. Kept: a build folder the project's own checkout uses too, one without cargo's `CACHEDIR.TAG`, and anything in use. Once a day also the build folders in cargo's `{workspace-path-hash}` layout whose workspace is gone and that did not change for a day; `~/.allele/clean-up.json` lists the last ones. Default true. Also in Settings → Sessions.",
    ),
    doc(
        "build_folder_places",
        "string[]",
        "Further folders in which the daily clean-up of `discard_cleans_up` looks for cargo build folders, for example one cargo used before. Absolute, or from `~/`. Where cargo builds now is found without this. Default empty. Also in Settings → Sessions.",
    ),
    doc(
        "archive_retention_days",
        "integer",
        "Days an archived session is kept. After this its `refs/allele/archive/<id>` ref, its Archives row and its `~/.allele/trash` entry are deleted together; trash entries with no archive go at the same age. Checked at launch and hourly, and at once when changed. Default 14; values below 1 mean 1. Also in Settings → Sessions.",
    ),
    doc(
        "shell_env",
        "\"login\" | \"path_only\" | \"off\"",
        "What Allele loads from the login shell (`$SHELL -ilc`) when it was not started from a terminal, for every process it starts: every exported variable, only `PATH`, or nothing. `env_files` load in every mode. Read once at launch; restart to apply.",
    ),
    doc(
        "env_files",
        "string[]",
        "Files of `NAME=value` lines (`export` allowed) loaded over the shell's environment, in order; a project's `env` still wins. Paths start with `/` or `~/`. Quoting works as in a shell, but nothing is run or expanded, and reading stops at a line that needs it. A missing file is logged and skipped. Keep secrets in these files, never in `settings.json`. Read once at launch; restart to apply.",
    ),
    // Integrations
    doc(
        "browser_integration_enabled",
        "bool",
        "Manage one Google Chrome tab per session via AppleScript.",
    ),
    doc(
        "base_infra_enabled",
        "bool",
        "Run the shared Traefik proxy and `allele` Docker network for HTTPS routing between sessions. Requires Docker.",
    ),
    doc(
        "tool_visibility",
        "object<string, bool>",
        "Per tool name (e.g. `\"Bash\"`): `true` collapses its calls into the transcript's activity rail, `false` always expands them. Absent tools use the built-in default.",
    ),
    // Sidebar view state
    doc(
        "sidebar_active_only",
        "bool",
        "Show only sessions with a live agent in the sidebar (toggle: `allele.toggle_active_only`).",
    ),
    doc(
        "attention_bar_collapsed",
        "bool",
        "Collapse the attention bar to its summary header.",
    ),
    doc(
        "session_panel_visible",
        "bool",
        "Show the side panel of the Session tab: what needs you, and what the session has made.",
    ),
    doc(
        "sidebar_collapsed_projects",
        "string[]",
        "Ids of local projects folded in the sidebar.",
    ),
    doc(
        "sidebar_expanded_machines",
        "string[]",
        "Peer ids of paired machines whose other sessions are listed in the MACHINES section.",
    ),
    doc(
        "sidebar_collapsed_remote_projects",
        "string[]",
        "Remote projects folded under their heading in the MACHINES section.",
    ),
    doc(
        "sidebar_machines_on_top",
        "bool",
        "Place the MACHINES section above the local projects.",
    ),
    // Projects
    doc(
        "projects",
        "object[]",
        "The projects shown in the sidebar. Add projects from the app rather than by hand.",
    ),
    doc("projects[].id", "string", "Stable project id. Never change it."),
    doc("projects[].name", "string", "Display name; also names `~/.allele/projects/<name>/scripts/`."),
    doc("projects[].source_path", "string", "Absolute path to the project's source checkout."),
    doc("projects[].settings", "object", "Per-project clone, sync and orchestration settings."),
    doc(
        "projects[].settings.default_branch",
        "string | null",
        "Base branch for new sessions and for judging their work. `null` inherits `git_base_branch`, else detects from `refs/remotes/<remote>/HEAD`; never guessed.",
    ),
    doc(
        "projects[].settings.remote",
        "string | null",
        "Git remote to fetch, rebase and identify the project by. `null` inherits `git_remote`, else the repo's only remote.",
    ),
    doc(
        "projects[].settings.terminals",
        "object[]",
        "Drawer terminals opened when a session is created, one tab each.",
    ),
    doc("projects[].settings.terminals[].label", "string", "Drawer tab label."),
    doc(
        "projects[].settings.terminals[].command",
        "string",
        "Command run in the tab. `{{unique_port}}` and `{{folder}}` are substituted.",
    ),
    doc(
        "projects[].settings.startup",
        "string | null",
        "One-shot command run before the terminals start; it must finish before the session appears. Relative paths resolve against `~/.allele/projects/<name>/scripts/`.",
    ),
    doc(
        "projects[].settings.shutdown",
        "string | null",
        "One-shot command run when a session is discarded. Resolved like `startup`.",
    ),
    doc(
        "projects[].settings.ready",
        "string | null",
        "Command that says whether this Mac can work on the project. Exit code 0 means ready; otherwise its last line of output is the reason, which paired Macs see too. Runs in the source checkout for at most 60 seconds. Resolved like `startup`.",
    ),
    doc(
        "projects[].settings.env",
        "object<string, string>",
        "Environment variables for every process a session spawns. Values support `{{unique_port}}` and `{{folder}}`.",
    ),
    doc(
        "projects[].settings.path_prepend",
        "string[]",
        "Directories pushed onto the front of `PATH`, in order. Same substitution as `env`.",
    ),
    doc(
        "projects[].settings.session_cleanup_paths",
        "string[]",
        "Extra paths, relative to the clone, added to the global `session_cleanup_paths` for this project only (e.g. a large `build/`). Removed at the same points: after cloning and when a discarded session folder moves to trash. A fully archived trash copy is further stripped to git-ignored files; restore reads the archive ref, never the trash copy.",
    ),
    doc(
        "projects[].settings.git_pull_before_new_session",
        "bool",
        "This project's own `git_pull_before_new_session`. Absent follows the global setting.",
    ),
    doc(
        "projects[].settings.rest_after_hours",
        "integer",
        "This project's own `rest_after_hours`. Absent follows the workspace's, then the global setting. The sidebar's fading uses the resolved value.",
    ),
    doc(
        "projects[].settings.archive_retention_days",
        "integer",
        "This project's own `archive_retention_days`: its archives are deleted after this many days. Absent follows the global setting.",
    ),
    // Agents
    doc(
        "agents",
        "object[]",
        "Configured coding agents. Seeded with the built-in kinds on first load.",
    ),
    doc("agents[].id", "string", "Stable id, referenced by `default_agent` and `allele.json`'s `agent`."),
    doc("agents[].kind", "\"claude\" | \"opencode\" | \"generic\"", "Which adapter builds the command line."),
    doc("agents[].display_name", "string", "Name shown in the UI."),
    doc(
        "agents[].path",
        "string | null",
        "Absolute path to the binary. `null` means not detected / not configured.",
    ),
    doc("agents[].extra_args", "string[]", "Arguments appended to the ones the adapter builds."),
    doc("agents[].enabled", "bool", "Whether the agent is offered for new sessions."),
    doc(
        "default_agent",
        "string | null",
        "Id of the default agent. A project's `allele.json` `agent` field overrides it.",
    ),
    // Naming
    doc("naming", "object", "How session branches are named."),
    doc(
        "naming.mode",
        "\"auto\" | \"interactive\" | \"legacy\"",
        "`auto`: an LLM picks the name. `interactive`: show suggestions to choose from. `legacy`: keyword extraction, no network.",
    ),
    doc("naming.claude", "object", "Naming model used when the session's agent is Claude."),
    doc("naming.claude.model", "string | null", "Model id used for naming."),
    doc("naming.claude.api_base", "string | null", "Accepted but currently unused."),
    doc("naming.claude.api_key_env", "string | null", "Accepted but currently unused."),
    doc("naming.opencode", "object", "Naming model used when the session's agent is opencode."),
    doc("naming.opencode.model", "string | null", "Model id used for naming."),
    doc("naming.opencode.api_base", "string | null", "Accepted but currently unused."),
    doc("naming.opencode.api_key_env", "string | null", "Accepted but currently unused."),
    // Sync
    doc("sync", "object", "Cross-machine session sync store. No credentials are stored here."),
    doc("sync.bucket", "string | null", "S3 bucket name."),
    doc("sync.region", "string | null", "Bucket region (resolved from the bucket by the connection test)."),
    doc("sync.profile", "string | null", "Named AWS profile in `~/.aws/credentials`."),
    doc("sync.endpoint", "string | null", "Custom endpoint for S3-compatible stores (R2, MinIO)."),
    doc("sync.device_id", "string | null", "This device's id, generated once. Do not edit."),
    // Dispatch
    doc("dispatch", "object", "Limits for sessions created over the MCP control socket."),
    doc(
        "dispatch.max_depth",
        "integer",
        "Deepest nesting a dispatched session may be created at. `1`: a human's session may dispatch, its workers may not. `0` turns dispatch off, handovers included. Otherwise a session can hand its work over at any depth.",
    ),
    doc(
        "dispatch.max_sessions",
        "integer",
        "Maximum dispatched sessions that exist at once, across all dispatchers. Human-started sessions are not counted. One that took over from a dispatched session is.",
    ),
    // Remote
    doc("remote", "object", "Multi-machine identity and transport (Settings → Machines)."),
    doc("remote.machine_name", "string | null", "Name paired machines see. `null` means the computer name."),
    doc("remote.relay_url", "string | null", "Self-hosted `iroh-relay` URL. `null` means n0's public relays."),
    doc(
        "remote.allow_connections",
        "bool",
        "Allow paired machines to connect. Off until the first pairing turns it on.",
    ),
    doc(
        "remote.projects_folder",
        "path | null",
        "Where projects that a paired machine adds here are cloned to. `null` means `~/Projects`.",
    ),
];

/// Every field of a project's `allele.json`. Every field is optional.
pub(crate) const PROJECT_CONFIG: &[SettingDoc] = &[
    doc(
        "terminals",
        "object[]",
        "Drawer terminals opened when a session is created.",
    ),
    doc("terminals[].label", "string", "Drawer tab label."),
    doc(
        "terminals[].command",
        "string",
        "Command run in the tab. `{{unique_port}}` and `{{folder}}` are substituted.",
    ),
    doc("preview", "object", "The session's preview page."),
    doc(
        "preview.url",
        "string",
        "URL opened for the session (browser integration). Supports the same substitution.",
    ),
    doc(
        "agent",
        "string",
        "Agent id (from `settings.json` `agents[].id`) for this project's sessions.",
    ),
    doc(
        "startup",
        "string",
        "One-shot command run before the terminals start. Empty means absent.",
    ),
    doc(
        "shutdown",
        "string",
        "One-shot command run when a session is discarded.",
    ),
    doc(
        "ready",
        "string",
        "Command that says whether a Mac can work on the project: exit code 0, or a last line of output with the reason. Runs in the source checkout, relative to it, for at most 60 seconds.",
    ),
    doc(
        "env",
        "object<string, string>",
        "Environment variables for every process a session spawns.",
    ),
    doc(
        "path_prepend",
        "string[]",
        "Directories pushed onto the front of `PATH`, in order.",
    ),
];

// ── Paths ─────────────────────────────────────────────────────────

/// The resolved locations the guide names. Passed in rather than read from
/// `crate::paths`, so a sandboxed root (`ALLELE_HOME`) gets a guide naming its
/// own files, and tests can render against fixed paths.
pub(crate) struct GuidePaths {
    pub allele_dir: PathBuf,
    pub settings_file: PathBuf,
}

impl GuidePaths {
    fn from_runtime() -> Option<Self> {
        Some(Self {
            allele_dir: crate::paths::allele_dir()?,
            settings_file: crate::paths::settings_file()?,
        })
    }

    fn in_dir(&self, name: &str) -> String {
        self.allele_dir.join(name).display().to_string()
    }
}

// ── Rendering ─────────────────────────────────────────────────────

/// Render the guide. Pure and deterministic: the same build and the same
/// paths always produce byte-identical output, which is what lets
/// [`write_if_changed`] leave the file alone across launches.
pub(crate) fn render(paths: &GuidePaths) -> String {
    let mut out = String::new();
    let settings = paths.settings_file.display();
    let keymap = paths.in_dir("keymap.json");

    let _ = writeln!(
        out,
        "# Allele — guide for agents\n\n\
         <!-- Generated by Allele {version} on every launch. Do not edit: changes are overwritten. -->\n\n\
         Allele is a macOS session manager for Claude Code. This file tells an agent \
         how to configure it correctly instead of guessing: which files it reads, \
         every setting, every command and its keys, and the MCP tools. It is generated from \
         Allele's own code, so it matches the installed version ({version}).\n",
        version = env!("CARGO_PKG_VERSION"),
    );

    // Files
    out.push_str("## Files\n\n### Safe for an agent to edit\n\n");
    out.push_str("| Path | What | When it takes effect |\n|---|---|---|\n");
    let _ = writeln!(
        out,
        "| `{settings}` | User settings (see [Settings](#settings)). Its `projects` list is the all-projects window's, not a workspace's: adding or removing a project here never adds it to or removes it from a workspace. To change which projects a workspace has, or a project's settings in a workspace, see `workspace.toml` below. | As soon as the file is saved: the running app reloads it. Save the whole file in one write. Changing a project's `source_path`, or removing a project, applies only while that project has no sessions; otherwise Allele keeps it and logs why. An edit to an existing project's `name` or `settings` also reaches each open workspace whose entry for it has the same `id`. |"
    );
    let _ = writeln!(
        out,
        "| `{}` | A workspace: its `name`, `colour`, `[settings]` layer and its projects, one `[[project]]` entry each with that project's own `[project.settings]`. The place to change which projects a workspace has, or a project's settings in that workspace; the Settings window (⌘,) does the same while it is open. Keep every entry's `id`: its sessions point at it. | Edit it only while that workspace is not open: an open workspace window writes its file from memory on its next save, undoing the edit. Takes effect when the workspace next opens. |",
        paths.in_dir("workspaces/<folder>/workspace.toml")
    );
    let _ = writeln!(
        out,
        "| `{keymap}` | Key binding overrides (see [Keymap](#keymap)). Create it if missing. | Next launch. |"
    );
    out.push_str("| `<project>/allele.json` | Per-project overrides, checked into the project (see [Project config](#project-config-allelejson)). | Next session created in that project. |\n");
    let _ = writeln!(
        out,
        "| `{}` | A project's `startup` / `shutdown` scripts. | Next session. |",
        paths.in_dir("projects/<name>/scripts/")
    );

    out.push_str("\n### Private to Allele — do not edit, move or delete\n\n");
    out.push_str("| Path | Why |\n|---|---|\n");
    let private: &[(&str, &str)] = &[
        ("state.json", "**Allele's private state** (sessions, archives, history). It is rewritten constantly while Allele runs; an edit is either lost or corrupts every session. Never touch it, or its `.bak` or `.unreadable-…` copies."),
        ("sessions/", "Session folders (APFS clones), one per session at `<project>/<short-id>`. Discard a session from the app or with `allele_sessions_discard`; never `rm` one."),
        ("trash/", "Discarded session folders; each is deleted with its archive after `archive_retention_days`."),
        ("peers.json", "Paired machines."),
        ("agents-off.json", "Paired machines whose agents are not let in."),
        ("placed.json", "Which sessions agents here started on a paired Mac."),
        ("decisions.json", "Questions sessions posted for the developer, and the answers. Use the `allele_decisions_*` tools below, not this file."),
        ("sync-ledger.json", "Session-sync bookkeeping."),
        ("hooks.json", "Claude Code hook settings; rewritten on every launch."),
        ("bin/", "Hook receiver scripts; rewritten on every launch."),
        ("events/", "Hook event inbox."),
        ("control.sock", "The MCP control socket. Use the MCP tools below, not the socket."),
        ("attachments/", "Files attached to composed messages."),
        ("crash/", "Crash reports."),
        ("diagnostics/", "Diagnostic captures."),
        ("debug/", "Debug captures."),
        ("AGENTS.md", "This file. Generated; edits are overwritten."),
    ];
    for (name, why) in private {
        let _ = writeln!(out, "| `{}` | {why} |", paths.in_dir(name));
    }

    // Settings
    let defaults = serde_json::to_value(Settings::default()).unwrap_or(Value::Null);
    let _ = writeln!(
        out,
        "\n## Settings\n\nFile: `{settings}`. JSON. Every field is optional; a missing field takes \
         its default. Unknown fields are ignored. Keys are dotted paths; `[]` marks an \
         array element. Most of these are also editable in the Settings window (⌘,).\n"
    );
    out.push_str("| Key | Type | Default | What it does |\n|---|---|---|---|\n");
    for s in SETTINGS {
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} |",
            s.key,
            cell(s.ty),
            default_cell(&defaults, s.key, s.ty),
            cell(s.description)
        );
    }

    // Project config
    out.push_str(
        "\n## Project config (`allele.json`)\n\nAn optional `allele.json` at a project's root, \
         checked in so everyone who clones the repo gets it. When present it replaces the \
         project's orchestration in `settings.json` as a whole: `terminals`, `startup`, \
         `shutdown` and `preview` left out of it are absent, not inherited. `env`, \
         `path_prepend` and `ready` fall back to `settings.json` when empty. A malformed file is ignored \
         with a warning, and the project then counts as not ready.\n\n",
    );
    out.push_str("| Key | Type | What it does |\n|---|---|---|\n");
    for s in PROJECT_CONFIG {
        let _ = writeln!(
            out,
            "| `{}` | {} | {} |",
            s.key,
            cell(s.ty),
            cell(s.description)
        );
    }

    // Keymap
    let _ = writeln!(
        out,
        "\n## Keymap\n\nFile: `{keymap}` (create it if missing). A JSON array of \
         `{{\"context\": \"…\" | null, \"bindings\": {{ \"<keystroke>\": \"<command>\" }}}}`, where \
         `<command>` is a name from [Commands](#commands). \
         `//` line comments are allowed; block comments are not. Keystrokes use GPUI syntax \
         (`cmd-shift-p`, `alt-left`, `ctrl-cmd-space`). `context: null` binds app-wide; \
         `\"ComposeBar\"` and `\"TextInput\"` bind only while that input has focus.\n\n\
         Your entries are merged over the defaults per `(context, keystroke)`: binding a key \
         replaces the default at that key and leaves every other default alone. A malformed \
         file is ignored and the defaults apply. A binding to an unknown command name is \
         skipped and reported in a banner in the main window and in the log; the rest of the \
         file still applies.\n\nExample — move the command \
         palette to ⌘K and the scratch pad to ⌘⇧K:\n\n```json\n[\n  {{\n    \"context\": null,\n    \"bindings\": {{\n      \"cmd-k\": \"allele.open_command_palette\",\n      \"cmd-shift-k\": \"allele.open_scratch_pad\"\n    }}\n  }}\n]\n```\n"
    );

    out.push_str(
        "\n## Commands\n\nEvery action Allele can bind, show in a menu or run from the command \
         palette (⌘⇧P), by its stable name. Bind them in the keymap file above. Commands with a \
         context bind only while that input has focus. Agents cannot run commands directly; \
         they are for the keymap.\n\n",
    );
    out.push_str(
        "| Command | Context | Default keys | Title | What it does |\n|---|---|---|---|---|\n",
    );
    for command in crate::commands::COMMANDS {
        let keys = if command.default_keys.is_empty() {
            "—".to_string()
        } else {
            command
                .default_keys
                .iter()
                .map(|k| format!("`{k}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let title = if command.title == command.name {
            "—"
        } else {
            command.title
        };
        let _ = writeln!(
            out,
            "| `{}` | {} | {keys} | {} | {} |",
            command.name,
            command.context.unwrap_or("app-wide"),
            cell(title),
            cell(command.description)
        );
    }
    let aliases = crate::keymap::deprecated_aliases();
    if !aliases.is_empty() {
        out.push_str("\nDeprecated names, still accepted:\n\n");
        for (old, new) in aliases {
            let _ = writeln!(out, "- `{old}` → `{new}`");
        }
    }

    // MCP
    out.push_str(
        "\n## MCP tools\n\nAllele serves these tools to the sessions it starts (server name \
         `allele`). They are the supported way for an agent to list, create, inspect, interrupt \
         and discard sessions, and to ask the developer a question.\n",
    );
    if let Value::Array(tools) = crate::dispatch::mcp::tool_definitions() {
        for tool in &tools {
            let name = tool["name"].as_str().unwrap_or_default();
            let description = tool["description"].as_str().unwrap_or_default();
            let _ = writeln!(out, "\n### `{name}`\n\n{description}\n");
            let required: Vec<&str> = tool["inputSchema"]["required"]
                .as_array()
                .map(|r| r.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            match tool["inputSchema"]["properties"].as_object() {
                Some(props) if !props.is_empty() => {
                    out.push_str(
                        "| Argument | Type | Required | What it is |\n|---|---|---|---|\n",
                    );
                    for (arg, spec) in props {
                        let ty = match spec["enum"].as_array() {
                            Some(values) => values
                                .iter()
                                .filter_map(Value::as_str)
                                .map(|v| format!("`{v}`"))
                                .collect::<Vec<_>>()
                                .join(" \\| "),
                            None => spec["type"].as_str().unwrap_or("any").to_string(),
                        };
                        let _ = writeln!(
                            out,
                            "| `{arg}` | {ty} | {} | {} |",
                            if required.contains(&arg.as_str()) {
                                "yes"
                            } else {
                                "no"
                            },
                            cell(spec["description"].as_str().unwrap_or_default())
                        );
                    }
                }
                _ => out.push_str("No arguments.\n"),
            }
        }
    }
    out
}

/// Escape a value for a Markdown table cell.
fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// The default for `key`, read from `Settings::default()` so the guide can
/// never drift from the code. Keys under an array element have no single
/// default.
fn default_cell(defaults: &Value, key: &str, ty: &str) -> String {
    if key.contains("[]") {
        return "—".to_string();
    }
    let pointer = format!("/{}", key.replace('.', "/"));
    match defaults.pointer(&pointer) {
        // Absent from the serialized defaults: an empty collection skipped
        // by `skip_serializing_if`, or a field that is read but never written.
        None if ty.ends_with("[]") => "`[]`".to_string(),
        None => "unset".to_string(),
        Some(Value::Object(map)) if !map.is_empty() => "see below".to_string(),
        Some(value) => format!("`{}`", cell(&value.to_string())),
    }
}

// ── Writing ───────────────────────────────────────────────────────

/// Write `content` to `path` unless the file already holds exactly that.
/// Returns whether it wrote. Leaving an unchanged file alone keeps its
/// modified time stable, so nothing watching `~/.allele` sees churn on every
/// launch. The write itself is temp + rename, so a reader never sees half a
/// guide.
pub(crate) fn write_if_changed(path: &Path, content: &str) -> io::Result<bool> {
    if std::fs::read(path).ok().as_deref() == Some(content.as_bytes()) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

/// Write the guide for this instance's data root. Called once at launch.
/// Failure is logged and swallowed: a missing guide must never stop Allele.
pub fn install() {
    let (Some(paths), Some(file)) = (
        GuidePaths::from_runtime(),
        crate::paths::agents_guide_file(),
    ) else {
        return;
    };
    match write_if_changed(&file, &render(&paths)) {
        Ok(true) => info!("agent guide: wrote {}", file.display()),
        Ok(false) => {}
        Err(e) => warn!("agent guide: failed to write {}: {e}", file.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use std::collections::BTreeSet;

    /// The field names a `#[derive(Deserialize)]` struct accepts, read from
    /// the derive itself (see [`crate::workspace::resolve::fields_of`]).
    fn serde_fields<T: DeserializeOwned>() -> &'static [&'static str] {
        let fields = crate::workspace::resolve::fields_of::<T>();
        assert!(
            !fields.is_empty(),
            "type must derive Deserialize as a struct"
        );
        fields
    }

    /// Every serde struct reachable from `settings.json`, with the key prefix
    /// its fields sit under. A new nested struct must be added here — the
    /// `every_nested_settings_object_is_walked` test enforces that.
    fn settings_structs() -> Vec<(&'static str, &'static [&'static str])> {
        use crate::config::TerminalCfg;
        use crate::dispatch::admission::DispatchLimits;
        use crate::naming::{NamingConfig, NamingModelConfig};
        use crate::settings::{
            AgentConfig, ProjectSave, ProjectSettings, RemoteSettings, SyncSettings,
        };
        vec![
            ("", serde_fields::<Settings>()),
            ("projects[].", serde_fields::<ProjectSave>()),
            ("projects[].settings.", serde_fields::<ProjectSettings>()),
            (
                "projects[].settings.terminals[].",
                serde_fields::<TerminalCfg>(),
            ),
            ("agents[].", serde_fields::<AgentConfig>()),
            ("naming.", serde_fields::<NamingConfig>()),
            ("naming.claude.", serde_fields::<NamingModelConfig>()),
            ("naming.opencode.", serde_fields::<NamingModelConfig>()),
            ("sync.", serde_fields::<SyncSettings>()),
            ("dispatch.", serde_fields::<DispatchLimits>()),
            ("remote.", serde_fields::<RemoteSettings>()),
        ]
    }

    fn project_config_structs() -> Vec<(&'static str, &'static [&'static str])> {
        use crate::config::{PreviewCfg, ProjectConfig, TerminalCfg};
        vec![
            ("", serde_fields::<ProjectConfig>()),
            ("terminals[].", serde_fields::<TerminalCfg>()),
            ("preview.", serde_fields::<PreviewCfg>()),
        ]
    }

    fn keys_in_code(structs: Vec<(&'static str, &'static [&'static str])>) -> BTreeSet<String> {
        structs
            .into_iter()
            .flat_map(|(prefix, fields)| fields.iter().map(move |f| format!("{prefix}{f}")))
            .collect()
    }

    fn keys_in_docs(docs: &[SettingDoc]) -> BTreeSet<String> {
        docs.iter().map(|d| d.key.to_string()).collect()
    }

    fn sample_paths() -> GuidePaths {
        GuidePaths {
            allele_dir: PathBuf::from("/Users/agent/.allele"),
            settings_file: PathBuf::from("/Users/agent/.config/allele/settings.json"),
        }
    }

    #[test]
    fn every_setting_in_code_is_documented() {
        let missing: Vec<_> = keys_in_code(settings_structs())
            .difference(&keys_in_docs(SETTINGS))
            .cloned()
            .collect();
        assert!(
            missing.is_empty(),
            "settings.json fields with no row in agent_guide::SETTINGS: {missing:?}"
        );
    }

    #[test]
    fn every_documented_setting_exists_in_code() {
        let stale: Vec<_> = keys_in_docs(SETTINGS)
            .difference(&keys_in_code(settings_structs()))
            .cloned()
            .collect();
        assert!(
            stale.is_empty(),
            "documented settings that no longer exist: {stale:?}"
        );
    }

    #[test]
    fn every_project_config_field_is_documented_and_exists() {
        let code = keys_in_code(project_config_structs());
        let docs = keys_in_docs(PROJECT_CONFIG);
        assert_eq!(
            code, docs,
            "allele.json fields and agent_guide::PROJECT_CONFIG differ"
        );
    }

    /// Guards the walk itself: a new nested settings struct whose fields the
    /// tests above never look at would let its settings go undocumented.
    #[test]
    fn every_nested_settings_object_is_walked() {
        let defaults = serde_json::to_value(Settings::default()).unwrap();
        let walked: BTreeSet<String> = settings_structs()
            .into_iter()
            .map(|(prefix, _)| prefix.trim_end_matches('.').to_string())
            .collect();
        for (key, value) in defaults.as_object().unwrap() {
            if matches!(value, Value::Object(map) if !map.is_empty()) {
                assert!(
                    walked.contains(key),
                    "`{key}` is a nested struct; add it to settings_structs()"
                );
            }
        }
    }

    #[test]
    fn rendered_guide_names_every_setting() {
        let guide = render(&sample_paths());
        for s in SETTINGS.iter().chain(PROJECT_CONFIG) {
            assert!(
                guide.contains(&format!("| `{}` |", s.key)),
                "guide is missing `{}`",
                s.key
            );
        }
    }

    /// Acceptance (DEV-1264): the guide lists every command in the table.
    #[test]
    fn rendered_guide_names_every_command() {
        let guide = render(&sample_paths());
        for command in crate::commands::COMMANDS {
            assert!(
                guide.contains(&format!("| `{}` |", command.name)),
                "guide is missing command `{}`",
                command.name
            );
        }
    }

    #[test]
    fn rendered_guide_names_every_mcp_tool() {
        let guide = render(&sample_paths());
        let tools = crate::dispatch::mcp::tool_definitions();
        for tool in tools.as_array().unwrap() {
            let name = tool["name"].as_str().unwrap();
            assert!(
                guide.contains(&format!("### `{name}`")),
                "guide is missing tool `{name}`"
            );
        }
    }

    #[test]
    fn guide_names_state_json_as_off_limits() {
        let guide = render(&sample_paths());
        let private = guide
            .split("### Private to Allele")
            .nth(1)
            .expect("guide has a private-files section");
        let private = private.split("\n## ").next().unwrap();
        assert!(
            private.contains("`/Users/agent/.allele/state.json`"),
            "state.json must be listed under the private files"
        );
        let editable = guide
            .split("### Safe for an agent to edit")
            .nth(1)
            .unwrap()
            .split("### Private to Allele")
            .next()
            .unwrap();
        assert!(
            !editable.contains("state.json"),
            "state.json must not be listed as editable"
        );
    }

    #[test]
    fn guide_says_settings_json_does_not_set_workspace_membership() {
        let guide = render(&sample_paths());
        assert!(guide.contains("never adds it to or removes it from a workspace"));
        assert!(guide.contains("workspaces/<folder>/workspace.toml"));
        assert!(guide.contains("Edit it only while that workspace is not open"));
    }

    #[test]
    fn guide_uses_the_given_paths() {
        let guide = render(&sample_paths());
        assert!(guide.contains("`/Users/agent/.config/allele/settings.json`"));
        assert!(guide.contains("`/Users/agent/.allele/keymap.json`"));
    }

    #[test]
    fn render_is_deterministic() {
        assert_eq!(render(&sample_paths()), render(&sample_paths()));
    }

    #[test]
    fn defaults_come_from_code() {
        let guide = render(&sample_paths());
        assert!(
            guide.contains("| `sidebar_width` | number | `240.0` |"),
            "{guide}"
        );
        assert!(guide.contains("| `dispatch.max_sessions` | integer | `20` |"));
        assert!(guide.contains("| `sidebar_collapsed_projects` | string[] | `[]` |"));
        assert!(guide.contains("| `naming.claude.api_base` | string \\| null | unset |"));
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("allele-agent-guide-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        dir
    }

    /// Acceptance: a first launch writes the file.
    #[test]
    fn first_write_creates_the_file() {
        let dir = temp_dir("create");
        let file = dir.join("AGENTS.md");
        let content = render(&sample_paths());
        assert!(write_if_changed(&file, &content).unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), content);
        assert!(
            !file.with_extension("md.tmp").exists(),
            "temp file left behind"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Acceptance: launching again with nothing changed leaves the modified
    /// time alone.
    #[test]
    fn unchanged_content_leaves_mtime_alone() {
        let dir = temp_dir("mtime");
        let file = dir.join("AGENTS.md");
        let content = render(&sample_paths());
        write_if_changed(&file, &content).unwrap();
        let before = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(
            !write_if_changed(&file, &content).unwrap(),
            "rewrote unchanged guide"
        );
        let after = std::fs::metadata(&file).unwrap().modified().unwrap();
        assert_eq!(before, after);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn changed_content_is_rewritten() {
        let dir = temp_dir("change");
        let file = dir.join("AGENTS.md");
        write_if_changed(&file, "old").unwrap();
        assert!(write_if_changed(&file, "new").unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        std::fs::remove_dir_all(&dir).ok();
    }
}
