//! Project identity for the sync gate (DEV-191).
//!
//! A session only pulls onto a machine whose Allele already knows the session's
//! project. Identity is the opened-folder name plus — the sturdier key — the
//! canonical git remote URL. The resolver matches an incoming bundle's
//! [`ProjectIdentity`] to a *local* `Project.id`, preferring the remote URL so
//! two different repos that happen to share a folder name are not confused.

use std::path::Path;

use crate::repo_prefs::RepoPrefs;
use crate::sync::meta::ProjectIdentity;

/// Build a portable identity for a local project: its folder name plus the
/// URL of the project's own remote (DEV-1510) — the one its settings choose,
/// or the repo's only remote. With several remotes and none chosen there is
/// no URL, and identity falls back to the name rather than assuming `origin`.
///
/// Blocking: runs git. Call from a background task.
pub fn project_identity(name: &str, source_path: &Path, prefs: &RepoPrefs) -> ProjectIdentity {
    let git_remote = prefs
        .resolve_remote(source_path)
        .name()
        .and_then(|remote| crate::git::remote_url(source_path, remote));
    ProjectIdentity {
        name: name.to_string(),
        git_remote,
    }
}

/// Reduce a git remote URL to a scheme/user-agnostic `host/path` form so an SSH
/// remote and its HTTPS twin compare equal. For example
/// `git@github.com:devergehq/allele.git` and
/// `https://github.com/devergehq/allele` both canonicalize to
/// `github.com/devergehq/allele`.
///
/// Reducing the result again changes nothing, so a form that another Mac sent
/// compares equal to the URL it came from.
pub fn canonical_remote(url: &str) -> String {
    network_form(url).unwrap_or_else(|| trim_repo_path(url.trim()).to_ascii_lowercase())
}

/// The form of a remote that may be sent to another Mac: [`canonical_remote`],
/// which holds no user name, password or token (DEV-2028).
///
/// `None` for a remote that means nothing elsewhere, such as a folder on this
/// Mac, whose path would also name the user. Also `None` when a stray `@` makes
/// it unclear where the credentials end: matching by name is better than
/// sending part of a password.
pub fn shareable_remote(url: &str) -> Option<String> {
    network_form(url).filter(|form| !form.contains('@'))
}

/// `host/path` for a URL that names a host, `None` for anything else.
///
/// The port is dropped: a server's SSH and HTTPS ports differ, and the two URLs
/// are still one repository.
fn network_form(url: &str) -> Option<String> {
    let url = url.trim();
    let (authority, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let known = ["https", "http", "ssh", "git"];
            if !known.iter().any(|k| scheme.eq_ignore_ascii_case(k)) {
                return None;
            }
            let (authority, path) = rest.split_once('/')?;
            // A token can also sit in the query.
            let path = path.split(['?', '#']).next().unwrap_or_default();
            (authority, path)
        }
        // `transport::address` runs a helper; it names no host.
        None if url.contains("::") => return None,
        // scp-like `user@host:path`. A slash before the colon makes it a path.
        None => url
            .split_once(':')
            .filter(|(host, _)| !host.contains('/'))?,
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host.rsplit_once(':') {
        Some((h, port)) if port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => host,
    };
    let path = trim_repo_path(path.trim_start_matches('/'));
    if host.is_empty() || host.contains(':') || path.is_empty() {
        return None;
    }
    Some(format!("{host}/{path}").to_ascii_lowercase())
}

fn trim_repo_path(path: &str) -> &str {
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    path.trim_end_matches('/')
}

/// A local project the resolver may match an incoming bundle against.
pub struct Candidate<'a> {
    /// The local `Project.id` to return on a match.
    pub project_id: &'a str,
    /// The local project's identity (built via [`project_identity`]).
    pub identity: &'a ProjectIdentity,
}

/// Resolve a project on another Mac, or an incoming bundle's, to one of
/// `candidates`. Every match between two Macs' projects goes through here.
///
/// Matching order:
/// 1. **Canonical remote URL** — authoritative; wins even if names differ. When
///    several candidates are the same repository, the one with the same name.
/// 2. **Case-insensitive folder name** — but a candidate whose remote provably
///    differs from the target's is skipped (same name, different repo).
///
/// `None` means there is no match, or that several candidates have the name and
/// nothing tells them apart. Allele does not guess.
pub fn resolve<'a>(target: &ProjectIdentity, candidates: &[Candidate<'a>]) -> Option<&'a str> {
    let remote_of =
        |identity: &ProjectIdentity| identity.git_remote.as_deref().map(canonical_remote);
    let same_name = |c: &&Candidate| c.identity.name.eq_ignore_ascii_case(&target.name);
    let target_remote = remote_of(target);

    // 1. Remote match.
    if target_remote.is_some() {
        let same_repo: Vec<_> = candidates
            .iter()
            .filter(|c| remote_of(c.identity) == target_remote)
            .collect();
        let hit = same_repo.iter().copied().find(same_name);
        if let Some(hit) = hit.or(same_repo.first().copied()) {
            return Some(hit.project_id);
        }
    }

    // 2. Name fallback. Same name, but if both carry remotes, those differ (or
    // step 1 had matched), so they are different repos — do not match.
    let mut named = candidates
        .iter()
        .filter(same_name)
        .filter(|c| target_remote.is_none() || c.identity.git_remote.is_none());
    let hit = named.next()?;
    named.next().is_none().then_some(hit.project_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident(name: &str, remote: Option<&str>) -> ProjectIdentity {
        ProjectIdentity {
            name: name.to_string(),
            git_remote: remote.map(String::from),
        }
    }

    #[test]
    fn canonical_remote_normalizes_ssh_https_and_git_suffix() {
        let ssh = canonical_remote("git@github.com:devergehq/allele.git");
        assert_eq!(ssh, "github.com/devergehq/allele");
        assert_eq!(
            canonical_remote("https://github.com/devergehq/allele.git"),
            ssh
        );
        assert_eq!(canonical_remote("https://github.com/devergehq/allele"), ssh);
        assert_eq!(
            canonical_remote("ssh://git@github.com/devergehq/allele"),
            ssh
        );
        assert_eq!(
            canonical_remote("  git@github.com:devergehq/allele.git/ "),
            ssh
        );
        // Different repo does not collide.
        assert_ne!(canonical_remote("git@github.com:devergehq/other.git"), ssh);
    }

    #[test]
    fn a_servers_ssh_and_https_ports_do_not_split_one_repository() {
        assert_eq!(
            canonical_remote("ssh://git@git.example.com:2222/team/app.git"),
            canonical_remote("https://git.example.com/team/app"),
        );
    }

    #[test]
    fn reducing_a_remote_twice_changes_nothing() {
        for url in [
            "git@github.com:devergehq/allele.git",
            "ssh://git@git.example.com:2222/team/app.git",
            "HTTPS://github.com/Org/App/",
            "/srv/repos/app.git",
            "host:a:b/c",
        ] {
            let once = canonical_remote(url);
            assert_eq!(canonical_remote(&once), once, "{url}");
        }
    }

    #[test]
    fn a_shared_remote_holds_no_credentials() {
        for url in [
            "https://github.com/org/app.git",
            "https://alice@github.com/org/app.git",
            "https://alice:s3cret@github.com/org/app.git",
            "https://s3cret:x-oauth-basic@github.com/org/app",
            "https://alice:s3@cret@github.com/org/app",
            "https://github.com/org/app.git?access_token=s3cret",
            "https://github.com/org/app#s3cret",
            "ssh://alice@github.com:22/org/app.git",
            "alice@github.com:org/app.git",
        ] {
            assert_eq!(
                shareable_remote(url).as_deref(),
                Some("github.com/org/app"),
                "{url}"
            );
        }
        // An unescaped slash in a password: where it ends is unclear.
        for url in [
            "https://alice:s3/cret@github.com/org/app",
            "https://alice:12/cret@github.com/org/app",
        ] {
            assert_eq!(shareable_remote(url), None, "{url}");
        }
    }

    #[test]
    fn a_remote_that_is_a_folder_on_this_mac_is_not_shared() {
        for url in [
            "/Users/alice/repos/app.git",
            "file:///Users/alice/repos/app.git",
            "../app",
            "~/repos/app",
            "./a:b",
            "ext::ssh -i /Users/alice/key host",
            "",
        ] {
            assert_eq!(shareable_remote(url), None, "{url}");
        }
    }

    #[test]
    fn resolve_does_not_guess_between_two_projects_of_one_name() {
        let (a, b) = (ident("app", None), ident("App", None));
        let candidates = [("id-a", &a), ("id-b", &b)].map(|(project_id, identity)| Candidate {
            project_id,
            identity,
        });
        assert_eq!(resolve(&ident("app", None), &candidates), None);
        assert_eq!(resolve(&ident("app", None), &candidates[..1]), Some("id-a"));
    }

    #[test]
    fn two_projects_of_one_repository_are_told_apart_by_name() {
        let url = Some("git@github.com:org/mono.git");
        let (a, b) = (ident("api", url), ident("web", url));
        let candidates = [("id-a", &a), ("id-b", &b)].map(|(project_id, identity)| Candidate {
            project_id,
            identity,
        });
        let sent = |name| ident(name, Some("github.com/org/mono"));
        assert_eq!(resolve(&sent("web"), &candidates), Some("id-b"));
        assert_eq!(resolve(&sent("elsewhere"), &candidates), Some("id-a"));
    }

    #[test]
    fn resolve_prefers_remote_over_name() {
        let a = ident("proj", Some("git@github.com:org/a.git"));
        let b = ident("different-name", Some("https://github.com/org/target.git"));
        let candidates = [
            Candidate {
                project_id: "id-a",
                identity: &a,
            },
            Candidate {
                project_id: "id-b",
                identity: &b,
            },
        ];
        // Target shares a's NAME but b's REPO — remote wins.
        let target = ident("proj", Some("ssh://git@github.com/org/target"));
        assert_eq!(resolve(&target, &candidates), Some("id-b"));
    }

    #[test]
    fn resolve_falls_back_to_name_when_no_remotes() {
        let a = ident("allele", None);
        let candidates = [Candidate {
            project_id: "id-a",
            identity: &a,
        }];
        // Case-insensitive.
        let target = ident("Allele", None);
        assert_eq!(resolve(&target, &candidates), Some("id-a"));
    }

    #[test]
    fn resolve_blocks_same_name_different_remote() {
        let local = ident("allele", Some("git@github.com:someoneelse/allele.git"));
        let candidates = [Candidate {
            project_id: "id-a",
            identity: &local,
        }];
        let target = ident("allele", Some("git@github.com:devergehq/allele.git"));
        // Same folder name, provably different repos → blocked.
        assert_eq!(resolve(&target, &candidates), None);
    }

    #[test]
    fn resolve_none_when_no_candidates() {
        let target = ident("allele", Some("git@github.com:devergehq/allele.git"));
        assert_eq!(resolve(&target, &[]), None);
    }

    #[test]
    fn project_identity_captures_origin_remote() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-q"]);
        git(
            repo,
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:devergehq/allele.git",
            ],
        );

        let id = project_identity("allele", repo, &RepoPrefs::default());
        assert_eq!(id.name, "allele");
        assert_eq!(
            id.git_remote.as_deref(),
            Some("git@github.com:devergehq/allele.git")
        );
        // Canonicalizes to match the HTTPS twin.
        assert_eq!(
            canonical_remote(id.git_remote.as_deref().unwrap()),
            canonical_remote("https://github.com/devergehq/allele")
        );
    }

    #[test]
    fn project_identity_no_remote_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-q"]);
        let id = project_identity("local-only", repo, &RepoPrefs::default());
        assert_eq!(id.git_remote, None);
    }

    fn repo_with(remotes: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        for (name, url) in remotes {
            git(dir.path(), &["remote", "add", name, url]);
        }
        dir
    }

    #[test]
    fn project_set_to_upstream_identifies_by_upstreams_url() {
        let dir = repo_with(&[
            ("origin", "git@github.com:me/fork.git"),
            ("upstream", "git@github.com:devergehq/allele.git"),
        ]);
        let settings = crate::settings::Settings::default();
        let project = crate::settings::ProjectSettings {
            remote: Some("upstream".into()),
            ..Default::default()
        };
        let prefs = RepoPrefs::for_project(&settings, &project);
        let id = project_identity("allele", dir.path(), &prefs);
        assert_eq!(
            id.git_remote.as_deref(),
            Some("git@github.com:devergehq/allele.git"),
            "the project's remote, not origin"
        );
    }

    #[test]
    fn lone_remote_of_any_name_is_the_identity() {
        let dir = repo_with(&[("upstream", "git@github.com:devergehq/allele.git")]);
        let id = project_identity("allele", dir.path(), &RepoPrefs::default());
        assert_eq!(
            id.git_remote.as_deref(),
            Some("git@github.com:devergehq/allele.git")
        );
    }

    #[test]
    fn several_remotes_and_none_chosen_has_no_url_rather_than_origins() {
        let dir = repo_with(&[
            ("origin", "git@github.com:me/fork.git"),
            ("upstream", "git@github.com:devergehq/allele.git"),
        ]);
        let id = project_identity("allele", dir.path(), &RepoPrefs::default());
        assert_eq!(id.git_remote, None);
    }

    fn git(repo: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("spawn git")
            .status
            .success();
        assert!(ok, "git {args:?} failed");
    }
}
