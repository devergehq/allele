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

/// Where updates are downloaded and staged, under the app's bundle ID.
pub(crate) fn cache_root() -> Option<PathBuf> {
    dirs::cache_dir().map(|c| c.join("au.com.deverge.allele").join("updates"))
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
    let Some(root) = cache_root() else {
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
    fn the_cache_lives_under_the_bundle_id() {
        let root = cache_root().unwrap_or_default();
        assert!(root.ends_with("au.com.deverge.allele/updates"), "{root:?}");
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
