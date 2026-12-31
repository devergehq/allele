use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use gpui::TestAppContext;

use super::*;
use crate::actions::SessionCursor;
use crate::app_state::fixture::{Fixture, FixtureSpec};
use crate::hooks::{HookEvent, HookPayload};
use crate::open_workspace::OpenWorkspace;
use crate::platform::stand_in::{Idle, NotedShell, COMPUTER_NAME};
use crate::platform::{Notification, NotificationClick, NotificationPermission, Notifier};
use crate::project::Project;
use crate::session::{Orchestration, Session, SessionOrigin};
use crate::workspace::{ProjectEntry, Workspace};

const EVENTS: [Event; 3] = [Event::NeedsAnswer, Event::Waiting, Event::ReplyReady];

fn all_on() -> AlertSettings {
    AlertSettings {
        notifications_enabled: true,
        sound_on_response_ready: true,
        ..AlertSettings::default()
    }
}

/// Which of [`EVENTS`] notify.
fn heard(settings: &AlertSettings, dispatched: bool) -> [bool; 3] {
    EVENTS.map(|e| {
        let r = respond(settings, e, dispatched, false);
        assert_eq!(r.sound.is_some(), r.notify, "sounds follow the same choice");
        r.notify
    })
}

#[test]
fn by_default_a_dispatched_session_is_heard_only_when_it_needs_an_answer() {
    assert_eq!(heard(&all_on(), false), [true, true, true]);
    assert_eq!(heard(&all_on(), true), [true, false, false]);
}

#[test]
fn each_kind_of_session_has_its_own_level() {
    for (level, expected) in [
        (AlertLevel::Everything, [true, true, true]),
        (AlertLevel::NeedsAnswer, [true, false, false]),
        (AlertLevel::Nothing, [false, false, false]),
    ] {
        let own = AlertSettings {
            own_sessions: level,
            dispatched_sessions: AlertLevel::Everything,
            ..all_on()
        };
        assert_eq!(heard(&own, false), expected, "{level:?}");
        assert_eq!(heard(&own, true), [true, true, true]);
        let dispatched = AlertSettings {
            own_sessions: AlertLevel::Everything,
            dispatched_sessions: level,
            ..all_on()
        };
        assert_eq!(heard(&dispatched, true), expected, "{level:?}");
        assert_eq!(heard(&dispatched, false), [true, true, true]);
    }
}

#[test]
fn the_sound_and_notification_switches_still_apply() {
    let s = AlertSettings {
        notifications_enabled: false,
        sound_on_response_ready: false,
        ..all_on()
    };
    let asks = respond(&s, Event::NeedsAnswer, false, false);
    assert_eq!(asks.sound.as_deref(), Some(s.awaiting_input_sound()));
    assert!(!asks.notify);
    assert_eq!(
        respond(&s, Event::ReplyReady, false, false),
        Response::default()
    );
}

#[test]
fn the_session_being_looked_at_is_skipped_unless_told_otherwise() {
    for e in EVENTS {
        assert_eq!(respond(&all_on(), e, false, true), Response::default());
        let told = AlertSettings {
            skip_visible_session: false,
            ..all_on()
        };
        assert!(respond(&told, e, false, true).notify);
    }
}

#[test]
fn a_wait_with_no_known_reason_counts_as_needing_an_answer() {
    assert_eq!(Event::waiting_for(None), Event::NeedsAnswer);
    assert_eq!(
        Event::waiting_for(Some(AttentionKind::Idle)),
        Event::Waiting
    );
}

// ── Through the hook handler ─────────────────────────────────────────────

/// Keeps what would have been posted.
#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

impl Notifier for Recorder {
    fn start(&self, _: NotificationClick) {}
    fn request_permission(&self) {}
    fn refresh_permission(&self) {}
    fn permission(&self) -> NotificationPermission {
        NotificationPermission::Allowed
    }
    fn post(&self, n: Notification) {
        self.lock().push(n.title);
    }
}

impl Recorder {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.lock())
    }
}

fn session(id: &str, dispatched: bool) -> Session {
    let now = SystemTime::now();
    let mut s = Session::suspended_from_persisted(
        id.into(),
        id.into(),
        now,
        now,
        Duration::ZERO,
        None,
        Orchestration::Full,
    );
    if dispatched {
        s.origin = SessionOrigin::Dispatched {
            by_session_id: "lead".into(),
            by_label: "lead".into(),
            depth: 1,
            chain: Vec::new(),
        };
    }
    s
}

/// A window with "mine" and "worker" (dispatched) in project alpha,
/// notifications on and sounds off, and nobody at the Mac.
fn window(cx: &mut TestAppContext) -> (Fixture, Arc<Recorder>) {
    let mut alpha = Project::new("alpha".into(), PathBuf::from("/tmp/alpha"));
    alpha.sessions = vec![session("mine", false), session("worker", true)];
    let fx = Fixture::build(
        FixtureSpec {
            projects: vec![alpha],
            settings: Settings {
                notifications_enabled: true,
                sound_on_awaiting_input: false,
                ..Settings::default()
            },
            ..FixtureSpec::default()
        },
        cx,
    );
    let recorder = Arc::new(Recorder::default());
    let notifier = recorder.clone();
    fx.update(cx, |state, _, _| {
        state.platform.notifier = notifier;
        state.platform.presence = Arc::new(Idle(None));
    });
    (fx, recorder)
}

fn hook(id: &str, kind: &str, message: Option<&str>) -> HookEvent {
    HookEvent {
        session_id: id.into(),
        kind: kind.into(),
        cwd: None,
        payload: message.map(|m| HookPayload {
            message: Some(m.into()),
            tool_name: None,
            tool_input: None,
            by_subagent: false,
            context_window: None,
        }),
    }
}

/// Each session finishes a turn, then stops on a permission.
fn finish_then_ask(fx: &Fixture, rec: &Recorder, cx: &mut TestAppContext) -> [Vec<String>; 2] {
    let mut run = |kind: &str, message: Option<&str>| {
        fx.update(cx, |state, _, cx| {
            for id in ["mine", "worker"] {
                state.apply_hook_event(hook(id, "user_prompt_submit", None), cx);
                state.apply_hook_event(hook(id, kind, message), cx);
            }
        });
        rec.take()
    };
    [
        run("stop", None),
        run(
            "notification",
            Some("Claude needs your permission to use Bash"),
        ),
    ]
}

fn set(table: &mut toml::Table, key: &str, value: &str) {
    table.insert(key.into(), value.into());
}

#[gpui::test]
fn a_dispatched_sessions_reply_is_not_announced_but_its_question_is(cx: &mut TestAppContext) {
    let (fx, rec) = window(cx);
    let [finished, asked] = finish_then_ask(&fx, &rec, cx);
    assert_eq!(finished, ["mine"]);
    assert_eq!(asked, ["mine", "worker"]);
    // Quiet is not hidden: the sidebar still has it waiting.
    fx.update(cx, |state, _, _| {
        assert_eq!(
            state.projects[0].sessions[1].status,
            SessionStatus::AwaitingInput
        );
    });
}

#[gpui::test]
fn a_workspace_and_then_a_project_can_change_what_is_announced(cx: &mut TestAppContext) {
    let (fx, rec) = window(cx);
    fx.update(cx, |state, _, _| {
        let mut entry = ProjectEntry::new("/tmp/alpha");
        entry.id = Some(state.projects[0].id.clone());
        let mut workspace = Workspace::new("LightHouse");
        workspace.projects = vec![entry];
        set(&mut workspace.settings, "alert_own_sessions", "nothing");
        set(
            &mut workspace.settings,
            "alert_dispatched_sessions",
            "nothing",
        );
        state.workspace = Some(OpenWorkspace {
            file: PathBuf::from("/tmp/lh/workspace.toml"),
            workspace,
        });
    });
    let none: [Vec<String>; 2] = Default::default();
    assert_eq!(finish_then_ask(&fx, &rec, cx), none, "the workspace's");

    fx.update(cx, |state, _, _| {
        let Some(open) = state.workspace.as_mut() else {
            return;
        };
        set(
            &mut open.workspace.projects[0].settings,
            "alert_dispatched_sessions",
            "everything",
        );
    });
    let [finished, asked] = finish_then_ask(&fx, &rec, cx);
    assert_eq!(finished, ["worker"], "the project's, over the workspace's");
    assert_eq!(asked, ["worker"]);

    // The switches that were there before are read the same way.
    fx.update(cx, |state, _, _| {
        let Some(open) = state.workspace.as_mut() else {
            return;
        };
        open.workspace
            .settings
            .insert("notifications_enabled".into(), false.into());
    });
    assert_eq!(finish_then_ask(&fx, &rec, cx), none, "switched off here");
}

#[gpui::test]
fn only_a_session_someone_is_looking_at_is_skipped(cx: &mut TestAppContext) {
    let (fx, rec) = window(cx);
    let mut at = |idle: Option<u64>, focused: bool, tab: MainTab| {
        fx.update(cx, |state, _, _| {
            state.platform.presence = Arc::new(Idle(idle.map(Duration::from_secs)));
            state.window_focused = focused;
            state.main_tab = tab;
            state.active = Some(SessionCursor {
                project_idx: 0,
                session_idx: 0,
            });
        });
        let [finished, asked] = finish_then_ask(&fx, &rec, cx);
        assert!(asked.contains(&"worker".to_string()), "it is not on screen");
        finished.contains(&"mine".to_string())
    };
    assert!(!at(Some(2), true, MainTab::Claude), "looking at it");
    assert!(at(Some(300), true, MainTab::Claude), "left the desk");
    assert!(at(None, true, MainTab::Claude), "not known");
    assert!(at(Some(2), false, MainTab::Claude), "another app in front");
    assert!(at(Some(2), true, MainTab::Browser), "another tab");
}

/// The window a test gets, with nothing replaced by the test itself, makes no
/// sound on the Mac it runs on (DEV-2064).
#[gpui::test]
fn a_test_window_notes_its_sounds_and_plays_none(cx: &mut TestAppContext) {
    let mut alpha = Project::new("alpha".into(), PathBuf::from("/tmp/alpha"));
    alpha.sessions = vec![session("mine", false)];
    let fx = Fixture::with_projects(vec![alpha], cx);
    fx.update(cx, |state, _, _| {
        assert_eq!(state.platform.presence.idle_for(), None, "nobody is there");
        let name = state.platform.shell.computer_name();
        assert_eq!(name.as_deref(), Some(COMPUTER_NAME), "not the real shell");
    });

    let shell = Arc::new(NotedShell::default());
    let own = shell.clone();
    fx.update(cx, |state, _, cx| {
        state.platform.shell = own;
        state.apply_hook_event(
            hook("mine", "notification", Some("Claude needs your permission")),
            cx,
        );
    });
    let sound = AlertSettings::default().awaiting_input_sound().to_string();
    assert_eq!(shell.all(), [format!("play {sound}")]);
}
