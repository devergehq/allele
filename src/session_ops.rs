//! Session lifecycle operations on AppState.
//!
//! Extracted from src/main.rs per docs/RE-DECOMPOSITION-PLAN.md §5 phase 3.
//! Add/resume/close/remove/navigate session methods live here; see
//! ARCHITECTURE.md §2 for the module map and §3.5 for the eventual
//! AppState sub-struct composition.

use gpui::*;
use tracing::{info, warn};

use crate::actions::{
    DrawerAction, OverlayAction, ProjectAction, ResumeMode, SessionAction, SessionCursor,
    SettingsAction, SidebarAction,
};
use crate::app_state::AppState;
use crate::conversation_picker::{ConversationPickerEvent, ConversationPickerModal};
use crate::session::{
    OperationError, OperationErrorKind, OperationResult, Session, SessionStatus,
    OPERATION_RESULT_TTL,
};
use crate::state::ArchivedSession;
use crate::terminal::{
    clamp_font_size, InitialFocus, TerminalEvent, TerminalView, DEFAULT_FONT_SIZE,
};
use crate::{agents, browser, clone, config, conversations, git, project, settings};

/// Subtitle for a freshly created session, given whether the APFS clone took.
///
/// Success is an event, not a state: it ages out so a days-old row doesn't
/// keep announcing a clone that finished long ago. Failure *is* a state — the
/// session is working directly in the project source with no isolation — so
/// that warning stays put until something replaces it.
/// Delete a clone without blocking the UI thread: a paced delete of a large
/// tree takes tens of seconds (DEV-755).
pub(crate) fn delete_clone_in_background(cx: &mut gpui::App, clone_path: std::path::PathBuf) {
    cx.background_executor()
        .spawn(async move {
            if let Err(e) = clone::delete_clone(&clone_path) {
                warn!("failed to delete clone {}: {e}", clone_path.display());
            }
        })
        .detach();
}

fn clone_operation_result(clone_succeeded: bool) -> OperationResult {
    if clone_succeeded {
        OperationResult::transient("Session folder created.")
    } else {
        OperationResult::durable("Clone failed; session is running in the project source.")
    }
}

impl AppState {
    /// Repaint the sidebar once a transient operation result has aged out, so
    /// the subtitle clears itself instead of lingering until the next
    /// unrelated redraw. Expiry is enforced on read, so this is only a nudge —
    /// if the task never runs, the message is still hidden.
    fn schedule_operation_result_repaint(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(OPERATION_RESULT_TTL + std::time::Duration::from_millis(100))
                .await;
            let _ = this.update(cx, |_this, cx| cx.notify());
        })
        .detach();
    }

    /// Create a new session inside a project. Runs the APFS clone on a
    /// background task so the UI stays responsive. A "Cloning..." placeholder
    /// appears in the sidebar while the clone is in flight.
    pub(crate) fn add_session_to_project(
        &mut self,
        project_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.get_mut(project_idx) else {
            return;
        };

        // Guard: if the source directory no longer exists (e.g. repo was
        // moved), prompt the user to relocate rather than failing mid-clone.
        if !project.source_path.exists() {
            warn!(
                "Project source path missing: {} — prompting for relocation",
                project.source_path.display()
            );
            self.pending_action = Some(ProjectAction::RelocateProject(project_idx).into());
            cx.notify();
            return;
        }

        // If the working tree has uncommitted changes, prompt the user
        // before creating a session. The user can choose to proceed (the
        // dirty state will be present in the clone) or cancel to clean up.
        if git::is_working_tree_dirty(&project.source_path)
            && self.confirming.dirty_session.is_none()
        {
            self.arm_confirmation(|c| c.dirty_session = Some(project_idx));
            cx.notify();
            return;
        }
        // Clear any prior dirty confirmation (user chose to proceed).
        self.confirming.dirty_session = None;

        let source_path = project.source_path.clone();
        let project_name = project.name.clone();
        let session_count = project.sessions.len() + project.loading_sessions.len() + 1;

        // Pick the agent for this session: allele.json override first,
        // then the global default. Falls through to the first enabled
        // agent with a resolved path. `None` here means "no agent
        // available" — the PTY drops into the user's default shell.
        let project_override =
            config::ProjectConfig::load(&project.source_path).and_then(|c| c.agent);
        // The project's declared environment (DEV-485). Resolved here, from the
        // source repo, because the clone does not exist yet.
        let project_env = config::ProjectEnv::resolve(&project.source_path, &project.settings);
        let agent = agents::resolve(
            &self.user_settings.agents,
            self.user_settings.default_agent.as_deref(),
            project_override.as_deref(),
            None,
        )
        .cloned();

        let session_id = uuid::Uuid::new_v4().to_string();
        let display_label = match &agent {
            Some(a) => format!("{} {session_count}", a.display_name),
            None => format!("Shell {session_count}"),
        };
        let agent_id = agent.as_ref().map(|a| a.id.clone());

        let hooks_path_str = self
            .hooks_settings_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());
        let ctx = agents::SpawnCtx {
            session_id: &session_id,
            label: &display_label,
            hooks_settings_path: hooks_path_str.as_deref(),
            has_history: false,
            initial_prompt: None,
        };
        let command = agent
            .as_ref()
            .and_then(|a| agents::build_command(a, &ctx, false));

        // The project's own choice, else Allele's (DEV-1505).
        let pull_before_clone =
            project
                .settings
                .pull_before_new_session(&crate::open_workspace::scope_settings(
                    &self.user_settings,
                    self.workspace.as_ref(),
                ));
        // Add a loading placeholder immediately so the user sees feedback
        project.loading_sessions.push(project::LoadingSession {
            id: session_id.clone(),
            label: display_label.clone(),
            status: if pull_before_clone {
                "Pulling and cloning…".into()
            } else {
                "Creating session folder…".into()
            },
            archiving: false,
        });
        cx.notify();

        // Spawn the clone on a background task, then finish on the main thread
        let source_for_task = source_path.clone();
        let project_name_for_task = project_name.clone();
        // The configured base branch (project → workspace → Allele), if any, is
        // the base this session's own branch starts from (DEV-691). Unset means
        // "wherever the project is". The remote is resolved against the clone
        // in the background task, because detecting it runs git (DEV-1510).
        let repo_prefs = crate::repo_prefs::RepoPrefs::for_project(
            &crate::open_workspace::scope_settings(&self.user_settings, self.workspace.as_ref()),
            &project.settings,
        );
        let base_branch = repo_prefs.configured_base().map(str::to_string);
        let cleanup_paths_for_task = project
            .settings
            .cleanup_paths(&self.user_settings.session_cleanup_paths);
        // Two copies: one moves into the background clonefile closure (where
        // it's used as the short-ID source), the other is captured by the
        // main-thread update_in closure to set Session.id.
        let session_id_for_clone = session_id.clone();
        let session_id_for_session = session_id.clone();
        let display_label_for_task = display_label.clone();
        let agent_id_for_task = agent_id.clone();
        let source_for_prepare = source_path.clone();

        cx.spawn_in(window, async move |this, cx| {
            let (clone_result, pull_error) = cx
                .background_executor()
                .spawn(async move {
                    let pull_error = if pull_before_clone {
                        match git::pull(&source_for_task) {
                            Ok(git::PullOutcome::UpToDate) => None,
                            Ok(git::PullOutcome::Diverged) => {
                                // Benign: the source branch has local/remote
                                // divergence and can't fast-forward. Clone from
                                // current HEAD; no user-facing warning.
                                info!(
                                    "git pull on {} skipped: branch diverged from \
                                     upstream, cloning from current source",
                                    source_for_task.display()
                                );
                                None
                            }
                            Err(e) => {
                                let msg = format!("{e}");
                                warn!(
                                    "git pull on {} failed before new session: {msg} \
                                     (continuing with clone)",
                                    source_for_task.display()
                                );
                                Some(msg)
                            }
                        }
                    } else {
                        None
                    };
                    let clone = clone::create_session_clone(
                        &source_for_task,
                        &project_name_for_task,
                        &session_id_for_clone,
                        &cleanup_paths_for_task,
                    );

                    // Everything that touches the clone on disk runs here, off
                    // the UI thread: a file write there stalls behind any
                    // other clone holding the volume (DEV-755). Only when the
                    // clone succeeded — on fallback to the source path we must
                    // NOT mutate canonical's HEAD.
                    if let Ok(ref clone_path) = clone {
                        if clone_path != &source_for_prepare {
                            clone::prepare_session_workspace(
                                clone_path,
                                &session_id_for_clone,
                                &cleanup_paths_for_task,
                            );

                            // Create the session branch in the clone rooted at
                            // HEAD, or at the project's default branch.
                            let branched = match base_branch.as_deref() {
                                Some(base) => git::create_session_branch_from(
                                    clone_path,
                                    &session_id_for_clone,
                                    base,
                                    repo_prefs.resolve_remote(clone_path).name(),
                                ),
                                None => {
                                    git::create_session_branch(clone_path, &session_id_for_clone)
                                }
                            };
                            if let Err(e) = branched {
                                warn!(
                                    "create_session_branch failed for {session_id_for_clone}: {e}"
                                );
                            }
                        }
                    }
                    (clone, pull_error)
                })
                .await;

            // Back on the main thread with window access
            let _ = this.update_in(cx, move |this: &mut Self, window, cx| {
                // Surface git pull failures as a transient warning banner. The
                // banner renders the message verbatim, so name the failure here.
                if let Some(msg) = pull_error {
                    this.pull_warning = Some(format!("git pull failed: {msg}"));
                    cx.notify();
                }

                let clone_path = match clone_result {
                    Ok(p) => {
                        info!("Created APFS clone at: {}", p.display());
                        p
                    }
                    Err(e) => {
                        warn!("Failed to create APFS clone: {e}");
                        source_path.clone()
                    }
                };

                let clone_succeeded = clone_path != source_path;

                // Find the project again (indices may have shifted if user removed projects)
                let Some(project) = this.projects.get_mut(project_idx) else {
                    if clone_succeeded {
                        delete_clone_in_background(cx, clone_path);
                    }
                    return;
                };

                // Remove the loading placeholder
                project.loading_sessions.retain(|l| l.id != session_id);

                // Create the terminal view with the clone as PWD
                // Materialise the project environment against the clone. `{{unique_port}}`
                // is not available here — the port is allocated later, in
                // `apply_project_config` — so it resolves for drawer terminals and the
                // startup command but not for the agent PTY. PATH pinning, the reason
                // this exists, does not depend on it. See DEV-485.
                let inherited_path = std::env::var("PATH").ok();
                let agent_env =
                    project_env.materialise(None, &clone_path, inherited_path.as_deref());
                let initial_font_size = this.user_settings.font_size;
                let terminal_view = cx.new(|cx| {
                    TerminalView::new(
                        window,
                        cx,
                        command,
                        Some(clone_path.clone()),
                        initial_font_size,
                        agent_env,
                        InitialFocus::Take,
                    )
                });

                // Subscribe to terminal events
                cx.subscribe(
                    &terminal_view,
                    |this: &mut Self,
                     _tv: Entity<TerminalView>,
                     event: &TerminalEvent,
                     cx: &mut Context<Self>| {
                        match event {
                            TerminalEvent::NewSession => {
                                this.pending_action =
                                    Some(SessionAction::NewSessionInActiveProject.into());
                                cx.notify();
                            }
                            TerminalEvent::CloseSession => {
                                this.pending_action =
                                    Some(SessionAction::CloseActiveSession.into());
                                cx.notify();
                            }
                            TerminalEvent::SwitchSession(target) => {
                                let target = *target;
                                let mut flat_idx = 0;
                                'outer: for (p_idx, project) in this.projects.iter().enumerate() {
                                    for (s_idx, _) in project.sessions.iter().enumerate() {
                                        if flat_idx == target {
                                            this.active = Some(SessionCursor {
                                                project_idx: p_idx,
                                                session_idx: s_idx,
                                            });
                                            this.pending_action =
                                                Some(SessionAction::FocusActive.into());
                                            cx.notify();
                                            break 'outer;
                                        }
                                        flat_idx += 1;
                                    }
                                }
                            }
                            TerminalEvent::PrevSession => {
                                this.navigate_session(-1, cx);
                            }
                            TerminalEvent::NextSession => {
                                this.navigate_session(1, cx);
                            }
                            TerminalEvent::ToggleDrawer => {
                                this.pending_action = Some(DrawerAction::ToggleDrawer.into());
                                cx.notify();
                            }
                            TerminalEvent::ToggleSidebar => {
                                this.pending_action = Some(SidebarAction::ToggleSidebar.into());
                                cx.notify();
                            }
                            TerminalEvent::ToggleRightSidebar => {
                                this.pending_action =
                                    Some(SidebarAction::ToggleRightSidebar.into());
                                cx.notify();
                            }
                            TerminalEvent::OpenScratchPad => {
                                this.pending_action = Some(OverlayAction::OpenScratchPad.into());
                                cx.notify();
                            }
                            TerminalEvent::AdjustFontSize(delta) => {
                                let new_size =
                                    clamp_font_size(this.user_settings.font_size + delta);
                                this.pending_action =
                                    Some(SettingsAction::UpdateFontSize(new_size).into());
                                cx.notify();
                            }
                            TerminalEvent::ResetFontSize => {
                                this.pending_action =
                                    Some(SettingsAction::UpdateFontSize(DEFAULT_FONT_SIZE).into());
                                cx.notify();
                            }
                            TerminalEvent::OpenExternalEditor { path, line_col } => {
                                let cmd = this
                                    .user_settings
                                    .external_editor_command
                                    .as_deref()
                                    .unwrap_or(settings::DEFAULT_EXTERNAL_EDITOR);
                                settings::spawn_external_editor(cmd, path, *line_col);
                            }
                            TerminalEvent::ShowDiff { rel_path, staged } => {
                                this.pending_action = Some(
                                    SidebarAction::ShowChangedFileDiff {
                                        path: rel_path.clone(),
                                        staged: *staged,
                                    }
                                    .into(),
                                );
                                cx.notify();
                            }
                            TerminalEvent::FoldCatchUp => {
                                this.fold_catch_up(cx);
                            }
                            TerminalEvent::EnterPressed => {
                                this.handle_terminal_enter(&_tv, cx);
                            }
                        }
                    },
                )
                .detach();

                // The quick "new session" path has no chooser, so it runs the
                // project's setup in full — said here rather than left to a
                // constructor default (DEV-1450).
                let mut session = Session::new_with_id(
                    session_id_for_session,
                    display_label_for_task,
                    terminal_view,
                    crate::session::Orchestration::Full,
                )
                .with_clone(clone_path)
                .with_agent_id(agent_id_for_task.clone());
                session.operation_result = Some(clone_operation_result(clone_succeeded));
                let Some(project) = this.projects.get_mut(project_idx) else {
                    return;
                };
                project.sessions.push(session);
                let session_idx = project.sessions.len() - 1;
                let cursor = SessionCursor {
                    project_idx,
                    session_idx,
                };
                this.active = Some(cursor);
                this.apply_project_config(cursor, InitialFocus::Take, window, cx);
                this.mark_state_dirty();
                Self::schedule_operation_result_repaint(cx);
                cx.notify();
            });

            // Auto-dismiss the pull warning banner after 8 seconds.
            if this
                .read_with(cx, |this, _cx| this.pull_warning.is_some())
                .unwrap_or(false)
            {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(8))
                    .await;
                let _ = this.update_in(cx, |this: &mut Self, _window, cx| {
                    this.pull_warning = None;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Whether a new session takes the keyboard and the selection when it lands.
    /// Not when nobody at this window asked for it: an agent did, or a person at
    /// a paired Mac (DEV-1194). Read before its parked origin is claimed.
    pub(crate) fn arrival_focus(&self, session_id: &str) -> InitialFocus {
        InitialFocus::unless_dispatched(self.pending_dispatch_origins.contains_key(session_id))
    }

    /// A session's folder could not be made. The banner says why here, and
    /// whoever dispatched it is told the same (DEV-1194).
    pub(crate) fn creation_failed(&mut self, project_idx: usize, session_id: &str, why: String) {
        if let Some(project) = self.projects.get_mut(project_idx) {
            project.loading_sessions.retain(|l| l.id != session_id);
        }
        self.pending_handovers.remove(session_id);
        if self.pending_dispatch_origins.remove(session_id).is_some() {
            self.failed_creates
                .insert(session_id.to_string(), why.clone());
        }
        self.pull_warning = Some(why);
    }

    /// Create a new session with custom details (name, branch, agent, prompt),
    /// returning the id it was given.
    ///
    /// This is the "with details" counterpart to `add_session_to_project`.
    /// It accepts optional overrides for label, branch slug, agent, and an
    /// initial prompt to send to the agent after creation.
    ///
    /// `None` means nothing was started — an unknown project, or a source path
    /// that has gone missing (which raises the Relocate modal instead).
    ///
    /// **The id is returned rather than discovered.** Callers that need to
    /// follow the session afterwards used to snapshot the project's session
    /// list and diff it once this returned, which silently claimed a different
    /// session's id whenever anything else was mid-provisioning. The id is
    /// minted here, so it is handed back here (DEV-601). Only a paired Mac's
    /// agent brings its own, as `session_id` (DEV-2199).
    pub(crate) fn add_session_to_project_with_details(
        &mut self,
        project_idx: usize,
        custom_label: String,
        custom_branch_slug: Option<String>,
        explicit_agent_id: Option<String>,
        initial_prompt: Option<String>,
        orchestration: crate::session::Orchestration,
        session_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let project = self.projects.get_mut(project_idx)?;

        if !project.source_path.exists() {
            self.pending_action = Some(ProjectAction::RelocateProject(project_idx).into());
            cx.notify();
            return None;
        }

        let source_path = project.source_path.clone();
        let project_name = project.name.clone();
        // Branch resolution is scoped to this project's one remote — set at
        // some scope, or the repo's only remote. With several remotes and none
        // chosen nothing is fetched (DEV-1510). Detection runs git, so only the
        // configured layer is captured here; the clone task resolves it.
        let repo_prefs = crate::repo_prefs::RepoPrefs::for_project(
            &crate::open_workspace::scope_settings(&self.user_settings, self.workspace.as_ref()),
            &project.settings,
        );
        let session_count = project.sessions.len() + project.loading_sessions.len() + 1;

        let project_override =
            config::ProjectConfig::load(&project.source_path).and_then(|c| c.agent);
        // The project's declared environment (DEV-485). Resolved here, from the
        // source repo, because the clone does not exist yet.
        let project_env = config::ProjectEnv::resolve(&project.source_path, &project.settings);
        let agent = agents::resolve(
            &self.user_settings.agents,
            self.user_settings.default_agent.as_deref(),
            project_override.as_deref(),
            explicit_agent_id.as_deref(),
        )
        .cloned();

        let session_id = session_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let default_label = match &agent {
            Some(a) => format!("{} {session_count}", a.display_name),
            None => format!("Shell {session_count}"),
        };
        let display_label = if custom_label.trim().is_empty() {
            default_label
        } else {
            custom_label.clone()
        };
        // Skip auto-naming if user provided a custom label or branch slug.
        let skip_auto_naming = !custom_label.trim().is_empty() || custom_branch_slug.is_some();
        let agent_id = agent.as_ref().map(|a| a.id.clone());

        let hooks_path_str = self
            .hooks_settings_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());
        let ctx = agents::SpawnCtx {
            session_id: &session_id,
            label: &display_label,
            hooks_settings_path: hooks_path_str.as_deref(),
            has_history: false,
            initial_prompt: initial_prompt.as_deref(),
        };
        let command = agent
            .as_ref()
            .and_then(|a| agents::build_command(a, &ctx, false));

        // When the agent takes the brief as an argument, it arrives already
        // submitted and nothing is typed into the TUI at all. Only agents that
        // cannot do that fall back to the typed path below (DEV-604).
        let agent_takes_prompt = agent.as_ref().is_some_and(agents::consumes_initial_prompt);

        // The project's own choice, else Allele's (DEV-1505).
        let pull_before_clone =
            project
                .settings
                .pull_before_new_session(&crate::open_workspace::scope_settings(
                    &self.user_settings,
                    self.workspace.as_ref(),
                ));

        project.loading_sessions.push(project::LoadingSession {
            id: session_id.clone(),
            label: display_label.clone(),
            status: if pull_before_clone {
                "Pulling and cloning…".into()
            } else {
                "Creating session folder…".into()
            },
            archiving: false,
        });
        cx.notify();

        let source_for_task = source_path.clone();
        let project_name_for_task = project_name.clone();
        let session_id_for_clone = session_id.clone();
        let session_id_for_session = session_id.clone();
        let display_label_for_task = display_label.clone();
        let agent_id_for_task = agent_id.clone();
        let cleanup_paths_for_task = project
            .settings
            .cleanup_paths(&self.user_settings.session_cleanup_paths);
        // An explicitly named branch always wins; the configured base branch
        // is only the base for sessions that did not name one (DEV-691).
        let base_branch = repo_prefs.configured_base().map(str::to_string);
        let branch_slug = custom_branch_slug;
        // The user picked this branch — auto-naming may relabel the session but
        // must never rename the branch out from under them.
        let branch_locked = branch_slug.is_some();
        let prompt = initial_prompt;
        // Branch resolution (which may fetch from a remote) runs inside the
        // background task below so the network call never blocks the UI.
        let branch_slug_for_clone = branch_slug.clone();
        let session_id_for_branch = session_id.clone();
        // Cloned before the task takes ownership, so the id can be returned to
        // the caller that asked for this session (DEV-601).
        let created_session_id = session_id.clone();

        cx.spawn_in(window, async move |this, cx| {
            let (clone_result, pull_error, branch_warning, branch_error) =
                cx.background_executor()
                    .spawn(async move {
                        let pull_error = if pull_before_clone {
                            match git::pull(&source_for_task) {
                                Ok(git::PullOutcome::UpToDate) => None,
                                Ok(git::PullOutcome::Diverged) => {
                                    // Benign: the source branch has local/remote
                                    // divergence and can't fast-forward. Clone from
                                    // current HEAD; no user-facing warning.
                                    info!(
                                        "git pull on {} skipped: branch diverged from \
                                     upstream, cloning from current source",
                                        source_for_task.display()
                                    );
                                    None
                                }
                                Err(e) => {
                                    let msg = format!("{e}");
                                    warn!(
                                        "git pull on {} failed before new session: {msg} \
                                     (continuing with clone)",
                                        source_for_task.display()
                                    );
                                    Some(msg)
                                }
                            }
                        } else {
                            None
                        };
                        let clone = clone::create_session_clone(
                            &source_for_task,
                            &project_name_for_task,
                            &session_id_for_clone,
                            &cleanup_paths_for_task,
                        );

                        // Resolve the session branch here (off the UI thread):
                        // fetch and reset onto the remote tip if the user named a
                        // branch, otherwise create a fresh session branch.
                        let mut branch_warning = None;
                        let mut branch_error = None;
                        if let Ok(ref clone_path) = clone {
                            if clone_path != &source_for_task {
                                let remote_choice = repo_prefs.resolve_remote(clone_path);
                                let session_remote = remote_choice.name();
                                // No branch named, but the project has a default:
                                // root the session branch there instead of at the
                                // clone's HEAD (DEV-691). A named branch still goes
                                // through the resolver below, unchanged.
                                let resolved = match (&branch_slug_for_clone, &base_branch) {
                                    (None, Some(base)) => git::create_session_branch_from(
                                        clone_path,
                                        &session_id_for_branch,
                                        base,
                                        session_remote,
                                    )
                                    .map(|()| git::SessionBranchResolution {
                                        outcome: git::SessionBranchOutcome::CreatedNew,
                                        warning: None,
                                    }),
                                    _ => git::checkout_or_create_session_branch(
                                        clone_path,
                                        &session_id_for_branch,
                                        branch_slug_for_clone.as_deref(),
                                        session_remote,
                                    ),
                                };
                                match resolved {
                                    Ok(resolution) => branch_warning = resolution.warning,
                                    Err(e) => {
                                        warn!(
                                            "session branch setup failed for \
                                         {session_id_for_branch}: {e}"
                                        );
                                        // Fail closed: opening the session anyway
                                        // would put work on a base the user did not
                                        // ask for, which is the whole failure mode
                                        // this path exists to prevent.
                                        branch_error = Some(format!("{e}"));
                                    }
                                }

                                // Off the UI thread, for the same reason as the
                                // branch work above (DEV-755).
                                if branch_error.is_none() {
                                    clone::prepare_session_workspace(
                                        clone_path,
                                        &session_id_for_branch,
                                        &cleanup_paths_for_task,
                                    );
                                } else {
                                    let _ = clone::delete_clone(clone_path);
                                }
                            }
                        }

                        (clone, pull_error, branch_warning, branch_error)
                    })
                    .await;

            let _ = this.update_in(cx, move |this: &mut Self, window, cx| {
                // Branch resolution failed → abort. Tear the clone down, drop
                // the loading placeholder, and tell the user how to fix it.
                // The background task already deleted the clone.
                if let Some(msg) = branch_error {
                    this.creation_failed(project_idx, &session_id, msg);
                    cx.notify();
                    return;
                }

                // Branch warnings take precedence: a session sitting on the
                // wrong base is more consequential than a failed source pull.
                // The banner renders verbatim, so each message names itself.
                let notice = branch_warning
                    .or_else(|| pull_error.map(|msg| format!("git pull failed: {msg}")));
                if let Some(msg) = notice {
                    this.pull_warning = Some(msg);
                    cx.notify();
                }

                let clone_path = match clone_result {
                    Ok(p) => {
                        info!("Created APFS clone at: {}", p.display());
                        p
                    }
                    Err(e) => {
                        warn!("Failed to create APFS clone: {e}");
                        source_path.clone()
                    }
                };

                let clone_succeeded = clone_path != source_path;

                // The session branch, stale-runtime sweep and marker were all
                // handled in the background task above (DEV-755).
                let Some(project) = this.projects.get_mut(project_idx) else {
                    this.pending_handovers.remove(&session_id);
                    if clone_succeeded {
                        delete_clone_in_background(cx, clone_path);
                    }
                    return;
                };

                project.loading_sessions.retain(|l| l.id != session_id);

                // Materialise the project environment against the clone. `{{unique_port}}`
                // is not available here — the port is allocated later, in
                // `apply_project_config` — so it resolves for drawer terminals and the
                // startup command but not for the agent PTY. PATH pinning, the reason
                // this exists, does not depend on it. See DEV-485.
                let inherited_path = std::env::var("PATH").ok();
                let agent_env =
                    project_env.materialise(None, &clone_path, inherited_path.as_deref());
                // Decided before the view is built, because building it is what
                // takes the keyboard (DEV-677). Dispatch parks the origin
                // synchronously when the create call returns, long before the
                // clone lands here, so it is already readable. DEV-425 made
                // the same call for the sidebar selection further down.
                let initial_focus = this.arrival_focus(&session_id);
                let initial_font_size = this.user_settings.font_size;
                let terminal_view = cx.new(|cx| {
                    TerminalView::new(
                        window,
                        cx,
                        command,
                        Some(clone_path.clone()),
                        initial_font_size,
                        agent_env,
                        initial_focus,
                    )
                });

                cx.subscribe(
                    &terminal_view,
                    |this: &mut Self,
                     _tv: Entity<TerminalView>,
                     event: &TerminalEvent,
                     cx: &mut Context<Self>| {
                        match event {
                            TerminalEvent::NewSession => {
                                this.pending_action =
                                    Some(SessionAction::NewSessionInActiveProject.into());
                                cx.notify();
                            }
                            TerminalEvent::CloseSession => {
                                this.pending_action =
                                    Some(SessionAction::CloseActiveSession.into());
                                cx.notify();
                            }
                            TerminalEvent::SwitchSession(target) => {
                                let target = *target;
                                let mut flat_idx = 0;
                                'outer: for (p_idx, project) in this.projects.iter().enumerate() {
                                    for (s_idx, _) in project.sessions.iter().enumerate() {
                                        if flat_idx == target {
                                            this.active = Some(SessionCursor {
                                                project_idx: p_idx,
                                                session_idx: s_idx,
                                            });
                                            this.pending_action =
                                                Some(SessionAction::FocusActive.into());
                                            cx.notify();
                                            break 'outer;
                                        }
                                        flat_idx += 1;
                                    }
                                }
                            }
                            TerminalEvent::PrevSession => {
                                this.navigate_session(-1, cx);
                            }
                            TerminalEvent::NextSession => {
                                this.navigate_session(1, cx);
                            }
                            TerminalEvent::ToggleDrawer => {
                                this.pending_action = Some(DrawerAction::ToggleDrawer.into());
                                cx.notify();
                            }
                            TerminalEvent::ToggleSidebar => {
                                this.pending_action = Some(SidebarAction::ToggleSidebar.into());
                                cx.notify();
                            }
                            TerminalEvent::ToggleRightSidebar => {
                                this.pending_action =
                                    Some(SidebarAction::ToggleRightSidebar.into());
                                cx.notify();
                            }
                            TerminalEvent::OpenScratchPad => {
                                this.pending_action = Some(OverlayAction::OpenScratchPad.into());
                                cx.notify();
                            }
                            TerminalEvent::AdjustFontSize(delta) => {
                                let new_size =
                                    clamp_font_size(this.user_settings.font_size + delta);
                                this.pending_action =
                                    Some(SettingsAction::UpdateFontSize(new_size).into());
                                cx.notify();
                            }
                            TerminalEvent::ResetFontSize => {
                                this.pending_action =
                                    Some(SettingsAction::UpdateFontSize(DEFAULT_FONT_SIZE).into());
                                cx.notify();
                            }
                            TerminalEvent::OpenExternalEditor { path, line_col } => {
                                let cmd = this
                                    .user_settings
                                    .external_editor_command
                                    .as_deref()
                                    .unwrap_or(settings::DEFAULT_EXTERNAL_EDITOR);
                                settings::spawn_external_editor(cmd, path, *line_col);
                            }
                            TerminalEvent::ShowDiff { rel_path, staged } => {
                                this.pending_action = Some(
                                    SidebarAction::ShowChangedFileDiff {
                                        path: rel_path.clone(),
                                        staged: *staged,
                                    }
                                    .into(),
                                );
                                cx.notify();
                            }
                            TerminalEvent::FoldCatchUp => {
                                this.fold_catch_up(cx);
                            }
                            TerminalEvent::EnterPressed => {
                                this.handle_terminal_enter(&_tv, cx);
                            }
                        }
                    },
                )
                .detach();

                // Set at construction, before the session is pushed, so the
                // `apply_project_config` call below already sees it.
                let mut session = Session::new_with_id(
                    session_id_for_session,
                    display_label_for_task,
                    terminal_view.clone(),
                    orchestration,
                )
                .with_clone(clone_path)
                .with_agent_id(agent_id_for_task.clone());
                session.operation_result = Some(clone_operation_result(clone_succeeded));

                if skip_auto_naming {
                    session.auto_naming_fired = true;
                }
                session.branch_locked = branch_locked;
                // Claim any dispatch attribution parked for this id while the
                // workspace was being provisioned (DEV-415).
                if let Some(origin) = this.pending_dispatch_origins.remove(&session.id) {
                    session.origin = origin;
                }
                // In the same step as the session itself, so that no save has
                // one without the other (DEV-2171).
                crate::dispatch::handover::landed(this, &mut session, cx);
                // Same for the sidebar group (DEV-853) — and for the same
                // reason: the clone lands asynchronously, so the group cannot be
                // set by the call that asked for it. The name was already
                // interned against the project when it was parked, so what comes
                // back here is the project's spelling.
                if let Some(group) = this.pending_session_groups.remove(&session.id) {
                    session.group = Some(group);
                }

                let Some(project) = this.projects.get_mut(project_idx) else {
                    return;
                };
                project.sessions.push(session);
                let session_idx = project.sessions.len() - 1;
                let cursor = SessionCursor {
                    project_idx,
                    session_idx,
                };
                // Selecting the new session is right when a human asked for
                // it, and wrong when an agent did (DEV-425). Dispatch exists so
                // a human keeps working while sessions start; yanking them out
                // of the session they are typing in makes a fan-out of five
                // *more* disruptive than starting them by hand, which defeats
                // the point. The session still appears in the sidebar with its
                // "dispatched by …" attribution, so it is announced without
                // interrupting. The keyboard and the selection go together.
                if initial_focus == InitialFocus::Take {
                    this.active = Some(cursor);
                }
                this.apply_project_config(cursor, initial_focus, window, cx);
                this.mark_state_dirty();
                Self::schedule_operation_result_repaint(cx);

                // Send the initial prompt if provided.
                //
                // An agent that takes it as an argument already has it: the
                // prompt was on the command line at spawn and arrived
                // submitted, so there is nothing to type and nothing to
                // confirm by keystroke. That is the whole point of DEV-604 —
                // the typed path raced the agent's TUI boot, and lost.
                //
                // Everything else still types: a bare shell, or an adapter
                // with no positional-prompt support. There the race is not in
                // play — a shell has no TUI to boot — so the lossier path is
                // acceptable where it is the only one.
                if let Some(prompt_text) = prompt {
                    if agent_takes_prompt {
                        info!("initial prompt handed to the agent at spawn; not typing it");
                    } else {
                        info!("agent takes no prompt argument; typing the initial prompt");
                        crate::dispatch::pty::deliver(
                            &terminal_view,
                            prompt_text,
                            crate::dispatch::pty::CREATION_SUBMIT_RETRIES_MS,
                            cx,
                        );
                    }
                }

                cx.notify();
            });

            // Auto-dismiss the pull warning banner after 8 seconds.
            if this
                .read_with(cx, |this, _cx| this.pull_warning.is_some())
                .unwrap_or(false)
            {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(8))
                    .await;
                let _ = this.update_in(cx, |this: &mut Self, _window, cx| {
                    this.pull_warning = None;
                    cx.notify();
                });
            }
        })
        .detach();

        Some(created_session_id)
    }

    /// Called when the user presses Enter in a terminal. If the owning
    /// session is in `AwaitingInput`, optimistically transition it to
    /// `Running` so the attention bar clears immediately rather than
    /// lingering until the next hook event (PostToolUse).
    pub(crate) fn handle_terminal_enter(
        &mut self,
        tv: &Entity<TerminalView>,
        cx: &mut Context<Self>,
    ) {
        let mut matched_cursor: Option<SessionCursor> = None;
        for (p_idx, project) in self.projects.iter_mut().enumerate() {
            for (s_idx, session) in project.sessions.iter_mut().enumerate() {
                if session.terminal_view.as_ref() == Some(tv)
                    && session.status == SessionStatus::AwaitingInput
                {
                    session.set_status(SessionStatus::Running);
                    session.attention_context = None;
                    matched_cursor = Some(SessionCursor {
                        project_idx: p_idx,
                        session_idx: s_idx,
                    });
                    break;
                }
            }
            if matched_cursor.is_some() {
                break;
            }
        }

        if let Some(cursor) = matched_cursor {
            if let Some(view) = self.rich_view_at(cursor) {
                view.update(cx, |rv, cx| {
                    rv.clear_permission_request(cx);
                });
            }
            cx.notify();
        }
    }

    /// Close a session without deleting its clone.
    ///
    /// The PTY is killed (dropping the terminal_view entity triggers
    /// `PtyTerminal::drop` → `Msg::Shutdown`), the clone stays on disk,
    /// the session stays in `state.json` with status `Suspended`, and the
    /// sidebar row stays visible with a ⏸ icon. A later click on that row
    /// cold-resumes via `claude --resume <id>`.
    pub(crate) fn close_session_keep_clone(
        &mut self,
        cursor: SessionCursor,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.get_mut(cursor.project_idx) else {
            return;
        };
        let Some(session) = project.sessions.get_mut(cursor.session_idx) else {
            return;
        };

        // Drop the terminal_view and drawer — Drop impl on PtyTerminal sends
        // Msg::Shutdown, killing the subprocesses. The clone on disk is untouched.
        session.terminal_view = None;
        // Drop the drawer PTYs but preserve the tabs so the next open restores
        // the same layout — and, since DEV-445, the same commands. Before that
        // this kept names only, so resuming a suspended session gave you four
        // bare shells where a server, a queue, a scheduler and a bundler had been.
        session.park_drawer_tabs();
        session.drawer_visible = false;
        session.set_status(SessionStatus::Suspended);
        session.last_active = std::time::SystemTime::now();

        // If this was the active session, clear the active cursor — the main
        // area will show the "No active session" placeholder until the user
        // clicks something else.
        if self.active == Some(cursor) {
            self.active = None;
        }

        self.mark_state_dirty();
        cx.notify();
    }

    /// Cycle the active session pointer across all non-Suspended sessions
    /// in the flat order they appear in the sidebar. `delta = -1` = previous,
    /// `delta = 1` = next. Wraps at both ends. Suspended sessions are
    /// deliberately skipped — quick-flicking shouldn't auto-spawn resumed
    /// Claude processes; the user clicks the ⏸ row explicitly to resume.
    pub(crate) fn navigate_session(&mut self, delta: i32, cx: &mut Context<Self>) {
        // Build the flat list of (project_idx, session_idx) for every
        // attached (non-Suspended) session. This is the nav surface.
        let flat: Vec<SessionCursor> = self
            .projects
            .iter()
            .enumerate()
            .flat_map(|(p_idx, project)| {
                project
                    .sessions
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.status != SessionStatus::Suspended)
                    .map(move |(s_idx, _)| SessionCursor {
                        project_idx: p_idx,
                        session_idx: s_idx,
                    })
            })
            .collect();

        if flat.is_empty() {
            return;
        }

        // Find the active cursor's position in the flat list. If the current
        // active is None or points at a Suspended session (not in `flat`),
        // treat it as an implicit position before index 0 when moving forward,
        // and after the last index when moving backward.
        let current_pos = self
            .active
            .and_then(|active| flat.iter().position(|c| *c == active));

        let len = flat.len() as i32;
        let new_pos = match current_pos {
            Some(pos) => (pos as i32 + delta).rem_euclid(len) as usize,
            None if delta >= 0 => 0,
            None => (len - 1) as usize,
        };

        self.active = Some(flat[new_pos]);
        self.pending_action = Some(SessionAction::FocusActive.into());
        cx.notify();
    }

    /// Ask which conversation a workspace should continue, and replay the
    /// resume once the user has chosen.
    ///
    /// Reading previews touches each transcript's tail, so this runs only on the
    /// ambiguous path — never on an ordinary resume.
    pub(crate) fn open_conversation_picker(
        &mut self,
        cursor: SessionCursor,
        clone_path: &std::path::Path,
        label: &str,
        current: &str,
        cx: &mut Context<Self>,
    ) {
        let mut list = conversations::list(clone_path);
        if list.len() < 2 {
            // Nothing to choose between — let the caller resume normally.
            return;
        }
        conversations::load_previews(&mut list);

        let current = current.to_string();
        let label = label.to_string();
        let entity =
            cx.new(|cx| ConversationPickerModal::new(cx, label, list, Some(current.clone())));

        cx.subscribe(
            &entity,
            move |this: &mut Self, _modal, event: &ConversationPickerEvent, cx| {
                this.conversation_picker = None;
                let Some(cursor) = this.pending_conversation_choice.take() else {
                    cx.notify();
                    return;
                };
                match event {
                    ConversationPickerEvent::Pick { conversation_id } => {
                        let Some(session) = this
                            .projects
                            .get_mut(cursor.project_idx)
                            .and_then(|p| p.sessions.get_mut(cursor.session_idx))
                        else {
                            cx.notify();
                            return;
                        };
                        tracing::info!(
                            "conversation picker: session {} -> conversation {}",
                            session.id,
                            conversation_id
                        );
                        // A pointer equal to the workspace id is stored as None,
                        // matching `with_claude_session_id`.
                        session.claude_session_id =
                            Some(conversation_id.clone()).filter(|c| c != &session.id);
                        // The user has now decided. Stop asking on every resume.
                        session.conversation_choice_explicit = true;
                        // Only a session with no live PTY can be resumed into
                        // the chosen conversation right now. Restarting a
                        // running one would kill the agent mid-turn and lose
                        // whatever the user had typed, so record the choice and
                        // let it take effect on the next resume instead.
                        let idle = matches!(
                            session.status,
                            SessionStatus::Suspended | SessionStatus::Done
                        );
                        if !idle {
                            session.operation_result = Some(OperationResult::transient(
                                "Conversation switched. It takes effect the next \
                                 time this session resumes.",
                            ));
                        }

                        this.mark_state_dirty();
                        if idle {
                            // Replay the resume. `resume_session` needs a
                            // Window, which a subscription doesn't have, so go
                            // through the pending-action queue. The one-shot
                            // flag stops the picker reopening on the choice
                            // just made.
                            this.conversation_choice_confirmed = Some(cursor);
                            this.pending_action = Some(
                                SessionAction::ResumeSession {
                                    project_idx: cursor.project_idx,
                                    session_idx: cursor.session_idx,
                                }
                                .into(),
                            );
                        }
                    }
                    ConversationPickerEvent::Cancel => {
                        // Leave the session suspended and the pointer untouched.
                        tracing::info!("conversation picker: cancelled");
                    }
                }
                cx.notify();
            },
        )
        .detach();

        self.pending_conversation_choice = Some(cursor);
        self.conversation_picker = Some(entity);
        cx.notify();
    }

    /// Resume a Suspended session by spawning a fresh PTY with
    /// `claude --resume <id>` inside the stored clone_path.
    ///
    /// The session retains its original `id` — Claude picks up the
    /// conversation from its jsonl history.
    ///
    /// `mode` says who asked. [`ResumeMode::Foreground`] is a person (a click,
    /// the launch auto-resume): the session becomes active and takes the
    /// keyboard. [`ResumeMode::Background`] is the launch reopen (DEV-1449),
    /// starting several sessions nobody is looking at: it leaves the selection
    /// and focus alone, and does nothing that needs a person — no conversation
    /// picker, no workspace rebuild. Those sessions stay paused for a click.
    ///
    /// Returns whether a process was started.
    pub(crate) fn resume_session(
        &mut self,
        cursor: SessionCursor,
        mode: ResumeMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let background = mode == ResumeMode::Background;
        let Some(project) = self.projects.get(cursor.project_idx) else {
            return false;
        };
        let Some(session) = project.sessions.get(cursor.session_idx) else {
            return false;
        };
        // A pulled session records a clone_path rebased to this Mac's workspace
        // root that was never actually created here — so a missing directory is
        // just as much "no workspace" as a `None` path. Treat both the same:
        // rebuild the workspace from the project + synced transcript, then this
        // resume runs again for real.
        let clone_path = match session.clone_path.clone() {
            Some(path) if path.exists() => path,
            _ if background => {
                warn!(
                    "Not reopening session {} — its session folder isn't on this Mac",
                    session.id
                );
                return false;
            }
            other => {
                if self.user_settings.sync.is_configured() {
                    self.materialize_pulled_session(cursor, window, cx);
                } else {
                    warn!(
                        "Cannot resume session {} — no workspace on this Mac ({}) and \
                         sync isn't configured",
                        session.id,
                        other
                            .as_deref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "none".to_string()),
                    );
                    self.sync_notice = Some(
                        "This session was pulled from another Mac. Configure Settings → Sync \
                         so its session folder can be rebuilt here."
                            .to_string(),
                    );
                    // DEV-27: also surface an actionable per-row failure so the
                    // session shows why it can't resume, not just the global notice.
                    if let Some(session) = self
                        .projects
                        .get_mut(cursor.project_idx)
                        .and_then(|p| p.sessions.get_mut(cursor.session_idx))
                    {
                        session.operation_error = Some(OperationError {
                            kind: OperationErrorKind::Resume,
                            message:
                                "Session folder is unavailable. Restore it or discard this session."
                                    .into(),
                        });
                    }
                    cx.notify();
                }
                return false;
            }
        };

        // Resume the *current* Claude conversation. For a session that was
        // `/clear`ed, this is the rotated id (persisted on the session), not
        // the original workspace `id` — resuming the latter would replay the
        // pre-clear transcript.
        let session_id = session.claude_session_id().to_string();
        let label = session.label.clone();
        let stored_agent_id = session.agent_id.clone();
        // Whether Allele ever positively learned which conversation is live,
        // and whether the user has already settled the question by hand.
        let pointer_known = session.claude_session_id.is_some();
        let choice_explicit = session.conversation_choice_explicit;

        // Resolve the agent. Prefer the session's stored agent_id so a
        // resume always uses whatever spawned the session originally,
        // even if the user has since changed the global default.
        // Falls back to allele.json → global default → first enabled.
        let project_override =
            config::ProjectConfig::load(&project.source_path).and_then(|c| c.agent);
        // The project's declared environment (DEV-485). Resolved here, from the
        // source repo, because the clone does not exist yet.
        let project_env = config::ProjectEnv::resolve(&project.source_path, &project.settings);
        let agent = agents::resolve(
            &self.user_settings.agents,
            self.user_settings.default_agent.as_deref(),
            project_override.as_deref(),
            stored_agent_id.as_deref(),
        )
        .cloned();

        // A workspace is not one conversation. Claude Code rotates to a fresh
        // transcript on `/clear` and on some compactions, and `session_id`
        // above is only as fresh as the last hook event Allele managed to
        // observe — a rotation that happens while Allele isn't running is never
        // recorded. Resuming the stale pointer then replays *older* work with
        // no visible error, because the superseded `.jsonl` is still on disk
        // and every existence check passes.
        //
        // So when the pointer isn't the newest conversation in the workspace,
        // ask rather than guess. Everything else resumes exactly as before.
        //
        // Claude-only: no other agent keeps transcripts under
        // `~/.claude/projects`, so there is nothing there to disambiguate.
        let is_claude = agent
            .as_ref()
            .is_some_and(|a| matches!(a.kind, settings::AgentKind::Claude));
        // One-shot: the user has just chosen, so don't re-ask for that choice.
        // Not taken in the background: that confirmation belongs to whatever
        // the person just picked, not to a session being reopened.
        let choice_confirmed =
            !background && self.conversation_choice_confirmed.take() == Some(cursor);
        if is_claude
            && !choice_confirmed
            && self.conversation_picker.is_none()
            && conversations::resume_is_ambiguous(
                &clone_path,
                &session_id,
                pointer_known,
                choice_explicit,
            )
        {
            if background {
                // Guessing here is DEV-412's bug. Leave it paused; clicking it
                // asks.
                info!("Not reopening session {label} — which conversation to resume is ambiguous");
                return false;
            }
            self.open_conversation_picker(cursor, &clone_path, &label, &session_id, cx);
            return false;
        }

        // Only adapters that understand session ids care about history —
        // for claude this gates `--resume` vs `--session-id`.
        //
        // Derive the transcript path from the workspace first: that is a single
        // stat on `~/.claude/projects/<dashed-cwd>/<id>.jsonl`, where the scan
        // below reads all ~580 project directories and stats each one. The scan
        // costs 6.5ms idle but 86ms under the disk load a dispatch creates — on
        // the thread that has to draw, once per click, while someone resumes a
        // list of sessions. It is the same defect DEV-602 took out of the render
        // path and left here.
        //
        // The scan stays as a fallback, so a transcript filed somewhere the
        // derivation does not predict is still found and the session still
        // resumes its conversation rather than silently starting a new one
        // (DEV-609).
        let has_history = crate::transcript::expected_session_jsonl(&clone_path, &session_id)
            .is_some_and(|p| p.exists())
            || crate::transcript::claude_session_history_exists(&session_id);
        let hooks_path_str = self
            .hooks_settings_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());
        let ctx = agents::SpawnCtx {
            session_id: &session_id,
            label: &label,
            hooks_settings_path: hooks_path_str.as_deref(),
            has_history,
            initial_prompt: None,
        };
        let command = agent
            .as_ref()
            .and_then(|a| agents::build_command(a, &ctx, true));

        // Build the new TerminalView on the main thread with window access.
        // Materialise the project environment against the clone. `{{unique_port}}`
        // is not available here — the port is allocated later, in
        // `apply_project_config` — so it resolves for drawer terminals and the
        // startup command but not for the agent PTY. PATH pinning, the reason
        // this exists, does not depend on it. See DEV-485.
        let inherited_path = std::env::var("PATH").ok();
        let agent_env = project_env.materialise(None, &clone_path, inherited_path.as_deref());
        let initial_font_size = self.user_settings.font_size;
        let initial_focus = if background {
            InitialFocus::Leave
        } else {
            InitialFocus::Take
        };
        let terminal_view = cx.new(|cx| {
            TerminalView::new(
                window,
                cx,
                command,
                Some(clone_path.clone()),
                initial_font_size,
                agent_env,
                initial_focus,
            )
        });

        // Subscribe to terminal events so the resumed session wires up the
        // same shortcut actions (NewSession, CloseSession, SwitchSession)
        // as freshly-created ones.
        cx.subscribe(
            &terminal_view,
            |this: &mut Self,
             _tv: Entity<TerminalView>,
             event: &TerminalEvent,
             cx: &mut Context<Self>| {
                match event {
                    TerminalEvent::NewSession => {
                        this.pending_action = Some(SessionAction::NewSessionInActiveProject.into());
                        cx.notify();
                    }
                    TerminalEvent::CloseSession => {
                        this.pending_action = Some(SessionAction::CloseActiveSession.into());
                        cx.notify();
                    }
                    TerminalEvent::SwitchSession(target) => {
                        // Mirror the fresh-spawn handler so Cmd+1..9 also works
                        // from resumed sessions.
                        let target = *target;
                        let mut flat_idx = 0;
                        'outer: for (p_idx, project) in this.projects.iter().enumerate() {
                            for (s_idx, _) in project.sessions.iter().enumerate() {
                                if flat_idx == target {
                                    this.active = Some(SessionCursor {
                                        project_idx: p_idx,
                                        session_idx: s_idx,
                                    });
                                    this.pending_action = Some(SessionAction::FocusActive.into());
                                    cx.notify();
                                    break 'outer;
                                }
                                flat_idx += 1;
                            }
                        }
                    }
                    TerminalEvent::PrevSession => {
                        this.navigate_session(-1, cx);
                    }
                    TerminalEvent::NextSession => {
                        this.navigate_session(1, cx);
                    }
                    TerminalEvent::ToggleDrawer => {
                        this.pending_action = Some(DrawerAction::ToggleDrawer.into());
                        cx.notify();
                    }
                    TerminalEvent::ToggleSidebar => {
                        this.pending_action = Some(SidebarAction::ToggleSidebar.into());
                        cx.notify();
                    }
                    TerminalEvent::ToggleRightSidebar => {
                        this.pending_action = Some(SidebarAction::ToggleRightSidebar.into());
                        cx.notify();
                    }
                    TerminalEvent::OpenScratchPad => {
                        this.pending_action = Some(OverlayAction::OpenScratchPad.into());
                        cx.notify();
                    }
                    TerminalEvent::AdjustFontSize(delta) => {
                        let new_size = clamp_font_size(this.user_settings.font_size + delta);
                        this.pending_action = Some(SettingsAction::UpdateFontSize(new_size).into());
                        cx.notify();
                    }
                    TerminalEvent::ResetFontSize => {
                        this.pending_action =
                            Some(SettingsAction::UpdateFontSize(DEFAULT_FONT_SIZE).into());
                        cx.notify();
                    }
                    TerminalEvent::OpenExternalEditor { path, line_col } => {
                        let cmd = this
                            .user_settings
                            .external_editor_command
                            .as_deref()
                            .unwrap_or(settings::DEFAULT_EXTERNAL_EDITOR);
                        settings::spawn_external_editor(cmd, path, *line_col);
                    }
                    TerminalEvent::ShowDiff { rel_path, staged } => {
                        this.pending_action = Some(
                            SidebarAction::ShowChangedFileDiff {
                                path: rel_path.clone(),
                                staged: *staged,
                            }
                            .into(),
                        );
                        cx.notify();
                    }
                    TerminalEvent::FoldCatchUp => {
                        this.fold_catch_up(cx);
                    }
                    TerminalEvent::EnterPressed => {
                        this.handle_terminal_enter(&_tv, cx);
                    }
                }
            },
        )
        .detach();

        let resolved_agent_id = agent.as_ref().map(|a| a.id.clone());

        // Attach the new PTY to the existing session entry.
        if let Some(session) = self
            .projects
            .get_mut(cursor.project_idx)
            .and_then(|p| p.sessions.get_mut(cursor.session_idx))
        {
            session.terminal_view = Some(terminal_view);
            session.operation_error = None;
            session.set_status(SessionStatus::Running);
            session.last_active = std::time::SystemTime::now();
            session.launched_at = Some(session.last_active);
            // Pin the resolved agent so subsequent resumes pick up the
            // same adapter even if the global default changes. Leaves a
            // previously-stored id alone when nothing could be resolved.
            if resolved_agent_id.is_some() {
                session.agent_id = resolved_agent_id;
            }
            // Grace window: if the PTY exits in the next 3s, the exit
            // watcher reverts to Suspended instead of flipping to Done.
            // Protects against `claude --resume` exiting immediately.
            session.resuming_until =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(3));
            if !background {
                self.active = Some(cursor);
                self.pending_action = Some(SessionAction::FocusActive.into());
            }
        }

        self.apply_project_config(cursor, initial_focus, window, cx);
        self.mark_state_dirty();
        cx.notify();
        true
    }

    /// Discard a session — kill the PTY, delete the APFS clone, remove from
    /// the sidebar, and drop the corresponding entry from `state.json`.
    ///
    /// This is the *destructive* path, reached only through the explicit
    /// Discard action with confirmation. The plain Close action uses
    /// `close_session_keep_clone` instead.
    pub(crate) fn remove_session(
        &mut self,
        cursor: SessionCursor,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.get_mut(cursor.project_idx) else {
            return;
        };
        if cursor.session_idx >= project.sessions.len() {
            return;
        }

        // Pull the session out of the list immediately
        let removed = project.sessions.remove(cursor.session_idx);
        let clone_path = removed.clone_path.clone();
        let removed_label = removed.label.clone();
        let removed_session_id = removed.id.clone();
        let removed_browser_tab_id = removed.browser_tab_id;
        let runs_shutdown = removed.orchestration.runs_startup();
        // Captured before drop(removed) / end of &mut project borrow.
        let canonical_for_task = project.source_path.clone();
        let session_id_for_task = removed.id.clone();
        // Global and project strip paths together (DEV-1473), stripped from
        // the trash entry once the workspace has moved there.
        let rebuildable_for_task = project
            .settings
            .cleanup_paths(&self.user_settings.session_cleanup_paths);

        // Preserve the session's metadata in the archive list so the
        // sidebar archive browser can show a human-readable label.
        //
        // Unconditional since DEV-686 removed merge-and-close: there is no
        // longer any path by which a session's work is already in canonical,
        // so there is nothing to skip for. Always preserving is also the safe
        // direction — an extra archive entry costs a row, a missing one costs
        // the only handle on the work.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // An older row for this id shares the ref and trash names the discard is
        // about to write, so its expiry would delete the new archive (DEV-1631).
        project.archives.retain(|a| a.id != removed.id);
        project.archives.push(ArchivedSession {
            id: removed.id.clone(),
            project_id: project.id.clone(),
            label: removed_label.clone(),
            archived_at: now,
            orchestration: Some(removed.orchestration),
            handover: removed.handover.clone(),
        });

        // Register Chrome-tab cleanup as a hook on the PTY: when the
        // terminal is dropped below, the tab closes as part of the same
        // teardown sequence (alongside SIGTERM to any dev servers).
        // Suspended sessions have no terminal_view, so fall back to the
        // direct call. Integration-disabled case: still no-op.
        let close_tab = self
            .user_settings
            .browser_integration_enabled
            .then_some(removed_browser_tab_id)
            .flatten();
        if let Some(id) = close_tab {
            match removed.terminal_view.as_ref() {
                Some(tv) => tv.update(cx, |view, _| {
                    view.on_close(move || {
                        let _ = browser::close_tab(id);
                    });
                }),
                None => {
                    let _ = browser::close_tab(id);
                }
            }
        }

        // Resolve the project-declared shutdown command (if any) up front:
        // a cheap config load plus string substitution, done here while
        // `project` and `removed` are still in scope for the settings and
        // port lookups. The command *itself* is run off-thread in the
        // archive pipeline below — running it in-line would block GPUI's
        // render loop, giving the user a spinning beach ball whenever a
        // shutdown hook is slow (dev-server teardown, `docker compose
        // down`, proxy-route cleanup, …).
        //
        // A lightweight session never ran the matching `startup`, so running
        // `shutdown` on the way out would be tearing down services it never
        // brought up — at best a no-op, at worst it stops something another
        // session is using. See DEV-400.
        let shutdown_cmd = clone_path
            .as_ref()
            .filter(|_| runs_shutdown)
            .and_then(|clone_path| {
                let cfg = config::ProjectConfig::load(clone_path)
                    .or_else(|| config::ProjectConfig::from_settings(&project.settings))?;
                let cmd = cfg
                    .shutdown
                    .as_ref()
                    .map(|s| config::resolve_script_command(s, &project.name))
                    .map(|s| config::substitute(&s, removed.allocated_port, clone_path))
                    .filter(|s| !s.trim().is_empty())?;
                // Same environment the session ran under, so a teardown script
                // resolves the same toolchain its startup counterpart did.
                let inherited_path = std::env::var("PATH").ok();
                let mut env = config::ProjectEnv::from_config(&cfg, &project.settings).materialise(
                    removed.allocated_port,
                    clone_path,
                    inherited_path.as_deref(),
                );
                // Symmetrically with `startup` (DEV-950): a teardown script is
                // arbitrary shell too, and a redirected instance's one must not
                // resolve the live app's root.
                crate::paths::overlay_child_home(&mut env);
                Some((cmd, env))
            });

        let cleans_up = self.user_settings.discard_cleans_up;

        // Drop the Session — this frees the terminal_view entity (if any),
        // which fires cleanup hooks then kills the PTY process group via
        // the Drop impl on PtyTerminal. Suspended sessions have
        // `terminal_view = None` so there's no PTY to kill; only the
        // clone needs cleanup.
        drop(removed);
        let _ = removed_session_id; // reserved for future use

        // Show an "Archiving…" placeholder if there's a clone to clean up
        let placeholder_id = uuid::Uuid::new_v4().to_string();
        if clone_path.is_some() {
            project.loading_sessions.push(project::LoadingSession {
                id: placeholder_id.clone(),
                label: format!("{removed_label} (archiving)"),
                status: "Archiving session folder…".into(),
                archiving: true,
            });
        }

        // If the removed session was the active one, clear active selection
        // (so the main content area shows the empty state immediately).
        if let Some(active) = self.active {
            if active == cursor {
                // Try to pick another session in the same project first
                let project = &self.projects[cursor.project_idx];
                self.active = if !project.sessions.is_empty() {
                    let new_session_idx = cursor.session_idx.min(project.sessions.len() - 1);
                    Some(SessionCursor {
                        project_idx: cursor.project_idx,
                        session_idx: new_session_idx,
                    })
                } else {
                    // Fall back to any session in any project
                    self.projects.iter().enumerate().find_map(|(p_idx, p)| {
                        if !p.sessions.is_empty() {
                            Some(SessionCursor {
                                project_idx: p_idx,
                                session_idx: 0,
                            })
                        } else {
                            None
                        }
                    })
                };
            } else if active.project_idx == cursor.project_idx
                && active.session_idx > cursor.session_idx
            {
                // Active session in same project shifted down by one
                self.active = Some(SessionCursor {
                    project_idx: active.project_idx,
                    session_idx: active.session_idx - 1,
                });
            }
        }

        // Persist the updated session list now that the entry is gone.
        self.mark_state_dirty();
        cx.notify();

        // Spawn the archive-then-delete pipeline on a background task
        if let Some(clone_path) = clone_path {
            let project_idx = cursor.project_idx;
            let placeholder_id_for_task = placeholder_id.clone();
            cx.spawn(async move |this, cx| {
                let delete_result = cx
                    .background_executor()
                    .spawn(async move {
                        // Run the project-declared shutdown command first —
                        // it needs the clone to still exist as its working
                        // directory, and must run before the clone is
                        // archived/trashed. Off the UI thread, so a slow
                        // hook can't freeze the app. Failure is logged and
                        // teardown continues so a broken hook can't strand
                        // the clone on disk.
                        if let Some((cmd, env)) = shutdown_cmd {
                            match std::process::Command::new("sh")
                                .arg("-c")
                                .arg(&cmd)
                                .current_dir(&clone_path)
                                .envs(env)
                                .status()
                            {
                                Ok(s) if !s.success() => {
                                    warn!("allele: shutdown command exited with {s} — continuing");
                                }
                                Err(e) => {
                                    warn!(
                                        "allele: failed to run shutdown command: {e} — continuing"
                                    );
                                }
                                _ => {}
                            }
                        }

                        // Degenerate case: if the session's "clone path"
                        // is canonical itself (Phase C fallback when the
                        // clonefile syscall failed), skip the archive
                        // pipeline — no session branch exists, the fetch
                        // would be a no-op self-fetch, and trash_clone
                        // will bail on the workspace-dir safety check.
                        if clone_path == canonical_for_task {
                            return clone::delete_clone(&clone_path);
                        }
                        // Cargo can only say where the build folder is while
                        // the workspace is in its place (DEV-1903).
                        let build_folders = if cleans_up {
                            clone::build_folders::of_clone(
                                &clone_path,
                                &canonical_for_task,
                                clone::build_folders::ask_cargo,
                            )
                        } else {
                            Vec::new()
                        };
                        // Archive the session's work into canonical
                        // before the clone is trashed. Order is
                        // load-bearing — the archive must run while
                        // the clone still exists.
                        //
                        // Only a complete archive (auto-commit and fetch
                        // both succeeded) lets the trash copy be stripped
                        // to git-ignored files (DEV-1473); otherwise it
                        // keeps everything but the cleanup paths, as it
                        // always has.
                        match git::archive_session_complete(
                            &canonical_for_task,
                            &clone_path,
                            &session_id_for_task,
                        ) {
                            Ok(()) => {
                                // No cleanup list here: the strip below
                                // removes it, so two threads never strip
                                // the same entry at once.
                                let entry = clone::trash_clone(&clone_path, &[])?;
                                if cleans_up {
                                    clone::build_folders::spawn_removal(
                                        build_folders,
                                        entry.clone(),
                                        canonical_for_task.clone(),
                                        session_id_for_task.clone(),
                                    );
                                }
                                clone::archive_trash::spawn_strip_to_ignored(
                                    entry,
                                    canonical_for_task,
                                    session_id_for_task,
                                    rebuildable_for_task,
                                );
                                Ok(())
                            }
                            Err(e) => {
                                warn!(
                                    "archive_session failed for {session_id_for_task}: {e} \
                                     — keeping the full trash copy"
                                );
                                clone::trash_clone(&clone_path, &rebuildable_for_task).map(|_| ())
                            }
                        }
                    })
                    .await;

                if let Err(e) = delete_result {
                    warn!("Failed to delete clone: {e}");
                }

                // Remove the placeholder on the main thread
                let _ = this.update(cx, |this: &mut Self, cx| {
                    if let Some(project) = this.projects.get_mut(project_idx) {
                        project
                            .loading_sessions
                            .retain(|l| l.id != placeholder_id_for_task);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// The current loss verdict for the session at `cursor`, if it is idle
    /// enough to be judged and its verdict is up to date (DEV-1260).
    pub(crate) fn loss_verdict(
        &self,
        cursor: SessionCursor,
    ) -> Option<&crate::session::rest::LossVerdict> {
        let project = self.projects.get(cursor.project_idx)?;
        let session = project.sessions.get(cursor.session_idx)?;
        crate::session::rest::shown_verdict(
            session,
            project,
            &self.loss_verdicts,
            std::time::SystemTime::now(),
            Self::rest_after_for(&self.scope_settings(), project),
        )
    }

    /// "Put N to rest" (DEV-1260): archive every idle session that holds
    /// nothing unique, through the same `remove_session` path a confirmed
    /// discard takes, so each one lands under an archive ref and can be
    /// restored from the sidebar's ARCHIVES list.
    ///
    /// Resolved by id one at a time, because each removal shifts the indices
    /// of the sessions after it.
    pub(crate) fn put_to_rest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = self.scope_settings();
        let ids = crate::session::rest::rest_candidates(
            &self.projects,
            &self.loss_verdicts,
            std::time::SystemTime::now(),
            |p| Self::rest_after_for(&scope, p),
        );
        if ids.is_empty() {
            return;
        }
        // Any armed discard prompt points at an index that is about to move.
        self.confirming.discard = None;
        info!(
            "put to rest: archiving {} nothing-unique session(s)",
            ids.len()
        );
        for id in ids {
            let cursor = self.projects.iter().enumerate().find_map(|(p_idx, p)| {
                p.sessions
                    .iter()
                    .position(|s| s.id == id)
                    .map(|s_idx| SessionCursor {
                        project_idx: p_idx,
                        session_idx: s_idx,
                    })
            });
            if let Some(cursor) = cursor {
                self.remove_session(cursor, window, cx);
            }
        }
        cx.notify();
    }

    /// Idle sessions owed a loss-verdict pass (DEV-1260), and a prune of
    /// verdicts for sessions that are gone. Foreground, but touches no disk.
    pub(crate) fn loss_verdict_jobs(&mut self) -> Vec<crate::session::rest::VerdictJob> {
        self.loss_verdicts.retain_sessions(
            self.projects
                .iter()
                .flat_map(|p| p.sessions.iter().map(|s| s.id.as_str())),
        );
        let scope = self.scope_settings();
        crate::session::rest::verdict_jobs(
            &self.projects,
            &crate::repo_prefs::ScopePrefs::allele(&scope),
            &self.loss_verdicts,
            std::time::SystemTime::now(),
            |p| Self::rest_after_for(&scope, p),
        )
    }

    /// Sessions whose resumability wants refreshing, as `(id, clone path)`.
    ///
    /// Collected on the foreground and answered off it: each answer costs a
    /// stat on the clone plus a scan of `~/.claude/projects`, which is why it
    /// is never computed during render (DEV-602).
    pub(crate) fn resumable_targets(&self) -> Vec<(String, Option<std::path::PathBuf>)> {
        self.projects
            .iter()
            .flat_map(|p| p.sessions.iter())
            .map(|s| (s.id.clone(), s.clone_path.clone()))
            .collect()
    }

    /// Store a refreshed resumability flag, returning whether it changed — so
    /// a caller can skip a repaint that would show nothing new.
    pub(crate) fn record_resumable(&mut self, session_id: &str, resumable: bool) -> bool {
        for project in &mut self.projects {
            for session in &mut project.sessions {
                if session.id == session_id {
                    if session.resumable == Some(resumable) {
                        return false;
                    }
                    session.resumable = Some(resumable);
                    return true;
                }
            }
        }
        false
    }

    /// Every session id that may legitimately own a file in `~/.allele/events`.
    ///
    /// Both ids per session, deliberately: `/clear` rotates the Claude
    /// conversation id, and the hook receiver names the events file after
    /// whichever id the hook fired under. Pruning on `Session::id` alone would
    /// delete the live events of every session that has ever been cleared.
    /// Loading sessions count too — their agent can be writing events before
    /// the clone lands (DEV-602).
    /// Whether this window holds the session with this allele id or Claude
    /// session id (DEV-1506): how a per-process service finds the window a
    /// request or event is about.
    pub(crate) fn holds_session(&self, id: &str) -> bool {
        self.projects.iter().any(|p| {
            p.sessions
                .iter()
                .any(|s| s.id == id || s.claude_session_id() == id)
                || p.loading_sessions.iter().any(|l| l.id == id)
        })
    }

    /// Switch to the session with this Allele id, with the keyboard in its
    /// terminal. False if this window does not have it.
    pub(crate) fn show_session(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let Some(SessionCursor {
            project_idx,
            session_idx,
        }) = self.cursor_for_session_id(id)
        else {
            return false;
        };
        self.main_tab = crate::app_state::MainTab::Claude;
        // Selecting puts the keyboard in its terminal.
        self.pending_action = Some(
            SessionAction::SelectSession {
                project_idx,
                session_idx,
            }
            .into(),
        );
        cx.notify();
        true
    }

    pub(crate) fn live_event_ids(&self) -> std::collections::HashSet<String> {
        let mut live = std::collections::HashSet::new();
        for project in self.projects.iter() {
            for session in project.sessions.iter() {
                live.insert(session.id.clone());
                live.insert(session.claude_session_id().to_string());
            }
            for loading in project.loading_sessions.iter() {
                live.insert(loading.id.clone());
            }
        }
        live
    }

    /// Push a session's bundle (metadata) up to the configured sync store.
    /// Gathers the session/project data on the main thread, then does the git
    /// precondition check + encrypted upload off-thread via the sync bridge.
    pub(crate) fn sync_up_session(
        &mut self,
        cursor: crate::actions::SessionCursor,
        cx: &mut Context<Self>,
    ) {
        // Gather everything the background task needs as owned values, so no
        // borrow of `self.projects` outlives the mutable settings calls below.
        let (persisted, project_name, source_path, repo_prefs, clone_path, label) = {
            let Some(project) = self.projects.get(cursor.project_idx) else {
                return;
            };
            let Some(session) = project.sessions.get(cursor.session_idx) else {
                return;
            };
            (
                crate::state::PersistedSession::from_session(session, &project.id),
                project.name.clone(),
                project.source_path.clone(),
                crate::repo_prefs::RepoPrefs::for_project(
                    &self.scope_settings(),
                    &project.settings,
                ),
                session.clone_path.clone(),
                session.label.clone(),
            )
        };

        let device_id = self.user_settings.sync.ensure_device_id();
        self.mark_settings_dirty();
        let settings = self.user_settings.sync.clone();
        if !settings.is_configured() {
            self.sync_notice = Some("Configure sync in Settings → Sync first.".to_string());
            cx.notify();
            return;
        }

        self.sync_notice = Some(format!("Syncing \u{201c}{label}\u{201d} up\u{2026}"));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    sync_up_blocking(
                        &settings,
                        &persisted,
                        &project_name,
                        &source_path,
                        &repo_prefs,
                        clone_path.as_deref(),
                        &device_id,
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.sync_notice = Some(match outcome {
                    Ok(rev) => format!("Synced \u{201c}{label}\u{201d} up (revision {rev})."),
                    Err(e) => format!("Sync failed: {e}"),
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Open the remote-session browser: list the bundles in the configured
    /// store off-thread, then present them in a picker overlay.
    pub(crate) fn open_remote_browser(&mut self, cx: &mut Context<Self>) {
        let device_id = self.user_settings.sync.ensure_device_id();
        self.mark_settings_dirty();
        let _ = device_id;
        let settings = self.user_settings.sync.clone();
        if !settings.is_configured() {
            self.sync_notice = Some("Configure sync in Settings → Sync first.".to_string());
            cx.notify();
            return;
        }

        self.sync_notice = Some("Loading remote sessions\u{2026}".to_string());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let listed = cx
                .background_executor()
                .spawn(async move { list_remote_blocking(&settings) })
                .await;
            let _ = this.update(cx, |this, cx| match listed {
                Ok(sessions) => {
                    this.sync_notice = None;
                    let entity =
                        cx.new(|cx| crate::remote_browser::RemoteBrowser::new(cx, sessions));
                    cx.subscribe(&entity, Self::on_remote_browser_event)
                        .detach();
                    this.remote_browser = Some(entity);
                    cx.notify();
                }
                Err(e) => {
                    this.sync_notice = Some(format!("Couldn't load remote sessions: {e}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Bridge the browser's `Pull` / `Close` events onto AppState.
    fn on_remote_browser_event(
        this: &mut Self,
        _browser: Entity<crate::remote_browser::RemoteBrowser>,
        event: &crate::remote_browser::RemoteBrowserEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            crate::remote_browser::RemoteBrowserEvent::Pull { session_id } => {
                this.pull_remote_session(session_id.clone(), cx);
            }
            crate::remote_browser::RemoteBrowserEvent::Close => {
                this.remote_browser = None;
                cx.notify();
            }
        }
    }

    /// Pull a chosen remote session onto this machine: fetch its bundle, resolve
    /// its project against local projects (the sync gate), and apply it. A first
    /// pull inserts an inert `Suspended` row (cold-resumes on click). A pull of a
    /// *newer* revision of a session already here replaces the local row and
    /// drops its stale clone, so the click re-materializes it at the new
    /// revision — the round-trip (A → B → A) needs no manual discard. A same-or-
    /// older revision is left untouched.
    pub(crate) fn pull_remote_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        let settings = self.user_settings.sync.clone();
        if !settings.is_configured() {
            self.sync_notice = Some("Configure sync in Settings → Sync first.".to_string());
            cx.notify();
            return;
        }

        let projects: Vec<PullCandidate> = self
            .projects
            .iter()
            .map(|p| PullCandidate {
                project_id: p.id.clone(),
                name: p.name.clone(),
                source_path: p.source_path.clone(),
                repo_prefs: crate::repo_prefs::RepoPrefs::for_project(
                    &self.user_settings,
                    &p.settings,
                ),
            })
            .collect();

        self.sync_notice = Some("Pulling session\u{2026}".to_string());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { pull_blocking(&settings, projects, &session_id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match outcome {
                    Ok(PullOutcome::Ready(session, revision)) => {
                        this.apply_pulled_session(*session, revision, cx);
                    }
                    Ok(PullOutcome::ProjectMissing(name)) => {
                        this.sync_notice = Some(format!(
                            "No single project on this Mac matches \u{201c}{name}\u{201d}. Add it, or \
                             rename one if two projects here share the name."
                        ));
                    }
                    Ok(PullOutcome::Vanished) => {
                        this.sync_notice =
                            Some("That session is no longer in the store.".to_string());
                    }
                    Err(e) => {
                        this.sync_notice = Some(format!("Pull failed: {e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Apply a resolved pulled session: insert it (first pull), replace it and
    /// drop the stale clone (newer revision), or leave it (same/older). Records
    /// the pulled revision as this device's base in the ledger on apply.
    fn apply_pulled_session(
        &mut self,
        session: crate::state::PersistedSession,
        revision: u64,
        cx: &mut Context<Self>,
    ) {
        let id = session.id.clone();
        let label = session.label.clone();

        let existing = self.projects.iter().enumerate().find_map(|(pi, p)| {
            p.sessions
                .iter()
                .position(|s| s.id == id)
                .map(|si| (pi, si))
        });

        let mut ledger = crate::sync::ledger::SyncLedger::load();
        let base = ledger.base_revision(&id).unwrap_or(0);

        match existing {
            Some(_) if revision <= base => {
                self.sync_notice = Some(format!(
                    "\u{201c}{label}\u{201d} is already up to date (revision {base})."
                ));
                return;
            }
            Some((pi, si)) => {
                // Newer revision — replace in place and drop the stale clone so
                // the next click re-materializes the workspace at this revision.
                let old_clone = self.projects[pi].sessions[si].clone_path.clone();
                let source = self.projects[pi].source_path.clone();
                if let Some(clone_path) = old_clone {
                    if clone_path.exists() && clone_path != source {
                        delete_clone_in_background(cx, clone_path);
                    }
                }
                self.projects[pi].sessions[si] =
                    replace_preserving_local(&self.projects[pi].sessions[si], &session);
                self.sync_notice = Some(format!(
                    "Updated \u{201c}{label}\u{201d} to revision {revision} — open it to load the work."
                ));
            }
            None => {
                self.insert_pulled_session(session);
                self.sync_notice = Some(format!("Pulled \u{201c}{label}\u{201d}."));
            }
        }

        ledger.record_synced(&id, revision);
        let _ = ledger.save();
        self.mark_state_dirty();
        self.remote_browser = None;
    }

    /// Materialize a pulled `PersistedSession` into live state as a `Suspended`
    /// row (mirrors the startup rehydration path). No-op if its owning project
    /// isn't loaded — the sync gate should have blocked that earlier.
    fn insert_pulled_session(&mut self, persisted: crate::state::PersistedSession) {
        let Some(project) = self
            .projects
            .iter_mut()
            .find(|p| p.id == persisted.project_id)
        else {
            warn!(
                "Pulled session {} has no local project {}",
                persisted.id, persisted.project_id
            );
            return;
        };
        project.sessions.push(session_from_persisted(&persisted));
    }

    /// Rebuild a pulled session's workspace on this Mac, then resume it. Clones
    /// the project on the session's branch and restores the synced transcript
    /// off-thread, sets the session's `clone_path`, and hands back to
    /// [`AppState::resume_session`] — which now finds a workspace and proceeds.
    pub(crate) fn materialize_pulled_session(
        &mut self,
        cursor: crate::actions::SessionCursor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (
            session_id,
            conversation_id,
            branch_name,
            project_source,
            project_name,
            repo_prefs,
            cleanup_paths,
        ) = {
            let Some(project) = self.projects.get(cursor.project_idx) else {
                return;
            };
            let Some(session) = project.sessions.get(cursor.session_idx) else {
                return;
            };
            (
                session.id.clone(),
                session.claude_session_id().to_string(),
                session.branch_name.clone(),
                project.source_path.clone(),
                project.name.clone(),
                crate::repo_prefs::RepoPrefs::for_project(
                    &self.scope_settings(),
                    &project.settings,
                ),
                project
                    .settings
                    .cleanup_paths(&self.user_settings.session_cleanup_paths),
            )
        };
        let settings = self.user_settings.sync.clone();

        self.sync_notice = Some("Setting up the pulled session\u{2026}".to_string());
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    materialize_blocking(
                        &settings,
                        &session_id,
                        &conversation_id,
                        branch_name.as_deref(),
                        &project_source,
                        &project_name,
                        &cleanup_paths,
                        &repo_prefs,
                    )
                })
                .await;
            let _ = this.update_in(cx, move |this: &mut Self, window, cx| match result {
                Ok(clone_path) => {
                    if let Some(session) = this
                        .projects
                        .get_mut(cursor.project_idx)
                        .and_then(|p| p.sessions.get_mut(cursor.session_idx))
                    {
                        session.clone_path = Some(clone_path);
                    }
                    this.mark_state_dirty();
                    this.sync_notice = None;
                    // The workspace exists now — resume for real.
                    this.resume_session(cursor, ResumeMode::Foreground, window, cx);
                }
                Err(e) => {
                    this.sync_notice = Some(format!("Couldn't set up the pulled session: {e}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

/// Build a `Suspended` live [`Session`] from a pulled `PersistedSession`,
/// mirroring the startup rehydration path. Shared by first-pull insert and
/// newer-revision replace.
pub(crate) fn session_from_persisted(persisted: &crate::state::PersistedSession) -> Session {
    let mut session = Session::suspended_from_persisted(
        persisted.id.clone(),
        persisted.label.clone(),
        persisted.started_at,
        persisted.last_active,
        std::time::Duration::from_secs(persisted.active_runtime_secs),
        persisted.clone_path.clone(),
        persisted.orchestration(),
    )
    .with_drawer_tabs(persisted.drawer_tabs(), persisted.drawer_active_tab)
    .with_browser(persisted.browser_tab_id, persisted.browser_last_url.clone())
    .with_agent_id(persisted.agent_id.clone())
    .with_claude_session_id(persisted.claude_session_id.clone());
    session.pinned = persisted.pinned;
    session.comment = persisted.comment.clone();
    session.purpose = persisted.purpose.clone();
    session.branch_name = persisted.branch_name.clone();
    session.branch_locked = persisted.branch_locked;
    session.origin = persisted.origin.clone();
    session.handover = persisted.handover.clone();
    // `session.group` is deliberately left `None`: a pulled session arrives
    // ungrouped (DEV-853), and `SessionBundleMeta::to_persisted` already drops
    // the field on the way in. Stated here so this reads as a decision rather
    // than a field someone forgot.
    session
}

/// Build the replacement row for a session this machine already has, carrying
/// across the state the bundle does not.
///
/// A *new* pulled session arrives ungrouped because nothing here has filed it
/// yet (DEV-853). Replacing one that already exists is the opposite case:
/// someone put it in a group on this machine, and a sync hop must not quietly
/// take it out of one — if it was the group's only member, the header would
/// vanish too, and the loss persists on the next state write.
///
/// `pinned` and `comment` survive this path only because the bundle carries
/// them. `group` does not travel, so it has to be carried by hand, and anything
/// else added later that is local-only belongs here beside it.
fn replace_preserving_local(
    existing: &Session,
    pulled: &crate::state::PersistedSession,
) -> Session {
    let mut replacement = session_from_persisted(pulled);
    replacement.group = existing.group.clone();
    replacement.handover = replacement.handover.or(&existing.handover);
    replacement
}

/// Owned result of a background pull, handed back to the main thread.
enum PullOutcome {
    /// Resolved to a local project; ready to insert as this session.
    Ready(Box<crate::state::PersistedSession>, u64),
    /// The bundle's project isn't present locally — the sync gate blocked it.
    ProjectMissing(String),
    /// The bundle disappeared from the store between listing and pulling.
    Vanished,
}

/// Background worker: list every remote session header from the store.
fn list_remote_blocking(
    settings: &crate::settings::SyncSettings,
) -> anyhow::Result<Vec<crate::sync::pull::RemoteSession>> {
    let store = crate::sync::config::build_store_from_settings(settings)?;
    crate::rt::block_on(crate::sync::pull::list_remote_sessions(store.as_ref()))
}

/// Background worker: fetch a bundle, resolve it against local projects, and —
/// on a match — record the pulled revision in the ledger. The live-state insert
/// happens back on the main thread.
/// A local project a pulled bundle may belong to, captured on the foreground.
struct PullCandidate {
    project_id: String,
    name: String,
    source_path: std::path::PathBuf,
    repo_prefs: crate::repo_prefs::RepoPrefs,
}

fn pull_blocking(
    settings: &crate::settings::SyncSettings,
    projects: Vec<PullCandidate>,
    session_id: &str,
) -> anyhow::Result<PullOutcome> {
    let store = crate::sync::config::build_store_from_settings(settings)?;
    let meta =
        match crate::rt::block_on(crate::sync::pull::fetch_bundle(store.as_ref(), session_id))? {
            Some(meta) => meta,
            None => return Ok(PullOutcome::Vanished),
        };

    let idents: Vec<(String, crate::sync::meta::ProjectIdentity)> = projects
        .into_iter()
        .map(|p| {
            let ident =
                crate::sync::identity::project_identity(&p.name, &p.source_path, &p.repo_prefs);
            (p.project_id, ident)
        })
        .collect();
    let candidates: Vec<crate::sync::identity::Candidate> = idents
        .iter()
        .map(|(pid, ident)| crate::sync::identity::Candidate {
            project_id: pid,
            identity: ident,
        })
        .collect();

    match crate::sync::pull::resolve_pull(&meta, &candidates) {
        crate::sync::pull::PullResolution::Ready(session) => {
            // The ledger is recorded on the main thread once we've decided
            // whether this is a first pull or a newer-revision replace — the
            // comparison needs the current base before it's overwritten.
            Ok(PullOutcome::Ready(Box::new(session), meta.sync.revision))
        }
        crate::sync::pull::PullResolution::ProjectMissing { name } => {
            Ok(PullOutcome::ProjectMissing(name))
        }
    }
}

/// Blocking worker for [`AppState::materialize_pulled_session`]: create the
/// APFS clone, check out the session's branch (fetching it from the remote if
/// needed), and restore the synced Claude transcript into the clone. Returns
/// the new workspace path.
fn materialize_blocking(
    settings: &crate::settings::SyncSettings,
    session_id: &str,
    conversation_id: &str,
    branch_name: Option<&str>,
    project_source: &std::path::Path,
    project_name: &str,
    cleanup_paths: &[String],
    repo_prefs: &crate::repo_prefs::RepoPrefs,
) -> anyhow::Result<std::path::PathBuf> {
    // 1. Copy-on-write clone of the project source.
    let clone_path =
        clone::create_session_clone(project_source, project_name, session_id, cleanup_paths)?;
    if clone_path == project_source {
        anyhow::bail!("workspace clone did not produce a separate directory");
    }
    clone::cleanup_stale_runtime(&clone_path, cleanup_paths);

    // 2. Check out the session's branch at exactly what was pushed. Resolution
    //    is remote-first, so we get the *synced* commit rather than a stale
    //    local copy of the same branch name (which bites the round-trip back to
    //    a machine that already has this branch at an older commit). If the
    //    branch isn't on the remote (an ephemeral one never pushed), this falls
    //    back to a local checkout or a fresh session branch.
    if let Some(branch) = branch_name.map(str::trim).filter(|b| !b.is_empty()) {
        let remote = repo_prefs.resolve_remote(&clone_path);
        match git::checkout_or_create_session_branch(
            &clone_path,
            session_id,
            Some(branch),
            remote.name(),
        ) {
            Ok(resolution) => {
                if let Some(w) = resolution.warning {
                    warn!("pulled session {session_id}: {w}");
                }
            }
            Err(e) => {
                warn!("pulled session {session_id}: branch '{branch}' checkout failed: {e}");
            }
        }
    }

    // Marker file for orphan cleanup, excluded from git (mirrors new sessions).
    let _ = std::fs::write(clone_path.join(".allele-session"), session_id);
    crate::git::exclude_pattern_in_clone(&clone_path, ".allele-session");

    // 3. Restore the synced transcript so `claude --resume` replays the
    //    conversation. Best-effort — a metadata-only bundle just yields a
    //    fresh Claude session in the materialized workspace.
    let store = crate::sync::config::build_store_from_settings(settings)?;
    if let Some(bytes) = crate::rt::block_on(crate::sync::pull::fetch_transcript(
        store.as_ref(),
        session_id,
    ))? {
        if let Some(transcript_path) =
            crate::transcript::expected_session_jsonl(&clone_path, conversation_id)
        {
            if let Some(parent) = transcript_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&transcript_path, bytes)?;
        }
    }

    Ok(clone_path)
}

/// Blocking worker for [`AppState::sync_up_session`] — runs on a background
/// thread: enforce the git precondition, build the encrypted store, and push
/// the bundle. Returns the pushed revision.
fn sync_up_blocking(
    settings: &crate::settings::SyncSettings,
    session: &crate::state::PersistedSession,
    project_name: &str,
    source_path: &std::path::Path,
    repo_prefs: &crate::repo_prefs::RepoPrefs,
    clone_path: Option<&std::path::Path>,
    device_id: &str,
) -> anyhow::Result<u64> {
    // The bundle carries the transcript + metadata but not the code; refuse to
    // push a session whose branch isn't fully on the remote (design §2.5).
    if let Some(clone) = clone_path {
        let readiness = crate::sync::push::check_push_ready(clone);
        if let Some(warning) = readiness.warning() {
            anyhow::bail!("{warning}");
        }
    }

    // Sync the branch the session is ACTUALLY on right now. `branch_name` is set
    // once at creation and goes stale the moment the user `git checkout`s a
    // different branch inside the session — but the readiness check above
    // validated the *live* branch, and the other Mac rebuilds the workspace from
    // whatever we record here, so the two must agree. On a detached HEAD (no
    // branch) we keep the recorded name.
    let mut synced = session.clone();
    if let Some(live_branch) = clone_path.and_then(crate::git::current_branch) {
        synced.branch_name = Some(live_branch);
    }

    // Identify the project by its own remote's URL, not `origin`'s: a
    // project set to `upstream` is that repo, whatever `origin` is (DEV-1510).
    let project = crate::sync::identity::project_identity(project_name, source_path, repo_prefs);
    let store = crate::sync::config::build_store_from_settings(settings)?;
    let mut ledger = crate::sync::ledger::SyncLedger::load();
    let revision = crate::rt::block_on(crate::sync::push::push_session_bundle(
        store.as_ref(),
        &mut ledger,
        &synced,
        project,
        device_id,
        std::time::SystemTime::now(),
    ))?;

    // Upload the Claude transcript so the conversation replays on another Mac.
    // Best-effort: a session whose transcript file doesn't exist yet (never
    // opened, or already cleaned) simply syncs its metadata.
    if let Some(clone) = clone_path {
        let conversation_id = synced.claude_session_id.as_deref().unwrap_or(&synced.id);
        if let Some(transcript_path) =
            crate::transcript::expected_session_jsonl(clone, conversation_id)
        {
            if let Ok(bytes) = std::fs::read(&transcript_path) {
                crate::rt::block_on(crate::sync::push::push_transcript(
                    store.as_ref(),
                    &synced.id,
                    bytes,
                ))?;
            }
        }
    }

    ledger.save()?;
    Ok(revision)
}

#[cfg(test)]
mod tests {
    use super::replace_preserving_local;
    use crate::session::Session;
    use crate::state::PersistedSession;
    use std::time::{Duration, SystemTime};

    fn local(group: Option<&str>) -> Session {
        let now = SystemTime::now();
        let mut s = Session::suspended_from_persisted(
            "s1".into(),
            "Review #1234".into(),
            now,
            now,
            Duration::ZERO,
            None,
            crate::session::Orchestration::Full,
        );
        s.group = group.map(str::to_string);
        s
    }

    /// A bundle never carries a group, so `to_persisted` always produces one
    /// with `group: None` — which is exactly what makes the replace path
    /// dangerous.
    fn pulled() -> PersistedSession {
        let json = r#"{
            "id": "s1",
            "project_id": "p1",
            "label": "Review #1234",
            "clone_path": null,
            "last_known_status": "Suspended",
            "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "drawer_tab_names": [],
            "drawer_active_tab": 0
        }"#;
        serde_json::from_str(json).expect("parses")
    }

    /// Pulling a newer revision of a session this machine already has must not
    /// take it out of its group. The group is local state the bundle knows
    /// nothing about; replacing the row wholesale silently dropped it, and if
    /// the session was its group's only member the header went with it.
    #[test]
    fn pulling_a_newer_revision_keeps_the_local_group() {
        let replacement = replace_preserving_local(&local(Some("review")), &pulled());
        assert_eq!(replacement.group.as_deref(), Some("review"));
    }

    /// And a session that was ungrouped here stays ungrouped — the pull cannot
    /// invent a group either.
    /// A pulled session keeps the mode the bundle carries, for every mode —
    /// both when it is new here and when it replaces a row this machine has.
    #[test]
    fn a_pulled_session_keeps_its_orchestration() {
        use crate::session::Orchestration;
        for mode in [
            Orchestration::Nothing,
            Orchestration::StartupOnly,
            Orchestration::Full,
        ] {
            let mut persisted = pulled();
            persisted.orchestration = Some(mode);
            assert_eq!(
                super::session_from_persisted(&persisted).orchestration,
                mode
            );
            let replacement = replace_preserving_local(&local(None), &persisted);
            assert_eq!(replacement.orchestration, mode);
        }
    }

    #[test]
    fn pulling_over_an_ungrouped_session_leaves_it_ungrouped() {
        let replacement = replace_preserving_local(&local(None), &pulled());
        assert_eq!(replacement.group, None);
    }
}
