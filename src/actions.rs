//! Command-pattern types for deferred `AppState` mutations.
//!
//! GPUI listeners borrow the render tree while they run, so they can't mutate
//! `AppState` directly — see `ARCHITECTURE.md` §3.1 and the "what NOT to do"
//! note in §7.5. Instead, listeners enqueue a [`PendingAction`] on
//! `AppState.pending_action`; the next render tick drains it before building
//! the tree.
//!
//! `PendingAction` is a thin wrapper over per-family sub-enums so each family
//! (session / archive / drawer / sidebar / project / settings / browser /
//! overlay) can be dispatched and evolved independently. Call sites
//! construct a family variant and convert with `.into()`.

use std::path::PathBuf;

use crate::naming;
use crate::settings;
use crate::sidebar::row_order::RowKey;

#[derive(Debug)]
pub enum PendingAction {
    Session(SessionAction),
    Archive(ArchiveAction),
    Drawer(DrawerAction),
    Sidebar(SidebarAction),
    Project(ProjectAction),
    Settings(SettingsAction),
    Browser(BrowserAction),
    Overlay(OverlayAction),
    RemoteTab(crate::remote_tab::RemoteTabAction),
}

impl PendingAction {
    /// Is this action only reachable by answering a confirmation prompt?
    ///
    /// These are the destructive ones a confirm strip authorises. Each carries
    /// the index the prompt was armed with, so if that prompt has gone stale
    /// the action must be dropped rather than applied to whatever now occupies
    /// the slot. Everything else is dispatched normally — a stale prompt is no
    /// reason to swallow an unrelated click.
    pub fn needs_confirmation(&self) -> bool {
        matches!(
            self,
            PendingAction::Session(
                SessionAction::DiscardSession { .. } | SessionAction::ProceedDirtySession(_)
            ) | PendingAction::Archive(
                ArchiveAction::DeleteArchive { .. } | ArchiveAction::DeleteAllArchives { .. }
            ) | PendingAction::Project(ProjectAction::RemoveProject(_))
        )
    }
}

/// Session lifecycle — create, close, select, resume, edit, pin, reveal.
#[derive(Debug)]
pub enum SessionAction {
    NewSessionInActiveProject,
    CloseActiveSession,
    FocusActive,
    AddSessionToProject(usize), // project index
    /// Open the "New session with details" modal for a project.
    OpenNewSessionModal(usize),
    /// Create, interrupt, discard or select a session on a paired Mac
    /// (DEV-1168). Human clicks only — see `crate::remote_sessions`.
    Remote(crate::remote_sessions::RemoteSessionAction),
    /// Create a session with custom details from the modal.
    AddSessionWithDetails {
        project_idx: usize,
        label: String,
        branch_slug: Option<String>,
        agent_id: Option<String>,
        initial_prompt: Option<String>,
        /// Skip the project's startup command, drawer terminals, preview URL,
        /// and shutdown command for this session. See DEV-400.
        orchestration: crate::session::Orchestration,
        /// Sidebar group for the new session, trimmed; `None` for ungrouped
        /// (DEV-853). Not yet interned — the handler resolves it against the
        /// project so the first spelling the project saw is the one stored.
        group: Option<String>,
    },
    /// Kill the PTY, keep the clone, mark Suspended. Next click cold-resumes.
    CloseSessionKeepClone {
        project_idx: usize,
        session_idx: usize,
    },
    /// Ask for confirmation before discarding — sets `confirming_discard`.
    RequestDiscardSession {
        project_idx: usize,
        session_idx: usize,
    },
    /// Cancel an in-flight discard confirmation.
    CancelDiscard,
    /// Archive every idle session whose verdict is "nothing unique"
    /// (DEV-1260). Not confirmation-gated: each one goes to an archive ref
    /// it can be restored from, and none of them holds unique work.
    PutToRest,
    /// Away: request Claude Code's remote control from every live Claude
    /// session, queueing those it is not yet safe to type into (DEV-1157).
    RequestRemoteControlAll,
    /// Permanently delete the clone and remove the session from state.
    DiscardSession {
        project_idx: usize,
        session_idx: usize,
    },
    SelectSession {
        project_idx: usize,
        session_idx: usize,
    },
    /// Proceed with session creation despite dirty canonical.
    ProceedDirtySession(usize),
    /// Cancel dirty-state session creation.
    CancelDirtySession,
    /// Auto-resume a session after launch. Fires once from the first render
    /// tick so `resume_session` has a valid `window` / `cx`.
    /// Reopen the conversation picker for a session on demand, regardless of
    /// whether Allele considers the resume ambiguous.
    ChooseConversation {
        project_idx: usize,
        session_idx: usize,
    },
    ResumeSession {
        project_idx: usize,
        session_idx: usize,
    },
    /// Spawn drawer terminals after an async startup command completes.
    /// The config is stored transiently on `AppState.pending_startup`.
    SpawnStartupTerminals(SessionCursor),
    /// Re-run the per-project `startup` command for a session whose startup
    /// previously timed out. Clears the error and re-enters `apply_project_config`.
    RetryStartup {
        project_idx: usize,
        session_idx: usize,
    },
    /// Open the edit-session modal for a given session.
    EditSession {
        project_idx: usize,
        session_idx: usize,
    },
    /// Reveal the session's clone path (or source path) in Finder.
    RevealSessionInFinder {
        project_idx: usize,
        session_idx: usize,
    },
    /// Copy the session's clone path to the clipboard.
    CopySessionPath {
        project_idx: usize,
        session_idx: usize,
    },
    /// Move a session's row within its project (drag-and-drop reorder).
    ///
    /// Since DEV-937 a drop on a row in a *different* group also retags the
    /// session to that row's group, so the gesture means "put it here" in full
    /// rather than only within one group. A session on a paired Mac moves only
    /// among the rows of its group, which is that Mac's to change (DEV-2029).
    ReorderRow {
        project_idx: usize,
        from: RowKey,
        to: RowKey,
    },
    /// Put a session in a group, or take it out of one (DEV-937).
    ///
    /// Emitted by dropping a session row on a group header — a header has no
    /// position among the rows, so this changes the group and nothing else. The
    /// name is interned by the handler, as every other assignment is.
    RegroupSession {
        project_idx: usize,
        session_idx: usize,
        /// `None` returns the session to the ungrouped block.
        group: Option<String>,
    },
    /// Toggle the pinned state of a session.
    TogglePinSession {
        project_idx: usize,
        session_idx: usize,
    },
    /// Apply edits from the edit-session modal.
    ApplySessionEdit {
        project_idx: usize,
        session_idx: usize,
        label: String,
        branch_slug: Option<String>,
        comment: Option<String>,
        pinned: bool,
        orchestration: crate::session::Orchestration,
        /// Sidebar group, trimmed; `None` clears it and returns the session to
        /// the ungrouped block (DEV-853). Interned by the handler.
        group: Option<String>,
    },
}

/// Archive refs — delete / restore a session that has been archived.
#[derive(Debug)]
pub enum ArchiveAction {
    /// Arm the inline confirmation gate before permanently deleting a ref.
    RequestDeleteArchive {
        project_idx: usize,
        archive_idx: usize,
    },
    /// Cancel archive deletion confirmation.
    CancelDeleteArchive,
    /// Arm the inline confirmation gate before deleting *every* archive ref
    /// belonging to one project.
    RequestDeleteAllArchives { project_idx: usize },
    /// Cancel the bulk archive deletion confirmation.
    CancelDeleteAllArchives,
    /// Delete every archive ref for a project.
    DeleteAllArchives { project_idx: usize },
    /// Delete an archive ref.
    DeleteArchive {
        project_idx: usize,
        archive_idx: usize,
    },
    /// Reactivate an archived session: clone canonical, check the archived
    /// work out onto a fresh branch, and re-add it as a suspended session.
    RestoreArchive {
        project_idx: usize,
        archive_idx: usize,
    },
}

/// Bottom drawer terminal tabs — toggle, spawn, rename, close.
#[derive(Debug)]
pub enum DrawerAction {
    /// Toggle the bottom drawer terminal panel.
    ToggleDrawer,
    /// Create a new drawer terminal tab in the active session.
    NewDrawerTab,
    /// Switch the active drawer tab.
    SwitchDrawerTab(usize),
    /// Close a drawer tab by index. Closing the last tab hides the drawer.
    CloseDrawerTab(usize),
    /// Enter rename mode for a drawer tab.
    StartRenameDrawerTab(usize),
    /// Commit the current rename buffer as the tab's new name.
    CommitRenameDrawerTab,
    /// Cancel rename mode without saving.
    CancelRenameDrawerTab,
}

/// Sidebar visibility — left / right pane toggles.
#[derive(Debug)]
pub enum SidebarAction {
    /// Toggle the left sidebar visibility.
    ToggleSidebar,
    /// Toggle the right sidebar visibility.
    ToggleRightSidebar,
    /// Toggle the sidebar's active-only view mode (DEV-295). When on, the
    /// tree shows only sessions with a live agent and hides projects left
    /// with nothing to show.
    ToggleActiveOnly,
    /// Turn the active-only view mode off unconditionally — the "Show all"
    /// escape hatch in the hint row, so an empty sidebar is never a dead end.
    ShowAllSessions,
    /// Collapse or expand the attention bar above the main tab strip. Emitted
    /// by clicking the bar's own summary header — the only affordance, by
    /// design (DEV-525).
    ToggleAttentionBar,
    /// Fold a local project's rows under its header, or unfold them
    /// (DEV-1235). Keyed by project id so it survives a reorder.
    ToggleProjectCollapsed(String),
    /// List a paired Mac's sessions from projects that are not in this window
    /// under its MACHINES row, or put them away (DEV-2029). Carries the peer id
    /// as text.
    ToggleMachineExpanded(String),
    /// Fold one remote project's sessions under its heading (DEV-1235).
    /// Carries `machines::remote_project_key`.
    ToggleRemoteProjectCollapsed(String),
    /// Move the MACHINES section above the local projects, or back below
    /// them (DEV-1235).
    ToggleMachinesPosition,
    /// Re-run `git status` for the changes panel (manual refresh button,
    /// hook-event triggers).
    RefreshChanges,
    /// Select a row in the changes panel and load its diff.
    SelectChangedFile { path: String, staged: bool },
    /// Close the changes panel's diff pane (deselect the file row).
    ClearChangesSelection,
    /// "Show diff" on a path in the Claude terminal (DEV-1262): open the
    /// changes panel if it is hidden and select that file's row.
    ShowChangedFileDiff { path: String, staged: bool },
    /// Move a group to another slot in its project's order — the drop half of
    /// dragging one group header onto another (DEV-937).
    ///
    /// Slots, not group indices: the ungrouped block occupies one, so a group
    /// dropped on the slot above it lands above it. Names rather than indices
    /// because a context menu or a drag can outlive the list it was opened
    /// against; a name that is gone is a no-op.
    ReorderGroup {
        project_idx: usize,
        from: String,
        to: String,
    },
    /// Move a group one slot up or down — the header menu's two entries.
    MoveGroup {
        project_idx: usize,
        name: String,
        direction: crate::sidebar::groups::MoveDirection,
    },
    /// Fold a group's rows away, or unfold them. Emitted by clicking the header
    /// and by its menu entry.
    ToggleGroupCollapsed { project_idx: usize, name: String },
    /// Begin renaming a group from its header: arms the inline field and focuses
    /// it.
    StartGroupRename { project_idx: usize, name: String },
    /// Commit the inline rename buffer. Renames the group for every session in
    /// it; a refusal is shown beside the field and the field stays open.
    CommitGroupRename,
    /// Abandon the inline rename, leaving the group as it was.
    CancelGroupRename,
}

/// Project lifecycle — add, remove, relocate.
#[derive(Debug)]
pub enum ProjectAction {
    OpenProjectAtPath(PathBuf),
    /// Arm the inline confirmation gate for removing a project.
    RequestRemoveProject(usize),
    /// Reveal the project's source directory in Finder.
    RevealProjectInFinder(usize),
    /// Move a project within the sidebar (drag-and-drop reorder).
    ReorderProject {
        from: usize,
        to: usize,
    },
    /// Copy the project's source path to the clipboard.
    CopyProjectPath(usize),
    /// Cancel an in-flight project removal confirmation.
    CancelRemoveProject,
    /// Actually remove the project (after confirmation).
    RemoveProject(usize),
    /// Source path missing — open folder picker so the user can relocate.
    RelocateProject(usize),
}

/// User settings / preferences — emitted by the Settings window.
#[derive(Debug)]
#[allow(clippy::enum_variant_names)]
pub enum SettingsAction {
    /// Replace the session-cleanup-paths list with a new value and persist.
    /// Emitted by the Settings window on every edit.
    UpdateCleanupPaths(Vec<String>),
    /// Replace the external-editor command with a new value and persist.
    /// Emitted by the Settings window on every edit.
    UpdateExternalEditor(String),
    /// Toggle Chrome browser integration on/off. When toggled off we clear
    /// the current sync status so the Browser tab shows the disabled state.
    UpdateBrowserIntegration(bool),
    /// Replace the entire coding-agents list and the default-agent id.
    /// Emitted by the Settings window on every edit (add/remove agent,
    /// toggle enabled, edit path / extra args, pick default, re-detect).
    UpdateAgents {
        agents: Vec<settings::AgentConfig>,
        default_agent: Option<String>,
    },
    /// Toggle "git pull on source root before creating a new session".
    /// Emitted by the Settings window; persisted immediately.
    UpdateGitPullBeforeNewSession(bool),
    /// Set the Allele-wide remote and base branch every project inherits
    /// (DEV-1510). `None` detects per repo.
    UpdateRepoDefaults {
        remote: Option<String>,
        base_branch: Option<String>,
    },
    /// Toggle "promote attention-needed sessions to top of list".
    /// Emitted by the Settings window; persisted immediately.
    UpdatePromoteAttentionSessions(bool),
    /// Toggle "keep this Mac awake while sessions are working" (DEV-1156).
    /// Reconciles the power assertion immediately, so turning it off
    /// releases a held assertion without waiting for the poller.
    UpdateKeepAwake(bool),
    /// Toggle "continue interrupted sessions after a restart" (DEV-1499).
    /// Read at the next quit and launch; nothing to do now.
    UpdateContinueInterrupted(bool),
    /// Toggle the local tab-usage counters (DEV-1265). Takes effect at once:
    /// the handler samples, so no time after the toggle is credited.
    UpdateUsageCounting(bool),
    /// Set `archive_retention_days` (DEV-1472) and sweep at once, so a
    /// shorter period applies now rather than at the next hourly sweep.
    UpdateArchiveRetentionDays(u64),
    /// Toggle cleaning up what a discarded session leaves outside its
    /// workspace (DEV-1903). Read at the next discard and sweep.
    UpdateDiscardCleansUp(bool),
    /// Set `build_folder_places` (DEV-1903): further places the daily clean-up
    /// looks in. Read at the next one.
    UpdateBuildFolderPlaces(Vec<String>),
    /// Set `rest_after_hours` (DEV-1511): hours before an idle session's row
    /// fades. `0` turns fading off. Read at every sidebar render.
    UpdateRestAfterHours(u64),
    /// Set `drawer_park_idle_mins` (DEV-1511): minutes before an unfocused
    /// session's drawer terminals are stopped. `0` turns parking off.
    UpdateDrawerParkIdleMins(u64),
    /// Replace the five alert settings (DEV-1511, *Settings → Alerts*).
    UpdateAlerts(settings::AlertSettings),
    /// Set "show machines above projects" in the sidebar (DEV-1511).
    SetSidebarMachinesOnTop(bool),
    /// Set "show only active sessions" in the sidebar (DEV-1511).
    SetSidebarActiveOnly(bool),
    /// Replace the global terminal font size and persist. Emitted by the
    /// Settings window, by Cmd+=/Cmd+- (as a clamped new value), and by
    /// Cmd+0 (reset to DEFAULT_FONT_SIZE). The handler clamps again,
    /// writes `user_settings.font_size`, saves to disk, and broadcasts
    /// the new value to every open `TerminalView`.
    UpdateFontSize(f32),
    /// Update the naming configuration (mode, models). Emitted by the
    /// Settings window naming section.
    UpdateNamingConfig(naming::NamingConfig),
    /// Toggle the global base infrastructure (Traefik + shared network).
    /// When enabled, brings it up; when disabled, tears it down. Both run
    /// on a background task. Emitted by the Settings window.
    UpdateBaseInfra(bool),
    /// Replace this machine's name as peers see it (DEV-1159). Blank means
    /// "use the computer name". Emitted by *Settings → Machines* on every edit.
    UpdateMachineName(String),
    /// Replace the relay URL (DEV-1159). Blank means n0's public relays. Only
    /// a valid URL is ever emitted; the Machines section validates first.
    UpdateRelayUrl(String),
    /// Where projects that paired machines add are cloned to. `None` is the
    /// default folder.
    UpdateProjectsFolder(Option<std::path::PathBuf>),
    /// *Allow remote connections* (DEV-1160). Off closes every remote
    /// connection and, once no pairing needs it, the endpoint.
    SetAllowRemoteConnections(bool),
    /// *Pair a new machine*: show a one-time code and QR. Carries this
    /// machine's resolved name, which the client is told on approval.
    StartPairing { machine_name: String },
    /// Stop showing the code; a pending request is declined.
    CancelPairing,
    /// Clear a finished pairing from the Machines pane.
    DismissPairing,
    /// The host user's Approve / Decline on a pairing request.
    AnswerPairing {
        request: crate::remote::pairing::RequestId,
        approve: bool,
    },
    /// *Add machine*: pair with the host whose code was entered.
    AddMachine { code: String, machine_name: String },
    /// This Mac's Confirm / Cancel on *Add machine*'s confirmation number.
    ConfirmAddMachine { confirmed: bool },
    /// Clear the result of *Add machine*.
    DismissAddMachine,
    /// Grant or withdraw a paired machine's `control` permission.
    SetPeerControl {
        peer: crate::remote::PeerId,
        allowed: bool,
    },
    /// Let a paired machine add projects to this Mac, or stop it (DEV-2030).
    SetPeerAddProjects {
        peer: crate::remote::PeerId,
        allowed: bool,
    },
    /// Let a paired machine's agents use this Mac, or stop it (DEV-1194).
    SetPeerAgents {
        peer: crate::remote::PeerId,
        allowed: bool,
    },
    /// Change the letters and colour that mark a paired Mac's sessions here.
    SetPeerTag {
        peer: crate::remote::PeerId,
        tag: crate::remote::tag::MachineTag,
    },
    /// *Remove*: revoke a paired machine and close its connections now.
    RemovePeer(crate::remote::PeerId),
}

/// Chrome browser integration — sync / close linked tabs.
#[derive(Debug)]
pub enum BrowserAction {
    /// Activate the Chrome tab linked to the currently-active session,
    /// creating one if the session has no tab id yet or the stored id is
    /// stale. Fired on session switch, session resume, and Browser-tab
    /// click.
    SyncBrowserToActiveSession,
    /// Close the Chrome tab linked to the given session and clear its
    /// stored tab id. User-initiated via the Browser tab's Close button.
    CloseBrowserTabForSession {
        project_idx: usize,
        session_idx: usize,
    },
}

/// Non-sidebar overlays — scratch pad, future modals.
///
/// Every variant starts with `Open`, which Clippy reads as redundant. Here the
/// verb is the meaning: these are commands, and `OverlayAction::ScratchPad`
/// would name a thing rather than say what to do with it.
#[allow(clippy::enum_variant_names)]
#[derive(Debug)]
pub enum OverlayAction {
    /// Open (or re-focus) the scratch pad compose overlay.
    OpenScratchPad,
    /// Open the Cmd+P fuzzy file-retrieval overlay.
    OpenFilePalette,
    /// Open the Cmd+Shift+F content/symbol search overlay.
    OpenSearch,
    /// Open the Cmd+Shift+P global command palette.
    OpenCommandPalette,
}

impl From<SessionAction> for PendingAction {
    fn from(a: SessionAction) -> Self {
        PendingAction::Session(a)
    }
}

impl From<ArchiveAction> for PendingAction {
    fn from(a: ArchiveAction) -> Self {
        PendingAction::Archive(a)
    }
}

impl From<DrawerAction> for PendingAction {
    fn from(a: DrawerAction) -> Self {
        PendingAction::Drawer(a)
    }
}

impl From<SidebarAction> for PendingAction {
    fn from(a: SidebarAction) -> Self {
        PendingAction::Sidebar(a)
    }
}

impl From<ProjectAction> for PendingAction {
    fn from(a: ProjectAction) -> Self {
        PendingAction::Project(a)
    }
}

impl From<SettingsAction> for PendingAction {
    fn from(a: SettingsAction) -> Self {
        PendingAction::Settings(a)
    }
}

impl From<BrowserAction> for PendingAction {
    fn from(a: BrowserAction) -> Self {
        PendingAction::Browser(a)
    }
}

impl From<OverlayAction> for PendingAction {
    fn from(a: OverlayAction) -> Self {
        PendingAction::Overlay(a)
    }
}

/// Who asked for a session to be resumed. See `AppState::resume_session`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeMode {
    /// A person: the session becomes active and takes the keyboard.
    Foreground,
    /// The launch reopen (DEV-1449): leave selection and focus alone, and
    /// skip anything that needs a person to answer.
    Background,
}

/// Position of a session in the project tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionCursor {
    pub project_idx: usize,
    pub session_idx: usize,
}

/// Drag payload for a session row (sidebar drag-and-drop reorder).
///
/// Carries the group because a paired Mac's session may only be dropped among
/// the rows of its own (DEV-2029), so a row has to know before it lights up.
#[derive(Clone)]
pub(crate) struct DraggedRow {
    pub project_idx: usize,
    pub key: RowKey,
    pub group: Option<String>,
}

/// Drag payload for a project header.
#[derive(Clone, Copy)]
pub(crate) struct DraggedProject(pub usize);

/// Drag payload for a group header (DEV-937).
///
/// Carries the project so a group cannot be dropped into another project's
/// order — groups are per-project by definition, and the same name in two
/// projects is two groups.
///
/// There is no payload for the ungrouped block: it draws no header, so there is
/// nothing to pick up. It is moved by moving named groups past it.
#[derive(Clone)]
pub(crate) struct DraggedGroup {
    pub project_idx: usize,
    pub name: String,
}
