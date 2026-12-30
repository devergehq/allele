//! Typed wrapper around subprocess `git` calls for the clone/session
//! branch-and-archive pipeline.
//!
//! ## Why shell out
//!
//! Allele is macOS-only and targets developer workstations where `git`
//! is universally present (via the Xcode Command Line Tools). Every operation
//! we need is a cheap one-shot — `init`, `fetch`, `merge`, `status`.
//! Shelling out gives 100% correct git semantics with zero crate dependency
//! bloat and follows the existing Allele pattern of shelling to `claude`
//! and FFI'ing to `clonefile(2)`.
//!
//! ## Ref namespace
//!
//! - `refs/heads/allele/session/<session-id>` — session work branch in the
//!   clone, rooted at canonical's HEAD at clone time. Lives in the clone's
//!   own `.git/` until archived back.
//! - `refs/allele/archive/<session-id>` — session work fetched back into
//!   canonical on discard. Deleted with its Archives row and trash entry
//!   after `archive_retention_days` (see `crate::archive_retention`).
//!

use std::path::Path;
use std::process::Command;
use tracing::warn;

use crate::errors::AlleleError;

mod archive_check;
pub mod clone;
pub use archive_check::{archive_covers_worktree, archive_session_complete, paths_held_by_git};

pub mod snapshot;

/// Build a `git` command with the standard Allele environment — inline
/// identity flags so commits work even when the user has no global git
/// identity configured, `GIT_CONFIG_NOSYSTEM=1` so `/etc/gitconfig` is
/// ignored (system-wide hooks can't interfere with Allele's internal
/// operations), and an optional `-C <repo>` to run as if the CWD were
/// the given path.
fn git_cmd(repo: Option<&Path>) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    if let Some(path) = repo {
        cmd.arg("-C").arg(path);
    }
    cmd.arg("-c").arg("user.email=allele@local");
    cmd.arg("-c").arg("user.name=Allele");
    cmd
}

/// Build a `git` command that honours the user's **full** git config
/// (including system gitconfig where macOS stores credential helpers).
///
/// Use this instead of [`git_cmd`] for operations that hit a remote the
/// user owns (pull, fetch) — those need `credential.helper=osxkeychain`
/// from `/etc/gitconfig` to work with HTTPS repos. Interactive prompts
/// are disabled so the subprocess never hangs waiting for stdin.
fn user_git_cmd(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo);
    never_ask(&mut cmd);
    cmd
}

/// Prevent interactive prompts (no TTY in background subprocess).
fn never_ask(cmd: &mut Command) {
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
}

/// Execute a `git` subprocess and return its `Output`, converting non-zero
/// exit into an error that includes stderr.
fn run_git(mut cmd: Command, context: &str) -> anyhow::Result<std::process::Output> {
    let output = cmd
        .output()
        .map_err(|e| anyhow::anyhow!("failed to spawn git ({context}): {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("git {context} failed: {}", stderr.trim());
    }
    Ok(output)
}

/// Execute a `git` subprocess and return its trimmed stdout as a `String`.
fn run_git_stdout(cmd: Command, context: &str) -> anyhow::Result<String> {
    let output = run_git(cmd, context)?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Return true if `git` is on PATH and responds to `git --version`.
///
/// This is the startup check — if it returns false, Allele should refuse
/// to start with a friendly error pointing the user at `xcode-select --install`.
/// The result is cheap (~5ms) but callers should cache it rather than
/// re-running it per operation.
pub fn git_available() -> bool {
    let mut cmd = Command::new("git");
    cmd.arg("--version");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    cmd.output().map(|o| o.status.success()).unwrap_or(false)
}

/// Return true if `path` is inside a git work tree.
pub fn is_git_repo(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    let mut cmd = git_cmd(Some(path));
    cmd.arg("rev-parse").arg("--is-inside-work-tree");
    matches!(
        cmd.output().ok().map(|o| (o.status.success(), o.stdout)),
        Some((true, stdout)) if String::from_utf8_lossy(&stdout).trim() == "true"
    )
}

/// Count the entries the changes panel would list for `path`.
///
/// Deliberately routed through `status_changes` — the panel's own parser —
/// so that "N changed" in the session header and the panel's row count are
/// the *same unit*. A raw `--porcelain` line count would disagree: `MM` is
/// one line but two panel rows (staged + unstaged side), while `UU` is one
/// line and one row. See `parse_porcelain_z`.
///
/// Returns `None` when `path` is not a git repo or git fails, so callers can
/// tell "clean" apart from "not known yet".
pub fn working_tree_change_count(path: &Path) -> Option<usize> {
    if !is_git_repo(path) {
        return None;
    }
    status_changes(path).ok().map(|files| files.len())
}

/// Return true if the working tree has uncommitted changes (staged,
/// unstaged, or untracked files). Shares one code path with
/// `working_tree_change_count` so the changes panel and the header count
/// can never disagree about what "dirty" means.
pub fn is_working_tree_dirty(path: &Path) -> bool {
    working_tree_change_count(path).is_some_and(|count| count > 0)
}

/// [`is_working_tree_dirty`] for a check that nobody at this Mac asked for. It
/// takes no lock, so it can't get in the way of the user's own git command.
/// Slower on a stale index, which it leaves as it is.
pub fn is_dirty_without_lock(path: &Path) -> bool {
    let mut cmd = git_cmd(Some(path));
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    is_git_repo(path) && status_with(cmd).is_ok_and(|files| !files.is_empty())
}

/// Return true if the repo has a remote with the given name (e.g. `"origin"`).
pub fn has_remote(repo: &Path, name: &str) -> bool {
    if !is_git_repo(repo) {
        return false;
    }
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("remote");
    match cmd.output() {
        Ok(o) if o.status.success() => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            stdout.lines().any(|line| line.trim() == name)
        }
        _ => false,
    }
}

/// Return the fetch URL configured for remote `name` (e.g. `"origin"`), or
/// `None` if the repo has no such remote. Used to give a session a portable
/// project identity for cross-machine sync (see `crate::sync::identity`).
pub fn remote_url(repo: &Path, name: &str) -> Option<String> {
    if !is_git_repo(repo) {
        return None;
    }
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("remote").arg("get-url").arg(name);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!url.is_empty()).then_some(url)
}

/// Number of commits on the current branch not yet on its upstream, or `None`
/// if the branch has no configured upstream (`@{u}`). Used by session sync-up
/// to refuse pushing a session whose code isn't on the remote — the bundle
/// carries the transcript but not the code (see design §2.5).
pub fn unpushed_commit_count(repo: &Path) -> Option<usize> {
    if !is_git_repo(repo) {
        return None;
    }
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("rev-list").arg("--count").arg("@{u}..HEAD");
    let output = cmd.output().ok()?;
    // A non-zero exit means no upstream is configured → "not pushed anywhere".
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<usize>()
        .ok()
}

/// Work in a folder that exists nowhere else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotPushed {
    /// Commits of the current branch that no remote is known to have.
    pub commits: usize,
    /// Files with changes that aren't committed, each once.
    pub files: Vec<String>,
}

/// What in `repo` isn't on any remote, as of its last fetch or push, or `None`
/// if git doesn't say. Unlike [`unpushed_commit_count`] it needs no upstream:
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

/// Every remote the repo has, in `git remote` order. Empty for a repo with
/// none, and for a path that is not a repo.
pub fn list_remotes(repo: &Path) -> Vec<String> {
    if !is_git_repo(repo) {
        return Vec::new();
    }
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("remote");
    run_git_stdout(cmd, "remote")
        .map(|out| {
            out.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The branch `refs/remotes/<remote>/HEAD` points at, without the remote
/// prefix (`develop` for `upstream/develop`). `None` when that ref is missing:
/// the caller shows the base branch as unset rather than guessing (DEV-1510).
pub fn remote_head_branch(repo: &Path, remote: &str) -> Option<String> {
    if !is_git_repo(repo) || remote.is_empty() {
        return None;
    }
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("symbolic-ref")
        .arg("--quiet")
        .arg("--short")
        .arg(format!("refs/remotes/{remote}/HEAD"));
    run_git_stdout(cmd, "symbolic-ref remote HEAD")
        .ok()
        .map(|s| strip_remote_prefix(s.trim(), remote).to_string())
        .filter(|s| !s.is_empty())
}

/// The branch a session's work is judged against when asking "would closing
/// it lose anything?" (DEV-1260), as `(display name, full ref)`.
///
/// The configured base branch wins, and is never second-guessed: if it is set
/// but resolves to nothing, the answer is `None` rather than a guess. A session
/// read 637 commits "not on `origin/main`" because that repo integrates on
/// another branch, which is exactly the misreading a guess makes. Unset, the
/// base is what `<remote>/HEAD` points at, and nothing else: with no remote, or
/// no `<remote>/HEAD`, the base is unknown (DEV-1510).
///
/// The remote-tracking ref is preferred over the local branch because it is
/// where merged work actually lands. Read-only: nothing is fetched.
pub fn resolve_base_ref(
    repo: &Path,
    configured: Option<&str>,
    remote: Option<&str>,
) -> Option<(String, String)> {
    if !is_git_repo(repo) {
        return None;
    }
    let name = match configured
        .map(|b| strip_optional_remote(b.trim(), remote).to_string())
        .filter(|b| !b.is_empty())
    {
        Some(name) => name,
        None => remote_head_branch(repo, remote?)?,
    };
    let remote_ref = remote.map(|r| format!("refs/remotes/{r}/{name}"));
    remote_ref
        .into_iter()
        .chain([format!("refs/heads/{name}")])
        .find(|r| ref_exists(repo, r))
        .map(|r| (name, r))
}

/// Commits on `HEAD` with no patch-equivalent on `base_ref`, by `git cherry`.
///
/// Patch identity rather than ancestry, so a commit that landed on the base
/// through a squash or a rebase counts as landed. A raw `rev-list --count`
/// would report it as unique work and overstate what closing the session
/// loses. `None` when git fails, so callers can say "can't tell" rather than
/// "nothing".
pub fn commits_not_on(repo: &Path, base_ref: &str) -> Option<usize> {
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("cherry").arg(base_ref).arg("HEAD");
    let out = run_git(cmd, "cherry").ok()?;
    let unique = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.starts_with('+'))
        .count();
    // Several commits squashed into one match no single patch id, so cherry
    // still reports them. If merging HEAD into the base would change nothing,
    // the work has landed regardless of how it was shaped on the way in.
    if unique > 0 && merge_into_is_noop(repo, base_ref) {
        return Some(0);
    }
    Some(unique)
}

/// True when merging `HEAD` into `base_ref` would leave the base's tree
/// unchanged: everything `HEAD` changed is already there. Any failure,
/// a conflict included, answers `false` (the conservative direction).
fn merge_into_is_noop(repo: &Path, base_ref: &str) -> bool {
    let mut merge = git_cmd(Some(repo));
    merge
        .arg("merge-tree")
        .arg("--write-tree")
        .arg(base_ref)
        .arg("HEAD");
    let Ok(merged) = run_git_stdout(merge, "merge-tree --write-tree") else {
        return false;
    };
    let mut tree = git_cmd(Some(repo));
    tree.arg("rev-parse").arg(format!("{base_ref}^{{tree}}"));
    match run_git_stdout(tree, "rev-parse base tree") {
        Ok(base_tree) => merged.lines().next().map(str::trim) == Some(base_tree.as_str()),
        Err(_) => false,
    }
}

/// Result of a best-effort source-root pull before a new session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullOutcome {
    /// The pull fast-forwarded the branch, or it was already up to date —
    /// either way the source is current.
    UpToDate,
    /// The checked-out branch has diverged from its upstream and cannot be
    /// fast-forwarded (it has local commits, or the remote has commits we'd
    /// have to merge/rebase in). This is a **normal** state for an active
    /// branch, not a failure: we leave the working tree untouched and clone
    /// from current HEAD. Callers should treat this as benign — no user-facing
    /// warning — since the whole session pipeline proceeds regardless.
    Diverged,
}

/// Best-effort `git pull` on the source root before creating a session.
///
/// Forces **fast-forward-only merge** (`-c pull.rebase=false pull --ff-only`)
/// so behaviour is deterministic regardless of the user's `pull.rebase` /
/// `pull.ff` config: either the branch fast-forwards, or the pull aborts with
/// a recognisable "not possible to fast-forward" error. A divergent branch is
/// reported as [`PullOutcome::Diverged`] (benign, `Ok`) rather than an error,
/// because it is an expected state — the source simply isn't advanced and we
/// clone from where it is. Only genuine failures (auth, network, dirty tree,
/// not-a-repo) return `Err` and warrant surfacing to the user.
///
/// Unlike most helpers in this module, this intentionally does **not** use
/// `git_cmd()` — that sets `GIT_CONFIG_NOSYSTEM=1` which blocks the system
/// gitconfig where macOS stores `credential.helper=osxkeychain`. Since the
/// pull hits a remote the user owns, it needs their credential helpers, so we
/// build the command via [`user_git_cmd`].
pub fn pull(repo: &Path) -> crate::errors::Result<PullOutcome> {
    if !is_git_repo(repo) {
        return Err(AlleleError::Git(format!(
            "pull: not a git repo: {}",
            repo.display()
        )));
    }
    let mut cmd = user_git_cmd(repo);
    // Disable rebase and force fast-forward-only, overriding whatever the user
    // has in `pull.rebase` / `pull.ff`. This makes a divergent branch fail
    // predictably instead of attempting a merge or rebase.
    cmd.arg("-c").arg("pull.rebase=false");
    cmd.arg("pull").arg("--ff-only");
    match run_git(cmd, "pull") {
        Ok(_) => Ok(PullOutcome::UpToDate),
        Err(e) => {
            let msg = e.to_string();
            if is_non_fast_forward(&msg) {
                Ok(PullOutcome::Diverged)
            } else {
                Err(AlleleError::Git(msg))
            }
        }
    }
}

/// Detect git's "can't fast-forward because the branch diverged" failure.
///
/// Matches the messages `git pull --ff-only` emits when the local branch has
/// diverged from its upstream — the benign case we deliberately swallow. Kept
/// deliberately narrow so unrelated failures (auth, dirty tree, network) still
/// surface as real errors.
fn is_non_fast_forward(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    s.contains("not possible to fast-forward")
        || s.contains("can't be fast-forwarded")
        || s.contains("cannot be fast-forwarded")
        || s.contains("diverging branches")
}

/// Initialise `path` as a git repository and create an initial commit
/// capturing the current on-disk state.
///
/// Idempotent — if `path` is already a git repo, returns `Ok(())` without
/// modifying anything. Safe to call unconditionally on any project added
/// to Allele.
///
/// The initial commit uses Allele's inline identity, so no global git
/// config is required. `--no-verify` bypasses any pre-commit hooks the
/// user might have configured via `core.hooksPath`.
pub fn git_init(path: &Path) -> crate::errors::Result<()> {
    if is_git_repo(path) {
        return Ok(());
    }

    if !path.exists() {
        return Err(AlleleError::Git(format!(
            "git_init: path does not exist: {}",
            path.display()
        )));
    }

    // git init
    let mut cmd = git_cmd(Some(path));
    cmd.arg("init").arg("--quiet");
    run_git(cmd, "init").map_err(|e| AlleleError::Git(e.to_string()))?;

    // git add -A
    let mut cmd = git_cmd(Some(path));
    cmd.arg("add").arg("-A");
    run_git(cmd, "add").map_err(|e| AlleleError::Git(e.to_string()))?;

    // Check if there's anything to commit — empty dirs need --allow-empty
    let mut cmd = git_cmd(Some(path));
    cmd.arg("diff").arg("--cached").arg("--quiet");
    let has_staged = !cmd.output().map(|o| o.status.success()).unwrap_or(true);

    // git commit
    let mut cmd = git_cmd(Some(path));
    cmd.arg("commit")
        .arg("--no-verify")
        .arg("--quiet")
        .arg("-m")
        .arg("allele: initial state");
    if !has_staged {
        cmd.arg("--allow-empty");
    }
    run_git(cmd, "commit").map_err(|e| AlleleError::Git(e.to_string()))?;

    Ok(())
}

/// Create `refs/heads/allele/session/<id>` in the clone, rooted at HEAD,
/// and switch to it.
///
/// After this call, HEAD points at the new session branch and any
/// subsequent commits in the clone extend that branch.
pub fn create_session_branch(clone: &Path, session_id: &str) -> crate::errors::Result<()> {
    if !is_git_repo(clone) {
        return Err(AlleleError::Git(format!(
            "create_session_branch: not a git repo: {}",
            clone.display()
        )));
    }

    let branch = session_branch_name(session_id);

    // `git checkout -B <branch> HEAD` creates or resets the branch and
    // checks it out. Safer than `checkout -b` because it's idempotent if
    // the branch already exists (e.g. on session resume).
    let mut cmd = git_cmd(Some(clone));
    cmd.arg("checkout").arg("-B").arg(&branch).arg("HEAD");
    run_git(cmd, "checkout -B (session)").map_err(|e| AlleleError::Git(e.to_string()))?;

    Ok(())
}

/// Return all local branch names (`refs/heads/*`), sorted by most-recent
/// commit. Used to populate the "Branch name" field's existing-branch hint
/// in the new-session modal.
pub fn list_local_branches(repo: &Path) -> Vec<String> {
    if !is_git_repo(repo) {
        return Vec::new();
    }
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("for-each-ref")
        .arg("--sort=-committerdate")
        .arg("--format=%(refname:short)")
        .arg("refs/heads/");
    run_git_stdout(cmd, "for-each-ref (local branches)")
        .map(|s| {
            s.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// True if a local branch named exactly `name` exists.
pub fn local_branch_exists(repo: &Path, name: &str) -> bool {
    if !is_git_repo(repo) {
        return false;
    }
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("show-ref")
        .arg("--verify")
        .arg("--quiet")
        .arg(format!("refs/heads/{name}"));
    cmd.output().map(|o| o.status.success()).unwrap_or(false)
}

/// True if `repo` has the branch `name` of `remote`, as of its last fetch.
pub fn has_fetched_branch(repo: &Path, remote: &str, name: &str) -> bool {
    if !is_git_repo(repo) {
        return false;
    }
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("show-ref")
        .arg("--verify")
        .arg("--quiet")
        .arg(format!("refs/remotes/{remote}/{name}"));
    cmd.output().map(|o| o.status.success()).unwrap_or(false)
}

/// Check out an existing local branch, switching the working tree to it.
pub fn checkout_branch(clone: &Path, name: &str) -> crate::errors::Result<()> {
    if !is_git_repo(clone) {
        return Err(AlleleError::Git(format!(
            "checkout_branch: not a git repo: {}",
            clone.display()
        )));
    }
    let mut cmd = git_cmd(Some(clone));
    cmd.arg("checkout").arg(name);
    run_git(cmd, "checkout (existing branch)").map_err(|e| AlleleError::Git(e.to_string()))?;
    Ok(())
}

/// Strip a leading `<remote>/` from a user-typed branch name.
///
/// Typing `origin/feature/x` and `feature/x` must select the same branch —
/// the remote qualifier is cosmetic. Only the project's *configured* remote is
/// stripped: Allele deliberately resolves against exactly one remote, so a
/// name qualified with some other remote is treated as a literal branch name
/// rather than silently retargeted.
///
/// The prefix is only removed when something remains after it, so a branch
/// literally named `origin` survives intact.
pub fn strip_remote_prefix<'a>(name: &'a str, remote: &str) -> &'a str {
    name.strip_prefix(remote)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|rest| !rest.is_empty())
        .unwrap_or(name)
}

/// [`strip_remote_prefix`] for a remote that may be unresolved: with no
/// remote there is no qualifier to strip, so the name is returned as typed.
pub fn strip_optional_remote<'a>(name: &'a str, remote: Option<&str>) -> &'a str {
    match remote {
        Some(r) => strip_remote_prefix(name, r),
        None => name,
    }
}

/// Whether a branch exists on `remote`, determined authoritatively.
///
/// Returns `Some(true)` / `Some(false)` when the remote answered, and `None`
/// when the query itself failed (network, auth, no such remote) — a state that
/// must never be conflated with "the branch isn't there".
///
/// Uses `ls-remote --exit-code`'s documented exit codes (`0` found, `2` no
/// matching refs) rather than parsing stderr, which is localised and varies
/// between git versions. The ref is matched as the full `refs/heads/<name>` so
/// `feat` cannot match `refs/heads/xfeat`.
fn remote_branch_exists(repo: &Path, remote: &str, name: &str) -> Option<bool> {
    let mut cmd = user_git_cmd(repo);
    cmd.arg("ls-remote")
        .arg("--exit-code")
        .arg("--heads")
        .arg(remote)
        .arg(format!("refs/heads/{name}"));
    match cmd.output().ok()?.status.code() {
        Some(0) => Some(true),
        Some(2) => Some(false),
        _ => None,
    }
}

/// Outcome of fetching a single branch from a remote.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RemoteBranchFetch {
    /// `refs/remotes/<remote>/<name>` is now current.
    Fetched,
    /// The remote answered and has no such branch.
    NotOnRemote,
    /// The fetch failed for some other reason (network, auth, no remote). The
    /// branch may well exist — callers must not treat this as absence.
    Failed(String),
}

/// Fetch a single branch into its remote-tracking ref, distinguishing "not on
/// the remote" from "the fetch broke".
///
/// The refspec is **forced** (`+`) and **fully qualified** on both sides, and
/// both halves are load-bearing:
///
/// - Without `+`, git rejects the remote-tracking update as non-fast-forward
///   whenever the branch was rebased or force-pushed, leaving the stale ref in
///   place — which would defeat this entire module's purpose on exactly the
///   long-lived PR-stacked branches it exists to keep current.
/// - Without the `refs/heads/` source qualifier, a bare `<name>` can resolve to
///   a *tag* of the same name, silently basing the session on a tag.
///
/// The happy path costs one round trip; the extra `ls-remote` disambiguation
/// is only paid on failure.
fn fetch_remote_branch(clone: &Path, remote: &str, name: &str) -> RemoteBranchFetch {
    let mut cmd = user_git_cmd(clone);
    cmd.arg("fetch")
        .arg(remote)
        .arg(format!("+refs/heads/{name}:refs/remotes/{remote}/{name}"));
    match run_git(cmd, &format!("fetch {remote} {name}")) {
        Ok(_) => RemoteBranchFetch::Fetched,
        Err(e) => match remote_branch_exists(clone, remote, name) {
            Some(false) => RemoteBranchFetch::NotOnRemote,
            _ => RemoteBranchFetch::Failed(e.to_string()),
        },
    }
}

/// True when the repo's git directory lives inside the repo itself.
///
/// An APFS clone copies the working tree verbatim — including a `.git` that is
/// a *file* rather than a directory, as used by `git worktree` linked worktrees,
/// submodules, and `--separate-git-dir`. Such a file holds an absolute
/// `gitdir:` pointer, so git commands run in the copy operate on the **original**
/// repository's refs. A `checkout -B` there would hard-reset the user's real
/// branch in their canonical repo, which the "the clone is disposable" safety
/// argument otherwise relies on being impossible.
///
/// `--git-common-dir` is the shared directory for linked worktrees, so it
/// catches the pointer case that `--git-dir` alone would not. Fails closed:
/// anything unresolvable is treated as unsafe.
fn has_self_contained_git_dir(repo: &Path) -> bool {
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("rev-parse").arg("--git-common-dir");
    let Ok(raw) = run_git_stdout(cmd, "rev-parse --git-common-dir") else {
        return false;
    };
    let dir = Path::new(raw.trim()).to_path_buf();
    let dir = if dir.is_absolute() {
        dir
    } else {
        repo.join(dir)
    };
    match (dir.canonicalize(), repo.canonicalize()) {
        (Ok(d), Ok(r)) => d.starts_with(&r),
        _ => false,
    }
}

/// Number of commits on local `name` that are absent from `<remote>/<name>`.
///
/// Used to report how much local-only history a reset is about to move off the
/// branch tip. Returns 0 when the count can't be determined — this only feeds a
/// warning message, never a control-flow decision.
fn commits_ahead_of_remote(clone: &Path, remote: &str, name: &str) -> usize {
    let mut cmd = git_cmd(Some(clone));
    cmd.arg("rev-list")
        .arg("--count")
        .arg(format!("{remote}/{name}..{name}"));
    run_git_stdout(cmd, "rev-list --count (ahead of remote)")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Create a session branch rooted at `base` rather than at the clone's HEAD.
///
/// This is the *base* a session starts from, which is a different question
/// from the one [`checkout_or_create_session_branch`] answers. That function
/// takes the branch the session will **work on** and hard-resets the clone's
/// copy of it to the remote; passing a project-wide default there would put
/// every session on the same branch and have them reset each other. Here the
/// session still lands on its own `session-<id>`, and `base` only decides
/// which commit that branch starts at.
///
/// The remote is authoritative, for the same reason it is in
/// `checkout_or_create_session_branch`: a stale local copy of `main` is
/// exactly the base nobody wants to start from.
///
/// 1. Remote has `base` — fetch it, root the session branch at
///    `<remote>/<base>`.
/// 2. Remote answered and has no such branch (or the project has no remote) —
///    root at the local `base`.
/// 3. Neither — **error**, so session creation aborts. Falling back to HEAD
///    would silently start the work somewhere the user did not ask for, which
///    is the failure mode this whole path exists to prevent. A fetch that
///    *failed* is also an error rather than an absence: the branch may well
///    exist and we must not guess.
///
/// An empty or whitespace-only `base` means "no preference" and roots at HEAD,
/// so a project setting left blank behaves exactly as it did before.
pub fn create_session_branch_from(
    clone: &Path,
    session_id: &str,
    base: &str,
    remote: Option<&str>,
) -> crate::errors::Result<()> {
    if !is_git_repo(clone) {
        return Err(AlleleError::Git(format!(
            "create_session_branch_from: not a git repo: {}",
            clone.display()
        )));
    }

    let name = strip_optional_remote(base.trim(), remote);
    if name.is_empty() {
        return create_session_branch(clone, session_id);
    }

    // No resolved remote (several to choose from and none set, or none at
    // all) means nothing is fetched: the local branch is the only candidate.
    let start_point = if let Some(remote) = remote.filter(|r| has_remote(clone, r)) {
        match fetch_remote_branch(clone, remote, name) {
            RemoteBranchFetch::Fetched => Some(format!("{remote}/{name}")),
            RemoteBranchFetch::NotOnRemote => None,
            RemoteBranchFetch::Failed(e) => {
                return Err(AlleleError::Git(format!(
                    "Could not reach '{remote}' to fetch the base branch '{name}': {e}\n\n\
                     The session was not created, because starting from a possibly stale \
                     copy of '{name}' risks basing work on the wrong commit. Check your \
                     network and git credentials, then try again."
                )));
            }
        }
    } else {
        None
    };

    let start_point = match start_point {
        Some(remote_ref) => remote_ref,
        None if local_branch_exists(clone, name) => name.to_string(),
        None => {
            let where_ = match remote {
                Some(r) => format!("locally or on '{r}'"),
                None => "locally (no remote is chosen for this project)".to_string(),
            };
            return Err(AlleleError::Git(format!(
                "The base branch '{name}' does not exist {where_}.\n\n\
                 The session was not created rather than starting from whatever the \
                 project happened to have checked out. Fix the base branch in Settings \
                 (it is set for this project or for all projects), or clear it to start \
                 from the project's current branch."
            )));
        }
    };

    let branch = session_branch_name(session_id);
    let mut cmd = git_cmd(Some(clone));
    cmd.arg("checkout").arg("-B").arg(&branch).arg(&start_point);
    run_git(cmd, "checkout -B (session from base)")
        .map_err(|e| AlleleError::Git(explain_checkout_failure(name, &e.to_string())))?;

    Ok(())
}

/// How [`checkout_or_create_session_branch`] resolved the branch for a new
/// session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionBranchOutcome {
    /// A fresh session branch was created (and renamed to the custom name).
    CreatedNew,
    /// A local-only branch was checked out as-is, because the remote does not
    /// have a branch by that name.
    CheckedOutLocal,
    /// The branch was fetched and the clone's local copy hard-reset to the
    /// remote tip — the normal path for a branch that exists upstream.
    ResetToRemote,
}

/// Result of resolving a new session's branch, including anything the user
/// needs to be told about.
///
/// Reaching this type at all means the session is on the base the user asked
/// for. Anything that would leave it on a *different* base is an `Err` from
/// [`checkout_or_create_session_branch`] and must abort session creation —
/// see that function's contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBranchResolution {
    pub outcome: SessionBranchOutcome,
    /// Informational only: the branch is correct, but something about how it
    /// got there is worth reporting (e.g. local-only commits moved off the tip).
    pub warning: Option<String>,
}

/// Resolve the branch a new session should sit on.
///
/// When `custom_branch` names a branch, the **remote is authoritative**:
///
/// 1. Any `<remote>/` qualifier the user typed is stripped — `origin/foo` and
///    `foo` are the same request.
/// 2. The branch is fetched from `remote` and the clone's local copy is
///    hard-reset onto the fetched tip ([`SessionBranchOutcome::ResetToRemote`]).
/// 3. If the remote genuinely has no such branch, an existing local-only branch
///    is checked out instead ([`SessionBranchOutcome::CheckedOutLocal`]).
/// 4. Otherwise a fresh session branch is created at HEAD and renamed to the
///    sanitised custom name ([`SessionBranchOutcome::CreatedNew`]).
///
/// Resolving remote-first is the point. A session clone is an APFS copy of the
/// canonical repo, so *every* branch the user has ever checked out canonically
/// already exists locally at whatever commit canonical last saw. Checking the
/// local ref first therefore always won, and silently started sessions on a
/// stale base — worst on long-lived rebased or PR-stacked branches, where the
/// local copy has diverged from the remote tip.
///
/// The reset is safe **only** because `clone` is a disposable session
/// workspace: the user's canonical repo is never touched, and the pre-reset tip
/// remains in the clone's reflog. Never call this against a canonical repo.
///
/// Deliberately does *not* force the checkout: a clone inherits canonical's
/// uncommitted changes, and git carries those across a checkout when they don't
/// conflict and refuses when they would be overwritten. Refusing loudly beats
/// discarding the user's work in progress.
///
/// ## Failing closed
///
/// An `Err` means **the session must not be created**. Anything that would put
/// the session on a base other than the one requested — an unreachable remote,
/// a checkout blocked by uncommitted changes, a git directory outside the
/// workspace — returns `Err` rather than proceeding with a warning. Hours spent
/// on a stale base cost far more than retrying, so every message is worded for
/// the user and says how to fix it. `Ok` means the branch is what was asked for;
/// [`SessionBranchResolution::warning`] is informational only.
///
/// Network access (the fetch) means callers should run this off the UI thread.
pub fn checkout_or_create_session_branch(
    clone: &Path,
    session_id: &str,
    custom_branch: Option<&str>,
    remote: Option<&str>,
) -> crate::errors::Result<SessionBranchResolution> {
    let mut warning = None;

    if let Some(raw) = custom_branch {
        let name = strip_optional_remote(raw.trim(), remote);
        if !name.is_empty() {
            // A clone whose `.git` is a pointer to some *other* repository
            // (linked worktree, submodule, --separate-git-dir) would have its
            // ref writes land on the user's real repo. Never hard-reset there,
            // and never quietly carry on from whatever base that leaves.
            if !has_self_contained_git_dir(clone) {
                return Err(AlleleError::Git(format!(
                    "Can't put this session on '{name}'. The project's git directory lives \
                     outside its folder (a linked worktree, submodule, or --separate-git-dir), \
                     so updating '{name}' here would rewrite branches in the original \
                     repository. Point the project at a standalone clone, then try again."
                )));
            }

            // 1. Remote first — always fetch, so the base is current even when
            //    a stale local branch of the same name exists.
            //    No resolved remote → nothing to fetch from (DEV-1510).
            if let Some(remote) = remote.filter(|r| has_remote(clone, r)) {
                match fetch_remote_branch(clone, remote, name) {
                    RemoteBranchFetch::Fetched => {
                        let ahead = if local_branch_exists(clone, name) {
                            commits_ahead_of_remote(clone, remote, name)
                        } else {
                            0
                        };
                        reset_branch_to_remote(clone, remote, name).map_err(|e| {
                            AlleleError::Git(explain_checkout_failure(name, &e.to_string()))
                        })?;
                        if ahead > 0 {
                            let plural = if ahead == 1 { "commit" } else { "commits" };
                            warning = Some(format!(
                                "'{name}' was reset to {remote}/{name}; {ahead} local-only \
                                 {plural} from your source repo are not on this session's \
                                 branch (recoverable from the workspace reflog)"
                            ));
                        }
                        return Ok(SessionBranchResolution {
                            outcome: SessionBranchOutcome::ResetToRemote,
                            warning,
                        });
                    }
                    RemoteBranchFetch::NotOnRemote => { /* fall through to local */ }
                    RemoteBranchFetch::Failed(e) => {
                        // Refuse rather than degrade to a possibly-stale local
                        // branch. Silently working from a stale base is the
                        // failure this function exists to prevent, and hours of
                        // work on the wrong base costs far more than a retry.
                        warn!("fetch of '{name}' from {remote} failed: {e}");
                        return Err(AlleleError::Git(format!(
                            "Can't reach {remote} to check '{name}' is up to date: {e}. \
                             The session was not created, because starting from a possibly \
                             stale copy of '{name}' risks losing work. Check your network and \
                             git credentials, then try again."
                        )));
                    }
                }
            }

            // 2. Local-only branch — the remote answered and genuinely has no
            //    branch by this name (or the project has no remote at all).
            if local_branch_exists(clone, name) {
                checkout_branch(clone, name).map_err(|e| {
                    AlleleError::Git(explain_checkout_failure(name, &e.to_string()))
                })?;
                return Ok(SessionBranchResolution {
                    outcome: SessionBranchOutcome::CheckedOutLocal,
                    warning,
                });
            }
        }
    }

    // 3. No match (or no custom name) → fresh session branch, optional rename.
    create_session_branch(clone, session_id)?;
    if let Some(raw) = custom_branch {
        let sanitised = sanitise_branch_name(strip_optional_remote(raw.trim(), remote), 100);
        if !sanitised.is_empty() {
            rename_current_branch(clone, &sanitised)?;
        }
    }
    Ok(SessionBranchResolution {
        outcome: SessionBranchOutcome::CreatedNew,
        warning,
    })
}

/// Turn a failed session checkout into a message that prescribes the *right*
/// remedy.
///
/// Git blocks a checkout for two distinct reasons and prescribes opposite fixes:
///
/// - **Modified tracked files** — "Your local changes to the following files
///   would be overwritten" → commit, stash, or discard.
/// - **Untracked files the target branch tracks** — "The following untracked
///   working tree files would be overwritten" → move or remove them. Committing
///   or stashing does nothing here, because the files are not tracked. This is
///   the case `--no-overwrite-ignore` deliberately surfaces: an ignored file such
///   as `.env`, inherited from the source repo, that the target branch tracks.
///
/// Both can fire at once. Asserting one when the other is true sends the user
/// down a fix that cannot work, so the reason is read off git's own output
/// rather than guessed.
///
/// Git's message already names the offending files, so it is quoted verbatim;
/// what it cannot know is that the fix belongs in the **source repo** — the
/// workspace is torn down when session creation is refused.
fn explain_checkout_failure(name: &str, err: &str) -> String {
    // Drop `run_git`'s internal framing ("git <context> failed: ") — the
    // subcommand and its flags mean nothing to someone reading a banner.
    let detail = err
        .strip_prefix("git ")
        .and_then(|rest| rest.split_once(" failed: "))
        .map(|(_, msg)| msg)
        .unwrap_or(err)
        .trim();

    let modified = detail.contains("local changes to the following files would be overwritten");
    let untracked = detail.contains("untracked working tree files would be overwritten");

    let remedy = match (modified, untracked) {
        (true, true) => {
            "Some files are modified and others are untracked. In the project's source repo, \
             commit or discard the modified ones and move or remove the untracked ones, then \
             try again."
        }
        (true, false) => {
            "Commit, stash, or discard those changes in the project's source repo, then try \
             again."
        }
        (false, true) => {
            "Those files are untracked in your source repo — often ones git ignores, such as \
             a local .env — but this branch tracks them. Move or remove them in the project's \
             source repo, then try again."
        }
        (false, false) => "Resolve this in the project's source repo, then try again.",
    };

    format!("Can't put this session on '{name}'. {detail}\n\n{remedy}")
}

/// Hard-move the clone's local `name` onto the already-fetched
/// `<remote>/<name>` and check it out, setting upstream tracking.
///
/// `--no-overwrite-ignore` is deliberate. Checkout's default is to overwrite
/// *ignored* files when the target commit tracks a path that is currently an
/// ignored file — silently destroying things like a local `.env` or scratch
/// database that the clone inherited from canonical and that exist in no git
/// object anywhere. Refusing the checkout is recoverable; clobbering is not.
///
/// Not forced otherwise: a clone inherits canonical's uncommitted changes, and
/// git carries those across a checkout when they don't conflict while refusing
/// when they would be overwritten. Both refusals surface as a caller warning.
fn reset_branch_to_remote(clone: &Path, remote: &str, name: &str) -> crate::errors::Result<()> {
    let mut cmd = git_cmd(Some(clone));
    cmd.arg("checkout")
        .arg("--no-overwrite-ignore")
        .arg("-B")
        .arg(name)
        .arg(format!("{remote}/{name}"));
    run_git(cmd, "checkout -B (reset to remote branch)")
        .map_err(|e| AlleleError::Git(e.to_string()))?;
    Ok(())
}

/// Fetch the session branch from a clone back into canonical as an archive
/// ref: `refs/allele/archive/<session-id>`.
///
/// Non-destructive on the clone side — fetch is read-only over the clone's
/// object database. Uses a local file-path remote, so no network is
/// involved and no special `protocol.file.allow` flag is required (the
/// CVE-2022-39253 restriction applies to submodule file:// clones, not
/// peer path fetches — verified experimentally on git 2.49.0).
pub fn fetch_session_branch(
    canonical: &Path,
    clone: &Path,
    session_id: &str,
) -> crate::errors::Result<()> {
    if !is_git_repo(canonical) {
        return Err(AlleleError::Git(format!(
            "fetch_session_branch: canonical is not a git repo: {}",
            canonical.display()
        )));
    }
    if !is_git_repo(clone) {
        return Err(AlleleError::Git(format!(
            "fetch_session_branch: clone is not a git repo: {}",
            clone.display()
        )));
    }

    // Use the clone's actual current branch — after auto-naming it may be
    // `allele/session/<uuid>/<slug>` rather than the original `allele/session/<uuid>`.
    let src = current_branch(clone).unwrap_or_else(|| session_branch_name(session_id));
    let dst = archive_ref_name(session_id);

    let mut cmd = git_cmd(Some(canonical));
    cmd.arg("fetch")
        .arg("--no-tags")
        .arg(clone)
        .arg(format!("{src}:{dst}"));
    run_git(cmd, "fetch (session → archive)").map_err(|e| AlleleError::Git(e.to_string()))?;

    Ok(())
}

/// If the clone's working tree has uncommitted changes, stage everything
/// and create a commit so the work is captured on the session branch
/// before archiving. Returns `true` if a commit was created.
pub fn auto_commit_if_dirty(clone: &Path) -> crate::errors::Result<bool> {
    if !is_working_tree_dirty(clone) {
        return Ok(false);
    }
    let mut add = git_cmd(Some(clone));
    add.arg("add").arg("-A");
    run_git(add, "add -A (auto-commit)").map_err(|e| AlleleError::Git(e.to_string()))?;

    let mut commit = git_cmd(Some(clone));
    commit
        .arg("commit")
        .arg("--no-verify")
        .arg("-m")
        .arg("allele: auto-commit uncommitted work before archive");
    run_git(commit, "commit (auto-commit)").map_err(|e| AlleleError::Git(e.to_string()))?;
    Ok(true)
}

/// Archive a clone's session work back into canonical by fetching the
/// session branch as `refs/allele/archive/<session-id>`.
///
/// Automatically commits any uncommitted changes in the clone first so
/// they are not lost when the clone is deleted.
///
/// Returns the fetch result — callers typically log it and proceed to
/// delete/trash the clone regardless of outcome.
pub fn archive_session(
    canonical: &Path,
    clone: &Path,
    session_id: &str,
) -> crate::errors::Result<()> {
    // Capture any uncommitted work before fetching the branch.
    if let Err(e) = auto_commit_if_dirty(clone) {
        warn!("auto_commit_if_dirty failed for {session_id}: {e}");
    }
    fetch_session_branch(canonical, clone, session_id)
}

/// Append a pattern to `.git/info/exclude` so git ignores it locally
/// without touching `.gitignore` (which would be committed).
pub fn exclude_pattern_in_clone(repo: &Path, pattern: &str) {
    let exclude = repo.join(".git").join("info").join("exclude");
    if let Ok(existing) = std::fs::read_to_string(&exclude) {
        if existing.lines().any(|l| l.trim() == pattern) {
            return;
        }
    }
    if let Some(parent) = exclude.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut file = match std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&exclude)
    {
        Ok(f) => f,
        Err(e) => {
            warn!("failed to open .git/info/exclude: {e}");
            return;
        }
    };
    use std::io::Write;
    let _ = writeln!(file, "{pattern}");
}

/// Delete a ref. Equivalent to `git update-ref -d <ref>`.
pub fn delete_ref(repo: &Path, ref_name: &str) -> crate::errors::Result<()> {
    if !is_git_repo(repo) {
        return Err(AlleleError::Git(format!(
            "delete_ref: not a git repo: {}",
            repo.display()
        )));
    }
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("update-ref").arg("-d").arg(ref_name);
    run_git(cmd, "update-ref -d").map_err(|e| AlleleError::Git(e.to_string()))?;
    Ok(())
}

// --- Archive browsing -----------------------------------------------------

/// An archived session ref in canonical, ready to browse or restore.
pub struct ArchiveEntry {
    pub session_id: String,
    #[allow(dead_code)] // stored for future display (tooltips, detail view)
    pub commit_hash: String,
    pub timestamp: u64, // unix epoch seconds
}

/// List all `refs/allele/archive/*` refs in `canonical`, sorted by
/// timestamp (most recent first). Returns an empty vec if canonical is
/// not a git repo or has no archive refs.
pub fn list_archive_refs(canonical: &Path) -> crate::errors::Result<Vec<ArchiveEntry>> {
    if !is_git_repo(canonical) {
        return Ok(Vec::new());
    }
    let mut cmd = git_cmd(Some(canonical));
    cmd.arg("for-each-ref")
        .arg("--format=%(refname)%09%(objectname:short)%09%(committerdate:unix)")
        .arg("refs/allele/archive/");
    let listing = run_git_stdout(cmd, "for-each-ref (list archives)")
        .map_err(|e| AlleleError::Git(e.to_string()))?;
    if listing.is_empty() {
        return Ok(Vec::new());
    }

    let mut entries = Vec::new();
    for line in listing.lines() {
        let parts: Vec<&str> = line.splitn(3, '\t').collect();
        if parts.len() < 3 {
            continue;
        }
        let session_id = parts[0]
            .strip_prefix("refs/allele/archive/")
            .unwrap_or(parts[0])
            .to_string();
        let commit_hash = parts[1].to_string();
        let timestamp = parts[2].trim().parse::<u64>().unwrap_or(0);
        entries.push(ArchiveEntry {
            session_id,
            commit_hash,
            timestamp,
        });
    }
    entries.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    Ok(entries)
}

// --- Branch introspection -----------------------------------------------

/// Read the current branch name (short form, e.g. `main` or
/// `allele/session/abc12345`). Returns `None` if the repo isn't a git
/// repo or HEAD is detached.
pub fn current_branch(repo: &Path) -> Option<String> {
    if !is_git_repo(repo) {
        return None;
    }
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("symbolic-ref").arg("--short").arg("HEAD");
    cmd.output().ok().and_then(|o| {
        if o.status.success() {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        } else {
            None
        }
    })
}

/// Extract the session ID from a branch name.
///
/// Handles both formats:
/// - Legacy: `allele/session/<uuid>` or `allele/session/<uuid>/<slug>`
/// - New: `session-<8hex>` or `<slug>-<8hex>`
///
/// For legacy format, returns the full UUID. For new format, returns the
/// 8-char short ID (callers may need to map this back to the full UUID
/// via state.json).
pub fn session_id_from_branch(branch: &str) -> Option<&str> {
    // Legacy format: allele/session/<uuid>[/<slug>]
    if let Some(rest) = branch.strip_prefix("allele/session/") {
        return Some(rest.split('/').next().unwrap_or(rest));
    }
    // New initial format: session-<8hex>
    if let Some(short_id) = branch.strip_prefix("session-") {
        if short_id.len() == 8 && short_id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(short_id);
        }
    }
    None
}

/// Extract the 8-char short ID suffix from a branch name like `<slug>-<8hex>`.
/// Returns `None` if the branch doesn't end with a valid 8-char hex suffix.
#[allow(dead_code)]
pub fn short_id_from_branch(branch: &str) -> Option<&str> {
    if branch.len() < 9 {
        return None;
    }
    // Last segment after the final hyphen must be exactly 8 hex chars
    let last_hyphen = branch.rfind('-')?;
    let suffix = &branch[last_hyphen + 1..];
    if suffix.len() == 8 && suffix.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(suffix)
    } else {
        None
    }
}

// --- Ref name helpers ---------------------------------------------------

/// Initial session branch name using the short ID (first 8 chars of UUID).
/// Format: `session-<8hex>` — a clean placeholder before LLM naming runs.
pub fn session_branch_name(session_id: &str) -> String {
    let short_id: String = session_id.chars().take(8).collect();
    format!("session-{short_id}")
}

/// Legacy branch name format (pre-naming-overhaul). Still recognised by
/// `session_id_from_branch` for backward compat during orphan cleanup.
pub fn legacy_session_branch_name(session_id: &str) -> String {
    format!("allele/session/{session_id}")
}

/// `refs/allele/archive/<session-id>` — archived session in canonical.
pub fn archive_ref_name(session_id: &str) -> String {
    format!("refs/allele/archive/{session_id}")
}

/// Branch name for a restored session — a label-derived slug suffixed with
/// the short session id, matching the shape of auto-named session branches
/// (e.g. `repair-bread-oven-12ab34cd`). Falls back to [`session_branch_name`]
/// when the label sanitises to nothing.
pub fn restored_branch_name(session_id: &str, label: &str) -> String {
    let short_id: String = session_id.chars().take(8).collect();
    let slug = sanitise_branch_name(&label.to_lowercase(), 80);
    if slug.is_empty() {
        session_branch_name(session_id)
    } else {
        format!("{slug}-{short_id}")
    }
}

/// Reactivate an archived session inside a freshly-created clone. The clone
/// is an APFS copy of canonical, so it already carries the
/// `refs/allele/archive/<session-id>` ref. Checks that ref out onto
/// `branch` (created or reset with `checkout -B`), leaving the clone's
/// working tree holding exactly the archived work.
///
/// Returns an error if the archive ref is missing from the clone — the
/// caller should then leave the archive entry in place so the user can
/// retry rather than silently losing the reference.
pub fn restore_archive_branch(
    clone: &Path,
    session_id: &str,
    branch: &str,
) -> crate::errors::Result<()> {
    if !is_git_repo(clone) {
        return Err(AlleleError::Git(format!(
            "restore_archive_branch: not a git repo: {}",
            clone.display()
        )));
    }

    let archive_ref = archive_ref_name(session_id);
    if !ref_exists(clone, &archive_ref) {
        return Err(AlleleError::Git(format!(
            "restore_archive_branch: archive ref {archive_ref} not found in clone {}",
            clone.display()
        )));
    }

    let mut cmd = git_cmd(Some(clone));
    cmd.arg("checkout").arg("-B").arg(branch).arg(&archive_ref);
    run_git(cmd, "checkout -B (restore archive)").map_err(|e| AlleleError::Git(e.to_string()))?;

    Ok(())
}

/// True if `ref_name` resolves in `repo` (any ref namespace).
fn ref_exists(repo: &Path, ref_name: &str) -> bool {
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("rev-parse")
        .arg("--verify")
        .arg("--quiet")
        .arg(ref_name);
    cmd.output().map(|o| o.status.success()).unwrap_or(false)
}

// --- Session auto-naming ------------------------------------------------

/// Extract a 3-5 word slug from a user prompt using keyword extraction.
/// Uses stop-word removal and positional weighting (earlier meaningful words
/// are preferred). Designed for voice-transcribed prompts that often start
/// with filler like "Alright, so I need you to...".
pub fn extract_slug_from_prompt(prompt: &str, max_words: usize) -> String {
    use std::collections::HashSet;

    // Common English stop words + voice-transcription filler.
    let stop_words: HashSet<&str> = [
        // Articles, pronouns, prepositions, conjunctions
        "a",
        "an",
        "the",
        "and",
        "or",
        "but",
        "in",
        "on",
        "at",
        "to",
        "for",
        "of",
        "with",
        "by",
        "from",
        "as",
        "into",
        "through",
        "during",
        "before",
        "after",
        "above",
        "below",
        "between",
        "out",
        "off",
        "over",
        "under",
        "again",
        "further",
        "then",
        "once",
        "is",
        "are",
        "was",
        "were",
        "be",
        "been",
        "being",
        "have",
        "has",
        "had",
        "having",
        "do",
        "does",
        "did",
        "doing",
        "will",
        "would",
        "could",
        "should",
        "may",
        "might",
        "shall",
        "can",
        "need",
        "must",
        "ought",
        "i",
        "me",
        "my",
        "myself",
        "we",
        "our",
        "ours",
        "ourselves",
        "you",
        "your",
        "yours",
        "yourself",
        "yourselves",
        "he",
        "him",
        "his",
        "himself",
        "she",
        "her",
        "hers",
        "herself",
        "it",
        "its",
        "itself",
        "they",
        "them",
        "their",
        "theirs",
        "themselves",
        "what",
        "which",
        "who",
        "whom",
        "this",
        "that",
        "these",
        "those",
        "am",
        "not",
        "no",
        "nor",
        "if",
        "than",
        "too",
        "very",
        "just",
        "about",
        "up",
        "so",
        "some",
        "such",
        "only",
        "same",
        "also",
        "how",
        "all",
        "each",
        "every",
        "both",
        "few",
        "more",
        "most",
        "other",
        "any",
        "here",
        "there",
        "when",
        "where",
        "why",
        "while",
        // Voice-transcription filler
        "alright",
        "right",
        "okay",
        "ok",
        "well",
        "yeah",
        "yep",
        "yes",
        "basically",
        "actually",
        "probably",
        "really",
        "kind",
        "like",
        "thing",
        "things",
        "gonna",
        "gotta",
        "wanna",
        "suppose",
        "guess",
        "mean",
        "know",
        "think",
        "want",
        "got",
        "get",
        "let",
        "say",
        "look",
        "see",
        "go",
        "going",
        "come",
        "coming",
        "make",
        "making",
        "take",
        "taking",
        "give",
        "giving",
        "put",
        "keep",
        "still",
        "now",
        "first",
        "second",
        "one",
        "two",
        "way",
        "something",
        // Common prompt preamble / filler verbs
        "please",
        "help",
        "start",
        "started",
        "starting",
        "working",
        "need",
        "looking",
        "trying",
        "another",
        "issue",
        "issues",
        "just",
        "new",
        "apply",
        "said",
        "previously",
        "opened",
        "bumped",
        "popped",
        "called",
        "set",
        "made",
        "using",
        "recently",
        "changes",
        "changed",
        "exact",
        "easy",
        "enough",
        // Positional/relational filler common in voice transcription
        "back",
        "whole",
        "sure",
        "relation",
        "lot",
        "lots",
        "bit",
        "much",
        "done",
        "already",
        "quite",
        "different",
        // Allele-contextual noise (present in nearly every prompt)
        "session",
        "branch",
        "allele",
        "claude",
    ]
    .iter()
    .copied()
    .collect();

    // Skip metadata-like prefix lines (e.g. "session branch: allele/session/...")
    // before extracting keywords from the actual request.
    let cleaned: String = prompt
        .lines()
        .filter(|line| {
            let trimmed = line.trim().to_lowercase();
            !trimmed.is_empty()
                && !trimmed.starts_with("session branch:")
                && !trimmed.starts_with("session id:")
        })
        .collect::<Vec<_>>()
        .join(" ");

    let mut seen = HashSet::new();
    let words: Vec<String> = cleaned
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 3)
        .filter(|w| !stop_words.contains(w))
        .filter(|w| seen.insert(w.to_string())) // deduplicate
        .map(|w| w.to_string())
        .collect();

    // Take up to max_words from the filtered list. Positional weighting is
    // implicit: earlier words in the prompt (after filler removal) appear first.
    let selected: Vec<&str> = words.iter().map(|s| s.as_str()).take(max_words).collect();

    if selected.is_empty() {
        return String::new();
    }

    selected.join("-")
}

/// Sanitise a string for use as a git branch name segment.
/// Lowercase, hyphens only, max length, no leading/trailing hyphens.
pub fn slugify(input: &str, max_len: usize) -> String {
    let slug: String = input
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let truncated: String = slug.chars().take(max_len).collect();
    truncated.trim_end_matches('-').to_string()
}

/// Rename a session branch from its initial `session-<8hex>` to the final
/// LLM-generated name (e.g. `fix-auth-5dc47535`). Idempotent — returns
/// `Ok(())` if the current branch is already the target name.
///
/// Also handles the legacy `allele/session/<id>` format for backward compat.
pub fn rename_session_branch(
    clone: &Path,
    _session_id: &str,
    new_branch_name: &str,
) -> crate::errors::Result<()> {
    if !is_git_repo(clone) {
        return Err(AlleleError::Git(format!(
            "rename_session_branch: not a git repo: {}",
            clone.display()
        )));
    }

    if let Some(current) = current_branch(clone) {
        if current == new_branch_name {
            return Ok(());
        }
    }

    rename_current_branch(clone, new_branch_name)
}

/// Legacy rename: from `allele/session/<id>` to `allele/session/<id>/<slug>`.
/// Kept for backward compat with sessions created before the naming overhaul.
#[allow(dead_code)]
pub fn legacy_rename_session_branch(
    clone: &Path,
    session_id: &str,
    slug: &str,
) -> crate::errors::Result<()> {
    if !is_git_repo(clone) {
        return Err(AlleleError::Git(format!(
            "legacy_rename_session_branch: not a git repo: {}",
            clone.display()
        )));
    }

    let old_branch = legacy_session_branch_name(session_id);
    let new_branch = format!("allele/session/{session_id}/{slug}");

    if let Some(current) = current_branch(clone) {
        if current == new_branch || current != old_branch {
            return Ok(());
        }
    }

    let mut cmd = git_cmd(Some(clone));
    cmd.arg("branch")
        .arg("-m")
        .arg(&old_branch)
        .arg(&new_branch);
    run_git(cmd, "branch -m (legacy session rename)")
        .map_err(|e| AlleleError::Git(e.to_string()))?;

    Ok(())
}

/// Sanitise a user-provided branch name for git.
///
/// Unlike `slugify` which converts everything to lowercase hyphenated slugs,
/// this preserves slashes (`feat/my-feature`) and mixed case. It only removes
/// characters that are invalid in git branch names.
pub fn sanitise_branch_name(input: &str, max_len: usize) -> String {
    let mut result = String::with_capacity(input.len());
    let mut last_was_sep = false;
    for c in input.chars() {
        if c.is_ascii_alphanumeric() || c == '/' || c == '-' || c == '_' || c == '.' {
            result.push(c);
            last_was_sep = false;
        } else if !last_was_sep {
            result.push('-');
            last_was_sep = true;
        }
    }
    // Trim leading/trailing separators and collapse double slashes.
    let trimmed = result.trim_matches(|c: char| c == '-' || c == '/' || c == '.');
    let collapsed: String = trimmed
        .replace("//", "/")
        .replace("..", ".")
        .replace(".lock", "-lock");
    if collapsed.len() > max_len {
        collapsed[..max_len]
            .trim_end_matches(['-', '/'])
            .to_string()
    } else {
        collapsed
    }
}

/// Rename the current branch to an arbitrary new name.
///
/// Unlike `rename_session_branch` which assumes the Allele session naming
/// convention, this function renames from whatever the current branch is
/// to `new_branch_name` directly. Skips if already on `new_branch_name`.
pub fn rename_current_branch(clone: &Path, new_branch_name: &str) -> crate::errors::Result<()> {
    if !is_git_repo(clone) {
        return Err(AlleleError::Git(format!(
            "rename_current_branch: not a git repo: {}",
            clone.display()
        )));
    }
    let current = current_branch(clone).unwrap_or_default();
    if current == new_branch_name {
        return Ok(());
    }
    let mut cmd = git_cmd(Some(clone));
    cmd.arg("branch")
        .arg("-m")
        .arg(&current)
        .arg(new_branch_name);
    run_git(cmd, "branch -m (rename current branch)")
        .map_err(|e| AlleleError::Git(e.to_string()))?;
    Ok(())
}

// --- Working-tree changes (changes panel) -------------------------------

/// What kind of change a file has, derived from a porcelain status code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    TypeChange,
    Unmerged,
    Untracked,
}

impl ChangeKind {
    fn from_code(code: char) -> Option<Self> {
        match code {
            'M' => Some(Self::Modified),
            'A' => Some(Self::Added),
            'D' => Some(Self::Deleted),
            'R' => Some(Self::Renamed),
            'C' => Some(Self::Copied),
            'T' => Some(Self::TypeChange),
            'U' => Some(Self::Unmerged),
            _ => None,
        }
    }

    /// Single-letter badge shown in the changes panel.
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::TypeChange => "T",
            Self::Unmerged => "U",
            Self::Untracked => "?",
        }
    }
}

/// One changed path in the working tree. A path that is both staged and
/// unstaged (e.g. porcelain `MM`) yields two entries, one per side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    /// Path relative to the repo root (the new path for renames).
    pub path: String,
    pub kind: ChangeKind,
    /// True if this entry describes the index (staged) side.
    pub staged: bool,
}

/// Parse `git status --porcelain -z` output into per-side entries.
///
/// The `-z` format is NUL-separated; rename/copy entries are followed by a
/// second NUL-terminated field holding the original path (which we skip —
/// the panel shows the new path).
fn parse_porcelain_z(raw: &str) -> Vec<ChangedFile> {
    let mut out = Vec::new();
    let mut fields = raw.split('\0');
    while let Some(entry) = fields.next() {
        if entry.len() < 4 {
            continue;
        }
        let mut chars = entry.chars();
        let x = chars.next().unwrap_or(' ');
        let y = chars.next().unwrap_or(' ');
        // entry[2] is the separator space; path starts at byte 3.
        let path = entry[3..].to_string();
        if x == '?' && y == '?' {
            out.push(ChangedFile {
                path,
                kind: ChangeKind::Untracked,
                staged: false,
            });
            continue;
        }
        // Rename/copy in either column carries an extra "orig path" field.
        if x == 'R' || x == 'C' || y == 'R' || y == 'C' {
            let _orig = fields.next();
        }
        // Merge conflicts use paired codes (`UU`, `AA`, `DD`, `AU`, …) that
        // would otherwise mislead as independent staged+unstaged changes —
        // surface them as a single unmerged entry instead.
        if x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D') {
            out.push(ChangedFile {
                path,
                kind: ChangeKind::Unmerged,
                staged: false,
            });
            continue;
        }
        if let Some(kind) = ChangeKind::from_code(x) {
            out.push(ChangedFile {
                path: path.clone(),
                kind,
                staged: true,
            });
        }
        if let Some(kind) = ChangeKind::from_code(y) {
            out.push(ChangedFile {
                path,
                kind,
                staged: false,
            });
        }
    }
    out
}

/// Enumerate staged + unstaged + untracked changes in `repo`.
pub fn status_changes(repo: &Path) -> Result<Vec<ChangedFile>, AlleleError> {
    status_with(git_cmd(Some(repo)))
}

fn status_with(mut cmd: Command) -> Result<Vec<ChangedFile>, AlleleError> {
    cmd.arg("status").arg("--porcelain").arg("-z");
    let output =
        run_git(cmd, "status --porcelain -z").map_err(|e| AlleleError::Git(e.to_string()))?;
    Ok(parse_porcelain_z(&String::from_utf8_lossy(&output.stdout)))
}

/// Hard cap on diff bytes handed to the UI — beyond this the diff is
/// truncated and flagged, so a giant generated file can't freeze rendering.
const DIFF_BYTE_CAP: usize = 512 * 1024;

/// A file diff prepared for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub text: String,
    pub truncated: bool,
    pub binary: bool,
}

/// Produce a unified diff for one file. `staged` diffs the index against
/// HEAD (`--cached`); otherwise the working tree against the index.
/// Untracked files are diffed against /dev/null so they render as all-added.
pub fn diff_file(
    repo: &Path,
    path: &str,
    kind: ChangeKind,
    staged: bool,
) -> Result<FileDiff, AlleleError> {
    let mut cmd = git_cmd(Some(repo));
    cmd.arg("diff").arg("--no-color");
    if kind == ChangeKind::Untracked {
        cmd.arg("--no-index").arg("--").arg("/dev/null").arg(path);
    } else {
        if staged {
            cmd.arg("--cached");
        }
        cmd.arg("--").arg(path);
    }
    // `git diff --no-index` exits 1 when the files differ, which is the
    // expected case — accept exit codes 0 and 1, fail on anything else.
    let output = cmd
        .output()
        .map_err(|e| AlleleError::Git(format!("failed to spawn git diff: {e}")))?;
    let code = output.status.code().unwrap_or(-1);
    if code != 0 && code != 1 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AlleleError::Git(format!(
            "git diff failed: {}",
            stderr.trim()
        )));
    }
    let bytes = &output.stdout;
    let truncated = bytes.len() > DIFF_BYTE_CAP;
    let slice = if truncated {
        &bytes[..DIFF_BYTE_CAP]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(slice).to_string();
    let binary = text
        .lines()
        .any(|l| l.starts_with("Binary files") || l.starts_with("GIT binary patch"));
    Ok(FileDiff {
        text,
        truncated,
        binary,
    })
}

/// Lines added / removed for one changes-panel row (one path, one side).
/// `binary` means git reported no line counts for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LineStat {
    pub added: u32,
    pub removed: u32,
    pub binary: bool,
}

/// Per-row line counts keyed by `(repo-relative path, staged side)` —
/// exactly the key a `ChangedFile` row has, so the panel and anything
/// else reading these counts (the terminal's path chips, DEV-1262) agree.
pub type LineStats = std::collections::HashMap<(String, bool), LineStat>;

/// Parse `git diff --numstat -z` output.
///
/// Each record is `added\tremoved\tpath\0`. A rename or copy leaves the
/// path field empty and follows it with two NUL-terminated fields, the old
/// path and then the new one; the panel lists the new path, so that is the
/// key. Binary files report `-` for both counts.
fn parse_numstat_z(raw: &str, staged: bool, out: &mut LineStats) {
    let mut fields = raw.split('\0');
    while let Some(record) = fields.next() {
        let mut parts = record.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            let _old = fields.next();
            match fields.next() {
                Some(new) if !new.is_empty() => new,
                _ => continue,
            }
        } else {
            path
        };
        let stat = match (added.parse::<u32>(), removed.parse::<u32>()) {
            (Ok(added), Ok(removed)) => LineStat {
                added,
                removed,
                binary: false,
            },
            _ => LineStat {
                binary: true,
                ..LineStat::default()
            },
        };
        out.insert((path.to_string(), staged), stat);
    }
}

/// Largest untracked file whose lines are counted for its `+N` stat.
/// Anything bigger is reported as binary rather than read on every refresh.
const UNTRACKED_COUNT_CAP: u64 = 1024 * 1024;

/// Line counts for every row `status_changes` lists: `git diff --numstat`
/// for each side, plus a newline count for untracked files (which git
/// diffs against nothing, so every line is an addition).
pub fn line_stats(repo: &Path, files: &[ChangedFile]) -> LineStats {
    let mut out = LineStats::new();
    for staged in [false, true] {
        let mut cmd = git_cmd(Some(repo));
        cmd.arg("diff").arg("--numstat").arg("-z").arg("--no-color");
        if staged {
            cmd.arg("--cached");
        }
        match run_git(cmd, "diff --numstat -z") {
            Ok(output) => {
                parse_numstat_z(&String::from_utf8_lossy(&output.stdout), staged, &mut out)
            }
            Err(e) => tracing::warn!("line stats: {e}"),
        }
    }
    for file in files.iter().filter(|f| f.kind == ChangeKind::Untracked) {
        out.insert(
            (file.path.clone(), false),
            count_untracked(&repo.join(&file.path)),
        );
    }
    out
}

fn count_untracked(path: &Path) -> LineStat {
    let binary = LineStat {
        binary: true,
        ..LineStat::default()
    };
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= UNTRACKED_COUNT_CAP => {}
        _ => return binary,
    }
    let Ok(bytes) = std::fs::read(path) else {
        return binary;
    };
    // git's own heuristic: a NUL in the first 8000 bytes means binary.
    if bytes.iter().take(8000).any(|&b| b == 0) {
        return binary;
    }
    let mut added = bytes.iter().filter(|&&b| b == b'\n').count() as u32;
    if bytes.last().is_some_and(|&b| b != b'\n') {
        added += 1; // a final line without a newline is still a line
    }
    LineStat {
        added,
        removed: 0,
        binary: false,
    }
}

// --- Tests --------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// Create a fresh canonical repo in a temp directory with a single
    /// committed file, and return the TempDir (keeps the repo alive) and
    /// the path.
    fn make_canonical(content: &str) -> (TempDir, PathBuf) {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().to_path_buf();
        fs::write(path.join("file.txt"), content).expect("write");
        git_init(&path).expect("git_init");
        (dir, path)
    }

    #[test]
    fn non_fast_forward_detects_divergence_messages() {
        // Real messages emitted by `git pull --ff-only` on a divergent branch.
        assert!(is_non_fast_forward(
            "fatal: Not possible to fast-forward, aborting."
        ));
        assert!(is_non_fast_forward(
            "hint: Diverging branches can't be fast-forwarded, you need to either:"
        ));
        // Case-insensitive.
        assert!(is_non_fast_forward("NOT POSSIBLE TO FAST-FORWARD"));
    }

    #[test]
    fn non_fast_forward_ignores_real_failures() {
        // Genuine failures must NOT be classified as benign divergence.
        assert!(!is_non_fast_forward(
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled"
        ));
        assert!(!is_non_fast_forward(
            "error: Your local changes to the following files would be overwritten by merge"
        ));
        assert!(!is_non_fast_forward(
            "fatal: unable to access 'https://...': Could not resolve host"
        ));
    }

    /// Get the current HEAD commit hash of a repo.
    fn head_commit(repo: &Path) -> String {
        let mut cmd = git_cmd(Some(repo));
        cmd.arg("rev-parse").arg("HEAD");
        run_git_stdout(cmd, "rev-parse HEAD (test)").expect("head")
    }

    /// Read a ref's target hash, or None if the ref doesn't exist.
    fn resolve_ref(repo: &Path, ref_name: &str) -> Option<String> {
        let mut cmd = git_cmd(Some(repo));
        cmd.arg("rev-parse").arg("--verify").arg(ref_name);
        cmd.output().ok().and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
    }

    /// List the files tracked in a commit's tree.
    fn ls_tree(repo: &Path, tree_ish: &str) -> Vec<String> {
        let mut cmd = git_cmd(Some(repo));
        cmd.arg("ls-tree")
            .arg("-r")
            .arg("--name-only")
            .arg(tree_ish);
        let out = run_git_stdout(cmd, "ls-tree (test)").expect("ls-tree");
        out.lines().map(|s| s.to_string()).collect()
    }

    #[test]
    fn git_available_on_dev_machine() {
        // Dev machines running Allele's test suite always have git.
        assert!(git_available());
    }

    #[test]
    fn is_git_repo_rejects_empty_dir() {
        let dir = TempDir::new().unwrap();
        assert!(!is_git_repo(dir.path()));
    }

    #[test]
    fn is_git_repo_accepts_initialised_dir() {
        let (_dir, path) = make_canonical("hello");
        assert!(is_git_repo(&path));
    }

    #[test]
    fn git_init_creates_dot_git() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("f.txt"), "x").unwrap();
        git_init(dir.path()).unwrap();
        assert!(dir.path().join(".git").is_dir());
    }

    #[test]
    fn git_init_creates_exactly_one_commit() {
        let (_dir, path) = make_canonical("hello");
        let mut cmd = git_cmd(Some(&path));
        cmd.arg("rev-list").arg("--count").arg("HEAD");
        let count = run_git_stdout(cmd, "rev-list").unwrap();
        assert_eq!(count, "1");
    }

    #[test]
    fn git_init_is_idempotent() {
        let (_dir, path) = make_canonical("hello");
        let head_before = head_commit(&path);
        // Second init should not create another commit.
        git_init(&path).unwrap();
        let head_after = head_commit(&path);
        assert_eq!(head_before, head_after);
    }

    #[test]
    fn git_init_works_on_empty_dir() {
        let dir = TempDir::new().unwrap();
        // Completely empty — no files at all.
        git_init(dir.path()).unwrap();
        assert!(is_git_repo(dir.path()));
    }

    #[test]
    fn is_working_tree_dirty_clean_repo() {
        let (_dir, path) = make_canonical("hello");
        assert!(!is_working_tree_dirty(&path));
    }

    #[test]
    fn is_working_tree_dirty_with_modifications() {
        let (_dir, path) = make_canonical("hello");
        fs::write(path.join("file.txt"), "modified").unwrap();
        assert!(is_working_tree_dirty(&path));
    }

    /// Git writes the index anew when a file's date changed, under a lock.
    #[test]
    fn a_check_without_lock_leaves_the_index_alone() {
        let (_dir, path) = make_canonical("same\n");
        let file = fs::File::options()
            .write(true)
            .open(path.join("file.txt"))
            .unwrap();
        let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        file.set_modified(earlier).unwrap();
        let index = || fs::read(path.join(".git/index")).unwrap();
        let before = index();
        assert!(!is_dirty_without_lock(&path));
        assert!(index() == before, "not touched");
        assert!(!is_working_tree_dirty(&path));
        assert!(index() != before, "the ordinary check does write it");
        fs::write(path.join("new.txt"), "x").unwrap();
        assert!(is_dirty_without_lock(&path));
    }

    #[test]
    fn is_working_tree_dirty_with_untracked() {
        let (_dir, path) = make_canonical("hello");
        fs::write(path.join("new.txt"), "untracked").unwrap();
        assert!(is_working_tree_dirty(&path));
    }

    #[test]
    fn change_count_is_none_outside_a_repo() {
        // `None` (not `Some(0)`) so the UI can say "unknown" rather than
        // asserting a clean tree it never actually observed.
        let dir = TempDir::new().unwrap();
        assert_eq!(working_tree_change_count(dir.path()), None);
    }

    #[test]
    fn change_count_is_zero_on_clean_repo() {
        let (_dir, path) = make_canonical("hello");
        assert_eq!(working_tree_change_count(&path), Some(0));
    }

    #[test]
    fn change_count_matches_changes_panel_entry_count() {
        // The contract that keeps the session header and the changes panel
        // from disagreeing: same parser, same unit. A staged-and-then-modified
        // file is one porcelain line but two panel rows.
        let (_dir, path) = make_canonical("hello");
        fs::write(path.join("file.txt"), "staged").unwrap();
        let mut add = git_cmd(Some(&path));
        add.arg("add").arg("file.txt");
        add.output().unwrap();
        fs::write(path.join("file.txt"), "staged then modified again").unwrap();
        fs::write(path.join("new.txt"), "untracked").unwrap();

        let panel_rows = status_changes(&path).unwrap().len();
        assert_eq!(working_tree_change_count(&path), Some(panel_rows));
        assert_eq!(panel_rows, 3, "MM yields two rows, plus one untracked");
    }

    #[test]
    fn create_session_branch_creates_and_checks_out_branch() {
        let (_dir, path) = make_canonical("hello");
        create_session_branch(&path, "testsession07").unwrap();

        let mut cmd = git_cmd(Some(&path));
        cmd.arg("symbolic-ref").arg("HEAD");
        let head_ref = run_git_stdout(cmd, "symbolic-ref HEAD (test)").unwrap();
        // New format: session-<first 8 chars of id>
        assert_eq!(head_ref, "refs/heads/session-testsess");
    }

    #[test]
    fn create_session_branch_points_at_head() {
        let (_dir, path) = make_canonical("hello");
        let head_before = head_commit(&path);
        create_session_branch(&path, "testsession08").unwrap();
        let head_after = head_commit(&path);
        assert_eq!(head_before, head_after);
    }

    #[test]
    fn restored_branch_name_derives_lowercase_slug_and_short_id() {
        let name =
            restored_branch_name("12ab34cd-0000-4000-8000-000000000001", "Repair Bread Oven");
        assert_eq!(name, "repair-bread-oven-12ab34cd");
    }

    #[test]
    fn restored_branch_name_falls_back_when_label_empty() {
        let name = restored_branch_name("abcd1234-0000", "   ");
        assert_eq!(name, session_branch_name("abcd1234-0000"));
    }

    #[test]
    fn restore_archive_branch_checks_out_archived_work() {
        let (_dir, path) = make_canonical("v1");

        // A second commit stands in for the archived session work.
        fs::write(path.join("file.txt"), "archived work").unwrap();
        let mut add = git_cmd(Some(&path));
        add.arg("add").arg("-A");
        run_git(add, "add (test)").unwrap();
        let mut commit = git_cmd(Some(&path));
        commit.arg("commit").arg("-m").arg("archived work");
        run_git(commit, "commit (test)").unwrap();
        let archived = head_commit(&path);

        // Park it under an archive ref, then rewind the working branch so the
        // restore must actually move HEAD forward.
        let sid = "abc12345-0000-0000-0000-000000000000";
        let mut update = git_cmd(Some(&path));
        update
            .arg("update-ref")
            .arg(archive_ref_name(sid))
            .arg(&archived);
        run_git(update, "update-ref (test)").unwrap();
        let mut reset = git_cmd(Some(&path));
        reset.arg("reset").arg("--hard").arg("HEAD~1");
        run_git(reset, "reset (test)").unwrap();
        assert_ne!(head_commit(&path).trim(), archived.trim());

        restore_archive_branch(&path, sid, "restored-branch").unwrap();

        assert_eq!(head_commit(&path).trim(), archived.trim());
        assert_eq!(current_branch(&path).as_deref(), Some("restored-branch"));
    }

    #[test]
    fn restore_archive_branch_errors_when_ref_missing() {
        let (_dir, path) = make_canonical("v1");
        let err = restore_archive_branch(&path, "no-such-session", "b");
        assert!(err.is_err());
    }

    /// Create a named branch pointing at HEAD without switching to it.
    fn make_branch(repo: &Path, name: &str) {
        let mut cmd = git_cmd(Some(repo));
        cmd.arg("branch").arg(name);
        run_git(cmd, "branch (test fixture)").unwrap();
    }

    #[test]
    fn local_branch_exists_detects_present_and_absent() {
        let (_dir, path) = make_canonical("hello");
        make_branch(&path, "feature/x");
        assert!(local_branch_exists(&path, "feature/x"));
        assert!(!local_branch_exists(&path, "does-not-exist"));
    }

    #[test]
    fn list_local_branches_includes_created_branch() {
        let (_dir, path) = make_canonical("hello");
        make_branch(&path, "alpha");
        let branches = list_local_branches(&path);
        assert!(branches.iter().any(|b| b == "alpha"));
    }

    #[test]
    fn checkout_branch_switches_head() {
        let (_dir, path) = make_canonical("hello");
        make_branch(&path, "topic");
        checkout_branch(&path, "topic").unwrap();
        assert_eq!(current_branch(&path).as_deref(), Some("topic"));
    }

    #[test]
    fn session_branch_checks_out_local_only_branch() {
        let (_dir, path) = make_canonical("hello");
        make_branch(&path, "existing-feature");

        let res = checkout_or_create_session_branch(
            &path,
            "sessionid01",
            Some("existing-feature"),
            Some("origin"),
        )
        .unwrap();

        // No remote at all, so the local branch is the best available base.
        assert_eq!(res.outcome, SessionBranchOutcome::CheckedOutLocal);
        assert_eq!(current_branch(&path).as_deref(), Some("existing-feature"));
    }

    #[test]
    fn session_branch_creates_new_when_name_unknown() {
        let (_dir, path) = make_canonical("hello");

        let res = checkout_or_create_session_branch(
            &path,
            "sessionid02",
            Some("brand-new-branch"),
            Some("origin"),
        )
        .unwrap();

        assert_eq!(res.outcome, SessionBranchOutcome::CreatedNew);
        // Falls back to creating the session branch then renaming it.
        assert_eq!(current_branch(&path).as_deref(), Some("brand-new-branch"));
        assert!(local_branch_exists(&path, "brand-new-branch"));
    }

    #[test]
    fn session_branch_creates_session_name_when_no_custom() {
        let (_dir, path) = make_canonical("hello");

        let res =
            checkout_or_create_session_branch(&path, "sessionid03", None, Some("origin")).unwrap();

        assert_eq!(res.outcome, SessionBranchOutcome::CreatedNew);
        assert_eq!(current_branch(&path).as_deref(), Some("session-sessioni"));
    }

    #[test]
    fn strip_remote_prefix_removes_configured_remote_only() {
        // The remote qualifier is cosmetic — both spellings name one branch.
        assert_eq!(
            strip_remote_prefix("origin/feature/x", "origin"),
            "feature/x"
        );
        assert_eq!(strip_remote_prefix("feature/x", "origin"), "feature/x");
        // A different remote is not ours to reinterpret.
        assert_eq!(
            strip_remote_prefix("upstream/feat", "origin"),
            "upstream/feat"
        );
        // Honours a non-default configured remote.
        assert_eq!(strip_remote_prefix("upstream/feat", "upstream"), "feat");
        // Nothing left after the prefix → keep the literal name.
        assert_eq!(strip_remote_prefix("origin", "origin"), "origin");
        assert_eq!(strip_remote_prefix("origin/", "origin"), "origin/");
        // Prefix must be a whole path segment.
        assert_eq!(strip_remote_prefix("originals/x", "origin"), "originals/x");
    }

    // --- create_session_branch_from (DEV-691) -----------------------------

    #[test]
    fn session_branch_from_base_roots_at_the_remote_tip() {
        let (_up_dir, up, _clone_dir, clone) = make_upstream_and_clone("develop");
        // Move upstream's `develop` on after the clone, so a stale local copy
        // and the remote tip are different commits.
        let ahead = commit_file(&up, "v2-on-develop");

        create_session_branch_from(&clone, "sessionid91", "develop", Some("origin")).unwrap();

        // The session is on its OWN branch, never on the base itself — that is
        // the distinction this function exists for.
        assert_eq!(current_branch(&clone).as_deref(), Some("session-sessioni"));
        assert_eq!(head_commit(&clone), ahead, "should start at the remote tip");
    }

    #[test]
    fn session_branch_from_base_accepts_a_remote_qualified_name() {
        let (_up_dir, _up, _clone_dir, clone) = make_upstream_and_clone("develop");

        // "origin/develop" and "develop" name the same branch.
        create_session_branch_from(&clone, "sessionid92", "origin/develop", Some("origin"))
            .unwrap();

        assert_eq!(current_branch(&clone).as_deref(), Some("session-sessioni"));
    }

    #[test]
    fn session_branch_from_base_falls_back_to_a_local_branch() {
        // No remote at all, so a local branch is the only possible base.
        let (_dir, path) = make_canonical("hello");
        let mut co = git_cmd(Some(&path));
        co.arg("checkout").arg("-b").arg("local-base");
        run_git(co, "checkout -b (test)").unwrap();
        let base_tip = commit_file(&path, "on-local-base");
        let mut back = git_cmd(Some(&path));
        back.arg("checkout").arg("-");
        run_git(back, "checkout - (test)").unwrap();

        create_session_branch_from(&path, "sessionid93", "local-base", Some("origin")).unwrap();

        assert_eq!(current_branch(&path).as_deref(), Some("session-sessioni"));
        assert_eq!(head_commit(&path), base_tip);
    }

    #[test]
    fn session_branch_from_unknown_base_fails_closed() {
        let (_dir, path) = make_canonical("hello");

        let err =
            create_session_branch_from(&path, "sessionid94", "no-such-branch", Some("origin"))
                .expect_err("an unresolvable base must abort session creation");

        // Failing closed is the point: silently starting from HEAD would put
        // the work on a base the user never asked for.
        assert!(
            err.to_string().contains("no-such-branch"),
            "the error should name the branch it could not find: {err}"
        );
    }

    #[test]
    fn session_branch_from_empty_base_roots_at_head() {
        // A project setting left blank must behave exactly as before.
        let (_dir, path) = make_canonical("hello");
        let before = head_commit(&path);

        create_session_branch_from(&path, "sessionid95", "   ", Some("origin")).unwrap();

        assert_eq!(current_branch(&path).as_deref(), Some("session-sessioni"));
        assert_eq!(head_commit(&path), before);
    }

    /// Build an upstream repo plus a clone of it, with `branch` present on both.
    /// Returns (upstream_dir, upstream_path, clone_dir, clone_path).
    fn make_upstream_and_clone(branch: &str) -> (TempDir, PathBuf, TempDir, PathBuf) {
        let (up_dir, up) = make_canonical("v1");
        let mut co = git_cmd(Some(&up));
        co.arg("checkout").arg("-b").arg(branch);
        run_git(co, "checkout -b (fixture)").unwrap();

        let clone_dir = TempDir::new().unwrap();
        let clone_path = clone_dir.path().join("work");
        let mut cmd = git_cmd(None);
        cmd.arg("clone").arg("--quiet").arg(&up).arg(&clone_path);
        run_git(cmd, "clone (fixture)").unwrap();
        (up_dir, up, clone_dir, clone_path)
    }

    /// Commit `content` onto the currently checked-out branch of `repo`.
    fn commit_file(repo: &Path, content: &str) -> String {
        fs::write(repo.join("file.txt"), content).unwrap();
        let mut add = git_cmd(Some(repo));
        add.arg("add").arg("-A");
        run_git(add, "add (fixture)").unwrap();
        let mut commit = git_cmd(Some(repo));
        commit.arg("commit").arg("-m").arg(content);
        run_git(commit, "commit (fixture)").unwrap();
        head_commit(repo).trim().to_string()
    }

    /// Every `refs/remotes/...` ref in `repo`, for asserting nothing was fetched.
    fn remote_refs(repo: &Path) -> String {
        let mut cmd = git_cmd(Some(repo));
        cmd.arg("for-each-ref")
            .arg("--format=%(refname) %(objectname)");
        cmd.arg("refs/remotes");
        run_git_stdout(cmd, "for-each-ref (fixture)").unwrap()
    }

    #[test]
    fn no_resolved_remote_fetches_nothing_and_creates_no_remote_refs() {
        // Several remotes and none chosen (DEV-1510): the resolver passes
        // `None`, and the session must not fetch `origin/…` on a guess.
        let (_ud, up, _cd, clone) = make_upstream_and_clone("feat");
        let mut add = git_cmd(Some(&clone));
        add.args(["remote", "add", "upstream"]).arg(&up);
        run_git(add, "remote add (fixture)").unwrap();
        commit_file(&up, "v2-on-remote");
        let before = remote_refs(&clone);

        let res = checkout_or_create_session_branch(&clone, "sid", Some("feat"), None).unwrap();
        assert_eq!(res.outcome, SessionBranchOutcome::CheckedOutLocal);
        create_session_branch_from(&clone, "sid2", "feat", None).unwrap();

        assert_eq!(remote_refs(&clone), before, "nothing fetched");
        assert!(!remote_refs(&clone).contains("refs/remotes/upstream/"));
    }

    #[test]
    fn configured_base_without_a_remote_resolves_to_the_local_branch() {
        let (_dir, path) = make_canonical("hello");
        make_branch(&path, "develop");
        assert_eq!(
            resolve_base_ref(&path, Some("develop"), None),
            Some(("develop".to_string(), "refs/heads/develop".to_string()))
        );
        assert_eq!(resolve_base_ref(&path, None, None), None, "no guess");
    }

    #[test]
    fn session_branch_resets_stale_local_branch_to_remote_tip() {
        // The core regression: the clone already has the branch (as an APFS
        // copy of canonical would), but at an older commit than the remote.
        // The clone lands on `feat` already (it is upstream's HEAD branch),
        // mirroring an APFS copy that inherited the branch from canonical.
        let (_ud, up, _cd, clone) = make_upstream_and_clone("feat");
        let stale = head_commit(&clone).trim().to_string();
        assert_eq!(current_branch(&clone).as_deref(), Some("feat"));

        let fresh = commit_file(&up, "v2-on-remote");
        assert_ne!(stale, fresh);

        let res =
            checkout_or_create_session_branch(&clone, "sid", Some("feat"), Some("origin")).unwrap();

        assert_eq!(res.outcome, SessionBranchOutcome::ResetToRemote);
        assert_eq!(current_branch(&clone).as_deref(), Some("feat"));
        assert_eq!(
            head_commit(&clone).trim(),
            fresh,
            "must sit on the remote tip"
        );
    }

    #[test]
    fn session_branch_resets_after_remote_force_push() {
        // Rebase / force-push rewrites history non-fast-forward. An unforced
        // refspec silently leaves the remote-tracking ref stale, which would
        // reintroduce the exact bug this module exists to prevent.
        let (_ud, up, _cd, clone) = make_upstream_and_clone("feat");
        commit_file(&up, "will-be-rewritten");

        // Rewind and recommit upstream — the new tip is NOT a descendant.
        let mut reset = git_cmd(Some(&up));
        reset.arg("reset").arg("--hard").arg("HEAD~1");
        run_git(reset, "reset (fixture)").unwrap();
        let rewritten = commit_file(&up, "rebased-tip");

        let res =
            checkout_or_create_session_branch(&clone, "sid", Some("feat"), Some("origin")).unwrap();

        assert_eq!(res.outcome, SessionBranchOutcome::ResetToRemote);
        assert_eq!(
            head_commit(&clone).trim(),
            rewritten,
            "force-pushed tip must win over the stale local branch"
        );
    }

    #[test]
    fn session_branch_ignores_remote_prefix_in_typed_name() {
        // `origin/feat` and `feat` must resolve identically.
        let (_ud, up, _cd, clone) = make_upstream_and_clone("feat");
        let fresh = commit_file(&up, "v2");

        let res =
            checkout_or_create_session_branch(&clone, "sid", Some("origin/feat"), Some("origin"))
                .unwrap();

        assert_eq!(res.outcome, SessionBranchOutcome::ResetToRemote);
        assert_eq!(current_branch(&clone).as_deref(), Some("feat"));
        assert_eq!(head_commit(&clone).trim(), fresh);
    }

    #[test]
    fn session_branch_warns_when_local_commits_are_reset_away() {
        let (_ud, up, _cd, clone) = make_upstream_and_clone("feat");
        commit_file(&clone, "my-unpushed-work");
        commit_file(&up, "v2");

        let res =
            checkout_or_create_session_branch(&clone, "sid", Some("feat"), Some("origin")).unwrap();

        assert_eq!(res.outcome, SessionBranchOutcome::ResetToRemote);
        let warning = res
            .warning
            .expect("dropping local commits must be reported");
        assert!(
            warning.contains('1'),
            "should name the commit count: {warning}"
        );
    }

    #[test]
    fn session_branch_falls_back_to_local_when_absent_from_remote() {
        let (_ud, _up, _cd, clone) = make_upstream_and_clone("feat");
        make_branch(&clone, "never-pushed");

        let res =
            checkout_or_create_session_branch(&clone, "sid", Some("never-pushed"), Some("origin"))
                .unwrap();

        assert_eq!(res.outcome, SessionBranchOutcome::CheckedOutLocal);
        assert_eq!(current_branch(&clone).as_deref(), Some("never-pushed"));
        assert!(
            res.warning.is_none(),
            "a never-pushed branch is not an anomaly"
        );
    }

    #[test]
    fn session_branch_creates_fresh_when_on_neither_side() {
        let (_ud, _up, _cd, clone) = make_upstream_and_clone("feat");

        let res =
            checkout_or_create_session_branch(&clone, "sid", Some("brand-new"), Some("origin"))
                .unwrap();

        assert_eq!(res.outcome, SessionBranchOutcome::CreatedNew);
        assert_eq!(current_branch(&clone).as_deref(), Some("brand-new"));
    }

    #[test]
    fn self_contained_git_dir_accepts_ordinary_repo() {
        let (_dir, path) = make_canonical("hello");
        assert!(has_self_contained_git_dir(&path));
    }

    #[test]
    fn self_contained_git_dir_rejects_copied_linked_worktree() {
        // An APFS clone copies `.git` verbatim. For a linked worktree that
        // `.git` is a *file* holding an absolute gitdir pointer, so git
        // commands in the copy mutate the ORIGINAL repo's refs — a reset there
        // would destroy a real user branch.
        let (_dir, main) = make_canonical("hello");
        let wt_parent = TempDir::new().unwrap();
        let linked = wt_parent.path().join("linked");
        let mut cmd = git_cmd(Some(&main));
        cmd.arg("worktree")
            .arg("add")
            .arg(&linked)
            .arg("-b")
            .arg("wt");
        run_git(cmd, "worktree add (fixture)").unwrap();
        assert!(has_self_contained_git_dir(&main));

        // Copy the worktree the way create_session_clone would.
        let copy_parent = TempDir::new().unwrap();
        let copied = copy_parent.path().join("copied");
        let mut cp = Command::new("cp");
        cp.arg("-R").arg(&linked).arg(&copied);
        assert!(cp.status().unwrap().success());

        assert!(
            !has_self_contained_git_dir(&copied),
            "a copied linked worktree must be refused: its refs are the source repo's"
        );
    }

    #[test]
    fn session_branch_refuses_to_reset_a_copied_linked_worktree() {
        let (_dir, main) = make_canonical("hello");
        let wt_parent = TempDir::new().unwrap();
        let linked = wt_parent.path().join("linked");
        let mut cmd = git_cmd(Some(&main));
        cmd.arg("worktree")
            .arg("add")
            .arg(&linked)
            .arg("-b")
            .arg("wt");
        run_git(cmd, "worktree add (fixture)").unwrap();
        let main_head_before = head_commit(&main).trim().to_string();

        let copy_parent = TempDir::new().unwrap();
        let copied = copy_parent.path().join("copied");
        let mut cp = Command::new("cp");
        cp.arg("-R").arg(&linked).arg(&copied);
        assert!(cp.status().unwrap().success());

        let err = checkout_or_create_session_branch(&copied, "sid", Some("wt"), Some("origin"))
            .expect_err("must refuse rather than risk rewriting the original repo");

        let msg = err.to_string();
        assert!(
            msg.contains("standalone clone"),
            "the error must tell the user how to fix it: {msg}"
        );
        assert_eq!(
            head_commit(&main).trim(),
            main_head_before,
            "the source repo must be untouched"
        );
    }

    // Verbatim stderr from git 2.49.0 for the two checkout collision kinds.
    const GIT_MODIFIED_ERR: &str = "error: Your local changes to the following files would be \
         overwritten by checkout:\n\t.gitignore\nPlease commit your changes or stash them before \
         you switch branches.\nAborting";
    const GIT_UNTRACKED_ERR: &str = "error: The following untracked working tree files would be \
         overwritten by checkout:\n\tsecrets.env\nPlease move or remove them before you switch \
         branches.\nAborting";

    #[test]
    fn checkout_failure_prescribes_moving_untracked_files() {
        // The `--no-overwrite-ignore` case: an inherited ignored file such as
        // .env that the target branch tracks. Telling the user to commit or
        // stash here is useless — the file is not tracked.
        let msg = explain_checkout_failure("feature/x", GIT_UNTRACKED_ERR);
        assert!(msg.contains("Move or remove them"), "{msg}");
        assert!(
            !msg.contains("Commit, stash, or discard those changes"),
            "must not prescribe the tracked-file remedy: {msg}"
        );
        assert!(msg.contains("secrets.env"), "must name the file: {msg}");
        assert!(
            msg.contains("source repo"),
            "the fix belongs upstream: {msg}"
        );
    }

    #[test]
    fn checkout_failure_prescribes_committing_modified_files() {
        let msg = explain_checkout_failure("feature/x", GIT_MODIFIED_ERR);
        assert!(msg.contains("Commit, stash, or discard"), "{msg}");
        assert!(
            !msg.contains("Move or remove them"),
            "must not prescribe the untracked-file remedy: {msg}"
        );
        assert!(msg.contains(".gitignore"), "must name the file: {msg}");
    }

    #[test]
    fn checkout_failure_covers_both_collision_kinds_at_once() {
        // Git emits both blocks when both conditions hold.
        let both = format!("{GIT_MODIFIED_ERR}\n{GIT_UNTRACKED_ERR}");
        let msg = explain_checkout_failure("feature/x", &both);
        assert!(msg.contains("modified and others are untracked"), "{msg}");
        assert!(
            msg.contains(".gitignore") && msg.contains("secrets.env"),
            "{msg}"
        );
    }

    #[test]
    fn checkout_failure_strips_internal_command_framing() {
        // The banner is user-facing: `run_git`'s subcommand framing is noise.
        let wrapped =
            format!("git checkout -B (reset to remote branch) failed: {GIT_UNTRACKED_ERR}");
        let msg = explain_checkout_failure("feature/x", &wrapped);
        assert!(
            !msg.contains("checkout -B"),
            "internal framing leaked: {msg}"
        );
        assert!(!msg.contains("failed:"), "internal framing leaked: {msg}");
        // The part that actually helps is still there.
        assert!(msg.contains("secrets.env"), "{msg}");
        assert!(msg.contains("Move or remove them"), "{msg}");
    }

    #[test]
    fn checkout_failure_falls_back_without_asserting_a_cause() {
        // An unrecognised failure must not invent a remedy.
        let msg = explain_checkout_failure("feature/x", "error: something else entirely");
        assert!(
            msg.contains("Resolve this in the project's source repo"),
            "{msg}"
        );
        assert!(!msg.contains("Commit, stash"), "{msg}");
        assert!(!msg.contains("Move or remove"), "{msg}");
    }

    #[test]
    fn session_branch_blocks_when_remote_is_unreachable() {
        // An unreachable remote must never degrade to the local branch: that
        // is how work ends up on a stale base. Fail closed instead.
        let (_dir, path) = make_canonical("hello");
        make_branch(&path, "feat");
        let mut cmd = git_cmd(Some(&path));
        cmd.arg("remote")
            .arg("add")
            .arg("origin")
            .arg("/nonexistent/definitely-not-a-repo.git");
        run_git(cmd, "remote add (fixture)").unwrap();

        let err = checkout_or_create_session_branch(&path, "sid", Some("feat"), Some("origin"))
            .expect_err("an unreachable remote must abort session creation");

        let msg = err.to_string();
        assert!(
            msg.contains("try again"),
            "the error must tell the user how to fix it: {msg}"
        );
    }

    #[test]
    fn fetch_session_branch_round_trip() {
        let (_cdir, canonical) = make_canonical("base");
        let canonical_head = head_commit(&canonical);

        // Second repo seeded via git clone --local to share history.
        let clone_dir = TempDir::new().unwrap();
        let clone_path = clone_dir.path().to_path_buf();
        let mut cmd = git_cmd(None);
        cmd.arg("clone")
            .arg("--local")
            .arg(&canonical)
            .arg(&clone_path);
        run_git(cmd, "git clone --local (test)").unwrap();

        // Create session branch in the clone rooted at HEAD.
        create_session_branch(&clone_path, "roundtrip01").unwrap();

        // Do some "session work" in the clone.
        fs::write(clone_path.join("session-work.txt"), "work").unwrap();
        let mut cmd = git_cmd(Some(&clone_path));
        cmd.arg("add").arg("-A");
        run_git(cmd, "add session work").unwrap();
        let mut cmd = git_cmd(Some(&clone_path));
        cmd.arg("commit")
            .arg("--no-verify")
            .arg("-m")
            .arg("session work");
        run_git(cmd, "commit session work").unwrap();
        let session_head = head_commit(&clone_path);

        // Session branch parent should be canonical's HEAD (no base commit).
        let mut cmd = git_cmd(Some(&clone_path));
        cmd.arg("rev-parse").arg(format!("{session_head}^"));
        let parent = run_git_stdout(cmd, "rev-parse parent (test)").unwrap();
        assert_eq!(parent, canonical_head);

        // Fetch the session branch back into canonical.
        fetch_session_branch(&canonical, &clone_path, "roundtrip01").unwrap();

        let archive_target = resolve_ref(&canonical, &archive_ref_name("roundtrip01"));
        assert_eq!(archive_target.as_deref(), Some(session_head.as_str()));

        // Session work file reachable from canonical's object database.
        let mut cmd = git_cmd(Some(&canonical));
        cmd.arg("cat-file")
            .arg("-e")
            .arg(format!("{session_head}:session-work.txt"));
        run_git(cmd, "cat-file session-work (canonical)").unwrap();
    }

    #[test]
    fn delete_ref_removes_target() {
        let (_dir, path) = make_canonical("hello");
        let head = head_commit(&path);
        // Create a ref to test deletion against
        let mut cmd = git_cmd(Some(&path));
        cmd.arg("update-ref").arg("refs/test/del01").arg(&head);
        run_git(cmd, "update-ref (test)").unwrap();
        assert!(resolve_ref(&path, "refs/test/del01").is_some());

        delete_ref(&path, "refs/test/del01").unwrap();
        assert!(resolve_ref(&path, "refs/test/del01").is_none());
    }

    // --- Phase G: tests for B–F additions --------------------------------

    #[test]
    fn current_branch_returns_branch_name() {
        let (_dir, path) = make_canonical("hello");
        // make_canonical leaves HEAD on the default branch (usually "master")
        let branch = current_branch(&path);
        assert!(branch.is_some(), "expected a branch name");
        assert!(!branch.unwrap().is_empty());
    }

    #[test]
    fn current_branch_returns_none_for_detached_head() {
        let (_dir, path) = make_canonical("hello");
        let head = head_commit(&path);
        // Detach HEAD by checking out the commit directly
        let mut cmd = git_cmd(Some(&path));
        cmd.arg("checkout").arg("--detach").arg(&head);
        run_git(cmd, "detach HEAD (test)").unwrap();
        assert!(current_branch(&path).is_none());
    }

    #[test]
    fn current_branch_returns_none_for_non_git_dir() {
        let dir = TempDir::new().unwrap();
        assert!(current_branch(dir.path()).is_none());
    }

    #[test]
    fn session_id_from_branch_extracts_id() {
        assert_eq!(
            session_id_from_branch("allele/session/abc12345"),
            Some("abc12345")
        );
    }

    #[test]
    fn session_id_from_branch_rejects_other_branches() {
        assert_eq!(session_id_from_branch("main"), None);
        assert_eq!(session_id_from_branch("allele/archive/abc"), None);
        assert_eq!(session_id_from_branch(""), None);
    }

    #[test]
    fn archive_session_creates_archive_ref() {
        let (_cdir, canonical) = make_canonical("base");

        // Clone via git clone --local to share history
        let clone_dir = TempDir::new().unwrap();
        let clone_path = clone_dir.path().to_path_buf();
        let mut cmd = git_cmd(None);
        cmd.arg("clone")
            .arg("--local")
            .arg(&canonical)
            .arg(&clone_path);
        run_git(cmd, "git clone --local (test)").unwrap();

        create_session_branch(&clone_path, "archtest01").unwrap();

        // Do some work in the clone
        fs::write(clone_path.join("work.txt"), "session work").unwrap();
        let mut cmd = git_cmd(Some(&clone_path));
        cmd.arg("add").arg("-A");
        run_git(cmd, "add (test)").unwrap();
        let mut cmd = git_cmd(Some(&clone_path));
        cmd.arg("commit").arg("--no-verify").arg("-m").arg("work");
        run_git(cmd, "commit (test)").unwrap();
        let work_commit = head_commit(&clone_path);

        archive_session(&canonical, &clone_path, "archtest01").unwrap();

        // Archive ref should exist and point at the session work
        let archive_target = resolve_ref(&canonical, &archive_ref_name("archtest01"));
        assert_eq!(archive_target.as_deref(), Some(work_commit.as_str()));
    }

    #[test]
    fn full_round_trip_init_branch_archive() {
        // End-to-end: init → branch → commit → archive → verify clean
        // history (no synthetic base commit).

        // 1. Canonical with a file
        let (_cdir, canonical) = make_canonical("original content");
        let canonical_head = head_commit(&canonical);

        // 2. Clone (simulates COW clonefile)
        let clone_dir = TempDir::new().unwrap();
        let clone_path = clone_dir.path().to_path_buf();
        let mut cmd = git_cmd(None);
        cmd.arg("clone")
            .arg("--local")
            .arg(&canonical)
            .arg(&clone_path);
        run_git(cmd, "git clone --local (test)").unwrap();

        // 3. Create session branch rooted at HEAD
        create_session_branch(&clone_path, "e2e01").unwrap();

        // 4. Do session work
        fs::write(clone_path.join("session-notes.txt"), "important work").unwrap();
        let mut cmd = git_cmd(Some(&clone_path));
        cmd.arg("add").arg("-A");
        run_git(cmd, "add session work (test)").unwrap();
        let mut cmd = git_cmd(Some(&clone_path));
        cmd.arg("commit")
            .arg("--no-verify")
            .arg("-m")
            .arg("session work");
        run_git(cmd, "commit session work (test)").unwrap();
        let session_head = head_commit(&clone_path);

        // 5. Archive — fetch session branch into canonical
        archive_session(&canonical, &clone_path, "e2e01").unwrap();

        // 6. Verify: archive ref exists
        let archive = resolve_ref(&canonical, &archive_ref_name("e2e01"));
        assert_eq!(archive.as_deref(), Some(session_head.as_str()));

        // 7. Verify: the session work commit's parent is the original
        // canonical HEAD — no synthetic base commit in between.
        let mut cmd = git_cmd(Some(&canonical));
        cmd.arg("rev-parse").arg(format!("{session_head}^"));
        let parent = run_git_stdout(cmd, "rev-parse parent (test)").unwrap();
        assert_eq!(parent, canonical_head);

        // 8. Verify: current_branch shows the new session-<shortid> format
        let branch = current_branch(&clone_path).unwrap();
        assert_eq!(branch, "session-e2e01");
    }

    // --- Auto-naming tests -------------------------------------------------

    #[test]
    fn session_id_from_branch_with_slug() {
        // Legacy format with slug
        assert_eq!(
            session_id_from_branch("allele/session/855fa03e/fix-login-bug"),
            Some("855fa03e")
        );
    }

    #[test]
    fn session_id_from_branch_uuid_only() {
        // Legacy format without slug
        assert_eq!(
            session_id_from_branch("allele/session/855fa03e"),
            Some("855fa03e")
        );
    }

    #[test]
    fn session_id_from_branch_full_uuid_with_slug() {
        // Legacy format with full UUID
        assert_eq!(
            session_id_from_branch(
                "allele/session/855fa03e-5cc7-477a-b1e6-4e9d127923b6/refactor-auth"
            ),
            Some("855fa03e-5cc7-477a-b1e6-4e9d127923b6")
        );
    }

    #[test]
    fn session_id_from_branch_new_format() {
        // New format: session-<8hex>
        assert_eq!(session_id_from_branch("session-5dc47535"), Some("5dc47535"));
    }

    #[test]
    fn session_id_from_branch_new_format_rejects_non_hex() {
        // session- prefix but not hex digits
        assert_eq!(session_id_from_branch("session-notahexv"), None);
    }

    #[test]
    fn session_id_from_branch_rejects_named_branch() {
        // Final named branch (slug-8hex) — not identified via this function
        // (use short_id_from_branch instead)
        assert_eq!(session_id_from_branch("fix-auth-5dc47535"), None);
    }

    #[test]
    fn slugify_basic() {
        assert_eq!(slugify("Fix the login bug", 50), "fix-the-login-bug");
    }

    #[test]
    fn slugify_special_chars() {
        assert_eq!(slugify("Can you help me?!", 50), "can-you-help-me");
    }

    #[test]
    fn slugify_truncates() {
        assert_eq!(
            slugify("this is a very long prompt that should be truncated", 20),
            "this-is-a-very-long"
        );
    }

    #[test]
    fn slugify_no_trailing_hyphens() {
        assert_eq!(slugify("hello world ---", 50), "hello-world");
    }

    #[test]
    fn slugify_collapses_multiple_hyphens() {
        assert_eq!(slugify("fix   the   bug", 50), "fix-the-bug");
    }

    #[test]
    fn rename_session_branch_works() {
        let (_dir, path) = make_canonical("hello");
        create_session_branch(&path, "rename01").unwrap();

        // New behaviour: renames to the exact branch name passed
        rename_session_branch(&path, "rename01", "fix-login-bug-rename01").unwrap();

        let branch = current_branch(&path).unwrap();
        assert_eq!(branch, "fix-login-bug-rename01");
    }

    #[test]
    fn rename_session_branch_is_idempotent() {
        let (_dir, path) = make_canonical("hello");
        create_session_branch(&path, "rename02").unwrap();

        rename_session_branch(&path, "rename02", "fix-bug-rename02").unwrap();
        // Second rename should be a no-op
        rename_session_branch(&path, "rename02", "fix-bug-rename02").unwrap();

        let branch = current_branch(&path).unwrap();
        assert_eq!(branch, "fix-bug-rename02");
    }

    #[test]
    fn archive_after_rename_works() {
        let (_cdir, canonical) = make_canonical("base");

        let clone_dir = TempDir::new().unwrap();
        let clone_path = clone_dir.path().to_path_buf();
        let mut cmd = git_cmd(None);
        cmd.arg("clone")
            .arg("--local")
            .arg(&canonical)
            .arg(&clone_path);
        run_git(cmd, "git clone --local (test)").unwrap();

        create_session_branch(&clone_path, "archrename01").unwrap();

        // Do work
        fs::write(clone_path.join("work.txt"), "session work").unwrap();
        let mut cmd = git_cmd(Some(&clone_path));
        cmd.arg("add").arg("-A");
        run_git(cmd, "add (test)").unwrap();
        let mut cmd = git_cmd(Some(&clone_path));
        cmd.arg("commit").arg("--no-verify").arg("-m").arg("work");
        run_git(cmd, "commit (test)").unwrap();
        let work_commit = head_commit(&clone_path);

        // Rename the branch (simulating new auto-naming format)
        rename_session_branch(&clone_path, "archrename01", "fix-auth-archrena").unwrap();

        // Archive should still work — uses current_branch to find the ref
        archive_session(&canonical, &clone_path, "archrename01").unwrap();

        // Archive ref should exist and point at the session work
        let archive_target = resolve_ref(&canonical, &archive_ref_name("archrename01"));
        assert_eq!(archive_target.as_deref(), Some(work_commit.as_str()));
    }

    #[test]
    fn auto_commit_if_dirty_captures_uncommitted_work() {
        let (_cdir, canonical) = make_canonical("base");
        let clone_dir = TempDir::new().unwrap();
        let clone_path = clone_dir.path().to_path_buf();
        let mut cmd = git_cmd(None);
        cmd.arg("clone")
            .arg("--local")
            .arg(&canonical)
            .arg(&clone_path);
        run_git(cmd, "git clone --local (test)").unwrap();

        create_session_branch(&clone_path, "dirty01").unwrap();
        let head_before = head_commit(&clone_path);

        // Simulate uncommitted work
        fs::write(clone_path.join("unsaved.txt"), "important work").unwrap();
        assert!(is_working_tree_dirty(&clone_path));

        let committed = auto_commit_if_dirty(&clone_path).unwrap();
        assert!(committed);
        assert!(!is_working_tree_dirty(&clone_path));

        let head_after = head_commit(&clone_path);
        assert_ne!(head_before, head_after);

        // Archiving should now capture actual work: the archive ref points
        // at the auto-commit, and that commit's tree carries the file.
        archive_session(&canonical, &clone_path, "dirty01").unwrap();
        let archived = resolve_ref(&canonical, &archive_ref_name("dirty01"));
        assert_eq!(archived.as_deref(), Some(head_after.as_str()));

        let files = ls_tree(&canonical, &head_after);
        assert!(files.contains(&"unsaved.txt".to_string()));
    }

    #[test]
    fn archive_session_auto_commits_dirty_clone() {
        // End-to-end: dirty clone → archive_session auto-commits → the
        // archive ref carries the work
        let (_cdir, canonical) = make_canonical("base");
        let clone_dir = TempDir::new().unwrap();
        let clone_path = clone_dir.path().to_path_buf();
        let mut cmd = git_cmd(None);
        cmd.arg("clone")
            .arg("--local")
            .arg(&canonical)
            .arg(&clone_path);
        run_git(cmd, "git clone --local (test)").unwrap();

        create_session_branch(&clone_path, "autocommit01").unwrap();

        // Only uncommitted changes — no manual commit
        fs::write(clone_path.join("work.txt"), "session edits").unwrap();

        // archive_session should auto-commit before fetching
        archive_session(&canonical, &clone_path, "autocommit01").unwrap();

        let archived = resolve_ref(&canonical, &archive_ref_name("autocommit01"))
            .expect("archive ref should exist");

        let files = ls_tree(&canonical, &archived);
        assert!(files.contains(&"work.txt".to_string()));
    }

    #[test]
    fn porcelain_parse_modified_both_sides() {
        // `MM` = staged modification + further unstaged modification
        let entries = parse_porcelain_z("MM src/main.rs\0");
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0],
            ChangedFile {
                path: "src/main.rs".into(),
                kind: ChangeKind::Modified,
                staged: true,
            }
        );
        assert_eq!(
            entries[1],
            ChangedFile {
                path: "src/main.rs".into(),
                kind: ChangeKind::Modified,
                staged: false,
            }
        );
    }

    #[test]
    fn porcelain_parse_untracked() {
        let entries = parse_porcelain_z("?? notes.md\0");
        assert_eq!(
            entries,
            vec![ChangedFile {
                path: "notes.md".into(),
                kind: ChangeKind::Untracked,
                staged: false,
            }]
        );
    }

    #[test]
    fn porcelain_parse_rename_skips_orig_path() {
        // Rename: new path in entry, original path as the following field.
        let entries = parse_porcelain_z("R  new_name.rs\0old_name.rs\0?? other.txt\0");
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0],
            ChangedFile {
                path: "new_name.rs".into(),
                kind: ChangeKind::Renamed,
                staged: true,
            }
        );
        assert_eq!(
            entries[1],
            ChangedFile {
                path: "other.txt".into(),
                kind: ChangeKind::Untracked,
                staged: false,
            }
        );
    }

    #[test]
    fn porcelain_parse_path_with_spaces() {
        let entries = parse_porcelain_z(" M dir name/file with spaces.txt\0");
        assert_eq!(
            entries,
            vec![ChangedFile {
                path: "dir name/file with spaces.txt".into(),
                kind: ChangeKind::Modified,
                staged: false,
            }]
        );
    }

    #[test]
    fn porcelain_parse_conflicts_as_unmerged() {
        for raw in [
            "UU both.rs\0",
            "AA both.rs\0",
            "DD both.rs\0",
            "AU both.rs\0",
            "UD both.rs\0",
        ] {
            let entries = parse_porcelain_z(raw);
            assert_eq!(
                entries,
                vec![ChangedFile {
                    path: "both.rs".into(),
                    kind: ChangeKind::Unmerged,
                    staged: false,
                }],
                "raw was {raw:?}"
            );
        }
    }

    #[test]
    fn numstat_parse_plain_rename_and_binary() {
        let mut out = LineStats::new();
        parse_numstat_z(
            "12\t3\tsrc/a.rs\0-\t-\timg.png\0\
             4\t1\t\0old/name.rs\0new/name.rs\0",
            true,
            &mut out,
        );
        assert_eq!(
            out.get(&("src/a.rs".into(), true)),
            Some(&LineStat {
                added: 12,
                removed: 3,
                binary: false
            })
        );
        assert!(out[&("img.png".to_string(), true)].binary);
        assert_eq!(out[&("new/name.rs".to_string(), true)].added, 4);
        assert!(!out.contains_key(&("old/name.rs".to_string(), true)));
        assert!(!out.contains_key(&("src/a.rs".to_string(), false)));
    }

    #[test]
    fn line_stats_match_every_status_row() {
        let (_dir, repo) = make_canonical("one\ntwo\nthree\n");
        // Unstaged: one line changed, one added.
        fs::write(repo.join("file.txt"), "one\nTWO\nthree\nfour\n").unwrap();
        // Untracked: two lines, the last with no trailing newline.
        fs::write(repo.join("new.txt"), "a\nb").unwrap();
        // Staged: a new file of three lines.
        fs::write(repo.join("staged.txt"), "x\ny\nz\n").unwrap();
        let mut add = git_cmd(Some(&repo));
        add.arg("add").arg("staged.txt");
        run_git(add, "add (test)").unwrap();

        let files = status_changes(&repo).unwrap();
        let stats = line_stats(&repo, &files);
        for file in &files {
            assert!(
                stats.contains_key(&(file.path.clone(), file.staged)),
                "no stat for panel row {file:?}"
            );
        }
        let get = |p: &str, s: bool| stats[&(p.to_string(), s)];
        assert_eq!(
            (get("file.txt", false).added, get("file.txt", false).removed),
            (2, 1)
        );
        assert_eq!(
            (get("new.txt", false).added, get("new.txt", false).removed),
            (2, 0)
        );
        assert_eq!(
            (
                get("staged.txt", true).added,
                get("staged.txt", true).removed
            ),
            (3, 0)
        );
    }

    #[test]
    fn porcelain_parse_empty_and_ignored() {
        assert!(parse_porcelain_z("").is_empty());
        // `!!` (ignored) entries map to no change kind on either side.
        assert!(parse_porcelain_z("!! target/\0").is_empty());
    }

    /// DEV-2199. Without an upstream, as a session's branch is.
    #[test]
    fn not_pushed_counts_commits_no_remote_has_and_each_file_once() {
        let (_dir, repo) = make_canonical("original\n");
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

    #[test]
    fn status_changes_real_repo() {
        let (_dir, canonical) = make_canonical("original\n");
        fs::write(canonical.join("file.txt"), "modified\n").unwrap();
        fs::write(canonical.join("new.txt"), "untracked\n").unwrap();
        let changes = status_changes(&canonical).unwrap();
        assert!(changes.contains(&ChangedFile {
            path: "file.txt".into(),
            kind: ChangeKind::Modified,
            staged: false,
        }));
        assert!(changes.contains(&ChangedFile {
            path: "new.txt".into(),
            kind: ChangeKind::Untracked,
            staged: false,
        }));
    }

    #[test]
    fn diff_file_untracked_renders_as_added() {
        let (_dir, canonical) = make_canonical("x\n");
        fs::write(canonical.join("brand_new.txt"), "hello\nworld\n").unwrap();
        let diff = diff_file(&canonical, "brand_new.txt", ChangeKind::Untracked, false).unwrap();
        assert!(!diff.binary);
        assert!(diff.text.contains("+hello"));
        assert!(diff.text.contains("+world"));
    }
}
