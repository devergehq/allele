//! Launch end to end on a temp home: the folder move, then the sweep.
#![cfg(test)]

use super::*;
use serde_json::json;

const ID: &str = "aaaa1111-0000-0000-0000-000000000000";

struct Home {
    _tmp: tempfile::TempDir,
    places: Places,
    trash: PathBuf,
}

fn home() -> Home {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let allele = root.join(".allele");
    let places = Places {
        layout: Layout {
            old_root: allele.join("workspaces"),
            new_root: allele.join("sessions"),
            claude_projects: root.join(".claude").join("projects"),
            claude_json: root.join(".claude.json"),
        },
        state_json: allele.join("state.json"),
        states_dir: allele.join("state"),
    };
    fs::create_dir_all(&places.states_dir).unwrap();
    let trash = allele.join("trash");
    fs::create_dir_all(&trash).unwrap();
    Home {
        _tmp: tmp,
        places,
        trash,
    }
}

impl Home {
    fn unmoved(&self, rel: &str) -> PathBuf {
        self.places.layout.old_root.join(rel)
    }

    fn moved(&self, rel: &str) -> PathBuf {
        self.places.layout.new_root.join(rel)
    }

    fn workspace_file(&self) -> PathBuf {
        self.places.states_dir.join("ws.json")
    }

    /// Record one session, at `path`, in the workspace's state file only.
    fn record(&self, id: &str, path: &Path) {
        let state = json!({ "sessions": [{
            "id": id, "project_id": "p1", "label": "s", "clone_path": path,
            "last_known_status": "Suspended",
            "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
        }] });
        fs::write(self.workspace_file(), state.to_string()).unwrap();
    }

    fn recorded_path(&self) -> Option<PathBuf> {
        PersistedState::load_from(&self.workspace_file()).sessions[0]
            .clone_path
            .clone()
    }

    /// One launch: the move, then the sweep of whatever it found abandoned.
    fn launch(&self, busy: bool) -> usize {
        let abandoned = settle(&self.places, &HashMap::new(), &mut |_| busy);
        super::super::trash_orphans_in(
            &abandoned,
            &self.places.layout.new_root,
            &self.trash,
            &HashMap::new(),
            &[],
        )
    }
}

fn make_folder(path: &Path, marker: Option<&str>) {
    fs::create_dir_all(path).unwrap();
    fs::write(path.join("work.rs"), "// uncommitted").unwrap();
    if let Some(id) = marker {
        fs::write(path.join(".allele-session"), id).unwrap();
    }
}

/// The DEV-1631 report: the move is put off while something runs in the
/// folder, and the launch that does move it must not then trash it.
#[test]
fn a_session_held_only_by_a_workspace_file_survives_the_move_and_the_sweep() {
    let h = home();
    let (old, new) = (h.unmoved("proj/aaaa1111"), h.moved("proj/aaaa1111"));
    make_folder(&old, Some(ID));
    h.record(ID, &old);

    assert_eq!(h.launch(true), 0);
    assert!(old.exists(), "in use, so left for the next launch");
    assert_eq!(h.launch(false), 0, "a live session's folder was trashed");

    assert!(new.join("work.rs").exists());
    assert_eq!(h.recorded_path(), Some(new));
    assert_eq!(
        h.launch(false),
        0,
        "and the launch after that leaves it too"
    );
}

#[test]
fn an_earlier_move_that_never_reached_the_workspace_file_is_repaired() {
    let h = home();
    let new = h.moved("proj/aaaa1111");
    make_folder(&new, Some(ID));
    h.record(ID, &h.unmoved("proj/aaaa1111"));

    assert_eq!(h.launch(false), 0);

    assert!(new.join("work.rs").exists());
    assert_eq!(h.recorded_path(), Some(new));
}

#[test]
fn an_unreadable_state_file_moves_and_trashes_nothing() {
    let h = home();
    let old = h.unmoved("proj/aaaa1111");
    make_folder(&old, Some(ID));
    let abandoned = h.moved("proj/bbbb2222");
    make_folder(&abandoned, None);
    fs::write(h.workspace_file(), "{ not json").unwrap();

    assert_eq!(h.launch(false), 0);

    assert!(old.exists());
    assert!(abandoned.exists());
    assert_eq!(
        fs::read_to_string(h.workspace_file()).unwrap(),
        "{ not json"
    );
}

#[test]
fn a_state_folder_that_cannot_be_listed_trashes_nothing() {
    let h = home();
    let abandoned = h.moved("proj/bbbb2222");
    make_folder(&abandoned, None);
    fs::remove_dir(&h.places.states_dir).unwrap();
    fs::write(&h.places.states_dir, "a file, not a folder").unwrap();

    assert_eq!(h.launch(false), 0);
    assert!(abandoned.exists());
}

#[test]
fn a_failed_save_trashes_nothing_and_the_next_launch_repairs_it() {
    let h = home();
    let (old, new) = (h.unmoved("proj/aaaa1111"), h.moved("proj/aaaa1111"));
    make_folder(&old, Some(ID));
    h.record(ID, &old);
    let abandoned = h.moved("proj/bbbb2222");
    make_folder(&abandoned, None);
    // A folder where the save writes its temp file makes the save fail.
    let blocker = h.places.states_dir.join("ws.json.tmp");
    fs::create_dir(&blocker).unwrap();

    assert_eq!(h.launch(false), 0);
    assert!(new.join("work.rs").exists());
    assert!(abandoned.exists());
    assert_eq!(h.recorded_path(), Some(old));

    fs::remove_dir(&blocker).unwrap();
    assert_eq!(h.launch(false), 1, "only the abandoned folder goes");
    assert!(new.join("work.rs").exists());
    assert_eq!(h.recorded_path(), Some(new));
}

#[test]
fn a_live_sessions_folder_stays_whatever_path_is_recorded() {
    let h = home();
    h.record(ID, Path::new("/nowhere/else"));
    let by_marker = h.moved("proj/renamed");
    make_folder(&by_marker, Some(ID));
    let by_name = h.moved("proj/aaaa1111");
    make_folder(&by_name, None);
    let by_alt_name = h.moved("proj/aaaa1111-alt");
    make_folder(&by_alt_name, None);
    let stale_marker = h.moved("other/aaaa1111");
    make_folder(&stale_marker, Some("bbbb2222-0000"));

    assert_eq!(h.launch(false), 0);
    for folder in [by_marker, by_name, by_alt_name, stale_marker] {
        assert!(folder.exists(), "{}", folder.display());
    }
}

#[test]
fn a_folder_that_is_not_a_session_folder_is_left() {
    let h = home();
    let notes = h.moved("proj/some-notes");
    make_folder(&notes, None);
    let unreadable_marker = h.moved("proj/cccc3333");
    fs::create_dir_all(unreadable_marker.join(".allele-session")).unwrap();

    assert_eq!(h.launch(false), 0);
    assert!(notes.exists());
    assert!(unreadable_marker.exists());
}

#[test]
fn abandoned_session_folders_are_still_swept() {
    let h = home();
    let live = h.moved("proj/aaaa1111");
    make_folder(&live, Some(ID));
    h.record(ID, &live);
    // One already in place, one the move brings over first.
    make_folder(&h.moved("proj/bbbb2222"), None);
    make_folder(&h.unmoved("proj/dddd4444"), Some("dddd4444-0000"));

    assert_eq!(h.launch(false), 2);

    assert!(live.exists());
    assert!(!h.moved("proj/bbbb2222").exists());
    assert!(!h.moved("proj/dddd4444").exists());
    assert_eq!(fs::read_dir(&h.trash).unwrap().count(), 2);
}

/// DEV-1635: a window opens over a damaged state file and saves. However
/// many launches follow, the folders of the sessions that file held stay,
/// and so do its bytes.
fn damaged_then_opened_and_saved(damaged: impl Fn(&Home) -> PathBuf) {
    const BYTES: &[u8] = b"{ \"sessions\": [ {\"id\": \"aaaa1111\xff";
    let h = home();
    let folder = h.moved("proj/aaaa1111");
    make_folder(&folder, Some(ID));
    let file = damaged(&h);
    fs::write(&file, BYTES).unwrap();

    assert_eq!(h.launch(false), 0);
    for launch in 2..=3 {
        let state = state::damaged::open(&file).unwrap();
        state.save_to(&file).unwrap();
        assert_eq!(h.launch(false), 0, "launch {launch} trashed a folder");
        assert!(folder.join("work.rs").exists());
    }

    let kept = fs::read_dir(file.parent().unwrap())
        .unwrap()
        .filter_map(|e| fs::read(e.unwrap().path()).ok())
        .any(|bytes| bytes == BYTES);
    assert!(kept, "the damaged file's bytes are gone");

    // The user gives the file up: the folder is then an abandoned one.
    for copy in state::damaged::copies_of(&file).unwrap() {
        fs::remove_file(copy).unwrap();
    }
    assert_eq!(h.launch(false), 1);
    assert!(!folder.exists());
}

#[test]
fn a_damaged_workspace_file_never_costs_its_sessions_folders() {
    damaged_then_opened_and_saved(Home::workspace_file);
}

#[test]
fn a_damaged_state_json_never_costs_its_sessions_folders() {
    damaged_then_opened_and_saved(|h| h.places.state_json.clone());
}
