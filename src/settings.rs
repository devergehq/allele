use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use tracing::warn;

use crate::config::TerminalCfg;
use crate::dispatch::admission::DispatchLimits;
use crate::naming::NamingConfig;
use crate::shell_env::ShellEnvMode;

/// Which built-in adapter drives an agent's command building. `Generic`
/// is used for custom user-added entries that just run a binary with the
/// configured extra args.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    Claude,
    Opencode,
    #[default]
    Generic,
}

/// One entry in the user's configured coding-agent list. Paths are
/// optional so an entry can represent "agent type I know about, but
/// not installed on this machine" — the settings UI shows an empty
/// override slot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Stable id — referenced by `Session.agent_id` and by
    /// `allele.json`'s `"agent"` override field.
    pub id: String,
    #[serde(default)]
    pub kind: AgentKind,
    #[serde(default)]
    pub display_name: String,
    /// Absolute path to the binary. `None` means "not detected" for
    /// built-in kinds, or "not yet configured" for generic entries.
    #[serde(default)]
    pub path: Option<String>,
    /// Extra command-line arguments appended to the ones the adapter
    /// builds (e.g. `--dangerously-skip-permissions` for Claude).
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Per-project settings that govern clone and sync behaviour.
///
/// Every field has a serde default matching the pre-settings-era behaviour,
/// so existing `settings.json` files deserialise without error.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectSettings {
    /// This project's base branch (e.g. `"develop"`): where new sessions start
    /// and what their work is judged against. `None` inherits the workspace's,
    /// then Allele's ([`Settings::git_base_branch`]); set nowhere, it is
    /// detected from `refs/remotes/<remote>/HEAD`, or left unset. Never
    /// guessed (DEV-1510). See [`crate::repo_prefs`].
    #[serde(default)]
    pub default_branch: Option<String>,

    /// This project's remote for fetch, rebase and sync identity. `None`
    /// inherits the workspace's, then Allele's ([`Settings::git_remote`]); set
    /// nowhere, the repo's only remote is used, and a repo with several shows
    /// "Choose a remote" (DEV-1510). See [`crate::repo_prefs`].
    #[serde(default)]
    pub remote: Option<String>,

    // --- session orchestration -----------------------------------------------
    /// Drawer terminals spawned when a session is created. Each entry
    /// becomes a tab in the bottom drawer with the given label and
    /// command. `{{unique_port}}` and `{{folder}}` are substituted.
    #[serde(default)]
    pub terminals: Vec<TerminalCfg>,

    /// One-shot command run before terminals are spawned. Must complete
    /// before the session materialises. Supports `{{unique_port}}` and
    /// `{{folder}}` substitution. Relative paths resolve against
    /// `~/.allele/projects/{project-name}/scripts/`.
    #[serde(default)]
    pub startup: Option<String>,

    /// One-shot command run when the session is discarded. Relative
    /// paths resolve the same way as `startup`.
    #[serde(default)]
    pub shutdown: Option<String>,

    /// Command that says whether this Mac can work on the project (DEV-2031):
    /// exit code 0, or a last line of output with the reason. Runs in the
    /// source copy. Relative paths resolve the same way as `startup`; one set
    /// in `allele.json` wins. See [`crate::ready`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<String>,

    // --- session environment -------------------------------------------------
    /// Literal environment variables exported into every process this
    /// project's sessions spawn: the agent PTY, drawer terminals, and the
    /// `startup`/`shutdown` commands. Values support `{{unique_port}}` and
    /// `{{folder}}` substitution. `BTreeMap` so the order is stable across
    /// writes and a settings.json diff stays readable.
    #[serde(default)]
    pub env: BTreeMap<String, String>,

    /// Directories pushed onto the FRONT of `PATH`, in declared order.
    /// Separate from `env` because a map value can only *replace* PATH,
    /// while what a project actually needs is to take precedence over the
    /// machine default — pinning a toolchain (say `php@8.3`) without any
    /// global switch. Same substitution as `env`.
    ///
    /// Caveat worth knowing: drawer terminals run the user's rc files after
    /// this environment is set, so an rc line that unconditionally prepends
    /// to PATH still outranks these. The tool must not also sit on a
    /// globally-linked path, and a machine-wide default in a shell rc belongs
    /// at the END of PATH rather than the front — see "Keep the machine-wide
    /// default at the END of PATH" in docs/projects-and-sessions.md. See
    /// DEV-485.
    #[serde(default)]
    pub path_prepend: Vec<String>,

    // --- workspace cleanup ---------------------------------------------------
    /// Extra paths, relative to a session's clone, that this project adds to
    /// the global `session_cleanup_paths` (e.g. a 13 GB `build/`). They are
    /// removed at the same points as the global list: right after cloning,
    /// and from the trash entry when a discarded workspace moves to trash.
    /// Restore never reads from trash, so stripping rebuildable output there
    /// costs nothing (DEV-1473). See [`ProjectSettings::cleanup_paths`].
    #[serde(default)]
    pub session_cleanup_paths: Vec<String>,

    // --- overrides of Allele-wide settings (DEV-1505) --------------------------
    // `None` inherits the workspace's value, then Allele's. Resolve them with
    // `crate::workspace::resolve::Resolution`, which says where each value
    // came from; never read them as the effective value directly.
    /// This project's *Run git pull before creating a session*. See
    /// [`Settings::git_pull_before_new_session`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_pull_before_new_session: Option<bool>,

    /// Hours before this project's idle sessions fade (DEV-1260). See
    /// [`Settings::rest_after_hours`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest_after_hours: Option<u64>,

    /// Days this project's archives are kept. Safe per project because each
    /// archive keeps its own clock (DEV-1472). See
    /// [`Settings::archive_retention_days`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_retention_days: Option<u64>,
}

impl ProjectSettings {
    /// Whether to `git pull` before cloning a session of this project:
    /// its own choice, else Allele's (DEV-1505). No workspace layer yet —
    /// windows open none until DEV-1506, which passes it in.
    pub fn pull_before_new_session(&self, allele: &Settings) -> bool {
        crate::workspace::resolve::Resolution::for_project(allele, self)
            .get_as("git_pull_before_new_session")
            .map_or(allele.git_pull_before_new_session, |r| r.value)
    }

    /// Days this project's archives are kept: its own choice, else Allele's
    /// (DEV-1505). See [`Self::pull_before_new_session`] on the workspace.
    pub fn archive_retention_days(&self, allele: &Settings) -> u64 {
        crate::workspace::resolve::Resolution::for_project(allele, self)
            .get_as("archive_retention_days")
            .map_or(allele.archive_retention_days, |r| r.value)
    }

    /// How long this project's sessions idle before they fade and are judged
    /// for rest: its own `rest_after_hours`, else `allele`'s (DEV-1506).
    /// `allele` is the window's settings, its workspace's layer included.
    ///
    /// The sidebar asks several times per project on every redraw, so this
    /// builds no `Resolution`: that was a third of each redraw (DEV-2081). A
    /// test holds it to the same answer.
    pub fn rest_after(&self, allele: &Settings) -> std::time::Duration {
        let hours = self.rest_after_hours.unwrap_or(allele.rest_after_hours);
        std::time::Duration::from_secs(hours.saturating_mul(60 * 60))
    }

    /// The cleanup list for this project's sessions: the `global`
    /// `session_cleanup_paths` followed by this project's own, trimmed, with
    /// blanks and duplicates dropped. Global entries keep their order and come
    /// first, so adding a project list never reorders what already ran.
    pub fn cleanup_paths(&self, global: &[String]) -> Vec<String> {
        merge_cleanup_paths(global, &self.session_cleanup_paths)
    }
}

/// Merge two cleanup lists (DEV-1473). See [`ProjectSettings::cleanup_paths`].
pub fn merge_cleanup_paths(global: &[String], project: &[String]) -> Vec<String> {
    let mut merged: Vec<String> = Vec::with_capacity(global.len() + project.len());
    for raw in global.iter().chain(project) {
        let path = raw.trim().trim_end_matches('/');
        if path.is_empty() || merged.iter().any(|p| p == path) {
            continue;
        }
        merged.push(path.to_string());
    }
    merged
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSave {
    pub id: String,
    pub name: String,
    pub source_path: PathBuf,
    #[serde(default)]
    pub settings: ProjectSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f32,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default)]
    pub window_x: Option<f32>,
    #[serde(default)]
    pub window_y: Option<f32>,
    #[serde(default)]
    pub window_width: Option<f32>,
    #[serde(default)]
    pub window_height: Option<f32>,
    #[serde(default)]
    pub projects: Vec<ProjectSave>,

    // --- sidebar visibility -----------------------------------------------------
    #[serde(default = "default_true")]
    pub sidebar_visible: bool,

    // --- drawer terminal ------------------------------------------------------
    #[serde(default = "default_drawer_height")]
    pub drawer_height: f32,
    #[serde(default)]
    pub drawer_visible: bool,

    /// Minutes a session must sit unfocused before its drawer terminals are
    /// killed to reclaim memory (DEV-445). `0` — the default — disables
    /// parking entirely.
    ///
    /// Off by default deliberately. Parking kills real processes: a dev
    /// server, a queue worker, a bundler. The memory it buys back is only
    /// worth having on a machine that is actually short of it, and opting in
    /// is the user saying their fleet has outgrown their RAM. A destructive
    /// default that most users never asked for is how a session manager loses
    /// someone's afternoon.
    #[serde(default)]
    pub drawer_park_idle_mins: u64,

    /// Hours without activity before a session's row shows what closing it
    /// would lose and starts to fade (DEV-1260). `0` turns that off.
    #[serde(default = "default_rest_after_hours")]
    pub rest_after_hours: u64,

    // --- right sidebar --------------------------------------------------------
    #[serde(default)]
    pub right_sidebar_visible: bool,
    #[serde(default = "default_right_sidebar_width")]
    pub right_sidebar_width: f32,

    // --- attention routing -------------------------------------------------
    /// Play a sound when a session transitions to AwaitingInput.
    /// Default: ON (the maintainer's primary attention channel).
    #[serde(default = "default_true")]
    pub sound_on_awaiting_input: bool,
    /// Play a sound when a session transitions to ResponseReady.
    /// Default: OFF (fires every response turn — too noisy by default).
    #[serde(default)]
    pub sound_on_response_ready: bool,
    /// Fire a macOS notification on attention events.
    /// Default: OFF (the maintainer prefers sound over visual notifications).
    #[serde(default)]
    pub notifications_enabled: bool,
    /// What sounds and notifies for sessions a person started (DEV-1817).
    #[serde(default)]
    pub alert_own_sessions: AlertLevel,
    /// The same for sessions another session started. Their replies go to
    /// that session, so by default only a stuck one is heard.
    #[serde(default = "default_alert_dispatched_sessions")]
    pub alert_dispatched_sessions: AlertLevel,
    /// No sound or notification for the session being looked at.
    #[serde(default = "default_true")]
    pub alert_skip_visible_session: bool,
    /// Override the default AwaitingInput sound path.
    /// Default: `/System/Library/Sounds/Hero.aiff`.
    #[serde(default)]
    pub awaiting_input_sound_path: Option<String>,
    /// Override the default ResponseReady sound path.
    /// Default: `/System/Library/Sounds/Glass.aiff`.
    #[serde(default)]
    pub response_ready_sound_path: Option<String>,

    // --- editor --------------------------------------------------------------
    /// Command used for the Editor tab's "Open in External Editor" context
    /// menu. `None` falls back to `DEFAULT_EXTERNAL_EDITOR` (Sublime Text's
    /// `subl` CLI). The command is invoked as `<cmd> <path>` via the shell's
    /// PATH — either a bare binary name on PATH or a full executable path.
    #[serde(default)]
    pub external_editor_command: Option<String>,

    // --- session cleanup -----------------------------------------------------
    /// Paths (relative to the session clone root) to delete immediately after
    /// a clone is created. Catches stale runtime artifacts the parent left in
    /// the source tree — Overmind/Foreman sockets, server pid files, etc. —
    /// that would otherwise trip the child session when it tries to start
    /// those same processes. The same list is removed from a workspace when
    /// it is discarded into `~/.allele/trash`, so trash never holds
    /// rebuildable build output such as `target/` (DEV-1190). Users can add
    /// or remove entries via the Settings window.
    #[serde(default = "default_session_cleanup_paths")]
    pub session_cleanup_paths: Vec<String>,

    // --- browser integration -------------------------------------------------
    /// When true, Allele manages one tab in the user's running Google Chrome
    /// per session. Session switches activate the matching tab; session
    /// create/resume navigates the tab to the project's preview URL. Off by
    /// default because it talks to the user's real Chrome via AppleScript
    /// (Automation permission prompt on first use).
    #[serde(default)]
    pub browser_integration_enabled: bool,

    // --- base infrastructure -------------------------------------------------
    /// When true, Allele manages a global Traefik reverse proxy + shared
    /// `allele` Docker network for multi-session HTTPS routing. Brought up
    /// on launch and via the settings toggle. Off by default — opt-in, and
    /// requires Docker. See `src/base_infra`.
    #[serde(default)]
    pub base_infra_enabled: bool,

    // --- coding agents -------------------------------------------------------
    /// Configured coding agents. Empty on legacy settings files — seeded
    /// via `ensure_agents_seeded` on first load.
    #[serde(default)]
    pub agents: Vec<AgentConfig>,
    /// Id of the globally-default agent. `allele.json` can override this
    /// per project via its `"agent"` field.
    #[serde(default)]
    pub default_agent: Option<String>,

    /// Per-tool visibility override for the transcript's tool-activity rail
    /// (DEV-81), keyed by tool name (e.g. `"Bash"`). `true` forces the call
    /// collapsed into the rail, `false` forces it expanded; absent tools fall
    /// back to the routine/mutation classification default. Errors always
    /// auto-expand regardless.
    #[serde(default)]
    pub tool_visibility: std::collections::HashMap<String, bool>,

    /// When true, run `git pull` on each project's source root before
    /// creating a new session clone. Failures are logged but do not abort
    /// the session — the clone proceeds against whatever is on disk.
    #[serde(default)]
    pub git_pull_before_new_session: bool,

    /// The remote every project uses unless its workspace or its own entry
    /// sets one. `None` — the default — detects it per repo: the repo's only
    /// remote, or "Choose a remote" when it has several (DEV-1510).
    #[serde(default)]
    pub git_remote: Option<String>,

    /// The base branch every project uses unless its workspace or its own
    /// entry sets one. `None` — the default — detects it per repo from
    /// `refs/remotes/<remote>/HEAD`, and leaves it unset when that is missing
    /// (DEV-1510).
    #[serde(default)]
    pub git_base_branch: Option<String>,

    /// When true, sessions in AwaitingInput or ResponseReady status are
    /// promoted to the top of their project's session list in the sidebar.
    #[serde(default = "default_true")]
    pub promote_attention_sessions: bool,

    /// When true, Allele holds a power assertion that prevents idle system
    /// sleep while any session is Running or AwaitingInput. The display still
    /// sleeps. Default: ON — a sleeping host stops every agent (DEV-1156).
    #[serde(default = "default_true")]
    pub keep_awake_while_working: bool,

    /// *Continue interrupted sessions after a restart* (DEV-1499). When a
    /// quit cut sessions off mid-task, the next launch prompts each one to
    /// carry on once it is back, rather than leaving it waiting for you. The
    /// ⌘Q banner can turn it off for one quit; Quit and update always
    /// continues. Default: ON.
    #[serde(default = "default_true")]
    pub continue_interrupted_sessions: bool,

    /// When true, Allele counts locally how long each main tab, the Changes
    /// panel and the Scratch Pad are visible while its window is focused, in
    /// `~/.allele/tab-usage.json`. Nothing leaves the machine. Default: ON —
    /// the counts exist to inform a week-long look at tab use (DEV-1265).
    #[serde(default = "default_true")]
    pub usage_counting_enabled: bool,

    /// Days an archived session is kept (DEV-1472). After this, its archive
    /// ref, its row in the Archives list and its trash entry are deleted
    /// together; trash entries with no archive go at the same age. Values
    /// below 1 are read as 1. Default: 14.
    #[serde(default = "default_archive_retention_days")]
    pub archive_retention_days: u64,

    /// Clean up what a discarded session leaves outside its workspace
    /// (DEV-1903): its cargo build folder at once, its scratch folder with its
    /// archive. Default: ON.
    #[serde(default = "default_true")]
    pub discard_cleans_up: bool,

    /// Further places with cargo build folders for the daily clean-up
    /// (DEV-1903). Where cargo builds now is found without this.
    #[serde(default)]
    pub build_folder_places: Vec<String>,

    /// When true, the sidebar shows only sessions with a live agent attached
    /// (see `SessionStatus::is_active`) and hides any project left with
    /// nothing to show. Suspended/Done sessions are hidden, not deleted —
    /// flicking the toggle off brings them straight back. Toggled from the
    /// sidebar header funnel button or ⌘⇧E. Persisted so the view survives
    /// a restart. See DEV-295.
    #[serde(default)]
    pub sidebar_active_only: bool,

    /// When true, the attention bar above the main tab strip is collapsed to
    /// its summary header — the count stays visible, the per-session rows do
    /// not. A user running twenty-odd sessions has an attention bar that eats
    /// the viewport; collapsing keeps the signal and gives back the space.
    /// Toggled by clicking the bar's own header. Persisted so the choice
    /// survives a restart. See DEV-525.
    #[serde(default)]
    pub attention_bar_collapsed: bool,

    /// Whether the Session tab shows its side panel (DEV-1914).
    #[serde(default = "default_true")]
    pub session_panel_visible: bool,

    /// Sidebar fold state (DEV-1235). Ids of local projects whose rows are
    /// folded under their header. Keyed by project id, so a rename or a
    /// reorder keeps the fold.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub sidebar_collapsed_projects: BTreeSet<String>,

    /// Paired hosts (by peer id) whose sessions from projects that are not in
    /// this window are listed under their MACHINES row (DEV-2029).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub sidebar_expanded_machines: BTreeSet<String>,

    /// Remote projects folded under their heading in the MACHINES section,
    /// keyed by [`crate::sidebar::machines::remote_project_key`] (DEV-1235).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub sidebar_collapsed_remote_projects: BTreeSet<String>,

    /// When true the MACHINES section sits above the local projects instead
    /// of below them (DEV-1235). Toggled from the section header.
    #[serde(default)]
    pub sidebar_machines_on_top: bool,

    /// Branch naming configuration — controls how session branches are named
    /// (LLM model, mode, per-platform settings).
    #[serde(default)]
    pub naming: NamingConfig,

    /// Cross-machine session sync configuration (DEV-188). Empty until the user
    /// configures a store.
    #[serde(default)]
    pub sync: SyncSettings,

    /// Admission limits for sessions started over the MCP control socket
    /// (DEV-600): how deep dispatch may nest and how many dispatched sessions
    /// may exist at once. Defaults to depth 1 and 20 sessions — see
    /// [`DispatchLimits`] for why, and for what raising them costs.
    ///
    /// No settings-window control, deliberately: this is an opt-in for people
    /// running orchestrators, and it should take an edit to `settings.json`
    /// rather than a stray click.
    #[serde(default)]
    pub dispatch: DispatchLimits,

    /// Multi-machine identity and transport (DEV-1159): this machine's name
    /// and the relay its endpoint uses. The machine's secret key is not here —
    /// it lives in the Keychain (`remote::identity`).
    #[serde(default)]
    pub remote: RemoteSettings,

    /// How much of the login shell's environment Allele loads at launch
    /// (DEV-1538). Read once; see [`crate::shell_env`].
    #[serde(default)]
    pub shell_env: ShellEnvMode,

    /// Env files loaded over it at launch, in order (DEV-1538). Paths only, so
    /// no secret is ever written to this file.
    #[serde(default, deserialize_with = "env_file_paths")]
    pub env_files: Vec<String>,
}

/// Read `env_files` without serde's own error, which quotes what it found. The
/// likely mistake is a `NAME=value` pasted here, and load errors are logged.
fn env_file_paths<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Vec::deserialize(d)
        .map_err(|_| serde::de::Error::custom("env_files must be a list of file paths"))
}

/// `shell_env` and `env_files`, read ahead of [`Settings::load`], which probes
/// for agent binaries and so needs the environment these two decide.
///
/// Says nothing about a file or a value it cannot use: `Settings::load` reads
/// the same file moments later, applies the same defaults and reports it.
pub fn shell_env_settings() -> (ShellEnvMode, Vec<String>) {
    Settings::path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|contents| shell_env_settings_in(&contents))
        .unwrap_or_default()
}

fn shell_env_settings_in(contents: &str) -> (ShellEnvMode, Vec<String>) {
    let json: serde_json::Value = serde_json::from_str(contents).unwrap_or_default();
    let mode = json
        .get("shell_env")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let files = json
        .get("env_files")
        .and_then(|v| v.as_array())
        .map(|files| {
            files
                .iter()
                .filter_map(|f| f.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    (mode, files)
}

/// Multi-machine settings, edited under *Settings → Machines*. Both fields are
/// `None` until the user sets them, so the defaults (the computer name, n0's
/// relays) keep tracking the OS and iroh rather than being frozen on first run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSettings {
    /// The name peers see. `None` or blank means the computer name — see
    /// `remote::resolve_machine_name`.
    #[serde(default)]
    pub machine_name: Option<String>,
    /// A self-hosted `iroh-relay` URL. `None` or blank means n0's public relays.
    #[serde(default)]
    pub relay_url: Option<String>,
    /// *Allow remote connections* (DEV-1160). Off until the first pairing
    /// turns it on; off means no paired machine can connect. Pairing itself
    /// still works while it is off.
    #[serde(default)]
    pub allow_connections: bool,
    /// Where projects that a paired Mac adds here are cloned to (DEV-2030).
    /// `None` means [`Self::DEFAULT_PROJECTS_FOLDER`] in the home folder, or
    /// in this Allele's own root when it runs in one. Only
    /// this Mac decides it; a request can't name a folder.
    #[serde(default)]
    pub projects_folder: Option<std::path::PathBuf>,
}

impl RemoteSettings {
    pub const DEFAULT_PROJECTS_FOLDER: &'static str = "Projects";

    /// The folder a person typed: blank for the default, `~` for the home
    /// folder. `Err` is why it can't be used.
    pub fn parse_projects_folder(
        typed: &str,
    ) -> std::result::Result<Option<std::path::PathBuf>, &'static str> {
        let typed = typed.trim();
        if typed.is_empty() {
            return Ok(None);
        }
        let folder = match typed.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => dirs::home_dir()
                .ok_or("there is no home folder")?
                .join(rest.trim_start_matches('/')),
            _ => std::path::PathBuf::from(typed),
        };
        folder
            .is_absolute()
            .then_some(Some(folder))
            .ok_or("Enter a full path, such as ~/Projects")
    }

    /// The folder in use. `None` when there is no home folder to put the
    /// default in.
    pub fn resolved_projects_folder(&self) -> Option<std::path::PathBuf> {
        self.projects_folder
            .clone()
            .or_else(|| Some(crate::paths::root()?.join(Self::DEFAULT_PROJECTS_FOLDER)))
    }
}

/// Session-sync store configuration. All plain strings — no credentials are
/// stored (auth is a profile name resolved from `~/.aws/credentials`); the only
/// secret is the encryption key, which lives in the Keychain. See
/// `Plans/SESSION-SYNC-PROPOSAL.md` §2.3.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncSettings {
    /// S3 bucket name (resolved at config time via the connection test).
    #[serde(default)]
    pub bucket: Option<String>,
    /// Bucket region (auto-resolved from the bucket, not hand-typed).
    #[serde(default)]
    pub region: Option<String>,
    /// Named AWS profile in `~/.aws/credentials` to resolve credentials from.
    #[serde(default)]
    pub profile: Option<String>,
    /// Custom endpoint for non-AWS S3-compatible targets (R2/MinIO/NAS).
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Stable per-device id used as `last_writer_device` in bundle headers.
    /// Generated once via [`SyncSettings::ensure_device_id`].
    #[serde(default)]
    pub device_id: Option<String>,
}

// Consumed by the sync push/pull flows + settings UI wiring (DEV-193/194/195),
// which land in later stacked branches.
#[allow(dead_code)]
impl SyncSettings {
    /// Return the device id, generating and storing one on first use. The
    /// caller is responsible for persisting settings afterward.
    pub fn ensure_device_id(&mut self) -> String {
        self.device_id
            .get_or_insert_with(|| uuid::Uuid::new_v4().to_string())
            .clone()
    }

    /// Whether the required S3 fields are all present.
    pub fn is_configured(&self) -> bool {
        self.bucket.is_some() && self.region.is_some() && self.profile.is_some()
    }
}

fn default_sidebar_width() -> f32 {
    240.0
}
fn default_font_size() -> f32 {
    13.0
}
fn default_drawer_height() -> f32 {
    200.0
}
fn default_right_sidebar_width() -> f32 {
    300.0
}
fn default_rest_after_hours() -> u64 {
    24
}

fn default_alert_dispatched_sessions() -> AlertLevel {
    AlertLevel::NeedsAnswer
}

fn default_true() -> bool {
    true
}

fn default_archive_retention_days() -> u64 {
    crate::archive_retention::DEFAULT_RETENTION_DAYS
}

/// Default list of stale runtime files to purge from a fresh session clone.
/// Paths deleted from each new session clone before the session starts.
///
/// Two categories:
/// - **Stale runtime files** — sockets, pid files that make daemons refuse
///   to start because they see a "running" instance from the parent tree.
/// - **Build caches** — framework output dirs whose contents are tied to
///   the original project's absolute path. Keeping them causes dev servers
///   to reconcile stale state, which can trigger massive memory consumption
///   (e.g. Turbopack recompiling against a stale `.next` cache).
///
/// `node_modules` is deliberately NOT included — it's read-heavy, rarely
/// modified, and expensive to reinstall. COW sharing gives it to us free.
fn default_session_cleanup_paths() -> Vec<String> {
    vec![
        // Runtime files
        ".overmind.sock".to_string(),
        ".foreman.sock".to_string(),
        "tmp/pids/server.pid".to_string(),
        // Build caches (path-dependent, cheap to rebuild)
        ".next".to_string(),
        ".nuxt".to_string(),
        ".turbo".to_string(),
        "target".to_string(),
    ]
}

/// Paths that should always be in cleanup_paths. Used by
/// `ensure_cleanup_paths_updated` to backfill existing settings.
const RECOMMENDED_CLEANUP_PATHS: &[&str] = &[".next", ".nuxt", ".turbo", "target"];

/// Built-in macOS sound for AwaitingInput. Used when the user hasn't set
/// a custom path in settings.json.
pub const DEFAULT_AWAITING_INPUT_SOUND: &str = "/System/Library/Sounds/Hero.aiff";
/// Built-in macOS sound for ResponseReady. Used when the user hasn't set
/// a custom path in settings.json.
pub const DEFAULT_RESPONSE_READY_SOUND: &str = "/System/Library/Sounds/Glass.aiff";

/// How much a group of sessions may interrupt (DEV-1817).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertLevel {
    #[default]
    Everything,
    /// A permission, a question or a plan to review.
    NeedsAnswer,
    Nothing,
}

impl AlertLevel {
    pub const ALL: [Self; 3] = [Self::Everything, Self::NeedsAnswer, Self::Nothing];

    pub fn label(self) -> &'static str {
        match self {
            Self::Everything => "Everything",
            Self::NeedsAnswer => "Needs an answer",
            Self::Nothing => "Nothing",
        }
    }
}

/// The attention settings *Settings → Alerts* edits (DEV-1511), moved
/// as one value so the pane replaces them together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertSettings {
    pub sound_on_awaiting_input: bool,
    pub sound_on_response_ready: bool,
    pub notifications_enabled: bool,
    /// For sessions a person started.
    pub own_sessions: AlertLevel,
    /// For sessions another session started.
    pub dispatched_sessions: AlertLevel,
    pub skip_visible_session: bool,
    /// `None` plays [`DEFAULT_AWAITING_INPUT_SOUND`].
    pub awaiting_input_sound_path: Option<String>,
    /// `None` plays [`DEFAULT_RESPONSE_READY_SOUND`].
    pub response_ready_sound_path: Option<String>,
}

impl AlertSettings {
    /// The alert settings as `settings` holds them.
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            sound_on_awaiting_input: settings.sound_on_awaiting_input,
            sound_on_response_ready: settings.sound_on_response_ready,
            notifications_enabled: settings.notifications_enabled,
            own_sessions: settings.alert_own_sessions,
            dispatched_sessions: settings.alert_dispatched_sessions,
            skip_visible_session: settings.alert_skip_visible_session,
            awaiting_input_sound_path: settings.awaiting_input_sound_path.clone(),
            response_ready_sound_path: settings.response_ready_sound_path.clone(),
        }
    }

    /// Write these into `settings`. A sound path equal to the built-in
    /// default is stored as `None`, so the file keeps saying "default".
    pub fn apply_to(self, settings: &mut Settings) {
        settings.sound_on_awaiting_input = self.sound_on_awaiting_input;
        settings.sound_on_response_ready = self.sound_on_response_ready;
        settings.notifications_enabled = self.notifications_enabled;
        settings.alert_own_sessions = self.own_sessions;
        settings.alert_dispatched_sessions = self.dispatched_sessions;
        settings.alert_skip_visible_session = self.skip_visible_session;
        settings.awaiting_input_sound_path =
            non_default_sound(self.awaiting_input_sound_path, DEFAULT_AWAITING_INPUT_SOUND);
        settings.response_ready_sound_path =
            non_default_sound(self.response_ready_sound_path, DEFAULT_RESPONSE_READY_SOUND);
    }

    /// The sound played when a session starts waiting for input.
    pub fn awaiting_input_sound(&self) -> &str {
        self.awaiting_input_sound_path
            .as_deref()
            .unwrap_or(DEFAULT_AWAITING_INPUT_SOUND)
    }

    /// The sound played when a reply is ready.
    pub fn response_ready_sound(&self) -> &str {
        self.response_ready_sound_path
            .as_deref()
            .unwrap_or(DEFAULT_RESPONSE_READY_SOUND)
    }
}

impl Default for AlertSettings {
    fn default() -> Self {
        Self::from_settings(&Settings::default())
    }
}

fn non_default_sound(path: Option<String>, default: &str) -> Option<String> {
    path.map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty() && p != default)
}

/// Default CLI used by "Open in External Editor". Sublime Text ships `subl`
/// on PATH when the user has installed the CLI helper.
pub const DEFAULT_EXTERNAL_EDITOR: &str = "subl";

/// Launch the user's configured external editor on `path`, optionally jumping
/// to `line[:col]`. The line/col spec is appended as `path:line` or
/// `path:line:col` — the format that `subl`, `code -g`, `mate`, `emacs +line`
/// (approximately), and most modern editors recognise.
///
/// `editor_command` is a whitespace-split invocation (e.g. `"code -g"`).
/// Empty or all-whitespace input is a no-op.
pub fn spawn_external_editor(
    editor_command: &str,
    path: &std::path::Path,
    line_col: Option<(u32, Option<u32>)>,
) {
    let trimmed = editor_command.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut parts = trimmed.split_whitespace();
    let program = match parts.next() {
        Some(p) => p,
        None => return,
    };
    let mut command = std::process::Command::new(program);
    for arg in parts {
        command.arg(arg);
    }
    let path_arg = match line_col {
        Some((line, Some(col))) => format!("{}:{}:{}", path.display(), line, col),
        Some((line, None)) => format!("{}:{}", path.display(), line),
        None => path.display().to_string(),
    };
    command.arg(path_arg);
    if let Err(e) = crate::proc::spawn_and_reap(command) {
        warn!("Failed to launch external editor '{}': {e}", trimmed);
    }
}

impl Settings {
    /// How long a session must sit unfocused before its drawer is parked, or
    /// `None` when parking is off (the default).
    pub fn drawer_park_idle(&self) -> Option<std::time::Duration> {
        (self.drawer_park_idle_mins > 0)
            .then(|| std::time::Duration::from_secs(self.drawer_park_idle_mins * 60))
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            drawer_park_idle_mins: 0,
            rest_after_hours: default_rest_after_hours(),
            sidebar_width: default_sidebar_width(),
            sidebar_visible: true,
            font_size: default_font_size(),
            window_x: None,
            window_y: None,
            window_width: None,
            window_height: None,
            projects: Vec::new(),
            drawer_height: default_drawer_height(),
            drawer_visible: false,
            right_sidebar_visible: false,
            right_sidebar_width: default_right_sidebar_width(),
            sound_on_awaiting_input: true,
            sound_on_response_ready: false,
            notifications_enabled: false,
            alert_own_sessions: AlertLevel::Everything,
            alert_dispatched_sessions: default_alert_dispatched_sessions(),
            alert_skip_visible_session: true,
            awaiting_input_sound_path: None,
            response_ready_sound_path: None,
            session_cleanup_paths: default_session_cleanup_paths(),
            external_editor_command: None,
            browser_integration_enabled: false,
            base_infra_enabled: false,
            agents: Vec::new(),
            default_agent: None,
            tool_visibility: std::collections::HashMap::new(),
            git_pull_before_new_session: false,
            git_remote: None,
            git_base_branch: None,
            promote_attention_sessions: true,
            keep_awake_while_working: true,
            continue_interrupted_sessions: true,
            usage_counting_enabled: true,
            archive_retention_days: default_archive_retention_days(),
            discard_cleans_up: true,
            build_folder_places: Vec::new(),
            sidebar_active_only: false,
            attention_bar_collapsed: false,
            session_panel_visible: true,
            sidebar_collapsed_projects: BTreeSet::new(),
            sidebar_expanded_machines: BTreeSet::new(),
            sidebar_collapsed_remote_projects: BTreeSet::new(),
            sidebar_machines_on_top: false,
            naming: NamingConfig::default(),
            sync: SyncSettings::default(),
            dispatch: DispatchLimits::default(),
            remote: RemoteSettings::default(),
            shell_env: ShellEnvMode::default(),
            env_files: Vec::new(),
        }
    }
}

impl Settings {
    /// Path to the settings file.
    pub fn path() -> Option<PathBuf> {
        crate::paths::settings_file()
    }

    /// Load settings from disk. Returns default if the file doesn't exist.
    ///
    /// A file that exists but does not parse is never silently replaced — see
    /// [`Settings::load_from`] (DEV-428).
    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            let mut s = Self::default();
            s.ensure_agents_seeded();
            return s;
        };
        let (mut s, problem) = Self::load_from(&path);
        if let Some(problem) = problem {
            let _ = LOAD_REPORT.set(problem.summary());
        }
        s.ensure_agents_seeded();
        s.ensure_cleanup_paths_updated();
        s
    }

    /// Read `path`, keeping as much of it as can be read.
    ///
    /// This used to be `from_str(..).unwrap_or_default()`: one bad value — a
    /// `"kind": "Generic"` where the parser wants `"generic"` — threw away the
    /// whole file, every registered project with it, and said nothing. The
    /// next save then wrote those defaults over the file (DEV-428).
    ///
    /// Now, when the file does not parse:
    /// - a value of the wrong type or an unknown variant costs that one value
    ///   its default, and a malformed project or agent entry costs that entry;
    ///   everything else is kept. JSON that is not JSON at all loads defaults.
    /// - the file is copied beside itself, as `settings.json.unreadable-<unix
    ///   seconds>`, before anything else can happen to it;
    /// - saves to `path` are refused for the rest of the run, so neither the
    ///   repaired settings nor the defaults are written over it — and a fix the
    ///   developer makes by hand while Allele runs is not clobbered either.
    ///
    /// Takes the path so tests can point it at a temp directory.
    pub fn load_from(path: &std::path::Path) -> (Self, Option<LoadProblem>) {
        let contents = match std::fs::read_to_string(path) {
            Ok(c) => c,
            // Missing is the first-run case. Unreadable for another reason
            // (permissions, not UTF-8) is not, and must not be saved over.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                remember(path, Known::Absent);
                return (Self::default(), None);
            }
            Err(e) => {
                let problem = unreadable(path, &e);
                tracing::error!("settings.json {} — running with defaults", problem.error);
                return (Self::default(), Some(problem));
            }
        };
        remember(path, Known::Bytes(contents.clone().into_bytes()));
        Self::from_contents(path, &contents)
    }

    /// Parse `contents`, read from `path`, as [`Settings::load_from`] does.
    ///
    /// A clean parse lifts a save block that an earlier bad read put on `path`:
    /// the file is fixed, so writing to it is safe again (DEV-1278).
    fn from_contents(path: &std::path::Path, contents: &str) -> (Self, Option<LoadProblem>) {
        let strict_error = match serde_json::from_str::<Self>(contents) {
            Ok(s) => {
                unblock_saves(path);
                return (s, None);
            }
            Err(e) => e,
        };
        // serde_json's error names the line and column.
        let mut problem = LoadProblem {
            error: strict_error.to_string(),
            dropped: Vec::new(),
            defaults: false,
            copy: None,
        };
        let settings = match serde_json::from_str::<serde_json::Value>(contents) {
            Ok(value) => match repair(value) {
                Ok((settings, dropped)) => {
                    problem.dropped = dropped;
                    settings
                }
                Err(()) => {
                    problem.defaults = true;
                    Self::default()
                }
            },
            Err(_) => {
                problem.defaults = true;
                Self::default()
            }
        };
        block_saves(path);
        // One copy per distinct bad file: reading the same bytes again says
        // nothing new, but a second bad edit made while Allele runs is a
        // different file, and is kept too (DEV-1278).
        if first_bad_read(path, contents) {
            problem.copy = keep_copy(path, contents);
        }
        tracing::error!(
            "settings.json did not parse ({}). {}. Dropped: [{}]. The file is left as it is{}, \
             and Allele will not save settings until it is fixed.",
            problem.error,
            if problem.defaults {
                "Running with defaults"
            } else {
                "Kept everything else"
            },
            problem.dropped.join("; "),
            problem
                .copy
                .as_ref()
                .map(|c| format!("; a copy is at {}", c.display()))
                .unwrap_or_default(),
        );
        (settings, Some(problem))
    }

    /// Append any recommended cleanup paths that are missing from the
    /// user's list. This backfills older settings files that predate the
    /// addition of build-cache cleanup (`.next`, `target/`, etc.).
    fn ensure_cleanup_paths_updated(&mut self) {
        for &path in RECOMMENDED_CLEANUP_PATHS {
            if !self.session_cleanup_paths.iter().any(|p| p == path) {
                self.session_cleanup_paths.push(path.to_string());
            }
        }
    }

    /// Populate the agents list (and a default id) on a fresh install or a
    /// legacy settings file that predates the feature. Runs filesystem
    /// probes via the `agents` module. Idempotent — skipped when the list
    /// already has entries.
    pub fn ensure_agents_seeded(&mut self) {
        if self.agents.is_empty() {
            self.agents = crate::agents::seed_agents();
        }
        if self.default_agent.is_none() {
            self.default_agent = self
                .agents
                .iter()
                .find(|a| a.enabled && a.path.is_some())
                .or_else(|| self.agents.first())
                .map(|a| a.id.clone());
        }
    }

    /// Save settings to disk. Silently fails on error (not critical).
    pub fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Err(e) = self.save_to(&path) {
            tracing::warn!("Failed to save settings.json: {e}");
        }
    }

    /// Atomically write these settings to `path`.
    ///
    /// Temp + rename, the same guarantee `PersistedState::save` gives: either
    /// the new settings are fully on disk or the old ones are untouched. This
    /// used to be a plain `fs::write` — truncate, then write — so a crash, a
    /// power loss or a full disk in between left the file truncated and the
    /// next launch loaded defaults. This file holds the project list, the
    /// agent configuration and the sync settings (DEV-623).
    ///
    /// Takes the path rather than resolving it, so the write can be exercised
    /// against a temp directory. `Self::path()` is the user's real config, and
    /// a test that wrote there would overwrite their settings.
    ///
    /// Refused when the file on disk is no longer what Allele last read or
    /// wrote there: something else edited it, so the values this save would
    /// write are older than that edit. The edit wins and the watcher reloads it
    /// (DEV-1278). The check and the rename are not one atomic step, so an edit
    /// landing in the instant between them is still lost.
    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        if saves_blocked(path) {
            return Err(std::io::Error::other(
                "settings.json could not be read, so it will not be overwritten (fix the file; \
                 Allele reloads it when it changes)",
            ));
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        // Held across the check and the write, so a reload comparing the file
        // with what Allele wrote never sees one without the other.
        let mut known = KNOWN.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(last) = known.get(path) {
            let on_disk = match std::fs::read(path) {
                Ok(bytes) => Some(bytes),
                // Deleted: nothing to protect, so the settings are written back.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            let changed = match (last, &on_disk) {
                (_, None) => false,
                (Known::Absent, Some(_)) => true,
                (Known::Bytes(b), Some(d)) => b != d,
            };
            if changed {
                return Err(std::io::Error::other(
                    "settings.json was changed outside Allele since Allele last read it; that \
                     edit wins and is being reloaded, so this save was dropped",
                ));
            }
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &json)?;
        std::fs::rename(&tmp, path)?;
        known.insert(path.to_path_buf(), Known::Bytes(json.into_bytes()));
        Ok(())
    }

    /// Re-read `path` after the watcher saw it change (DEV-1278).
    ///
    /// Uses the launch loader, so a bad value costs only itself and a bad file
    /// is copied aside and not saved over. Two things differ from launch. A
    /// file holding what Allele last read or wrote is [`Reload::Unchanged`]:
    /// that is Allele's own save. And a file with nothing usable in it keeps
    /// the running settings instead of replacing them with defaults, since an
    /// editor can leave a half-written file for a moment.
    ///
    /// Does not record the bytes as read. The caller does that with
    /// [`Settings::adopt`] once the values are applied, so a save made from the
    /// old values in between is still refused.
    pub fn reload_from(path: &std::path::Path) -> Reload {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Reload::Missing,
            Err(e) => return Reload::Unusable(unreadable(path, &e)),
        };
        let same = matches!(
            KNOWN.lock().unwrap_or_else(|p| p.into_inner()).get(path),
            Some(Known::Bytes(b)) if *b == bytes
        );
        // A blocked file that reads the same may be the one that was bad at
        // launch; parse it, so putting the old bytes back lifts the block.
        if same && !saves_blocked(path) {
            return Reload::Unchanged;
        }
        let contents = match String::from_utf8(bytes) {
            Ok(c) => c,
            Err(e) => {
                let e = std::io::Error::new(std::io::ErrorKind::InvalidData, e);
                return Reload::Unusable(unreadable(path, &e));
            }
        };
        let (mut settings, problem) = Self::from_contents(path, &contents);
        if let Some(problem) = problem.as_ref().filter(|p| p.defaults) {
            return Reload::Unusable(problem.clone());
        }
        settings.ensure_agents_seeded();
        settings.ensure_cleanup_paths_updated();
        Reload::Changed {
            settings: Box::new(settings),
            problem,
            bytes: contents.into_bytes(),
        }
    }

    /// Record `bytes` as what the running settings now reflect for `path`, so
    /// saves to it are allowed again and a reload of the same bytes is a no-op.
    pub fn adopt(path: &std::path::Path, bytes: Vec<u8>) {
        remember(path, Known::Bytes(bytes));
    }
}

/// What [`Settings::reload_from`] found.
#[derive(Debug)]
pub enum Reload {
    /// The file holds what Allele last read or wrote: its own save, or a touch.
    Unchanged,
    /// The file is gone, perhaps for a moment while an editor replaces it. The
    /// running settings are kept, and the next save writes them back.
    Missing,
    /// The file changed but nothing in it could be used. The running settings
    /// are kept, and saves to the file are refused until it is fixed.
    Unusable(LoadProblem),
    /// The file changed and loaded. `problem` is set when values were dropped
    /// to load it; saves are then refused, as at launch.
    Changed {
        settings: Box<Settings>,
        problem: Option<LoadProblem>,
        /// The bytes read, for [`Settings::adopt`] once the values are applied.
        bytes: Vec<u8>,
    },
}

/// What Allele last read from or wrote to a settings path. Kept per path, so
/// tests on temp files never see each other's.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Known {
    /// The file did not exist.
    Absent,
    Bytes(Vec<u8>),
}

static KNOWN: std::sync::Mutex<BTreeMap<PathBuf, Known>> = std::sync::Mutex::new(BTreeMap::new());

fn remember(path: &std::path::Path, known: Known) {
    KNOWN
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(path.to_path_buf(), known);
}

/// The report for a file that exists but cannot be read at all. Blocks saves.
fn unreadable(path: &std::path::Path, e: &std::io::Error) -> LoadProblem {
    block_saves(path);
    LoadProblem {
        error: format!("could not be read: {e}"),
        dropped: Vec::new(),
        defaults: true,
        copy: None,
    }
}

/// What went wrong reading `settings.json`, for the log and the startup notice.
#[derive(Debug, Clone)]
pub struct LoadProblem {
    /// The parser's own message, with the line and column it names.
    pub error: String,
    /// Each value that was dropped to let the rest load: its path in the file
    /// (`agents[0].kind`) and why.
    pub dropped: Vec<String>,
    /// Nothing could be kept; the app is running on defaults.
    pub defaults: bool,
    /// Where the untouched copy of the file was put, if it was.
    pub copy: Option<PathBuf>,
}

impl LoadProblem {
    /// One line for the main window's notice.
    pub fn summary(&self) -> String {
        let what = if self.defaults {
            format!(
                "settings.json could not be read ({}), so Allele is running with defaults",
                self.error
            )
        } else {
            let first = self.dropped.first().map(String::as_str).unwrap_or("");
            let more = match self.dropped.len() {
                0 | 1 => String::new(),
                n => format!(" and {} more", n - 1),
            };
            format!(
                "settings.json has a value Allele could not read ({first}{more}); it was ignored"
            )
        };
        format!(
            "Settings: {what}. Your file is unchanged and settings will not be saved until it is \
             fixed — Allele reloads it when it changes; see the log."
        )
    }
}

/// Set once by [`Settings::load`] when the real settings file did not parse;
/// read by the main window at startup (the same route as the keymap's).
static LOAD_REPORT: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The startup notice for a settings file that did not parse, if it did not.
pub(crate) fn load_report() -> Option<String> {
    LOAD_REPORT.get().cloned()
}

/// The notice text [`LoadProblem::summary`] starts with, so a reload that finds
/// the file fixed can clear a notice it raised and leave any other alone.
pub(crate) const NOTICE_PREFIX: &str = "Settings: ";

/// Paths whose file does not parse. Saving to them is refused until a read of
/// the file parses again. Keyed by path, not a single flag, so tests on temp
/// files cannot affect each other.
static BLOCKED: std::sync::Mutex<BTreeSet<PathBuf>> = std::sync::Mutex::new(BTreeSet::new());

/// Refuse saves to `path` until the file is read clean again.
fn block_saves(path: &std::path::Path) {
    BLOCKED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(path.to_path_buf());
}

fn unblock_saves(path: &std::path::Path) {
    let lifted = BLOCKED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(path);
    if lifted {
        tracing::info!("settings.json reads cleanly again; saving it is allowed");
    }
}

/// The last bad contents copied aside, per path.
static COPIED: std::sync::Mutex<BTreeMap<PathBuf, String>> = std::sync::Mutex::new(BTreeMap::new());

/// True when `contents` is not the bad file last copied aside for `path`.
fn first_bad_read(path: &std::path::Path, contents: &str) -> bool {
    let mut copied = COPIED.lock().unwrap_or_else(|p| p.into_inner());
    if copied.get(path).is_some_and(|c| c == contents) {
        return false;
    }
    copied.insert(path.to_path_buf(), contents.to_string());
    true
}

fn saves_blocked(path: &std::path::Path) -> bool {
    BLOCKED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(path)
}

/// Copy the unreadable file's bytes beside it. Never overwrites an existing
/// copy (`create_new`).
fn keep_copy(path: &std::path::Path, contents: &str) -> Option<PathBuf> {
    use std::io::Write;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let name = path.file_name()?.to_string_lossy().into_owned();
    // A second bad edit in the same second gets `-2`, not a refused copy.
    let mut last_error = None;
    for n in 1..=16u32 {
        let copy = if n == 1 {
            path.with_file_name(format!("{name}.unreadable-{secs}"))
        } else {
            path.with_file_name(format!("{name}.unreadable-{secs}-{n}"))
        };
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&copy)
            .and_then(|mut f| f.write_all(contents.as_bytes()));
        match written {
            Ok(()) => return Some(copy),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last_error = Some(e),
            Err(e) => {
                last_error = Some(e);
                break;
            }
        }
    }
    tracing::error!(
        "could not keep a copy of settings.json beside {}: {}",
        path.display(),
        last_error.map(|e| e.to_string()).unwrap_or_default()
    );
    None
}

/// How many values [`repair`] will drop before giving up on the file.
const MAX_DROPPED: usize = 32;

/// Deserialize `value`, dropping whatever the parser names until it loads.
///
/// `serde_path_to_error` gives the path of the failure. For a bad value
/// (`agents[0].kind`) that path is the value itself: removing it lets the field
/// take its default. For a missing required field the path is the entry that
/// lacks it (`projects[2]`): removing that drops the one entry. `Err` when the
/// failure is the document itself, or when too much would have to go.
fn repair(mut value: serde_json::Value) -> Result<(Settings, Vec<String>), ()> {
    use serde_path_to_error::Segment;
    let mut dropped = Vec::new();
    loop {
        let err = match serde_path_to_error::deserialize::<_, Settings>(&value) {
            Ok(s) => return Ok((s, dropped)),
            Err(e) => e,
        };
        if dropped.len() >= MAX_DROPPED {
            return Err(());
        }
        // Only map keys and array indices can be removed; stop the path at
        // anything else and remove the container there.
        let mut segments: Vec<&Segment> = Vec::new();
        for seg in err.path().iter() {
            match seg {
                Segment::Seq { .. } | Segment::Map { .. } => segments.push(seg),
                _ => break,
            }
        }
        let Some((last, parents)) = segments.split_last() else {
            return Err(());
        };
        let mut node = &mut value;
        for seg in parents {
            node = match seg {
                Segment::Seq { index } => node.get_mut(*index).ok_or(())?,
                Segment::Map { key } => node.get_mut(key.as_str()).ok_or(())?,
                _ => return Err(()),
            };
        }
        let removed = match (last, node) {
            (Segment::Seq { index }, serde_json::Value::Array(a)) if *index < a.len() => {
                a.remove(*index);
                true
            }
            (Segment::Map { key }, serde_json::Value::Object(o)) => o.remove(key).is_some(),
            _ => false,
        };
        if !removed {
            return Err(());
        }
        let shown: Vec<String> = segments
            .iter()
            .map(|s| match s {
                Segment::Seq { index } => format!("[{index}]"),
                Segment::Map { key } => format!(".{key}"),
                _ => String::new(),
            })
            .collect();
        let shown = shown.concat();
        dropped.push(format!(
            "{}: {}",
            shown.trim_start_matches('.'),
            err.inner()
        ));
    }
}

/// Add `key` to a fold set if it is absent, remove it if present. The one
/// toggle behind every sidebar fold (DEV-1235).
pub(crate) fn toggle_membership(set: &mut BTreeSet<String>, key: &str) {
    if !set.remove(key) {
        set.insert(key.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_settings_round_trip_through_settings() {
        let mut settings = Settings::default();
        let alerts = AlertSettings {
            sound_on_awaiting_input: false,
            sound_on_response_ready: true,
            notifications_enabled: true,
            own_sessions: AlertLevel::NeedsAnswer,
            dispatched_sessions: AlertLevel::Nothing,
            skip_visible_session: false,
            awaiting_input_sound_path: Some("/System/Library/Sounds/Ping.aiff".into()),
            response_ready_sound_path: None,
        };
        alerts.clone().apply_to(&mut settings);
        assert_eq!(AlertSettings::from_settings(&settings), alerts);
    }

    #[test]
    fn choosing_the_default_sound_stores_no_path() {
        let mut settings = Settings::default();
        AlertSettings {
            awaiting_input_sound_path: Some(DEFAULT_AWAITING_INPUT_SOUND.into()),
            response_ready_sound_path: Some("  ".into()),
            ..AlertSettings::default()
        }
        .apply_to(&mut settings);
        assert_eq!(settings.awaiting_input_sound_path, None);
        assert_eq!(settings.response_ready_sound_path, None);
    }

    #[test]
    fn default_alert_settings_match_the_settings_defaults() {
        let alerts = AlertSettings::default();
        assert!(alerts.sound_on_awaiting_input);
        assert!(!alerts.sound_on_response_ready);
        assert!(!alerts.notifications_enabled);
        assert_eq!(alerts.own_sessions, AlertLevel::Everything);
        assert_eq!(alerts.dispatched_sessions, AlertLevel::NeedsAnswer);
        assert!(alerts.skip_visible_session);
        assert_eq!(alerts.awaiting_input_sound(), DEFAULT_AWAITING_INPUT_SOUND);
        assert_eq!(alerts.response_ready_sound(), DEFAULT_RESPONSE_READY_SOUND);
    }

    #[test]
    fn project_settings_without_the_dev_1505_fields_still_load_and_stay_lean() {
        // A settings.json project entry written before DEV-1505.
        let old = r#"{"remote": "origin", "terminals": [], "env": {}}"#;
        let p: ProjectSettings = serde_json::from_str(old).unwrap();
        assert_eq!(p.git_pull_before_new_session, None);
        assert_eq!(p.rest_after_hours, None);
        assert_eq!(p.archive_retention_days, None);
        // Unset, they are not written, so settings.json does not grow nulls.
        let out = serde_json::to_string(&p).unwrap();
        assert!(!out.contains("rest_after_hours"), "{out}");
        assert!(!out.contains("git_pull_before_new_session"), "{out}");
    }

    #[test]
    fn a_project_overrides_pull_and_retention_and_otherwise_follows_allele() {
        let allele = Settings {
            git_pull_before_new_session: true,
            archive_retention_days: 14,
            ..Default::default()
        };
        let follows = ProjectSettings::default();
        assert!(follows.pull_before_new_session(&allele));
        assert_eq!(follows.archive_retention_days(&allele), 14);
        let own = ProjectSettings {
            git_pull_before_new_session: Some(false),
            archive_retention_days: Some(60),
            ..Default::default()
        };
        assert!(!own.pull_before_new_session(&allele));
        assert_eq!(own.archive_retention_days(&allele), 60);
    }

    /// The guarantee DEV-623 adds: a write never leaves a half-written file,
    /// and never leaves its temp file behind either.
    #[test]
    fn saving_is_atomic_and_leaves_no_temp_file() {
        let dir = std::env::temp_dir().join(format!("allele-settings-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let path = dir.join("settings.json");

        let settings = Settings::default();
        settings.save_to(&path).expect("write");

        let written = std::fs::read_to_string(&path).expect("readable");
        serde_json::from_str::<Settings>(&written).expect("parses back");
        assert!(
            !path.with_extension("json.tmp").exists(),
            "temp file left behind"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Replacing an existing file must not go through a truncated state that a
    /// reader could observe — the rename is what makes that true.
    #[test]
    fn saving_over_an_existing_file_replaces_it_whole() {
        let dir = std::env::temp_dir().join(format!("allele-settings-{}-over", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("settings.json");
        std::fs::write(&path, b"{ not valid json").expect("seed");

        Settings::default().save_to(&path).expect("write");

        let written = std::fs::read_to_string(&path).expect("readable");
        serde_json::from_str::<Settings>(&written).expect("parses back");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn default_includes_overmind_sock() {
        let s = Settings::default();
        assert!(s
            .session_cleanup_paths
            .iter()
            .any(|p| p == ".overmind.sock"));
    }

    #[test]
    fn legacy_settings_file_without_cleanup_paths_gets_defaults() {
        // A settings.json saved before this field existed — deserialization
        // must fill session_cleanup_paths via serde(default) rather than
        // failing or leaving it empty.
        let legacy = r#"{ "sidebar_width": 240.0, "font_size": 13.0 }"#;
        let s: Settings = serde_json::from_str(legacy).expect("should deserialize");
        assert_eq!(s.session_cleanup_paths, default_session_cleanup_paths());
    }

    #[test]
    fn explicit_empty_cleanup_list_is_preserved() {
        // If a user deletes every entry, we must respect that — don't silently
        // re-seed defaults on load.
        let json = r#"{ "session_cleanup_paths": [] }"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert!(s.session_cleanup_paths.is_empty());
    }

    #[test]
    fn attention_bar_defaults_to_expanded() {
        // The bar's value is that it is visible; a first run must show the
        // rows, not hide them behind a collapse the user never asked for.
        assert!(!Settings::default().attention_bar_collapsed);
        let legacy = r#"{ "sidebar_width": 240.0 }"#;
        let s: Settings = serde_json::from_str(legacy).expect("should deserialize");
        assert!(!s.attention_bar_collapsed);
    }

    #[test]
    fn sidebar_fold_state_defaults_to_everything_expanded() {
        let s = Settings::default();
        assert!(s.sidebar_collapsed_projects.is_empty());
        assert!(s.sidebar_expanded_machines.is_empty());
        assert!(s.sidebar_collapsed_remote_projects.is_empty());
        assert!(!s.sidebar_machines_on_top);
        // An old settings file with none of the keys loads the same way.
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert!(s.sidebar_collapsed_projects.is_empty());
        assert!(!s.sidebar_machines_on_top);
    }

    #[test]
    fn sidebar_fold_state_round_trips() {
        let mut s = Settings::default();
        s.sidebar_collapsed_projects.insert("p1".into());
        s.sidebar_expanded_machines.insert("peer".into());
        s.sidebar_collapsed_remote_projects
            .insert("peer/allele".into());
        s.sidebar_machines_on_top = true;
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(back.sidebar_collapsed_projects.contains("p1"));
        assert!(back.sidebar_expanded_machines.contains("peer"));
        assert!(back
            .sidebar_collapsed_remote_projects
            .contains("peer/allele"));
        assert!(back.sidebar_machines_on_top);
    }

    #[test]
    fn toggle_membership_adds_then_removes() {
        let mut set = BTreeSet::new();
        toggle_membership(&mut set, "a");
        assert!(set.contains("a"));
        toggle_membership(&mut set, "a");
        assert!(set.is_empty());
    }

    #[test]
    fn attention_bar_collapsed_round_trips() {
        // Collapsing is a persisted choice — it has to survive the write/read
        // cycle, or the bar springs back open on every restart.
        let json = r#"{ "attention_bar_collapsed": true }"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert!(s.attention_bar_collapsed);
        let round_tripped: Settings =
            serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(round_tripped.attention_bar_collapsed);
    }

    #[test]
    fn dispatch_limits_default_when_absent() {
        // Every settings.json written before DEV-600 lacks the key, and so
        // does every machine whose owner never opted in. Both must land on
        // the fork-bomb defaults, not on zero — a zero cap would silently
        // turn dispatch off for everyone.
        assert_eq!(Settings::default().dispatch, DispatchLimits::default());
        let legacy = r#"{ "sidebar_width": 240.0 }"#;
        let s: Settings = serde_json::from_str(legacy).expect("should deserialize");
        assert_eq!(s.dispatch.max_depth, 1);
        assert_eq!(s.dispatch.max_sessions, 20);
    }

    #[test]
    fn dispatch_limits_opt_in_is_read() {
        let json = r#"{ "dispatch": { "max_depth": 2, "max_sessions": 30 } }"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert_eq!(s.dispatch.max_depth, 2);
        assert_eq!(s.dispatch.max_sessions, 30);
    }

    #[test]
    fn dispatch_limits_partial_keeps_the_other_default() {
        // Raising depth without touching the cap must not zero the cap.
        let json = r#"{ "dispatch": { "max_depth": 2 } }"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert_eq!(s.dispatch.max_depth, 2);
        assert_eq!(s.dispatch.max_sessions, 20);

        let json = r#"{ "dispatch": { "max_sessions": 30 } }"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert_eq!(s.dispatch.max_depth, 1);
        assert_eq!(s.dispatch.max_sessions, 30);
    }

    #[test]
    fn dispatch_limits_round_trip() {
        // `Settings::save` rewrites the whole file, so an opt-in that did not
        // survive the write would be lost the first time the sidebar moved.
        let json = r#"{ "dispatch": { "max_depth": 2, "max_sessions": 30 } }"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        let round_tripped: Settings =
            serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(round_tripped.dispatch, s.dispatch);
    }

    #[test]
    fn a_renamed_machine_survives_save_and_reload() {
        // A restart is `save_to` then a fresh parse of the same file.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut s = Settings::default();
        s.remote.machine_name = Some("Desk".into());
        s.remote.relay_url = Some("https://relay.example.com".into());
        s.save_to(&path).unwrap();
        let reloaded: Settings =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(reloaded.remote, s.remote);
    }

    #[test]
    fn settings_without_a_remote_block_load_with_defaults() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.remote, RemoteSettings::default());
    }

    #[test]
    fn legacy_project_settings_without_env_gets_empty_defaults() {
        // A settings.json written before DEV-485 must still load, with both
        // new fields empty so nothing about the spawn path changes.
        //
        // The two keys here were removed with merge-and-close (DEV-686). They
        // are left in the fixture deliberately: no struct in this crate sets
        // `deny_unknown_fields`, so a settings.json still carrying them must
        // load and ignore them rather than failing into defaults.
        let legacy = r#"{ "merge_strategy": "Merge", "rebase_before_merge": true }"#;
        let p: ProjectSettings = serde_json::from_str(legacy).expect("should deserialize");
        assert!(p.env.is_empty());
        assert!(p.path_prepend.is_empty());
    }

    #[test]
    fn project_settings_env_round_trips() {
        let mut env = BTreeMap::new();
        env.insert("APP_ENV".to_string(), "local".to_string());
        let original = ProjectSettings {
            env,
            path_prepend: vec!["/opt/homebrew/opt/php@8.3/bin".to_string()],
            ..Default::default()
        };
        let json = serde_json::to_string(&original).expect("should serialize");
        let back: ProjectSettings = serde_json::from_str(&json).expect("should deserialize");
        assert_eq!(back.env, original.env);
        assert_eq!(back.path_prepend, original.path_prepend);
    }

    // --- DEV-1473: per-project cleanup paths -----------------------------------

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn legacy_project_settings_have_no_project_cleanup_paths() {
        let p: ProjectSettings = serde_json::from_str("{}").expect("should deserialize");
        assert!(p.session_cleanup_paths.is_empty());
        // With nothing of its own, a project gets exactly the global list.
        let global = default_session_cleanup_paths();
        assert_eq!(p.cleanup_paths(&global), global);
    }

    #[test]
    fn project_cleanup_paths_round_trip_inside_a_saved_project() {
        let json = r#"{ "id": "p1", "name": "wharf", "source_path": "/src/wharf",
                        "settings": { "session_cleanup_paths": ["build", "dist"] } }"#;
        let saved: ProjectSave = serde_json::from_str(json).expect("should deserialize");
        assert_eq!(
            saved.settings.session_cleanup_paths,
            strings(&["build", "dist"])
        );
        let back: ProjectSave =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(
            back.settings.session_cleanup_paths,
            saved.settings.session_cleanup_paths
        );
    }

    #[test]
    fn project_cleanup_paths_follow_the_global_list() {
        let global = strings(&[".next", "target"]);
        let project = ProjectSettings {
            session_cleanup_paths: strings(&["build", "out/cache"]),
            ..Default::default()
        };
        assert_eq!(
            project.cleanup_paths(&global),
            strings(&[".next", "target", "build", "out/cache"])
        );
    }

    #[test]
    fn merged_cleanup_paths_drop_duplicates_blanks_and_trailing_slashes() {
        let merged = merge_cleanup_paths(
            &strings(&["target", " .next ", ""]),
            &strings(&["target/", "build/", "  ", "build", ".next"]),
        );
        assert_eq!(merged, strings(&["target", ".next", "build"]));
    }

    #[test]
    fn an_empty_global_list_still_strips_project_paths() {
        // A user who cleared the global list has not opted a project out.
        let merged = merge_cleanup_paths(&[], &strings(&["build"]));
        assert_eq!(merged, strings(&["build"]));
    }

    // --- DEV-428: a settings file that does not parse --------------------------

    /// A fresh temp dir per test, so the per-path save block and the copies
    /// never cross between tests. Never the user's real settings file.
    fn temp_settings(tag: &str, contents: &str) -> (PathBuf, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("allele-settings-428-{}-{tag}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("settings.json");
        std::fs::write(&path, contents).expect("seed");
        (dir, path)
    }

    fn copies(dir: &std::path::Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .expect("read dir")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().starts_with("settings.json.unreadable-"))
                    .unwrap_or(false)
            })
            .collect()
    }

    /// The ticket's own case: `"Generic"` where the parser wants `"generic"`.
    const BAD_AGENT_KIND: &str = r#"{
        "font_size": 17.0,
        "projects": [
            { "id": "p1", "name": "alpha", "source_path": "/tmp/alpha" },
            { "id": "p2", "name": "beta", "source_path": "/tmp/beta" }
        ],
        "agents": [
            { "id": "mine", "kind": "Generic", "display_name": "Mine", "path": "/bin/true" }
        ]
    }"#;

    #[test]
    fn one_bad_enum_value_keeps_every_project() {
        let (dir, path) = temp_settings("enum", BAD_AGENT_KIND);
        let (s, problem) = Settings::load_from(&path);

        let names: Vec<&str> = s.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["alpha", "beta"]);
        assert_eq!(s.font_size, 17.0, "unrelated settings survive");
        // Only the bad field took its default; the agent entry itself survives.
        assert_eq!(s.agents.len(), 1);
        assert_eq!(s.agents[0].id, "mine");
        assert_eq!(s.agents[0].path.as_deref(), Some("/bin/true"));
        assert_eq!(s.agents[0].kind, AgentKind::Generic);

        let problem = problem.expect("reported");
        assert!(!problem.defaults);
        assert_eq!(problem.dropped.len(), 1);
        assert!(
            problem.dropped[0].starts_with("agents[0].kind: unknown variant `Generic`"),
            "names the field: {:?}",
            problem.dropped
        );
        assert!(
            problem.error.contains("line"),
            "names the line: {}",
            problem.error
        );
        assert!(problem.summary().starts_with("Settings: "));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_project_missing_a_required_field_costs_only_that_project() {
        let (dir, path) = temp_settings(
            "project",
            r#"{ "projects": [
                { "id": "p1", "name": "alpha", "source_path": "/tmp/alpha" },
                { "id": "p2", "source_path": "/tmp/nameless" },
                { "id": "p3", "name": "gamma", "source_path": "/tmp/gamma" }
            ] }"#,
        );
        let (s, problem) = Settings::load_from(&path);
        let names: Vec<&str> = s.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["alpha", "gamma"]);
        let problem = problem.expect("reported");
        assert!(
            problem.dropped[0].starts_with("projects[1]:"),
            "{:?}",
            problem.dropped
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_unparseable_file_is_copied_and_never_overwritten() {
        let original = "{ \"projects\": [ { \"id\": \"p1\", ";
        let (dir, path) = temp_settings("syntax", original);
        let (s, problem) = Settings::load_from(&path);

        assert!(s.projects.is_empty(), "defaults in memory");
        let problem = problem.expect("reported");
        assert!(problem.defaults);
        assert!(problem.error.contains("line 1"), "{}", problem.error);

        // The copy is made, beside the file, byte for byte.
        let found = copies(&dir);
        assert_eq!(found.len(), 1);
        assert_eq!(problem.copy.as_ref(), Some(&found[0]));
        assert_eq!(std::fs::read_to_string(&found[0]).unwrap(), original);

        // A later save is refused and the file is untouched.
        assert!(s.save_to(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        // Loading again in the same run makes no second copy.
        let _ = Settings::load_from(&path);
        assert_eq!(copies(&dir).len(), 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_repaired_file_is_not_written_back_either() {
        let (dir, path) = temp_settings("repaired", BAD_AGENT_KIND);
        let (s, _) = Settings::load_from(&path);
        assert!(s.save_to(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), BAD_AGENT_KIND);
        assert_eq!(copies(&dir).len(), 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_good_or_missing_file_is_not_reported() {
        let (dir, path) = temp_settings("good", "{}");
        let (s, problem) = Settings::load_from(&path);
        assert!(problem.is_none());
        s.save_to(&path).expect("saves still work");
        assert!(copies(&dir).is_empty());

        let (_, problem) = Settings::load_from(&dir.join("absent.json"));
        assert!(problem.is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_early_read_of_the_shell_env_settings_agrees_with_the_loader() {
        for json in [
            r#"{}"#,
            r#"{"shell_env":"login"}"#,
            r#"{"shell_env":"path_only","env_files":["~/a.env","/b.env"]}"#,
            r#"{"shell_env":"off"}"#,
            r#"{"shell_env":"everything","env_files":["/a.env",7,"/b.env"]}"#,
            r#"{"env_files":"/a.env"}"#,
        ] {
            let value = serde_json::from_str(json).unwrap_or_default();
            let (loaded, _) = repair(value).unwrap_or_else(|()| panic!("{json}"));
            assert_eq!(
                shell_env_settings_in(json),
                (loaded.shell_env, loaded.env_files),
                "{json}"
            );
        }
        assert_eq!(
            shell_env_settings_in("not json"),
            (ShellEnvMode::Login, Vec::new())
        );
    }

    #[test]
    fn a_secret_pasted_into_env_files_is_not_repeated_in_the_error() {
        for json in [
            r#"{"env_files":"TOKEN=SECRET"}"#,
            r#"{"env_files":{"TOKEN":"SECRET"}}"#,
            r#"{"env_files":[["TOKEN=SECRET"]]}"#,
        ] {
            let strict = serde_json::from_str::<Settings>(json)
                .err()
                .unwrap_or_else(|| panic!("{json} parsed"))
                .to_string();
            let value = serde_json::from_str(json).unwrap_or_default();
            let (_, dropped) = repair(value).unwrap_or_else(|()| panic!("{json}"));
            for text in [strict, dropped.concat()] {
                assert!(text.contains("list of file paths"), "{text}");
                assert!(!text.contains("SECRET"), "{text}");
            }
        }
    }
}
