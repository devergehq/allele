//! A project's list with a paired Mac's sessions in it, drawn in a real window
//! (DEV-2029). The tests read back what is on screen, top to bottom.
//!
//! | what the design asks for | test |
//! | -- | -- |
//! | a session shows in the matching project, with its Mac's tag | `a_paired_macs_session_is_drawn_in_its_project` |
//! | no match, or an unsure one: "N more" on the Mac's row | `sessions_without_a_project_here_stay_with_their_mac` |
//! | a window shows its own projects only | `a_window_places_only_what_belongs_to_it` |
//! | nothing paired: nothing changes | `with_nothing_paired_nothing_changes` |
//! | unreachable: in place, grey, outlined tag | `an_unreachable_mac_keeps_its_rows_where_they_were` |
//! | unpairing takes the sessions away | `unpairing_removes_the_sessions` |
//! | drag, and the order is remembered | `a_dragged_order_is_kept` |
//! | a place outlives a restart of that Mac | `a_place_outlives_a_restart_of_its_mac` |
//! | groups of the same name are one | `a_session_joins_the_group_of_the_same_name` |
//! | folding, filter, active only | `folding_filtering_and_active_only_cover_every_row` |
//! | a starting session shows last in its project | `a_starting_session_is_drawn_last_in_its_project` |
#![cfg(test)]

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};

use crate::actions::{SessionAction, SidebarAction};
use crate::app_state::fixture::Fixture;
use crate::project::Project;
use crate::remote::peers::TrustedPeer;
use crate::remote::{LocalIdentity, PeerId};
use crate::remote_sessions::RemoteSessionKey;
use crate::session::{Orchestration, Session, SessionStatus};
use crate::sidebar::row_order::{RowKey, RowOrder};
use crate::state::PersistedState;
use crate::status_feed::model::{FeedAttention, FeedStatus, SessionEntry};
use crate::status_feed::StatusSnapshot;
use crate::sync::ProjectIdentity;

thread_local! {
    /// Which draw this is, for [`super::remote_rows::drawn_as`].
    pub(super) static DRAW: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

struct Rig {
    fx: Fixture,
    mac: PeerId,
}

fn this_draw(name: &str) -> &'static str {
    super::remote_rows::drawn_as(name.into()).leak()
}

fn session(id: &str) -> Session {
    let now = SystemTime::now();
    let mut s = Session::suspended_from_persisted(
        id.into(),
        format!("session {id}"),
        now,
        now,
        Duration::ZERO,
        None,
        Orchestration::Full,
    );
    s.status = SessionStatus::Idle;
    s
}

fn project(name: &str, sessions: &[&str]) -> Project {
    let mut p = Project::new(name.into(), PathBuf::from("/tmp").join(name));
    p.sessions = sessions.iter().map(|id| session(id)).collect();
    p
}

fn entry(id: &str, project: &str) -> SessionEntry {
    SessionEntry {
        id: id.into(),
        label: format!("session {id}"),
        project_id: format!("there-{project}"),
        project_name: project.into(),
        git_remote: None,
        group: None,
        status: FeedStatus::Idle,
        attention: None,
        dispatched: false,
        last_activity_ms: 0,
    }
}

impl Rig {
    /// `projects` here, and one paired Mac called "MacBook Pro".
    fn new(projects: Vec<Project>, cx: &mut TestAppContext) -> Self {
        let fx = Fixture::with_projects(projects, cx);
        let mac = LocalIdentity::ephemeral().id();
        let peer = TrustedPeer::newly_paired(mac, "MacBook Pro");
        fx.update(cx, |state, _, _| {
            state.remote.registry().add_paired(peer).unwrap()
        });
        Self { fx, mac }
    }

    fn reports(&self, sessions: Vec<SessionEntry>, cx: &mut TestAppContext) {
        let snapshot = StatusSnapshot { seq: 0, sessions };
        self.fx.update(cx, |state, _, cx| {
            state.remote.hosts().snapshot(self.mac, snapshot);
            cx.notify();
        });
        cx.run_until_parked();
    }

    /// Those of `names` that are on screen, top to bottom.
    fn drawn(&self, names: &[&str], cx: &mut TestAppContext) -> Vec<String> {
        DRAW.set(DRAW.get() + 1);
        self.fx.update(cx, |_, _, cx| cx.notify());
        cx.run_until_parked();
        let mut vcx = VisualTestContext::from_window(self.fx.window.into(), cx);
        let mut found: Vec<(f32, String)> = names
            .iter()
            .filter_map(|name| {
                let bounds = vcx.debug_bounds(this_draw(name))?;
                Some((bounds.origin.y.into(), name.to_string()))
            })
            .collect();
        found.sort_by(|a, b| a.0.total_cmp(&b.0));
        found.into_iter().map(|(_, name)| name).collect()
    }

    fn remote(&self, id: &str) -> RowKey {
        RowKey::Remote(RemoteSessionKey {
            peer: self.mac,
            session_id: id.into(),
        })
    }

    fn drop_row(&self, from: RowKey, to: RowKey, cx: &mut TestAppContext) {
        let action = SessionAction::ReorderRow {
            project_idx: 0,
            from,
            to,
        };
        self.fx.dispatch(action, cx);
    }
}

fn local(id: &str) -> RowKey {
    RowKey::Local(id.into())
}

#[gpui::test]
fn a_paired_macs_session_is_drawn_in_its_project(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"]), project("api", &["b"])], cx);
    rig.reports(vec![entry("x", "WEB")], cx);
    assert_eq!(
        rig.drawn(&["row-a", "row-b", "row-x", "machine-MacBook Pro"], cx),
        ["row-a", "row-x", "row-b", "machine-MacBook Pro"]
    );
    assert_eq!(
        rig.drawn(&["tag-a", "tag-x", "tag-b", "offline-tag-x"], cx),
        ["tag-x"],
        "only the other Mac's session has a tag"
    );
}

#[gpui::test]
fn a_project_is_found_by_its_repository_and_again_when_that_changes(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"]), project("site", &["b"])], cx);
    let mut x = entry("x", "web");
    x.git_remote = Some("example.com/team/site".into());
    rig.reports(vec![x], cx);
    let rows = ["row-a", "row-x", "row-b"];
    assert_eq!(rig.drawn(&rows, cx), ["row-a", "row-x", "row-b"]);
    rig.fx.update(cx, |state, _, _| {
        state.projects[0].git_remote = Some("example.com/team/web".into());
        state.projects[1].git_remote = Some("example.com/team/site".into());
    });
    assert_eq!(rig.drawn(&rows, cx), ["row-a", "row-b", "row-x"]);
}

#[gpui::test]
fn sessions_without_a_project_here_stay_with_their_mac(cx: &mut TestAppContext) {
    // Two projects called "web" and nothing to tell them apart: not guessed.
    let rig = Rig::new(vec![project("web", &["a"]), project("Web", &["b"])], cx);
    let mut waiting = entry("y", "docs");
    waiting.status = FeedStatus::AwaitingInput;
    waiting.attention = Some(FeedAttention::Permission);
    rig.reports(vec![entry("x", "web"), waiting], cx);

    let all = [
        "row-a",
        "row-b",
        "row-x",
        "row-y",
        "machine-MacBook Pro",
        "machine-waiting",
    ];
    let mut seen = rig.drawn(&all, cx);
    seen.sort();
    assert_eq!(
        seen,
        ["machine-MacBook Pro", "machine-waiting", "row-a", "row-b"],
        "counted, and said to be waiting, without a click"
    );
    rig.fx.dispatch(
        SidebarAction::ToggleMachineExpanded(rig.mac.to_string()),
        cx,
    );
    assert_eq!(
        rig.drawn(&["machine-MacBook Pro", "row-x", "row-y"], cx),
        ["machine-MacBook Pro", "row-x", "row-y"]
    );
}

#[gpui::test]
fn a_window_places_only_what_belongs_to_it(cx: &mut TestAppContext) {
    let feed = || vec![entry("x", "web"), entry("y", "api")];
    for (mine, shown, other) in [("web", "row-x", "row-y"), ("api", "row-y", "row-x")] {
        let rig = Rig::new(vec![project(mine, &["a"])], cx);
        rig.reports(feed(), cx);
        assert_eq!(rig.drawn(&["row-a", shown, other], cx), ["row-a", shown]);
        let more = rig.fx.update(cx, |state, _, _| {
            let placement = state.remote_placement();
            placement.machines[0]
                .projects
                .iter()
                .map(|p| p.sessions.len())
                .sum::<usize>()
        });
        assert_eq!(more, 1);
    }
}

#[gpui::test]
fn with_nothing_paired_nothing_changes(cx: &mut TestAppContext) {
    let fx = Fixture::with_projects(vec![project("web", &["a", "b"])], cx);
    fx.dispatch(
        SessionAction::ReorderRow {
            project_idx: 0,
            from: local("b"),
            to: local("a"),
        },
        cx,
    );
    fx.checkpoint(cx);
    let saved = serde_json::to_value(fx.state.snapshot()).unwrap();
    assert!(saved.get("project_row_order").is_none());
    let rig = Rig {
        fx,
        mac: LocalIdentity::ephemeral().id(),
    };
    assert_eq!(
        rig.drawn(&["row-a", "row-b", "machine-MacBook Pro"], cx),
        ["row-b", "row-a"]
    );
}

#[gpui::test]
fn an_unreachable_mac_keeps_its_rows_where_they_were(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a", "b"])], cx);
    rig.reports(vec![entry("x", "web")], cx);
    rig.drop_row(rig.remote("x"), local("b"), cx);
    let all = ["row-a", "row-x", "row-b", "tag-x", "offline-tag-x"];
    assert_eq!(
        rig.drawn(&all[..3], cx),
        ["row-a", "row-x", "row-b"],
        "before"
    );
    rig.fx
        .update(cx, |state, _, _| state.remote.hosts().lost(rig.mac));
    assert_eq!(rig.drawn(&all[..3], cx), ["row-a", "row-x", "row-b"]);
    assert_eq!(rig.drawn(&all[3..], cx), ["offline-tag-x"]);
}

#[gpui::test]
fn unpairing_removes_the_sessions(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"]), project("api", &["b"])], cx);
    rig.reports(vec![entry("x", "web"), entry("y", "api")], cx);
    let all = ["row-a", "row-x", "row-b", "row-y", "machine-MacBook Pro"];
    assert_eq!(rig.drawn(&all, cx).len(), 5);
    rig.fx.update(cx, |state, _, _| {
        state.remote.registry().remove(rig.mac).unwrap()
    });
    assert_eq!(rig.drawn(&all, cx), ["row-a", "row-b"]);
    let left = rig.fx.update(cx, |state, _, _| {
        state.projects.iter().any(|p| !p.row_order.is_empty())
    });
    assert!(!left, "and their places with them");
}

#[gpui::test]
fn a_dragged_order_is_kept(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a", "b"])], cx);
    rig.reports(vec![entry("x", "web"), entry("y", "web")], cx);
    let all = ["row-a", "row-b", "row-x", "row-y"];
    assert_eq!(rig.drawn(&all, cx), all);

    // With the mouse, as a person does: y onto a.
    {
        let mut vcx = VisualTestContext::from_window(rig.fx.window.into(), cx);
        let from = vcx.debug_bounds(this_draw("row-y")).unwrap().center();
        let to = vcx.debug_bounds(this_draw("row-a")).unwrap().center();
        let none = Modifiers::none();
        vcx.simulate_mouse_down(from, MouseButton::Left, none);
        vcx.simulate_mouse_move(
            from + gpui::point(gpui::px(0.), gpui::px(-8.)),
            MouseButton::Left,
            none,
        );
        vcx.simulate_mouse_move(to, MouseButton::Left, none);
        vcx.simulate_mouse_up(to, MouseButton::Left, none);
        vcx.run_until_parked();
    }
    assert_eq!(rig.drawn(&all, cx), ["row-y", "row-a", "row-b", "row-x"]);

    // This Mac's session among the other's, and the cursor stays on it.
    rig.fx.update(cx, |state, _, _| {
        state.active = Some(crate::actions::SessionCursor {
            project_idx: 0,
            session_idx: 0,
        })
    });
    rig.drop_row(local("a"), rig.remote("x"), cx);
    let moved = ["row-y", "row-b", "row-x", "row-a"];
    assert_eq!(rig.drawn(&all, cx), moved);
    let active = rig.fx.update(cx, |state, _, _| {
        state.active_session().map(|s| s.id.clone())
    });
    assert_eq!(active.as_deref(), Some("a"));

    // A new launch reads the same order back.
    let state = rig.fx.update(cx, |state, _, _| state.state_snapshot());
    let json = serde_json::to_string(&state).unwrap();
    let saved = serde_json::from_str::<PersistedState>(&json).unwrap();
    let saved = saved.project_row_order;
    assert_eq!(saved.len(), 1);
    rig.fx.update(cx, |state, _, _| {
        state.projects[0].row_order = RowOrder::from_saved(&saved[0].rows);
    });
    assert_eq!(rig.drawn(&all, cx), moved);
}

#[gpui::test]
fn a_place_outlives_a_restart_of_its_mac(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"])], cx);
    let sessions = || vec![entry("x", "web"), entry("y", "web")];
    rig.reports(sessions(), cx);
    rig.drop_row(rig.remote("y"), local("a"), cx);
    let all = ["row-a", "row-x", "row-y"];
    assert_eq!(rig.drawn(&all, cx), ["row-y", "row-a", "row-x"]);

    // It starts again and lists nothing until its windows have loaded.
    rig.reports(vec![], cx);
    assert_eq!(rig.drawn(&all, cx), ["row-a"]);
    rig.reports(sessions(), cx);
    assert_eq!(rig.drawn(&all, cx), ["row-y", "row-a", "row-x"]);

    // y really ends, and is forgotten after a minute.
    rig.reports(vec![entry("x", "web")], cx);
    rig.fx.update(cx, |state, _, _| {
        state.settle_remote_rows_at(Instant::now() + Duration::from_secs(61))
    });
    rig.reports(sessions(), cx);
    assert_eq!(rig.drawn(&all, cx), ["row-a", "row-x", "row-y"]);
}

#[gpui::test]
fn a_session_joins_the_group_of_the_same_name(cx: &mut TestAppContext) {
    let mut web = project("web", &["a", "b"]);
    web.sessions[1].group = web.intern_group("Review").unwrap();
    let rig = Rig::new(vec![web], cx);
    let mut x = entry("x", "web");
    x.group = Some("review".into());
    let mut z = entry("z", "web");
    z.group = Some("nightly".into());
    rig.reports(vec![z, x, entry("y", "web")], cx);
    let all = [
        "group-Review",
        "group-review",
        "group-nightly",
        "row-a",
        "row-b",
        "row-x",
        "row-y",
        "row-z",
    ];
    let grouped = [
        "row-a",
        "row-y",
        "group-Review",
        "row-b",
        "row-x",
        "group-nightly",
        "row-z",
    ];
    assert_eq!(rig.drawn(&all, cx), grouped);

    // Into another group: refused. Within its own: moved.
    rig.drop_row(rig.remote("x"), local("a"), cx);
    assert_eq!(rig.drawn(&all, cx), grouped);
    rig.drop_row(rig.remote("x"), local("b"), cx);
    assert_eq!(
        rig.drawn(&["row-b", "row-x"], cx),
        ["row-x", "row-b"],
        "within its group"
    );
    // This Mac's session may join a group only the other Mac has.
    rig.drop_row(local("a"), rig.remote("z"), cx);
    let group = rig
        .fx
        .update(cx, |state, _, _| state.group_of_row(0, &local("a")));
    assert_eq!(group.as_deref(), Some("nightly"));
}

#[gpui::test]
fn a_group_only_the_other_mac_has_folds_and_goes_with_its_last_session(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"])], cx);
    let mut x = entry("x", "web");
    x.group = Some("nightly".into());
    rig.reports(vec![x], cx);
    let all = ["row-a", "group-nightly", "row-x"];
    assert_eq!(rig.drawn(&all, cx), all);
    let fold = SidebarAction::ToggleGroupCollapsed {
        project_idx: 0,
        name: "nightly".into(),
    };
    rig.fx.dispatch(fold, cx);
    assert_eq!(rig.drawn(&all, cx), ["row-a", "group-nightly"]);
    rig.reports(vec![], cx);
    assert_eq!(rig.drawn(&all, cx), ["row-a"]);
}

#[gpui::test]
fn folding_filtering_and_active_only_cover_every_row(cx: &mut TestAppContext) {
    let mut web = project("web", &["a"]);
    web.id = "web-id".into();
    let rig = Rig::new(vec![web, project("api", &["b"])], cx);
    let mut resting = entry("y", "web");
    resting.status = FeedStatus::Suspended;
    rig.reports(vec![entry("x", "web"), resting], cx);
    let all = ["row-a", "row-x", "row-y", "row-b"];
    assert_eq!(rig.drawn(&all, cx), all);

    let filtered = |text: &str, cx: &mut TestAppContext| {
        rig.fx
            .update(cx, |state, _, _| state.sidebar_filter = text.into());
        rig.drawn(&all, cx)
    };
    assert_eq!(filtered("macbook", cx), ["row-x", "row-y"], "full name");
    assert_eq!(filtered("mb", cx), ["row-x", "row-y"], "letters");
    assert_eq!(filtered("session x", cx), ["row-x"]);
    assert_eq!(filtered("", cx), all);

    let hidden = |cx: &mut TestAppContext| {
        rig.fx.update(cx, |state, _, _| {
            let placement = state.remote_placement();
            crate::sidebar::render::active_only_hidden_counts(
                &state.projects,
                state.active,
                &placement,
                None,
            )
        })
    };
    rig.fx.update(cx, |state, _, _| {
        state.user_settings.sidebar_active_only = true
    });
    assert_eq!(rig.drawn(&all, cx), ["row-a", "row-x", "row-b"]);
    assert_eq!(hidden(cx), (1, 0), "and the hint counts it");
    rig.fx.update(cx, |state, _, _| {
        state.projects[0].sessions[0].status = SessionStatus::Suspended
    });
    assert_eq!(
        rig.drawn(&all, cx),
        ["row-x", "row-b"],
        "a live session on the other Mac keeps the project in view"
    );
    assert_eq!(hidden(cx), (2, 0));

    rig.fx.update(cx, |state, _, _| {
        state.user_settings.sidebar_active_only = false
    });
    rig.fx
        .dispatch(SidebarAction::ToggleProjectCollapsed("web-id".into()), cx);
    assert_eq!(rig.drawn(&all, cx), ["row-b"]);
    assert_eq!(rig.drawn(&["folded-3"], cx), ["folded-3"], "all three");
}

#[gpui::test]
fn sessions_that_need_you_come_first_wherever_they_run(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"])], cx);
    let mut x = entry("x", "web");
    x.status = FeedStatus::AwaitingInput;
    x.attention = Some(FeedAttention::Permission);
    rig.reports(vec![x], cx);
    for (promote, order) in [(true, ["row-x", "row-a"]), (false, ["row-a", "row-x"])] {
        rig.fx.update(cx, |state, _, _| {
            state.user_settings.promote_attention_sessions = promote
        });
        assert_eq!(rig.drawn(&["row-a", "row-x"], cx), order);
    }
}

#[gpui::test]
fn a_starting_session_is_drawn_last_in_its_project(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"]), project("api", &["b"])], cx);
    rig.reports(vec![entry("x", "web")], cx);
    rig.fx.update(cx, |state, _, _| {
        for (name, label) in [("web", "here"), ("docs", "elsewhere")] {
            let project = ProjectIdentity {
                name: name.into(),
                git_remote: None,
            };
            state.remote_ui.start(rig.mac, project, label.into());
        }
    });
    assert_eq!(
        rig.drawn(
            &[
                "row-a",
                "row-x",
                "Starting “here”…",
                "row-b",
                "machine-MacBook Pro",
                "Starting “elsewhere”…"
            ],
            cx
        ),
        [
            "row-a",
            "row-x",
            "Starting “here”…",
            "row-b",
            "machine-MacBook Pro",
            "Starting “elsewhere”…"
        ]
    );
}

/// Press `button` at `at`, as a person does.
fn press(rig: &Rig, at: gpui::Point<gpui::Pixels>, button: MouseButton, cx: &mut TestAppContext) {
    let mut vcx = VisualTestContext::from_window(rig.fx.window.into(), cx);
    vcx.simulate_mouse_down(at, button, Modifiers::none());
    vcx.simulate_mouse_up(at, button, Modifiers::none());
    vcx.run_until_parked();
}

/// Put the mouse over the row of session `id`, which shows its buttons.
fn hover(rig: &Rig, id: &str, cx: &mut TestAppContext) {
    let at = middle(rig, &format!("row-{id}"), cx);
    let mut vcx = VisualTestContext::from_window(rig.fx.window.into(), cx);
    vcx.simulate_mouse_move(at, None, Modifiers::none());
    vcx.run_until_parked();
}

/// The middle of the drawn row `name`.
fn middle(rig: &Rig, name: &str, cx: &mut TestAppContext) -> gpui::Point<gpui::Pixels> {
    assert_eq!(rig.drawn(&[name], cx), [name]);
    let mut vcx = VisualTestContext::from_window(rig.fx.window.into(), cx);
    vcx.debug_bounds(this_draw(name)).unwrap().center()
}

/// A press well clear of the sidebar and of any menu opened in it.
fn far_away(rig: &Rig, cx: &mut TestAppContext) -> gpui::Point<gpui::Pixels> {
    let size = rig.fx.update(cx, |_, window, _| window.viewport_size());
    gpui::point(size.width - gpui::px(20.), size.height - gpui::px(20.))
}

/// A Mac that lets this one manage its sessions, so their rows have a menu.
fn grant_control(rig: &Rig, cx: &mut TestAppContext) {
    let grant = crate::remote::peers::PeerPermissions {
        control: true,
        ..crate::remote::peers::PeerPermissions::NEW_PEER
    };
    rig.fx.update(cx, |state, _, _| {
        state.remote.hosts().set_grant(rig.mac, grant)
    });
}

/// The session whose remote menu is open.
fn remote_menu(rig: &Rig, cx: &mut TestAppContext) -> Option<String> {
    rig.fx.update(cx, |state, _, _| {
        let menu = state.remote_ui.menu.as_ref()?;
        Some(menu.key.session_id.clone())
    })
}

#[gpui::test]
fn clicking_away_closes_a_remote_sessions_menu(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"])], cx);
    rig.reports(vec![entry("x", "web"), entry("y", "web")], cx);
    grant_control(&rig, cx);
    let (x, y) = (middle(&rig, "row-x", cx), middle(&rig, "row-y", cx));
    let away = far_away(&rig, cx);

    for button in [MouseButton::Left, MouseButton::Right] {
        press(&rig, x, MouseButton::Right, cx);
        assert_eq!(remote_menu(&rig, cx), Some("x".into()));
        press(&rig, away, button, cx);
        assert_eq!(remote_menu(&rig, cx), None, "{button:?}");
    }

    // A press on the menu itself is not a press away.
    press(&rig, x, MouseButton::Right, cx);
    let inside = x + gpui::point(gpui::px(20.), gpui::px(12.));
    press(&rig, inside, MouseButton::Left, cx);
    assert_eq!(remote_menu(&rig, cx), Some("x".into()));
    press(&rig, away, MouseButton::Left, cx);

    // A right-click on another row moves the menu there. From the lower row,
    // because the menu opens downwards and covers what is below it.
    press(&rig, y, MouseButton::Right, cx);
    press(&rig, x, MouseButton::Right, cx);
    assert_eq!(remote_menu(&rig, cx), Some("x".into()));
}

#[gpui::test]
fn clicking_away_closes_the_menus_of_this_mac(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"])], cx);
    let row = middle(&rig, "row-a", cx);
    let away = far_away(&rig, cx);

    press(&rig, row, MouseButton::Right, cx);
    let open = |cx: &mut TestAppContext| {
        rig.fx.update(cx, |s, _, _| {
            (
                s.session_context_menu.is_some(),
                s.project_context_menu.is_some(),
                s.group_headers.context_menu.is_some(),
                s.reader.context_menu.is_some(),
            )
        })
    };
    assert_eq!(open(cx), (true, false, false, false));
    press(&rig, away, MouseButton::Left, cx);
    assert_eq!(open(cx), (false, false, false, false), "session");

    rig.fx.update(cx, |s, _, cx| {
        s.project_context_menu = Some((0, row));
        cx.notify();
    });
    cx.run_until_parked();
    press(&rig, away, MouseButton::Left, cx);
    assert_eq!(open(cx), (false, false, false, false), "project");

    rig.fx.update(cx, |s, _, cx| {
        s.group_headers.context_menu = Some((0, "g".into(), row));
        cx.notify();
    });
    cx.run_until_parked();
    press(&rig, away, MouseButton::Left, cx);
    assert_eq!(open(cx), (false, false, false, false), "group");

    // The Reader tab's file menu. Drawn once first, because the reader starts
    // over when the session it shows changes.
    rig.fx.update(cx, |s, _, cx| {
        s.active = Some(crate::actions::SessionCursor {
            project_idx: 0,
            session_idx: 0,
        });
        s.main_tab = crate::app_state::MainTab::Reader;
        cx.notify();
    });
    cx.run_until_parked();
    rig.fx.update(cx, |s, _, cx| {
        s.reader.context_menu = Some((PathBuf::from("/tmp/web/a.txt"), row));
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(open(cx), (false, false, false, true));
    press(&rig, away, MouseButton::Left, cx);
    assert_eq!(open(cx), (false, false, false, false), "reader");
}

/// The session whose row asks to confirm a discard.
fn asking(rig: &Rig, cx: &mut TestAppContext) -> Option<String> {
    rig.fx.update(cx, |state, _, _| {
        let key = state.remote_ui.confirming_discard.as_ref()?;
        Some(key.session_id.clone())
    })
}

/// The strip's buttons for session `id`, as they are named on screen.
fn strip(rig: &Rig, id: &str) -> [String; 2] {
    let mac = rig.mac.short();
    ["confirm", "cancel"].map(|b| format!("remote-discard-{mac}-{id}-{b}"))
}

#[gpui::test]
fn a_remote_row_discards_with_its_button_and_asks_first(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"])], cx);
    rig.reports(vec![entry("x", "web"), entry("y", "web")], cx);
    hover(&rig, "x", cx);
    assert_eq!(
        rig.drawn(&["row-x", "discard-x"], cx),
        ["row-x"],
        "no button without control"
    );
    grant_control(&rig, cx);
    let [confirm, cancel] = strip(&rig, "x");

    hover(&rig, "x", cx);
    let bin = middle(&rig, "discard-x", cx);
    press(&rig, bin, MouseButton::Left, cx);
    assert_eq!(asking(&rig, cx), Some("x".into()));
    let shown = rig
        .fx
        .update(cx, |s, _, _| s.remote_tabs.shown_key().is_some());
    assert!(!shown, "the button does not open the session as well");
    assert_eq!(
        rig.drawn(&["row-x", &confirm, "row-y"], cx),
        ["row-x", confirm.as_str(), "row-y"],
        "the question is under its own row"
    );

    let at = middle(&rig, &cancel, cx);
    press(&rig, at, MouseButton::Left, cx);
    assert_eq!(asking(&rig, cx), None);
    assert_eq!(rig.drawn(&[&confirm], cx), [] as [&str; 0]);
    let warning = |cx: &mut TestAppContext| rig.fx.update(cx, |s, _, _| s.pull_warning.clone());
    assert_eq!(warning(cx), None, "cancelling asks the other Mac nothing");

    hover(&rig, "x", cx);
    press(&rig, bin, MouseButton::Left, cx);
    let at = middle(&rig, &confirm, cx);
    press(&rig, at, MouseButton::Left, cx);
    assert_eq!(asking(&rig, cx), None);
    // No Mac is really there, so the request it sent comes back as a failure.
    let told = warning(cx).expect("the other Mac was asked");
    assert!(told.starts_with("MacBook Pro"), "{told}");
}

#[gpui::test]
fn the_menus_discard_asks_in_the_same_place(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"])], cx);
    rig.reports(vec![entry("x", "web")], cx);
    grant_control(&rig, cx);
    let x = middle(&rig, "row-x", cx);
    press(&rig, x, MouseButton::Right, cx);
    let item = middle(&rig, "remote-ctx-discard", cx);
    press(&rig, item, MouseButton::Left, cx);
    assert_eq!(remote_menu(&rig, cx), None);
    assert_eq!(asking(&rig, cx), Some("x".into()));
    let [confirm, _] = strip(&rig, "x");
    assert_eq!(rig.drawn(&[&confirm], cx), [confirm.as_str()]);

    // With control taken away there is nothing left to confirm.
    rig.fx.update(cx, |state, _, _| {
        let view_only = crate::remote::peers::PeerPermissions::NEW_PEER;
        state.remote.hosts().set_grant(rig.mac, view_only)
    });
    assert_eq!(rig.drawn(&[&confirm], cx), [] as [&str; 0]);
}

#[test]
fn the_discard_question_names_the_mac_and_never_a_workspace() {
    let asked = super::remote_rows::remote_discard_prompt("MacBook Pro");
    assert!(asked.contains("session folder on MacBook Pro"), "{asked}");
    assert!(!asked.to_lowercase().contains("workspace"), "{asked}");
}

#[gpui::test]
fn a_remote_row_suspends_with_its_button(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"])], cx);
    let mut asleep = entry("z", "web");
    asleep.status = FeedStatus::Suspended;
    rig.reports(vec![entry("x", "web"), asleep], cx);
    let of = |id: &str, cx: &mut TestAppContext| {
        hover(&rig, id, cx);
        let names = ["suspend", "discard"].map(|b| format!("{b}-{id}"));
        rig.drawn(&[&names[0], &names[1]], cx).len()
    };
    assert_eq!(of("x", cx), 0, "no buttons without control");
    grant_control(&rig, cx);
    assert_eq!(of("z", cx), 1, "it is suspended already");
    assert_eq!(of("x", cx), 2);

    let at = middle(&rig, "suspend-x", cx);
    press(&rig, at, MouseButton::Left, cx);
    let (told, tab) = rig.fx.update(cx, |s, _, _| {
        (s.pull_warning.take(), s.remote_tabs.shown_key().is_some())
    });
    // No Mac is really there, so the request it sent comes back as a failure.
    assert!(told.expect("asked").starts_with("MacBook Pro"));
    assert!(!tab, "the button does not open the session as well");
}

#[gpui::test]
fn opening_a_suspended_remote_session_asks_its_mac_to_resume_it(cx: &mut TestAppContext) {
    let rig = Rig::new(vec![project("web", &["a"])], cx);
    let mut asleep = entry("z", "web");
    asleep.status = FeedStatus::Suspended;
    rig.reports(vec![entry("x", "web"), asleep], cx);
    // Whether opening `id` asked the other Mac for anything: with no Mac
    // there, a request comes back as a failure.
    let asked = |id: &str, cx: &mut TestAppContext| {
        let open = crate::remote_tab::RemoteTabAction::Open {
            peer: rig.mac,
            session_id: id.into(),
        };
        rig.fx.dispatch(open, cx);
        cx.run_until_parked();
        rig.fx.update(cx, |s, _, _| {
            let shown = s.remote_tabs.shown_key().map(|k| k.session_id.clone());
            assert_eq!(shown.as_deref(), Some(id), "it opens either way");
            s.pull_warning.take().is_some()
        })
    };
    assert!(!asked("z", cx), "without control it only opens");
    grant_control(&rig, cx);
    assert!(!asked("x", cx), "one that is running only opens");
    assert!(asked("z", cx));
}
