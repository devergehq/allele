// Persistent session state — tracks sessions across app restarts so that
// Claude Code conversations can be cold-resumed via `claude --resume <uuid>`.
//
// Stored at `~/.allele/state.json`. Writes are atomic (temp + rename).
// Loads are defensive — a missing or unparseable file returns an empty state
// rather than panicking.

pub mod damaged;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tracing::warn;

use crate::session::{Session, SessionStatus};

/// One persisted drawer tab: its name and the command it was running.
///
/// The command is what makes a rehydrated — or parked — drawer come back as
/// the thing it was rather than as a bare shell (DEV-445).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedDrawerTab {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<String>,
}

/// One persisted session row — everything we need to rehydrate a sidebar
/// entry and later cold-resume the Claude conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedSession {
    /// Stable UUID — matches both `Session.id` in memory and Claude's
    /// own session ID (we force it via `claude --session-id <uuid>`).
    pub id: String,
    /// The Claude conversation id currently backing this workspace. `None`
    /// (the back-compat default) means "same as `id`". Diverges from `id`
    /// once the session has been `/clear`ed — persisting it is what lets a
    /// cold resume pick up the post-clear transcript instead of the original.
    #[serde(default)]
    pub claude_session_id: Option<String>,
    /// Whether `claude_session_id` was chosen by the user in the conversation
    /// picker rather than inferred. Defaults false for state written before
    /// the field existed.
    #[serde(default)]
    pub conversation_choice_explicit: bool,
    /// Links back to the owning `Project.id` in settings.json.
    pub project_id: String,
    /// Display label for the sidebar.
    pub label: String,
    /// APFS clone path for this session. This is the cwd we'll re-enter
    /// when cold-resuming via `claude --resume <id>`.
    pub clone_path: Option<PathBuf>,
    /// Last known status when the session was persisted. Rehydrated sessions
    /// are always shown as `Suspended` regardless of what's stored here.
    /// After a force quit or crash it is the record of what was running, and
    /// those sessions reopen on the next launch (DEV-1449).
    pub last_known_status: SessionStatus,
    /// Wall-clock time the session was originally created.
    pub started_at: SystemTime,
    /// Wall-clock time we last observed activity on the session.
    pub last_active: SystemTime,
    /// Total banked active runtime in whole seconds — the sum of time the
    /// session spent "on" (see `SessionStatus::counts_toward_runtime`), never
    /// its wall-clock age. Legacy state.json files predating this field load
    /// as 0 (serde default), which resets those sessions' timers — intentional,
    /// since their historical active runtime is unrecoverable.
    #[serde(default)]
    pub active_runtime_secs: u64,
    /// Drawer terminal tab names at save time.
    ///
    /// Superseded by `drawer_tabs`, which also carries each tab's command.
    /// Still *written*, so an older Allele reading this file restores the tab
    /// layout rather than tripping on a missing key — it gets bare shells,
    /// which is exactly what it did before DEV-445. Same degrade-forwards
    /// contract as `skip_orchestration` above.
    #[serde(default)]
    pub drawer_tab_names: Vec<String>,
    /// Drawer tabs at save time, each with the command it was running (DEV-445).
    ///
    /// Absent in files written before DEV-445; [`PersistedSession::drawer_tabs`]
    /// falls back to `drawer_tab_names` for those. Skipped when empty so a
    /// session with no drawer does not grow the file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drawer_tabs: Vec<PersistedDrawerTab>,
    /// Index of the active drawer tab at save time.
    #[serde(default)]
    pub drawer_active_tab: usize,
    /// Chrome tab id linked to this session. May be stale after Chrome
    /// restart — reconciled on first sync after rehydration.
    #[serde(default)]
    pub browser_tab_id: Option<i64>,
    /// Last URL seen on the linked tab.
    #[serde(default)]
    pub browser_last_url: Option<String>,
    /// Id of the coding agent that originally spawned the session.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Pinned sessions sort to the top of their project's session list.
    #[serde(default)]
    pub pinned: bool,
    /// Optional user comment displayed as a subtitle on the session row.
    #[serde(default)]
    pub comment: Option<String>,
    /// What the user says the session is for, in place of what its agent says
    /// (DEV-1916).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// Sidebar group name, in the owning project's spelling (DEV-853).
    ///
    /// `serde(default)` so a `state.json` written before groups existed loads
    /// with every session ungrouped — and therefore with a sidebar that looks
    /// exactly as it did, since an ungrouped session is drawn without a header.
    /// Skipped when absent so a project that uses no groups does not grow the
    /// file by a null per session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Current git branch name (e.g. "fix-auth-5dc47535"). Used for orphan
    /// cleanup identification now that branches don't carry the allele/session/ prefix.
    #[serde(default)]
    pub branch_name: Option<String>,
    /// True when the user chose the session's branch explicitly; auto-naming
    /// must not rename it. Persisted so a placeholder-labelled session can't
    /// re-fire the rename after a restart.
    #[serde(default)]
    pub branch_locked: bool,
    /// Legacy DEV-400 flag: "run none of the project's orchestration".
    ///
    /// Superseded by `orchestration`, which splits the startup command from the
    /// drawer terminals. Still *written*, derived from `orchestration`, so an
    /// older Allele reading this file degrades sensibly rather than tripping on
    /// a missing key — it sees `StartupOnly` as full orchestration, which is the
    /// safe direction. `serde(default)` so state written before DEV-400 loads.
    #[serde(default)]
    pub skip_orchestration: bool,
    /// How much of the project's setup this session runs (DEV-415). Absent in
    /// files written before the split; [`PersistedSession::orchestration`]
    /// resolves those from `skip_orchestration`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestration: Option<crate::session::Orchestration>,
    /// Who started this session (DEV-415). `serde(default)` — everything
    /// written before dispatch existed was started by a human.
    #[serde(default)]
    pub origin: crate::session::SessionOrigin,
    /// Handed over from or to another session (DEV-2171).
    #[serde(default, skip_serializing_if = "crate::session::Handover::is_empty")]
    pub handover: crate::session::Handover,
    /// When you last looked at this session, on this Mac (DEV-1353).
    /// Absent in files written before it existed, which reads as "never
    /// looked": the catch-up strip then stays folded rather than guessing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_viewed_at: Option<SystemTime>,
    /// The work tree, as a git tree id, when you last looked (DEV-1353).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewed_tree: Option<String>,
}

impl PersistedSession {
    /// The session's orchestration mode, resolving pre-DEV-415 state files.
    ///
    /// Reading the legacy bool rather than defaulting is what stops every
    /// lightweight session created under DEV-400 from silently spinning the
    /// whole project up on the first resume after upgrading.
    pub fn orchestration(&self) -> crate::session::Orchestration {
        self.orchestration.unwrap_or({
            if self.skip_orchestration {
                crate::session::Orchestration::Nothing
            } else {
                crate::session::Orchestration::Full
            }
        })
    }
}

/// The session's drawer tabs, wherever they currently live.
///
/// Live tabs and parked tabs are the same list in two representations, and the
/// [`Session`] invariant is that only one of them is ever populated.
fn drawer_snapshot(session: &Session) -> Vec<crate::session::ParkedTab> {
    if session.drawer_tabs.is_empty() {
        session.parked_drawer_tabs.clone()
    } else {
        session
            .drawer_tabs
            .iter()
            .map(|t| crate::session::ParkedTab {
                name: t.name.clone(),
                replay: t.replay.clone(),
            })
            .collect()
    }
}

impl PersistedSession {
    /// The session's drawer tabs, resolving pre-DEV-445 state files.
    ///
    /// Files written before DEV-445 carry names only; those tabs come back as
    /// bare shells, which is all the file can tell us. Reading the richer field
    /// first is what stops an upgrade from silently downgrading every restored
    /// drawer to a shell prompt.
    pub fn drawer_tabs(&self) -> Vec<crate::session::ParkedTab> {
        if !self.drawer_tabs.is_empty() {
            return self
                .drawer_tabs
                .iter()
                .map(|t| crate::session::ParkedTab {
                    name: t.name.clone(),
                    replay: t.replay.clone(),
                })
                .collect();
        }
        self.drawer_tab_names
            .iter()
            .cloned()
            .map(crate::session::ParkedTab::bare)
            .collect()
    }
}

impl PersistedSession {
    pub fn from_session(session: &Session, project_id: &str) -> Self {
        Self {
            id: session.id.clone(),
            claude_session_id: session.claude_session_id.clone(),
            conversation_choice_explicit: session.conversation_choice_explicit,
            project_id: project_id.to_string(),
            label: session.label.clone(),
            clone_path: session.clone_path.clone(),
            last_known_status: session.status,
            started_at: session.started_at,
            last_active: session.last_active,
            // Snapshot banked + in-flight runtime so a live session's progress
            // survives a save/quit (it rehydrates Suspended with this banked).
            active_runtime_secs: session.active_runtime().as_secs(),
            // A session's tabs live in exactly one of these two places — live
            // in `drawer_tabs`, or parked (rehydrated-but-unopened, or killed
            // by the idle reaper) in `parked_drawer_tabs`. Read whichever holds
            // them, and write both the rich and the legacy shape.
            drawer_tab_names: drawer_snapshot(session)
                .iter()
                .map(|t| t.name.clone())
                .collect(),
            drawer_tabs: drawer_snapshot(session)
                .into_iter()
                .map(|t| PersistedDrawerTab {
                    name: t.name,
                    replay: t.replay,
                })
                .collect(),
            drawer_active_tab: session.drawer_active_tab,
            browser_tab_id: session.browser_tab_id,
            browser_last_url: session.browser_last_url.clone(),
            agent_id: session.agent_id.clone(),
            pinned: session.pinned,
            comment: session.comment.clone(),
            purpose: session.purpose.clone(),
            group: session.group.clone(),
            branch_name: session.branch_name.clone(),
            branch_locked: session.branch_locked,
            // Derived, for older Allele versions reading this file.
            skip_orchestration: !session.orchestration.runs_startup(),
            orchestration: Some(session.orchestration),
            origin: session.origin.clone(),
            handover: session.handover.clone(),
            last_viewed_at: session.viewed.at,
            viewed_tree: session.viewed.tree.clone(),
        }
    }
}

/// A session that was discarded and archived into canonical's git refs.
/// Stored in state.json so the archive browser can show a human-readable
/// label instead of a raw UUID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchivedSession {
    /// Session UUID — matches the `refs/allele/archive/<id>` ref in canonical.
    pub id: String,
    /// Owning project ID (links to `ProjectSave.id` in settings.json).
    pub project_id: String,
    /// Display label from the session's sidebar entry at discard time.
    pub label: String,
    /// Unix timestamp when the session was archived (seconds since epoch).
    pub archived_at: u64,
    /// The session's orchestration mode at discard time, so restoring it
    /// brings back the same choice (DEV-1450). `None` for entries written
    /// before this field existed, and for entries rebuilt from a bare archive
    /// ref — see [`ArchivedSession::orchestration`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestration: Option<crate::session::Orchestration>,
    /// Kept so that a restored session can't hand over again (DEV-2171).
    #[serde(default, skip_serializing_if = "crate::session::Handover::is_empty")]
    pub handover: crate::session::Handover,
}

impl ArchivedSession {
    /// The mode a restored session should run with.
    ///
    /// An entry that never recorded one falls back to `Full`, the same answer
    /// [`PersistedSession::orchestration`] gives a pre-DEV-415 session: what
    /// the session was created with is not recoverable, and `Full` is what
    /// every restore produced before the field existed.
    pub fn orchestration(&self) -> crate::session::Orchestration {
        self.orchestration
            .unwrap_or(crate::session::Orchestration::Full)
    }
}

/// One saved Scratch Pad entry. Persisted so users can recall past
/// messages they sent to Claude via the compose overlay. Keyed by
/// `project_id` so history is naturally per-project.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScratchPadEntry {
    /// Stable UUID for list keys / future deletion.
    pub id: String,
    /// Owning project ID (links to `ProjectSave.id` in settings.json).
    pub project_id: String,
    /// The composed text that was submitted. Attachments are not persisted.
    pub text: String,
    /// When the entry was submitted.
    pub created_at: SystemTime,
}

/// One project's sidebar group names, in the order it first saw them (DEV-853).
///
/// Stored apart from the sessions on purpose. Deriving the order from whichever
/// groups currently have members would make a `review` group that empties and
/// refills reappear at the end of the list, and the whole point of a stored
/// order is that a group holds its place — so a dispatcher's group stays at the
/// top across the whole day rather than only while it has a worker running.
///
/// The name list stays append-only — a name is never dropped, so a group that
/// empties keeps its slot. DEV-937 added the three things that *can* change: the
/// list can be permuted, a name can be respelt in place, and the ungrouped block
/// has a position in the list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectGroupOrder {
    /// Owning project ID (links to `ProjectSave.id` in settings.json).
    pub project_id: String,
    /// Group names, in the order the sidebar draws them. The spelling here is
    /// the canonical one: it is what the sidebar header displays and what
    /// sessions store.
    ///
    /// Still a plain `Vec<String>` after DEV-937, deliberately. The ungrouped
    /// block's slot could have been expressed by making this a list of
    /// nullable names — but a `null` in here would make an older Allele fail to
    /// *parse* the file, and `PersistedState::load` answers a parse failure with
    /// an empty state, so one new key would have silently discarded a user's
    /// whole session list on a downgrade. `ungrouped_at` keeps that
    /// impossible.
    pub groups: Vec<String>,
    /// How many of `groups` are drawn above the ungrouped block (DEV-937).
    ///
    /// `serde(default)` → `0`, which is what every file written before DEV-937
    /// restores to and is exactly DEV-853's behaviour: ungrouped first. Clamped
    /// to `groups.len()` on load, since the file is hand-editable.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub ungrouped_at: usize,
    /// Groups whose rows are folded away (DEV-937). `serde(default)` → nothing
    /// collapsed, so an older file opens with every group expanded.
    ///
    /// Written only when non-empty, like every other optional key here, so the
    /// common case adds nothing to a file a person reads by hand.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collapsed: Vec<String>,
}

/// A project's rows in sidebar order, when paired Macs have sessions in it
/// (DEV-2029). Read and written by [`crate::sidebar::row_order::RowOrder`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRowOrder {
    /// Owning project ID (links to `ProjectSave.id` in settings.json).
    pub project_id: String,
    pub rows: Vec<SavedRow>,
}

/// One saved row. The peer is plain text, not a `PeerId`: a damaged id must
/// cost its own place and not the parse of the whole file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRow {
    /// The paired Mac the session runs on. Absent: this Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    pub session: String,
}

/// `skip_serializing_if` for a default slot index, so the common case —
/// ungrouped first, as it has always been — writes no key at all.
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Per-project entry cap for scratch pad history. Prevents state.json
/// from growing unbounded for long-lived projects.
pub const SCRATCH_HISTORY_PER_PROJECT_LIMIT: usize = 50;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistedState {
    #[serde(default)]
    pub sessions: Vec<PersistedSession>,
    #[serde(default)]
    pub archived_sessions: Vec<ArchivedSession>,
    /// Session ID that was active when the app last saved state. On next
    /// launch, auto-resume this session so the user lands back in their
    /// conversation without clicking. `None` → no auto-resume.
    #[serde(default)]
    pub last_active_session_id: Option<String>,
    /// Scratch Pad submission history, newest first across all projects.
    /// Consumers filter by `project_id` to show per-project history.
    #[serde(default)]
    pub scratch_pad_history: Vec<ScratchPadEntry>,
    /// Sidebar group order per project (DEV-853). A `Vec` rather than a map, to
    /// match the three collections above and keep the pretty-printed file
    /// diffable.
    ///
    /// `serde(default)` for the same reason as `PersistedSession::group`: a file
    /// written before groups existed has no order to restore, and an absent key
    /// must load rather than fail. An older Allele reading a newer file ignores
    /// this key and shows the flat list it already showed — the same
    /// degrade-forwards contract as `skip_orchestration` and `drawer_tab_names`.
    #[serde(default)]
    pub project_group_order: Vec<ProjectGroupOrder>,
    /// The order of projects that hold paired Macs' sessions too (DEV-2029).
    /// Not written when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_row_order: Vec<ProjectRowOrder>,
    /// Reopening sessions after a quit and relaunch (DEV-1449): the tick,
    /// what an orderly quit asked to reopen, and the crash guard.
    ///
    /// Top level on purpose. Sync carries sessions one bundle at a time and
    /// never this struct, so the reopen list stays on this Mac. `None` is a
    /// file written before DEV-1449, which reopens nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopen: Option<crate::reopen::ReopenRecord>,
    /// Where this workspace's window was and how big (DEV-1506), restored when
    /// the workspace next opens. Only a workspace's own state file has one;
    /// the all-projects window keeps its size in `settings.json` as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<SavedBounds>,
}

/// A window's frame in screen points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SavedBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl PersistedState {
    /// Path to `~/.allele/state.json`. Co-located with the sessions
    /// directory so a single `.allele/` folder owns everything session-
    /// related (session folders, trash, state).
    pub fn path() -> Option<PathBuf> {
        crate::paths::state_file()
    }

    /// Load state from disk. Returns an empty state if:
    /// - the file does not exist (first run)
    /// - the file cannot be read (permissions, etc.)
    /// - the file cannot be parsed (corruption)
    ///
    /// In the parse-failure case we log a warning so the user knows what
    /// happened, but we do NOT crash the app.
    ///
    /// Only for a caller that looks and does not write: a window that will
    /// save to the file opens it with [`damaged::open`] (DEV-1635).
    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            warn!("state.json: no home directory — starting with empty state");
            return Self::default();
        };
        Self::load_from(&path)
    }

    /// [`Self::load`] from an explicit file: a workspace's state file
    /// (DEV-1506), or `state.json`.
    pub fn load_from(path: &std::path::Path) -> Self {
        Self::try_load_from(path).unwrap_or_else(|e| {
            warn!("state file {e} — starting with empty state");
            Self::default()
        })
    }

    /// Read a state file, refusing one that exists but cannot be read or
    /// parsed. For a caller that would act on a session being absent: read
    /// as empty, such a file says every session in it is gone. A missing
    /// file is an empty state.
    pub fn try_load_from(path: &std::path::Path) -> Result<Self, String> {
        let unreadable =
            |e: &dyn std::fmt::Display| format!("{} could not be read ({e})", path.display());
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| unreadable(&e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(unreadable(&e)),
        }
    }

    /// Atomically save state to disk. Writes to `state.json.tmp` first, then
    /// renames over `state.json` — either the new state is fully on disk or
    /// the old state is untouched. Never leaves a half-written file.
    ///
    /// A file on disk that does not parse is set aside first, and one that
    /// cannot be read is not replaced ([`damaged`], DEV-1635).
    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
        self.save_to(&path)
    }

    /// [`Self::save`] to an explicit file.
    pub fn save_to(&self, path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let json = serde_json::to_string_pretty(self)?;
        damaged::protect(path)?;
        let tmp = path.with_extension("json.tmp");

        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// Every state file: `state_json` and each workspace's
/// `<states_dir>/<folder>.json` (DEV-1506). The orphan sweep reads all of
/// them, so a workspace that is not open keeps its session folders. An error
/// means the list may be incomplete.
pub fn state_files(state_json: &Path, states_dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = vec![state_json.to_path_buf()];
    files.extend(state_files_in(states_dir)?);
    Ok(files)
}

/// The `*.json` files directly in `dir`, sorted; none when `dir` is missing.
fn state_files_in(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "json") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// Collect every clone path referenced by any persisted session. Used by the
/// orphan sweep to distinguish live clones from leaked ones.
pub fn referenced_clone_paths(state: &PersistedState) -> std::collections::HashSet<PathBuf> {
    state
        .sessions
        .iter()
        .filter_map(|s| s.clone_path.clone())
        .map(|p| canonical_or_raw(&p))
        .collect()
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY_TABS: &str = r#"{
        "id": "4989c913-0000-0000-0000-000000000000",
        "project_id": "proj-1",
        "label": "Claude 1",
        "clone_path": null,
        "last_known_status": "Suspended",
        "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
        "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
        "merged": false,
        "drawer_tab_names": ["Serve", "Vite"],
        "drawer_active_tab": 1
    }"#;

    /// `state.json` written before DEV-445 carries names only. Those tabs come
    /// back as bare shells — all the file can tell us — rather than failing to
    /// load.
    #[test]
    fn pre_dev_445_state_rehydrates_tabs_without_commands() {
        let session: PersistedSession = serde_json::from_str(LEGACY_TABS).unwrap();
        let tabs = session.drawer_tabs();
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].name, "Serve");
        assert!(
            tabs.iter().all(|t| t.replay.is_none()),
            "a legacy file has no commands to give"
        );
    }

    /// The richer field wins when present. Reading `drawer_tab_names` first
    /// would silently downgrade every restored drawer to a shell prompt.
    #[test]
    fn drawer_commands_survive_a_round_trip() {
        let json = r#"{
            "id": "4989c913-0000-0000-0000-000000000000",
            "project_id": "proj-1",
            "label": "Claude 1",
            "clone_path": null,
            "last_known_status": "Suspended",
            "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "merged": false,
            "drawer_tab_names": ["Serve"],
            "drawer_tabs": [{ "name": "Serve", "replay": "php artisan serve --port={{unique_port}}" }],
            "drawer_active_tab": 0
        }"#;
        let session: PersistedSession = serde_json::from_str(json).unwrap();
        let tabs = session.drawer_tabs();
        assert_eq!(tabs.len(), 1);
        assert_eq!(
            tabs[0].replay.as_deref(),
            Some("php artisan serve --port={{unique_port}}"),
            "the command is stored unsubstituted so unpark re-resolves the port"
        );

        let round_tripped: PersistedSession =
            serde_json::from_str(&serde_json::to_string(&session).unwrap()).unwrap();
        assert_eq!(round_tripped.drawer_tabs(), session.drawer_tabs());
    }

    /// The legacy key keeps being written so an older Allele reading a newer
    /// file still restores the tab layout, exactly as `skip_orchestration` does
    /// for orchestration.
    #[test]
    fn legacy_tab_names_are_still_written_for_older_allele() {
        let session: PersistedSession = serde_json::from_str(LEGACY_TABS).unwrap();
        let encoded = serde_json::to_value(&session).unwrap();
        assert_eq!(
            encoded["drawer_tab_names"],
            serde_json::json!(["Serve", "Vite"])
        );
    }

    /// `state.json` written before DEV-400 has no `skip_orchestration` key.
    /// It must still load, defaulting to "run the project's orchestration" —
    /// the behaviour every pre-existing session was created with.
    #[test]
    fn persisted_session_loads_without_skip_orchestration() {
        let json = r#"{
            "id": "4989c913-0000-0000-0000-000000000000",
            "project_id": "proj-1",
            "label": "Claude 1",
            "clone_path": null,
            "last_known_status": "Suspended",
            "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "merged": false,
            "drawer_tab_names": [],
            "drawer_active_tab": 0
        }"#;
        let session: PersistedSession =
            serde_json::from_str(json).expect("legacy state.json must still deserialise");
        assert!(!session.skip_orchestration);
        assert_eq!(session.label, "Claude 1");
    }

    /// A DEV-400 session that opted out predates the `orchestration` key. It
    /// must resolve to `Nothing`, not to the enum's `Full` default — otherwise
    /// upgrading Allele silently re-arms the project's startup scripts on every
    /// lightweight session the user has.
    #[test]
    fn legacy_skip_orchestration_resolves_to_nothing() {
        let json = r#"{
            "id": "4989c913-0000-0000-0000-000000000000",
            "project_id": "proj-1",
            "label": "Claude 1",
            "clone_path": null,
            "last_known_status": "Suspended",
            "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "merged": false,
            "drawer_tab_names": [],
            "drawer_active_tab": 0,
            "skip_orchestration": true
        }"#;
        let session: PersistedSession = serde_json::from_str(json).expect("parses");
        assert_eq!(session.orchestration, None, "legacy files carry no enum");
        assert_eq!(
            session.orchestration(),
            crate::session::Orchestration::Nothing
        );
    }

    /// The other legacy case: no opt-out means the full project setup.
    #[test]
    fn legacy_without_skip_orchestration_resolves_to_full() {
        let json = r#"{
            "id": "4989c913-0000-0000-0000-000000000000",
            "project_id": "proj-1",
            "label": "Claude 1",
            "clone_path": null,
            "last_known_status": "Suspended",
            "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "merged": false,
            "drawer_tab_names": [],
            "drawer_active_tab": 0
        }"#;
        let session: PersistedSession = serde_json::from_str(json).expect("parses");
        assert_eq!(session.orchestration(), crate::session::Orchestration::Full);
    }

    /// The new middle state has no legacy representation, so it must survive a
    /// round-trip on the enum — and must keep writing a legacy bool that an
    /// older Allele reads as "run the project's setup", the safe direction.
    #[test]
    fn startup_only_round_trips_and_stays_readable_by_older_allele() {
        let json = r#"{
            "id": "4989c913-0000-0000-0000-000000000000",
            "project_id": "proj-1",
            "label": "Claude 1",
            "clone_path": null,
            "last_known_status": "Suspended",
            "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "merged": false,
            "drawer_tab_names": [],
            "drawer_active_tab": 0,
            "skip_orchestration": false,
            "orchestration": "startup_only"
        }"#;
        let session: PersistedSession = serde_json::from_str(json).expect("parses");
        assert_eq!(
            session.orchestration(),
            crate::session::Orchestration::StartupOnly
        );

        let encoded = serde_json::to_string(&session).expect("serialises");
        let back: PersistedSession = serde_json::from_str(&encoded).expect("re-parses");
        assert_eq!(
            back.orchestration(),
            crate::session::Orchestration::StartupOnly
        );
        assert!(
            !back.skip_orchestration,
            "an older Allele must read StartupOnly as running the project's setup"
        );
    }

    /// And when the enum *is* present it wins over a stale legacy bool.
    #[test]
    fn explicit_orchestration_overrides_legacy_bool() {
        let json = r#"{
            "id": "4989c913-0000-0000-0000-000000000000",
            "project_id": "proj-1",
            "label": "Claude 1",
            "clone_path": null,
            "last_known_status": "Suspended",
            "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "merged": false,
            "drawer_tab_names": [],
            "drawer_active_tab": 0,
            "skip_orchestration": true,
            "orchestration": "full"
        }"#;
        let session: PersistedSession = serde_json::from_str(json).expect("parses");
        assert_eq!(session.orchestration(), crate::session::Orchestration::Full);
    }

    // ── DEV-853: session groups ────────────────────────────────────────

    /// The acceptance criterion: a `state.json` written before this change
    /// loads with every session ungrouped, and the sidebar looks as it did.
    /// `LEGACY_TABS` predates groups by several features, which is the point.
    #[test]
    fn a_pre_group_state_file_loads_every_session_ungrouped() {
        let session: PersistedSession = serde_json::from_str(LEGACY_TABS)
            .expect("a file written before groups existed must still load");
        assert_eq!(session.group, None);

        let state: PersistedState = serde_json::from_str("{}").expect("an empty state loads");
        assert!(
            state.project_group_order.is_empty(),
            "no stored order means no groups, not a parse failure"
        );
    }

    /// A session's group survives the file format, so a restart puts it back in
    /// its group rather than in the ungrouped block.
    #[test]
    fn a_session_group_survives_a_round_trip() {
        let json = r#"{
            "id": "4989c913-0000-0000-0000-000000000000",
            "project_id": "proj-1",
            "label": "Review #1234",
            "clone_path": null,
            "last_known_status": "Suspended",
            "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "drawer_tab_names": [],
            "drawer_active_tab": 0,
            "group": "review"
        }"#;
        let session: PersistedSession = serde_json::from_str(json).expect("parses");
        assert_eq!(session.group.as_deref(), Some("review"));

        let back: PersistedSession =
            serde_json::from_str(&serde_json::to_string(&session).expect("serialises"))
                .expect("re-parses");
        assert_eq!(back.group.as_deref(), Some("review"));
    }

    /// An ungrouped session must not write a `group` key at all. Most sessions
    /// are ungrouped, and at 56 per project a null each is noise in a file a
    /// person reads by hand.
    #[test]
    fn an_ungrouped_session_writes_no_group_key() {
        let session: PersistedSession = serde_json::from_str(LEGACY_TABS).expect("parses");
        let encoded = serde_json::to_value(&session).expect("serialises");
        assert!(
            encoded.get("group").is_none(),
            "an absent group is absent from the file"
        );
    }

    /// Groups and their order survive a restart.
    #[test]
    fn the_per_project_group_order_survives_a_round_trip() {
        let json = r#"{
            "sessions": [],
            "project_group_order": [
                { "project_id": "proj-1", "groups": ["dispatcher", "review", "linear"] },
                { "project_id": "proj-2", "groups": ["review"] }
            ]
        }"#;
        let state: PersistedState = serde_json::from_str(json).expect("parses");
        assert_eq!(state.project_group_order.len(), 2);
        assert_eq!(
            state.project_group_order[0].groups,
            ["dispatcher", "review", "linear"],
            "order is the order the project first saw them, not alphabetical"
        );

        let back: PersistedState =
            serde_json::from_str(&serde_json::to_string(&state).expect("serialises"))
                .expect("re-parses");
        assert_eq!(
            back.project_group_order[0].groups,
            ["dispatcher", "review", "linear"]
        );
        assert_eq!(back.project_group_order[1].project_id, "proj-2");
    }

    /// The persisted half of "a group that empties and refills reappears in its
    /// earlier position, including after a restart": the stored order keeps a
    /// name no live session carries. If the order were derived from the sessions
    /// on save, `review` would be dropped here and would come back last.
    #[test]
    fn an_emptied_group_keeps_its_place_in_the_stored_order() {
        let json = r#"{
            "sessions": [],
            "project_group_order": [
                { "project_id": "proj-1", "groups": ["review", "linear"] }
            ]
        }"#;
        let state: PersistedState = serde_json::from_str(json).expect("parses");
        let order = &state.project_group_order[0].groups;
        assert_eq!(
            order.iter().position(|g| g == "review"),
            Some(0),
            "no session carries review, and it still holds the first slot"
        );
    }

    // ── DEV-937: the slot and the collapsed set ────────────────────────

    /// The acceptance criterion's persisted half: a reordered sidebar, with the
    /// ungrouped block among the groups and one of them folded, comes back as it
    /// was left.
    #[test]
    fn the_ungrouped_slot_and_the_collapsed_set_survive_a_round_trip() {
        let json = r#"{
            "sessions": [],
            "project_group_order": [
                {
                    "project_id": "proj-1",
                    "groups": ["dispatcher", "review", "linear"],
                    "ungrouped_at": 2,
                    "collapsed": ["review"]
                }
            ]
        }"#;
        let state: PersistedState = serde_json::from_str(json).expect("parses");
        let stored = &state.project_group_order[0];
        assert_eq!(stored.ungrouped_at, 2, "ungrouped sits below the first two");
        assert_eq!(stored.collapsed, ["review"]);

        let back: PersistedState =
            serde_json::from_str(&serde_json::to_string(&state).expect("serialises"))
                .expect("re-parses");
        let back = &back.project_group_order[0];
        assert_eq!(back.groups, ["dispatcher", "review", "linear"]);
        assert_eq!(back.ungrouped_at, 2);
        assert_eq!(back.collapsed, ["review"]);
    }

    /// The compatibility invariant: a `state.json` written by DEV-853 — groups
    /// and nothing else — loads unchanged. Absent keys mean "as it was before":
    /// ungrouped first, nothing folded.
    #[test]
    fn a_pre_dev937_group_order_loads_with_the_old_behaviour() {
        let json = r#"{
            "sessions": [],
            "project_group_order": [
                { "project_id": "proj-1", "groups": ["dispatcher", "review"] }
            ]
        }"#;
        let state: PersistedState = serde_json::from_str(json)
            .expect("a file written before the slot and the collapsed set must still load");
        let stored = &state.project_group_order[0];
        assert_eq!(stored.groups, ["dispatcher", "review"]);
        assert_eq!(
            stored.ungrouped_at, 0,
            "ungrouped first, as DEV-853 drew it"
        );
        assert!(stored.collapsed.is_empty(), "and every group expanded");
    }

    /// Neither new key is written while it holds its default, so the file a
    /// person reads by hand is the one DEV-853 wrote until something is actually
    /// reordered or folded.
    #[test]
    fn a_default_slot_and_an_empty_collapsed_set_write_no_keys() {
        let order = ProjectGroupOrder {
            project_id: "proj-1".to_string(),
            groups: vec!["review".to_string()],
            ungrouped_at: 0,
            collapsed: Vec::new(),
        };
        let encoded = serde_json::to_value(&order).expect("serialises");
        assert!(encoded.get("ungrouped_at").is_none());
        assert!(encoded.get("collapsed").is_none());
        assert!(encoded.get("groups").is_some(), "the order itself is there");
    }

    /// The order stays a `Vec<String>`, so an older Allele still *parses* the
    /// file and simply ignores what it does not know. Had the slot been
    /// expressed as a `null` in `groups`, an older build would have failed to
    /// parse — and `PersistedState::load` answers a parse failure with an empty
    /// state, which would have discarded the user's whole session list.
    #[test]
    fn an_older_allele_can_still_read_a_reordered_file() {
        #[derive(serde::Deserialize)]
        struct OldProjectGroupOrder {
            project_id: String,
            groups: Vec<String>,
        }

        let json = r#"{
            "project_id": "proj-1",
            "groups": ["review", "linear"],
            "ungrouped_at": 1,
            "collapsed": ["review"]
        }"#;
        let old: OldProjectGroupOrder =
            serde_json::from_str(json).expect("the keys it does not know are ignored");
        assert_eq!(old.project_id, "proj-1");
        assert_eq!(old.groups, ["review", "linear"]);
    }

    /// And a session that opted out round-trips through the file format.
    #[test]
    fn persisted_session_round_trips_skip_orchestration() {
        let json = r#"{
            "id": "4989c913-0000-0000-0000-000000000000",
            "project_id": "proj-1",
            "label": "Quick question",
            "clone_path": null,
            "last_known_status": "Suspended",
            "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "merged": false,
            "drawer_tab_names": [],
            "drawer_active_tab": 0,
            "skip_orchestration": true
        }"#;
        let session: PersistedSession = serde_json::from_str(json).expect("parses");
        assert!(session.skip_orchestration);

        let encoded = serde_json::to_string(&session).expect("serialises");
        let back: PersistedSession = serde_json::from_str(&encoded).expect("re-parses");
        assert!(back.skip_orchestration);
    }

    /// Quit and relaunch: a live session is written to state.json and read
    /// back into a suspended one. Every mode must survive the trip, and the
    /// relaunch constructor now has to be told the mode rather than
    /// defaulting it (DEV-1450).
    #[test]
    fn every_orchestration_survives_save_and_relaunch() {
        use crate::session::{Orchestration, Session};
        use std::time::{Duration, SystemTime};
        for mode in [
            Orchestration::Nothing,
            Orchestration::StartupOnly,
            Orchestration::Full,
        ] {
            let now = SystemTime::now();
            let live = Session::suspended_from_persisted(
                "s-1".into(),
                "s-1".into(),
                now,
                now,
                Duration::ZERO,
                None,
                mode,
            );
            let json = serde_json::to_string(&PersistedSession::from_session(&live, "p1")).unwrap();
            let loaded: PersistedSession = serde_json::from_str(&json).unwrap();
            let relaunched = Session::suspended_from_persisted(
                loaded.id.clone(),
                loaded.label.clone(),
                loaded.started_at,
                loaded.last_active,
                Duration::from_secs(loaded.active_runtime_secs),
                loaded.clone_path.clone(),
                loaded.orchestration(),
            );
            assert_eq!(relaunched.orchestration, mode);
        }
    }
}

#[cfg(test)]
mod workspace_state_files {
    use super::*;

    /// A workspace's state file round-trips its window frame (ISC-22, 25).
    #[test]
    fn a_workspace_state_file_keeps_its_window_frame() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state").join("lh.json");
        let state = PersistedState {
            window: Some(SavedBounds {
                x: 10.0,
                y: 20.0,
                width: 900.0,
                height: 700.0,
            }),
            ..Default::default()
        };
        state.save_to(&file).unwrap();
        assert_eq!(PersistedState::load_from(&file).window, state.window);
        assert_eq!(
            PersistedState::load_from(&dir.path().join("none.json")).window,
            None
        );
    }

    /// The orphan sweep reads every workspace's state file (ISC-14).
    #[test]
    fn every_json_in_the_state_folder_is_a_state_file() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["b.json", "a.json", "a.json.tmp", "notes.txt"] {
            std::fs::write(dir.path().join(name), "{}").unwrap();
        }
        let names: Vec<_> = state_files_in(dir.path())
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.json", "b.json"]);
    }
}
