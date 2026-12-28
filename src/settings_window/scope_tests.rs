//! What a row says at each scope, and what an edit writes (DEV-1512).
#![cfg(test)]

use std::path::PathBuf;

use serde_json::{json, Value};

use super::{
    action_leaves, apply, apply_legacy, chain, describe, edit_workspace, edits_for, row_state,
    Catalog, Edit, Impact, KnownWorkspace, Lock, RowState, Target,
};
use crate::settings::{AlertSettings, ProjectSettings, Settings};
use crate::workspace::resolve::{Resolution, Scope};
use crate::workspace::Workspace;
use crate::SettingsAction;

fn lh() -> Workspace {
    toml::from_str(
        r#"
name = "LightHouse"

[settings]
rest_after_hours = 2
session_cleanup_paths = ["node_modules", "storage/cache"]

[[project]]
path = "/src/api"
[project.settings]
remote = "upstream"
startup = "scripts/setup.sh"
session_cleanup_paths = ["public/build"]

[[project]]
path = "/src/web"
"#,
    )
    .unwrap()
}

fn allele() -> Settings {
    Settings {
        rest_after_hours: 24,
        git_pull_before_new_session: true,
        session_cleanup_paths: (1..=7).map(|i| format!("allele-{i}")).collect(),
        ..Settings::default()
    }
}

fn name(scope: Scope) -> String {
    match scope {
        Scope::Allele => "Allele".into(),
        Scope::Workspace => "LightHouse".into(),
        Scope::Project => "api".into(),
        Scope::Repo => "allele.json".into(),
    }
}

fn at_workspace() -> Resolution {
    Resolution::new(&allele()).with_workspace(&lh())
}

fn at_project(repo: Option<Value>) -> Resolution {
    let ws = lh();
    let r = Resolution::new(&allele())
        .with_workspace(&ws)
        .with_entry(ws.entry(&PathBuf::from("/src/api")).unwrap());
    match repo {
        Some(json) => r.with_repo(&json),
        None => r,
    }
}

fn state(res: &Resolution, scope: Scope, key: &str) -> RowState {
    row_state(res, scope, false, Some(key), false, &name).unwrap()
}

#[test]
fn allele_scope_has_no_scope_state() {
    let res = Resolution::new(&allele());
    assert_eq!(
        row_state(
            &res,
            Scope::Allele,
            false,
            Some("rest_after_hours"),
            false,
            &name
        ),
        None
    );
}

#[test]
fn an_inherited_row_names_the_scope_it_comes_from() {
    let res = at_workspace();
    let s = state(&res, Scope::Workspace, "git_pull_before_new_session");
    assert_eq!(s.chip_text(), "From Allele");
    assert!(!s.is_own());
    // At project scope, the workspace's value is the nearest one.
    let s = state(&at_project(None), Scope::Project, "rest_after_hours");
    assert_eq!(s.chip_text(), "From LightHouse");
}

#[test]
fn an_override_names_the_value_it_replaces() {
    let s = state(&at_workspace(), Scope::Workspace, "rest_after_hours");
    assert_eq!(s.chip_text(), "Overrides Allele: 24 hours");
    assert!(s.is_own());
}

#[test]
fn the_project_remote_overrides_allele_detect() {
    // `git_remote` is spelled `remote` in a project entry.
    let s = state(&at_project(None), Scope::Project, "git_remote");
    assert_eq!(s.chip_text(), "Overrides Allele: Detect");
}

#[test]
fn a_project_only_value_with_nothing_above_is_set_here() {
    let s = state(&at_project(None), Scope::Project, "startup");
    assert_eq!(s.chip_text(), "Set here");
    let s = state(&at_project(None), Scope::Project, "shutdown");
    assert_eq!(s, RowState::NotSet);
}

#[test]
fn an_allele_json_value_is_from_the_repo_and_locked() {
    let res = at_project(Some(json!({ "startup": "bin/boot" })));
    let s = state(&res, Scope::Project, "startup");
    assert_eq!(s, RowState::FromRepo);
    assert_eq!(s.chip_text(), "From allele.json");
    assert!(s.is_locked());
    assert!(!s.is_own());
}

#[test]
fn cleanup_paths_say_what_they_add() {
    let s = state(&at_workspace(), Scope::Workspace, "session_cleanup_paths");
    assert_eq!(s.chip_text(), "Adds 2 to Allele's 7");
    let s = state(&at_project(None), Scope::Project, "session_cleanup_paths");
    assert_eq!(s.chip_text(), "Adds 1 to 9 above");
    // A workspace with none of its own inherits.
    let res = Resolution::new(&allele()).with_workspace(&Workspace::new("Empty"));
    let s = state(&res, Scope::Workspace, "session_cleanup_paths");
    assert_eq!(s.chip_text(), "From Allele");
}

#[test]
fn allele_only_settings_are_locked_below_allele() {
    for key in [
        "keep_awake_while_working",
        "usage_counting_enabled",
        "discard_cleans_up",
        "build_folder_places",
        "agents",
        "remote.machine_name",
        "sync.bucket",
        "browser_integration_enabled",
    ] {
        let s = state(&at_workspace(), Scope::Workspace, key);
        assert_eq!(s, RowState::Locked(Lock::AlleleOnly), "{key}");
        assert_eq!(s.chip_text(), "Allele only");
    }
    // The default agent is overridable; the list is not.
    assert!(!state(&at_workspace(), Scope::Workspace, "default_agent").is_locked());
}

#[test]
fn a_row_without_a_key_is_locked_only_in_a_this_mac_pane() {
    let res = at_workspace();
    assert_eq!(
        row_state(&res, Scope::Workspace, false, None, true, &name),
        Some(RowState::Locked(Lock::AlleleOnly))
    );
    assert_eq!(
        row_state(&res, Scope::Workspace, false, None, false, &name),
        None
    );
}

#[test]
fn window_settings_belong_to_the_workspace_not_a_project() {
    assert!(!state(&at_workspace(), Scope::Workspace, "font_size").is_locked());
    assert_eq!(
        state(&at_project(None), Scope::Project, "font_size"),
        RowState::Locked(Lock::WorkspaceOnly)
    );
}

#[test]
fn a_settings_json_project_can_set_only_project_fields() {
    let res = Resolution::new(&allele()).with_project(&ProjectSettings::default());
    let s = row_state(
        &res,
        Scope::Project,
        true,
        Some("naming.mode"),
        false,
        &name,
    );
    assert_eq!(s, Some(RowState::Locked(Lock::NotHere)));
    let s = row_state(
        &res,
        Scope::Project,
        true,
        Some("rest_after_hours"),
        false,
        &name,
    );
    assert_eq!(s.unwrap().chip_text(), "From Allele");
}

#[test]
fn a_dotted_key_reads_one_field_of_a_table() {
    let mut ws = lh();
    let mut naming = toml::Table::new();
    naming.insert("mode".into(), "legacy".into());
    ws.settings
        .insert("naming".into(), toml::Value::Table(naming));
    let res = Resolution::new(&allele()).with_workspace(&ws);
    assert_eq!(
        state(&res, Scope::Workspace, "naming.mode").chip_text(),
        "Overrides Allele: Auto"
    );
    assert_eq!(
        state(&res, Scope::Workspace, "naming.claude.model").chip_text(),
        "From Allele"
    );
    let links = chain(&res, "naming.mode");
    assert_eq!(links[1].value, Some(json!("legacy")));
}

#[test]
fn values_read_as_people_say_them() {
    assert_eq!(describe("rest_after_hours", Some(&json!(24))), "24 hours");
    assert_eq!(
        describe("archive_retention_days", Some(&json!(14))),
        "14 days"
    );
    assert_eq!(
        describe("drawer_park_idle_mins", Some(&json!(60))),
        "1 hour"
    );
    assert_eq!(
        describe("git_pull_before_new_session", Some(&json!(false))),
        "Off"
    );
    assert_eq!(describe("git_remote", Some(&Value::Null)), "Detect");
    assert_eq!(describe("font_size", Some(&json!(13.0))), "13.0 pt");
    assert_eq!(
        describe("env", Some(&json!({"A": "1", "B": "2"}))),
        "2 variables"
    );
}

#[test]
fn an_alerts_edit_writes_only_the_alert_that_changed() {
    let res = at_workspace();
    let mut alerts = AlertSettings::from_settings(&allele());
    alerts.notifications_enabled = !alerts.notifications_enabled;
    let edits = edits_for(
        &res,
        Scope::Workspace,
        action_leaves(&SettingsAction::UpdateAlerts(alerts.clone())),
    );
    assert_eq!(
        edits,
        [Edit {
            key: "notifications_enabled".into(),
            value: Some(alerts.notifications_enabled.into()),
        }]
    );
}

#[test]
fn a_naming_edit_writes_only_the_field_that_changed() {
    let res = at_workspace();
    let mut config = allele().naming;
    config.mode = crate::naming::NamingMode::Legacy;
    let edits = edits_for(
        &res,
        Scope::Workspace,
        action_leaves(&SettingsAction::UpdateNamingConfig(config)),
    );
    assert_eq!(edits.len(), 1, "{edits:?}");
    assert_eq!(edits[0].key, "naming.mode");
}

#[test]
fn machine_settings_have_no_effect_below_allele() {
    let leaves = action_leaves(&SettingsAction::UpdateKeepAwake(false));
    assert!(leaves.is_empty());
    let leaves = action_leaves(&SettingsAction::UpdateAgents {
        agents: Vec::new(),
        default_agent: Some("opencode".into()),
    });
    assert_eq!(leaves, [("default_agent".to_string(), json!("opencode"))]);
}

#[test]
fn a_blank_value_removes_the_key_so_the_scope_inherits() {
    let res = at_project(None);
    let edits = edits_for(
        &res,
        Scope::Project,
        action_leaves(&SettingsAction::UpdateRepoDefaults {
            remote: None,
            base_branch: None,
        }),
    );
    assert_eq!(edits, [Edit::remove("git_remote")]);
}

#[test]
fn cleanup_paths_keep_only_this_scopes_own_entries() {
    let res = at_workspace();
    let mut shown: Vec<String> = allele().session_cleanup_paths;
    shown.extend(["node_modules".into(), "storage/cache".into(), "tmp/".into()]);
    let edits = edits_for(
        &res,
        Scope::Workspace,
        action_leaves(&SettingsAction::UpdateCleanupPaths(shown)),
    );
    assert_eq!(
        edits,
        [Edit {
            key: "session_cleanup_paths".into(),
            value: Some(json!(["node_modules", "storage/cache", "tmp"])),
        }]
    );
    // Removing the last own entry removes the key.
    let edits = edits_for(
        &res,
        Scope::Workspace,
        action_leaves(&SettingsAction::UpdateCleanupPaths(vec![])),
    );
    assert_eq!(edits, [Edit::remove("session_cleanup_paths")]);
}

#[test]
fn applying_sets_and_prunes_fields_of_a_table() {
    let mut table = toml::Table::new();
    let set = Edit {
        key: "naming.claude.model".into(),
        value: Some(json!("haiku")),
    };
    apply(&mut table, Scope::Workspace, &set).unwrap();
    assert_eq!(table["naming"]["claude"]["model"].as_str(), Some("haiku"));
    apply(
        &mut table,
        Scope::Workspace,
        &Edit::remove("naming.claude.model"),
    )
    .unwrap();
    assert!(table.is_empty(), "an emptied table goes: {table:?}");
    // Removing what is not there changes nothing.
    apply(&mut table, Scope::Workspace, &Edit::remove("naming.mode")).unwrap();
    assert!(table.is_empty());
}

#[test]
fn a_project_entry_spells_the_remote_as_its_own_field() {
    let mut table = toml::Table::new();
    let edit = Edit {
        key: "git_remote".into(),
        value: Some(json!("fork")),
    };
    apply(&mut table, Scope::Project, &edit).unwrap();
    assert_eq!(table["remote"].as_str(), Some("fork"));
    assert!(!table.contains_key("git_remote"));
}

#[test]
fn editing_a_workspace_touches_only_its_own_table() {
    let mut ws = lh();
    let target = Target::Project {
        workspace: Some(PathBuf::from("/w/lh/workspace.toml")),
        path: PathBuf::from("/src/web"),
    };
    let edit = Edit {
        key: "rest_after_hours".into(),
        value: Some(json!(8)),
    };
    edit_workspace(&mut ws, &target, std::slice::from_ref(&edit)).unwrap();
    assert_eq!(
        ws.projects[1].settings["rest_after_hours"].as_integer(),
        Some(8)
    );
    assert_eq!(ws.settings["rest_after_hours"].as_integer(), Some(2));
    edit_workspace(
        &mut ws,
        &Target::Workspace(PathBuf::from("/w/lh/workspace.toml")),
        &[Edit::remove("rest_after_hours")],
    )
    .unwrap();
    assert!(!ws.settings.contains_key("rest_after_hours"));
}

#[test]
fn a_settings_json_project_keeps_only_project_fields() {
    let mut settings = ProjectSettings::default();
    apply_legacy(
        &mut settings,
        &[
            Edit {
                key: "rest_after_hours".into(),
                value: Some(json!(4)),
            },
            Edit {
                key: "naming.mode".into(),
                value: Some(json!("legacy")),
            },
        ],
    );
    assert_eq!(settings.rest_after_hours, Some(4));
    apply_legacy(&mut settings, &[Edit::remove("rest_after_hours")]);
    assert_eq!(settings.rest_after_hours, None);
}

fn catalog() -> Catalog {
    let mut other: Workspace = toml::from_str(
        "name = \"Deverge\"\n[[project]]\npath = \"/src/allele\"\n[project.settings]\nrest_after_hours = 8\n[[project]]\npath = \"/src/x\"\n",
    )
    .unwrap();
    other
        .projects
        .push(crate::workspace::ProjectEntry::new("/src/y"));
    Catalog {
        workspaces: vec![
            KnownWorkspace {
                file: PathBuf::from("/w/lh/workspace.toml"),
                workspace: lh(),
                open: false,
            },
            KnownWorkspace {
                file: PathBuf::from("/w/deverge/workspace.toml"),
                workspace: other,
                open: false,
            },
        ],
        ..Catalog::default()
    }
}

#[test]
fn allele_says_who_follows_and_who_overrides() {
    let impact = catalog().impacts(["rest_after_hours"]);
    let impact = &impact["rest_after_hours"];
    assert_eq!(impact.projects, 5);
    assert_eq!(impact.following, 2, "/src/x and /src/y");
    assert_eq!(impact.workspaces, ["LightHouse"]);
    assert_eq!(impact.overriding_projects, ["Deverge \u{203a} allele"]);
    assert_eq!(
        impact.line(false).as_deref(),
        Some("2 of 5 projects use this. 1 workspace and 1 project override it.")
    );
    assert_eq!(Impact::default().line(false), None);
}

#[test]
fn the_catalog_names_each_scope_and_lists_projects() {
    let c = catalog();
    let target = Target::Project {
        workspace: Some(PathBuf::from("/w/lh/workspace.toml")),
        path: PathBuf::from("/src/api"),
    };
    assert_eq!(c.name(&target, Scope::Workspace), "LightHouse");
    assert_eq!(c.name(&target, Scope::Project), "api");
    assert!(c.holds(&target));
    let names: Vec<String> = c
        .projects_in(Some(&PathBuf::from("/w/lh/workspace.toml")))
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(names, ["api", "web"]);
    assert!(!c.holds(&Target::Workspace(PathBuf::from("/w/gone/workspace.toml"))));
}
