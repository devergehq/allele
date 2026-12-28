//! Cargo build folders that lie outside a session's workspace (DEV-1903).
//!
//! Cargo can keep its build files elsewhere (`build.build-dir`,
//! `build.target-dir`, `CARGO_TARGET_DIR`), for example on another drive.
//! Moving a discarded workspace into the trash leaves those behind. Where they
//! are is asked of cargo, never guessed, and before the workspace moves:
//! afterwards cargo can no longer answer.
//!
//! What can't be settled is kept: a folder that cargo doesn't name, that
//! another checkout uses as well, that has no cargo mark, or that is in use.

use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::{info, warn};

/// First line of the `CACHEDIR.TAG` that cargo writes into a build folder.
const MARK: &str = "Signature: 8a477f597d28d172789f06886806bc55";

/// More cargo workspaces than this in one repository are not looked at. Each
/// costs about a tenth of a second.
const MOST_WORKSPACES: usize = 40;

/// What cargo says about the workspace a folder belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    /// The folders of its packages, which need no question of their own.
    pub members: Vec<PathBuf>,
    /// Where build files go: the build folder and the target folder.
    pub folders: Vec<PathBuf>,
}

/// Ask the installed cargo about `dir`. `None` without cargo, or when it can't
/// read the workspace.
pub fn ask_cargo(dir: &Path) -> Option<Workspace> {
    let out = Command::new("cargo")
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .current_dir(dir)
        // Discarding a session must not download a toolchain.
        .env("RUSTUP_AUTO_INSTALL", "0")
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    read_answer(&out.stdout)
}

fn read_answer(answer: &[u8]) -> Option<Workspace> {
    let answer: serde_json::Value = serde_json::from_slice(answer).ok()?;
    let mut folders = Vec::new();
    // Before cargo 1.91 there is no build folder of its own.
    for key in ["build_directory", "target_directory"] {
        if let Some(folder) = answer[key].as_str().map(PathBuf::from) {
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    let members = answer["packages"]
        .as_array()?
        .iter()
        .filter_map(|p| {
            Some(
                Path::new(p["manifest_path"].as_str()?)
                    .parent()?
                    .to_path_buf(),
            )
        })
        .collect();
    Some(Workspace { members, folders })
}

/// The build folders outside `clone` that only `clone` uses. `source` is the
/// project's own checkout: it has the same settings at another path, so a
/// folder cargo names for both is shared.
pub fn of_clone(
    clone: &Path,
    source: &Path,
    ask: impl Fn(&Path) -> Option<Workspace>,
) -> Vec<PathBuf> {
    let mut found = of_copy(clone, source, ask);
    // What lies inside goes to the trash with the workspace.
    found.retain(|f| !f.starts_with(clone));
    found
}

/// [`of_clone`], with the folders inside `clone` too.
pub fn of_copy(
    clone: &Path,
    source: &Path,
    ask: impl Fn(&Path) -> Option<Workspace>,
) -> Vec<PathBuf> {
    let mut known: Vec<PathBuf> = Vec::new();
    let mut found: Vec<PathBuf> = Vec::new();
    let mut asked = 0;
    for package in packages(clone) {
        let dir = clone.join(&package);
        if known.contains(&dir) {
            continue;
        }
        asked += 1;
        if asked > MOST_WORKSPACES {
            break;
        }
        let Some(workspace) = ask(&dir) else {
            continue;
        };
        known.extend(workspace.members);
        let own: Vec<PathBuf> = workspace
            .folders
            .into_iter()
            .filter(|f| f.is_absolute() && !found.contains(f))
            .collect();
        if own.is_empty() {
            continue;
        }
        // Without an answer for the checkout, nobody knows who else uses it.
        let Some(theirs) = ask(&source.join(&package)) else {
            continue;
        };
        found.extend(own.into_iter().filter(|f| !theirs.folders.contains(f)));
    }
    found
}

/// The folders of `clone`, relative to it, that hold a tracked `Cargo.toml`,
/// outermost first.
fn packages(clone: &Path) -> Vec<PathBuf> {
    let Ok(out) = Command::new("git")
        .args(["ls-files", "-z", "--", ":(glob)**/Cargo.toml"])
        .current_dir(clone)
        .output()
    else {
        return Vec::new();
    };
    // A copy without git has its own `Cargo.toml` at most.
    if !out.status.success() && clone.join("Cargo.toml").is_file() {
        return vec![PathBuf::new()];
    }
    let mut found: Vec<PathBuf> = String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .filter_map(|p| Some(Path::new(p).parent()?.to_path_buf()))
        .collect();
    found.sort_by_key(|p| (p.components().count(), p.clone()));
    found
}

/// Why a build folder was kept.
#[derive(Debug, PartialEq, Eq)]
pub enum Kept {
    Missing,
    /// A link, which could lead anywhere.
    Link,
    /// Not made by cargo, as far as anyone can tell.
    NoMark,
    /// It holds something that must stay.
    HoldsOther,
    InUse,
    Failed(String),
}

/// Remove `folder` with everything in it, unless a reason to keep it is found.
/// `stay` are folders that must never go with it. `in_use` says whether a
/// program works inside a folder.
pub fn remove(
    folder: &Path,
    stay: &[&Path],
    mut in_use: impl FnMut(&Path) -> bool,
) -> Result<(), Kept> {
    let about = fs::symlink_metadata(folder).map_err(|_| Kept::Missing)?;
    if about.file_type().is_symlink() {
        return Err(Kept::Link);
    }
    // Also resolves links further up, so the comparison below holds.
    let folder = fs::canonicalize(folder).map_err(|e| Kept::Failed(e.to_string()))?;
    let marked = fs::read_to_string(folder.join("CACHEDIR.TAG"))
        .is_ok_and(|tag| tag.lines().next() == Some(MARK));
    if !about.is_dir() || !marked {
        return Err(Kept::NoMark);
    }
    if stay
        .iter()
        .any(|s| fs::canonicalize(s).is_ok_and(|s| s.starts_with(&folder)))
    {
        return Err(Kept::HoldsOther);
    }
    // Held until the folder is gone, so no build can start in it meanwhile.
    let _locks = take_locks(&folder).ok_or(Kept::InUse)?;
    if in_use(&folder) {
        return Err(Kept::InUse);
    }
    super::remove_tree_paced(&folder).map_err(|e| Kept::Failed(e.to_string()))
}

/// What a stopped session started may take a moment to end.
const TRIES: [u64; 3] = [2, 20, 120];

/// On a thread of its own: [`remove`] each of `folders`, which the discarded
/// workspace used, and the build folders of the app copies in the scratch
/// folder of `session_id`. What became of each is logged. `trashed` is where
/// the workspace is now; a program that still works there counts as using them.
pub fn spawn_removal(
    mut folders: Vec<PathBuf>,
    trashed: PathBuf,
    source: PathBuf,
    session_id: String,
) {
    let work = move || {
        let scratch = super::scratch::root().and_then(|r| super::scratch::folder(&r, &session_id));
        if let Some(scratch) = &scratch {
            folders.extend(super::scratch::build_folders_in(
                scratch, &source, ask_cargo,
            ));
        }
        let home = crate::paths::root();
        let stay: Vec<&Path> = [
            Some(trashed.as_path()),
            Some(source.as_path()),
            home.as_deref(),
            scratch.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        for folder in &folders {
            let mut result = Err(Kept::InUse);
            for wait in TRIES {
                std::thread::sleep(std::time::Duration::from_secs(wait));
                let mut busy = super::migrate::in_use_probe();
                result = remove(folder, &stay, |f| busy(f) || busy(&trashed));
                if result != Err(Kept::InUse) {
                    break;
                }
            }
            match result {
                Ok(()) => info!("Discard: removed the build folder {}", folder.display()),
                Err(Kept::Missing) => {}
                Err(why) => warn!(
                    "Discard: kept the build folder {}: {why:?}",
                    folder.display()
                ),
            }
        }
    };
    if let Err(e) = std::thread::Builder::new()
        .name("allele-build-folders".to_string())
        .spawn(work)
    {
        warn!("Could not start removing build folders: {e}");
    }
}

/// The locks of every profile in `folder` (`debug`, `<target>/release`, …), or
/// `None` when a build holds one.
fn take_locks(folder: &Path) -> Option<Vec<File>> {
    let mut locks = Vec::new();
    let mut look_in = vec![(folder.to_path_buf(), 0)];
    while let Some((dir, depth)) = look_in.pop() {
        for entry in fs::read_dir(&dir).ok()? {
            let entry = entry.ok()?;
            if depth > 0 && is_lock(&entry.file_name()) {
                let lock = File::open(entry.path()).ok()?;
                // SAFETY: the descriptor is open for as long as `lock`.
                let got = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                if got != 0 {
                    return None;
                }
                locks.push(lock);
            } else if depth < 2 && entry.file_type().ok()?.is_dir() {
                look_in.push((entry.path(), depth + 1));
            }
        }
    }
    Some(locks)
}

/// Which file a build locks depends on cargo's version: `.cargo-lock` up to
/// 1.94, `.cargo-build-lock` and `.cargo-artifact-lock` in 1.100. Any name of
/// that kind counts, so that a new one does too.
fn is_lock(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    name.starts_with(".cargo") && name.ends_with("lock")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(members: &[&Path], folders: &[&Path]) -> Workspace {
        let all = |p: &[&Path]| p.iter().map(|p| p.to_path_buf()).collect();
        Workspace {
            members: all(members),
            folders: all(folders),
        }
    }

    /// A repository with a `Cargo.toml` in each of `packages`.
    fn repository(at: &Path, packages: &[&str]) {
        for package in packages {
            fs::create_dir_all(at.join(package)).unwrap();
            fs::write(at.join(package).join("Cargo.toml"), "").unwrap();
        }
        for args in [&["init", "-q"][..], &["add", "-A"]] {
            let done = Command::new("git").args(args).current_dir(at).status();
            assert!(done.unwrap().success());
        }
    }

    fn build_folder(at: &Path) -> PathBuf {
        fs::create_dir_all(at.join("debug/deps")).unwrap();
        fs::write(at.join("CACHEDIR.TAG"), format!("{MARK}\n# cargo\n")).unwrap();
        fs::write(at.join("debug/.cargo-lock"), "").unwrap();
        fs::write(at.join("debug/deps/bread"), "x").unwrap();
        at.to_path_buf()
    }

    #[test]
    fn a_clone_owns_the_folders_only_it_uses() {
        let tmp = tempfile::tempdir().unwrap();
        let (clone, source) = (tmp.path().join("clone"), tmp.path().join("source"));
        repository(&clone, &["", "crates/dough", "tools", "new"]);
        let own = tmp.path().join("builds/1");
        let shared = tmp.path().join("builds/shared");
        let unsure = tmp.path().join("builds/new");
        let asked = std::cell::RefCell::new(Vec::new());
        let found = of_clone(&clone, &source, |dir| {
            asked.borrow_mut().push(dir.to_path_buf());
            let target = clone.join("target");
            let theirs = tmp.path().join("builds/2");
            // `join("")` leaves a slash at the end, which `==` ignores.
            Some(if dir == clone {
                // A path that isn't whole would mean this program's folder.
                let part = Path::new("part");
                let member = clone.join("crates/dough");
                workspace(&[&clone, &member], &[&own, &target, part])
            } else if dir == clone.join("tools") {
                workspace(&[dir], &[&shared])
            } else if dir == clone.join("new") {
                workspace(&[dir], &[&unsure])
            } else if dir == source {
                workspace(&[dir], &[&theirs])
            } else if dir == source.join("tools") {
                workspace(&[dir], &[&shared])
            } else {
                return None;
            })
        });
        assert_eq!(found, [own]);
        let member = clone.join("crates/dough");
        assert!(
            !asked.borrow().contains(&member),
            "a member was asked about"
        );
    }

    #[test]
    fn without_cargo_nothing_is_found() {
        let tmp = tempfile::tempdir().unwrap();
        repository(tmp.path(), &[""]);
        assert!(of_clone(tmp.path(), tmp.path(), |_| None).is_empty());
    }

    #[test]
    fn cargos_answer_is_read_with_and_without_a_build_folder() {
        let answer = br#"{"packages":[{"manifest_path":"/w/a/Cargo.toml"}],
            "target_directory":"/w/target","build_directory":"/b/1"}"#;
        assert_eq!(
            read_answer(answer),
            Some(workspace(
                &[Path::new("/w/a")],
                &[Path::new("/b/1"), Path::new("/w/target")]
            ))
        );
        let older = br#"{"packages":[],"target_directory":"/t"}"#;
        assert_eq!(read_answer(older), Some(workspace(&[], &[Path::new("/t")])));
        assert_eq!(read_answer(b"error: no"), None);
    }

    #[test]
    fn a_folder_nobody_uses_goes() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = build_folder(&tmp.path().join("1"));
        let other = build_folder(&tmp.path().join("2"));
        assert_eq!(remove(&folder, &[&other], |_| false), Ok(()));
        assert!(!folder.exists());
        assert!(other.join("debug/deps/bread").exists());
        assert_eq!(remove(&folder, &[], |_| false), Err(Kept::Missing));
    }

    #[test]
    fn a_folder_without_cargos_mark_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = build_folder(&tmp.path().join("1"));
        for tag in [Some("Signature: something else"), None] {
            match tag {
                Some(tag) => fs::write(folder.join("CACHEDIR.TAG"), tag).unwrap(),
                None => fs::remove_file(folder.join("CACHEDIR.TAG")).unwrap(),
            }
            assert_eq!(remove(&folder, &[], |_| false), Err(Kept::NoMark));
        }
        assert!(folder.join("debug/deps/bread").exists());
    }

    #[test]
    fn a_link_and_a_folder_around_something_else_stay() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = build_folder(&tmp.path().join("1"));
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&folder, &link).unwrap();
        assert_eq!(remove(&link, &[], |_| false), Err(Kept::Link));
        let inside = folder.join("debug/deps");
        assert_eq!(
            remove(&folder, &[&inside], |_| false),
            Err(Kept::HoldsOther)
        );
        assert!(folder.join("debug/deps/bread").exists());
    }

    #[test]
    fn a_folder_in_use_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = build_folder(&tmp.path().join("1"));
        assert_eq!(remove(&folder, &[], |_| true), Err(Kept::InUse));

        // Every name cargo has had, also for another kind of computer, one
        // level further down.
        for lock in [
            "debug/.cargo-lock",
            "debug/.cargo-build-lock",
            "release/.cargo-artifact-lock",
            "aarch64-apple-darwin/release/.cargo-build-lock",
        ] {
            let lock = folder.join(lock);
            fs::create_dir_all(lock.parent().unwrap()).unwrap();
            let build = File::create(&lock).unwrap();
            // SAFETY: the descriptor is open for as long as `build`.
            assert_eq!(unsafe { libc::flock(build.as_raw_fd(), libc::LOCK_EX) }, 0);
            assert_eq!(
                remove(&folder, &[], |_| false),
                Err(Kept::InUse),
                "{lock:?}"
            );
            drop(build);
            fs::remove_file(&lock).unwrap();
        }
        assert!(folder.join("debug/deps/bread").exists());
        // A program that another test starts holds a copy of a lock for a
        // moment, until it runs.
        let removed = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            remove(&folder, &[], |_| false) == Ok(())
        });
        assert!(removed && !folder.exists());
    }
}
