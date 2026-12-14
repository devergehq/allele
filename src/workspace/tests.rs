#![cfg(test)]

use super::*;
use tempfile::TempDir;

/// The ticket's example file, verbatim in shape.
const EXAMPLE: &str = r#"
name   = "PropertyNow"
colour = "blue"

[settings]
git_pull_before_new_session = false
rest_after_hours = 2

[[project]]
path = "/Users/me/Sites/propertynow-api"
[project.settings]
remote = "upstream"

[[project]]
path = "/Users/me/Sites/shared-libs"
"#;

fn example() -> Workspace {
    Workspace::from_toml(Path::new("example.toml"), EXAMPLE).expect("the example parses")
}

#[test]
fn the_ticket_example_parses_into_the_model() {
    let ws = example();
    assert_eq!(ws.name, "PropertyNow");
    assert_eq!(ws.colour.as_deref(), Some("blue"));
    assert_eq!(
        ws.settings.get("rest_after_hours"),
        Some(&toml::Value::Integer(2))
    );
    assert_eq!(ws.projects.len(), 2);
    assert_eq!(
        ws.projects[0].path,
        PathBuf::from("/Users/me/Sites/propertynow-api")
    );
    assert_eq!(
        ws.projects[0].project_settings().remote.as_deref(),
        Some("upstream")
    );
    assert!(ws.projects[1].settings.is_empty());
    assert!(ws.check().is_empty(), "{:?}", ws.check());
}

#[test]
fn a_workspace_file_round_trips_load_save_load() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("propertynow").join(FILE_NAME);
    let first = example();
    first.save_to(&path).expect("save");
    let second = Workspace::load(&path).expect("load");
    assert_eq!(first, second);
    // And again: saving what was loaded writes the same file.
    let text = std::fs::read_to_string(&path).expect("read");
    second.save_to(&path).expect("save again");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), text);
}

#[test]
fn the_saved_file_keeps_the_documented_layout() {
    let text = example().to_toml().expect("serialise");
    let name = text.find("name = ").expect("name");
    let settings = text.find("[settings]").expect("[settings]");
    let project = text.find("[[project]]").expect("[[project]]");
    let entry_settings = text.find("[project.settings]").expect("[project.settings]");
    assert!(name < settings && settings < project && project < entry_settings);
    // An entry that sets nothing writes no empty table.
    assert_eq!(text.matches("[project.settings]").count(), 1);
}

#[test]
fn keys_this_build_does_not_know_survive_a_save() {
    let mut ws = example();
    ws.settings
        .insert("from_a_newer_allele".into(), toml::Value::Boolean(true));
    ws.projects[0]
        .settings
        .insert("rest_after_hours".into(), toml::Value::String("bad".into()));
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join(FILE_NAME);
    ws.save_to(&path).expect("save");
    let back = Workspace::load(&path).expect("load");
    assert_eq!(back, ws);
    // Kept, but reported.
    let problems = back.check();
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems[0].contains("from_a_newer_allele"));
    assert!(problems[1].contains("rest_after_hours"));
}

#[test]
fn one_project_in_two_workspaces_keeps_two_sets_of_settings() {
    let path = PathBuf::from("/Users/me/Sites/shared-libs");
    let mut pn = Workspace::new("PropertyNow");
    let mut dv = Workspace::new("Deverge");
    let mut pn_entry = ProjectEntry::new(&path);
    pn_entry.set_project_settings(&ProjectSettings {
        default_branch: Some("main".into()),
        ..Default::default()
    });
    let mut dv_entry = ProjectEntry::new(&path);
    dv_entry.set_project_settings(&ProjectSettings {
        default_branch: Some("develop".into()),
        ..Default::default()
    });
    pn.projects.push(pn_entry);
    dv.projects.push(dv_entry);

    let dir = TempDir::new().expect("tempdir");
    pn.save_in(dir.path()).expect("save pn");
    dv.save_in(dir.path()).expect("save dv");

    let loaded = load_all(dir.path());
    assert!(loaded.problems.is_empty());
    let base = |name: &str| {
        let w = loaded
            .workspaces
            .iter()
            .find(|w| w.workspace.name == name)
            .expect("loaded");
        w.workspace
            .entry(&path)
            .expect("lists the project")
            .project_settings()
            .default_branch
    };
    assert_eq!(base("PropertyNow").as_deref(), Some("main"));
    assert_eq!(base("Deverge").as_deref(), Some("develop"));
}

#[test]
fn changing_an_entry_in_one_workspace_leaves_the_other_untouched() {
    let path = PathBuf::from("/Users/me/Sites/shared-libs");
    let dir = TempDir::new().expect("tempdir");
    let mut pn = Workspace::new("PropertyNow");
    pn.projects.push(ProjectEntry::new(&path));
    let mut dv = Workspace::new("Deverge");
    let mut entry = ProjectEntry::new(&path);
    entry.set_project_settings(&ProjectSettings {
        remote: Some("origin".into()),
        ..Default::default()
    });
    dv.projects.push(entry);
    pn.save_in(dir.path()).expect("save pn");
    let dv_path = dv.save_in(dir.path()).expect("save dv");
    let dv_before = std::fs::read(&dv_path).expect("read dv");

    let pn_entry = pn.entry_mut(&path).expect("entry");
    let mut s = pn_entry.project_settings();
    s.remote = Some("upstream".into());
    s.rest_after_hours = Some(3);
    pn_entry.set_project_settings(&s);
    let pn_path = pn.save_in(dir.path()).expect("save pn again");

    assert_eq!(std::fs::read(&dv_path).expect("read dv"), dv_before);
    let dv_back = Workspace::load(&dv_path).expect("load dv");
    assert_eq!(
        dv_back
            .entry(&path)
            .expect("entry")
            .project_settings()
            .remote
            .as_deref(),
        Some("origin")
    );
    let pn_back = Workspace::load(&pn_path).expect("load pn");
    let pn_settings = pn_back.entry(&path).expect("entry").project_settings();
    assert_eq!(pn_settings.remote.as_deref(), Some("upstream"));
    assert_eq!(pn_settings.rest_after_hours, Some(3));
}

#[test]
fn set_project_settings_clears_unset_fields_and_keeps_other_keys() {
    let mut entry = ProjectEntry::new("/src/api");
    entry.settings.insert(
        "default_agent".into(),
        toml::Value::String("opencode".into()),
    );
    entry.set_project_settings(&ProjectSettings {
        remote: Some("upstream".into()),
        startup: Some("make".into()),
        ..Default::default()
    });
    entry.set_project_settings(&ProjectSettings {
        remote: Some("upstream".into()),
        ..Default::default()
    });
    let keys: Vec<&str> = entry.settings.keys().map(String::as_str).collect();
    assert_eq!(keys, ["default_agent", "remote"]);
}

#[test]
fn saving_writes_only_the_workspace_file_and_leaves_no_temp_file() {
    let home = TempDir::new().expect("tempdir");
    let project = TempDir::new().expect("project");
    let mut ws = Workspace::new("Trilogy Care");
    ws.projects.push(ProjectEntry::new(project.path()));
    let path = ws.save_in(home.path()).expect("save");
    assert_eq!(path, home.path().join("trilogy-care").join(FILE_NAME));
    let names: Vec<_> = std::fs::read_dir(home.path().join("trilogy-care"))
        .expect("folder")
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names, [std::ffi::OsString::from(FILE_NAME)]);
    // Nothing of Allele's is written into the project's folder.
    assert_eq!(
        std::fs::read_dir(project.path()).expect("project").count(),
        0
    );
}

#[test]
fn folder_names_are_lower_case_and_dashed() {
    assert_eq!(folder_name("PropertyNow").as_deref(), Some("propertynow"));
    assert_eq!(folder_name("Trilogy Care").as_deref(), Some("trilogy-care"));
    assert_eq!(folder_name("  A / B -- c ").as_deref(), Some("a-b-c"));
    assert_eq!(folder_name("../.."), None);
    assert_eq!(folder_name("   "), None);
    assert!(matches!(
        Workspace::new("!!").file_in(Path::new("/x")),
        Err(WorkspaceError::UnusableName { .. })
    ));
}

#[test]
fn a_malformed_file_is_reported_and_skipped_without_losing_the_others() {
    let dir = TempDir::new().expect("tempdir");
    Workspace::new("Good One")
        .save_in(dir.path())
        .expect("save");
    Workspace::new("Good Two")
        .save_in(dir.path())
        .expect("save");
    let bad = dir.path().join("broken").join(FILE_NAME);
    std::fs::create_dir_all(bad.parent().expect("parent")).expect("mkdir");
    std::fs::write(&bad, "name = \"Broken\"\n[[project]\npath = 1\n").expect("write");
    let blank = dir.path().join("blank").join(FILE_NAME);
    std::fs::create_dir_all(blank.parent().expect("parent")).expect("mkdir");
    std::fs::write(&blank, "name = \"  \"\n").expect("write");

    let loaded = load_all(dir.path());
    let names: Vec<&str> = loaded
        .workspaces
        .iter()
        .map(|w| w.workspace.name.as_str())
        .collect();
    assert_eq!(names, ["Good One", "Good Two"]);
    assert_eq!(loaded.problems.len(), 2, "{:?}", loaded.problems);
    assert!(loaded
        .problems
        .iter()
        .any(|p| matches!(p, WorkspaceError::Parse { path, .. } if *path == bad)));
    assert!(loaded
        .problems
        .iter()
        .any(|p| matches!(p, WorkspaceError::BlankName { path } if *path == blank)));
    // The bad file is left as it is.
    assert!(bad.exists());
}

#[test]
fn folders_without_a_workspace_file_are_not_workspaces() {
    // A session folder the DEV-1504 move left behind looks like this.
    let dir = TempDir::new().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("allele").join("4f6ad1f1")).expect("mkdir");
    std::fs::write(dir.path().join("stray.toml"), "name = \"x\"").expect("write");
    let loaded = load_all(dir.path());
    assert!(loaded.workspaces.is_empty());
    assert!(loaded.problems.is_empty());
    // A missing root is simply no workspaces.
    assert!(load_all(&dir.path().join("missing")).workspaces.is_empty());
}

#[test]
fn check_reports_relative_and_repeated_project_paths() {
    let mut ws = Workspace::new("PN");
    ws.projects.push(ProjectEntry::new("relative/api"));
    ws.projects.push(ProjectEntry::new("/abs/api"));
    ws.projects.push(ProjectEntry::new("/abs/api"));
    let problems = ws.check();
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems[0].contains("not absolute"));
    assert!(problems[1].contains("listed again"));
    assert_eq!(ws.entries_for(Path::new("/abs/api")).count(), 2);
}

#[test]
fn check_names_where_an_ignored_key_is() {
    let ws = Workspace::from_toml(
        Path::new("w.toml"),
        "name = \"PN\"\n[settings]\nsync = {}\nagents = []\nbase_infra_enabled = true\n\
         [[project]]\npath = \"/a\"\n[project.settings]\nsidebar_width = 300.0\n",
    )
    .expect("parses");
    let problems = ws.check();
    // `sync = {}` and `agents = []` are empty, so unset, so not reported.
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems[0].starts_with("[settings] `base_infra_enabled`"));
    assert!(problems[1].starts_with("[[project]] 1 (/a): `sidebar_width`"));
}

#[test]
fn two_names_sharing_a_folder_never_overwrite_each_other() {
    let dir = TempDir::new().expect("tempdir");
    let mut first = Workspace::new("Trilogy Care");
    first.projects.push(ProjectEntry::new("/src/tc"));
    let path = first.save_in(dir.path()).expect("save");
    let second = Workspace::new("trilogy-care");
    assert!(matches!(
        second.save_in(dir.path()),
        Err(WorkspaceError::FolderTaken { other, .. }) if other == "Trilogy Care"
    ));
    assert_eq!(Workspace::load(&path).expect("load"), first);
    // Saving the same workspace again is fine.
    first.save_in(dir.path()).expect("save again");
    // An unreadable file there is not written over either.
    std::fs::write(&path, "not toml [").expect("write");
    assert!(matches!(
        first.save_in(dir.path()),
        Err(WorkspaceError::FolderTaken { .. })
    ));
}
