#![cfg(test)]

// Not `super::*` alone: the names are spelled out so a reader sees what the
// tests lean on.
use super::{
    apply, holds_sessions_of, move_project_state, offered, read_state, suggested_name, BroughtIn,
    Existing, Grid, Summary, Targets,
};
use crate::reopen::{Batch, ReopenRecord};
use crate::settings::{ProjectSave, ProjectSettings};
use crate::state::{ArchivedSession, PersistedSession, PersistedState, ScratchPadEntry};
use crate::workspace::Workspace;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn project(id: &str, path: &str) -> ProjectSave {
    ProjectSave {
        id: id.into(),
        name: Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        source_path: PathBuf::from(path),
        settings: ProjectSettings::default(),
    }
}

fn session(id: &str, project_id: &str) -> PersistedSession {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "project_id": project_id,
        "label": format!("session {id}"),
        "clone_path": format!("/home/.allele/sessions/x/{id}"),
        "last_known_status": "Suspended",
        "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
        "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
    }))
    .expect("session json")
}

fn archive(id: &str, project_id: &str) -> ArchivedSession {
    ArchivedSession {
        id: id.into(),
        project_id: project_id.into(),
        label: format!("archive {id}"),
        archived_at: 1,
        orchestration: None,
    }
}

fn scratch(id: &str, project_id: &str, at: u64) -> ScratchPadEntry {
    ScratchPadEntry {
        id: id.into(),
        project_id: project_id.into(),
        text: "note".into(),
        created_at: std::time::UNIX_EPOCH + std::time::Duration::from_secs(at),
    }
}

/// Five projects in three folders, shaped like the real list: two client
/// folders, one project elsewhere whose folder shares a name with one of them.
fn projects() -> Vec<ProjectSave> {
    vec![
        project("pn-api", "/u/Sites/clients/propertynow/propertynow-api"),
        project(
            "pn-arch",
            "/u/Sites/clients/propertynow/propertynow-architecture",
        ),
        project("allele", "/u/Sites/clients/deverge/allele"),
        project("locus", "/u/Sites/clients/deverge/locus"),
        project("trust", "/u/Documents/Deverge/deverge-family-trust"),
        project(
            "burn",
            "/u/Sites/clients/dark-circuit-studios/the-long-burn",
        ),
    ]
}

fn legacy_state() -> PersistedState {
    PersistedState {
        sessions: vec![
            session("s1", "pn-api"),
            session("s2", "pn-api"),
            session("s3", "allele"),
            session("s4", "burn"),
            session("orphan", "gone-project"),
        ],
        archived_sessions: vec![archive("a1", "pn-api"), archive("a2", "burn")],
        scratch_pad_history: vec![scratch("n1", "allele", 5), scratch("n2", "burn", 3)],
        last_active_session_id: Some("s3".into()),
        ..PersistedState::default()
    }
}

struct Home {
    _dir: TempDir,
    targets: Targets,
}

fn home(state: &PersistedState) -> Home {
    let dir = TempDir::new().expect("tempdir");
    let allele = dir.path().join(".allele");
    let targets = Targets {
        workspaces_root: allele.join("workspaces"),
        states_dir: allele.join("state"),
        state_json: allele.join("state.json"),
        marker: allele.join("projects-brought-in.json"),
    };
    state.save_to(&targets.state_json).expect("seed state.json");
    Home { _dir: dir, targets }
}

fn names(grid: &Grid) -> Vec<&str> {
    grid.columns.iter().map(|c| c.name.as_str()).collect()
}

fn column(grid: &Grid, name: &str) -> usize {
    grid.columns
        .iter()
        .position(|c| c.name == name)
        .unwrap_or_else(|| panic!("no column {name}"))
}

fn row(grid: &Grid, id: &str) -> usize {
    grid.rows
        .iter()
        .position(|r| r.project.id == id)
        .unwrap_or_else(|| panic!("no row {id}"))
}

fn state_of(home: &Home, folder: &str) -> PersistedState {
    read_state(&home.targets.states_dir.join(format!("{folder}.json"))).expect("state")
}

fn workspace_at(home: &Home, folder: &str) -> Workspace {
    Workspace::load(
        &home
            .targets
            .workspaces_root
            .join(folder)
            .join("workspace.toml"),
    )
    .expect("workspace")
}

// --- the suggestion -----------------------------------------------------------

#[test]
fn folder_names_become_workspace_names() {
    assert_eq!(suggested_name("trilogy-care"), "Trilogy Care");
    assert_eq!(suggested_name("propertynow"), "Propertynow");
    assert_eq!(suggested_name("Deverge"), "Deverge");
    assert_eq!(
        suggested_name("dark_circuit.studios"),
        "Dark Circuit Studios"
    );
    assert_eq!(suggested_name("--"), "");
}

#[test]
fn each_project_is_pre_ticked_into_the_column_for_its_folder() {
    let grid = Grid::suggest(&projects(), &legacy_state(), vec![]);
    // Deverge has three (two folders share the name), PropertyNow two.
    assert_eq!(
        names(&grid),
        ["Deverge", "Propertynow", "Dark Circuit Studios"]
    );
    let deverge = column(&grid, "Deverge");
    for id in ["allele", "locus", "trust"] {
        assert_eq!(grid.rows[row(&grid, id)].ticks, [deverge], "{id}");
    }
    let pn = column(&grid, "Propertynow");
    assert_eq!(grid.rows[row(&grid, "pn-api")].ticks, [pn]);
    // Every project is placed by the suggestion.
    assert_eq!(
        grid.summary(),
        Summary {
            workspaces: 3,
            entries: 6,
            projects: 6,
            placed: 6
        }
    );
}

#[test]
fn rows_carry_their_session_and_archive_counts() {
    let grid = Grid::suggest(&projects(), &legacy_state(), vec![]);
    let api = &grid.rows[row(&grid, "pn-api")];
    assert_eq!((api.sessions, api.archives), (2, 1));
    let locus = &grid.rows[row(&grid, "locus")];
    assert_eq!((locus.sessions, locus.archives), (0, 0));
}

#[test]
fn rows_are_grouped_by_column_then_folder() {
    let grid = Grid::suggest(&projects(), &legacy_state(), vec![]);
    let order: Vec<&str> = grid.rows.iter().map(|r| r.project.id.as_str()).collect();
    assert_eq!(
        order,
        ["trust", "allele", "locus", "pn-api", "pn-arch", "burn"]
    );
}

#[test]
fn a_folder_matching_an_existing_workspace_suggests_that_workspace() {
    let existing = vec![Existing {
        folder: "deverge".into(),
        name: "Deverge HQ".into(),
        colour: Some("green".into()),
        file: PathBuf::from("/w/deverge/workspace.toml"),
    }];
    // The workspace kept in deverge/ is suggested by its own name, and a
    // column with that name adds to it rather than making deverge-hq/.
    let grid = Grid::suggest(&projects(), &legacy_state(), existing.clone());
    assert!(names(&grid).contains(&"Deverge HQ"));
    let hq = grid.existing_for("Deverge HQ").expect("existing");
    assert_eq!(hq.file, PathBuf::from("/w/deverge/workspace.toml"));
    let existing = vec![Existing {
        name: "DEVERGE".into(),
        ..existing[0].clone()
    }];
    let grid = Grid::suggest(&projects(), &legacy_state(), existing);
    let c = column(&grid, "DEVERGE");
    assert_eq!(grid.columns[c].colour.as_deref(), Some("green"));
    let files = grid.target_files(Path::new("/w"));
    assert!(files.contains(&PathBuf::from("/w/deverge/workspace.toml")));
    assert_eq!(files.len(), 3);
}

#[test]
fn columns_get_distinct_colours() {
    let mut grid = Grid::suggest(&projects(), &legacy_state(), vec![]);
    grid.add_column();
    let colours: Vec<_> = grid.columns.iter().map(|c| c.colour.clone()).collect();
    let mut unique = colours.clone();
    unique.dedup();
    assert_eq!(colours.len(), unique.len());
    assert!(colours.iter().all(Option::is_some));
}

// --- ticking ------------------------------------------------------------------

#[test]
fn the_first_tick_keeps_the_sessions_and_moves_on_when_unticked() {
    let mut grid = Grid::suggest(&projects(), &legacy_state(), vec![]);
    let r = row(&grid, "pn-api");
    let pn = column(&grid, "Propertynow");
    let dv = column(&grid, "Deverge");
    grid.toggle(r, dv);
    assert_eq!(grid.rows[r].home(), Some(pn));
    grid.toggle(r, pn);
    assert_eq!(grid.rows[r].home(), Some(dv));
    grid.toggle(r, dv);
    assert_eq!(grid.rows[r].home(), None);
}

#[test]
fn the_footer_counts_entries_projects_and_who_is_left_out() {
    let mut grid = Grid::suggest(&projects(), &legacy_state(), vec![]);
    assert_eq!(
        grid.summary().footer(),
        "3 workspaces · 6 entries from 6 projects · every project placed"
    );
    let r = row(&grid, "pn-api");
    grid.toggle(r, column(&grid, "Deverge"));
    grid.toggle(row(&grid, "burn"), column(&grid, "Dark Circuit Studios"));
    assert_eq!(
        grid.summary().footer(),
        "2 workspaces · 6 entries from 6 projects · 1 project not in a workspace yet"
    );
}

#[test]
fn add_column_picks_an_unused_name() {
    let mut grid = Grid::suggest(&projects(), &legacy_state(), vec![]);
    let a = grid.add_column();
    let b = grid.add_column();
    assert_eq!(grid.columns[a].name, "Workspace");
    assert_eq!(grid.columns[b].name, "Workspace 2");
    // Empty columns are not counted, and not checked.
    assert_eq!(grid.summary().workspaces, 3);
    grid.columns[a].name = "  ".into();
    assert!(grid.problems().is_empty());
}

#[test]
fn two_ticked_columns_with_one_folder_are_refused() {
    let mut grid = Grid::suggest(&projects(), &legacy_state(), vec![]);
    let c = column(&grid, "Propertynow");
    grid.columns[c].name = "deverge".into();
    assert_eq!(grid.problems().len(), 1);
    grid.columns[c].name = "!!".into();
    assert_eq!(grid.problems().len(), 1);
}

// --- saving ---------------------------------------------------------------------

#[test]
fn saving_writes_one_workspace_per_ticked_column_and_nothing_in_projects() {
    let state = legacy_state();
    let h = home(&state);
    let mut grid = Grid::suggest(&projects(), &state, vec![]);
    grid.add_column(); // empty: not written
    let out = apply(&grid, &h.targets, 100).expect("apply");
    let mut folders: Vec<String> = std::fs::read_dir(&h.targets.workspaces_root)
        .expect("root")
        .flatten()
        .map(|d| d.file_name().to_string_lossy().into_owned())
        .collect();
    folders.sort();
    assert_eq!(folders, ["dark-circuit-studios", "deverge", "propertynow"]);
    assert_eq!(out.files.len(), 3);
    // Each folder holds only its workspace.toml.
    for f in &folders {
        let inside: Vec<_> = std::fs::read_dir(h.targets.workspaces_root.join(f))
            .expect("folder")
            .flatten()
            .map(|d| d.file_name())
            .collect();
        assert_eq!(inside, ["workspace.toml"], "{f}");
    }
    let dv = workspace_at(&h, "deverge");
    assert_eq!(dv.name, "Deverge");
    assert!(dv.colour.is_some());
    let paths: Vec<_> = dv.projects.iter().map(|e| e.path.clone()).collect();
    assert_eq!(
        paths,
        [
            PathBuf::from("/u/Documents/Deverge/deverge-family-trust"),
            PathBuf::from("/u/Sites/clients/deverge/allele"),
            PathBuf::from("/u/Sites/clients/deverge/locus"),
        ]
    );
}

#[test]
fn each_entry_keeps_the_legacy_id_and_settings() {
    let mut ps = projects();
    ps[0].settings.remote = Some("upstream".into());
    ps[0].name = "PN API".into();
    let state = legacy_state();
    let h = home(&state);
    let grid = Grid::suggest(&ps, &state, vec![]);
    apply(&grid, &h.targets, 1).expect("apply");
    let pn = workspace_at(&h, "propertynow");
    let entry = pn
        .entry(Path::new("/u/Sites/clients/propertynow/propertynow-api"))
        .expect("entry");
    assert_eq!(entry.id.as_deref(), Some("pn-api"));
    assert_eq!(entry.project_settings().remote.as_deref(), Some("upstream"));
    // A name different from the folder's is kept; the same one is not written.
    assert_eq!(entry.name.as_deref(), Some("PN API"));
    let arch = pn
        .entry(Path::new(
            "/u/Sites/clients/propertynow/propertynow-architecture",
        ))
        .expect("entry");
    assert_eq!(arch.name, None);
}

#[test]
fn a_project_ticked_twice_has_two_entries_and_its_sessions_stay_with_the_first() {
    let mut ps = projects();
    ps[0].settings.remote = Some("upstream".into());
    let state = legacy_state();
    let h = home(&state);
    let mut grid = Grid::suggest(&ps, &state, vec![]);
    grid.toggle(row(&grid, "pn-api"), column(&grid, "Deverge"));
    let out = apply(&grid, &h.targets, 1).expect("apply");
    assert_eq!(out.record.placed.len(), 6);

    let pn = workspace_at(&h, "propertynow");
    let dv = workspace_at(&h, "deverge");
    let api = Path::new("/u/Sites/clients/propertynow/propertynow-api");
    let first = pn.entry(api).expect("first entry");
    let second = dv.entry(api).expect("second entry");
    assert_eq!(first.id.as_deref(), Some("pn-api"));
    let second_id = second.id.clone().expect("an id");
    assert_ne!(second_id, "pn-api");
    // Both start from the project's settings, separately.
    assert_eq!(
        second.project_settings().remote.as_deref(),
        Some("upstream")
    );
    assert_eq!(first.project_settings().remote.as_deref(), Some("upstream"));

    // Its two sessions and its archive are in Propertynow's state, not Deverge's.
    let pn_state = state_of(&h, "propertynow");
    let ids: Vec<&str> = pn_state.sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["s1", "s2"]);
    assert_eq!(pn_state.archived_sessions.len(), 1);
    let dv_state = state_of(&h, "deverge");
    assert!(dv_state.sessions.iter().all(|s| s.project_id != second_id));
    assert!(dv_state.sessions.iter().all(|s| s.project_id != "pn-api"));
}

#[test]
fn every_session_archive_and_note_is_still_somewhere_after_saving() {
    let state = legacy_state();
    let h = home(&state);
    let mut grid = Grid::suggest(&projects(), &state, vec![]);
    // Leave The Long Burn out.
    grid.toggle(row(&grid, "burn"), column(&grid, "Dark Circuit Studios"));
    let out = apply(&grid, &h.targets, 7).expect("apply");
    assert_eq!(out.record.left_out, ["burn"]);
    assert_eq!(out.record.sessions_moved, 3);

    let mut sessions: Vec<String> = Vec::new();
    let mut archives: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let leftover = read_state(&h.targets.state_json).expect("state.json");
    for s in [
        leftover.clone(),
        state_of(&h, "propertynow"),
        state_of(&h, "deverge"),
    ] {
        sessions.extend(s.sessions.iter().map(|x| x.id.clone()));
        archives.extend(s.archived_sessions.iter().map(|x| x.id.clone()));
        notes.extend(s.scratch_pad_history.iter().map(|x| x.id.clone()));
    }
    sessions.sort();
    archives.sort();
    notes.sort();
    // Each exactly once: nothing lost, nothing twice.
    assert_eq!(sessions, ["orphan", "s1", "s2", "s3", "s4"]);
    assert_eq!(archives, ["a1", "a2"]);
    assert_eq!(notes, ["n1", "n2"]);

    // What stays in state.json is the left-out project's and the orphan.
    let left: Vec<&str> = leftover.sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(left, ["s4", "orphan"]);
    assert_eq!(leftover.last_active_session_id, None);
    assert_eq!(
        state_of(&h, "deverge").last_active_session_id.as_deref(),
        Some("s3")
    );
    // A copy of state.json as it was is kept beside it.
    let copy = h
        .targets
        .state_json
        .with_file_name("state.json.before-workspaces-7");
    assert_eq!(read_state(&copy).expect("copy").sessions.len(), 5);
}

#[test]
fn the_marker_is_written_and_ends_the_offer() {
    let state = legacy_state();
    let h = home(&state);
    let ps = projects();
    assert!(offered(&ps, &h.targets.marker));
    let grid = Grid::suggest(&ps, &state, vec![]);
    apply(&grid, &h.targets, 42).expect("apply");
    assert!(!offered(&ps, &h.targets.marker));
    let record = BroughtIn::load(&h.targets.marker).expect("marker");
    assert_eq!(record.at, 42);
    assert_eq!(record.workspaces.len(), 3);
    // No projects, no offer, marker or not.
    assert!(!offered(&[], Path::new("/nowhere")));
}

#[test]
fn saving_with_nothing_ticked_is_refused_and_writes_nothing() {
    let state = legacy_state();
    let h = home(&state);
    let mut grid = Grid::suggest(&projects(), &state, vec![]);
    for r in &mut grid.rows {
        r.ticks.clear();
    }
    assert!(apply(&grid, &h.targets, 1).is_err());
    assert!(!h.targets.workspaces_root.exists());
    assert!(!h.targets.marker.exists());
}

#[test]
fn an_unreadable_state_json_is_refused_rather_than_trimmed() {
    let state = legacy_state();
    let h = home(&state);
    std::fs::write(&h.targets.state_json, "{ not json").expect("write");
    let grid = Grid::suggest(&projects(), &state, vec![]);
    let err = apply(&grid, &h.targets, 1).expect_err("refused");
    assert!(err.contains("nothing was changed"), "{err}");
    assert_eq!(
        std::fs::read_to_string(&h.targets.state_json).expect("read"),
        "{ not json"
    );
    assert!(!h.targets.marker.exists());
}

/// DEV-1635: opening the all-projects window sets a damaged state.json aside.
/// Its sessions are still to come, so bringing projects in has to wait.
#[test]
fn a_state_json_set_aside_as_damaged_is_refused_too() {
    let state = legacy_state();
    let h = home(&state);
    std::fs::write(&h.targets.state_json, "{ not json").expect("write");
    crate::state::damaged::open(&h.targets.state_json).expect("open");
    let grid = Grid::suggest(&projects(), &state, vec![]);
    let err = apply(&grid, &h.targets, 1).expect_err("refused");
    assert!(err.contains("nothing was changed"), "{err}");
    assert!(!h.targets.marker.exists());
}

#[test]
fn settings_json_is_never_written() {
    // apply takes no settings path at all; this pins that the project list
    // it was built from is untouched by saving.
    let ps = projects();
    let state = legacy_state();
    let h = home(&state);
    let grid = Grid::suggest(&ps, &state, vec![]);
    apply(&grid, &h.targets, 1).expect("apply");
    assert_eq!(grid.rows.len(), ps.len());
    let written: Vec<_> = walk(h.targets.state_json.parent().expect("dir"));
    assert!(written.iter().all(|p| !p.ends_with("settings.json")));
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[test]
fn saving_again_after_a_cut_short_save_adds_nothing_twice() {
    let state = legacy_state();
    let h = home(&state);
    let grid = Grid::suggest(&projects(), &state, vec![]);
    apply(&grid, &h.targets, 1).expect("first");
    // As if Allele died before trimming state.json and writing the marker.
    state.save_to(&h.targets.state_json).expect("restore");
    std::fs::remove_file(&h.targets.marker).expect("unmark");
    let existing = crate::workspace::load_all(&h.targets.workspaces_root)
        .workspaces
        .into_iter()
        .map(|w| Existing {
            folder: crate::open_workspace::folder_of(&w.path).unwrap_or_default(),
            name: w.workspace.name.clone(),
            colour: w.workspace.colour.clone(),
            file: w.path.clone(),
        })
        .collect();
    let grid = Grid::suggest(&projects(), &state, existing);
    apply(&grid, &h.targets, 2).expect("second");
    let pn = workspace_at(&h, "propertynow");
    assert_eq!(pn.projects.len(), 2);
    assert_eq!(state_of(&h, "propertynow").sessions.len(), 2);
    // Only the orphan, whose project is in no list, is left in state.json.
    let left = read_state(&h.targets.state_json).expect("s");
    let ids: Vec<&str> = left.sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["orphan"]);
}

#[test]
fn adding_to_an_existing_workspace_keeps_its_entries_and_name() {
    let state = legacy_state();
    let h = home(&state);
    let mut ws = Workspace::new("PropertyNow");
    ws.projects
        .push(crate::workspace::ProjectEntry::new("/u/elsewhere/kept"));
    let file = h
        .targets
        .workspaces_root
        .join("propertynow")
        .join("workspace.toml");
    ws.save_to(&file).expect("seed");
    let existing = vec![Existing {
        folder: "propertynow".into(),
        name: "PropertyNow".into(),
        colour: None,
        file,
    }];
    let grid = Grid::suggest(&projects(), &state, existing);
    assert!(names(&grid).contains(&"PropertyNow"));
    apply(&grid, &h.targets, 1).expect("apply");
    let pn = workspace_at(&h, "propertynow");
    assert_eq!(pn.name, "PropertyNow");
    assert_eq!(pn.projects.len(), 3);
    assert_eq!(pn.projects[0].path, PathBuf::from("/u/elsewhere/kept"));
}

// --- moving state ---------------------------------------------------------------

#[test]
fn moving_state_rewrites_project_ids_and_splits_the_reopen_batch() {
    let mut from = legacy_state();
    from.reopen = Some(ReopenRecord {
        tick: Some(true),
        quit: Some(Batch {
            ids: vec!["s1".into(), "s3".into()],
            mid_task: vec!["s3".into()],
            ..Batch::default()
        }),
        ..ReopenRecord::default()
    });
    let mut into = PersistedState::default();
    let ids = HashMap::from([("allele".to_string(), "new-id".to_string())]);
    let moved = move_project_state(&mut from, &mut into, &ids);
    assert_eq!(moved, 1);
    assert_eq!(into.sessions[0].project_id, "new-id");
    assert_eq!(into.scratch_pad_history[0].project_id, "new-id");
    let carried = into.reopen.and_then(|r| r.quit).expect("carried batch");
    assert_eq!(carried.ids, ["s3"]);
    assert_eq!(carried.mid_task, ["s3"]);
    let left = from.reopen.and_then(|r| r.quit).expect("left batch");
    assert_eq!(left.ids, ["s1"]);
    assert!(left.mid_task.is_empty());
}

#[test]
fn leftover_sessions_are_detected_only_for_known_projects() {
    let state = legacy_state();
    let ps = projects();
    assert!(holds_sessions_of(&state, &ps));
    let only_orphan = PersistedState {
        sessions: vec![session("x", "gone-project")],
        ..PersistedState::default()
    };
    assert!(!holds_sessions_of(&only_orphan, &ps));
}

#[test]
fn a_column_targets_its_folder_or_the_workspace_it_adds_to() {
    let grid = Grid::suggest(&projects(), &legacy_state(), vec![]);
    let c = column(&grid, "Dark Circuit Studios");
    let (folder, file) = grid.target(c, Path::new("/root")).expect("target");
    assert_eq!(folder, "dark-circuit-studios");
    assert_eq!(
        file,
        PathBuf::from("/root/dark-circuit-studios/workspace.toml")
    );
}

#[test]
fn saving_again_with_a_different_first_tick_does_not_copy_sessions_twice() {
    let state = legacy_state();
    let h = home(&state);
    let grid = Grid::suggest(&projects(), &state, vec![]);
    apply(&grid, &h.targets, 1).expect("first");
    // Cut short before the marker: state.json still holds everything.
    state.save_to(&h.targets.state_json).expect("restore");
    std::fs::remove_file(&h.targets.marker).expect("unmark");
    // This time pn-api goes to Deverge first.
    let mut grid = Grid::suggest(&projects(), &state, vec![]);
    let r = row(&grid, "pn-api");
    grid.toggle(r, column(&grid, "Propertynow"));
    grid.toggle(r, column(&grid, "Deverge"));
    apply(&grid, &h.targets, 2).expect("second");

    let mut all: Vec<String> = Vec::new();
    for folder in ["propertynow", "deverge", "dark-circuit-studios"] {
        all.extend(state_of(&h, folder).sessions.into_iter().map(|s| s.id));
    }
    all.extend(
        read_state(&h.targets.state_json)
            .expect("state.json")
            .sessions
            .into_iter()
            .map(|s| s.id),
    );
    all.sort();
    assert_eq!(all, ["orphan", "s1", "s2", "s3", "s4"], "each session once");
}

#[test]
fn the_carry_on_crash_guard_goes_with_its_sessions() {
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(9);
    let mut from = legacy_state();
    from.reopen = Some(ReopenRecord {
        quit: Some(Batch {
            ids: vec!["s3".into()],
            ..Batch::default()
        }),
        carried_on_at: Some(at),
        ..ReopenRecord::default()
    });
    let mut into = PersistedState::default();
    let ids = HashMap::from([("allele".to_string(), "allele".to_string())]);
    move_project_state(&mut from, &mut into, &ids);
    assert_eq!(into.reopen.and_then(|r| r.carried_on_at), Some(at));
}

#[test]
fn the_marker_is_written_after_state_json_is_trimmed() {
    let state = legacy_state();
    let h = home(&state);
    let grid = Grid::suggest(&projects(), &state, vec![]);
    apply(&grid, &h.targets, 1).expect("apply");
    let trimmed = std::fs::metadata(&h.targets.state_json)
        .and_then(|m| m.modified())
        .expect("state.json");
    let marked = std::fs::metadata(&h.targets.marker)
        .and_then(|m| m.modified())
        .expect("marker");
    assert!(marked >= trimmed);
}
