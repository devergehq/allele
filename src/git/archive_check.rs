//! Proving a discarded session is fully archived before its trash copy is
//! stripped (DEV-1473). Kept apart from `git/mod.rs`, which sits at the
//! file-size ratchet; re-exported from there, so callers use `crate::git::*`.

use std::path::{Path, PathBuf};

use super::{
    archive_ref_name, auto_commit_if_dirty, fetch_session_branch, git_cmd, is_git_repo, run_git,
    run_git_stdout,
};
use crate::errors::AlleleError;

/// [`super::archive_session`], but an auto-commit failure is an error too
/// (DEV-1473). The fetch still runs when the commit fails, so whatever *was*
/// committed is archived either way; only the verdict differs.
///
/// Discard uses this to decide whether the trash copy may be stripped down to
/// git-ignored files. `Ok` means every tracked change and every untracked,
/// non-ignored file is in `refs/allele/archive/<session-id>`.
pub fn archive_session_complete(
    canonical: &Path,
    clone: &Path,
    session_id: &str,
) -> crate::errors::Result<()> {
    let commit = auto_commit_if_dirty(clone);
    let fetch = fetch_session_branch(canonical, clone, session_id);
    commit?;
    fetch
}

/// Confirm that the archive ref in `canonical` holds everything git tracks
/// in `worktree` (DEV-1473): the worktree is clean (no staged, unstaged or
/// untracked non-ignored changes, submodules included) and its `HEAD` is
/// the commit at `refs/allele/archive/<session-id>`. `Err` carries the
/// reason it does not.
pub fn archive_covers_worktree(
    canonical: &Path,
    worktree: &Path,
    session_id: &str,
) -> crate::errors::Result<()> {
    let fail = |why: String| Err(AlleleError::Git(why));
    if !is_git_repo(worktree) {
        return fail(format!("not a git worktree: {}", worktree.display()));
    }
    let mut status = git_cmd(Some(worktree));
    status
        .arg("status")
        .arg("--porcelain=v1")
        .arg("-z")
        .arg("--untracked-files=all")
        .arg("--ignore-submodules=none");
    let out =
        run_git(status, "status (archive check)").map_err(|e| AlleleError::Git(e.to_string()))?;
    if !out.stdout.is_empty() {
        return fail("worktree has changes the archive does not hold".to_string());
    }

    let mut head = git_cmd(Some(worktree));
    head.arg("rev-parse").arg("--verify").arg("HEAD^{commit}");
    let head = run_git_stdout(head, "rev-parse HEAD (archive check)")
        .map_err(|e| AlleleError::Git(e.to_string()))?;
    let mut archived = git_cmd(Some(canonical));
    archived
        .arg("rev-parse")
        .arg("--verify")
        .arg(format!("{}^{{commit}}", archive_ref_name(session_id)));
    let archived = run_git_stdout(archived, "rev-parse archive ref (archive check)")
        .map_err(|e| AlleleError::Git(e.to_string()))?;
    if head != archived {
        return fail(format!(
            "worktree HEAD {head} is not the archived commit {archived}"
        ));
    }
    Ok(())
}

/// Paths, relative to `worktree`, whose content git itself holds: plainly
/// tracked files and untracked files that are not ignored (DEV-1473).
///
/// Tracked entries flagged `assume-unchanged` or `skip-worktree` are left
/// out, since their working copy may differ from the commit without
/// `git status` saying so. A submodule appears as its directory; callers
/// that delete only non-directories therefore leave submodules alone.
pub fn paths_held_by_git(worktree: &Path) -> crate::errors::Result<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStrExt;
    let mut cmd = git_cmd(Some(worktree));
    cmd.arg("ls-files")
        .arg("-z")
        .arg("-v")
        .arg("--cached")
        .arg("--others")
        .arg("--exclude-standard");
    let out = run_git(cmd, "ls-files (strip)").map_err(|e| AlleleError::Git(e.to_string()))?;
    Ok(out
        .stdout
        .split(|b| *b == 0)
        .filter_map(|rec| match rec {
            // `H` = tracked and cached as-is; `?` = untracked, not ignored.
            [b'H' | b'?', b' ', path @ ..] if !path.is_empty() => {
                Some(PathBuf::from(std::ffi::OsStr::from_bytes(path)))
            }
            _ => None,
        })
        .collect())
}
