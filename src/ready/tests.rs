//! A check from the request to its result, with commands that stay on this
//! Mac.

#![cfg(test)]

use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use super::*;

/// The app: one project, and what was kept about it.
pub(crate) struct FakeHost {
    subject: Mutex<Subject>,
    kept: Mutex<Vec<Option<Readiness>>>,
    /// The running checks, to see that a result is kept only after its check left them.
    listed: Mutex<Option<Running>>,
    looks: AtomicUsize,
}

impl ReadyHost for FakeHost {
    fn look(&self, project_id: &str) -> Result<Subject, String> {
        self.looks.fetch_add(1, Ordering::SeqCst);
        match project_id {
            ID => Ok(lock(&self.subject).clone()),
            _ => Err("no such project".to_string()),
        }
    }

    fn record(&self, _: &str, result: Option<Readiness>) {
        if let Some(running) = &*lock(&self.listed) {
            assert!(lock(running).is_empty(), "asking now would follow it");
        }
        lock(&self.kept).push(result);
    }
}

pub(crate) const ID: &str = "project-1";

/// A project folder, with the checks of a Mac that has it.
pub(crate) struct World {
    dir: tempfile::TempDir,
    pub(crate) host: Arc<FakeHost>,
    pub(crate) checks: ReadyChecks,
}

impl World {
    pub(crate) fn new(limit: Duration) -> Self {
        let dir = tempfile::tempdir().expect("a folder");
        let source = dir.path().join("src");
        std::fs::create_dir_all(&source).expect("a source folder");
        let host = Arc::new(FakeHost {
            subject: Mutex::new(Subject {
                name: "app".into(),
                source_path: source,
                settings: ProjectSettings::default(),
            }),
            kept: Mutex::default(),
            listed: Mutex::default(),
            looks: AtomicUsize::new(0),
        });
        let checks = ReadyChecks::new(host.clone(), limit, Some(dir.path().join("out")));
        *lock(&host.listed) = Some(checks.running.clone());
        Self { dir, host, checks }
    }

    /// With this command in the repository's `allele.json`.
    pub(crate) fn with_ready(command: &str) -> Self {
        let world = Self::new(LIMIT);
        world.file(
            "allele.json",
            &serde_json::json!({ "ready": command }).to_string(),
        );
        world
    }

    /// How often a check was started.
    pub(crate) fn looks(&self) -> usize {
        self.host.looks.load(Ordering::SeqCst)
    }

    pub(crate) fn file(&self, name: &str, text: &str) {
        std::fs::write(self.dir.path().join("src").join(name), text).expect("write");
    }

    fn settings(&self, change: impl FnOnce(&mut ProjectSettings)) {
        change(&mut lock(&self.host.subject).settings);
    }

    fn answer(&self) -> Answer {
        crate::rt::handle().block_on(self.checks.ask(ID).answer())
    }

    /// Why it is not ready. `None`: it is ready.
    fn problem(&self) -> Option<String> {
        let found = self.answer().expect("a result").expect("it has a check");
        found.problem().map(Into::into)
    }

    fn output(&self) -> PathBuf {
        self.dir.path().join("out").join(format!("{ID}.log"))
    }
}

/// R-8: no command, no result, whatever else is configured.
#[test]
fn a_project_without_a_check_has_no_result() {
    let world = World::new(LIMIT);
    assert_eq!(world.answer(), Ok(None));
    world.file("allele.json", r#"{"startup": "exit 1", "ready": "  "}"#);
    assert_eq!(world.answer(), Ok(None));
    assert_eq!(*lock(&world.host.kept), [None, None]);
}

#[test]
fn exit_code_0_is_ready_whatever_it_prints() {
    let world = World::with_ready("echo warning >&2; true");
    let before = crate::status_feed::host::unix_ms(SystemTime::now());
    let found = world.answer().expect("a result").expect("a check");
    assert_eq!((found.ready, found.reason.as_deref()), (true, None));
    assert!(found.checked_at_ms >= before);
    assert_eq!(*lock(&world.host.kept), [Some(found)]);
}

/// R-9: the last line on either output is the reason.
#[test]
fn otherwise_the_last_line_is_the_reason() {
    let why = |command: &str| World::with_ready(command).problem().expect("a reason");
    assert_eq!(
        why("echo looking; echo 'no .env file' >&2; exit 3"),
        "no .env file"
    );
    assert_eq!(
        why("echo 'to stderr' >&2; echo to stdout; exit 1"),
        "to stdout"
    );
    assert_eq!(why("exit 3"), "the check ended with exit code 3");
    assert_eq!(why("kill -9 $$"), "the check was stopped by signal 9");
    assert!(why("no-such-command-here").contains("not found"));
}

/// R-12: stopped, with everything it started, and not ready.
#[test]
fn a_check_that_hangs_is_stopped_with_what_it_started() {
    let world = World::new(Duration::from_secs(1));
    world.file(
        "allele.json",
        r#"{"ready": "sleep 300 & echo $! > child; echo waiting; wait"}"#,
    );
    let started = Instant::now();
    let why = world.problem().expect("not ready");
    assert_eq!(why, "the check did not finish within 1 seconds");
    assert!(started.elapsed() < Duration::from_secs(20));

    let child = std::fs::read_to_string(world.dir.path().join("src/child")).expect("its id");
    let child: i32 = child.trim().parse().expect("a number");
    // SAFETY: signal 0 only asks whether the process is there.
    let gone = || unsafe { libc::kill(child, 0) } != 0;
    while !gone() {
        assert!(started.elapsed() < Duration::from_secs(20), "it still runs");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(std::fs::read(world.output()).expect("output"), b"waiting\n");
}

/// The limit holds for one that never stops printing, or closes its output.
#[test]
fn a_check_can_not_get_round_the_limit() {
    for command in ["while :; do echo y; done", "exec >&- 2>&-; sleep 300"] {
        let world = World::new(Duration::from_secs(1));
        let config = serde_json::json!({ "ready": command });
        world.file("allele.json", &config.to_string());
        let why = world.problem().expect("not ready");
        assert!(why.contains("did not finish"), "{command}: {why}");
    }
}

/// A server that a check leaves running holds its output open.
#[test]
fn what_it_leaves_running_does_not_hold_up_the_result() {
    let world = World::with_ready("sleep 30 & echo $! > child; echo up");
    let started = Instant::now();
    assert_eq!(world.problem(), None);
    assert!(started.elapsed() < Duration::from_secs(20));
    let child = std::fs::read_to_string(world.dir.path().join("src/child")).expect("its id");
    let child: i32 = child.trim().parse().expect("a number");
    // SAFETY: this test started it.
    assert_eq!(
        unsafe { libc::kill(child, libc::SIGKILL) },
        0,
        "it was left"
    );
}

/// R-18: what can't be known is not ready, and says why.
#[test]
fn what_cannot_be_checked_is_not_ready() {
    let world = World::new(LIMIT);
    world.settings(|s| s.ready = Some("true".into()));
    world.file("allele.json", r#"{"ready": "#);
    let why = world.problem().expect("not ready");
    assert!(why.starts_with("allele.json is not valid"), "{why}");

    std::fs::remove_dir_all(world.dir.path().join("src")).expect("remove");
    assert_eq!(
        world.problem().as_deref(),
        Some("the project's folder is missing")
    );
}

/// `allele.json` wins where it sets the check, and only there.
#[test]
fn the_repository_wins_and_does_not_hide_the_projects_own_check() {
    let world = World::new(LIMIT);
    world.settings(|s| s.ready = Some("echo from settings; exit 1".into()));
    assert_eq!(world.problem().as_deref(), Some("from settings"));
    world.file("allele.json", r#"{"terminals": [{"label": "web"}]}"#);
    assert_eq!(world.problem().as_deref(), Some("from settings"));
    world.file("allele.json", r#"{"ready": "echo from repo; exit 1"}"#);
    assert_eq!(world.problem().as_deref(), Some("from repo"));
}

/// A Mac that only cloned the repository has none of the scripts `startup`
/// is looked for in.
#[test]
fn a_command_of_the_repository_is_relative_to_it_and_has_its_environment() {
    let world = World::new(LIMIT);
    world.file("ready.sh", "echo \"$WHO in {{folder}}\"; exit 1\n");
    world.file(
        "allele.json",
        r#"{"ready": "sh ./ready.sh && true || { echo \"$WHO {{folder}}\"; exit 1; }",
            "env": {"WHO": "me"}}"#,
    );
    let folder = lock(&world.host.subject).source_path.display().to_string();
    let home = dirs::home_dir().expect("a home").display().to_string();
    let expected = format!("me {}", folder.replace(&home, "~"));
    assert_eq!(world.problem(), Some(expected));
}

/// R-13: only the reason leaves; the output is in a file only the user reads,
/// and never an older check's.
#[test]
fn the_output_is_kept_here_for_the_user_alone() {
    let world = World::with_ready("echo TOKEN=s3cret; echo no database; exit 1");
    let found = world.answer().expect("a result").expect("a check");
    let told = serde_json::to_string(&found).expect("json");
    assert!(
        told.contains("no database") && !told.contains("s3cret"),
        "{told}"
    );

    let kept = std::fs::read_to_string(world.output()).expect("the output");
    assert_eq!(kept, "TOKEN=s3cret\nno database\n");
    // One that others could read doesn't pass its mode on.
    let open = std::fs::Permissions::from_mode(0o644);
    std::fs::set_permissions(world.output(), open).expect("chmod");
    world.file("allele.json", r#"{"ready": "echo fine"}"#);
    assert_eq!(world.problem(), None);
    let mode = std::fs::metadata(world.output())
        .expect("it")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(std::fs::read(world.output()).expect("it"), b"fine\n");

    world.file("allele.json", "{}");
    assert_eq!(world.answer(), Ok(None));
    assert!(
        !world.output().exists(),
        "the check is gone, and so is this"
    );
}

#[test]
fn an_id_can_not_name_a_file_elsewhere() {
    let folder = Path::new("/out");
    for id in ["", "../x", "a/b", ".", "a.b"] {
        assert_eq!(output_file(folder, id), None, "{id}");
    }
    assert_eq!(output_file(folder, "a-1"), Some("/out/a-1.log".into()));
}

/// Asking while a check runs follows it. Asking after it ended runs a new one.
#[test]
fn one_check_runs_per_project() {
    let world = World::with_ready("until [ -e go ]; do sleep 0.02; done; echo x >> runs");
    let asked: Vec<Asked> = (0..3).map(|_| world.checks.ask(ID)).collect();
    world.file("go", "");
    for one in asked {
        let answer = crate::rt::handle().block_on(one.answer());
        assert!(answer.expect("a result").expect("a check").ready);
    }
    let runs = || std::fs::read_to_string(world.dir.path().join("src/runs")).expect("runs");
    assert_eq!(runs(), "x\n");
    assert_eq!(world.problem(), None);
    assert_eq!(runs(), "x\nx\n");
}

#[test]
fn an_unknown_project_is_an_error_and_not_a_result() {
    let world = World::with_ready("true");
    let answer = crate::rt::handle().block_on(world.checks.ask("other").answer());
    assert_eq!(answer, Err("no such project".to_string()));
    assert!(lock(&world.host.kept).is_empty());
    assert!(lock(&world.checks.running).is_empty(), "the next may start");
}
