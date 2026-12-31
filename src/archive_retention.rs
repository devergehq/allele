//! Archive retention: one clock for an archive and its trash copy (DEV-1472).
//!
//! Discarding a session leaves three things behind: a ref in the canonical
//! repo (`refs/allele/archive/<id>`), a row in its project's Archives list
//! (`Project::archives`, saved in `state.json`), and the workspace itself in
//! `~/.allele/trash`. They used to age on separate clocks: the ref was pruned
//! at startup by its commit date, the row was never pruned — so the Archives
//! list kept rows pointing at refs that no longer existed — and the trash
//! entry went by its directory mtime, only at startup.
//!
//! Now one setting, `archive_retention_days`, decides all three. At launch
//! and then every [`SWEEP_INTERVAL`] (and at once when the setting changes):
//!
//! 1. **Plan, on the UI thread:** every archive whose row says it was
//!    archived at least the retention period ago is expired.
//! 2. **Execute, on the background executor:** each expired archive's ref is
//!    deleted, then — only where that worked — its trash entry, through
//!    [`crate::clone::archive_trash`]. Trash entries that no archive owns are
//!    purged by the same age ([`crate::clone::trash::purge_unowned_in`]).
//! 3. **Apply, back on the UI thread:** the rows whose ref is gone are
//!    removed from `AppState::projects` and the state is marked dirty, so the
//!    normal persistence coordinator writes `state.json`.
//!
//! The rows live in `AppState`, and only the UI thread may change it, so the
//! background step returns what it deleted and step 3 applies it through the
//! entity (`WeakEntity::update`) — the same hand-off `flush_state` uses. The
//! background step never writes `state.json` itself: it would race the
//! coordinator and be overwritten by the next save of the in-memory list.
//!
//! An archive whose ref could not be deleted keeps its row and its trash
//! entry, as **Delete all archives** does, and is tried again next sweep.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use gpui::{AsyncApp, Context, WeakEntity};
use tracing::{info, warn};

use crate::app_state::AppState;
use crate::clone::{archive_trash, scratch, trash};
use crate::git;
use crate::project::Project;

/// Default `archive_retention_days`.
pub const DEFAULT_RETENTION_DAYS: u64 = 14;

/// Longest retention the Settings window offers. A hand-edited
/// `settings.json` may go higher.
pub const MAX_RETENTION_DAYS_IN_UI: u64 = 365;

/// How often the running app sweeps.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Set while a sweep is between plan and apply. A sweep asked for while one
/// runs is skipped: the running one, or the next hourly one, covers it.
static SWEEPING: AtomicBool = AtomicBool::new(false);

/// The retention period for `days`. Below one day is read as one day, so an
/// archive made a moment ago is never swept while its trash copy is still
/// being stripped.
pub fn retention(days: u64) -> Duration {
    Duration::from_secs(days.max(1).saturating_mul(24 * 60 * 60))
}

/// One project's part of a sweep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectPlan {
    pub project_id: String,
    /// Trash entries are named after the project (`<project>-<id8>-…`).
    pub project_name: String,
    pub source_path: PathBuf,
    /// Ids of this project's archives that are past retention.
    pub expired: Vec<String>,
}

/// What a sweep will do, decided from `AppState` on the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepPlan {
    pub now: SystemTime,
    /// Allele's retention, which ages trash entries that no archive owns.
    /// Each project's archives are judged by that project's own.
    pub retention: Duration,
    /// Projects with at least one expired archive.
    pub projects: Vec<ProjectPlan>,
    /// `(project name, archive id)` of every archive with a row, expired or
    /// not. A trash entry matching one is left to its archive's clock.
    pub owned: Vec<(String, String)>,
}

/// Decide which archives are past one `retention` for every project, at
/// `now`. Pure.
#[cfg(test)]
pub fn plan(projects: &[Project], now: SystemTime, retention: Duration) -> SweepPlan {
    plan_per_project(projects, now, retention, |_| retention)
}

/// [`plan`] with each project's own retention (DEV-1505). Safe because each
/// archive keeps its own clock (DEV-1472): a project that keeps archives
/// longer or shorter changes only when its own rows expire. `retention` is
/// Allele's, and is what trash entries no archive owns are aged by.
pub fn plan_per_project(
    projects: &[Project],
    now: SystemTime,
    retention: Duration,
    retention_of: impl Fn(&Project) -> Duration,
) -> SweepPlan {
    let mut plan = SweepPlan {
        now,
        retention,
        projects: Vec::new(),
        owned: Vec::new(),
    };
    for project in projects {
        let retention = retention_of(project);
        let mut expired = Vec::new();
        for archive in &project.archives {
            plan.owned.push((project.name.clone(), archive.id.clone()));
            let archived = SystemTime::UNIX_EPOCH + Duration::from_secs(archive.archived_at);
            // A row dated in the future (a clock change) counts as new.
            if now.duration_since(archived).unwrap_or_default() >= retention {
                expired.push(archive.id.clone());
            }
        }
        if !expired.is_empty() {
            plan.projects.push(ProjectPlan {
                project_id: project.id.clone(),
                project_name: project.name.clone(),
                source_path: project.source_path.clone(),
                expired,
            });
        }
    }
    plan
}

/// What a sweep did off the UI thread.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SweepOutcome {
    /// `(project id, archive id)` of each archive whose ref is now gone.
    pub deleted: Vec<(String, String)>,
    /// Expired archives whose ref could not be deleted; their rows stay.
    pub failed: usize,
    /// Trash entries removed with their archive.
    pub archive_trash_removed: usize,
    /// Trash entries removed because no archive owns them.
    pub unowned_trash_removed: usize,
}

/// Carry out `plan`: delete refs, then trash. Blocking git and paced file
/// I/O — run it on the background executor. `trash_dir` is `None` when the
/// trash cannot be located; refs are still deleted. `scratch_root` is `None`
/// when scratch folders stay (DEV-1903).
pub fn execute(
    plan: &SweepPlan,
    trash_dir: Option<&Path>,
    scratch_root: Option<&Path>,
) -> SweepOutcome {
    let mut outcome = SweepOutcome::default();
    for project in &plan.projects {
        let mut gone = Vec::new();
        for id in &project.expired {
            match git::delete_ref(&project.source_path, &git::archive_ref_name(id)) {
                Ok(()) => {
                    info!(
                        "Archive {id} of {} is past retention; deleted",
                        project.project_name
                    );
                    gone.push(id.clone());
                }
                Err(e) => {
                    warn!("Archive retention: could not delete ref of {id}: {e}");
                    outcome.failed += 1;
                }
            }
        }
        if let Some(dir) = trash_dir {
            outcome.archive_trash_removed +=
                archive_trash::remove_session_trash_in(dir, &project.project_name, &gone);
        }
        if let Some(root) = scratch_root {
            scratch::remove(root, &gone, crate::clone::migrate::in_use_probe());
        }
        outcome
            .deleted
            .extend(gone.into_iter().map(|id| (project.project_id.clone(), id)));
    }
    if let Some(dir) = trash_dir {
        outcome.unowned_trash_removed =
            trash::purge_unowned_in(dir, plan.now, plan.retention, |name| {
                plan.owned
                    .iter()
                    .any(|(project, id)| archive_trash::is_session_trash_entry(name, project, id))
            });
    }
    outcome
}

/// Remove the rows of `deleted` archives from `projects`. Returns how many
/// rows went. A row already gone (restored or deleted meanwhile) is skipped.
pub fn remove_rows(projects: &mut [Project], deleted: &[(String, String)]) -> usize {
    let mut removed = 0usize;
    for project in projects.iter_mut() {
        let before = project.archives.len();
        project.archives.retain(|a| {
            !deleted
                .iter()
                .any(|(pid, id)| *pid == project.id && *id == a.id)
        });
        removed += before - project.archives.len();
    }
    removed
}

impl AppState {
    /// Step 3: drop the rows of archives the background step deleted, and
    /// mark `state.json` for the coordinator to write.
    pub(crate) fn apply_archive_sweep(&mut self, outcome: &SweepOutcome, cx: &mut Context<Self>) {
        if remove_rows(&mut self.projects, &outcome.deleted) > 0 {
            self.mark_state_dirty();
            self.schedule_persist_flush(cx);
            cx.notify();
        }
    }

    /// Sweep now, unless a sweep is already running. Used when the retention
    /// setting changes, so a shorter period applies at once.
    pub(crate) fn sweep_archives_now(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| sweep(&this, cx).await)
            .detach();
    }
}

/// Start the launch-then-hourly sweep. Called once, when the main window's
/// `AppState` is built; ends when that `AppState` is dropped.
pub(crate) fn spawn(cx: &mut Context<AppState>) {
    cx.spawn(async move |this, cx| loop {
        if !sweep(&this, cx).await {
            break;
        }
        cx.background_executor().timer(SWEEP_INTERVAL).await;
    })
    .detach();
}

/// Why nothing may expire now. A damaged state file held the archive rows with
/// their dates; without them the list is rebuilt from refs dated by commit,
/// which would expire archives early (DEV-1635).
fn on_hold() -> Option<String> {
    match crate::state::damaged::unresolved_installed() {
        Ok(files) => files
            .first()
            .map(|f| format!("{} is a damaged state file", f.display())),
        Err(e) => Some(format!("could not look for damaged state files ({e})")),
    }
}

/// One sweep: plan on the UI thread, execute in the background, apply on
/// the UI thread. Returns false once `AppState` is gone.
async fn sweep(this: &WeakEntity<AppState>, cx: &mut AsyncApp) -> bool {
    if SWEEPING.swap(true, Ordering::AcqRel) {
        return true;
    }
    if let Some(why) = cx.background_executor().spawn(async { on_hold() }).await {
        info!("Archive retention: nothing expires — {why}");
        SWEEPING.store(false, Ordering::Release);
        return this.upgrade().is_some();
    }
    let planned = this.update(cx, |state, _cx| {
        let allele = &state.user_settings;
        plan_per_project(
            &state.projects,
            SystemTime::now(),
            retention(allele.archive_retention_days),
            |p| retention(p.settings.archive_retention_days(allele)),
        )
    });
    let cleans_up = this
        .update(cx, |state, _cx| state.user_settings.discard_cleans_up)
        .unwrap_or(false);
    let Ok(planned) = planned else {
        SWEEPING.store(false, Ordering::Release);
        return false;
    };
    let outcome = cx
        .background_executor()
        .spawn(async move {
            let trash_dir = crate::paths::trash_root();
            let scratch_root = cleans_up.then(scratch::root).flatten();
            execute(&planned, trash_dir.as_deref(), scratch_root.as_deref())
        })
        .await;
    if !outcome.deleted.is_empty() || outcome.unowned_trash_removed > 0 {
        info!(
            "Archive retention: deleted {} archive(s) with {} trash entry/entries, and {} \
             trash entry/entries with no archive",
            outcome.deleted.len(),
            outcome.archive_trash_removed,
            outcome.unowned_trash_removed
        );
    }
    let alive = this
        .update(cx, |state, cx| state.apply_archive_sweep(&outcome, cx))
        .is_ok();
    SWEEPING.store(false, Ordering::Release);
    alive
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ArchivedSession;
    use std::fs;
    use std::process::Command;

    const DAY: u64 = 24 * 60 * 60;
    const NOW: u64 = 1_765_400_000;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn archive(id: &str, project_id: &str, archived_at: u64) -> ArchivedSession {
        ArchivedSession {
            id: id.into(),
            project_id: project_id.into(),
            label: format!("label {id}"),
            archived_at,
            orchestration: None,
            handover: Default::default(),
        }
    }

    fn project(name: &str, source: &Path, archives: &[(&str, u64)]) -> Project {
        let mut p = Project::new(name.into(), source.to_path_buf());
        p.archives = archives
            .iter()
            .map(|(id, t)| archive(id, &p.id, *t))
            .collect();
        p
    }

    fn unique_tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "allele-retention-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn repo_with_archives(ids: &[&str]) -> PathBuf {
        let repo = unique_tmp("repo");
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let head = git(&repo, &["rev-parse", "HEAD"]);
        for id in ids {
            git(&repo, &["update-ref", &git::archive_ref_name(id), &head]);
        }
        repo
    }

    fn has_ref(repo: &Path, id: &str) -> bool {
        Command::new("git")
            .current_dir(repo)
            .args(["rev-parse", "-q", "--verify", &git::archive_ref_name(id)])
            .output()
            .unwrap()
            .status
            .success()
    }

    #[test]
    fn retention_below_one_day_is_one_day() {
        assert_eq!(retention(0), Duration::from_secs(DAY));
        assert_eq!(retention(14), Duration::from_secs(14 * DAY));
    }

    #[test]
    fn plan_expires_archives_at_and_past_retention_only() {
        let src = PathBuf::from("/src");
        let projects = vec![project(
            "proj",
            &src,
            &[
                ("past", NOW - 15 * DAY),
                ("exactly", NOW - 14 * DAY),
                ("young", NOW - 14 * DAY + 1),
                ("future", NOW + DAY),
            ],
        )];
        let plan = plan(&projects, at(NOW), retention(14));
        assert_eq!(plan.projects.len(), 1);
        assert_eq!(plan.projects[0].expired, vec!["past", "exactly"]);
        assert_eq!(plan.owned.len(), 4, "every row owns its trash entry");
    }

    #[test]
    fn plan_skips_projects_with_nothing_expired() {
        let src = PathBuf::from("/src");
        let projects = vec![
            project("a", &src, &[("x", NOW - DAY)]),
            project("b", &src, &[]),
        ];
        assert!(plan(&projects, at(NOW), retention(14)).projects.is_empty());
    }

    #[test]
    fn each_project_is_judged_by_its_own_retention() {
        // DEV-1505: a project can keep its archives longer or shorter than
        // Allele's 14 days. Each archive keeps its own clock (DEV-1472).
        let src = PathBuf::from("/src");
        let mut keeps_longer = project("long", &src, &[("l", NOW - 20 * DAY)]);
        keeps_longer.settings.archive_retention_days = Some(30);
        let mut keeps_shorter = project("short", &src, &[("s", NOW - 3 * DAY)]);
        keeps_shorter.settings.archive_retention_days = Some(2);
        let follows = project("follows", &src, &[("f", NOW - 15 * DAY)]);
        let allele = crate::settings::Settings {
            archive_retention_days: 14,
            ..Default::default()
        };
        let projects = vec![keeps_longer, keeps_shorter, follows];
        let plan = plan_per_project(&projects, at(NOW), retention(14), |p| {
            retention(p.settings.archive_retention_days(&allele))
        });
        let expired: Vec<(&str, &[String])> = plan
            .projects
            .iter()
            .map(|p| (p.project_name.as_str(), p.expired.as_slice()))
            .collect();
        assert_eq!(
            expired,
            vec![
                ("short", &["s".to_string()][..]),
                ("follows", &["f".to_string()][..])
            ]
        );
        // Unowned trash still ages by Allele's retention.
        assert_eq!(plan.retention, retention(14));
    }

    #[test]
    fn remove_rows_matches_project_and_id() {
        let src = PathBuf::from("/src");
        let mut projects = vec![
            project("a", &src, &[("same", 0), ("keep", 0)]),
            project("b", &src, &[("same", 0)]),
        ];
        let a_id = projects[0].id.clone();
        let removed = remove_rows(&mut projects, &[(a_id, "same".into())]);
        assert_eq!(removed, 1);
        let ids = |p: &Project| p.archives.iter().map(|a| a.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&projects[0]), vec!["keep"]);
        assert_eq!(ids(&projects[1]), vec!["same"], "other project untouched");
    }

    #[test]
    fn execute_deletes_ref_and_trash_of_expired_archives_only() {
        let old_id = "aaaaaaaa-0000-0000-0000-000000000001";
        let new_id = "bbbbbbbb-0000-0000-0000-000000000002";
        let repo = repo_with_archives(&[old_id, new_id]);
        let trash = unique_tmp("trash");
        let old_entry = trash.join(format!("proj-aaaaaaaa-{}", NOW - 20 * DAY));
        let new_entry = trash.join(format!("proj-bbbbbbbb-{}", NOW - DAY));
        // An entry no archive owns, older than retention: purged.
        let stray_old = trash.join(format!("proj-cccccccc-{}", NOW - 20 * DAY));
        // An entry no archive owns, younger than retention: kept.
        let stray_new = trash.join(format!("other-dddddddd-{}", NOW - DAY));
        for e in [&old_entry, &new_entry, &stray_old, &stray_new] {
            fs::create_dir_all(e.join("src")).unwrap();
        }
        let projects = vec![project(
            "proj",
            &repo,
            &[(old_id, NOW - 20 * DAY), (new_id, NOW - DAY)],
        )];
        let pid = projects[0].id.clone();
        let scratches = unique_tmp("scratch");
        let [old_scratch, new_scratch] =
            [old_id, new_id].map(|id| scratches.join(scratch::name(id)));
        for s in [&old_scratch, &new_scratch] {
            fs::create_dir_all(s).unwrap();
        }

        let planned = plan(&projects, at(NOW), retention(14));
        let outcome = execute(&planned, Some(&trash), Some(&scratches));

        assert!(!old_scratch.exists(), "goes with its archive");
        assert!(new_scratch.exists());
        fs::remove_dir_all(&scratches).unwrap();
        assert_eq!(outcome.deleted, vec![(pid, old_id.to_string())]);
        assert_eq!(outcome.failed, 0);
        assert_eq!(outcome.archive_trash_removed, 1);
        assert_eq!(outcome.unowned_trash_removed, 1);
        assert!(!has_ref(&repo, old_id));
        assert!(has_ref(&repo, new_id));
        assert!(!old_entry.exists());
        assert!(new_entry.exists());
        assert!(!stray_old.exists());
        assert!(stray_new.exists());
        fs::remove_dir_all(&repo).unwrap();
        fs::remove_dir_all(&trash).unwrap();
    }

    #[test]
    fn a_ref_already_gone_still_clears_its_row_and_trash() {
        // The bug this fixes: startup pruning removed refs and left rows.
        let id = "eeeeeeee-0000-0000-0000-000000000003";
        let repo = repo_with_archives(&[]);
        let trash = unique_tmp("trash-noref");
        let entry = trash.join(format!("proj-eeeeeeee-{}", NOW - 30 * DAY));
        fs::create_dir_all(&entry).unwrap();
        let projects = vec![project("proj", &repo, &[(id, NOW - 30 * DAY)])];

        let outcome = execute(&plan(&projects, at(NOW), retention(14)), Some(&trash), None);

        assert_eq!(outcome.deleted.len(), 1);
        assert!(!entry.exists());
        fs::remove_dir_all(&repo).unwrap();
        fs::remove_dir_all(&trash).unwrap();
    }

    #[test]
    fn a_failed_ref_deletion_keeps_row_and_trash() {
        let id = "ffffffff-0000-0000-0000-000000000004";
        // Not a git repo: delete_ref fails.
        let not_repo = unique_tmp("not-repo");
        let trash = unique_tmp("trash-fail");
        let entry = trash.join(format!("proj-ffffffff-{}", NOW - 30 * DAY));
        fs::create_dir_all(&entry).unwrap();
        let projects = vec![project("proj", &not_repo, &[(id, NOW - 30 * DAY)])];

        let outcome = execute(&plan(&projects, at(NOW), retention(14)), Some(&trash), None);

        assert!(outcome.deleted.is_empty());
        assert_eq!(outcome.failed, 1);
        assert!(entry.exists(), "owned by a surviving row, so not purged");
        fs::remove_dir_all(&not_repo).unwrap();
        fs::remove_dir_all(&trash).unwrap();
    }

    #[gpui::test]
    fn applying_a_sweep_removes_rows_and_marks_state_dirty(cx: &mut gpui::TestAppContext) {
        use crate::app_state::fixture::Fixture;
        let src = PathBuf::from("/src");
        let p = project("proj", &src, &[("gone", 0), ("kept", NOW)]);
        let pid = p.id.clone();
        let fx = Fixture::with_projects(vec![p], cx);

        let (rows, dirty) = fx.update(cx, |state, _w, cx| {
            state.apply_archive_sweep(
                &SweepOutcome {
                    deleted: vec![(pid.clone(), "gone".into())],
                    ..SweepOutcome::default()
                },
                cx,
            );
            let rows: Vec<String> = state.projects[0]
                .archives
                .iter()
                .map(|a| a.id.clone())
                .collect();
            (rows, state.state_dirty)
        });

        assert_eq!(rows, vec!["kept"]);
        assert!(dirty);
    }

    #[gpui::test]
    fn applying_an_empty_sweep_leaves_state_clean(cx: &mut gpui::TestAppContext) {
        use crate::app_state::fixture::Fixture;
        let src = PathBuf::from("/src");
        let fx = Fixture::with_projects(vec![project("proj", &src, &[("kept", NOW)])], cx);
        let dirty = fx.update(cx, |state, _w, cx| {
            state.apply_archive_sweep(&SweepOutcome::default(), cx);
            state.state_dirty
        });
        assert!(!dirty);
    }
}
