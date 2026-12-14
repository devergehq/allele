//! A workspace window's own menu, its dialogs, and closing it (DEV-1507).
//!
//! ```text
//!  ● PropertyNow ⌄   ← the header menu (W2), hung off the workspace name
//!  ├ New window            ⌘N   welcome window
//!  ├ Open workspace…       ⌘O   picker of every workspace (W6)   ─ picker.rs
//!  ├ Open Recent ▸              the last five                    ─ menu.rs
//!  ├ New workspace…       ⇧⌘N   name + colour, then projects (W7)─ setup.rs
//!  ├ Add project…               folder, or another workspace's (W3) ─ add_project.rs
//!  ├ Workspace settings…   ⌘,   Settings at this workspace's scope
//!  └ Close workspace      ⇧⌘W   confirm when sessions run (W8)   ─ closing.rs
//! ```
//!
//! **Where a dialog is shown.** The picker and the setup can be asked for
//! from the welcome window, a workspace window, or with neither in front
//! (Settings is). Each is a view of its own, shown over whichever of the two
//! is in front ([`present`]); with neither, over the last workspace window
//! used, else over the welcome window. A dialog says it is done by emitting
//! [`Dismiss`].
//!
//! **Why every handler defers.** A key or menu action is dispatched while its
//! window is being updated, and GPUI cannot update a window inside its own
//! update. Every entry point here first steps out with `cx.defer`.

pub(crate) mod add_project;
pub(crate) mod chrome;
pub(crate) mod closing;
pub(crate) mod menu;
pub(crate) mod picker;
pub(crate) mod setup;

use gpui::*;

use crate::app_state::AppState;
use crate::welcome::{NewWorkspace, OpenWorkspace};

actions!(allele, [AddProject, CloseWorkspace]);

/// A workspace window's menu and dialog state.
#[derive(Default)]
pub(crate) struct WorkspaceUi {
    /// The header menu is open.
    pub(crate) menu_open: bool,
    /// Its Open Recent submenu is showing.
    pub(crate) recent_open: bool,
    /// Open Recent's rows, read when the menu opened.
    pub(crate) recent: Vec<crate::welcome::Row>,
    /// The dialog over this window: the picker, the setup or Add project.
    pub(crate) dialog: Option<AnyView>,
    /// The close confirmation (W8 1) is up.
    pub(crate) confirming_close: bool,
}

/// What a dialog emits when it is done, opened something or was cancelled.
pub(crate) struct Dismiss;

/// Where a dialog goes.
enum Host {
    Window(WindowHandle<AppState>),
    Welcome,
}

/// The window a dialog asked for now belongs over: the welcome window or a
/// workspace window if either is in front, else the last workspace window
/// used, else the welcome window.
fn host(cx: &mut App) -> Host {
    if crate::welcome::is_front(cx) {
        return Host::Welcome;
    }
    let windows = crate::open_windows::handles(cx);
    if let Some(front) = cx.active_window() {
        if let Some(h) = windows.iter().find(|h| AnyWindowHandle::from(**h) == front) {
            return Host::Window(*h);
        }
    }
    windows.first().map_or(Host::Welcome, |h| Host::Window(*h))
}

/// Show the dialog `build` makes over the window [`host`] picks, focused,
/// replacing any dialog already there. Call from outside any window's update
/// (see the module note).
pub(crate) fn present<V>(cx: &mut App, build: impl FnOnce(&mut Window, &mut App) -> Entity<V>)
where
    V: Render + EventEmitter<Dismiss> + Focusable,
{
    match host(cx) {
        Host::Window(handle) => {
            let _ = handle.update(cx, |state, window, cx| {
                let view = build(window, cx);
                show_in(state, view, window, cx);
            });
        }
        Host::Welcome => crate::welcome::present(cx, build),
    }
}

/// Put `view` over this workspace window and focus it.
pub(crate) fn show_in<V>(
    state: &mut AppState,
    view: Entity<V>,
    window: &mut Window,
    cx: &mut Context<AppState>,
) where
    V: Render + EventEmitter<Dismiss> + Focusable,
{
    cx.subscribe(&view, |this: &mut AppState, _, _: &Dismiss, cx| {
        this.workspace_ui.dialog = None;
        cx.notify();
    })
    .detach();
    view.focus_handle(cx).focus(window, cx);
    state.workspace_ui.menu_open = false;
    state.workspace_ui.dialog = Some(view.into());
    cx.notify();
}

/// Open workspace… (⌘O): the picker of every workspace (W6).
pub(crate) fn open_picker(cx: &mut App) {
    present(cx, |window, cx| {
        cx.new(|cx| picker::Picker::new(window, cx))
    });
}

/// New workspace… (⇧⌘N): the two-step setup (W7).
pub(crate) fn open_setup(cx: &mut App) {
    present(cx, |window, cx| cx.new(|cx| setup::Setup::new(window, cx)));
}

/// Add project… (W3), over the workspace window in front. The all-projects
/// window has no workspace to add to, so it gets the folder dialog it always
/// had.
pub(crate) fn open_add_project(cx: &mut App) {
    let Host::Window(handle) = host(cx) else {
        return;
    };
    let _ = handle.update(cx, |state, window, cx| {
        if state.workspace.is_none() {
            state.open_folder_picker(cx);
            return;
        }
        let weak = cx.weak_entity();
        let view = cx.new(|cx| add_project::AddProjectDialog::new(state, weak, window, cx));
        show_in(state, view, window, cx);
    });
}

/// Close workspace (⇧⌘W): close the window in front the way its red button
/// does, asking first when a session is working or waiting (W8).
pub(crate) fn close_front(cx: &mut App) {
    let Host::Window(handle) = host(cx) else {
        return;
    };
    let _ = handle.update(cx, |state, window, cx| {
        if crate::startup::window::request_close(state, window, cx) {
            window.remove_window();
        }
    });
}

/// Register ⌘O, ⇧⌘N, Add project… and ⇧⌘W. Called once, at launch.
pub(crate) fn register_actions(cx: &mut App) {
    cx.on_action(|_: &OpenWorkspace, cx| cx.defer(open_picker));
    cx.on_action(|_: &NewWorkspace, cx| cx.defer(open_setup));
    cx.on_action(|_: &AddProject, cx| cx.defer(open_add_project));
    cx.on_action(|_: &CloseWorkspace, cx| cx.defer(close_front));
}
