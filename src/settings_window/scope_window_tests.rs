//! The scope control driven through a real Settings window (DEV-1512):
//! clicks on a project's rows land on the project, Reset gives the value
//! back, and a setting only Allele holds is locked with a way to it.
#![cfg(test)]

use std::path::PathBuf;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};

use super::{RowState, Target};
use crate::app_state::fixture::Fixture;
use crate::settings_window::{Section, SettingsWindowState};
use crate::workspace::resolve::Scope;
use crate::Project;

fn alpha() -> PathBuf {
    PathBuf::from("/tmp/alpha")
}

/// A window with no workspace (its projects are in settings.json), with
/// Settings opened on it and switched to the project `alpha`.
fn open_at_alpha(
    cx: &mut TestAppContext,
) -> (Fixture, Entity<SettingsWindowState>, &mut VisualTestContext) {
    let fixture = Fixture::with_projects(vec![Project::new("alpha".into(), alpha())], cx);
    let app = fixture.update(cx, |_, _, cx| cx.entity().downgrade());
    let (view, vcx) = cx.add_window_view(|_, cx| SettingsWindowState::new(cx, app));
    vcx.run_until_parked();
    let opened = vcx.update(|_, cx| view.read(cx).scope.scope());
    assert_eq!(
        opened,
        Scope::Allele,
        "a window with no workspace opens at Allele"
    );
    vcx.update(|_, cx| {
        view.update(cx, |this, cx| {
            this.set_target(
                Target::Project {
                    workspace: None,
                    path: alpha(),
                },
                cx,
            );
            this.select(Section::Sessions, cx);
        })
    });
    vcx.run_until_parked();
    (fixture, view, vcx)
}

fn state(
    view: &Entity<SettingsWindowState>,
    vcx: &mut VisualTestContext,
    key: &str,
    allele_only_pane: bool,
) -> Option<RowState> {
    vcx.update(|_, cx| {
        let this = view.read(cx);
        this.scope
            .view(view.downgrade())
            .state(Some(key), allele_only_pane)
    })
}

fn click(vcx: &mut VisualTestContext, id: &'static str) {
    let at = vcx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} is drawn"));
    vcx.simulate_click(at.center(), Modifiers::none());
    vcx.run_until_parked();
}

fn project_pull(fixture: &Fixture, vcx: &mut VisualTestContext) -> Option<bool> {
    fixture.update(vcx, |s, _, _| {
        s.projects[0].settings.git_pull_before_new_session
    })
}

#[gpui::test]
fn the_window_shows_the_project_it_was_switched_to(cx: &mut TestAppContext) {
    let (_fixture, view, vcx) = open_at_alpha(cx);
    let (scope, name, title) = vcx.update(|_, cx| {
        let this = view.read(cx);
        (
            this.scope.scope(),
            this.scope.name(Scope::Project),
            this.title(),
        )
    });
    assert_eq!(scope, Scope::Project);
    assert_eq!(name, "alpha");
    assert!(title.contains("alpha"), "{title}");
    assert!(vcx.debug_bounds("scope-project").is_some());
}

#[gpui::test]
fn a_change_at_project_scope_is_saved_on_the_project(cx: &mut TestAppContext) {
    let (fixture, view, vcx) = open_at_alpha(cx);
    let allele = fixture.update(vcx, |s, _, _| s.user_settings.git_pull_before_new_session);
    assert_eq!(
        state(&view, vcx, "git_pull_before_new_session", false),
        Some(RowState::Inherited {
            from: "Allele".into()
        })
    );

    click(vcx, "pull-before-creating");

    assert_eq!(project_pull(&fixture, vcx), Some(!allele));
    let after = fixture.update(vcx, |s, _, _| s.user_settings.git_pull_before_new_session);
    assert_eq!(after, allele, "Allele's value is untouched");
    let chip = state(&view, vcx, "git_pull_before_new_session", false).map(|s| s.chip_text());
    let was = if allele { "On" } else { "Off" };
    assert_eq!(chip, Some(format!("Overrides Allele: {was}")));
    // The nav counts it.
    let here = vcx.update(|_, cx| view.read(cx).scope.set_here(Section::Sessions));
    assert_eq!(here, 1);
}

#[gpui::test]
fn reset_gives_back_the_inherited_value(cx: &mut TestAppContext) {
    let (fixture, view, vcx) = open_at_alpha(cx);
    click(vcx, "pull-before-creating");
    assert!(project_pull(&fixture, vcx).is_some());

    click(vcx, "pull-before-creating-reset");

    assert_eq!(project_pull(&fixture, vcx), None);
    assert_eq!(
        state(&view, vcx, "git_pull_before_new_session", false).map(|s| s.chip_text()),
        Some("From Allele".to_string())
    );
    let here = vcx.update(|_, cx| view.read(cx).scope.set_here(Section::Sessions));
    assert_eq!(here, 0);
}

/// Whether the pane keeps row `id` of `section`, drawn under the window's
/// scope. (GPUI's debug bounds outlive a frame, so they cannot show a row
/// going away.)
fn kept(
    view: &Entity<SettingsWindowState>,
    vcx: &mut VisualTestContext,
    section: Section,
    id: &str,
) -> bool {
    vcx.update(|_, cx| {
        view.update(cx, |this, cx| {
            let scope = this.scope.view(cx.entity().downgrade());
            crate::settings_window::row::with_scope(scope, || {
                this.setting_row(section, id, cx)
                    .is_some_and(|row| row.shown())
            })
        })
    })
}

#[gpui::test]
fn show_only_overrides_hides_inherited_rows(cx: &mut TestAppContext) {
    let (_fixture, view, vcx) = open_at_alpha(cx);
    click(vcx, "pull-before-creating");
    assert!(kept(&view, vcx, Section::Sessions, "rest-after"));

    click(vcx, "show-only-overrides");

    let only = vcx.update(|_, cx| view.read(cx).scope.only_overrides);
    assert!(only, "the switch turned it on");
    assert!(
        !kept(&view, vcx, Section::Sessions, "rest-after"),
        "inherited row hidden"
    );
    assert!(
        kept(&view, vcx, Section::Sessions, "pull-before-creating"),
        "own row kept"
    );
}

#[gpui::test]
fn an_allele_only_row_is_locked_with_a_way_to_allele(cx: &mut TestAppContext) {
    // Keep awake is about this Mac, in a pane a project otherwise sets.
    let (_fixture, view, vcx) = open_at_alpha(cx);
    assert_eq!(
        state(&view, vcx, "keep_awake_while_working", false).map(|s| s.chip_text()),
        Some("Allele only".to_string())
    );

    click(vcx, "keep-awake-open");

    let scope = vcx.update(|_, cx| view.read(cx).scope.scope());
    assert_eq!(scope, Scope::Allele);
}

#[gpui::test]
fn the_project_page_lists_its_own_settings(cx: &mut TestAppContext) {
    let (_fixture, view, vcx) = open_at_alpha(cx);
    vcx.update(|_, cx| view.update(cx, |this, cx| this.select(Section::ProjectScope, cx)));
    vcx.run_until_parked();
    for id in [
        "row-default-remote",
        "row-pull-before-creating",
        "row-default-agent",
        "row-alert-own-sessions",
        "row-alert-dispatched-sessions",
        "row-notifications-enabled",
        "row-project-startup",
        "row-project-terminals",
        "row-project-env",
        "row-project-path",
    ] {
        assert!(vcx.debug_bounds(id).is_some(), "{id} on the project page");
    }
}

/// A window showing the workspace LightHouse, saved under a scratch folder,
/// with Settings opened on it.
fn open_in_workspace(
    cx: &mut TestAppContext,
) -> (
    Fixture,
    Entity<SettingsWindowState>,
    &mut VisualTestContext,
    PathBuf,
) {
    let dir = std::env::temp_dir().join(format!(
        "allele-scope-window-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).ok();
    let file = dir.join("workspace.toml");
    let workspace = crate::workspace::Workspace::new("LightHouse");
    let fixture = Fixture::new(cx);
    fixture.update(cx, |state, _, _| {
        state.workspace = Some(crate::open_workspace::OpenWorkspace {
            file: file.clone(),
            workspace,
        });
    });
    let app = fixture.update(cx, |_, _, cx| cx.entity().downgrade());
    let (view, vcx) = cx.add_window_view(|_, cx| SettingsWindowState::new(cx, app));
    vcx.run_until_parked();
    (fixture, view, vcx, file)
}

#[gpui::test]
fn settings_opens_at_the_windows_workspace(cx: &mut TestAppContext) {
    let (_fixture, view, vcx, file) = open_in_workspace(cx);
    let target = vcx.update(|_, cx| view.read(cx).scope.target.clone());
    assert_eq!(target, Target::Workspace(file.clone()));

    // Moved to Allele, ⌘, brings it back to the workspace.
    vcx.update(|_, cx| view.update(cx, |this, cx| this.set_target(Target::Allele, cx)));
    vcx.update(|_, cx| view.update(cx, |this, cx| this.show_own_workspace(cx)));
    let target = vcx.update(|_, cx| view.read(cx).scope.target.clone());
    assert_eq!(target, Target::Workspace(file));
    let name = vcx.update(|_, cx| view.read(cx).scope.name(Scope::Workspace));
    assert_eq!(name, "LightHouse");
}

#[gpui::test]
fn a_change_at_workspace_scope_is_saved_in_the_workspace(cx: &mut TestAppContext) {
    let (fixture, view, vcx, file) = open_in_workspace(cx);
    vcx.update(|_, cx| view.update(cx, |this, cx| this.select(Section::Sessions, cx)));
    vcx.run_until_parked();
    let allele = fixture.update(vcx, |s, _, _| s.user_settings.git_pull_before_new_session);

    click(vcx, "pull-before-creating");

    let saved = fixture.update(vcx, |s, _, _| {
        s.workspace
            .as_ref()
            .and_then(|w| w.workspace.settings.get("git_pull_before_new_session"))
            .and_then(toml::Value::as_bool)
    });
    assert_eq!(saved, Some(!allele), "written into the open workspace");
    let after = fixture.update(vcx, |s, _, _| s.user_settings.git_pull_before_new_session);
    assert_eq!(after, allele, "Allele's value is untouched");
    let chip = state(&view, vcx, "git_pull_before_new_session", false).map(|s| s.chip_text());
    let was = if allele { "On" } else { "Off" };
    assert_eq!(chip, Some(format!("Overrides Allele: {was}")));
    std::fs::remove_dir_all(file.parent().unwrap_or(&file)).ok();
}

#[gpui::test]
fn an_expanded_row_shows_its_chain_and_goes_to_a_step(cx: &mut TestAppContext) {
    let (_fixture, view, vcx) = open_at_alpha(cx);
    vcx.update(|_, cx| {
        view.update(cx, |this, cx| {
            this.toggle_expanded("pull-before-creating".into(), cx)
        })
    });
    vcx.run_until_parked();
    // Allele's step (scope 0) and this project's (scope 2).
    assert!(vcx.debug_bounds("pull-before-creating-chain-2").is_some());

    click(vcx, "pull-before-creating-chain-0");

    let scope = vcx.update(|_, cx| view.read(cx).scope.scope());
    assert_eq!(scope, Scope::Allele, "go there › opens Allele");
}

#[gpui::test]
fn a_closed_workspace_is_edited_in_its_file(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("allele-scope-closed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok();
    let file = dir.join("workspace.toml");
    crate::workspace::Workspace::new("Closed")
        .save_to(&file)
        .expect("scratch workspace saved");
    let fixture = Fixture::new(cx);
    let app = fixture.update(cx, |_, _, cx| cx.entity().downgrade());

    let edit = super::Edit {
        key: "rest_after_hours".into(),
        value: Some(serde_json::json!(6)),
    };
    let written = cx.update(|cx| super::write(&Target::Workspace(file.clone()), &[edit], &app, cx));

    assert_eq!(written, Ok(()));
    let saved = crate::workspace::Workspace::load(&file).expect("reloads");
    assert_eq!(
        saved
            .settings
            .get("rest_after_hours")
            .and_then(toml::Value::as_integer),
        Some(6)
    );
    let allele = fixture.update(cx, |s, _, _| s.user_settings.rest_after_hours);
    assert_ne!(allele, 6, "settings.json is untouched");
    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn a_project_that_goes_takes_its_page_with_it(cx: &mut TestAppContext) {
    let (fixture, view, vcx) = open_at_alpha(cx);
    vcx.update(|_, cx| view.update(cx, |this, cx| this.select(Section::ProjectScope, cx)));
    fixture.update(vcx, |s, _, _| s.projects.clear());

    vcx.update(|_, cx| view.update(cx, |this, cx| this.reload_from_app(cx)));

    let (scope, selected) =
        vcx.update(|_, cx| (view.read(cx).scope.scope(), view.read(cx).selected));
    assert_eq!(scope, Scope::Allele);
    assert_eq!(selected, Section::Projects);
}

/// DEV-1817: which sessions alert you is chosen per workspace, and the row
/// says what it overrides.
#[gpui::test]
fn dispatched_sessions_can_be_silenced_for_one_workspace(cx: &mut TestAppContext) {
    let (fixture, view, vcx, file) = open_in_workspace(cx);
    vcx.update(|_, cx| view.update(cx, |this, cx| this.select(Section::Alerts, cx)));
    vcx.run_until_parked();

    // Everything, Needs an answer, Nothing.
    click(vcx, "alert-dispatched-sessions-2");

    let (saved, allele) = fixture.update(vcx, |s, _, _| {
        let open = s.workspace.as_ref().map(|w| w.workspace.settings.clone());
        (open, s.user_settings.alert_dispatched_sessions)
    });
    let saved = saved.expect("a workspace window");
    assert_eq!(saved.len(), 1, "only the key that changed: {saved:?}");
    assert_eq!(saved["alert_dispatched_sessions"].as_str(), Some("nothing"));
    assert_eq!(allele, crate::settings::AlertLevel::NeedsAnswer);
    let chip = state(&view, vcx, "alert_dispatched_sessions", false).map(|s| s.chip_text());
    assert_eq!(chip.as_deref(), Some("Overrides Allele: Needs an answer"));

    click(vcx, "alert-dispatched-sessions-reset");
    let left = fixture.update(vcx, |s, _, _| {
        s.workspace.as_ref().map(|w| w.workspace.settings.len())
    });
    assert_eq!(left, Some(0));
    std::fs::remove_dir_all(file.parent().unwrap_or(&file)).ok();
}
