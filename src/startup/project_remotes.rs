//! Keeps each project's Git remote in memory, so a paired Mac can be told
//! which repository a project is (DEV-2028).
//!
//! The project list and the status feed are both built on the foreground
//! thread, where running git would freeze the window. So this reads the
//! remotes on the background executor and leaves the answer on
//! [`crate::project::Project::git_remote`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use gpui::Context;

use crate::app_state::AppState;
use crate::repo_prefs::RepoPrefs;
use crate::sync::identity::{project_identity, shareable_remote};

/// How often to look for a new project or a changed setting. Costs a compare.
const LOOK: Duration = Duration::from_secs(2);

/// How many looks until every remote is read again, for a `git remote set-url`
/// made outside Allele. Five minutes.
const LOOKS_PER_REREAD: u32 = 150;

/// What decides a project's remote. A project is read again when this changes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    path: PathBuf,
    prefs: RepoPrefs,
}

pub(crate) fn spawn(cx: &mut Context<AppState>) {
    cx.spawn(async move |this, cx| {
        let mut read: HashMap<String, Source> = HashMap::new();
        let mut looks = 0;
        loop {
            if looks == LOOKS_PER_REREAD {
                looks = 0;
                read.clear();
            }
            looks += 1;

            let Ok(sources) = this.read_with(cx, |state, _| sources(state)) else {
                break; // AppState dropped — the window is closing
            };
            let due: Vec<_> = sources
                .into_iter()
                .filter(|(id, source)| read.get(id) != Some(source))
                .collect();
            if !due.is_empty() {
                let found = cx
                    .background_executor()
                    .spawn(async move {
                        due.into_iter()
                            .filter_map(|(id, source)| {
                                let remote = read_remote(&source)?;
                                Some((id, source, remote))
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let applied = this.update(cx, |state, _| state.set_project_remotes(&found));
                if applied.is_err() {
                    break;
                }
                read.extend(found.into_iter().map(|(id, source, _)| (id, source)));
            }
            cx.background_executor().timer(LOOK).await;
        }
    })
    .detach();
}

fn sources(state: &AppState) -> Vec<(String, Source)> {
    let scope = state.scope_settings();
    state
        .projects
        .iter()
        .map(|p| {
            let source = Source {
                path: p.source_path.clone(),
                prefs: RepoPrefs::for_project(&scope, &p.settings),
            };
            (p.id.clone(), source)
        })
        .collect()
}

/// The remote to tell other Macs about. The outer `None` means it could not be
/// read because the folder is missing, for example on a disk that is not
/// connected: the last answer stands, and the next look tries again.
///
/// Blocking: runs git.
fn read_remote(source: &Source) -> Option<Option<String>> {
    if !source.path.exists() {
        return None;
    }
    let url = project_identity("", &source.path, &source.prefs).git_remote;
    Some(url.as_deref().and_then(shareable_remote))
}

impl AppState {
    /// Store what was read, and tell paired Macs if anything changed. A project
    /// that was removed or moved in the meantime is left alone.
    fn set_project_remotes(&mut self, found: &[(String, Source, Option<String>)]) {
        let mut changed = false;
        for (id, source, remote) in found {
            let Some(project) = self
                .projects
                .iter_mut()
                .find(|p| p.id == *id && p.source_path == source.path)
            else {
                continue;
            };
            if project.git_remote != *remote {
                project.git_remote.clone_from(remote);
                changed = true;
            }
        }
        if changed {
            self.publish_status_feed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::fixture::Fixture;
    use crate::dispatch::protocol::{Request, Response};
    use crate::project::Project;
    use gpui::TestAppContext;
    use std::path::Path;

    fn git(repo: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(out.status.success(), "git {args:?} failed");
    }

    fn repo(url: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        git(dir.path(), &["remote", "add", "origin", url]);
        dir
    }

    /// What a paired Mac is told when it asks for the projects.
    fn sent(fixture: &Fixture, cx: &mut TestAppContext) -> Option<String> {
        let answer = fixture.update(cx, |state, window, cx| {
            crate::dispatch::handler::handle(Request::ProjectsList, None, state, window, cx)
        });
        let Response::Projects { projects } = answer else {
            panic!("expected projects");
        };
        projects[0].git_remote.clone()
    }

    #[gpui::test]
    fn a_projects_remote_is_read_in_the_background_and_follows_changes(cx: &mut TestAppContext) {
        let dir = repo("https://alice:s3cret@github.com/org/app.git");
        let project = Project::new("app".into(), dir.path().to_path_buf());
        let fixture = Fixture::with_projects(vec![project], cx);
        fixture.update(cx, |_, _, cx| spawn(cx));
        assert_eq!(
            sent(&fixture, cx),
            None,
            "starting it does not wait for git"
        );

        cx.run_until_parked();
        assert_eq!(sent(&fixture, cx).as_deref(), Some("github.com/org/app"));

        git(
            dir.path(),
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:org/moved.git",
            ],
        );
        for _ in 0..=LOOKS_PER_REREAD {
            cx.executor().advance_clock(LOOK);
            cx.run_until_parked();
        }
        assert_eq!(sent(&fixture, cx).as_deref(), Some("github.com/org/moved"));

        // A disk that goes away is not a project that lost its remote.
        dir.close().unwrap();
        for _ in 0..=LOOKS_PER_REREAD {
            cx.executor().advance_clock(LOOK);
            cx.run_until_parked();
        }
        assert_eq!(sent(&fixture, cx).as_deref(), Some("github.com/org/moved"));
    }

    #[gpui::test]
    fn choosing_another_remote_in_settings_is_picked_up_at_the_next_look(cx: &mut TestAppContext) {
        let dir = repo("git@github.com:alice/fork.git");
        let url = "git@github.com:org/app.git";
        git(dir.path(), &["remote", "add", "upstream", url]);
        let project = Project::new("app".into(), dir.path().to_path_buf());
        let fixture = Fixture::with_projects(vec![project], cx);
        fixture.update(cx, |_, _, cx| spawn(cx));
        cx.run_until_parked();
        assert_eq!(sent(&fixture, cx), None, "two remotes and none chosen");

        fixture.update(cx, |state, _, _| {
            state.projects[0].settings.remote = Some("upstream".into());
        });
        cx.executor().advance_clock(LOOK);
        cx.run_until_parked();
        assert_eq!(sent(&fixture, cx).as_deref(), Some("github.com/org/app"));
    }
}
