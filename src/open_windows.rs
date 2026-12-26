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

use std::collections::HashSet;
use std::path::PathBuf;

use gpui::{AnyWindowHandle, App, Context, Entity, Global, WeakEntity, WindowHandle};

use crate::app_state::AppState;

/// What a window shows, so the same thing is never open in two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Shows {
    /// The workspace whose `workspace.toml` this is.
    Workspace(PathBuf),
    /// Every project in `settings.json`, as before workspaces.
    AllProjects,
}

/// One open workspace window.
struct Slot {
    handle: WindowHandle<AppState>,
    state: WeakEntity<AppState>,
    /// `None` for a test fixture.
    shows: Option<Shows>,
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
    shows: Option<Shows>,
) {
    let reg = OpenWindows::get(cx);
    reg.clock += 1;
    let activated = reg.clock;
    reg.slots.retain(|s| s.handle != handle);
    reg.slots.push(Slot {
        handle,
        state: state.downgrade(),
        shows,
        activated,
    });
}

/// Forget a window that is closing. Its `AppState` may outlive the window by
/// a moment; it must not be counted or routed to in that moment.
pub(crate) fn unregister(cx: &mut App, handle: AnyWindowHandle) {
    OpenWindows::get(cx)
        .slots
        .retain(|s| AnyWindowHandle::from(s.handle) != handle);
}

/// How many workspace windows are open.
pub(crate) fn count(cx: &mut App) -> usize {
    OpenWindows::get(cx).by_recency().len()
}

/// The open window showing `shows`, if any.
pub(crate) fn showing(cx: &mut App, shows: &Shows) -> Option<WindowHandle<AppState>> {
    OpenWindows::get(cx)
        .by_recency()
        .into_iter()
        .find(|s| s.shows.as_ref() == Some(shows))
        .map(|s| s.handle)
}

/// The `AppState` of the open window showing `shows`, if any. The Settings
/// window writes a workspace's settings through it (DEV-1512), because that
/// window rewrites `workspace.toml` from its own copy on every save.
pub(crate) fn state_showing(cx: &mut App, shows: &Shows) -> Option<Entity<AppState>> {
    OpenWindows::get(cx)
        .by_recency()
        .into_iter()
        .find(|s| s.shows.as_ref() == Some(shows))
        .and_then(|s| s.state.upgrade())
}

/// The `workspace.toml` of every open workspace window.
pub(crate) fn open_workspaces(cx: &mut App) -> Vec<PathBuf> {
    OpenWindows::get(cx)
        .by_recency()
        .into_iter()
        .filter_map(|s| match &s.shows {
            Some(Shows::Workspace(file)) => Some(file.clone()),
            _ => None,
        })
        .collect()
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
    states(cx)
        .into_iter()
        .find(|weak| weak.upgrade().is_some_and(|strong| test(strong.read(cx))))
}

/// The window holding the session with this allele id or Claude session id.
pub(crate) fn owner(cx: &mut App, session_id: &str) -> Option<WeakEntity<AppState>> {
    find(cx, |state| state.holds_session(session_id))
}

/// [`owner`], as the window itself: to bring it forward.
pub(crate) fn owner_window(cx: &mut App, session_id: &str) -> Option<WindowHandle<AppState>> {
    let owner = owner(cx, session_id)?.entity_id();
    OpenWindows::get(cx)
        .by_recency()
        .into_iter()
        .find(|s| s.state.entity_id() == owner)
        .map(|s| s.handle)
}

/// Every *other* open workspace window's state, for code running inside one
/// window's update that needs to see the rest (the dispatch cap, a
/// dispatcher's depth, who holds a session). Reading the window being updated
/// would panic, so it is left out.
pub(crate) fn others(cx: &mut Context<AppState>) -> Vec<Entity<AppState>> {
    let me = cx.entity_id();
    states(cx)
        .into_iter()
        .filter(|weak| weak.entity_id() != me)
        .filter_map(|weak| weak.upgrade())
        .collect()
}

/// The allele ids of every session the other open windows hold.
pub(crate) fn sessions_held_elsewhere(cx: &mut Context<AppState>) -> HashSet<String> {
    let mut out = HashSet::new();
    for other in others(cx) {
        for project in &other.read(cx).projects {
            out.extend(project.sessions.iter().map(|s| s.id.clone()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    use gpui::TestAppContext;

    use crate::app_state::fixture::Fixture;
    use crate::project::Project;
    use crate::session::{Orchestration, Session};

    fn project_with(name: &str, session: &str) -> Project {
        let mut p = Project::new(name.into(), PathBuf::from(format!("/tmp/{name}")));
        let now = SystemTime::now();
        p.sessions.push(Session::suspended_from_persisted(
            session.into(),
            session.into(),
            now,
            now,
            Duration::ZERO,
            None,
            Orchestration::Full,
        ));
        p
    }

    fn id_of(fx: &Fixture, cx: &mut TestAppContext) -> gpui::EntityId {
        fx.update(cx, |_, _, cx| cx.entity_id())
    }

    #[gpui::test]
    fn each_session_is_found_in_the_window_that_holds_it(cx: &mut TestAppContext) {
        let a = Fixture::with_projects(vec![project_with("alpha", "s-a")], cx);
        let b = Fixture::with_projects(vec![project_with("beta", "s-b")], cx);
        let (a_id, b_id) = (id_of(&a, cx), id_of(&b, cx));

        cx.update(|cx| {
            assert_eq!(super::owner(cx, "s-a").map(|w| w.entity_id()), Some(a_id));
            assert_eq!(super::owner(cx, "s-b").map(|w| w.entity_id()), Some(b_id));
            assert!(super::owner(cx, "nobody").is_none());
        });
    }

    #[gpui::test]
    fn the_lead_is_the_window_activated_last(cx: &mut TestAppContext) {
        let a = Fixture::new(cx);
        let b = Fixture::new(cx);
        let (a_id, b_id) = (id_of(&a, cx), id_of(&b, cx));

        // Opening counts as coming to the front.
        cx.update(|cx| assert_eq!(super::lead(cx).map(|w| w.entity_id()), Some(b_id)));
        cx.update(|cx| super::activated(cx, a.window.into()));
        cx.update(|cx| {
            assert_eq!(super::lead(cx).map(|w| w.entity_id()), Some(a_id));
            let order: Vec<_> = super::states(cx).iter().map(|w| w.entity_id()).collect();
            assert_eq!(order, vec![a_id, b_id], "most recently active first");
        });
    }

    #[gpui::test]
    fn others_and_sessions_held_elsewhere_leave_out_the_asking_window(cx: &mut TestAppContext) {
        let a = Fixture::with_projects(vec![project_with("alpha", "s-a")], cx);
        let _b = Fixture::with_projects(vec![project_with("beta", "s-b")], cx);

        let (others, elsewhere) = a.update(cx, |_, _, cx| {
            (super::others(cx).len(), super::sessions_held_elsewhere(cx))
        });
        assert_eq!(others, 1);
        assert!(elsewhere.contains("s-b"));
        assert!(
            !elsewhere.contains("s-a"),
            "its own sessions are not elsewhere"
        );
    }

    #[gpui::test]
    fn a_closed_window_drops_out(cx: &mut TestAppContext) {
        let a = Fixture::new(cx);
        let b = Fixture::new(cx);
        let a_id = id_of(&a, cx);
        b.window
            .update(cx, |_, window, _| window.remove_window())
            .expect("live");
        cx.run_until_parked();
        cx.update(|cx| {
            let left: Vec<_> = super::states(cx).iter().map(|w| w.entity_id()).collect();
            assert_eq!(left, vec![a_id]);
        });
    }

    #[gpui::test]
    fn a_hook_event_is_claimed_only_by_the_window_holding_its_session(cx: &mut TestAppContext) {
        let a = Fixture::with_projects(vec![project_with("alpha", "s-a")], cx);
        let event = |id: &str| crate::hooks::HookEvent {
            session_id: id.into(),
            kind: "Stop".into(),
            cwd: None,
            payload: None,
        };
        let (mine, theirs) = a.update(cx, |state, _, _| {
            (
                state.claims_hook_event(&event("s-a")),
                state.claims_hook_event(&event("s-b")),
            )
        });
        assert!(mine);
        assert!(!theirs);
    }

    #[gpui::test]
    fn a_settings_change_in_one_window_reaches_the_other(cx: &mut TestAppContext) {
        let a = Fixture::new(cx);
        let b = Fixture::new(cx);
        a.dispatch(crate::SettingsAction::UpdateKeepAwake(false), cx);
        a.checkpoint(cx);
        let seen = b.update(cx, |state, _, _| {
            state.user_settings.keep_awake_while_working
        });
        assert!(
            !seen,
            "the other window's copy was updated before either saved again"
        );
    }

    /// ISC-18: a workspace already open is found, so it is focused rather
    /// than opened twice; once its window closes it is not.
    #[gpui::test]
    fn an_open_workspace_is_found_by_its_file(cx: &mut TestAppContext) {
        let a = Fixture::new(cx);
        let file = PathBuf::from("/w/lh/workspace.toml");
        let shows = super::Shows::Workspace(file.clone());
        let state = a.update(cx, |_, _, cx| cx.entity());
        cx.update(|cx| super::register(cx, a.window, &state, Some(shows.clone())));
        cx.update(|cx| {
            assert_eq!(super::showing(cx, &shows), Some(a.window));
            assert_eq!(super::open_workspaces(cx), vec![file.clone()]);
            assert!(super::showing(cx, &super::Shows::AllProjects).is_none());
            assert_eq!(super::count(cx), 1);
        });
        cx.update(|cx| super::unregister(cx, a.window.into()));
        cx.update(|cx| {
            assert!(super::showing(cx, &shows).is_none());
            assert_eq!(super::count(cx), 0);
        });
    }
}
