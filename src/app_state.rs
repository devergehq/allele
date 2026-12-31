//! The `AppState` god-struct, its sub-enum `MainTab`, and related constants.
//!
//! Inherent methods + `Render` impl live in `src/main.rs` (for now); this
//! module is just the data layout. See `ARCHITECTURE.md` §3.5 for the
//! sub-struct composition target implemented in phase 11 of
//! `docs/RE-DECOMPOSITION-PLAN.md`.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{Entity, FocusHandle, Pixels, Point, WindowHandle};

use crate::actions::{PendingAction, SessionCursor};
use crate::config;
use crate::project::Project;
use crate::settings::Settings;
use crate::{new_session_modal, rich, scratch_pad, settings_window, state, text_input};

pub(crate) const SIDEBAR_MIN_WIDTH: f32 = 160.0;
pub(crate) const DRAWER_MIN_HEIGHT: f32 = 100.0;
pub(crate) const RIGHT_SIDEBAR_MIN_WIDTH: f32 = 160.0;
/// Height the main content area always keeps for itself above the drawer.
/// The drawer's resize clamp reserves this, so dragging the drawer up can
/// never push the content column into overflow.
pub(crate) const MAIN_AREA_MIN_HEIGHT: f32 = 100.0;

/// Rendered height of one attention-bar row: 11pt text on 5px padding either
/// side. Used only to derive the list's max height, so it tracks the row's
/// `py` and text size in `render_attention_bar`.
pub(crate) const ATTENTION_BAR_ROW_HEIGHT: f32 = 24.0;
/// How many attention rows the expanded bar shows before it starts scrolling.
/// The bar sits above the terminal, so it is capped rather than allowed to
/// grow with the session count — six rows is enough to triage at a glance
/// without the bar becoming the window (DEV-525).
pub(crate) const ATTENTION_BAR_MAX_ROWS: f32 = 6.0;

/// Which view is shown in the main (center) column.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum MainTab {
    Claude,
    /// Read-only project comprehension surface (file tree + preview).
    /// Editing happens in an external editor — see `reader.rs`. Formerly
    /// "Editor"; repositioned per DEV-43.
    Reader,
    Browser,
    /// The active session's conversation, drawn by Allele, with a side panel
    /// of what needs the user and what was made (DEV-1914). It was called
    /// Transcript, and settings files and commands still use that name. The
    /// conversation is read from Claude Code's
    /// transcript — rendered by `rich::RichView`, fed by
    /// `transcript_reader`. Toggled with ⌘⇧R.
    Session,
}

/// Left sidebar geometry + live drag state.
pub(crate) struct SidebarState {
    pub(crate) visible: bool,
    pub(crate) width: f32,
    pub(crate) resizing: bool,
}

/// Right panel geometry + live drag state. Same shape as `SidebarState`
/// but a separate type so the two can diverge.
pub(crate) struct RightPanelState {
    pub(crate) visible: bool,
    pub(crate) width: f32,
    pub(crate) resizing: bool,
}

/// Git changes panel (right panel body): file list + selected diff.
/// Data is loaded asynchronously off the UI thread; the generation
/// counters let late results from superseded loads be dropped.
#[derive(Default)]
pub(crate) struct ChangesPanelState {
    /// Changed files from `git status`, staged and unstaged entries mixed
    /// (each entry knows its side). Rebuilt wholesale on every refresh.
    pub(crate) files: Vec<crate::git::ChangedFile>,
    /// `+N −M` per row of `files`, loaded with it (DEV-1262).
    pub(crate) stats: crate::git::LineStats,
    /// `files` + `stats` keyed for lookup from terminal text, so the Claude
    /// terminal can decorate the paths it prints with this session's
    /// changes. Rebuilt with `files`; `None` whenever `files` is not a
    /// loaded observation of `repo_dir`. Shared, not copied, per render.
    pub(crate) index: Option<std::sync::Arc<crate::terminal::path_decor::SessionChangeIndex>>,
    /// Selected file row: (repo-relative path, staged side).
    pub(crate) selected: Option<(String, bool)>,
    /// Diff text for the selected file, once loaded.
    pub(crate) diff: Option<crate::git::FileDiff>,
    /// Clone directory the current `files` list was loaded from. Compared
    /// against the active session's clone dir each render to detect that a
    /// refresh is needed (session switch, first open).
    pub(crate) repo_dir: Option<PathBuf>,
    /// Clone directory the active session's *header count* was last observed
    /// for. Distinct from `repo_dir`, which tracks the panel's file list and
    /// only moves while the panel is open — the header is visible either way
    /// (DEV-684).
    pub(crate) observed_dir: Option<PathBuf>,
    /// False when `repo_dir` turned out not to be a git work tree.
    pub(crate) is_repo: bool,
    pub(crate) loading: bool,
    pub(crate) diff_loading: bool,
    pub(crate) error: Option<String>,
    pub(crate) diff_error: Option<String>,
    /// A refresh arrived while one was in flight — re-run on completion.
    /// Bounds git-status concurrency to one subprocess per AppState.
    pub(crate) refresh_queued: bool,
    /// Bumped on every refresh kick-off; async results carrying an older
    /// generation are discarded.
    pub(crate) refresh_gen: u64,
    /// Same contract as `refresh_gen`, for diff loads.
    pub(crate) diff_gen: u64,
}

/// An in-progress group rename, driven from the group header (DEV-937).
///
/// Holds the name it started from rather than a slot index: a rename is
/// committed a keystroke later than it was begun, and by then the order may have
/// been permuted by a drag or the group emptied — a stale index would rename
/// whichever group now sits there.
pub(crate) struct GroupRename {
    pub(crate) project_idx: usize,
    /// The group's name when the rename began. The handler matches on this.
    pub(crate) from: String,
    /// What has been typed so far.
    pub(crate) buffer: String,
    /// Why the last commit attempt was refused, shown beside the field. The
    /// field stays open on a refusal so the name can be corrected rather than
    /// retyped — the same shape as the Group field in both modals.
    pub(crate) refusal: Option<String>,
}

/// Sidebar group headers: their right-click menu and their inline rename
/// (DEV-937).
///
/// One struct rather than three loose `AppState` fields, because they are one
/// interaction: the menu is what starts a rename, and only one header can be
/// doing either at a time.
#[derive(Default)]
pub(crate) struct GroupHeaderState {
    /// Right-click menu on a group header: (project index, group name, click
    /// position). The name, not a slot, for the same reason as
    /// [`GroupRename::from`].
    pub(crate) context_menu: Option<(usize, String, Point<Pixels>)>,
    /// Active inline rename. When `Some`, that header renders an editable name.
    pub(crate) rename: Option<GroupRename>,
    /// Focus handle for the inline rename field, created lazily on first use —
    /// the same lifecycle as [`DrawerState::rename_focus`].
    pub(crate) rename_focus: Option<FocusHandle>,
}

/// Drawer terminal geometry + inline-rename state.
pub(crate) struct DrawerState {
    pub(crate) height: f32,
    pub(crate) resizing: bool,
    /// Active inline tab rename: (session cursor, tab index, current buffer).
    /// When Some, the tab strip renders that tab as an editable label.
    pub(crate) rename: Option<(SessionCursor, usize, String)>,
    /// Focus handle for the inline rename input. Created lazily when rename
    /// mode first activates in a given AppState instance.
    pub(crate) rename_focus: Option<FocusHandle>,
    /// Window-space Y of the main content area's top edge, recorded during
    /// prepaint. The resize clamp needs it because the chrome stacked above the
    /// drawer (attention rows, session summary, tab strip) is dynamic — a
    /// static viewport-relative ceiling drifts as rows appear and lets the
    /// drawer overshoot the space the column actually has.
    ///
    /// `Rc<Cell<_>>` because prepaint listeners are handed `&mut App`, not
    /// `&mut Context<Self>`; routing through `Entity::update` there risks a
    /// re-entrant borrow while this view is mid-render.
    pub(crate) main_area_top: Rc<Cell<f32>>,
}

/// Outcome of loading a file into the Reader preview. Distinguishes readable
/// text from files that intentionally degrade (binary, oversized, unreadable)
/// so the UI can explain *why* nothing is shown rather than rendering noise.
pub(crate) enum PreviewKind {
    /// UTF-8 (lossy) text ready to render.
    Text(String),
    /// Contained NUL bytes — treated as binary and not rendered.
    Binary,
    /// Exceeded the preview size cap; the value is the file's byte length.
    TooLarge(u64),
    /// `stat`/`read` failed; the value is the error message.
    Unreadable(String),
}

/// A loaded Reader preview: which file, and what came back.
pub(crate) struct Preview {
    pub(crate) path: PathBuf,
    pub(crate) kind: PreviewKind,
}

/// One in-file find hit: 1-based line, and the byte offset + length of the
/// matched substring within that line's text.
#[derive(Clone, Copy)]
pub(crate) struct FindMatch {
    pub(crate) line: usize,
    pub(crate) start: usize,
    pub(crate) len: usize,
}

/// The sticky, per-session slice of Reader state: which file was open, which
/// directories were expanded, and the Markdown view mode. Snapshotted per
/// workspace root so switching sessions restores each session's own view.
#[derive(Clone, Default)]
pub(crate) struct ReaderSelection {
    pub(crate) selected_path: Option<PathBuf>,
    pub(crate) expanded_dirs: HashSet<PathBuf>,
    pub(crate) md_view_source: bool,
}

/// Reader tab file-tree + preview state.
pub(crate) struct ReaderState {
    /// File path currently selected in the Reader tab's file tree.
    pub(crate) selected_path: Option<PathBuf>,
    /// Directories expanded in the Reader tab's file tree.
    pub(crate) expanded_dirs: HashSet<PathBuf>,
    /// Cached preview of the currently selected file.
    pub(crate) preview: Option<Preview>,
    /// Right-click context menu target for the Reader file tree.
    /// Stores (right-clicked path, window-space position of the click).
    pub(crate) context_menu: Option<(PathBuf, Point<Pixels>)>,
    /// In-file find query (substring). Empty when the find bar is inactive.
    pub(crate) find_query: String,
    /// Whether the in-file find bar is visible.
    pub(crate) find_active: bool,
    /// All matches of `find_query` in the current preview, in document order.
    /// Recomputed whenever the query or file changes.
    pub(crate) find_matches: Vec<FindMatch>,
    /// Index into `find_matches` of the currently-focused hit.
    pub(crate) find_current: usize,
    /// For Markdown files: show raw source instead of the rendered view.
    /// Ignored for non-Markdown files. Reset on each file selection.
    pub(crate) md_view_source: bool,
    /// Scroll handle for the rendered-Markdown body, so the outline can scroll
    /// a heading into view (DEV-65).
    pub(crate) md_scroll: gpui::ScrollHandle,
    /// Recently opened files (most-recent first, deduped, capped). Feeds the
    /// Cmd+P empty-query view and biases fuzzy ranking.
    pub(crate) recent: Vec<PathBuf>,
    /// Target line (1-based) to reveal/scroll-to in the source view after a
    /// deep-link navigation. Cleared when the user picks a different file.
    pub(crate) reveal_line: Option<usize>,
    /// Scroll handle for the source body, so deep links can scroll a target
    /// line into view (DEV-44).
    pub(crate) source_scroll: gpui::ScrollHandle,
    /// Workspace root the live Reader fields currently reflect. Compared each
    /// frame against the active session's root to detect a session switch.
    pub(crate) active_root: Option<PathBuf>,
    /// Per-session sticky Reader selection, keyed by workspace root (DEV-66).
    pub(crate) sessions: std::collections::HashMap<PathBuf, ReaderSelection>,
}

/// A fingerprint of the sidebar's *shape*: how many projects exist, how many
/// sessions across all of them, how many archives across all of them.
///
/// Confirmation gates address their target by index, so any change to these
/// three counts can shift the thing a prompt points at. Comparing a stamp taken
/// when the prompt was armed against the current one is how a stale prompt is
/// detected.
///
/// Deliberately counts *structure only*. Session status is excluded: agent
/// statuses flip every few seconds, and a prompt that evaporated while the user
/// was still reading it would be a worse bug than the one this prevents.
pub(crate) type StructuralStamp = (usize, usize, usize);

/// Compute the stamp for a project list. Free function over a slice rather than
/// a method on `AppState` so it can be tested without standing one up.
pub(crate) fn structural_stamp(projects: &[Project]) -> StructuralStamp {
    (
        projects.len(),
        projects.iter().map(|p| p.sessions.len()).sum(),
        projects.iter().map(|p| p.archives.len()).sum(),
    )
}

/// Cluster of confirmation-gate flags.
pub(crate) struct ConfirmationState {
    /// Inline confirmation gate for the Discard action. When `Some(cursor)`
    /// the sidebar row at that cursor shows a confirm/cancel prompt instead
    /// of the usual buttons.
    pub(crate) discard: Option<SessionCursor>,
    /// Project index awaiting dirty-state confirmation before session create.
    pub(crate) dirty_session: Option<usize>,
    /// When true, a quit confirmation banner is shown because running sessions exist.
    pub(crate) quit: bool,
    /// Project index awaiting remove-project confirmation. When `Some(idx)`
    /// the project header row shows Confirm/Cancel instead of the ✕ button.
    pub(crate) remove_project: Option<usize>,
    /// Archive awaiting permanent ref deletion confirmation.
    pub(crate) delete_archive: Option<(usize, usize)>,
    /// Project index whose *entire* archive list awaits bulk-deletion
    /// confirmation. Kept separate from `delete_archive` so the two gates
    /// can never be confused for one another; arming this one clears that one.
    pub(crate) delete_all_archives: Option<usize>,
    /// The structural stamp taken when the currently-armed gate was set, or
    /// `None` when no index-carrying gate is armed. Set by
    /// `AppState::arm_confirmation`; compared by `AppState::confirmation_is_stale`.
    pub(crate) armed_at: Option<StructuralStamp>,
}

impl ConfirmationState {
    /// Is any index-carrying gate currently armed?
    ///
    /// Answering a prompt clears its own gate but leaves `armed_at` behind, so
    /// the stamp alone is not proof that a prompt is open. Staleness is only
    /// meaningful while something is actually armed.
    pub(crate) fn any_armed(&self) -> bool {
        self.discard.is_some()
            || self.dirty_session.is_some()
            || self.remove_project.is_some()
            || self.delete_archive.is_some()
            || self.delete_all_archives.is_some()
    }

    /// Clear every gate that addresses something by index, plus the stamp.
    ///
    /// `quit` is deliberately left alone: it is a global banner that names no
    /// project, session, or archive, so nothing can go stale underneath it.
    pub(crate) fn dismiss_armed(&mut self) {
        self.discard = None;
        self.dirty_session = None;
        self.remove_project = None;
        self.delete_archive = None;
        self.delete_all_archives = None;
        self.armed_at = None;
    }
}

/// Rich Sidecar (transcript view) state. Lazily created the first time the
/// Transcript tab is rendered. Rebuilt when the active session changes (the
/// tailer is scoped to one session's JSONL).
pub(crate) struct RichState {
    pub(crate) view: Option<Entity<rich::RichView>>,
    /// Reads `~/.claude/projects/<dashed-cwd>/<session>.jsonl` into `view`,
    /// and stops when dropped. `None` until the first Transcript-tab render.
    pub(crate) reading: Option<gpui::Task<()>>,
    /// The conversation `view` and `reading` were built for. Ids, not a place
    /// in the list: when a session is removed, another one takes its place.
    pub(crate) shows: Option<Shown>,
    /// Each session's message box, by session id. A box outlives the views it
    /// is drawn in, so an unsent message is still there after looking at
    /// another session. It is not saved: a restart empties it (DEV-1957).
    pub(crate) message_boxes: HashMap<String, Entity<rich::compose_bar::ComposeBar>>,
    pub(crate) suggested: crate::suggestion::Suggested,
}

/// One conversation of one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shown {
    pub(crate) session_id: String,
    pub(crate) claude_session_id: String,
}

impl Shown {
    pub(crate) fn of(session: &crate::session::Session) -> Self {
        Self {
            session_id: session.id.clone(),
            claude_session_id: session.claude_session_id().to_string(),
        }
    }
}

pub(crate) struct AppState {
    pub(crate) projects: Vec<Project>,
    pub(crate) active: Option<SessionCursor>,
    /// Id of the project the no-session overview pane describes (DEV-310).
    ///
    /// The overview only renders once `active` is `None`, so it can't derive
    /// its subject from the cursor — it has to be remembered from before the
    /// cursor was cleared. Refreshed every frame a session is selected, the
    /// same way `ReaderState::active_root` tracks the active workspace root.
    ///
    /// Held as an id rather than an index so removing or reordering projects
    /// can't leave it pointing at a different one.
    pub(crate) overview_project_id: Option<String>,
    pub(crate) pending_action: Option<PendingAction>,
    pub(crate) sidebar: SidebarState,
    pub(crate) right_panel: RightPanelState,
    pub(crate) changes: ChangesPanelState,
    /// The catch-up strip's per-session state (DEV-1353).
    pub(crate) catch_up: crate::catch_up::CatchUpState,
    /// Reopening the sessions that were running at quit (DEV-1449).
    pub(crate) reopen: crate::reopen::ui::ReopenState,
    pub(crate) drawer: DrawerState,
    pub(crate) reader: ReaderState,
    pub(crate) confirming: ConfirmationState,
    /// What closing each idle session would lose (DEV-1260). Filled by the
    /// background poller, read by the sidebar; never computed in render.
    pub(crate) loss_verdicts: crate::session::rest::VerdictCache,
    pub(crate) rich: RichState,
    pub(crate) session_panel: crate::session_panel::SessionPanelState,
    /// Absolute path to the Allele hooks.json, passed to claude via
    /// `--settings <path>` at every spawn. `None` if install_if_missing
    /// failed — in that case hooks are silently disabled and the app still
    /// functions normally.
    pub(crate) hooks_settings_path: Option<PathBuf>,
    /// Current user settings (sound/notification preferences).
    pub(crate) user_settings: Settings,
    /// Project index whose settings panel is currently open in the sidebar.
    pub(crate) editing_project_settings: Option<usize>,
    /// What the open inline project-settings panel's remote and base branch
    /// resolve to, as `(project index, resolved)`. Detection runs git, so it is
    /// computed off the foreground when the panel opens or a field changes
    /// (DEV-1510). Stale entries for another project are ignored.
    pub(crate) project_repo_resolved: Option<(usize, crate::repo_prefs::Resolved)>,
    /// Live handle to an open Settings window. Keeps ⌘, from spawning
    /// duplicates — when set, the action re-activates the existing window
    /// instead of opening a new one. Cleared when the window closes.
    pub(crate) settings_window: Option<WindowHandle<settings_window::SettingsWindowState>>,
    /// Handle to the main window, captured on the first render (DEV-415).
    ///
    /// Background tasks reach `AppState` through `Entity::update`, which
    /// yields a `Context` but *no* `Window` — see the hook-event poller in
    /// `src/main.rs`. Session creation needs both, so off-thread callers go
    /// through this handle instead; see `crate::dispatch`. `None` until the
    /// first frame is rendered.
    pub(crate) main_window: Option<WindowHandle<AppState>>,
    /// Dispatch attribution for sessions still being provisioned (DEV-415).
    ///
    /// A dispatched session's clone lands asynchronously, so its `Session`
    /// does not exist when `sessions.create` returns. Attribution is parked
    /// here by session id and applied when the session materialises —
    /// otherwise a dispatched session would appear human-started for the
    /// several seconds it takes to clone, and would stay that way if allele
    /// were quit in between.
    ///
    /// A session that a person started from a paired Mac is parked as `Human`
    /// (DEV-1194). An entry means nobody at this window asked for it, so it takes
    /// neither the keyboard nor the selection.
    pub(crate) pending_dispatch_origins:
        std::collections::HashMap<String, crate::session::SessionOrigin>,
    /// Handovers whose new session is still being made, by its id (DEV-2171).
    /// They count as done for the session that hands over. Nothing is saved
    /// before the new session exists, so a restart in between leaves the old
    /// one free to try again.
    pub(crate) pending_handovers:
        std::collections::HashMap<String, crate::dispatch::handover::Pending>,
    /// Why a dispatched session could not be made, by session id, until its
    /// request is answered. The banner holds one text, which may be about
    /// another session (DEV-1194).
    pub(crate) failed_creates: std::collections::HashMap<String, String>,
    /// Sidebar group for sessions still being provisioned (DEV-853).
    ///
    /// Parked by session id and applied when the session materialises, exactly
    /// as `pending_dispatch_origins` above and for the same reason: a clone
    /// lands asynchronously, so the modal — or the dispatch — that chose the
    /// group has returned long before there is a `Session` to put it on.
    ///
    /// Values are already interned against the owning project, so what lands on
    /// the session is the project's canonical spelling. An entry is dropped if
    /// provisioning never completes, which costs a short string per failed
    /// clone — the same trade `pending_dispatch_origins` makes.
    pub(crate) pending_session_groups: std::collections::HashMap<String, String>,
    /// The workspace this window shows (DEV-1506), or `None` for the
    /// all-projects window and test fixtures. See `crate::open_workspace`.
    pub(crate) workspace: Option<crate::open_workspace::OpenWorkspace>,
    /// This workspace window's frame, saved in its state file and restored
    /// when the workspace next opens. Always `None` in the all-projects
    /// window, which keeps its size in `settings.json`.
    pub(crate) saved_bounds: Option<crate::state::SavedBounds>,
    /// The header menu, the workspace dialogs and the close confirmation
    /// (DEV-1507).
    pub(crate) workspace_ui: crate::workspace_ui::WorkspaceUi,
    /// Transient warning shown when `git pull` on the source root fails
    /// before session creation. Auto-dismissed after a few seconds.
    pub(crate) pull_warning: Option<String>,
    /// Transient status/result banner for session-sync actions (sync-up /
    /// pull), Away's summary (DEV-1157), and the reason an agent-written link
    /// was refused (DEV-1252). Dismissed by the user or replaced by the next
    /// message.
    pub(crate) sync_notice: Option<String>,
    /// Which view the center column is currently showing.
    pub(crate) main_tab: MainTab,
    /// Local per-tab focused-time counters (DEV-1265). Observes only. One per
    /// process, shared by every window (DEV-1506).
    pub(crate) usage: crate::app_services::Shared<crate::usage::UsageTracker>,
    /// Whether the main window is the key window, kept current by the
    /// activation observer in `main.rs`. Gates the usage counters.
    pub(crate) window_focused: bool,
    /// Status text for the Browser tab panel (e.g. "Chrome is not
    /// running", "Linked to tab #…"). Updated by SyncBrowserToActiveSession
    /// and rendered by render_browser_placeholder.
    pub(crate) browser_status: String,
    /// Scratch pad compose overlay. `Some` while the overlay is visible.
    pub(crate) scratch_pad: Option<Entity<scratch_pad::ScratchPad>>,
    /// "New session with details" modal. `Some` while the overlay is visible.
    pub(crate) new_session_modal: Option<Entity<new_session_modal::NewSessionModal>>,
    /// Remote sessions: the selected row, creates in flight, the open menu
    /// (DEV-1168).
    pub(crate) remote_ui: crate::remote_sessions::RemoteUi,
    /// Sidebar search/filter input entity.
    pub(crate) sidebar_filter_input: Entity<text_input::TextInput>,
    /// Reader in-file find input entity. Its text mirrors into
    /// `ReaderState::find_query` for match highlighting.
    pub(crate) reader_find_input: Entity<text_input::TextInput>,
    /// Cmd+P fuzzy file-retrieval overlay. `Some` while open.
    pub(crate) file_palette: Option<crate::reader::palette::FilePalette>,
    /// Query input for the Cmd+P overlay. Text mirrors into palette results.
    pub(crate) file_palette_input: Entity<text_input::TextInput>,
    /// Background-built, cached workspace file index (DEV-40). Backs Cmd+P and
    /// content search so large repos stay responsive.
    pub(crate) file_index: crate::reader::index::FileIndex,
    /// Cmd+Shift+F content/symbol search overlay. `Some` while open.
    pub(crate) search: Option<crate::reader::search::SearchState>,
    /// Query input for the search overlay.
    pub(crate) search_input: Entity<text_input::TextInput>,
    /// Cmd+Shift+P global command palette. `Some` while open.
    pub(crate) command_palette: Option<crate::reader::command::CommandPalette>,
    /// Query input for the command palette.
    pub(crate) command_palette_input: Entity<text_input::TextInput>,
    /// Inline project-settings panel: base-branch override input.
    pub(crate) project_branch_input: Entity<text_input::TextInput>,
    /// Inline project-settings panel: remote-name override input.
    pub(crate) project_remote_input: Entity<text_input::TextInput>,
    /// Current sidebar filter text (lowercased for matching).
    pub(crate) sidebar_filter: String,
    /// Right-click context menu on a session row: (cursor, click position).
    pub(crate) session_context_menu: Option<(SessionCursor, Point<Pixels>)>,
    /// Right-click context menu for a project header: (project_idx, position).
    pub(crate) project_context_menu: Option<(usize, Point<Pixels>)>,
    /// Right-click menu and inline rename for a sidebar group header (DEV-937).
    pub(crate) group_headers: GroupHeaderState,
    /// "Edit session" modal for renaming/commenting an existing session.
    pub(crate) edit_session_modal: Option<Entity<new_session_modal::EditSessionModal>>,
    /// Interactive naming modal — shown when NamingMode::Interactive generates suggestions.
    pub(crate) naming_modal: Option<Entity<new_session_modal::NamingModal>>,
    /// Conversation picker, shown when a resume is ambiguous because the
    /// workspace holds several Claude conversations. See
    /// [`crate::conversations::resume_is_ambiguous`].
    pub(crate) conversation_picker:
        Option<Entity<crate::conversation_picker::ConversationPickerModal>>,
    /// The resume the picker is gating, replayed once the user has chosen.
    pub(crate) pending_conversation_choice: Option<SessionCursor>,
    /// One-shot bypass: set immediately before replaying a gated resume so the
    /// picker doesn't reopen on the choice the user just made. Consumed by
    /// `resume_session`.
    pub(crate) conversation_choice_confirmed: Option<SessionCursor>,
    /// Remote-session browser (sync pull). `Some` while the overlay is visible.
    pub(crate) remote_browser: Option<Entity<crate::remote_browser::RemoteBrowser>>,
    /// Persistent Scratch Pad submission history across all projects.
    /// Loaded from state.json on startup, appended on submit, written back
    /// on every save_state. Filtered by project when the overlay opens.
    pub(crate) scratch_pad_history: Vec<state::ScratchPadEntry>,
    /// Transient storage for a startup command that finished on a non-window
    /// context. The `SpawnStartupTerminals` action picks this up in the
    /// next render tick where `window` is available.
    pub(crate) pending_startup: Option<(
        SessionCursor,
        config::ProjectConfig,
        Option<u16>,
        PathBuf,
        crate::terminal::InitialFocus,
    )>,
    /// Transient status line for the base-infra (Traefik) lifecycle, shown
    /// in the Settings → Infrastructure pane. e.g. "Starting…", "Running",
    /// or an error message.
    pub(crate) base_infra_status: Option<String>,
    /// Set by `mark_state_dirty()`; drained by `checkpoint_persistence()`
    /// at the end of each render tick. Coalesces N mutations-per-frame
    /// into at most one state.json write. See ARCHITECTURE.md §3.4.
    pub(crate) state_dirty: bool,
    /// Same contract as `state_dirty` but for the settings.json file.
    pub(crate) settings_dirty: bool,
    /// Debounce state for `state.json` — see [`PERSIST_DEBOUNCE`].
    pub(crate) state_gate: PersistGate,
    /// Same, for `settings.json`. Written far less often — every call site is
    /// a discrete user action, not a per-frame mutation — but the write is the
    /// same kind of foreground filesystem work (DEV-623).
    pub(crate) settings_gate: PersistGate,
    /// True when a deferred flush timer is already pending, so a state that
    /// stays dirty across many frames schedules one timer, not one per frame.
    pub(crate) persist_flush_scheduled: bool,
    /// Persistence backends for settings.json and state.json. Arc-cloned
    /// into background tasks so they can write without borrowing AppState.
    /// See `src/repositories.rs` and ARCHITECTURE.md §3.3.
    pub(crate) repos: crate::repositories::Repositories,
    /// OS-abstraction layer. Arc-cloned per subsystem; detected once at
    /// startup. Background tasks get cheap Arc clones. See
    /// ARCHITECTURE.md §3.2 + §4.1.
    pub(crate) platform: crate::platform::Platform,
    /// This machine's remote endpoint: pairing, trusted peers, the listener
    /// (DEV-1160). Cheap to clone into the Settings window.
    pub(crate) remote: crate::remote::RemoteService,
    /// Sessions on paired Macs open in tabs (DEV-1167).
    pub(crate) remote_tabs: crate::remote_tab::RemoteTabs,
    /// Host side of the status feed paired clients subscribe to (DEV-1162).
    /// A cheap clone handle: the transport holds its own copy.
    pub(crate) status_feed: crate::status_feed::StatusFeed,
    /// This window's share of `status_feed` (DEV-1506): one feed per process,
    /// each window publishing its own sessions into it.
    pub(crate) feed_part: u64,
    /// The pairing request waiting for approval, if any, for the main
    /// window's banner (DEV-1188).
    pub(crate) pairing_alert: crate::pairing_alert::PairingAlert,
    /// Self-update from GitHub Releases: what is staged, and the prompt
    /// (DEV-1494). One per process, shared by every window (DEV-1506).
    pub(crate) update: crate::app_services::Shared<crate::update::Updater>,
    /// Set by the Debug menu or agent request-file watcher.
    pub(crate) capture_ui_requested: bool,
    /// The decision list: questions sessions posted for the developer, their
    /// answers, and the strip's view state (DEV-1267). One list per process,
    /// shared by every window; each window shows its own sessions' questions
    /// (DEV-1506).
    pub(crate) decisions: crate::app_services::Shared<crate::decisions::Decisions>,
}

/// How long to wait between `state.json` writes.
///
/// The file is a crash-recovery snapshot, not a transaction log: losing half a
/// second of sidebar state to a hard kill is immaterial, while writing it on
/// every frame is not. Measured at 0.3ms idle but **37ms under the disk load a
/// dispatch creates** — per frame, against a 16ms budget at 60fps. Quitting
/// flushes synchronously, so an orderly exit loses nothing (DEV-609).
pub(crate) const PERSIST_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(500);

/// Whether a write is due, given when the last one happened.
///
/// Pure, so the cadence can be tested without a clock or a filesystem.
pub(crate) fn persist_is_due(last: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    match last {
        None => true,
        Some(last) => now.duration_since(last) >= PERSIST_DEBOUNCE,
    }
}

/// Debounce bookkeeping for one persisted file.
#[derive(Default)]
pub(crate) struct PersistGate {
    /// When the last write started. `None` until the first one.
    pub(crate) written_at: Option<std::time::Instant>,
    /// True while a background write is running, so two writes can never race
    /// to rename over the same path.
    pub(crate) in_flight: bool,
}

impl AppState {
    /// Flag that persisted state (`state.json`) has been mutated and
    /// should be written on the next `checkpoint_persistence()` call.
    /// Do NOT call `save_state()` directly — see ARCHITECTURE.md §7.2.
    pub(crate) fn mark_state_dirty(&mut self) {
        self.state_dirty = true;
        // Every add, remove, rename and status change ends here, so this is
        // the one trigger the status feed needs (DEV-1162). The publisher
        // diffs, so a call that changed nothing it reports costs a compare.
        self.publish_status_feed();
    }

    /// Republish the status feed from the current sessions. Cheap and
    /// idempotent; see [`crate::status_feed::StatusFeed::publish`].
    pub(crate) fn publish_status_feed(&self) {
        self.status_feed.publish_part(
            self.feed_part,
            crate::status_feed::host::entries_from_projects(&self.projects),
        );
    }

    /// Flag that user settings (`settings.json`) have been mutated
    /// and should be written on the next `checkpoint_persistence()`.
    /// Do NOT call `save_settings()` directly — see ARCHITECTURE.md §7.2.
    pub(crate) fn mark_settings_dirty(&mut self) {
        self.settings_dirty = true;
    }

    /// Drain the dirty flags and flush pending writes. Called once at the end
    /// of every `Render::render` tick.
    ///
    /// Coalescing used to be per-frame only, which meant a state that stayed
    /// dirty — resuming sessions, hook events, a dispatch churning
    /// `loading_sessions` — wrote the whole file every frame. See
    /// [`PERSIST_DEBOUNCE`] (DEV-609).
    pub(crate) fn checkpoint_persistence(&mut self, cx: &mut gpui::Context<Self>) {
        if self.state_dirty {
            self.flush_state(cx);
        }
        if self.settings_dirty {
            self.flush_settings(cx);
        }
        let decisions_dirty = self.decisions.borrow().dirty;
        if decisions_dirty {
            self.flush_decisions(cx);
        }
    }

    /// Write `settings.json` off the foreground, on the same terms as
    /// [`flush_state`](Self::flush_state).
    ///
    /// Measured at 0.1ms idle and 9.5ms under the disk load a dispatch creates
    /// — a single hitch on mouse-up rather than the per-frame storm `state.json`
    /// had, since every caller is a discrete user action (DEV-623).
    fn flush_settings(&mut self, cx: &mut gpui::Context<Self>) {
        if self.settings_gate.in_flight {
            return;
        }
        if !persist_is_due(self.settings_gate.written_at, std::time::Instant::now()) {
            self.schedule_persist_flush(cx);
            return;
        }

        self.settings_dirty = false;
        self.settings_gate.written_at = Some(std::time::Instant::now());
        self.settings_gate.in_flight = true;

        let snapshot = self.settings_snapshot();
        self.share_settings(&snapshot, cx);
        let workspace = self.take_workspace_snapshot();
        let repo = self.repos.settings.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    if let Err(e) = repo.save(&snapshot) {
                        tracing::warn!("Failed to save settings.json: {e}");
                    }
                    if let Some(open) = workspace {
                        crate::open_workspace::save_workspace(&open);
                    }
                })
                .await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.settings_gate.in_flight = false;
                if this.settings_dirty {
                    this.schedule_persist_flush(cx);
                }
            });
        })
        .detach();
    }

    /// Hand what this window is about to write to `settings.json` to every
    /// other open window (DEV-1506). Each window keeps its own copy of
    /// Allele's settings; without this, the next window to save would write
    /// its stale copy over the change. Window-level values (sidebar width,
    /// drawer height) live in each window's own state, so they are not
    /// disturbed.
    fn share_settings(&self, snapshot: &Settings, cx: &mut gpui::Context<Self>) {
        for other in crate::open_windows::others(cx) {
            other.update(cx, |other, cx| {
                other.user_settings = snapshot.clone();
                cx.notify();
            });
        }
    }

    /// Write `state.json` if one is due; otherwise make sure one is coming.
    ///
    /// The write itself goes to the background executor. Serialising is
    /// in-memory and stays here; the write is the part that blocks, and it was
    /// blocking the thread that draws.
    fn flush_state(&mut self, cx: &mut gpui::Context<Self>) {
        if self.state_gate.in_flight {
            // Stays dirty. The in-flight write reschedules on completion, so
            // the newest state still lands.
            return;
        }
        if !persist_is_due(self.state_gate.written_at, std::time::Instant::now()) {
            self.schedule_persist_flush(cx);
            return;
        }

        self.state_dirty = false;
        self.state_gate.written_at = Some(std::time::Instant::now());
        self.state_gate.in_flight = true;

        let snapshot = self.state_snapshot();
        let repo = self.repos.state.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    if let Err(e) = repo.save(&snapshot) {
                        tracing::warn!("Failed to save state.json: {e}");
                    }
                })
                .await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.state_gate.in_flight = false;
                if this.state_dirty {
                    this.schedule_persist_flush(cx);
                }
            });
        })
        .detach();
    }

    /// Guarantee a deferred write lands even if rendering stops.
    ///
    /// Without this, a change made in the last 500ms before the app goes idle
    /// would sit dirty until something else happened to trigger a frame.
    pub(crate) fn schedule_persist_flush(&mut self, cx: &mut gpui::Context<Self>) {
        if self.persist_flush_scheduled {
            return;
        }
        self.persist_flush_scheduled = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PERSIST_DEBOUNCE).await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.persist_flush_scheduled = false;
                this.checkpoint_persistence(cx);
            });
        })
        .detach();
    }

    /// Quit Allele from this window, the one the quit dialog is over: it and
    /// every other open window record what to reopen next launch (DEV-1449)
    /// and write what they have, then the process exits (DEV-1506).
    /// Debounced writes must land before exit.
    ///
    /// The dialog's ticks cover every window (DEV-1507), so the others take
    /// this window's answers, and the workspaces ticked to reopen are written
    /// for the next launch to open again.
    pub(crate) fn quit_every_window(&mut self, cx: &mut gpui::Context<Self>) {
        let reopen = self.reopen.tick();
        let carry = self.carry_on_tick();
        self.record_orderly_quit();
        self.flush_persistence_blocking();
        let others = crate::open_windows::others(cx);
        let mut windows = vec![self.reopen_entry()];
        for other in &others {
            other.update(cx, |other, _cx| {
                other.record_quit_answered(reopen, carry);
                other.flush_persistence_blocking();
                windows.push(other.reopen_entry());
            });
        }
        crate::workspace_ui::closing::remember(crate::workspace_ui::closing::to_reopen(windows));
        crate::startup::actions::exit(cx);
    }

    /// Write anything outstanding right now, blocking the caller.
    ///
    /// Only for quit. The debounce means up to [`PERSIST_DEBOUNCE`] of changes
    /// may not have reached disk, and the process is about to stop existing —
    /// so an orderly exit pays the write rather than losing the state.
    pub(crate) fn flush_persistence_blocking(&mut self) {
        self.usage.borrow_mut().flush();
        if self.state_dirty {
            self.save_state();
            self.state_dirty = false;
        }
        if self.settings_dirty {
            self.save_settings();
            self.settings_dirty = false;
        }
        let mut decisions = self.decisions.borrow_mut();
        if decisions.dirty && !decisions.save_blocked {
            if let Err(e) = self.repos.decisions.save(&decisions.book) {
                tracing::warn!("Failed to save decisions.json: {e}");
            }
            decisions.dirty = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{persist_is_due, structural_stamp, ConfirmationState, PERSIST_DEBOUNCE};

    /// DEV-609: writes are debounced across frames, not merely within one.
    ///
    /// A state that stays dirty — someone resuming sessions while a dispatch
    /// churns `loading_sessions` — used to rewrite the whole file every frame,
    /// at 37ms a write under that load against a 16ms frame budget.
    #[test]
    fn the_first_write_is_due_and_the_next_is_not() {
        let now = std::time::Instant::now();
        assert!(persist_is_due(None, now), "nothing written yet");
        assert!(!persist_is_due(Some(now), now), "not twice in a frame");
    }

    #[test]
    fn a_write_is_due_again_once_the_window_has_passed() {
        let now = std::time::Instant::now();
        let earlier = now
            .checked_sub(PERSIST_DEBOUNCE + std::time::Duration::from_millis(1))
            .expect("representable");
        assert!(persist_is_due(Some(earlier), now));
    }

    /// The window bounds what a hard kill can lose. An orderly quit flushes
    /// synchronously, so this only governs a crash — and it must stay small
    /// enough that the loss is immaterial, large enough to stop per-frame
    /// writes.
    #[test]
    fn the_debounce_window_is_bounded_at_both_ends() {
        assert!(PERSIST_DEBOUNCE >= std::time::Duration::from_millis(100));
        assert!(PERSIST_DEBOUNCE <= std::time::Duration::from_secs(1));
    }
    use crate::actions::{
        ArchiveAction, PendingAction, ProjectAction, SessionAction, SessionCursor,
    };
    use crate::project::Project;
    use crate::session::Session;
    use crate::state::ArchivedSession;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    fn session() -> Session {
        let now = SystemTime::now();
        Session::suspended_from_persisted(
            "id".into(),
            "label".into(),
            now,
            now,
            Duration::ZERO,
            None,
            crate::session::Orchestration::Full,
        )
    }

    fn archive() -> ArchivedSession {
        ArchivedSession {
            id: "arch".into(),
            project_id: "proj".into(),
            label: "archived".into(),
            archived_at: 0,
            orchestration: None,
            handover: Default::default(),
        }
    }

    fn project(sessions: usize, archives: usize) -> Project {
        let mut p = Project::new("proj".into(), PathBuf::from("/tmp/proj"));
        p.sessions = (0..sessions).map(|_| session()).collect();
        p.archives = (0..archives).map(|_| archive()).collect();
        p
    }

    fn armed_state() -> ConfirmationState {
        ConfirmationState {
            discard: None,
            dirty_session: None,
            quit: false,
            remove_project: None,
            delete_archive: None,
            delete_all_archives: None,
            armed_at: None,
        }
    }

    #[test]
    fn stamp_counts_projects_sessions_and_archives() {
        let projects = vec![project(2, 1), project(3, 0)];
        assert_eq!(structural_stamp(&projects), (2, 5, 1));
    }

    #[test]
    fn stamp_is_stable_when_nothing_structural_changes() {
        let mut projects = vec![project(2, 1)];
        let before = structural_stamp(&projects);
        // Renaming and re-labelling touch no count. Status churn must not
        // dismiss a prompt, which is the whole point of counting shape only.
        projects[0].name = "renamed".into();
        assert_eq!(structural_stamp(&projects), before);
    }

    #[test]
    fn stamp_changes_when_an_archive_is_removed() {
        let mut projects = vec![project(1, 3)];
        let before = structural_stamp(&projects);
        projects[0].archives.clear();
        assert_ne!(structural_stamp(&projects), before);
    }

    #[test]
    fn stamp_changes_when_a_session_is_appended() {
        // An append shifts no existing index, but still dismisses. Deliberate:
        // an unnecessary re-click is cheaper than a misdirected delete.
        let mut projects = vec![project(1, 0)];
        let before = structural_stamp(&projects);
        projects[0].sessions.push(session());
        assert_ne!(structural_stamp(&projects), before);
    }

    #[test]
    fn stamp_cannot_see_a_reorder() {
        // Documents the known blind spot the reorder handlers cover by hand.
        let projects = vec![project(1, 0), project(2, 0)];
        let reordered = vec![project(2, 0), project(1, 0)];
        assert_eq!(structural_stamp(&projects), structural_stamp(&reordered));
    }

    #[test]
    fn nothing_armed_by_default() {
        assert!(!armed_state().any_armed());
    }

    #[test]
    fn each_index_carrying_gate_counts_as_armed() {
        let cursor = SessionCursor {
            project_idx: 0,
            session_idx: 0,
        };
        let cases: Vec<Box<dyn Fn(&mut ConfirmationState)>> = vec![
            Box::new(move |c| c.discard = Some(cursor)),
            Box::new(|c| c.dirty_session = Some(0)),
            Box::new(|c| c.remove_project = Some(0)),
            Box::new(|c| c.delete_archive = Some((0, 0))),
            Box::new(|c| c.delete_all_archives = Some(0)),
        ];
        for arm in cases {
            let mut state = armed_state();
            arm(&mut state);
            assert!(state.any_armed());
        }
    }

    #[test]
    fn quit_banner_is_not_an_armed_gate() {
        // `quit` names no project or session, so nothing can go stale under it
        // and `dismiss_armed` must leave it standing.
        let mut state = armed_state();
        state.quit = true;
        assert!(!state.any_armed());
        state.dismiss_armed();
        assert!(state.quit);
    }

    #[test]
    fn dismiss_clears_every_gate_and_the_stamp() {
        let cursor = SessionCursor {
            project_idx: 1,
            session_idx: 2,
        };
        let mut state = armed_state();
        state.discard = Some(cursor);
        state.dirty_session = Some(1);
        state.remove_project = Some(1);
        state.delete_archive = Some((1, 2));
        state.delete_all_archives = Some(1);
        state.armed_at = Some((1, 2, 3));

        state.dismiss_armed();

        assert!(!state.any_armed());
        assert!(state.armed_at.is_none());
    }

    #[test]
    fn only_confirmation_gated_actions_are_droppable() {
        let gated: Vec<PendingAction> = vec![
            SessionAction::DiscardSession {
                project_idx: 0,
                session_idx: 0,
            }
            .into(),
            SessionAction::ProceedDirtySession(0).into(),
            ArchiveAction::DeleteArchive {
                project_idx: 0,
                archive_idx: 0,
            }
            .into(),
            ArchiveAction::DeleteAllArchives { project_idx: 0 }.into(),
            ProjectAction::RemoveProject(0).into(),
        ];
        for action in gated {
            assert!(action.needs_confirmation(), "{action:?} should be gated");
        }
    }

    #[test]
    fn requesting_and_cancelling_are_not_gated_actions() {
        // These arm or clear a prompt. Dropping them on a stale stamp would
        // strand the user with a prompt they cannot dismiss.
        let ungated: Vec<PendingAction> = vec![
            SessionAction::RequestDiscardSession {
                project_idx: 0,
                session_idx: 0,
            }
            .into(),
            SessionAction::CancelDiscard.into(),
            ArchiveAction::RequestDeleteAllArchives { project_idx: 0 }.into(),
            ArchiveAction::CancelDeleteAllArchives.into(),
            ArchiveAction::CancelDeleteArchive.into(),
            ProjectAction::CancelRemoveProject.into(),
            ArchiveAction::RestoreArchive {
                project_idx: 0,
                archive_idx: 0,
            }
            .into(),
        ];
        for action in ungated {
            assert!(
                !action.needs_confirmation(),
                "{action:?} should not be gated"
            );
        }
    }
}

/// Test-only harness that stands an `AppState` up under GPUI with in-memory
/// repositories. See ARCHITECTURE.md §5.6 for the extension recipe.
#[cfg(test)]
pub(crate) mod fixture {
    use std::collections::HashSet;
    use std::sync::Arc;

    use gpui::{AppContext as _, Context, TestAppContext, Window, WindowHandle};

    use super::{
        AppState, ChangesPanelState, ConfirmationState, DrawerState, MainTab, ReaderState,
        RichState, RightPanelState, SidebarState, DRAWER_MIN_HEIGHT, RIGHT_SIDEBAR_MIN_WIDTH,
        SIDEBAR_MIN_WIDTH,
    };
    use crate::actions::PendingAction;
    use crate::project::Project;
    use crate::repositories::fakes::{InMemorySettingsRepository, InMemoryStateRepository};
    use crate::repositories::Repositories;
    use crate::settings::Settings;
    use crate::state::PersistedState;
    use crate::text_input;

    /// A live `AppState` in a headless GPUI window, plus handles on the fakes
    /// behind `AppState.repos` so a test can assert what was persisted.
    ///
    /// Deliberately *not* a full replica of the production window: the text
    /// inputs are created bare, without the `cx.subscribe` wiring `main.rs`
    /// attaches, and no terminals are spawned. Handlers that spawn a PTY or
    /// shell out to git are out of scope — this fixture exists for the
    /// state-transition half of the dispatcher.
    pub(crate) struct Fixture {
        pub(crate) window: WindowHandle<AppState>,
        /// The fake behind `AppState.repos.settings`.
        pub(crate) settings: Arc<InMemorySettingsRepository>,
        /// The fake behind `AppState.repos.state`.
        pub(crate) state: Arc<InMemoryStateRepository>,
    }

    /// What the fixture starts with. Defaults are "empty app, default
    /// settings"; a test overrides only the fields it cares about.
    #[derive(Default)]
    pub(crate) struct FixtureSpec {
        pub(crate) projects: Vec<Project>,
        pub(crate) settings: Settings,
        pub(crate) state: PersistedState,
        pub(crate) active: Option<crate::actions::SessionCursor>,
    }

    impl Fixture {
        /// Empty app: no projects, default settings, nothing active.
        pub(crate) fn new(cx: &mut TestAppContext) -> Self {
            Self::build(FixtureSpec::default(), cx)
        }

        /// App pre-loaded with `projects`, everything else defaulted.
        pub(crate) fn with_projects(projects: Vec<Project>, cx: &mut TestAppContext) -> Self {
            Self::build(
                FixtureSpec {
                    projects,
                    ..FixtureSpec::default()
                },
                cx,
            )
        }

        pub(crate) fn build(spec: FixtureSpec, cx: &mut TestAppContext) -> Self {
            let settings_repo = Arc::new(InMemorySettingsRepository::new(spec.settings.clone()));
            let state_repo = Arc::new(InMemoryStateRepository::new(spec.state.clone()));

            let repos = Repositories {
                settings: settings_repo.clone(),
                state: state_repo.clone(),
                decisions: Arc::new(
                    crate::repositories::fakes::InMemoryDecisionsRepository::default(),
                ),
            };

            let user_settings = spec.settings;
            let projects = spec.projects;
            let active = spec.active;
            let scratch_pad_history = spec.state.scratch_pad_history.clone();

            let window = cx.add_window(move |_window, cx| {
                let input = |cx: &mut Context<AppState>| {
                    cx.new(|cx| text_input::TextInput::new(cx, "", ""))
                };

                AppState {
                    projects,
                    active,
                    overview_project_id: None,
                    pending_action: None,
                    sidebar: SidebarState {
                        visible: user_settings.sidebar_visible,
                        width: user_settings.sidebar_width.max(SIDEBAR_MIN_WIDTH),
                        resizing: false,
                    },
                    right_panel: RightPanelState {
                        visible: user_settings.right_sidebar_visible,
                        width: user_settings
                            .right_sidebar_width
                            .max(RIGHT_SIDEBAR_MIN_WIDTH),
                        resizing: false,
                    },
                    changes: ChangesPanelState::default(),
                    catch_up: Default::default(),
                    session_panel: Default::default(),
                    reopen: Default::default(),
                    drawer: DrawerState {
                        height: user_settings.drawer_height.max(DRAWER_MIN_HEIGHT),
                        resizing: false,
                        rename: None,
                        rename_focus: None,
                        main_area_top: Default::default(),
                    },
                    reader: ReaderState {
                        selected_path: None,
                        expanded_dirs: HashSet::new(),
                        preview: None,
                        context_menu: None,
                        find_query: String::new(),
                        find_active: false,
                        find_matches: Vec::new(),
                        find_current: 0,
                        md_view_source: false,
                        md_scroll: gpui::ScrollHandle::new(),
                        recent: Vec::new(),
                        reveal_line: None,
                        source_scroll: gpui::ScrollHandle::new(),
                        active_root: None,
                        sessions: std::collections::HashMap::new(),
                    },
                    confirming: ConfirmationState {
                        discard: None,
                        dirty_session: None,
                        quit: false,
                        remove_project: None,
                        delete_archive: None,
                        delete_all_archives: None,
                        armed_at: None,
                    },
                    loss_verdicts: Default::default(),
                    rich: RichState {
                        view: None,
                        reading: None,
                        shows: None,
                        message_boxes: Default::default(),
                        suggested: Default::default(),
                    },
                    hooks_settings_path: None,
                    editing_project_settings: None,
                    project_repo_resolved: None,
                    user_settings,
                    settings_window: None,
                    main_window: None,
                    pending_dispatch_origins: Default::default(),
                    pending_handovers: Default::default(),
                    failed_creates: Default::default(),
                    pending_session_groups: Default::default(),
                    workspace: None,
                    saved_bounds: None,
                    workspace_ui: Default::default(),
                    pull_warning: None,
                    sync_notice: None,
                    pairing_alert: Default::default(),
                    update: Default::default(),
                    main_tab: MainTab::Claude,
                    usage: crate::app_services::shared(crate::usage::UsageTracker::load(None)),
                    window_focused: true,
                    browser_status: String::new(),
                    scratch_pad: None,
                    new_session_modal: None,
                    remote_ui: Default::default(),
                    sidebar_filter_input: input(cx),
                    reader_find_input: input(cx),
                    file_palette: None,
                    file_palette_input: input(cx),
                    file_index: Default::default(),
                    search: None,
                    search_input: input(cx),
                    command_palette: None,
                    command_palette_input: input(cx),
                    project_branch_input: input(cx),
                    project_remote_input: input(cx),
                    sidebar_filter: String::new(),
                    session_context_menu: None,
                    project_context_menu: None,
                    group_headers: Default::default(),
                    edit_session_modal: None,
                    naming_modal: None,
                    conversation_picker: None,
                    pending_conversation_choice: None,
                    conversation_choice_confirmed: None,
                    remote_browser: None,
                    scratch_pad_history,
                    pending_startup: None,
                    base_infra_status: None,
                    state_dirty: false,
                    settings_dirty: false,
                    state_gate: Default::default(),
                    settings_gate: Default::default(),
                    persist_flush_scheduled: false,
                    repos,
                    // `detect()` is pure — it builds the adapter bundle without
                    // touching the process-wide `OnceLock`, so tests never
                    // depend on startup having installed the global.
                    platform: crate::platform::Platform::for_tests(),
                    remote: crate::remote::RemoteService::offline(&Default::default()),
                    remote_tabs: Default::default(),
                    capture_ui_requested: false,
                    decisions: Default::default(),
                    status_feed: Default::default(),
                    feed_part: 0,
                }
            });

            // Registered like a real window, so per-process code that looks
            // windows up (dispatch routing, the decision sweep) finds it, and
            // a test can stand two windows side by side (DEV-1506).
            cx.update(|cx| {
                let state = window
                    .update(cx, |_, _, cx| cx.entity())
                    .expect("fixture window is live");
                crate::open_windows::register(cx, window, &state, None);
            });

            Self {
                window,
                settings: settings_repo,
                state: state_repo,
            }
        }

        /// Run `f` against the live `AppState` with a real `Window` in hand.
        pub(crate) fn update<R>(
            &self,
            cx: &mut TestAppContext,
            f: impl FnOnce(&mut AppState, &mut Window, &mut Context<AppState>) -> R,
        ) -> R {
            self.window
                .update(cx, f)
                .expect("fixture window is still open")
        }

        /// Enqueue `action` and drain it exactly as the render tick does.
        /// This is the handler-level entry point: it goes through
        /// `dispatch_pending_action`, so the stale-confirmation guard and the
        /// refocus epilogue run too.
        ///
        /// Returns `(state_dirty, settings_dirty)` **as the handler left
        /// them**, read in the same update block. Read them later and you may
        /// read zeroes: a handler that calls `cx.notify()` schedules a redraw,
        /// and the real `Render::render` ends in `checkpoint_persistence()`,
        /// so the flags can already have been drained into the repos by the
        /// time the next `update` runs. That is the production coordinator
        /// working, not a fixture artefact — but it means persistence *intent*
        /// has to be captured in-band.
        pub(crate) fn dispatch(
            &self,
            action: impl Into<PendingAction>,
            cx: &mut TestAppContext,
        ) -> (bool, bool) {
            self.update(cx, |state, window, cx| {
                state.pending_action = Some(action.into());
                state.dispatch_pending_action(window, cx);
                (state.state_dirty, state.settings_dirty)
            })
        }

        /// Run the persistence coordinator, as the end of a render tick would.
        /// Writes land in the in-memory repos, never on disk.
        ///
        /// The write itself is handed to the background executor (DEV-609), so
        /// the repos are untouched until that task runs — parking here keeps
        /// this helper's contract true for callers that assert `save_count()`
        /// on the next line.
        ///
        /// Parking drains a write that is *due*. It does not advance the
        /// [`PERSIST_DEBOUNCE`] timer, so a checkpoint that re-dirties within
        /// 500ms of the last one defers to a scheduled flush and lands no
        /// write here. No test needs that yet; one that does should advance
        /// the clock rather than park harder.
        pub(crate) fn checkpoint(&self, cx: &mut TestAppContext) {
            self.update(cx, |state, _window, cx| state.checkpoint_persistence(cx));
            cx.run_until_parked();
        }

        /// `(state_dirty, settings_dirty)` right now. For a handler's own
        /// intent prefer [`Fixture::dispatch`]'s return value — see its note
        /// on redraws draining the flags first.
        #[allow(dead_code)]
        pub(crate) fn dirty_flags(&self, cx: &mut TestAppContext) -> (bool, bool) {
            self.update(cx, |state, _window, _cx| {
                (state.state_dirty, state.settings_dirty)
            })
        }
    }
}
