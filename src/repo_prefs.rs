//! Which remote and base branch a project uses (DEV-1510).
//!
//! Both are real settings at three scopes, resolved most specific first:
//! **project → workspace → Allele**. When no scope sets one, it is *detected*
//! from the repo, and when detection cannot answer, it is **unset** and shown
//! as such. Nothing here falls back to a hard-coded `origin`, `main` or
//! `master`: a guess that happens to be right most of the time is exactly the
//! misreading one session made (637 commits "not on `origin/main`" in a repo that
//! integrates on another branch).
//!
//! | Setting     | Detected as                                   | Otherwise             |
//! |-------------|-----------------------------------------------|-----------------------|
//! | Remote      | the repo's only remote                        | "Choose a remote"     |
//! | Base branch | the branch `refs/remotes/<remote>/HEAD` names | unset                 |
//!
//! The split is deliberate. [`RepoPrefs`] is the *configured* layer: pure,
//! cheap, built on the foreground from settings with no disk access.
//! [`RepoPrefs::resolve`] adds detection, which runs git, so call it from a
//! background task, never from render.
//!
//! The workspace scope is a workspace's `[settings]` `git_remote` and
//! `git_base_branch` in its `workspace.toml` (DEV-1505), read by
//! [`workspace_layer`]. Until a window opens a workspace (DEV-1506), callers
//! have none to pass, so [`RepoPrefs::for_project`] layers Allele and the
//! project only; [`RepoPrefs::in_workspace`] is the full three-scope form.

use std::fmt;
use std::path::Path;

use crate::settings::{ProjectSettings, Settings};
use crate::workspace::Workspace;

/// Where a configured value was set: the one scope type settings resolution
/// uses (`crate::workspace::resolve`). A remote or base branch is never set
/// by `allele.json`, so [`Scope::Repo`] does not occur here.
pub use crate::workspace::resolve::Scope;

/// One scope's own remote and base-branch choices. `None` means the scope
/// sets nothing and the next scope out (or detection) decides.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopePrefs {
    pub remote: Option<String>,
    pub base_branch: Option<String>,
}

impl ScopePrefs {
    /// The Allele-wide choices (`settings.json` top level).
    pub fn allele(settings: &Settings) -> Self {
        Self {
            remote: settings.git_remote.clone(),
            base_branch: settings.git_base_branch.clone(),
        }
    }

    /// A project entry's own choices.
    pub fn project(settings: &ProjectSettings) -> Self {
        Self {
            remote: settings.remote.clone(),
            base_branch: settings.default_branch.clone(),
        }
    }
}

/// A workspace's own choices: `git_remote` and `git_base_branch` in its
/// `[settings]`. `None` when there is no workspace, or it sets neither.
/// A value of the wrong type is ignored here as it is everywhere else
/// (`crate::workspace::resolve`), and reported when the workspace loads.
pub fn workspace_layer(workspace: Option<&Workspace>) -> Option<ScopePrefs> {
    let settings = &workspace?.settings;
    let text = |key: &str| settings.get(key)?.as_str().map(str::to_string);
    let prefs = ScopePrefs {
        remote: text("git_remote"),
        base_branch: text("git_base_branch"),
    };
    (prefs != ScopePrefs::default()).then_some(prefs)
}

/// A configured value and the scope that set it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sourced {
    pub value: String,
    pub scope: Scope,
}

/// The configured remote and base branch after layering. No detection, no
/// I/O: safe to build on the foreground and to send to a background task.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoPrefs {
    pub remote: Option<Sourced>,
    pub base_branch: Option<Sourced>,
}

/// First non-blank value, most specific scope first.
fn first_set(layers: &[(Scope, Option<&String>)]) -> Option<Sourced> {
    layers.iter().find_map(|(scope, value)| {
        let value = (*value)?.trim();
        (!value.is_empty()).then(|| Sourced {
            value: value.to_string(),
            scope: *scope,
        })
    })
}

impl RepoPrefs {
    /// Layer the three scopes: project, then workspace, then Allele. A blank
    /// value at any scope counts as unset, so clearing a field inherits.
    pub fn layered(
        allele: &ScopePrefs,
        workspace: Option<&ScopePrefs>,
        project: &ScopePrefs,
    ) -> Self {
        let ws = workspace.cloned().unwrap_or_default();
        Self {
            remote: first_set(&[
                (Scope::Project, project.remote.as_ref()),
                (Scope::Workspace, ws.remote.as_ref()),
                (Scope::Allele, allele.remote.as_ref()),
            ]),
            base_branch: first_set(&[
                (Scope::Project, project.base_branch.as_ref()),
                (Scope::Workspace, ws.base_branch.as_ref()),
                (Scope::Allele, allele.base_branch.as_ref()),
            ]),
        }
    }

    /// The layered choices for one project under these Allele settings, with
    /// no workspace: what every caller has until windows open a workspace
    /// (DEV-1506).
    pub fn for_project(settings: &Settings, project: &ProjectSettings) -> Self {
        Self::in_workspace(settings, None, project)
    }

    /// [`Self::for_project`] when the caller holds only the Allele layer.
    pub fn under(allele: &ScopePrefs, project: &ProjectSettings) -> Self {
        Self::layered(allele, None, &ScopePrefs::project(project))
    }

    /// All three scopes: Allele, the project's `workspace`, and the project's
    /// own settings (for a workspace entry, its
    /// [`crate::workspace::ProjectEntry::project_settings`]).
    pub fn in_workspace(
        settings: &Settings,
        workspace: Option<&Workspace>,
        project: &ProjectSettings,
    ) -> Self {
        Self::layered(
            &ScopePrefs::allele(settings),
            workspace_layer(workspace).as_ref(),
            &ScopePrefs::project(project),
        )
    }

    /// The configured base branch, if any scope sets one. This, not a
    /// detected branch, is what a new session starts from (DEV-691): with
    /// nothing configured a session starts wherever the project is.
    pub fn configured_base(&self) -> Option<&str> {
        self.base_branch.as_ref().map(|s| s.value.as_str())
    }

    /// Which remote `repo` uses. Runs `git remote` when nothing is configured.
    pub fn resolve_remote(&self, repo: &Path) -> RemoteChoice {
        if let Some(sourced) = &self.remote {
            // Configured wins even when the repo lacks it: callers check
            // `has_remote` before fetching, and a typo should surface as
            // "nothing on that remote", not be quietly swapped for another.
            return RemoteChoice::Configured(sourced.clone());
        }
        detect_remote(crate::git::list_remotes(repo))
    }

    /// Which base branch `repo` is judged against, given its resolved
    /// `remote`. Runs `git symbolic-ref` when nothing is configured.
    pub fn resolve_base(&self, repo: &Path, remote: Option<&str>) -> BaseChoice {
        if let Some(sourced) = &self.base_branch {
            return BaseChoice::Configured(sourced.clone());
        }
        let Some(remote) = remote else {
            return BaseChoice::Unset;
        };
        match crate::git::remote_head_branch(repo, remote) {
            Some(branch) => BaseChoice::Detected {
                remote: remote.to_string(),
                branch,
            },
            None => BaseChoice::Unset,
        }
    }

    /// Both, remote first (the base depends on it). Blocking: runs git.
    pub fn resolve(&self, repo: &Path) -> Resolved {
        let remote = self.resolve_remote(repo);
        let base = self.resolve_base(repo, remote.name());
        Resolved { remote, base }
    }
}

/// Detection with nothing configured: a lone remote is unambiguous; several
/// are a choice only the user can make; none means a local-only repo.
fn detect_remote(remotes: Vec<String>) -> RemoteChoice {
    match <[String; 1]>::try_from(remotes) {
        Ok([only]) => RemoteChoice::Detected(only),
        Err(remotes) if remotes.is_empty() => RemoteChoice::NoRemote,
        Err(remotes) => RemoteChoice::Choose(remotes),
    }
}

/// How a project's remote was settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteChoice {
    /// Set at some scope.
    Configured(Sourced),
    /// Nothing set; the repo has exactly this one remote.
    Detected(String),
    /// Nothing set and the repo has several remotes. Nothing is fetched and
    /// no `<remote>/…` ref is created until the user picks one.
    Choose(Vec<String>),
    /// Nothing set and the repo has no remote (or is not a repo).
    NoRemote,
}

impl RemoteChoice {
    /// The remote to use, or `None` when there is none to use.
    pub fn name(&self) -> Option<&str> {
        match self {
            RemoteChoice::Configured(s) => Some(&s.value),
            RemoteChoice::Detected(name) => Some(name),
            RemoteChoice::Choose(_) | RemoteChoice::NoRemote => None,
        }
    }
}

impl fmt::Display for RemoteChoice {
    /// The Settings wording, so a choice reads differently from a guess.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteChoice::Configured(s) => write!(f, "{} (set for {})", s.value, s.scope.label()),
            RemoteChoice::Detected(name) => write!(f, "Detected: {name}"),
            RemoteChoice::Choose(remotes) => {
                write!(f, "Choose a remote ({})", remotes.join(", "))
            }
            RemoteChoice::NoRemote => f.write_str("No remote"),
        }
    }
}

/// How a project's base branch was settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseChoice {
    /// Set at some scope. Never second-guessed (DEV-1260).
    Configured(Sourced),
    /// Nothing set; `refs/remotes/<remote>/HEAD` names this branch.
    Detected { remote: String, branch: String },
    /// Nothing set and nothing to detect from.
    Unset,
}

impl fmt::Display for BaseChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BaseChoice::Configured(s) => write!(f, "{} (set for {})", s.value, s.scope.label()),
            BaseChoice::Detected { remote, branch } => write!(f, "Detected: {remote}/{branch}"),
            BaseChoice::Unset => f.write_str("Not set"),
        }
    }
}

/// A project's remote and base branch, fully resolved against its repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub remote: RemoteChoice,
    pub base: BaseChoice,
}

impl fmt::Display for Resolved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Remote: {} · Base branch: {}", self.remote, self.base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    fn repo_with_remotes(remotes: &[&str]) -> TempDir {
        let dir = TempDir::new().unwrap();
        git(dir.path(), &["init", "-q", "-b", "trunk"]);
        for r in remotes {
            git(
                dir.path(),
                &["remote", "add", r, &format!("git@example.com:x/{r}.git")],
            );
        }
        dir
    }

    fn prefs(remote: Option<&str>, base: Option<&str>) -> ScopePrefs {
        ScopePrefs {
            remote: remote.map(str::to_string),
            base_branch: base.map(str::to_string),
        }
    }

    #[test]
    fn project_beats_workspace_beats_allele() {
        let allele = prefs(Some("a"), Some("a-base"));
        let ws = prefs(Some("w"), Some("w-base"));
        let proj = prefs(Some("p"), None);
        let r = RepoPrefs::layered(&allele, Some(&ws), &proj);
        assert_eq!(
            r.remote,
            Some(Sourced {
                value: "p".into(),
                scope: Scope::Project
            })
        );
        // The project sets no base, so the workspace's applies.
        assert_eq!(
            r.base_branch,
            Some(Sourced {
                value: "w-base".into(),
                scope: Scope::Workspace
            })
        );
    }

    #[test]
    fn workspace_sets_values_for_projects_that_set_none() {
        let r = RepoPrefs::layered(
            &ScopePrefs::default(),
            Some(&prefs(Some("upstream"), Some("develop"))),
            &ScopePrefs::default(),
        );
        assert_eq!(r.remote.unwrap().scope, Scope::Workspace);
        assert_eq!(r.base_branch.unwrap().value, "develop");
    }

    #[test]
    fn allele_applies_when_nothing_closer_sets_it() {
        let r = RepoPrefs::layered(&prefs(Some("upstream"), None), None, &ScopePrefs::default());
        assert_eq!(r.remote.unwrap().scope, Scope::Allele);
        assert_eq!(r.base_branch, None);
    }

    #[test]
    fn blank_values_inherit_instead_of_overriding() {
        let r = RepoPrefs::layered(
            &prefs(Some("upstream"), Some("develop")),
            None,
            &prefs(Some("   "), Some("")),
        );
        assert_eq!(r.remote.unwrap().value, "upstream");
        assert_eq!(r.base_branch.unwrap().value, "develop");
    }

    #[test]
    fn a_workspace_file_supplies_the_workspace_layer() {
        let ws = Workspace::from_toml(
            Path::new("w.toml"),
            "name = \"LH\"\n[settings]\ngit_remote = \"upstream\"\ngit_base_branch = \"develop\"\n",
        )
        .unwrap();
        let s = Settings {
            git_remote: Some("origin".into()),
            ..Default::default()
        };
        let project = ProjectSettings {
            default_branch: Some("release".into()),
            ..Default::default()
        };
        let r = RepoPrefs::in_workspace(&s, Some(&ws), &project);
        let remote = r.remote.unwrap();
        assert_eq!(
            (remote.value.as_str(), remote.scope),
            ("upstream", Scope::Workspace)
        );
        let base = r.base_branch.unwrap();
        assert_eq!(
            (base.value.as_str(), base.scope),
            ("release", Scope::Project)
        );
        // No workspace, or one that sets neither, adds no layer.
        assert_eq!(workspace_layer(None), None);
        assert_eq!(workspace_layer(Some(&Workspace::new("Empty"))), None);
        assert_eq!(
            RepoPrefs::in_workspace(&s, None, &project),
            RepoPrefs::for_project(&s, &project)
        );
    }

    #[test]
    fn a_wrong_typed_workspace_value_is_ignored() {
        let ws = Workspace::from_toml(
            Path::new("w.toml"),
            "name = \"LH\"\n[settings]\ngit_remote = 3\n",
        )
        .unwrap();
        assert_eq!(workspace_layer(Some(&ws)), None);
    }

    #[test]
    fn nothing_set_anywhere_is_none_not_origin() {
        let s = Settings::default();
        let r = RepoPrefs::for_project(&s, &ProjectSettings::default());
        assert_eq!(r, RepoPrefs::default());
    }

    #[test]
    fn for_project_reads_both_real_settings_scopes() {
        let s = Settings {
            git_remote: Some("upstream".into()),
            git_base_branch: Some("develop".into()),
            ..Default::default()
        };
        let project = ProjectSettings {
            default_branch: Some("release".into()),
            ..Default::default()
        };
        let r = RepoPrefs::for_project(&s, &project);
        assert_eq!(r.remote.unwrap().scope, Scope::Allele);
        let base = r.base_branch.unwrap();
        assert_eq!(
            (base.value.as_str(), base.scope),
            ("release", Scope::Project)
        );
    }

    #[test]
    fn a_lone_remote_is_detected_whatever_its_name() {
        let dir = repo_with_remotes(&["upstream"]);
        let choice = RepoPrefs::default().resolve_remote(dir.path());
        assert_eq!(choice, RemoteChoice::Detected("upstream".into()));
        assert_eq!(choice.name(), Some("upstream"));
        assert_eq!(choice.to_string(), "Detected: upstream");
    }

    #[test]
    fn several_remotes_and_nothing_set_asks_for_a_choice() {
        let dir = repo_with_remotes(&["origin", "upstream"]);
        let choice = RepoPrefs::default().resolve_remote(dir.path());
        assert_eq!(choice.name(), None, "never assumes origin");
        assert!(matches!(choice, RemoteChoice::Choose(ref r) if r.len() == 2));
        assert!(choice.to_string().starts_with("Choose a remote"));
    }

    #[test]
    fn no_remote_resolves_to_none() {
        let dir = repo_with_remotes(&[]);
        assert_eq!(
            RepoPrefs::default().resolve_remote(dir.path()),
            RemoteChoice::NoRemote
        );
        let not_a_repo = TempDir::new().unwrap();
        assert_eq!(
            RepoPrefs::default().resolve_remote(not_a_repo.path()),
            RemoteChoice::NoRemote
        );
    }

    #[test]
    fn configured_remote_wins_over_detection() {
        let dir = repo_with_remotes(&["origin", "upstream"]);
        let r = RepoPrefs::layered(&ScopePrefs::default(), None, &prefs(Some("upstream"), None));
        assert_eq!(r.resolve_remote(dir.path()).name(), Some("upstream"));
    }

    #[test]
    fn base_is_detected_from_remote_head() {
        let dir = repo_with_remotes(&["upstream"]);
        git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "c"]);
        git(
            dir.path(),
            &["update-ref", "refs/remotes/upstream/develop", "HEAD"],
        );
        git(
            dir.path(),
            &[
                "symbolic-ref",
                "refs/remotes/upstream/HEAD",
                "refs/remotes/upstream/develop",
            ],
        );
        let resolved = RepoPrefs::default().resolve(dir.path());
        assert_eq!(
            resolved.base,
            BaseChoice::Detected {
                remote: "upstream".into(),
                branch: "develop".into()
            }
        );
        assert_eq!(resolved.base.to_string(), "Detected: upstream/develop");
    }

    #[test]
    fn missing_remote_head_leaves_the_base_unset_not_main_or_master() {
        let dir = repo_with_remotes(&["origin"]);
        git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "c"]);
        // Branches named main and master exist, locally and on the remote,
        // but nothing says either is the base: no guess is made.
        for b in ["main", "master"] {
            git(dir.path(), &["branch", b]);
            git(
                dir.path(),
                &["update-ref", &format!("refs/remotes/origin/{b}"), "HEAD"],
            );
        }
        let resolved = RepoPrefs::default().resolve(dir.path());
        assert_eq!(resolved.base, BaseChoice::Unset);
        assert_eq!(resolved.base.to_string(), "Not set");
        assert_eq!(
            crate::git::resolve_base_ref(dir.path(), None, Some("origin")),
            None
        );
    }

    #[test]
    fn no_resolved_remote_leaves_the_base_unset() {
        let dir = repo_with_remotes(&["origin", "upstream"]);
        assert_eq!(
            RepoPrefs::default().resolve(dir.path()).base,
            BaseChoice::Unset
        );
    }

    #[test]
    fn configured_base_is_reported_with_its_scope() {
        let r = RepoPrefs::layered(&prefs(None, Some("develop")), None, &ScopePrefs::default());
        assert_eq!(r.configured_base(), Some("develop"));
        let dir = repo_with_remotes(&[]);
        assert_eq!(
            r.resolve_base(dir.path(), None).to_string(),
            "develop (set for all projects)"
        );
    }
}
