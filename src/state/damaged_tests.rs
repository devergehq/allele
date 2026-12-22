#![cfg(test)]

use super::*;
use std::fs;

const BAD: &str = "{ not json";

fn file() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ws.json");
    (dir, path)
}

#[test]
fn a_missing_file_opens_empty_and_sets_nothing_aside() {
    let (_dir, path) = file();
    assert!(open(&path).unwrap().sessions.is_empty());
    assert_eq!(window_notice("Shop", &path), None);
}

#[test]
fn opening_a_damaged_file_sets_it_aside_and_says_so_until_it_is_gone() {
    let (_dir, path) = file();
    fs::write(&path, BAD).unwrap();

    open(&path).unwrap().save_to(&path).unwrap();
    // A later launch: the file itself is now fine.
    open(&path).unwrap();

    let copies = copies_of(&path).unwrap();
    assert_eq!(copies.len(), 1);
    assert_eq!(fs::read_to_string(&copies[0]).unwrap(), BAD);
    let notice = window_notice("Shop", &path).unwrap();
    assert!(notice.starts_with("Shop: "), "{notice}");
    assert!(notice.contains(&copies[0].display().to_string()));
    assert!(notice.contains("save it as ws.json."), "{notice}");

    fs::remove_file(&copies[0]).unwrap();
    assert_eq!(window_notice("Shop", &path), None);
}

#[test]
fn a_file_damaged_while_open_is_kept_by_the_next_save() {
    let (_dir, path) = file();
    let state = open(&path).unwrap();
    for bad in [BAD, ""] {
        fs::write(&path, bad).unwrap();
        state.save_to(&path).unwrap();
        assert!(PersistedState::try_load_from(&path).is_ok());
    }
    let kept: Vec<_> = copies_of(&path)
        .unwrap()
        .iter()
        .map(|c| fs::read_to_string(c).unwrap())
        .collect();
    assert_eq!(kept.len(), 2, "a second copy never replaces the first");
    assert!(kept.contains(&BAD.to_string()));
}

#[test]
fn a_file_that_cannot_be_read_is_not_saved_over() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, path) = file();
    fs::write(&path, "{}").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    assert!(PersistedState::default().save_to(&path).is_err());
    assert!(copies_of(&path).unwrap().is_empty());
}

#[test]
fn a_damaged_file_that_cannot_be_set_aside_is_not_opened() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, path) = file();
    fs::write(&path, BAD).unwrap();
    let mode = |m| fs::set_permissions(dir.path(), fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    let opened = open(&path);
    let saved = PersistedState::default().save_to(&path);
    mode(0o700);
    assert!(opened.unwrap_err().contains("could not be set aside"));
    assert!(saved.is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), BAD);
}

#[test]
fn unresolved_lists_copies_and_unopened_damage_and_names_the_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let state_json = dir.path().join("state.json");
    let states = dir.path().join("state");
    assert!(unresolved(&state_json, &states).unwrap().is_empty());

    fs::create_dir(&states).unwrap();
    fs::write(states.join("fine.json"), "{}").unwrap();
    fs::write(states.join("shop.json"), BAD).unwrap();
    fs::write(&state_json, BAD).unwrap();
    // Kept by the bring-in; not a damaged file.
    fs::write(dir.path().join("state.json.before-workspaces-7"), "{}").unwrap();
    open(&state_json).unwrap();

    let found = unresolved(&state_json, &states).unwrap();
    let folders: Vec<_> = found
        .iter()
        .map(|f| workspace_folder(f, &state_json))
        .collect();
    assert_eq!(folders, [None, Some("shop".to_string())]);

    open(&states.join("shop.json")).unwrap();
    let found = unresolved(&state_json, &states).unwrap();
    assert_eq!(
        workspace_folder(&found[1], &state_json),
        Some("shop".into())
    );
}
