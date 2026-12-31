//! Opening a window and building its `AppState` (DEV-1506).
//!
//! Each workspace window is its own `AppState`, built here from the
//! workspace's file and its state file ([`open_workspace`]). The all-projects
//! window ([`open_legacy`]) is built the same way from `settings.json` and
//! `state.json`. What there must be one of per process is started once by
//! `crate::app_services::start`.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use gpui::*;
use tracing::warn;

use crate::actions::{SessionAction, SessionCursor};
use crate::app_state::{
    AppState, ChangesPanelState, ConfirmationState, DrawerState, MainTab, ReaderState, RichState,
    RightPanelState, SidebarState, DRAWER_MIN_HEIGHT, RIGHT_SIDEBAR_MIN_WIDTH, SIDEBAR_MIN_WIDTH,
};
use crate::open_windows::Shows;
use crate::open_workspace::OpenWorkspace;
use crate::project::Project;
use crate::repositories::{JsonFileStateRepo, StateRepository};
use crate::session::Session;
use crate::settings::{ProjectSave, Settings};
use crate::state::{damaged, ArchivedSession, PersistedState};
use crate::workspace::recent::Recent;
use crate::workspace::Workspace;
use crate::{
    archive_retention, catch_up, conversations, git, keymap, paths, reopen, repositories, settings,
    startup, status_feed, text_input,
};

/// What a window is built from.
pub(crate) struct Seed {
    pub(crate) settings: Settings,
    pub(crate) state: PersistedState,
    /// What to say when that state could not be read (DEV-1635).
    pub(crate) state_notice: Option<String>,
    /// The workspace it shows, or `None` for the all-projects window.
    pub(crate) workspace: Option<OpenWorkspace>,
    /// Where its sessions are kept: the workspace's state file, or
    /// `state.json`.
    pub(crate) state_repo: Arc<dyn StateRepository>,
}

/// Bring a window to the front.
fn focus(cx: &mut App, handle: WindowHandle<AppState>) {
    let _ = handle.update(cx, |_, window, _| window.activate_window());
}

/// Allele's settings as they stand: an open window's copy, which may hold a
/// change not yet written, else `settings.json`.
fn current_settings(cx: &mut App) -> Settings {
    match crate::open_windows::lead(cx).and_then(|w| w.upgrade()) {
        Some(state) => state.read(cx).settings_snapshot(),
        None => Settings::load(),
    }
}

/// Open the window that shows every project in `settings.json`, as Allele
/// did before workspaces, or bring it forward if it is open. Kept until
/// DEV-1508 brings those projects into workspaces, so they stay reachable.
pub(crate) fn open_legacy(cx: &mut App) -> Result<AnyWindowHandle, String> {
    if let Some(handle) = crate::open_windows::showing(cx, &Shows::AllProjects) {
        focus(cx, handle);
        return Ok(handle.into());
    }
    let state_file =
        paths::state_file().ok_or_else(|| "no home directory for state.json".to_string())?;
    let seed = Seed {
        settings: current_settings(cx),
        state: damaged::open(&state_file)?,
        state_notice: damaged::window_notice("All projects", &state_file),
        workspace: None,
        state_repo: Arc::new(JsonFileStateRepo::default()),
    };
    Ok(open(cx, seed).into())
}

/// Open the workspace whose file is `file` in a window of its own, or bring
/// its window forward if it is open: a workspace is never open twice. Every
/// open goes to the top of Recent.
///
/// The entry point for everything that opens a workspace: the welcome
/// window, and DEV-1507's header menu and Open workspace picker.
pub(crate) fn open_workspace(cx: &mut App, file: &Path) -> Result<AnyWindowHandle, String> {
    let shows = Shows::Workspace(file.to_path_buf());
    if let Some(handle) = crate::open_windows::showing(cx, &shows) {
        focus(cx, handle);
        Recent::record_opened(file);
        return Ok(handle.into());
    }
    let mut workspace = Workspace::load(file).map_err(|e| e.to_string())?;
    // Sessions point at a project by id, so every entry needs one before
    // the first session is made.
    if workspace.assign_ids() {
        workspace.save_to(file).map_err(|e| e.to_string())?;
    }
    let folder = crate::open_workspace::folder_of(file)
        .ok_or_else(|| format!("{} is not in a workspace folder", file.display()))?;
    let state_file = paths::workspace_state_file(&folder)
        .ok_or_else(|| "no home directory for the workspace's state".to_string())?;
    let seed = Seed {
        settings: current_settings(cx),
        state: damaged::open(&state_file)?,
        state_notice: damaged::window_notice(&workspace.name, &state_file),
        workspace: Some(OpenWorkspace {
            file: file.to_path_buf(),
            workspace,
        }),
        state_repo: Arc::new(JsonFileStateRepo::at(state_file)),
    };
    let handle = open(cx, seed);
    Recent::record_opened(file);
    Ok(handle.into())
}

/// Debug builds only: open each `workspace.toml` named in this variable
/// (separated by `:`) at launch, as if picked from the welcome window. How
/// workspace windows are tested in a sandbox without driving the UI; a path
/// named twice tests that the second open focuses the first window.
pub(crate) const TEST_OPEN_ENV: &str = "ALLELE_TEST_OPEN_WORKSPACES";

/// See [`TEST_OPEN_ENV`]. Does nothing in a release build.
pub(crate) fn test_open_from_env(cx: &mut App) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Ok(list) = std::env::var(TEST_OPEN_ENV) else {
        return;
    };
    // After the welcome window has been on screen a moment, as when a person
    // picks from it.
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(1500))
            .await;
        cx.update(|cx| {
            for file in list.split(':').filter(|f| !f.is_empty()) {
                match open_workspace(cx, Path::new(file)) {
                    Ok(_) => tracing::info!("{TEST_OPEN_ENV}: opened {file}"),
                    Err(e) => warn!("{TEST_OPEN_ENV}: {file}: {e}"),
                }
            }
            if crate::open_windows::count(cx) > 0 {
                crate::welcome::give_way(cx);
            }
        });
    })
    .detach();
}

/// The red ✕, Close workspace (⇧⌘W) and the header menu's item: whether the
/// window may close now. When a session is working or waiting on you, the
/// confirmation comes up over the window instead and it stays open (W8);
/// otherwise the workspace is closed ([`close_window`]) and the caller
/// removes the window.
pub(crate) fn request_close(
    state: &mut AppState,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> bool {
    if crate::workspace_ui::closing::Tally::of(state).needs_confirm() {
        state.workspace_ui.confirming_close = true;
        state.workspace_ui.menu_open = false;
        window.activate_window();
        cx.notify();
        return false;
    }
    close_window(state, window, cx);
    true
}

/// The confirmation's Close: close the workspace and its window.
pub(crate) fn close_now(state: &mut AppState, window: &mut Window, cx: &mut Context<AppState>) {
    close_window(state, window, cx);
    window.remove_window();
}

/// Close a workspace window: what was running reopens when it next opens
/// (the same record a quit writes), its state is written, and when it was
/// the last workspace window the welcome window comes back (W8).
fn close_window(state: &mut AppState, window: &mut Window, cx: &mut Context<AppState>) {
    state.record_orderly_quit();
    state.flush_persistence_blocking();
    crate::open_windows::unregister(cx, window.window_handle());
    cx.defer(|cx| {
        if crate::open_windows::count(cx) == 0 {
            crate::welcome::show(cx);
        }
    });
}

/// A closed window's sessions leave the paired Macs' view. Not at quit:
/// `StatusFeed::quitting`.
pub(crate) fn leave_feed_when_closed(cx: &mut Context<AppState>) {
    cx.on_release(|this: &mut AppState, _cx| {
        this.status_feed.remove_part(this.feed_part);
    })
    .detach();
}

/// Open a window from `seed` and register it.
fn open(cx: &mut App, seed: Seed) -> WindowHandle<AppState> {
    let Seed {
        settings: loaded_settings,
        state: mut loaded_state,
        state_notice,
        workspace,
        state_repo,
    } = seed;
    let recalled = match (paths::state_file(), paths::workspace_states_dir()) {
        (Some(json), Some(dir)) => {
            crate::dispatch::handover::recall(&mut loaded_state, &json, &dir, cx)
        }
        _ => false,
    };
    let shows = match &workspace {
        Some(open) => Shows::Workspace(open.file.clone()),
        None => Shows::AllProjects,
    };
    let saved = |x: f32, y: f32, w: f32, h: f32| {
        WindowBounds::Windowed(Bounds::new(point(px(x), px(y)), size(px(w), px(h))))
    };
    let window_bounds = if workspace.is_some() {
        // Each workspace keeps its own frame (DEV-1506).
        loaded_state
            .window
            .map(|b| saved(b.x, b.y, b.width, b.height))
    } else {
        match (
            loaded_settings.window_x,
            loaded_settings.window_y,
            loaded_settings.window_width,
            loaded_settings.window_height,
        ) {
            (Some(x), Some(y), Some(w), Some(h)) => Some(saved(x, y, w, h)),
            _ => None,
        }
    };
    let title = crate::open_workspace::window_title(workspace.as_ref());
    let projects_from_workspace = workspace
        .as_ref()
        .map(|o| crate::open_workspace::projects_of(&o.workspace));
    let saved_bounds = loaded_state.window.filter(|_| workspace.is_some());

    let settings_for_window = loaded_settings.clone();
    let loaded_state_for_window = loaded_state.clone();
    let hooks_settings_path_for_window = crate::app_services::get(cx).hooks_settings_path.clone();

    let handle = cx
        .open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    // Content extends under the titlebar; the 38px header/tab
                    // rows below center against the traffic lights.
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(12.0), px(13.0))),
                }),
                // Every column paints an opaque fill over this, so none of it
                // shows (DEV-1522). Kept rather than switched to Opaque to
                // leave the transparent titlebar's behaviour unchanged.
                window_background: WindowBackgroundAppearance::Blurred,
                window_min_size: Some(size(px(800.0), px(600.0))),
                window_bounds,
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx: &mut Context<AppState>| {
                    // Observe window bounds changes and persist them.
                    cx.observe_window_bounds(window, |this: &mut AppState, window, _cx| {
                        if this.workspace.is_some() {
                            // A workspace keeps its frame in its own state
                            // file, origin included (DEV-1506).
                            let b = window.bounds();
                            this.saved_bounds = Some(crate::state::SavedBounds {
                                x: f32::from(b.origin.x),
                                y: f32::from(b.origin.y),
                                width: f32::from(b.size.width),
                                height: f32::from(b.size.height),
                            });
                            this.mark_state_dirty();
                            return;
                        }
                        let viewport = window.viewport_size();
                        let settings = Settings {
                            sidebar_width: this.sidebar.width,
                            window_x: None,
                            window_y: None,
                            window_width: Some(f32::from(viewport.width)),
                            window_height: Some(f32::from(viewport.height)),
                            projects: this
                                .projects
                                .iter()
                                .map(|p| ProjectSave {
                                    id: p.id.clone(),
                                    name: p.name.clone(),
                                    source_path: p.source_path.clone(),
                                    settings: p.settings.clone(),
                                })
                                .collect(),
                            ..this.user_settings.clone()
                        };
                        if let Err(e) = this.repos.settings.save(&settings) {
                            warn!("Failed to save settings.json on window-bounds change: {e}");
                        }
                    })
                    .detach();

                    // Tab-usage counters only count while this window is key
                    // (DEV-1265). Sample at the edge so the interval up to the
                    // change is credited exactly, then record the new state.
                    cx.observe_window_activation(window, |this: &mut AppState, window, cx| {
                        this.window_focused = window.is_window_active();
                        this.sample_usage_on_focus_change();
                        if this.window_focused {
                            crate::open_windows::activated(cx, window.window_handle());
                        }
                    })
                    .detach();

                    // A workspace's projects are its entries; the all-projects
                    // window's are settings.json's.
                    let mut projects: Vec<Project> = match projects_from_workspace {
                        Some(projects) => projects,
                        None => settings_for_window
                            .projects
                            .iter()
                            .map(|p| {
                                let mut proj = Project::new(p.name.clone(), p.source_path.clone());
                                proj.id = p.id.clone();
                                proj.settings = p.settings.clone();
                                proj
                            })
                            .collect(),
                    };

                    // Rehydrate each project's sidebar group order (DEV-853).
                    // Before the sessions below, so a restored session's group
                    // is already a name the project knows.
                    for stored in &loaded_state_for_window.project_group_order {
                        if let Some(project) =
                            projects.iter_mut().find(|p| p.id == stored.project_id)
                        {
                            project.group_order =
                                crate::sidebar::groups::GroupOrder::from_persisted(
                                    stored.groups.clone(),
                                    stored.ungrouped_at,
                                    stored.collapsed.clone(),
                                );
                        }
                    }

                    for stored in &loaded_state_for_window.project_row_order {
                        if let Some(project) =
                            projects.iter_mut().find(|p| p.id == stored.project_id)
                        {
                            project.row_order =
                                crate::sidebar::row_order::RowOrder::from_saved(&stored.rows);
                        }
                    }

                    // Rehydrate archived sessions from state.json so the
                    // archive browser shows human-readable labels.
                    for archived in &loaded_state_for_window.archived_sessions {
                        if let Some(project) =
                            projects.iter_mut().find(|p| p.id == archived.project_id)
                        {
                            project.archives.push(archived.clone());
                        }
                    }

                    // Reconcile: any git archive refs without a state.json
                    // entry (e.g., sessions archived before this change
                    // landed) get a synthetic entry with the session ID as
                    // the label so they still appear in the browser.
                    for project in &mut projects {
                        let known_ids: std::collections::HashSet<String> =
                            project.archives.iter().map(|a| a.id.clone()).collect();
                        if let Ok(git_entries) = git::list_archive_refs(&project.source_path) {
                            for entry in git_entries {
                                if !known_ids.contains(&entry.session_id) {
                                    project.archives.push(ArchivedSession {
                                        id: entry.session_id.clone(),
                                        project_id: project.id.clone(),
                                        label: format!(
                                            "Session {}",
                                            &entry.session_id[..8.min(entry.session_id.len())]
                                        ),
                                        archived_at: entry.timestamp,
                                        // A bare ref records no mode.
                                        orchestration: None,
                                        handover: Default::default(),
                                    });
                                }
                            }
                        }
                    }

                    // Rehydrate sessions from state.json as Suspended entries
                    // (no PTY, ⏸ icon). They show up in the sidebar immediately
                    // and cold-resume on click via `claude --resume <id>`.
                    // Sessions whose owning project no longer exists are
                    // silently dropped — on the next save_state the entries
                    // will be removed from disk too.
                    for persisted in &loaded_state_for_window.sessions {
                        let Some(project) =
                            projects.iter_mut().find(|p| p.id == persisted.project_id)
                        else {
                            warn!(
                                "Dropping persisted session {} — owning project {} is gone",
                                persisted.id, persisted.project_id
                            );
                            continue;
                        };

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
                        .with_claude_session_id(persisted.claude_session_id.clone())
                        .with_conversation_choice_explicit(persisted.conversation_choice_explicit);
                        session.pinned = persisted.pinned;
                        session.comment = persisted.comment.clone();
                        session.purpose = persisted.purpose.clone();
                        session.viewed = catch_up::ViewedMark {
                            at: persisted.last_viewed_at,
                            tree: persisted.viewed_tree.clone(),
                        };
                        // Interned rather than assigned, so a group present on a
                        // session but missing from the stored order — a
                        // hand-edited file, or one written by a build that
                        // crashed between the two writes — still gets a place in
                        // the order instead of sorting last forever (DEV-853).
                        if let Some(group) = persisted.group.as_deref() {
                            match project.intern_group(group) {
                                Ok(name) => session.group = name,
                                // A name longer than the limit can only come
                                // from a hand-edited file. Logged rather than
                                // dropped in silence: the session loads
                                // ungrouped, and the warning says why its group
                                // went missing.
                                Err(e) => warn!(
                                    "session {} has an unusable group ({}) — loading it ungrouped",
                                    persisted.id,
                                    e.message()
                                ),
                            }
                        }
                        session.branch_name = persisted.branch_name.clone();
                        session.branch_locked = persisted.branch_locked;
                        conversations::repair_session_pointer(&mut session);
                        session.origin = persisted.origin.clone();
                        session.handover = persisted.handover.clone();
                        project.sessions.push(session);
                    }

                    // Per-window pollers. What there is one of per process was
                    // started by `app_services::start` (DEV-1506).
                    startup::pollers::spawn_window(cx);
                    leave_feed_when_closed(cx);

                    // The red ✕ closes the window and the workspace in it; the
                    // last one to close brings the welcome window back.
                    let this = cx.weak_entity();
                    window.on_window_should_close(cx, move |window, cx| {
                        this.update(cx, |state, cx| request_close(state, window, cx))
                            .unwrap_or(true)
                    });

                    // Locate the session to auto-resume on launch. We look up
                    // `last_active_session_id` from the loaded state and, if
                    // its clone path is still on disk, pre-select it + queue
                    // a ResumeSession so the first render tick spawns the
                    // resumed PTY. If the clone is gone (user deleted it
                    // externally), fall back to no auto-selection.
                    let (initial_active, initial_pending) = loaded_state_for_window
                        .last_active_session_id
                        .as_deref()
                        .and_then(|target_id| {
                            for (p_idx, project) in projects.iter().enumerate() {
                                for (s_idx, session) in project.sessions.iter().enumerate() {
                                    if session.id == target_id {
                                        let resumable = session
                                            .clone_path
                                            .as_ref()
                                            .map(|p| p.exists())
                                            .unwrap_or(false);
                                        let cursor = SessionCursor {
                                            project_idx: p_idx,
                                            session_idx: s_idx,
                                        };
                                        let pending = if resumable {
                                            Some(
                                                SessionAction::ResumeSession {
                                                    project_idx: p_idx,
                                                    session_idx: s_idx,
                                                }
                                                .into(),
                                            )
                                        } else {
                                            None
                                        };
                                        return Some((Some(cursor), pending));
                                    }
                                }
                            }
                            None
                        })
                        .unwrap_or((None, None));

                    // Reopen what was running at quit (DEV-1449). When this
                    // launch reopens anything, the session you were looking at
                    // goes through the reopen queue, first, instead of the
                    // separate auto-resume above — one start per session, and
                    // the three-at-a-time count includes it. After a crash
                    // during the last reopen nothing starts, not even that one.
                    let last_active = loaded_state_for_window.last_active_session_id.clone();
                    let mut reopen_plan = reopen::plan_launch(
                        loaded_state_for_window.reopen.as_ref(),
                        &loaded_state_for_window.sessions,
                    );
                    // Only a selected session that can resume here goes first,
                    // in the foreground — the same condition the auto-resume
                    // above uses. One whose workspace is gone reopens (or
                    // not) in the background like the rest.
                    let first = last_active.as_deref().filter(|_| initial_pending.is_some());
                    let initial_pending = match &mut reopen_plan {
                        reopen::LaunchPlan::Nothing => initial_pending,
                        reopen::LaunchPlan::Reopen(batch) => {
                            // Today's auto-resume of the selected session still
                            // happens when it was not running at quit.
                            if let (Some(_), Some(id)) = (&initial_pending, &last_active) {
                                if !batch.ids.contains(id) {
                                    batch.ids.insert(0, id.clone());
                                }
                            }
                            None
                        }
                        reopen::LaunchPlan::Guarded(_) => None,
                    };
                    let reopen_state = reopen::ui::ReopenState::from_launch(
                        loaded_state_for_window.reopen.as_ref(),
                        reopen_plan,
                        first,
                    );

                    let sidebar_filter_input =
                        cx.new(|cx| text_input::TextInput::new(cx, "", "Search sessions…"));
                    // Empty inherits Allele's value, else detects (DEV-1510).
                    let project_branch_input =
                        cx.new(|cx| text_input::TextInput::new(cx, "", "inherit"));
                    cx.subscribe(
                        &project_branch_input,
                        |this: &mut AppState, input, event: &text_input::TextInputEvent, cx| {
                            if matches!(event, text_input::TextInputEvent::Changed) {
                                if let Some(p_idx) = this.editing_project_settings {
                                    if let Some(project) = this.projects.get_mut(p_idx) {
                                        let t = input.read(cx).text().trim().to_string();
                                        project.settings.default_branch =
                                            if t.is_empty() { None } else { Some(t) };
                                        this.mark_settings_dirty();
                                        this.refresh_project_repo_resolved(p_idx, cx);
                                    }
                                }
                            }
                        },
                    )
                    .detach();
                    let project_remote_input =
                        cx.new(|cx| text_input::TextInput::new(cx, "", "inherit"));
                    cx.subscribe(
                        &project_remote_input,
                        |this: &mut AppState, input, event: &text_input::TextInputEvent, cx| {
                            if matches!(event, text_input::TextInputEvent::Changed) {
                                if let Some(p_idx) = this.editing_project_settings {
                                    if let Some(project) = this.projects.get_mut(p_idx) {
                                        let t = input.read(cx).text().trim().to_string();
                                        project.settings.remote =
                                            if t.is_empty() { None } else { Some(t) };
                                        this.mark_settings_dirty();
                                        this.refresh_project_repo_resolved(p_idx, cx);
                                    }
                                }
                            }
                        },
                    )
                    .detach();
                    cx.subscribe(
                        &sidebar_filter_input,
                        |this: &mut AppState, input, event: &text_input::TextInputEvent, cx| {
                            if matches!(event, text_input::TextInputEvent::Changed) {
                                this.sidebar_filter = input.read(cx).text().to_lowercase();
                                cx.notify();
                            }
                        },
                    )
                    .detach();
                    let reader_find_input =
                        cx.new(|cx| text_input::TextInput::new(cx, "", "Find in file…"));
                    cx.subscribe(
                        &reader_find_input,
                        |this: &mut AppState, input, event: &text_input::TextInputEvent, cx| {
                            match event {
                                text_input::TextInputEvent::Changed => {
                                    this.reader.find_query = input.read(cx).text().to_string();
                                    this.recompute_find_matches();
                                    // Jump to the first hit as you type.
                                    this.focus_current_find_match();
                                    cx.notify();
                                }
                                // Enter in the find field advances to the next match.
                                text_input::TextInputEvent::Submitted => {
                                    this.find_step(1);
                                    cx.notify();
                                }
                            }
                        },
                    )
                    .detach();
                    let file_palette_input =
                        cx.new(|cx| text_input::TextInput::new(cx, "", "Go to file…"));
                    cx.subscribe(
                        &file_palette_input,
                        |this: &mut AppState, input, event: &text_input::TextInputEvent, cx| {
                            if matches!(event, text_input::TextInputEvent::Changed) {
                                let q = input.read(cx).text().to_string();
                                if let Some(palette) = this.file_palette.as_mut() {
                                    palette.recompute(&q);
                                }
                                cx.notify();
                            }
                        },
                    )
                    .detach();
                    let search_input =
                        cx.new(|cx| text_input::TextInput::new(cx, "", "Search project…"));
                    cx.subscribe(
                        &search_input,
                        |this: &mut AppState, input, event: &text_input::TextInputEvent, cx| {
                            if matches!(event, text_input::TextInputEvent::Changed) {
                                let q = input.read(cx).text().to_string();
                                this.run_search(&q, cx);
                            }
                        },
                    )
                    .detach();
                    let command_palette_input =
                        cx.new(|cx| text_input::TextInput::new(cx, "", "Type a command…"));
                    cx.subscribe(
                        &command_palette_input,
                        |this: &mut AppState, input, event: &text_input::TextInputEvent, cx| {
                            if matches!(event, text_input::TextInputEvent::Changed) {
                                let q = input.read(cx).text().to_string();
                                this.set_command_query(&q, cx);
                            }
                        },
                    )
                    .detach();

                    // Archive retention (DEV-1472): sweep expired archives —
                    // ref, Archives row and trash entry — at launch, then
                    // hourly. Runs against this AppState once it exists.
                    archive_retention::spawn(cx);
                    // Build folders whose workspace is gone (DEV-1903).
                    crate::clone::leftovers::spawn(cx);

                    // This window's share of the process's status feed, seeded
                    // now so a client that subscribes before anything marks state
                    // dirty still sees every session.
                    let services = crate::app_services::get(cx);
                    let feed_part = services.next_feed_part();
                    let status_feed = services.status_feed.clone();
                    let remote = services.remote.clone();
                    let update = services.update.clone();
                    let usage = services.usage.clone();
                    let decisions = services.decisions.clone();
                    status_feed.publish_part(
                        feed_part,
                        status_feed::host::entries_from_projects(&projects),
                    );

                    AppState {
                        projects,
                        active: initial_active,
                        overview_project_id: None,
                        pending_action: initial_pending,
                        sidebar: SidebarState {
                            visible: settings_for_window.sidebar_visible,
                            width: settings_for_window.sidebar_width.max(SIDEBAR_MIN_WIDTH),
                            resizing: false,
                        },
                        right_panel: RightPanelState {
                            visible: settings_for_window.right_sidebar_visible,
                            width: settings_for_window
                                .right_sidebar_width
                                .max(RIGHT_SIDEBAR_MIN_WIDTH),
                            resizing: false,
                        },
                        changes: ChangesPanelState::default(),
                        catch_up: Default::default(),
                        session_panel: Default::default(),
                        reopen: reopen_state,
                        drawer: DrawerState {
                            height: settings_for_window.drawer_height.max(DRAWER_MIN_HEIGHT),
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
                        hooks_settings_path: hooks_settings_path_for_window,
                        editing_project_settings: None,
                        project_repo_resolved: None,
                        user_settings: settings_for_window.clone(),
                        settings_window: None,
                        pull_warning: None,
                        // An unknown keymap command is reported here, at load (DEV-1264),
                        // and so is a settings.json that did not parse (DEV-428) —
                        // that one first, since it can look like lost projects. Before
                        // both, a damaged state file: its sessions are missing (DEV-1635).
                        sync_notice: match (
                            state_notice,
                            settings::load_report().or_else(keymap::load_report),
                        ) {
                            (Some(state), Some(other)) => Some(format!("{state} {other}")),
                            (state, other) => state.or(other),
                        },
                        pairing_alert: Default::default(),
                        update,
                        main_tab: MainTab::Claude,
                        usage,
                        window_focused: window.is_window_active(),
                        browser_status: String::new(),
                        scratch_pad: None,
                        scratch_pad_history: loaded_state.scratch_pad_history.clone(),
                        new_session_modal: None,
                        remote_ui: Default::default(),
                        session_context_menu: None,
                        project_context_menu: None,
                        group_headers: Default::default(),
                        edit_session_modal: None,
                        naming_modal: None,
                        conversation_picker: None,
                        pending_conversation_choice: None,
                        conversation_choice_confirmed: None,
                        remote_browser: None,
                        sidebar_filter_input,
                        reader_find_input,
                        file_palette: None,
                        file_palette_input,
                        file_index: Default::default(),
                        search: None,
                        search_input,
                        command_palette: None,
                        command_palette_input,
                        project_branch_input,
                        project_remote_input,
                        sidebar_filter: String::new(),
                        pending_startup: None,
                        base_infra_status: None,
                        state_dirty: recalled,
                        settings_dirty: false,
                        state_gate: Default::default(),
                        settings_gate: Default::default(),
                        persist_flush_scheduled: false,
                        repos: repositories::Repositories {
                            state: state_repo,
                            ..repositories::Repositories::production()
                        },
                        platform: crate::platform::global().clone_arcs(),
                        remote,
                        remote_tabs: Default::default(),
                        capture_ui_requested: false,
                        decisions,
                        status_feed,
                        feed_part,
                        // Captured on the first render (see `Render`).
                        main_window: None,
                        pending_dispatch_origins: Default::default(), // DEV-415
                        pending_handovers: Default::default(),        // DEV-2171
                        failed_creates: Default::default(),           // DEV-1194
                        pending_session_groups: Default::default(),   // DEV-853
                        workspace,
                        saved_bounds,
                        workspace_ui: Default::default(),
                    }
                })
            },
        )
        .expect("open main window");
    if let Ok(state) = handle.update(cx, |_, _, cx| cx.entity()) {
        crate::open_windows::register(cx, handle, &state, Some(shows));
    }
    handle
}
