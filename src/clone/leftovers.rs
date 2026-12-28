//! Cargo build folders whose workspace is gone, removed once a day (DEV-1903).
//!
//! Discarding a session takes its build folder along ([`super::build_folders`]).
//! Some stay behind all the same: those of sessions discarded before Allele did
//! that, and those of app copies that an agent made in its scratch folder and
//! deleted again.
//!
//! Only cargo's own layout is looked at, `<place>/xx/xxxxxxxxxxxxxx`, which it
//! makes for `{workspace-path-hash}`. Such a folder belongs to one workspace, so
//! nobody else loses anything. The hash can't be turned back into a path, but
//! what was built names it. A folder goes only when that workspace lay where
//! Allele keeps sessions or Claude Code its scratch folders, and is gone. What
//! can't be settled stays.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::build_folders::{self, Workspace};
use crate::app_state::AppState;

/// A folder that changed more recently is left for another day.
const IDLE: Duration = Duration::from_secs(24 * 60 * 60);

/// How often the running app asks whether a sweep is due, and when it first
/// does: not while the app is still opening its sessions.
const LOOK_EVERY: Duration = Duration::from_secs(60 * 60);
const FIRST_LOOK: Duration = Duration::from_secs(10 * 60);

/// More of an object file than this is not read; its name is near the start of
/// the debug information, and most are far smaller.
const MOST_READ: u64 = 8 * 1024 * 1024;

/// Where workspaces come and go.
pub struct Places {
    /// Allele's sessions: `<sessions>/<project>/<id>`.
    pub sessions: Option<PathBuf>,
    /// Claude Code's scratch folders: `<scratch>/<number>/scratchpad/<copy>`.
    pub scratch: Option<PathBuf>,
}

impl Places {
    /// Every spelling of the places that are there. Of one that can't be
    /// reached, such as a drive that isn't connected, nothing can be said.
    fn reachable(&self) -> Vec<(String, Shape)> {
        let mut all = Vec::new();
        for (place, shape) in [
            (&self.sessions, Shape::Session),
            (&self.scratch, Shape::Scratch),
        ] {
            let Some(place) = place.as_ref().filter(|p| p.is_dir()) else {
                continue;
            };
            for path in [Some(place.clone()), fs::canonicalize(place).ok()] {
                let Some(path) = path.as_ref().and_then(|p| p.to_str()) else {
                    continue;
                };
                let entry = (format!("{}/", path.trim_end_matches('/')), shape);
                if !all.contains(&entry) {
                    all.push(entry);
                }
            }
        }
        all
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Session,
    Scratch,
}

/// The workspace that `path`, a whole path, lies in, if that is in one of
/// `places`.
fn workspace_of(path: &[u8], places: &[(String, Shape)]) -> Option<PathBuf> {
    places.iter().find_map(|(place, shape)| {
        let rest = path.strip_prefix(place.as_bytes())?;
        let rest = std::str::from_utf8(rest).ok()?;
        let parts: Vec<&str> = rest.split('/').collect();
        let depth = match shape {
            Shape::Session => 2,
            Shape::Scratch if parts.get(1) == Some(&"scratchpad") => 3,
            Shape::Scratch => return None,
        };
        let own = parts.get(..depth)?;
        // `..` would lead somewhere else.
        if own.iter().any(|p| p.is_empty() || *p == "..") {
            return None;
        }
        Some(Path::new(place).join(own.join("/")))
    })
}

/// What a build folder says about its workspace.
#[derive(Debug, PartialEq, Eq)]
enum Origin {
    /// It lay in one of the places. More than one when something is odd.
    Known(HashSet<PathBuf>),
    /// Somewhere else, or it doesn't say.
    Unknown,
}

const MANIFEST: &[u8] = b"# env-dep:CARGO_MANIFEST_DIR=";

/// Read who `folder` was built for. First the folders of the packages that
/// were compiled, which cargo's `.d` files note when the code asks for them.
/// Without any, the first object file that names a place: its debug
/// information holds the folder the compiler ran in.
fn origin(folder: &Path, places: &[(String, Shape)], cargo_home: Option<&Path>) -> Origin {
    let mut named = HashSet::new();
    let mut objects = Vec::new();
    let mut look_in = vec![folder.to_path_buf()];
    while let Some(dir) = look_in.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            return Origin::Unknown;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                look_in.push(path);
                continue;
            }
            match path.extension().and_then(|e| e.to_str()) {
                Some("o") => objects.push(path),
                Some("d") => {
                    for line in fs::read(&path).unwrap_or_default().split(|b| *b == b'\n') {
                        let Some(dir) = line.strip_prefix(MANIFEST) else {
                            continue;
                        };
                        if let Some(workspace) = workspace_of(dir, places) {
                            named.insert(workspace);
                        } else if !cargo_home.is_some_and(|home| {
                            dir.starts_with(home.as_os_str().as_encoded_bytes())
                        }) {
                            return Origin::Unknown;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if named.is_empty() {
        named.extend(objects.iter().find_map(|o| named_in(o, places)));
    }
    if named.is_empty() {
        Origin::Unknown
    } else {
        Origin::Known(named)
    }
}

/// The first workspace that the object file `path` names. Only a text with a
/// zero before and after it counts, as in debug information: elsewhere texts
/// follow each other without a gap, and half a path would look like one that
/// is gone.
fn named_in(path: &Path, places: &[(String, Shape)]) -> Option<PathBuf> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let file = fs::File::open(path).ok()?;
    file.take(MOST_READ).read_to_end(&mut bytes).ok()?;
    places.iter().find_map(|(place, _)| {
        memchr::memmem::find_iter(&bytes, place.as_bytes())
            .filter(|at| *at > 0 && bytes[at - 1] == 0)
            .find_map(|at| {
                let len = memchr::memchr(0, &bytes[at..])?;
                workspace_of(&bytes[at..at + len], places)
            })
    })
}

/// The place `folder` lies in, when cargo named it after a workspace's hash.
fn place_of(folder: &Path) -> Option<PathBuf> {
    let hex = |p: &Path, len: usize| {
        p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            n.len() == len
                && n.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    };
    let parent = folder.parent()?;
    (hex(folder, 14) && hex(parent, 2)).then(|| parent.parent().map(Path::to_path_buf))?
}

/// Where this Mac keeps build folders: what cargo says for the projects in
/// `sources`, and the places the user added.
fn build_places(
    sources: &[PathBuf],
    more: &[String],
    ask: impl Fn(&Path) -> Option<Workspace>,
) -> Vec<PathBuf> {
    let home = dirs::home_dir();
    let added = more.iter().map(|m| match (m.strip_prefix("~/"), &home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(m),
    });
    let named = sources
        .iter()
        .filter(|s| s.join("Cargo.toml").is_file())
        .filter_map(|s| ask(s))
        .flat_map(|w| w.folders)
        .filter_map(|f| place_of(&f));
    let mut all: Vec<PathBuf> = Vec::new();
    for place in named.chain(added).filter(|p| p.is_absolute()) {
        if let Ok(place) = fs::canonicalize(place) {
            if !all.contains(&place) {
                all.push(place);
            }
        }
    }
    all
}

/// The build folders in `place`.
fn folders_in(place: &Path) -> Vec<PathBuf> {
    let inside = |dir: &Path| -> Vec<PathBuf> {
        let mut all: Vec<PathBuf> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        all.sort();
        all
    };
    inside(place)
        .iter()
        .flat_map(|d| inside(d))
        .filter(|f| place_of(f).is_some())
        .collect()
}

/// Whether anything near the top of `folder` changed after `since`. A build
/// adds files there, three levels down at the deepest.
fn changed_after(folder: &Path, since: SystemTime) -> bool {
    let mut look_in = vec![(folder.to_path_buf(), 0)];
    while let Some((path, depth)) = look_in.pop() {
        let Ok(about) = fs::symlink_metadata(&path) else {
            return true;
        };
        if about.modified().map_or(true, |m| m > since) {
            return true;
        }
        if about.is_dir() && depth < 3 {
            let Ok(entries) = fs::read_dir(&path) else {
                return true;
            };
            look_in.extend(entries.flatten().map(|e| (e.path(), depth + 1)));
        }
    }
    false
}

/// What `folder` takes on the disk. A file with several names counts once.
fn size_of(folder: &Path) -> u64 {
    let mut seen = HashSet::new();
    let mut bytes = 0;
    let mut look_in = vec![folder.to_path_buf()];
    while let Some(path) = look_in.pop() {
        let Ok(about) = fs::symlink_metadata(&path) else {
            continue;
        };
        if about.nlink() < 2 || about.is_dir() || seen.insert(about.ino()) {
            bytes += about.blocks() * 512;
        }
        if about.is_dir() {
            look_in.extend(
                fs::read_dir(&path)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path()),
            );
        }
    }
    bytes
}

/// A build folder that nobody needs any more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leftover {
    pub folder: PathBuf,
    /// Where its workspace was.
    pub workspace: PathBuf,
    pub bytes: u64,
}

/// The build folders in `build_places` whose workspace is gone. Changes
/// nothing.
fn find(build_places: &[PathBuf], places: &Places, now: SystemTime) -> Vec<Leftover> {
    let reachable = places.reachable();
    let Some(since) = now.checked_sub(IDLE).filter(|_| !reachable.is_empty()) else {
        return Vec::new();
    };
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(dirs::home_dir()?.join(".cargo")));
    let mut found = Vec::new();
    for folder in build_places.iter().flat_map(|p| folders_in(p)) {
        if changed_after(&folder, since) {
            continue;
        }
        let Origin::Known(workspaces) = origin(&folder, &reachable, cargo_home.as_deref()) else {
            continue;
        };
        // Only "not found" means gone. Any other error says nothing.
        let gone = workspaces.iter().all(|w| {
            fs::symlink_metadata(w).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        });
        let Some(workspace) = workspaces.into_iter().min().filter(|_| gone) else {
            continue;
        };
        found.push(Leftover {
            bytes: size_of(&folder),
            folder,
            workspace,
        });
    }
    found
}

/// What the last sweeps did, kept in `clean-up.json` in Allele's folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// When the last sweep looked, in seconds since 1970.
    pub looked_at: u64,
    /// The last sweep that removed something.
    #[serde(default)]
    pub removed_at: u64,
    #[serde(default)]
    pub removed: Vec<Leftover>,
}

impl Report {
    pub fn file() -> Option<PathBuf> {
        crate::paths::allele_dir().map(|d| d.join("clean-up.json"))
    }

    pub fn read(file: &Path) -> Self {
        fs::read(file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn write(&self, file: &Path) -> std::io::Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let new = file.with_extension("json.tmp");
        fs::write(&new, json)?;
        fs::rename(&new, file)
    }

    /// A clock that was set back must not stop the sweep for good.
    fn is_due(&self, now: u64) -> bool {
        now < self.looked_at || now - self.looked_at >= IDLE.as_secs()
    }

    pub fn bytes(&self) -> u64 {
        self.removed.iter().map(|l| l.bytes).sum()
    }
}

/// Find and remove, and note it in `file`.
fn sweep(build_places: &[PathBuf], places: &Places, stay: &[&Path], now: SystemTime, file: &Path) {
    let seconds = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut report = Report::read(file);
    report.looked_at = seconds;
    // Noted first: a sweep that is cut off is not started again at every
    // launch.
    if let Err(e) = report.write(file) {
        warn!("Clean-up: could not write {}: {e}", file.display());
        return;
    }
    let mut removed = Vec::new();
    for leftover in find(build_places, places, now) {
        let in_use = super::migrate::in_use_probe();
        match build_folders::remove(&leftover.folder, stay, in_use) {
            Ok(()) => {
                info!(
                    "Clean-up: removed the build folder {} ({}), its workspace {} is gone",
                    leftover.folder.display(),
                    crate::reader::human_size(leftover.bytes),
                    leftover.workspace.display()
                );
                removed.push(leftover);
            }
            Err(why) => info!(
                "Clean-up: kept the build folder {}: {why:?}",
                leftover.folder.display()
            ),
        }
    }
    if removed.is_empty() {
        return;
    }
    report.removed_at = seconds;
    report.removed = removed;
    info!(
        "Clean-up: {} build folder(s) removed, {} given back",
        report.removed.len(),
        crate::reader::human_size(report.bytes())
    );
    if let Err(e) = report.write(file) {
        warn!("Clean-up: could not write {}: {e}", file.display());
    }
}

/// Set while a sweep runs. Allele may have several windows.
static SWEEPING: AtomicBool = AtomicBool::new(false);

/// Sweep once a day while the app runs, unless the setting is off.
pub(crate) fn spawn(cx: &mut gpui::Context<AppState>) {
    cx.spawn(async move |this, cx| {
        let mut wait = FIRST_LOOK;
        loop {
            cx.background_executor().timer(wait).await;
            wait = LOOK_EVERY;
            let Ok((on, more, sources)) = this.update(cx, |state, _cx| {
                (
                    state.user_settings.discard_cleans_up,
                    state.user_settings.build_folder_places.clone(),
                    state
                        .projects
                        .iter()
                        .map(|p| p.source_path.clone())
                        .collect::<Vec<_>>(),
                )
            }) else {
                break;
            };
            if !on || SWEEPING.swap(true, Ordering::AcqRel) {
                continue;
            }
            cx.background_executor()
                .spawn(async move { sweep_if_due(&sources, &more) })
                .await;
            SWEEPING.store(false, Ordering::Release);
        }
    })
    .detach();
}

fn sweep_if_due(sources: &[PathBuf], more: &[String]) {
    let now = SystemTime::now();
    let seconds = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let Some(file) = Report::file() else {
        return;
    };
    if !Report::read(&file).is_due(seconds) {
        return;
    }
    let places = Places {
        sessions: crate::paths::sessions_root(),
        scratch: super::scratch::root(),
    };
    let home = crate::paths::root();
    let stay: Vec<&Path> = sources
        .iter()
        .chain(&home)
        .chain(&places.scratch)
        .map(PathBuf::as_path)
        .collect();
    let build_places = build_places(sources, more, build_folders::ask_cargo);
    sweep(&build_places, &places, &stay, now, &file);
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n";

    /// A build place, a sessions place and a scratch place.
    struct Mac {
        tmp: tempfile::TempDir,
        places: Places,
    }

    impl Mac {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let at = |p: &str| {
                let p = fs::canonicalize(tmp.path()).unwrap().join(p);
                fs::create_dir_all(&p).unwrap();
                p
            };
            let places = Places {
                sessions: Some(at("sessions")),
                scratch: Some(at("scratch")),
            };
            at("builds");
            Self { tmp, places }
        }

        fn at(&self, p: &str) -> PathBuf {
            fs::canonicalize(self.tmp.path()).unwrap().join(p)
        }

        /// A build folder `name`, with `file` holding `text`.
        fn built(&self, name: &str, file: &str, text: &str) -> PathBuf {
            let folder = self.at("builds").join(name);
            fs::create_dir_all(folder.join("debug/deps")).unwrap();
            fs::write(folder.join("CACHEDIR.TAG"), TAG).unwrap();
            fs::write(folder.join("debug/deps").join(file), text).unwrap();
            folder
        }

        /// One that a workspace at `path` was built into, by its `.d` file.
        fn built_for(&self, name: &str, path: &Path) -> PathBuf {
            let text = format!("x: y\n\n# env-dep:CARGO_MANIFEST_DIR={}\n", path.display());
            self.built(name, "bread.d", &text)
        }

        fn session(&self, id: &str) -> PathBuf {
            self.at("sessions/bakery").join(id)
        }

        fn find(&self, now: SystemTime) -> Vec<PathBuf> {
            find(&[self.at("builds")], &self.places, now)
                .into_iter()
                .map(|l| l.folder)
                .collect()
        }
    }

    fn later() -> SystemTime {
        SystemTime::now() + IDLE + Duration::from_secs(60)
    }

    #[test]
    fn only_folders_of_workspaces_that_are_gone_are_found() {
        let mac = Mac::new();
        let gone = mac.built_for("00/00000000000001", &mac.session("aaaa").join("crates/x"));
        let there = mac.session("bbbb");
        fs::create_dir_all(&there).unwrap();
        // The package went, its workspace is still there.
        mac.built_for("00/00000000000002", &there.join("crates/x"));
        // Not a place where workspaces come and go.
        mac.built_for("00/00000000000003", &mac.at("elsewhere/bakery"));
        mac.built("00/00000000000004", "bread.d", "says nothing");
        let copy = mac.at("scratch/12/scratchpad/copy");
        let copied = mac.built_for("00/00000000000005", &copy);
        mac.built_for("00/00000000000006", &mac.at("scratch/12/other/copy"));
        assert_eq!(mac.find(later()), [gone, copied.clone()]);

        fs::create_dir_all(&copy).unwrap();
        assert!(!mac.find(later()).contains(&copied));
    }

    #[test]
    fn one_workspace_that_is_there_or_elsewhere_keeps_the_folder() {
        let mac = Mac::new();
        let there = mac.session("bbbb");
        fs::create_dir_all(&there).unwrap();
        for (n, other) in [there, mac.at("elsewhere")].iter().enumerate() {
            let folder = mac.built_for(&format!("0{n}/00000000000001"), &mac.session("aaaa"));
            let text = format!("# env-dep:CARGO_MANIFEST_DIR={}\n", other.display());
            fs::write(folder.join("debug/deps/dough.d"), text).unwrap();
        }
        assert!(mac.find(later()).is_empty());
    }

    #[test]
    fn a_package_from_cargos_own_folder_says_nothing_about_the_workspace() {
        let mac = Mac::new();
        let home = mac.at("cargo-home");
        let folder = mac.built_for("00/00000000000001", &mac.session("aaaa"));
        let text = format!(
            "# env-dep:CARGO_MANIFEST_DIR={}/registry/src/x\n",
            home.display()
        );
        fs::write(folder.join("debug/deps/libc.d"), text).unwrap();
        let reachable = mac.places.reachable();
        assert_eq!(
            origin(&folder, &reachable, Some(&home)),
            Origin::Known([mac.session("aaaa")].into())
        );
        assert_eq!(origin(&folder, &reachable, None), Origin::Unknown);
    }

    #[test]
    fn an_object_file_names_the_workspace_when_no_d_file_does() {
        let mac = Mac::new();
        let text = |id: &str| format!("\u{1}\u{2}clang\0{}\0src/x", mac.session(id).display());
        let gone = mac.built("00/00000000000001", "bread.o", &text("aaaa"));
        fs::create_dir_all(mac.session("bbbb")).unwrap();
        mac.built("00/00000000000002", "bread.o", &text("bbbb"));
        // Half a name, or one that runs into the next text, is not a name.
        let path = mac.session("cccc").display().to_string();
        mac.built("00/00000000000003", "bread.o", &format!("\0{path}"));
        mac.built("00/00000000000004", "bread.o", &format!("x{path}\0"));
        assert_eq!(mac.find(later()), [gone]);
    }

    #[test]
    fn nothing_is_gone_in_a_place_that_cant_be_reached() {
        let mut mac = Mac::new();
        mac.built_for("00/00000000000001", &mac.session("aaaa"));
        mac.built_for("00/00000000000002", &mac.at("scratch/12/scratchpad/copy"));
        assert_eq!(mac.find(later()).len(), 2);
        fs::remove_dir_all(mac.at("sessions")).unwrap();
        assert_eq!(mac.find(later()).len(), 1);
        mac.places.scratch = None;
        assert!(mac.find(later()).is_empty());
    }

    #[test]
    fn a_folder_that_changed_within_a_day_waits() {
        let mac = Mac::new();
        let folder = mac.built_for("00/00000000000001", &mac.session("aaaa"));
        assert!(mac.find(SystemTime::now()).is_empty());
        assert_eq!(mac.find(later()), std::slice::from_ref(&folder));
        // A new file deep down is enough.
        let new = folder.join("debug/deps/new.o");
        let file = fs::File::create(new).unwrap();
        file.set_modified(later()).unwrap();
        assert!(mac.find(later()).is_empty());
    }

    #[test]
    fn only_cargos_layout_counts() {
        let place = Path::new("/b");
        assert_eq!(
            place_of(&place.join("0a/123456789abcde")).as_deref(),
            Some(place)
        );
        for other in [
            "target",
            "0a/target",
            "0A/123456789abcde",
            "0a/123456789abcdg",
            "0a/123456789abcdef",
            "abc/123456789abcde",
        ] {
            assert_eq!(place_of(&place.join(other)), None, "{other}");
        }
        let mac = Mac::new();
        mac.built_for("shared/target", &mac.session("aaaa"));
        assert!(mac.find(later()).is_empty());
    }

    #[test]
    fn a_path_that_leads_elsewhere_names_no_workspace() {
        let places = [
            ("/s/".to_string(), Shape::Session),
            ("/t/".to_string(), Shape::Scratch),
        ];
        let of = |p: &str| workspace_of(p.as_bytes(), &places);
        assert_eq!(of("/s/bakery/aaaa/src"), Some("/s/bakery/aaaa".into()));
        assert_eq!(
            of("/t/1/scratchpad/my cöpy/src"),
            Some("/t/1/scratchpad/my cöpy".into())
        );
        assert_eq!(
            of("/t/12/scratchpad/copy/src"),
            Some("/t/12/scratchpad/copy".into())
        );
        for none in [
            "/s/bakery",
            "/s/bakery/",
            "/s/bakery/../x",
            "/t/12/scratchpad",
            "/t/12/tasks/copy",
            "/x/bakery/aaaa",
        ] {
            assert_eq!(of(none), None, "{none}");
        }
    }

    #[test]
    fn places_come_from_cargo_and_from_the_settings() {
        let mac = Mac::new();
        let source = mac.at("source");
        fs::create_dir_all(&source).unwrap();
        let more = mac.at("more");
        fs::create_dir_all(&more).unwrap();
        let own = mac.at("builds").join("0a/123456789abcde");
        let ask = |_: &Path| {
            Some(Workspace {
                members: Vec::new(),
                folders: vec![own.clone(), mac.at("source/target")],
            })
        };
        let added = [
            more.to_string_lossy().into_owned(),
            // There, but not a whole path.
            "src".to_string(),
            mac.at("missing").to_string_lossy().into_owned(),
        ];
        // Without a Cargo.toml, cargo is not asked.
        let sources = [source.clone()];
        assert_eq!(
            build_places(&sources, &added, ask),
            std::slice::from_ref(&more)
        );
        // `~/` is the user's own folder.
        let home = fs::canonicalize(dirs::home_dir().unwrap()).unwrap();
        assert_eq!(build_places(&[], &["~/".to_string()], ask), [home]);
        fs::write(source.join("Cargo.toml"), "").unwrap();
        assert_eq!(
            build_places(&sources, &added, ask),
            [mac.at("builds"), more]
        );
    }

    #[test]
    fn a_sweep_removes_and_reports_once_a_day() {
        let mac = Mac::new();
        let file = mac.at("clean-up.json");
        let gone = mac.built_for("00/00000000000001", &mac.session("aaaa"));
        fs::write(gone.join("debug/deps/big.rlib"), vec![7; 100_000]).unwrap();
        fs::hard_link(
            gone.join("debug/deps/big.rlib"),
            gone.join("debug/big.rlib"),
        )
        .unwrap();
        let there = mac.session("bbbb");
        fs::create_dir_all(&there).unwrap();
        let kept = mac.built_for("00/00000000000002", &there);
        // Not marked by cargo.
        let unmarked = mac.built_for("00/00000000000003", &mac.session("cccc"));
        fs::remove_file(unmarked.join("CACHEDIR.TAG")).unwrap();

        let now = later();
        assert!(Report::read(&file).is_due(2 * IDLE.as_secs()));
        sweep(&[mac.at("builds")], &mac.places, &[], now, &file);
        assert!(!gone.exists());
        assert!(kept.exists() && unmarked.exists());
        let report = Report::read(&file);
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.removed[0].folder, gone);
        assert_eq!(report.removed[0].workspace, mac.session("aaaa"));
        assert!((100_000..200_000).contains(&report.bytes()), "{report:?}");
        assert_eq!(report.removed_at, report.looked_at);

        let day = IDLE.as_secs();
        assert!(!report.is_due(report.looked_at + day - 1));
        assert!(report.is_due(report.looked_at + day));
        assert!(
            report.is_due(report.looked_at - 1),
            "the clock was set back"
        );

        // A sweep that finds nothing keeps the last report.
        let next = now + IDLE;
        sweep(&[mac.at("builds")], &mac.places, &[], next, &file);
        let second = Report::read(&file);
        assert_eq!(second.removed, report.removed);
        assert_eq!(second.removed_at, report.removed_at);
        assert_eq!(second.looked_at, report.looked_at + day);
    }

    /// Prints what a sweep would remove on this Mac. Removes nothing:
    /// `cargo test --bin Allele -- --ignored what_would_go --nocapture`.
    #[test]
    #[ignore]
    fn what_would_go() {
        let places = Places {
            sessions: dirs::home_dir().map(|h| h.join(".allele/sessions")),
            scratch: super::super::scratch::root(),
        };
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf();
        let from = build_places(&[here], &[], build_folders::ask_cargo);
        let start = std::time::Instant::now();
        let mut bytes = 0;
        for l in find(&from, &places, SystemTime::now()) {
            bytes += l.bytes;
            println!(
                "{} {} {}",
                l.folder.display(),
                crate::reader::human_size(l.bytes),
                l.workspace.display()
            );
        }
        println!(
            "{from:?}: {} in {:?}",
            crate::reader::human_size(bytes),
            start.elapsed()
        );
    }
}
