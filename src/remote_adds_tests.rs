//! What is sent, and what its row says.

#![cfg(test)]

use super::*;
use crate::repo_prefs::RepoPrefs;
use std::path::Path;

fn repo(dir: &Path, url: Option<&str>) {
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    if let Some(url) = url {
        git(&["remote", "add", "origin", url]);
    }
}

fn ask(dir: &Path) -> Result<AddProject, String> {
    let base = Some("develop".to_string());
    request_for("app".into(), dir, &RepoPrefs::default(), base)
}

/// R-9: no credential, no environment and no folder of this Mac.
/// After an add: what is wrong is said, and nothing else is.
#[test]
fn only_a_problem_is_said_after_an_add() {
    let found = |reason: Option<&str>| {
        Ok(Some(crate::ready::Readiness {
            ready: reason.is_none(),
            reason: reason.map(Into::into),
            checked_at_ms: 1,
        }))
    };
    assert_eq!(added_problem("app", "Desk", &Ok(None)), None);
    assert_eq!(added_problem("app", "Desk", &found(None)), None);
    let why = added_problem("app", "Desk", &found(Some("no .env"))).expect("said");
    assert!(why.contains("not ready on Desk: no .env"), "{why}");
    let why = added_problem("app", "Desk", &Err("Desk timed out.".into())).expect("said");
    assert!(why.contains("couldn't be checked"), "{why}");
}

#[test]
fn only_the_repository_its_name_and_base_branch_are_sent() {
    let dir = tempfile::tempdir().unwrap();
    repo(
        dir.path(),
        Some("https://alice:s3cret@github.com/Org/App.git"),
    );
    let sent = serde_json::to_value(Request::ProjectsAdd(ask(dir.path()).unwrap())).unwrap();
    assert_eq!(
        sent,
        serde_json::json!({
            "op": "projects_add",
            "repository": { "host": "github.com", "path": "Org/App.git" },
            "name": "app",
            "base_branch": "develop",
        })
    );
}

#[test]
fn a_project_another_mac_cannot_clone_is_said_here_without_asking_it() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path(), None);
    let why = ask(dir.path()).unwrap_err();
    assert!(why.contains("has no remote repository"), "{why}");

    let dir = tempfile::tempdir().unwrap();
    repo(dir.path(), Some("/Users/alice/app.git"));
    let why = ask(dir.path()).unwrap_err();
    assert!(!why.contains("/Users/alice"), "{why}");
}

#[test]
fn the_row_says_how_far_it_is() {
    let mut ui = crate::remote_sessions::RemoteUi::default();
    let peer = crate::remote::LocalIdentity::ephemeral().id();
    let project = ProjectIdentity {
        name: "app".into(),
        git_remote: None,
    };
    let alone = ui.start_adding(peer, project.clone(), "Studio", None);
    let first = ui.start_adding(peer, project.clone(), "Studio", Some("Fix it".into()));
    let text = |ui: &crate::remote_sessions::RemoteUi| -> Vec<String> {
        ui.starting.iter().map(|s| s.text.clone()).collect()
    };
    assert_eq!(
        text(&ui),
        [
            "Adding to Studio…",
            "\u{201c}Fix it\u{201d}: adding to Studio…"
        ]
    );
    let progress = CloneProgress {
        step: CloneStep::Downloading,
        percent: Some(42),
    };
    ui.set_progress(alone, progress);
    ui.set_progress(first, progress);
    assert_eq!(
        text(&ui),
        [
            "Adding to Studio… downloading 42%",
            "\u{201c}Fix it\u{201d}: adding to Studio… downloading 42%"
        ]
    );
    assert!(ui.is_adding(peer, &project));
    ui.finish(alone);
    ui.finish(first);
    assert!(!ui.is_adding(peer, &project));
}
