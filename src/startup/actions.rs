//! App-scope action handlers, registered once at launch (DEV-624).
//!
//! Extracted verbatim from `fn main()`. Registering at `App` scope rather than
//! on the element tree is deliberate and load-bearing: it keeps the menu items
//! enabled regardless of what currently holds focus.
//!
//! Every handler here is a thin adapter — it queues a `PendingAction` or flips
//! a flag on `AppState` and notifies. The work itself lives in
//! `pending_actions.rs`, which is why this file is wiring rather than logic.

use gpui::{App, Context, WeakEntity, WindowHandle};
use tracing::warn;

use crate::actions::{DrawerAction, OverlayAction, SessionAction, SessionCursor, SidebarAction};
use crate::app_state::{AppState, MainTab};
use crate::commands::{
    DiscardSessionAction, GoToBrowserTab, GoToClaudeTab, GoToReaderTab, GoToTranscriptTab,
    NewSessionAction, ToggleChangesPanel,
};
use crate::pairing_alert::OpenPairingApproval;
use crate::session;
use crate::{
    dispatch, settings_window, CaptureUi, CycleAttentionSession, OpenCommandPaletteAction,
    OpenFilePaletteAction, OpenScratchPadAction, OpenSearchAction, OpenSettings, Quit,
    ToggleActiveOnlyAction, ToggleDrawerAction, ToggleSidebarAction, ToggleTranscriptTabAction,
};

/// Register every app-scope action handler. Called once, from
/// `app_services::start`.
///
/// Each acts on the workspace window in front, or the last one that was
/// (`open_windows::active`): there is one handler per process however many
/// windows are open (DEV-1506).
pub(crate) fn register_all(cx: &mut App) {
    // Quit and update, Update now, Later, and the pill (DEV-1494).
    crate::update::register_actions(cx);

    // Quit interception — confirm before quitting when any
    // session's agent is up (working, idle, ★ or ⚠).
    //
    // Deferred: a key or menu action runs inside the front window's update,
    // where that window cannot be updated again, so `quit` would skip it —
    // neither asking about its sessions nor writing them (DEV-1507).
    App::on_action::<Quit>(cx, move |_, cx| cx.defer(quit));
    App::on_action::<ToggleSidebarAction>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            handle
                .update(cx, |this: &mut AppState, cx| {
                    this.pending_action = Some(SidebarAction::ToggleSidebar.into());
                    cx.notify();
                })
                .ok();
        }
    });
    App::on_action::<ToggleActiveOnlyAction>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            handle
                .update(cx, |this: &mut AppState, cx| {
                    this.pending_action = Some(SidebarAction::ToggleActiveOnly.into());
                    cx.notify();
                })
                .ok();
        }
    });
    App::on_action::<ToggleDrawerAction>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            handle
                .update(cx, |this: &mut AppState, cx| {
                    this.pending_action = Some(DrawerAction::ToggleDrawer.into());
                    cx.notify();
                })
                .ok();
        }
    });
    App::on_action::<OpenScratchPadAction>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            handle
                .update(cx, |this: &mut AppState, cx| {
                    this.pending_action = Some(OverlayAction::OpenScratchPad.into());
                    cx.notify();
                })
                .ok();
        }
    });
    App::on_action::<OpenFilePaletteAction>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            handle
                .update(cx, |this: &mut AppState, cx| {
                    this.pending_action = Some(OverlayAction::OpenFilePalette.into());
                    cx.notify();
                })
                .ok();
        }
    });
    App::on_action::<OpenSearchAction>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            handle
                .update(cx, |this: &mut AppState, cx| {
                    this.pending_action = Some(OverlayAction::OpenSearch.into());
                    cx.notify();
                })
                .ok();
        }
    });
    App::on_action::<OpenCommandPaletteAction>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            handle
                .update(cx, |this: &mut AppState, cx| {
                    this.pending_action = Some(OverlayAction::OpenCommandPalette.into());
                    cx.notify();
                })
                .ok();
        }
    });
    App::on_action::<ToggleTranscriptTabAction>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            handle
                .update(cx, |this: &mut AppState, cx| {
                    this.main_tab = match this.main_tab {
                        MainTab::Transcript => MainTab::Claude,
                        _ => MainTab::Transcript,
                    };
                    cx.notify();
                })
                .ok();
        }
    });
    // Commands that were command-palette cases until DEV-1264.
    on_state::<GoToClaudeTab>(cx, |this, _| this.main_tab = MainTab::Claude);
    on_state::<GoToReaderTab>(cx, |this, _| this.main_tab = MainTab::Reader);
    on_state::<GoToTranscriptTab>(cx, |this, _| this.main_tab = MainTab::Transcript);
    on_state::<GoToBrowserTab>(cx, |this, _| {
        if this.browser_tab_available() {
            this.main_tab = MainTab::Browser;
        }
    });
    on_state::<crate::commands::ToggleDecisionHistory>(cx, |this, _| {
        let mut d = this.decisions.borrow_mut();
        d.show_history = !d.show_history;
        d.collapsed = false;
    });
    on_state::<ToggleChangesPanel>(cx, |this, _| {
        this.pending_action = Some(SidebarAction::ToggleRightSidebar.into());
    });
    on_state::<NewSessionAction>(cx, |this, _| {
        if let Some(cursor) = this.active {
            this.pending_action =
                Some(SessionAction::OpenNewSessionModal(cursor.project_idx).into());
        }
    });
    on_state::<DiscardSessionAction>(cx, |this, _| {
        // Arms the sidebar's confirm prompt; nothing is removed until the
        // user confirms there.
        if let Some(cursor) = this.active {
            this.sidebar.visible = true;
            this.pending_action = Some(
                SessionAction::RequestDiscardSession {
                    project_idx: cursor.project_idx,
                    session_idx: cursor.session_idx,
                }
                .into(),
            );
        }
    });
    App::on_action::<CycleAttentionSession>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            handle
                .update(cx, |this: &mut AppState, cx| {
                    // Collect all AwaitingInput sessions.
                    let mut attention: Vec<SessionCursor> = Vec::new();
                    for (p_idx, project) in this.projects.iter().enumerate() {
                        for (s_idx, session) in project.sessions.iter().enumerate() {
                            if session.status == session::SessionStatus::AwaitingInput {
                                attention.push(SessionCursor {
                                    project_idx: p_idx,
                                    session_idx: s_idx,
                                });
                            }
                        }
                    }
                    if attention.is_empty() {
                        return;
                    }
                    // Find the next one after the current active session.
                    let current_pos = this
                        .active
                        .and_then(|c| attention.iter().position(|a| *a == c))
                        .map(|i| i + 1)
                        .unwrap_or(0);
                    let next = attention[current_pos % attention.len()];
                    this.pending_action = Some(
                        SessionAction::SelectSession {
                            project_idx: next.project_idx,
                            session_idx: next.session_idx,
                        }
                        .into(),
                    );
                    cx.notify();
                })
                .ok();
        }
    });
    App::on_action::<OpenSettings>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            open_settings_at_workspace(&handle, cx);
        }
    });
    // The pairing banner's *Review* button (DEV-1188): Settings, at the
    // Machines section's approval card.
    App::on_action::<OpenPairingApproval>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            let Some(win) = open_or_focus_settings(&handle, cx) else {
                return;
            };
            win.update(cx, |settings, _window, cx| settings.show_pairing(cx))
                .ok();
        }
    });
    App::on_action::<crate::away::AwayAction>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            handle
                .update(cx, |this: &mut AppState, cx| {
                    this.pending_action = Some(SessionAction::RequestRemoteControlAll.into());
                    cx.notify();
                })
                .ok();
        }
    });
    App::on_action::<CaptureUi>(cx, {
        move |_, cx| {
            let Some(handle) = crate::open_windows::active(cx) else {
                return;
            };
            handle
                .update(cx, |state: &mut AppState, cx| {
                    state.capture_ui_requested = true;
                    cx.notify();
                })
                .ok();
        }
    });
}

/// Register an App-scope handler for `A` that runs `apply` on `AppState` and
/// re-renders.
fn on_state<A: gpui::Action>(cx: &mut App, apply: fn(&mut AppState, &mut Context<AppState>)) {
    App::on_action::<A>(cx, move |_, cx| {
        let Some(handle) = crate::open_windows::active(cx) else {
            return;
        };
        handle
            .update(cx, |this: &mut AppState, cx| {
                apply(this, cx);
                cx.notify();
            })
            .ok();
    });
}

/// Workspace settings (⌘,): Settings, focused or opened, at this window's
/// workspace scope (DEV-1512). A window with no workspace shows Allele's.
pub(crate) fn open_settings_at_workspace(handle: &WeakEntity<AppState>, cx: &mut App) {
    if let Some(win) = open_or_focus_settings(handle, cx) {
        win.update(cx, |state, _window, cx| state.show_own_workspace(cx))
            .ok();
    }
}

/// Focus the Settings window, opening it if needed, and return its handle.
///
/// Must run from an action handler, not via `PendingAction`: the
/// pending-action dispatch runs inside render(), and cx.open_window() during
/// a render tears GPUI's element arena apart with "attempted to dereference an
/// ArenaRef after its Arena was cleared".
fn open_or_focus_settings(
    handle: &WeakEntity<AppState>,
    cx: &mut App,
) -> Option<WindowHandle<settings_window::SettingsWindowState>> {
    let strong = handle.upgrade()?;
    // The window reads its per-section state from `user_settings` itself;
    // here we only need the handle to an already-open window.
    let existing = strong.update(cx, |state: &mut AppState, _cx| state.settings_window);

    if let Some(win) = existing {
        if win
            .update(cx, |_state, window, _cx| {
                window.activate_window();
            })
            .is_ok()
        {
            return Some(win);
        }
    }

    match settings_window::open_settings_window(cx, handle.clone()) {
        Ok(new_handle) => {
            strong.update(cx, |state: &mut AppState, _cx| {
                state.settings_window = Some(new_handle);
            });
            Some(new_handle)
        }
        Err(e) => {
            warn!("Failed to open settings window: {e}");
            None
        }
    }
}

/// ⌘Q and Quit Allele. When a session is up in any open window, that window
/// comes forward with the quit confirmation; otherwise every window records
/// an orderly quit, writes what it has, and Allele exits (DEV-1506).
pub(crate) fn quit(cx: &mut App) {
    let windows = crate::open_windows::handles(cx);
    for window in &windows {
        let busy = window
            .update(cx, |state, window, cx| {
                if state.quit_banner_ids().is_empty() {
                    return false;
                }
                state.confirming.quit = true;
                window.activate_window();
                cx.notify();
                true
            })
            .unwrap_or(false);
        if busy {
            return;
        }
    }
    let mut open = Vec::new();
    for window in windows {
        // Writes are debounced, so up to half a second of state may not be on
        // disk and the process is about to go away (DEV-609).
        //
        // Nothing is running, so nothing reopens, but the record still says
        // this was an orderly quit rather than a crash (DEV-1449).
        let _ = window.update(cx, |state, _window, _cx| {
            state.record_orderly_quit();
            state.flush_persistence_blocking();
            // No dialog asked, so every workspace reopens, whatever its
            // remembered session tick says.
            open.push((state.reopen_entry().0, true));
        });
    }
    // The workspaces themselves reopen, each in its window (DEV-1507).
    crate::workspace_ui::closing::remember(crate::workspace_ui::closing::to_reopen(open));
    exit(cx);
}

/// Workspace settings… (⌘, in the header menu, W4): Settings, for the
/// workspace window in front.
///
/// DEV-1512 adds the scope switch to the Settings window. When it lands,
/// this is where the window is turned to the workspace's scope (the
/// workspace in front is `open_windows::active`'s `AppState.workspace`).
/// Until then it opens Settings as ⌘, does.
pub(crate) fn open_workspace_settings(cx: &mut App) {
    let Some(handle) = crate::open_windows::active(cx) else {
        return;
    };
    open_or_focus_settings(&handle, cx);
}

/// Exit the process once every window has written what it has.
pub(crate) fn exit(cx: &mut App) {
    // Counted while no workspace window was open too.
    crate::app_services::get(cx).usage.borrow_mut().flush();
    // Remove the control socket so the next run binds without having to
    // reclaim a stale file. Best-effort: a crash skips this, which the
    // reclaim path in `server` handles.
    dispatch::server::cleanup();
    cx.quit();
}
