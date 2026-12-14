//! Opening a window and building its `AppState` (DEV-1506).
//!
//! Moved out of `fn main()` so a window can be opened more than once per run:
//! each workspace window is its own `AppState`. What there must be one of per
//! process is started once by `main` (see `crate::open_windows`).

use std::collections::HashSet;

use gpui::*;
use tracing::warn;

use crate::actions::{SessionAction, SessionCursor};
use crate::app_state::{
    AppState, ChangesPanelState, ConfirmationState, DrawerState, MainTab, ReaderState, RichState,
    RightPanelState, SidebarState, DRAWER_MIN_HEIGHT, RIGHT_SIDEBAR_MIN_WIDTH, SIDEBAR_MIN_WIDTH,
};
use crate::project::Project;
use crate::session::Session;
use crate::settings::{ProjectSave, Settings};
use crate::state::{ArchivedSession, PersistedState};
use crate::{
    archive_retention, catch_up, conversations, git, keymap, paths, reopen, repositories, settings,
    startup, status_feed, text_input,
};

/// What a window is built from.
pub(crate) struct Seed {
    pub(crate) settings: Settings,
    pub(crate) state: PersistedState,
}

/// Open the window that shows every registered project, as Allele did before
/// workspaces.
pub(crate) fn open_legacy(cx: &mut App, seed: Seed) {
    let Seed {
        settings: loaded_settings,
        state: loaded_state,
    } = seed;
    let window_bounds = match (
        loaded_settings.window_x,
        loaded_settings.window_y,
        loaded_settings.window_width,
        loaded_settings.window_height,
    ) {
        (Some(x), Some(y), Some(w), Some(h)) => Some(WindowBounds::Windowed(Bounds::new(
            point(px(x), px(y)),
            size(px(w), px(h)),
        ))),
        _ => None,
    };

    let settings_for_window = loaded_settings.clone();
    let loaded_state_for_window = loaded_state.clone();
    let hooks_settings_path_for_window = crate::app_services::get(cx).hooks_settings_path.clone();

    let handle = cx
        .open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    // The window title is the only marker visible when the
                    // app is not focused, so it carries the sandbox flag too.
                    title: Some(if paths::is_redirected() {
                        "Allele — SANDBOX".into()
                    } else {
                        "Allele".into()
                    }),
                    // Content extends under the titlebar; the 38px header/tab
                    // rows below center against the traffic lights.
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(12.0), px(13.0))),
                }),
                // Vibrancy: the sidebar paints a translucent surface over this.
                window_background: WindowBackgroundAppearance::Blurred,
                window_min_size: Some(size(px(800.0), px(600.0))),
                window_bounds,
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx: &mut Context<AppState>| {
                    // Observe window bounds changes and persist them.
                    cx.observe_window_bounds(window, |this: &mut AppState, window, _cx| {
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

                    // Rehydrate projects from settings.
                    let mut projects: Vec<Project> = settings_for_window
                        .projects
                        .iter()
                        .map(|p| {
                            let mut proj = Project::new(p.name.clone(), p.source_path.clone());
                            proj.id = p.id.clone();
                            proj.settings = p.settings.clone();
                            proj
                        })
                        .collect();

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
                        project.sessions.push(session);
                    }

                    // Per-window pollers. What there is one of per process was
                    // started by `app_services::start` (DEV-1506).
                    startup::pollers::spawn_window(cx);
                    // A closed window's sessions leave the paired Macs' view.
                    cx.on_release(|this: &mut AppState, _cx| {
                        this.status_feed.remove_part(this.feed_part);
                    })
                    .detach();

                    // macOS convention: the red ✕ hides the window rather
                    // than quitting the app. Clicking the dock icon will
                    // reactivate it (see on_reopen below).
                    window.on_window_should_close(cx, move |_window, cx| {
                        cx.hide();
                        false // never actually close the window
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
                            transcript_tailer: None,
                            cursor: None,
                        },
                        hooks_settings_path: hooks_settings_path_for_window,
                        editing_project_settings: None,
                        project_repo_resolved: None,
                        user_settings: settings_for_window.clone(),
                        settings_window: None,
                        pull_warning: None,
                        // An unknown keymap command is reported here, at load (DEV-1264),
                        // and so is a settings.json that did not parse (DEV-428) —
                        // that one first, since it can look like lost projects.
                        sync_notice: settings::load_report().or_else(keymap::load_report),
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
                        state_dirty: false,
                        settings_dirty: false,
                        state_gate: Default::default(),
                        settings_gate: Default::default(),
                        persist_flush_scheduled: false,
                        repos: repositories::Repositories::production(),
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
                        pending_session_groups: Default::default(),   // DEV-853
                    }
                })
            },
        )
        .expect("open main window");
    if let Ok(state) = handle.update(cx, |_, _, cx| cx.entity()) {
        crate::open_windows::register(cx, handle, &state);
    }
}
