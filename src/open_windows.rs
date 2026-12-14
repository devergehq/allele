//! Every open workspace window, and which one was in front last (DEV-1506).
//!
//! Each workspace window is its own [`AppState`]: its own projects, sessions,
//! sidebar and panels. What there must be one of per process (the control
//! socket, the hook-event watcher, the remote endpoint, the updater, the
//! app-scope actions) lives outside any window and finds the window it needs
//! here:
//!
//! - an action from a menu or a key goes to [`active`]: the window in front,
//!   or the last workspace window that was when another kind of window (the
//!   welcome window, Settings) is in front now;
//! - a request or event about one session goes to [`owner`], the window whose
//!   `AppState` holds that session;
//! - something to be done once per process, such as a notification, goes to
//!   [`lead`], the most recently active workspace window.
//!
//! The registry holds weak handles only. A window that closes drops its
//! `AppState` (and with it its sessions' terminals, ARCHITECTURE.md §4.5), and
//! its slot is forgotten on the next look.

use std::path::{Path, PathBuf};

use gpui::{AnyWindowHandle, App, AppContext as _, Entity, Global, WeakEntity, WindowHandle};

use crate::app_state::AppState;

/// One open workspace window.
struct Slot {
    handle: WindowHandle<AppState>,
    state: WeakEntity<AppState>,
    /// The workspace's file, or `None` for a window that shows no workspace
    /// file (the legacy all-projects window, and test fixtures).
    workspace: Option<PathBuf>,
    /// Activation order: larger is more recent.
    activated: u64,
}

/// The registry, a GPUI global.
#[derive(Default)]
pub(crate) struct OpenWindows {
    slots: Vec<Slot>,
    clock: u64,
}

impl Global for OpenWindows {}

impl OpenWindows {
    fn get(cx: &mut App) -> &mut Self {
        cx.default_global::<Self>()
    }

    /// Live slots, most recently active first. A slot whose `AppState` is
    /// gone is dropped here.
    fn by_recency(&mut self) -> Vec<&Slot> {
        self.slots.retain(|s| s.state.upgrade().is_some());
        let mut out: Vec<&Slot> = self.slots.iter().collect();
        out.sort_by(|a, b| b.activated.cmp(&a.activated));
        out
    }
}

/// Record a newly opened workspace window. It counts as the most recently
/// active one, since a window opens in front.
pub(crate) fn register(
    cx: &mut App,
    handle: WindowHandle<AppState>,
    state: &Entity<AppState>,
    workspace: Option<PathBuf>,
) {
    let reg = OpenWindows::get(cx);
    reg.clock += 1;
    let activated = reg.clock;
    reg.slots.retain(|s| s.handle != handle);
    reg.slots.push(Slot {
        handle,
        state: state.downgrade(),
        workspace,
        activated,
    });
}

/// Forget a window. Called as it closes; a slot whose `AppState` is gone is
/// also dropped lazily, so a missed call costs nothing.
pub(crate) fn unregister(cx: &mut App, handle: AnyWindowHandle) {
    OpenWindows::get(cx)
        .slots
        .retain(|s| AnyWindowHandle::from(s.handle) != handle);
}

/// Note that `handle` came to the front.
pub(crate) fn activated(cx: &mut App, handle: AnyWindowHandle) {
    let reg = OpenWindows::get(cx);
    reg.clock += 1;
    let clock = reg.clock;
    if let Some(slot) = reg
        .slots
        .iter_mut()
        .find(|s| AnyWindowHandle::from(s.handle) == handle)
    {
        slot.activated = clock;
    }
}

/// Every open workspace window's state, most recently active first.
pub(crate) fn states(cx: &mut App) -> Vec<WeakEntity<AppState>> {
    OpenWindows::get(cx)
        .by_recency()
        .into_iter()
        .map(|s| s.state.clone())
        .collect()
}

/// Every open workspace window, most recently active first.
pub(crate) fn handles(cx: &mut App) -> Vec<WindowHandle<AppState>> {
    OpenWindows::get(cx)
        .by_recency()
        .into_iter()
        .map(|s| s.handle)
        .collect()
}

/// How many workspace windows are open.
pub(crate) fn count(cx: &mut App) -> usize {
    states(cx).len()
}

/// The most recently active workspace window: where once-per-process effects
/// (a notification, the updater's tick) run. `None` when none is open.
pub(crate) fn lead(cx: &mut App) -> Option<WeakEntity<AppState>> {
    states(cx).into_iter().next()
}

/// The workspace window an action from a menu or a key is meant for: the one
/// in front, or the last one that was.
pub(crate) fn active(cx: &mut App) -> Option<WeakEntity<AppState>> {
    if let Some(front) = cx.active_window() {
        if let Some(slot) = OpenWindows::get(cx)
            .by_recency()
            .into_iter()
            .find(|s| AnyWindowHandle::from(s.handle) == front)
        {
            return Some(slot.state.clone());
        }
    }
    lead(cx)
}

/// The first open window, most recently active first, whose state answers
/// `true`.
pub(crate) fn find(
    cx: &mut App,
    mut test: impl FnMut(&AppState) -> bool,
) -> Option<WeakEntity<AppState>> {
    states(cx).into_iter().find(|weak| {
        weak.upgrade()
            .is_some_and(|strong| test(strong.read(cx)))
    })
}

/// The window holding the session with this allele id or Claude session id.
pub(crate) fn owner(cx: &mut App, session_id: &str) -> Option<WeakEntity<AppState>> {
    find(cx, |state| state.holds_session(session_id))
}

/// The open window showing the workspace whose file is `workspace`.
pub(crate) fn showing(cx: &mut App, workspace: &Path) -> Option<WindowHandle<AppState>> {
    OpenWindows::get(cx)
        .by_recency()
        .into_iter()
        .find(|s| s.workspace.as_deref() == Some(workspace))
        .map(|s| s.handle)
}

/// The workspace files of every open window, most recently active first.
pub(crate) fn open_workspaces(cx: &mut App) -> Vec<PathBuf> {
    OpenWindows::get(cx)
        .by_recency()
        .into_iter()
        .filter_map(|s| s.workspace.clone())
        .collect()
}
