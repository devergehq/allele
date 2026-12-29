//! An add from the request to the project, with a cloner that never leaves
//! this Mac.

#![cfg(test)]

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

use super::*;
use crate::git::clone::CloneStep;

const WAIT: Duration = Duration::from_secs(20);

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .expect("spawn git");
    assert!(out.status.success(), "git {args:?}");
}

fn repo_at(dir: &Path, url: &str) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    git(dir, &["remote", "add", "origin", url]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(dir, &["update-ref", "refs/remotes/origin/develop", "HEAD"]);
}

/// The app: its projects, and the folder added ones go to.
pub(crate) struct FakeHost {
    folder: PathBuf,
    projects: Mutex<Vec<KnownProject>>,
}

impl FakeHost {
    fn known(&self, name: &str, path: &Path, git_remote: Option<&str>) {
        lock(&self.projects).push(KnownProject {
            summary: ProjectSummary {
                id: format!("id-{name}"),
                name: name.into(),
                source_path: path.display().to_string(),
                session_count: 0,
                git_remote: git_remote.map(Into::into),
                readiness: None,
            },
            source_path: path.to_path_buf(),
            prefs: RepoPrefs::default(),
        });
    }

    pub(crate) fn count(&self) -> usize {
        lock(&self.projects).len()
    }
}

impl ProjectHost for FakeHost {
    fn look(&self) -> Result<HostLook, String> {
        Ok(HostLook {
            projects: lock(&self.projects).clone(),
            folder: self.folder.clone(),
        })
    }

    fn register(&self, project: NewProject) -> Result<ProjectSummary, String> {
        let name = crate::project::Project::name_from_path(&project.path);
        self.known(&name, &project.path, Some(&project.git_remote));
        let mut projects = lock(&self.projects);
        let new = projects.last_mut().expect("just added");
        // Lets a test read which base branch was kept.
        new.summary.session_count = usize::from(project.base_branch.is_some());
        Ok(new.summary.clone())
    }
}

pub(crate) type CloneFn = dyn Fn(&str, &Path) -> Result<(), String> + Send + Sync;

/// Runs `then` for each clone, after a word from `gate` if there is one.
pub(crate) struct FakeCloner {
    urls: Mutex<Vec<String>>,
    clones: AtomicUsize,
    gate: Option<Mutex<Receiver<()>>>,
    then: Box<CloneFn>,
}

impl Cloner for FakeCloner {
    fn clone(
        &self,
        url: &str,
        dest: &Path,
        progress: &mut dyn FnMut(CloneProgress),
    ) -> Result<(), String> {
        self.clones.fetch_add(1, Ordering::SeqCst);
        lock(&self.urls).push(url.into());
        progress(CloneProgress {
            step: CloneStep::Downloading,
            percent: Some(42),
        });
        if let Some(gate) = &self.gate {
            lock(gate).recv_timeout(WAIT).expect("the test lets it go");
        }
        (self.then)(url, dest)
    }
}

pub(crate) struct World {
    dir: tempfile::TempDir,
    pub(crate) host: Arc<FakeHost>,
    cloner: Arc<FakeCloner>,
    pub(crate) adds: ProjectAdds,
    /// Lets one gated clone go on.
    pub(crate) go: Sender<()>,
}

impl World {
    pub(crate) fn new(
        gated: bool,
        then: impl Fn(&str, &Path) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(FakeHost {
            folder: dir.path().join("Added"),
            projects: Mutex::default(),
        });
        let (go, gate) = channel();
        let cloner = Arc::new(FakeCloner {
            urls: Mutex::default(),
            clones: AtomicUsize::new(0),
            gate: gated.then(|| Mutex::new(gate)),
            then: Box::new(then),
        });
        let adds = ProjectAdds::new(host.clone(), cloner.clone());
        Self {
            dir,
            host,
            cloner,
            adds,
            go,
        }
    }

    /// With the real cloner.
    pub(crate) fn with_git() -> Self {
        let mut world = Self::new(false, clones_fine);
        world.adds = ProjectAdds::new(world.host.clone(), Arc::new(GitCloner));
        world
    }

    pub(crate) fn clones(&self) -> usize {
        self.cloner.clones.load(Ordering::SeqCst)
    }

    /// What is in the folder for added projects.
    pub(crate) fn folder(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.host.folder)
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }
}

pub(crate) fn clones_fine(url: &str, dest: &Path) -> Result<(), String> {
    repo_at(dest, url);
    Ok(())
}

pub(crate) fn request(url: &str) -> AddProject {
    AddProject {
        repository: CloneAddress::from_url(url).expect("an address"),
        name: "app".into(),
        base_branch: None,
    }
}

pub(crate) const URL: &str = "git@github.com:Org/App.git";

fn wait_for(asked: &mut Asked, what: impl Fn(&AddUpdate) -> bool) -> AddUpdate {
    crate::rt::handle().block_on(async {
        tokio::time::timeout(WAIT, asked.updates.wait_for(|u| what(u)))
            .await
            .expect("in time")
            .expect("the add says how it ended")
            .clone()
    })
}

fn end_of(mut asked: Asked) -> AddUpdate {
    wait_for(&mut asked, AddUpdate::is_final)
}

fn added(update: AddUpdate) -> (ProjectSummary, bool) {
    match update {
        AddUpdate::Added { project, already } => (*project, already),
        other => panic!("expected a project, got {other:?}"),
    }
}

fn failure(update: AddUpdate) -> String {
    match update {
        AddUpdate::Failed { message } => message,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn a_new_project_is_cloned_into_the_folder_and_registered() {
    let w = World::new(false, clones_fine);
    let (project, already) = added(end_of(w.adds.ask(request(URL)).ok().unwrap()));
    assert!(!already);
    assert_eq!(project.name, "App");
    assert_eq!(project.git_remote.as_deref(), Some("github.com/org/app"));
    assert_eq!(w.folder(), ["App"], "and nothing temporary is left");
    assert_eq!(*lock(&w.cloner.urls), [URL]);
}

#[test]
fn a_base_branch_is_kept_only_when_the_clone_has_it() {
    for (branch, kept) in [("develop", 1), ("never-pushed", 0), ("--upload-pack=x", 0)] {
        let w = World::new(false, clones_fine);
        let mut ask = request(URL);
        ask.base_branch = Some(branch.into());
        let (project, _) = added(end_of(w.adds.ask(ask).ok().unwrap()));
        assert_eq!(project.session_count, kept, "{branch}");
    }
}

#[test]
fn a_project_that_is_there_is_returned_without_a_clone() {
    let w = World::new(false, clones_fine);
    // Read from its folder: nothing was in memory yet.
    let here = w.dir.path().join("elsewhere");
    repo_at(&here, "https://alice:s3cret@github.com/org/app");
    w.host.known("other-name", &here, None);
    let (project, already) = added(end_of(w.adds.ask(request(URL)).ok().unwrap()));
    assert!(already);
    assert_eq!(project.id, "id-other-name");
    assert_eq!(project.git_remote.as_deref(), Some("github.com/org/app"));
    assert_eq!(w.clones(), 0);
    assert_eq!(w.host.count(), 1);
}

#[test]
fn a_project_on_a_disk_that_is_not_connected_is_still_found() {
    let w = World::new(false, clones_fine);
    let gone = w.dir.path().join("gone");
    w.host.known("x", &gone, Some("github.com/org/app"));
    let (_, already) = added(end_of(w.adds.ask(request(URL)).ok().unwrap()));
    assert!(already);
    assert_eq!(w.clones(), 0);
}

/// The lost connection of R-7: whoever asks again follows the same clone.
#[test]
fn asking_again_while_it_clones_does_not_clone_twice() {
    let w = World::new(true, clones_fine);
    let mut first = w.adds.ask(request(URL)).ok().unwrap();
    wait_for(
        &mut first,
        |u| matches!(u, AddUpdate::Cloning { progress } if progress.percent == Some(42)),
    );
    drop(first);

    let second = w
        .adds
        .ask(request("https://github.com/org/app"))
        .ok()
        .unwrap();
    assert!(
        matches!(&*second.updates.borrow(), AddUpdate::Cloning { progress }
            if progress.percent == Some(42)),
        "it says at once how far the clone is"
    );
    w.go.send(()).unwrap();
    assert!(!added(end_of(second)).1);

    let (_, already) = added(end_of(w.adds.ask(request(URL)).ok().unwrap()));
    assert!(already, "asked after the end, the project is there");
    assert_eq!(w.clones(), 1);
    assert_eq!(w.host.count(), 1);
}

#[test]
fn https_is_tried_when_ssh_fails_and_starts_from_an_empty_folder() {
    let w = World::new(false, |url, dest| {
        if url.starts_with("git@") {
            std::fs::create_dir_all(dest).unwrap();
            std::fs::write(dest.join("half"), "").unwrap();
            return Err("Permission denied (publickey).".into());
        }
        assert!(!dest.exists(), "the first try was removed");
        clones_fine(url, dest)
    });
    added(end_of(w.adds.ask(request(URL)).ok().unwrap()));
    assert_eq!(
        *lock(&w.cloner.urls),
        [URL, "https://github.com/Org/App.git"]
    );
}

#[test]
fn a_repository_it_cannot_read_gives_both_reasons_and_leaves_nothing() {
    let w = World::new(false, |url, dest| {
        std::fs::create_dir_all(dest).unwrap();
        Err(format!("no to {} at {}", &url[..3], dest.display()))
    });
    let folder = w.host.folder.display().to_string();
    let why = failure(end_of(w.adds.ask(request(URL)).ok().unwrap()));
    assert!(why.contains("SSH: no to git"), "{why}");
    assert!(why.contains("HTTPS: no to htt"), "{why}");
    assert!(!why.contains(&folder), "no folder of this Mac: {why}");
    assert!(w.folder().is_empty(), "{:?}", w.folder());
    assert_eq!(w.host.count(), 0);

    failure(end_of(w.adds.ask(request(URL)).ok().unwrap()));
    assert_eq!(w.clones(), 4, "and it can be asked again");
}

#[test]
fn an_add_that_dies_ends_as_failed_and_can_be_asked_again() {
    let w = World::new(false, |_, _| panic!("a planted panic"));
    for _ in 0..2 {
        let why = failure(end_of(w.adds.ask(request(URL)).ok().unwrap()));
        assert!(why.contains("stopped unexpectedly"), "{why}");
    }
    assert_eq!(w.clones(), 2);
}

#[test]
fn a_folder_with_that_name_is_used_only_if_it_is_the_repository() {
    let w = World::new(false, clones_fine);
    let there = w.host.folder.join("App");
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("notes.txt"), "mine").unwrap();
    let why = failure(end_of(w.adds.ask(request(URL)).ok().unwrap()));
    assert!(why.contains("already has \u{201c}App\u{201d}"), "{why}");
    assert!(there.join("notes.txt").exists(), "left alone");

    // Cloned before and since removed from Allele: no second clone.
    std::fs::remove_dir_all(&there).unwrap();
    repo_at(&there, "https://github.com/org/app");
    let (project, already) = added(end_of(w.adds.ask(request(URL)).ok().unwrap()));
    assert_eq!((project.name.as_str(), already), ("App", false));
    assert_eq!(w.clones(), 0);
}

#[test]
fn what_an_ended_allele_left_is_removed_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    // A process that has ended, and was waited for.
    let mut ended = Command::new("true").spawn().unwrap();
    ended.wait().unwrap();
    let mine = format!(".allele-adding-{}-0-app", std::process::id());
    for name in [
        &format!(".allele-adding-{}-0-app", ended.id()),
        &mine,
        ".allele-adding-notes",
        "app",
    ] {
        std::fs::create_dir_all(dir.path().join(name).join("inside")).unwrap();
    }
    remove_leftovers(dir.path());
    let mut left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    left.sort();
    let mut kept = [mine.as_str(), ".allele-adding-notes", "app"];
    kept.sort_unstable();
    assert_eq!(left, kept);
}

#[test]
fn an_address_git_could_misread_is_refused_before_anything_starts() {
    let w = World::new(false, clones_fine);
    let mut bad = request(URL);
    bad.repository.host = "-oProxyCommand=x".into();
    assert!(w.adds.ask(bad).is_err());
    assert_eq!(w.clones(), 0);
}

/// R-14: the folder is this Mac's choice. A request that names one is refused
/// whole, so nobody thinks that it was followed.
#[test]
fn a_request_that_names_a_folder_does_not_decode() {
    use crate::dispatch::protocol::Request;
    let good = serde_json::to_value(Request::ProjectsAdd(request(URL))).unwrap();
    assert_eq!(good["op"], "projects_add");
    assert!(serde_json::from_value::<Request>(good.clone()).is_ok());
    for (at, field) in [("", "folder"), ("", "source_path"), ("repository", "dest")] {
        let mut bad = good.clone();
        let part = if at.is_empty() {
            &mut bad
        } else {
            &mut bad[at]
        };
        part[field] = "/Users/someone/app".into();
        let why = serde_json::from_value::<Request>(bad).unwrap_err();
        assert!(why.to_string().contains(field), "{why}");
    }
}
