//! What in a folder only exists there (DEV-2199).

use std::path::Path;

use super::{git_cmd, is_git_repo, run_git_stdout, status_with};

/// Work in a folder that exists nowhere else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotPushed {
    /// Commits of the current branch that no remote is known to have.
    pub commits: usize,
    /// Files with changes that aren't committed, each once.
    pub files: Vec<String>,
}

/// What in `repo` isn't on any remote, as of its last fetch or push, or `None`
/// if git doesn't say. Unlike [`unpushed_commit_count`](super::unpushed_commit_count) it needs no upstream:
/// a session's branch has none until it is pushed. Takes no lock.
pub fn not_pushed(repo: &Path) -> Option<NotPushed> {
    if !is_git_repo(repo) {
        return None;
    }
    let mut cmd = git_cmd(Some(repo));
    cmd.args(["rev-list", "--count", "HEAD", "--not", "--remotes"]);
    let commits = run_git_stdout(cmd, "rev-list --count").ok()?;
    let mut cmd = git_cmd(Some(repo));
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    let mut files: Vec<String> = Vec::new();
    for changed in status_with(cmd).ok()? {
        if !files.contains(&changed.path) {
            files.push(changed.path);
        }
    }
    Some(NotPushed {
        commits: commits.trim().parse().ok()?,
        files,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// DEV-2199. Without an upstream, as a session's branch is.
    #[test]
    fn not_pushed_counts_commits_no_remote_has_and_each_file_once() {
        let dir = tempfile::tempdir().expect("a folder");
        let repo = dir.path().to_path_buf();
        fs::write(repo.join("file.txt"), "original\n").unwrap();
        crate::git::git_init(&repo).expect("a repository");
        let git = |args: &[&str]| {
            let mut cmd = git_cmd(Some(&repo));
            cmd.args(["-c", "user.name=t", "-c", "user.email=t@example.test"]);
            cmd.args(args);
            assert!(cmd.output().unwrap().status.success(), "{args:?}");
        };
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        assert_eq!(not_pushed(&repo), Some(NotPushed::default()));

        git(&["checkout", "-q", "-b", "work"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&["commit", "-q", "--allow-empty", "-m", "two"]);
        fs::write(repo.join("file.txt"), "staged\n").unwrap();
        git(&["add", "file.txt"]);
        fs::write(repo.join("file.txt"), "and more\n").unwrap();
        fs::write(repo.join("new.txt"), "untracked\n").unwrap();
        let work = not_pushed(&repo).unwrap();
        assert_eq!(work.commits, 2);
        assert_eq!(work.files, ["file.txt", "new.txt"]);
        assert_eq!(not_pushed(Path::new("/nowhere")), None);
    }
}
