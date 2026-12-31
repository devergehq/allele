//! One-way move of session folders from `~/.allele/workspaces/` to
//! `~/.allele/sessions/` (DEV-1504).
//!
//! The old name is wanted for workspaces (DEV-1505), so the old folder has to
//! end up empty rather than drain slowly. Moving a clone is one `rename(2)`;
//! the work is in what is keyed by the clone's path outside Allele:
//!
//! | Keyed by the clone's absolute path        | What breaks if it is left behind        |
//! |-------------------------------------------|-----------------------------------------|
//! | `~/.claude/projects/<dashed path>/`       | `--resume` finds no conversation        |
//! | `~/.claude.json` → `projects.<path>`      | trust prompt again; allowed tools lost  |
//! | state file → `sessions[].clone_path`      | the folder reads as missing, or abandoned |
//!
//! So each session's folder, its transcripts folder and its `~/.claude.json`
//! entry move together, in that order, and the state file holding the session —
//! `state.json` or a workspace's `state/<folder>.json` (DEV-1631) — is saved
//! last by the caller, [`super::launch::settle`]. Every step is idempotent and keyed off what is on disk, which is
//! what makes the move safe to interrupt: a launch that dies halfway leaves
//! the state file naming the old path, the next launch finds the folder already
//! at the new one, and finishes the remaining steps.
//!
//! Three things are deliberately left where they are:
//!
//! - **A folder something is still running in.** A leftover dev server or
//!   agent from before the quit would keep writing to the old path and
//!   recreate it. The folder stays, its session keeps its old path, and the
//!   next launch tries again.
//! - **A folder whose destination already exists.** Never overwritten.
//! - **Claude Code folders this module cannot name.** The dashed encoding is
//!   lossy (`/` and `.` both become `-`), so a prefix match on
//!   `-…-allele-workspaces-` could rename a stranger's folder. Only the
//!   folders of clones found on disk, of sessions in a state file and of
//!   archived sessions are re-keyed.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use tracing::{info, warn};

use crate::state::PersistedState;
use crate::transcript::dash_cwd;

/// Where everything lives. Production builds one from [`crate::paths`] and
/// the real home; tests point every field at a temp dir.
pub struct Layout {
    /// `~/.allele/workspaces` — the source.
    pub old_root: PathBuf,
    /// `~/.allele/sessions` — the destination.
    pub new_root: PathBuf,
    /// `~/.claude/projects`.
    pub claude_projects: PathBuf,
    /// `~/.claude.json`.
    pub claude_json: PathBuf,
}

impl Layout {
    /// The real locations; `None` without a home directory.
    pub fn installed() -> Option<Self> {
        let home = dirs::home_dir()?;
        Some(Self {
            old_root: crate::paths::legacy_clones_root()?,
            new_root: crate::paths::sessions_root()?,
            claude_projects: home.join(".claude").join("projects"),
            claude_json: home.join(".claude.json"),
        })
    }
}

/// What one run did, for the log and for the caller's decision to save.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Session folders renamed into the new root.
    pub moved: usize,
    /// Folders left in the old root because something is running in them,
    /// or the rename failed. Retried on the next launch.
    pub deferred: Vec<PathBuf>,
    /// Folders left because their destination already exists.
    pub collisions: Vec<PathBuf>,
    /// `~/.claude/projects` folders renamed or merged.
    pub transcripts_rekeyed: usize,
    /// `~/.claude.json` entries moved.
    pub trust_rekeyed: usize,
    /// Indexes of the states in which a `clone_path` changed; each must be
    /// saved.
    pub changed_states: Vec<usize>,
}

/// Whether any process has its working directory inside a folder. Processes
/// are listed once, at the first question.
pub fn in_use_probe() -> impl FnMut(&Path) -> bool {
    let mut cwds: Option<Vec<PathBuf>> = None;
    move |dir: &Path| {
        let cwds = cwds.get_or_insert_with(process_cwds);
        let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        cwds.iter()
            .any(|c| c.starts_with(&canon) || c.starts_with(dir))
    }
}

/// [`migrate_in`], with what it did logged. `project_names` maps a project
/// id to its name, which is the folder an archived session's clone had.
pub fn run(
    layout: &Layout,
    states: &mut [PersistedState],
    project_names: &HashMap<String, String>,
    in_use: &mut dyn FnMut(&Path) -> bool,
) -> Outcome {
    let outcome = migrate_in(layout, states, project_names, in_use);

    if outcome.moved > 0 || outcome.transcripts_rekeyed > 0 || outcome.trust_rekeyed > 0 {
        info!(
            "session folders: moved {} to {}, re-keyed {} conversation folder(s) and {} \
             trust entr(ies)",
            outcome.moved,
            layout.new_root.display(),
            outcome.transcripts_rekeyed,
            outcome.trust_rekeyed,
        );
    }
    for d in &outcome.deferred {
        warn!(
            "session folders: left {} in place (in use or not movable); will retry next launch",
            d.display()
        );
    }
    for d in &outcome.collisions {
        warn!(
            "session folders: left {} in place — its destination under {} already exists",
            d.display(),
            layout.new_root.display()
        );
    }
    outcome
}

/// The migration, with every location and the in-use probe passed in.
/// `states` is every state file's contents: a session whose state is not
/// here has its folder moved without its `clone_path` following.
pub fn migrate_in(
    layout: &Layout,
    states: &mut [PersistedState],
    project_names: &HashMap<String, String>,
    in_use: &mut dyn FnMut(&Path) -> bool,
) -> Outcome {
    let mut outcome = Outcome::default();

    // The old root under both spellings: as configured, and resolved. A
    // `state.json` path, Claude Code's cwd (realpath) and Allele's own
    // derivations can each use either when `~/.allele` sits behind a link.
    let old_raw = layout.old_root.clone();
    let old_canon = fs::canonicalize(&old_raw).unwrap_or_else(|_| old_raw.clone());

    let relative = |p: &Path| -> Option<PathBuf> {
        p.strip_prefix(&old_raw)
            .or_else(|_| p.strip_prefix(&old_canon))
            .ok()
            .filter(|r| r.components().count() > 0)
            .map(Path::to_path_buf)
    };

    // 1. Every clone this run might move: whatever is on disk, plus whatever
    //    a state file says lives in the old root (it may already have moved).
    let mut clone_rels: BTreeSet<PathBuf> = clones_on_disk(&old_raw);
    for s in states.iter().flat_map(|s| &s.sessions) {
        if let Some(rel) = s.clone_path.as_deref().and_then(relative) {
            clone_rels.insert(rel);
        }
    }

    // Archived sessions have no clone, but restoring one recreates it at
    // `<project>/<short-id>` (or `-alt`) and resumes the conversation there.
    let mut archive_rels: BTreeSet<PathBuf> = BTreeSet::new();
    for a in states.iter().flat_map(|s| &s.archived_sessions) {
        let Some(project) = project_names.get(&a.project_id) else {
            continue;
        };
        let short: String = a.id.chars().take(8).collect();
        if short.is_empty() || project.is_empty() {
            continue;
        }
        archive_rels.insert(Path::new(project).join(&short));
        archive_rels.insert(Path::new(project).join(format!("{short}-alt")));
    }

    if clone_rels.is_empty() && archive_rels.is_empty() && !old_raw.exists() {
        return outcome;
    }

    if let Err(e) = fs::create_dir_all(&layout.new_root) {
        warn!(
            "session folders: could not create {}: {e} — nothing moved",
            layout.new_root.display()
        );
        return outcome;
    }
    let new_raw = layout.new_root.clone();
    let new_canon = fs::canonicalize(&new_raw).unwrap_or_else(|_| new_raw.clone());

    // 2. Move each clone. `settled` collects the paths whose keys follow.
    let mut settled: BTreeSet<PathBuf> = BTreeSet::new();
    for rel in &clone_rels {
        let from = old_raw.join(rel);
        let to = new_raw.join(rel);
        let from_present = fs::symlink_metadata(&from).is_ok();
        let to_present = fs::symlink_metadata(&to).is_ok();

        match (from_present, to_present) {
            (true, true) => {
                outcome.collisions.push(from);
                continue;
            }
            (true, false) => {
                if in_use(&from) {
                    outcome.deferred.push(from);
                    continue;
                }
                let moved = to
                    .parent()
                    .map_or(Ok(()), fs::create_dir_all)
                    .and_then(|()| fs::rename(&from, &to));
                if let Err(e) = moved {
                    warn!(
                        "session folders: could not move {} → {}: {e}",
                        from.display(),
                        to.display()
                    );
                    outcome.deferred.push(from);
                    continue;
                }
                outcome.moved += 1;
            }
            // Already moved by an earlier, interrupted run, or gone altogether.
            // Either way the session's future home is the new path.
            (false, _) => {}
        }
        settled.insert(rel.clone());
    }
    // An archived session's folder that still sits in the old root was handled
    // above as a clone; one that was deferred must keep its keys too.
    for rel in &archive_rels {
        if !clone_rels.contains(rel) {
            settled.insert(rel.clone());
        }
    }

    // 3. Claude Code's transcripts folder and trust entry, under each spelling
    //    of the roots. Same-spelling pairs only: a raw old path's key moves to
    //    the raw new path's key.
    let mut roots = vec![(old_raw.clone(), new_raw.clone())];
    if old_canon != old_raw || new_canon != new_raw {
        roots.push((old_canon.clone(), new_canon.clone()));
    }
    let mut trust_moves: Vec<(String, String)> = Vec::new();
    for rel in &settled {
        for (o, n) in &roots {
            let (old_path, new_path) = (o.join(rel), n.join(rel));
            if move_transcripts(
                &layout.claude_projects,
                &dash_cwd(&old_path),
                &dash_cwd(&new_path),
            ) {
                outcome.transcripts_rekeyed += 1;
            }
            trust_moves.push((
                old_path.to_string_lossy().into_owned(),
                new_path.to_string_lossy().into_owned(),
            ));
        }
    }
    trust_moves.dedup();
    match crate::trust::rekey_in(&layout.claude_json, &trust_moves) {
        Ok(n) => outcome.trust_rekeyed = n,
        Err(e) => warn!(
            "session folders: could not re-key {}: {e}",
            layout.claude_json.display()
        ),
    }

    // 4. The states, in memory. The caller saves them — last, so a crash
    //    before this point replays from the old paths.
    for (i, state) in states.iter_mut().enumerate() {
        let mut changed = false;
        for s in &mut state.sessions {
            let Some(rel) = s.clone_path.as_deref().and_then(relative) else {
                continue;
            };
            if settled.contains(&rel) {
                s.clone_path = Some(new_raw.join(&rel));
                changed = true;
            }
        }
        if changed {
            outcome.changed_states.push(i);
        }
    }

    // 5. Free the name: drop now-empty project folders, then the root.
    remove_if_empty(&old_raw, true);

    outcome
}

/// `<root>/<project>/<clone>` directories, as paths relative to `root`.
pub(super) fn clones_on_disk(root: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let Ok(projects) = fs::read_dir(root) else {
        return out;
    };
    for p in projects.flatten() {
        if !p.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(clones) = fs::read_dir(p.path()) else {
            continue;
        };
        for c in clones.flatten() {
            if c.file_type().is_ok_and(|t| t.is_dir()) {
                out.insert(PathBuf::from(p.file_name()).join(c.file_name()));
            }
        }
    }
    out
}

/// Rename `projects/<old>` to `projects/<new>`, or merge it in entry by entry
/// when `<new>` already exists. An entry already present under `<new>` is
/// never overwritten; the old folder is removed only once empty. Returns
/// whether anything moved.
fn move_transcripts(projects: &Path, old: &str, new: &str) -> bool {
    if old == new {
        return false;
    }
    let from = projects.join(old);
    let to = projects.join(new);
    if !from.is_dir() {
        return false;
    }
    if fs::symlink_metadata(&to).is_err() {
        return match fs::rename(&from, &to) {
            Ok(()) => true,
            Err(e) => {
                warn!(
                    "session folders: could not rename {} → {}: {e}",
                    from.display(),
                    to.display()
                );
                false
            }
        };
    }

    let mut any = false;
    if let Ok(entries) = fs::read_dir(&from) {
        for e in entries.flatten() {
            let target = to.join(e.file_name());
            if fs::symlink_metadata(&target).is_ok() {
                warn!(
                    "session folders: kept {} — {} already exists",
                    e.path().display(),
                    target.display()
                );
                continue;
            }
            match fs::rename(e.path(), &target) {
                Ok(()) => any = true,
                Err(err) => warn!(
                    "session folders: could not move {} → {}: {err}",
                    e.path().display(),
                    target.display()
                ),
            }
        }
    }
    let _ = fs::remove_dir(&from);
    any
}

/// Remove `dir` if it holds nothing but Finder litter; with `recurse`, first
/// do the same for each subdirectory (the per-project folders).
fn remove_if_empty(dir: &Path, recurse: bool) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        if e.file_name() == ".DS_Store" {
            let _ = fs::remove_file(&path);
        } else if recurse && e.file_type().is_ok_and(|t| t.is_dir()) {
            remove_if_empty(&path, false);
        }
    }
    if fs::remove_dir(dir).is_err() && recurse {
        info!(
            "session folders: {} is not empty yet, so it was left in place",
            dir.display()
        );
    }
}

/// The current directory of every process this user can inspect. A process
/// we may not read is skipped — it belongs to another user, and could not
/// have its working directory inside our home anyway.
fn process_cwds() -> Vec<PathBuf> {
    use std::ffi::CStr;
    use std::mem::{size_of, size_of_val, MaybeUninit};

    let mut pids: Vec<libc::pid_t> = vec![0; 4096];
    let n = loop {
        let bytes = (pids.len() * size_of::<libc::pid_t>()) as libc::c_int;
        // SAFETY: the buffer is valid for `bytes` bytes and the call writes
        // at most that many.
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        if n < 0 {
            return Vec::new();
        }
        let n = n as usize;
        if n < pids.len() {
            break n;
        }
        pids.resize(pids.len() * 2, 0);
    };

    let me = std::process::id() as libc::pid_t;
    let mut out = Vec::new();
    for &pid in &pids[..n] {
        if pid <= 0 || pid == me {
            continue;
        }
        let mut info = MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
        let size = size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
        // SAFETY: `info` is a zeroed buffer of exactly `size` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if got != size {
            continue;
        }
        // SAFETY: fully written by the successful call above.
        let info = unsafe { info.assume_init() };
        // `vip_path` is a MAXPATHLEN char array split in 32 rows for old
        // rustc; it is contiguous, so read it as one NUL-terminated string.
        let raw = &info.pvi_cdir.vip_path;
        // SAFETY: `raw` is 1024 contiguous `c_char`s, zero-initialised, and
        // the kernel NUL-terminates the path it writes.
        let bytes: &[u8] =
            unsafe { std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), size_of_val(raw)) };
        if let Ok(c) = CStr::from_bytes_until_nul(bytes) {
            let s = c.to_string_lossy();
            if !s.is_empty() {
                out.push(PathBuf::from(s.into_owned()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ArchivedSession, PersistedSession};
    use serde_json::{json, Value};

    struct Fixture {
        _tmp: tempfile::TempDir,
        layout: Layout,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let layout = Layout {
            old_root: home.join(".allele").join("workspaces"),
            new_root: home.join(".allele").join("sessions"),
            claude_projects: home.join(".claude").join("projects"),
            claude_json: home.join(".claude.json"),
        };
        fs::create_dir_all(&layout.claude_projects).unwrap();
        Fixture { _tmp: tmp, layout }
    }

    fn session(id: &str, clone: Option<PathBuf>) -> PersistedSession {
        serde_json::from_value(json!({
            "id": id,
            "project_id": "p1",
            "label": "s",
            "clone_path": clone,
            "last_known_status": "Suspended",
            "started_at": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
            "last_active": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
        }))
        .unwrap()
    }

    fn make_clone(root: &Path, rel: &str, session_id: &str) -> PathBuf {
        let p = root.join(rel);
        fs::create_dir_all(p.join("src")).unwrap();
        fs::write(p.join("src/work.rs"), "// uncommitted").unwrap();
        fs::write(p.join(".allele-session"), session_id).unwrap();
        p
    }

    /// A transcript at the key Claude Code would use for `cwd`.
    fn make_transcript(layout: &Layout, cwd: &Path, session_id: &str) -> PathBuf {
        let dir = layout.claude_projects.join(dash_cwd(cwd));
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join(format!("{session_id}.jsonl"));
        fs::write(&f, "{\"type\":\"user\"}\n").unwrap();
        f
    }

    fn names() -> HashMap<String, String> {
        HashMap::from([("p1".to_string(), "proj".to_string())])
    }

    fn never(_: &Path) -> bool {
        false
    }

    fn read_json(p: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
    }

    const ID: &str = "aaaa1111-0000-0000-0000-000000000000";

    #[test]
    fn a_session_moves_with_its_conversation_and_trust_entry() {
        let f = fixture();
        let l = &f.layout;
        let old = make_clone(&l.old_root, "proj/aaaa1111", ID);
        make_transcript(l, &old, ID);
        let old_key = old.to_string_lossy().into_owned();
        fs::write(
            &l.claude_json,
            json!({ "projects": { old_key.clone(): {
                "hasTrustDialogAccepted": true, "allowedTools": ["Bash"] } } })
            .to_string(),
        )
        .unwrap();
        let mut state = PersistedState {
            sessions: vec![session(ID, Some(old.clone()))],
            ..Default::default()
        };

        let out = migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);

        let new = l.new_root.join("proj/aaaa1111");
        assert_eq!(out.moved, 1);
        assert_eq!(out.changed_states, [0]);
        assert_eq!(state.sessions[0].clone_path.as_deref(), Some(new.as_path()));
        assert_eq!(
            fs::read_to_string(new.join("src/work.rs")).unwrap(),
            "// uncommitted",
            "the clone's contents travel with it"
        );
        // What `--resume` looks up from the new cwd is there.
        let expected = l
            .claude_projects
            .join(dash_cwd(&new))
            .join(format!("{ID}.jsonl"));
        assert!(expected.exists(), "transcript re-keyed to the new folder");
        assert!(!l.claude_projects.join(dash_cwd(&old)).exists());
        let j = read_json(&l.claude_json);
        let new_key = new.to_string_lossy().into_owned();
        assert!(j["projects"][&old_key].is_null());
        assert_eq!(j["projects"][&new_key]["allowedTools"], json!(["Bash"]));
        assert_eq!(
            j["projects"][&new_key]["hasTrustDialogAccepted"],
            json!(true)
        );
        // The name is free for workspaces.
        assert!(!l.old_root.exists(), "the old root is removed once empty");
    }

    #[test]
    fn nothing_written_under_the_old_root_after_migration() {
        let f = fixture();
        let l = &f.layout;
        let a = make_clone(&l.old_root, "proj/aaaa1111", ID);
        let b = make_clone(&l.old_root, "other/bbbb2222", "bbbb2222-x");
        let mut state = PersistedState {
            sessions: vec![session(ID, Some(a)), session("bbbb2222-x", Some(b))],
            ..Default::default()
        };
        migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);
        let json = serde_json::to_string(&state).unwrap();
        assert!(
            !json.contains(".allele/workspaces"),
            "state still names the old root: {json}"
        );
    }

    #[test]
    fn an_orphan_clone_moves_too_so_the_sweep_finds_it() {
        let f = fixture();
        let l = &f.layout;
        make_clone(&l.old_root, "proj/cccc3333", "cccc3333-orphan");
        let mut state = PersistedState::default();
        let out = migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);
        assert_eq!(out.moved, 1);
        assert!(l.new_root.join("proj/cccc3333/.allele-session").exists());
        assert!(out.changed_states.is_empty(), "an orphan is in no session");
    }

    #[test]
    fn a_rerun_after_a_crash_finishes_the_job() {
        let f = fixture();
        let l = &f.layout;
        // The clone already moved, but the crash came before the transcripts
        // and state.json followed.
        let old = l.old_root.join("proj/aaaa1111");
        make_clone(&l.new_root, "proj/aaaa1111", ID);
        make_transcript(l, &old, ID);
        let mut state = PersistedState {
            sessions: vec![session(ID, Some(old.clone()))],
            ..Default::default()
        };

        let out = migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);

        let new = l.new_root.join("proj/aaaa1111");
        assert_eq!(out.moved, 0);
        assert_eq!(out.transcripts_rekeyed, 1);
        assert_eq!(state.sessions[0].clone_path.as_deref(), Some(new.as_path()));
        assert!(l
            .claude_projects
            .join(dash_cwd(&new))
            .join(format!("{ID}.jsonl"))
            .exists());

        // And a third run changes nothing.
        let again = migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);
        assert_eq!(
            again.moved + again.transcripts_rekeyed + again.trust_rekeyed,
            0
        );
        assert!(again.changed_states.is_empty());
    }

    #[test]
    fn an_existing_destination_is_never_overwritten() {
        let f = fixture();
        let l = &f.layout;
        let old = make_clone(&l.old_root, "proj/aaaa1111", ID);
        let new = l.new_root.join("proj/aaaa1111");
        fs::create_dir_all(&new).unwrap();
        fs::write(new.join("keep"), "mine").unwrap();
        let mut state = PersistedState {
            sessions: vec![session(ID, Some(old.clone()))],
            ..Default::default()
        };

        let out = migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);

        assert_eq!(out.collisions, vec![old.clone()]);
        assert_eq!(fs::read_to_string(new.join("keep")).unwrap(), "mine");
        assert!(old.join("src/work.rs").exists(), "source left intact");
        assert_eq!(state.sessions[0].clone_path.as_deref(), Some(old.as_path()));
        assert!(l.old_root.exists(), "not empty, so not removed");
    }

    #[test]
    fn a_folder_in_use_stays_with_its_keys_until_next_launch() {
        let f = fixture();
        let l = &f.layout;
        let busy = make_clone(&l.old_root, "proj/aaaa1111", ID);
        let busy_transcript = make_transcript(l, &busy, ID);
        let idle = make_clone(&l.old_root, "proj/dddd4444", "dddd4444-x");
        let mut state = PersistedState {
            sessions: vec![
                session(ID, Some(busy.clone())),
                session("dddd4444-x", Some(idle)),
            ],
            ..Default::default()
        };
        let busy_for_probe = busy.clone();
        let mut probe = |d: &Path| d == busy_for_probe;

        let out = migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut probe);

        assert_eq!(out.deferred, vec![busy.clone()]);
        assert_eq!(out.moved, 1);
        assert!(busy.exists());
        assert!(busy_transcript.exists(), "a deferred clone keeps its key");
        assert_eq!(
            state.sessions[0].clone_path.as_deref(),
            Some(busy.as_path())
        );
        assert!(state.sessions[1]
            .clone_path
            .as_deref()
            .unwrap()
            .starts_with(&l.new_root));
    }

    #[test]
    fn transcripts_merge_into_an_existing_folder_without_overwriting() {
        let f = fixture();
        let l = &f.layout;
        let old = make_clone(&l.old_root, "proj/aaaa1111", ID);
        let new = l.new_root.join("proj/aaaa1111");
        let old_dir = l.claude_projects.join(dash_cwd(&old));
        let new_dir = l.claude_projects.join(dash_cwd(&new));
        fs::create_dir_all(&old_dir).unwrap();
        fs::create_dir_all(&new_dir).unwrap();
        fs::write(old_dir.join("a.jsonl"), "old-a").unwrap();
        fs::write(old_dir.join("b.jsonl"), "old-b").unwrap();
        fs::write(new_dir.join("b.jsonl"), "new-b").unwrap();
        let mut state = PersistedState {
            sessions: vec![session(ID, Some(old))],
            ..Default::default()
        };

        migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);

        assert_eq!(
            fs::read_to_string(new_dir.join("a.jsonl")).unwrap(),
            "old-a"
        );
        assert_eq!(
            fs::read_to_string(new_dir.join("b.jsonl")).unwrap(),
            "new-b"
        );
        assert_eq!(
            fs::read_to_string(old_dir.join("b.jsonl")).unwrap(),
            "old-b",
            "the clash stays behind rather than being lost"
        );
    }

    #[test]
    fn an_archived_sessions_conversation_follows_to_where_restore_recreates_it() {
        let f = fixture();
        let l = &f.layout;
        let old = l.old_root.join("proj/eeee5555");
        make_transcript(l, &old, "eeee5555-arch");
        let mut state = PersistedState {
            archived_sessions: vec![ArchivedSession {
                id: "eeee5555-arch".into(),
                project_id: "p1".into(),
                label: "old work".into(),
                archived_at: 0,
                orchestration: None,
                handover: Default::default(),
            }],
            ..Default::default()
        };

        let out = migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);

        assert_eq!(out.transcripts_rekeyed, 1);
        let new = l.new_root.join("proj/eeee5555");
        assert!(l
            .claude_projects
            .join(dash_cwd(&new))
            .join("eeee5555-arch.jsonl")
            .exists());
    }

    #[test]
    fn a_lookalike_claude_folder_is_left_alone() {
        let f = fixture();
        let l = &f.layout;
        make_clone(&l.old_root, "proj/aaaa1111", ID);
        // `/…/.allele/workspaces-old/proj` dashes to the same prefix.
        let stranger = l
            .claude_projects
            .join(dash_cwd(&l.old_root.with_file_name("workspaces-old/proj")));
        fs::create_dir_all(&stranger).unwrap();
        let mut state = PersistedState::default();
        migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);
        assert!(stranger.exists());
    }

    #[test]
    fn no_old_root_is_a_no_op_that_creates_nothing() {
        let f = fixture();
        let l = &f.layout;
        let mut state = PersistedState::default();
        let out = migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);
        assert_eq!(out.moved, 0);
        assert!(!l.new_root.exists());
        assert!(!l.claude_json.exists());
    }

    #[test]
    fn finder_litter_does_not_keep_the_old_root_alive() {
        let f = fixture();
        let l = &f.layout;
        make_clone(&l.old_root, "proj/aaaa1111", ID);
        fs::write(l.old_root.join(".DS_Store"), "x").unwrap();
        fs::write(l.old_root.join("proj/.DS_Store"), "x").unwrap();
        let mut state = PersistedState::default();
        migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);
        assert!(!l.old_root.exists());
    }

    #[test]
    fn a_stray_file_keeps_the_old_root_and_is_not_deleted() {
        let f = fixture();
        let l = &f.layout;
        make_clone(&l.old_root, "proj/aaaa1111", ID);
        fs::write(l.old_root.join("notes.txt"), "keep").unwrap();
        let mut state = PersistedState::default();
        migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);
        assert_eq!(
            fs::read_to_string(l.old_root.join("notes.txt")).unwrap(),
            "keep"
        );
        assert!(
            !l.old_root.join("proj").exists(),
            "empty project folder gone"
        );
    }

    #[test]
    fn a_workspace_file_beside_a_leftover_session_folder_is_left_alone() {
        // DEV-1505 writes `workspaces/<name>/workspace.toml` into the same
        // folder this move empties. A workspace whose folder name matches a
        // project with a deferred session folder shares it with that folder.
        let f = fixture();
        let l = &f.layout;
        make_clone(&l.old_root, "allele/aaaa1111", ID);
        let ws_file = l.old_root.join("allele").join("workspace.toml");
        fs::write(&ws_file, "name = \"Allele\"\n").unwrap();
        let other = l.old_root.join("deverge").join("workspace.toml");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&other, "name = \"Deverge\"\n").unwrap();
        let mut state = PersistedState::default();
        let out = migrate_in(l, std::slice::from_mut(&mut state), &names(), &mut never);
        assert_eq!(out.moved, 1);
        assert!(l.new_root.join("allele/aaaa1111/.allele-session").exists());
        assert_eq!(fs::read_to_string(&ws_file).unwrap(), "name = \"Allele\"\n");
        assert!(other.exists());
        assert!(!l.new_root.join("deverge").exists());
    }

    #[test]
    fn process_cwds_sees_a_child_running_in_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let canon = fs::canonicalize(dir.path()).unwrap();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .current_dir(&canon)
            .spawn()
            .unwrap();
        let seen = process_cwds().iter().any(|c| c == &canon);
        let _ = child.kill();
        let _ = child.wait();
        assert!(seen, "child's cwd {} not reported", canon.display());
    }
}
