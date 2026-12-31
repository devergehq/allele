//! What there is one of per Allele process, however many workspace windows
//! are open (DEV-1506).
//!
//! Each workspace window is its own `AppState`. Some of what an `AppState`
//! used to own outright belongs to the process instead: there is one control
//! socket, one remote endpoint, one status feed for paired Macs, one updater,
//! one set of usage counters and one decision list. They are created here,
//! once, before any window opens, and each window holds a handle to the same
//! one ([`Shared`] for the plain-data ones).
//!
//! The background work that serves them runs at `App` scope rather than on a
//! window's `AppState`, so it outlives any one window, and reaches windows
//! through [`crate::open_windows`].

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{App, Global};

use crate::decisions::Decisions;
use crate::remote::RemoteService;
use crate::settings::Settings;
use crate::status_feed::StatusFeed;
use crate::update::Updater;
use crate::usage::UsageTracker;

/// One value shared by every window on the foreground thread. Borrows are
/// kept to a statement: never hold one across a call that might take it again.
pub(crate) type Shared<T> = Rc<RefCell<T>>;

/// Wrap a value for sharing.
pub(crate) fn shared<T>(value: T) -> Shared<T> {
    Rc::new(RefCell::new(value))
}

/// The process-wide services, a GPUI global.
pub(crate) struct AppServices {
    pub(crate) remote: RemoteService,
    pub(crate) status_feed: StatusFeed,
    pub(crate) update: Shared<Updater>,
    pub(crate) usage: Shared<UsageTracker>,
    pub(crate) decisions: Shared<Decisions>,
    /// Which sessions agents here started on a paired Mac.
    pub(crate) placed: std::sync::Arc<crate::runner::placed::Placed>,
    /// The dispatch limits read at launch (they need a relaunch to change,
    /// ARCHITECTURE.md §4.8), for when no window is open to ask.
    pub(crate) dispatch_limits: crate::dispatch::admission::DispatchLimits,
    /// The hook settings file every agent spawn is pointed at.
    pub(crate) hooks_settings_path: Option<PathBuf>,
    /// The next window's share of the status feed.
    next_feed_part: Cell<u64>,
}

impl Global for AppServices {}

impl AppServices {
    /// Services around `remote`, with nothing else behind them.
    #[cfg(test)]
    pub(crate) fn with_remote(remote: RemoteService) -> Self {
        let decisions = crate::repositories::fakes::InMemoryDecisionsRepository::default();
        Self {
            remote,
            status_feed: StatusFeed::new(),
            update: shared(Updater::default()),
            usage: shared(UsageTracker::load(None)),
            decisions: shared(Decisions::load(&decisions)),
            placed: Default::default(),
            dispatch_limits: Default::default(),
            hooks_settings_path: None,
            next_feed_part: Cell::new(0),
        }
    }

    /// A number for a new window's share of the status feed
    /// ([`StatusFeed::publish_part`]).
    pub(crate) fn next_feed_part(&self) -> u64 {
        let part = self.next_feed_part.get() + 1;
        self.next_feed_part.set(part);
        part
    }
}

/// Create the services and start what serves them. Called once from `main`,
/// before the first window opens.
pub(crate) fn start(cx: &mut App, settings: &Settings, hooks_settings_path: Option<PathBuf>) {
    let drains = crate::dispatch::spawn_control_socket(cx);
    let status_feed = StatusFeed::starting();
    let remote = RemoteService::production(
        crate::platform::global().secrets.clone(),
        &settings.remote,
        std::sync::Arc::new(crate::remote::ControlQueue::new(drains.requests)),
        std::sync::Arc::new(crate::remote::ScreenQueue::new(drains.screens)),
        std::sync::Arc::new(crate::remote::conversation::ConversationQueue::new(
            drains.conversations,
        )),
        status_feed.clone(),
        crate::project_adds::app::start(cx, settings.remote.resolved_projects_folder()),
        crate::ready::app::start(cx),
        {
            let shell = crate::platform::global().shell.clone();
            move || shell.computer_name()
        },
    );
    cx.set_global(AppServices {
        remote,
        status_feed,
        update: shared(Updater::default()),
        usage: shared(UsageTracker::load(crate::usage::usage_file())),
        decisions: shared(Decisions::load(
            &crate::repositories::JsonFileDecisionsRepo::production(),
        )),
        placed: std::sync::Arc::new(crate::runner::placed::Placed::load(
            crate::paths::placed_file(),
        )),
        dispatch_limits: settings.dispatch,
        hooks_settings_path,
        next_feed_part: Cell::new(0),
    });

    keep_list_at_quit(cx);

    crate::notifications::start(cx, settings.notifications_enabled);

    // Auto-start the base infrastructure (Traefik + network) if enabled.
    // Fire-and-forget on the background executor; failures are logged (the
    // user sees status when they open Settings).
    if settings.base_infra_enabled {
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = crate::base_infra::up() {
                    tracing::warn!("base-infra auto-start failed: {e}");
                }
            })
            .detach();
    }

    crate::startup::pollers::spawn_app(cx);
    crate::startup::actions::register_all(cx);
    crate::welcome::register_actions(cx);
    crate::workspace_ui::register_actions(cx);
}

/// Leave paired Macs the sessions they list when Allele quits. Every quit path
/// ends in `App::shutdown`, which runs this before it closes the windows.
fn keep_list_at_quit(cx: &mut App) {
    cx.on_app_quit(|cx| {
        get(cx).status_feed.quitting();
        async {}
    })
    .detach();
}

/// The services. Panics before [`start`], which `main` runs first.
pub(crate) fn get(cx: &App) -> &AppServices {
    cx.global::<AppServices>()
}

/// Set services that are paired with a Mac called `machine`, which has a
/// session under each of `ids`, and had one called `left`. For tests in
/// `src/dispatch/`, which may not name what this is made of
/// (`tests/architecture.rs`).
#[cfg(test)]
pub(crate) fn pair_for_test(cx: &mut App, machine: &str, ids: &[&str]) {
    use crate::status_feed::model::{FeedStatus, SessionEntry, StatusSnapshot};
    let remote = RemoteService::offline(&Default::default());
    let id = crate::remote::LocalIdentity::ephemeral().id();
    let peer = crate::remote::peers::TrustedPeer::newly_paired(id, machine);
    remote.registry().add_paired(peer).unwrap();
    let session = |id: &&str| SessionEntry {
        id: id.to_string(),
        label: format!("{id} on {machine}"),
        project_id: "p".into(),
        project_name: "app".into(),
        git_remote: None,
        group: None,
        status: FeedStatus::Idle,
        attention: None,
        dispatched: true,
        last_activity_ms: 1,
    };
    for ids in [&["left"][..], ids] {
        let sessions = ids.iter().map(session).collect();
        let snapshot = StatusSnapshot { seq: 1, sessions };
        remote.hosts().snapshot(id, snapshot);
    }
    cx.set_global(AppServices::with_remote(remote));
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::app_state::fixture::Fixture;
    use crate::status_feed::host::entries_from_projects;

    /// A window with one session, wired to the feed as `startup::window` does.
    fn window_with_a_session(cx: &mut TestAppContext) -> (Fixture, StatusFeed) {
        let folder = PathBuf::from("/tmp/alpha");
        let mut project = crate::project::Project::new("alpha".into(), folder);
        let now = std::time::SystemTime::now();
        project
            .sessions
            .push(crate::session::Session::suspended_from_persisted(
                "s1".into(),
                "one".into(),
                now,
                now,
                Default::default(),
                None,
                crate::session::Orchestration::Full,
            ));
        let fx = Fixture::with_projects(vec![project], cx);
        let feed = fx.update(cx, |state, _w, cx| {
            state
                .status_feed
                .publish_part(state.feed_part, entries_from_projects(&state.projects));
            crate::startup::window::leave_feed_when_closed(cx);
            state.status_feed.clone()
        });
        cx.update(|cx| {
            let mut services =
                AppServices::with_remote(RemoteService::offline(&Default::default()));
            services.status_feed = feed.clone();
            cx.set_global(services);
            keep_list_at_quit(cx);
        });
        (fx, feed)
    }

    fn listed(feed: &StatusFeed) -> Vec<String> {
        let sessions = feed.subscribe().snapshot.sessions;
        sessions.into_iter().map(|s| s.id).collect()
    }

    #[gpui::test]
    fn quitting_leaves_paired_macs_the_list_they_have(cx: &mut TestAppContext) {
        let (_fx, feed) = window_with_a_session(cx);
        let mut paired = feed.subscribe();
        cx.quit();
        assert!(paired.deltas.try_recv().is_err(), "nothing was taken out");
        assert_eq!(listed(&feed), ["s1"]);
    }

    #[gpui::test]
    fn a_window_closed_on_its_own_takes_its_sessions_along(cx: &mut TestAppContext) {
        let (fx, feed) = window_with_a_session(cx);
        let mut paired = feed.subscribe();
        fx.window
            .update(cx, |_, window, _| window.remove_window())
            .expect("live");
        cx.run_until_parked();
        assert!(paired.deltas.try_recv().is_ok(), "a paired Mac is told");
        assert!(listed(&feed).is_empty());
    }
}
