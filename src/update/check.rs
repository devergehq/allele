//! One update check: read the release list, download, verify, stage
//! (DEV-1494). Blocking; runs on the background executor.
//!
//! HTTP goes through the system `curl`. Allele has no general HTTP client
//! (`rust-s3` brings its own, privately), the updater makes four requests a
//! day, and `/usr/bin/curl` ships with every macOS, follows GitHub's redirect
//! to its asset CDN, and uses the system's TLS and proxy settings. Adding
//! `reqwest` for this would grow the build for no gain.

use std::path::{Path, PathBuf};
use std::process::Command;

use tracing::{info, warn};

use super::release::{self, Candidate, Selection, Version};
use super::verify;

/// Which cache a build stages into (DEV-1498).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheKind {
    /// A release build checking GitHub: the real cache.
    Release,
    /// A debug build, or any build staging a local test zip. It must never
    /// share the release cache: staging clears every other version there,
    /// which once deleted a release build's staged update mid-flight.
    Test,
}

/// The cache a build uses. `debug` is `cfg!(debug_assertions)`.
pub(crate) fn cache_kind(debug: bool, source: &Source) -> CacheKind {
    match (debug, source) {
        (false, Source::GitHub) => CacheKind::Release,
        _ => CacheKind::Test,
    }
}

/// Where a cache of `kind` lives. `cache_dir` is the user's caches folder;
/// `redirected_root` is `ALLELE_HOME` when set, so a sandbox keeps its test
/// cache inside the sandbox.
pub(crate) fn cache_root_for(
    kind: CacheKind,
    cache_dir: Option<PathBuf>,
    redirected_root: Option<PathBuf>,
) -> Option<PathBuf> {
    match kind {
        CacheKind::Release => cache_dir.map(|c| c.join("au.com.deverge.allele").join("updates")),
        CacheKind::Test => match redirected_root {
            Some(root) => Some(root.join(".cache").join("allele-updates-test")),
            None => cache_dir.map(|c| c.join("au.com.deverge.allele").join("updates-test")),
        },
    }
}

/// Where this build downloads and stages updates from `source`.
pub(crate) fn cache_root(source: &Source) -> Option<PathBuf> {
    let redirected = crate::paths::is_redirected()
        .then(crate::paths::root)
        .flatten();
    cache_root_for(
        cache_kind(cfg!(debug_assertions), source),
        dirs::cache_dir(),
        redirected,
    )
}

/// The file in the cache root that records a failed install, written by the
/// helper or by Allele as it quits, and read at the next launch.
pub(crate) const FAILURE_FILE: &str = "last-update-failure";

/// Record why an install failed, for the next launch to show.
pub(crate) fn record_failure(root: &Path, why: &str) {
    let _ = std::fs::create_dir_all(root);
    if let Err(e) = std::fs::write(root.join(FAILURE_FILE), why) {
        warn!("update: could not record the failure: {e}");
    }
}

/// Read and clear the recorded failure, if any.
pub(crate) fn take_failure(root: &Path) -> Option<String> {
    let path = root.join(FAILURE_FILE);
    let why = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let why = why.trim().to_string();
    (!why.is_empty()).then_some(why)
}

/// Whether the staged app is still there and still valid, checked just
/// before quitting to install it. `verify` is the signature check; it is not
/// run on an app that has gone.
pub(crate) fn check_staged(
    app: &Path,
    verify: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    if !app.is_dir() {
        return Err(format!("the staged app at {} is gone", app.display()));
    }
    verify(app)
}

/// Where a check gets its update from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    /// GitHub Releases. The only source a release build has.
    GitHub,
    /// A local `Allele-vX.Y.Z-macos.zip` with its `.sha256` beside it, named
    /// by `ALLELE_UPDATE_TEST_ZIP` in a debug build only. Skips the team
    /// check, since a local build is ad-hoc signed.
    LocalZip(PathBuf),
}

/// A verified update, ready to swap in at quit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Staged {
    pub(crate) version: Version,
    /// The verified `Allele.app` in the cache.
    pub(crate) app: PathBuf,
    /// The release's page, for the "Release notes" link.
    pub(crate) release_url: String,
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    UpToDate,
    /// The newest release is the one already staged.
    AlreadyStaged,
    /// A newer release exists but its assets are not uploaded yet.
    Incomplete(Version),
    Staged(Staged),
    /// Why the check, download or verification failed. Nothing was staged.
    Failed(String),
}

/// Run one check. `staged` is the version already staged, if any.
pub(crate) fn run(source: &Source, current: Version, staged: Option<Version>) -> Outcome {
    let Some(root) = cache_root(source) else {
        return Outcome::Failed("no cache folder".to_string());
    };
    let candidate = match source {
        Source::GitHub => {
            let json = match curl_get(&release::releases_url()) {
                Ok(json) => json,
                Err(e) => return Outcome::Failed(format!("could not reach GitHub: {e}")),
            };
            let releases = match release::parse_releases(&json) {
                Ok(r) => r,
                Err(e) => return Outcome::Failed(format!("unexpected release list: {e}")),
            };
            match release::select(current, &releases) {
                Selection::UpToDate => return Outcome::UpToDate,
                Selection::Incomplete(v) => return Outcome::Incomplete(v),
                Selection::Ready(c) => c,
            }
        }
        Source::LocalZip(zip) => match local_candidate(zip) {
            Ok(c) if c.version > current => c,
            Ok(_) => return Outcome::UpToDate,
            Err(e) => return Outcome::Failed(e),
        },
    };
    if staged == Some(candidate.version) {
        return Outcome::AlreadyStaged;
    }
    let requirement = match source {
        Source::GitHub => Some(verify::requirement()),
        Source::LocalZip(_) => None,
    };
    match fetch_and_verify(&root, source, &candidate, requirement.as_deref()) {
        Ok(app) => {
            info!(
                "update: v{} verified and staged at {}",
                candidate.version,
                app.display()
            );
            Outcome::Staged(Staged {
                version: candidate.version,
                app,
                release_url: candidate.release_url,
            })
        }
        Err(e) => {
            warn!("update: v{} discarded: {e}", candidate.version);
            Outcome::Failed(e)
        }
    }
}

/// The candidate a local test zip describes: the version comes from its file
/// name, as it does from a release's tag.
fn local_candidate(zip: &Path) -> Result<Candidate, String> {
    let name = zip
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{} has no file name", zip.display()))?;
    let tag = name
        .strip_prefix("Allele-")
        .and_then(|n| n.strip_suffix("-macos.zip"))
        .ok_or_else(|| format!("{name} is not named Allele-vX.Y.Z-macos.zip"))?;
    let version = Version::parse(tag).ok_or_else(|| format!("{tag} is not a version"))?;
    let path = zip.to_string_lossy().into_owned();
    Ok(Candidate {
        version,
        tag: tag.to_string(),
        sha256_url: format!("{path}.sha256"),
        zip_url: path,
        release_url: release::releases_page(),
    })
}

/// Download (or copy) the zip and its `.sha256`, check the digest, unzip,
/// check the signature and the version. Returns the staged app. On any
/// failure the version's folder is removed, so nothing half-checked stays.
fn fetch_and_verify(
    root: &Path,
    source: &Source,
    c: &Candidate,
    requirement: Option<&str>,
) -> Result<PathBuf, String> {
    clear_other_versions(root, c.version);
    let dir = root.join(c.version.to_string());
    let result = (|| {
        // Start clean: a folder left by an interrupted run is not trusted.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
        let (zip_name, _) = release::asset_names(&c.tag);
        let zip = dir.join(&zip_name);
        let sha_text = match source {
            Source::GitHub => {
                curl_download(&c.zip_url, &zip)?;
                let bytes = curl_get(&c.sha256_url)?;
                String::from_utf8_lossy(&bytes).into_owned()
            }
            Source::LocalZip(_) => {
                std::fs::copy(&c.zip_url, &zip)
                    .map_err(|e| format!("could not copy the zip: {e}"))?;
                std::fs::read_to_string(&c.sha256_url)
                    .map_err(|e| format!("could not read {}: {e}", c.sha256_url))?
            }
        };
        verify::check_sha256(&zip, &sha_text)?;

        let extract = dir.join("extract");
        run_tool(
            Command::new("/usr/bin/ditto")
                .arg("-x")
                .arg("-k")
                .arg(&zip)
                .arg(&extract),
            "ditto",
        )?;
        let _ = std::fs::remove_file(&zip);
        let app = extract.join("Allele.app");
        if !app.is_dir() {
            return Err("the zip does not contain Allele.app".to_string());
        }
        verify::codesign_verify(&app, requirement)?;
        let bundle_version = verify::bundle_version(&app)?;
        if Version::parse(&bundle_version) != Some(c.version) {
            return Err(format!(
                "the app says it is version {bundle_version}, but the release is v{}",
                c.version
            ));
        }
        Ok(app)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    result
}

/// Remove staged or partial downloads of any version but `keep`.
fn clear_other_versions(root: &Path, keep: Version) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let keep = keep.to_string();
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy() != keep && entry.path().is_dir() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// The common `curl` arguments: HTTPS only, fail on HTTP errors, follow
/// redirects, bounded time.
fn curl() -> Command {
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.args([
        "--silent",
        "--show-error",
        "--fail",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "20",
        "--max-time",
        "900",
        "--retry",
        "2",
        "--header",
        "Accept: application/vnd.github+json",
        "--user-agent",
        concat!("Allele/", env!("CARGO_PKG_VERSION")),
    ]);
    cmd
}

fn curl_get(url: &str) -> Result<Vec<u8>, String> {
    let out = curl()
        .arg(url)
        .output()
        .map_err(|e| format!("could not run curl: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!(
            "{url}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn curl_download(url: &str, dest: &Path) -> Result<(), String> {
    run_tool(curl().arg("--output").arg(dest).arg(url), "curl")
}

fn run_tool(cmd: &mut Command, name: &str) -> Result<(), String> {
    let out = cmd
        .output()
        .map_err(|e| format!("could not run {name}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{name} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_release_cache_lives_under_the_bundle_id() {
        let root = cache_root_for(CacheKind::Release, Some("/c".into()), None);
        assert_eq!(
            root,
            Some(PathBuf::from("/c/au.com.deverge.allele/updates"))
        );
    }

    #[test]
    fn only_a_release_build_checking_github_uses_the_release_cache() {
        let zip = Source::LocalZip("/t/Allele-v9.0.0-macos.zip".into());
        assert_eq!(cache_kind(false, &Source::GitHub), CacheKind::Release);
        assert_eq!(cache_kind(true, &Source::GitHub), CacheKind::Test);
        assert_eq!(cache_kind(true, &zip), CacheKind::Test);
        assert_eq!(cache_kind(false, &zip), CacheKind::Test);
    }

    #[test]
    fn test_builds_never_share_the_release_cache() {
        let cache = Some(PathBuf::from("/c"));
        let release = cache_root_for(CacheKind::Release, cache.clone(), None);
        let test = cache_root_for(CacheKind::Test, cache.clone(), None);
        assert_ne!(release, test);
        let release = release.unwrap_or_default();
        let test = test.unwrap_or_default();
        assert!(!test.starts_with(&release) && !release.starts_with(&test));
        // A sandbox keeps its test cache inside the sandbox.
        let sandboxed = cache_root_for(CacheKind::Test, cache, Some("/sandbox".into()));
        assert!(sandboxed.unwrap_or_default().starts_with("/sandbox"));
        // This test binary is a debug build, so its own cache is a test one.
        assert_ne!(
            cache_root(&Source::GitHub),
            cache_root_for(CacheKind::Release, dirs::cache_dir(), None)
        );
    }

    #[test]
    fn a_recorded_failure_is_shown_once() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let root = dir.path().join("updates");
        assert_eq!(take_failure(&root), None);
        record_failure(&root, "no staged app\n");
        assert_eq!(take_failure(&root).as_deref(), Some("no staged app"));
        assert_eq!(take_failure(&root), None, "read once, then cleared");
    }

    #[test]
    fn a_vanished_staged_app_fails_the_check_without_verifying() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let gone = dir.path().join("0.12.1/extract/Allele.app");
        let err = check_staged(&gone, |_| panic!("verify must not run"))
            .err()
            .unwrap_or_default();
        assert!(err.contains("is gone"), "{err}");
        let app = dir.path().join("Allele.app");
        std::fs::create_dir(&app).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(check_staged(&app, |_| Ok(())), Ok(()));
        assert!(check_staged(&app, |_| Err("bad signature".into())).is_err());
    }

    #[test]
    fn a_local_zip_is_read_like_a_release() {
        let c = local_candidate(Path::new("/tmp/t/Allele-v0.12.0-macos.zip"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(c.version.to_string(), "0.12.0");
        assert_eq!(c.tag, "v0.12.0");
        assert_eq!(c.sha256_url, "/tmp/t/Allele-v0.12.0-macos.zip.sha256");
        assert!(local_candidate(Path::new("/tmp/Allele.zip")).is_err());
    }

    #[test]
    fn a_bad_sha256_refuses_to_stage_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let src = dir.path().join("src");
        std::fs::create_dir(&src).unwrap_or_else(|e| panic!("{e}"));
        let zip = src.join("Allele-v9.0.0-macos.zip");
        std::fs::write(&zip, b"not really a zip").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            src.join("Allele-v9.0.0-macos.zip.sha256"),
            format!("{}  Allele-v9.0.0-macos.zip\n", "0".repeat(64)),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let root = dir.path().join("cache");
        let source = Source::LocalZip(zip.clone());
        let c = local_candidate(&zip).unwrap_or_else(|e| panic!("{e}"));
        let err = fetch_and_verify(&root, &source, &c, None)
            .err()
            .unwrap_or_default();
        assert!(err.starts_with("sha256 mismatch"), "{err}");
        assert!(!root.join("9.0.0").exists(), "the download was discarded");
    }
}
