use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use gpui::TestAppContext;

// By name: `super::*` would bring in GPUI's own `test`.
use super::{dismiss, holds, look, render_banner};
use crate::app_state::fixture::{Fixture, FixtureSpec};
use crate::notifications::Target;
use crate::platform::{Notification, NotificationClick, NotificationPermission, Notifier};
use crate::project::Project;
use crate::session::{Orchestration, Session, SessionStatus};
use crate::settings::Settings;

#[derive(Default)]
struct Posted(Mutex<Vec<Notification>>);

impl Notifier for Posted {
    fn start(&self, _: NotificationClick) {}
    fn request_permission(&self) {}
    fn refresh_permission(&self) {}
    fn permission(&self) -> NotificationPermission {
        NotificationPermission::Allowed
    }
    fn post(&self, notification: Notification) {
        self.lock().push(notification);
    }
}

impl Posted {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Notification>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

fn window(notifications: bool, cx: &mut TestAppContext) -> (Fixture, Arc<Posted>) {
    let fx = Fixture::build(
        FixtureSpec {
            projects: vec![Project::new("alpha".into(), PathBuf::from("/tmp/alpha"))],
            settings: Settings {
                notifications_enabled: notifications,
                ..Settings::default()
            },
            ..FixtureSpec::default()
        },
        cx,
    );
    let posted = Arc::new(Posted::default());
    let notifier = posted.clone();
    fx.update(cx, |state, _, _| state.platform.notifier = notifier);
    (fx, posted)
}

fn banner(fx: &Fixture, cx: &mut TestAppContext) -> bool {
    fx.update(cx, |_, _, cx| render_banner(cx).is_some())
}

#[gpui::test]
fn every_window_shows_it_and_one_notification_is_posted(cx: &mut TestAppContext) {
    let (one, first) = window(true, cx);
    let (two, second) = window(true, cx);
    assert!(!cx.update(|cx| holds(cx)), "nothing known yet");
    let start = Instant::now();
    cx.update(|cx| look(true, start, cx));
    assert!(cx.update(|cx| holds(cx)));
    assert!(!banner(&one, cx));
    cx.update(|cx| look(true, start + Duration::from_secs(60), cx));
    assert!(banner(&one, cx) && banner(&two, cx));
    let mut posted = first.lock().clone();
    posted.extend(second.lock().clone());
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].title, "macOS is waiting for your answer");
    let target = serde_json::from_str::<Target>(&posted[0].target);
    assert_eq!(target.ok(), Some(Target::Freeze));

    cx.update(dismiss);
    assert!(!banner(&one, cx) && !banner(&two, cx));
    assert!(!cx.update(|cx| holds(cx)));
}

#[gpui::test]
fn with_notifications_off_the_banner_still_shows(cx: &mut TestAppContext) {
    let (fx, posted) = window(false, cx);
    let start = Instant::now();
    cx.update(|cx| look(true, start, cx));
    cx.update(|cx| look(true, start + Duration::from_secs(60), cx));
    assert!(banner(&fx, cx));
    assert!(posted.lock().is_empty());
}

/// Only sessions at work can be silent, in whichever window they are.
#[gpui::test]
fn working_sessions_of_all_windows_count(cx: &mut TestAppContext) {
    let (one, _) = window(true, cx);
    let (two, _) = window(true, cx);
    let add = |fx: &Fixture, ids: &[&str], status, cx: &mut TestAppContext| {
        fx.update(cx, |state, _, _| {
            for id in ids {
                let at = SystemTime::UNIX_EPOCH;
                let mut s = Session::suspended_from_persisted(
                    (*id).into(),
                    (*id).into(),
                    at,
                    at,
                    Duration::ZERO,
                    None,
                    Orchestration::Full,
                );
                s.set_status(status);
                state.projects[0].sessions.push(s);
            }
        });
    };
    add(&one, &["a", "b"], SessionStatus::Running, cx);
    add(&two, &["c"], SessionStatus::Running, cx);
    add(&two, &["idle", "done"], SessionStatus::ResponseReady, cx);
    let start = Instant::now();
    let later = start + Duration::from_secs(300);
    cx.update(|cx| look(false, start, cx));
    cx.update(|cx| look(false, later, cx));
    assert!(!banner(&one, cx), "three are too few");
    add(&two, &["d"], SessionStatus::Running, cx);
    cx.update(|cx| look(false, later, cx));
    let count = cx.update(|cx| look(false, later + Duration::from_secs(300), cx));
    assert!(banner(&one, cx));
    assert!(count, "and the checks are counted");
}
