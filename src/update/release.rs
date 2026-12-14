//! Which release to update to, read from GitHub's release list (DEV-1494).
//!
//! Pure: takes the JSON GitHub returned and the running version, and names the
//! release to download. Nothing here touches the network or the disk.
//!
//! The list comes from `/repos/devergehq/allele/releases?per_page=10`, never
//! `/releases/latest`: "latest" skips prereleases, and every 0.x release is one,
//! so it would always say there is nothing.

use std::fmt;

use serde::Deserialize;

/// The repository releases are published to.
pub(crate) const REPO: &str = "devergehq/allele";

/// The release list the updater reads. Ten is plenty: only the newest matters,
/// and drafts (visible only to maintainers) are skipped.
pub(crate) fn releases_url() -> String {
    format!("https://api.github.com/repos/{REPO}/releases?per_page=10")
}

/// The page every update surface links to, so a broken updater costs at most
/// one manual download.
pub(crate) fn releases_page() -> String {
    format!("https://github.com/{REPO}/releases")
}

/// A plain `MAJOR.MINOR.PATCH` version.
///
/// Tags with a pre-release or build suffix (`v0.12.0-rc1`) are not versions on
/// the stable channel and do not parse. Every 0.x release carries GitHub's
/// prerelease *flag*, which is ignored; the suffix is what marks a test build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Version {
    major: u64,
    minor: u64,
    patch: u64,
}

impl Version {
    /// Parse `0.12.0` or `v0.12.0`. Anything else is `None`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts = text.split('.');
        let mut next = || -> Option<u64> {
            let part = parts.next()?;
            // `u64::from_str` accepts a leading `+`; a version does not.
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            part.parse().ok()
        };
        let version = Version {
            major: next()?,
            minor: next()?,
            patch: next()?,
        };
        parts.next().is_none().then_some(version)
    }

    /// The version this binary was built as. The release workflow requires
    /// `Cargo.toml`'s version to equal the tag (RELEASING.md), so this is the
    /// running release's version.
    pub(crate) fn current() -> Option<Self> {
        Self::parse(env!("CARGO_PKG_VERSION"))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The fields of a GitHub release the updater reads.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Release {
    pub(crate) tag_name: String,
    #[serde(default)]
    pub(crate) draft: bool,
    #[serde(default)]
    pub(crate) html_url: String,
    #[serde(default)]
    pub(crate) assets: Vec<Asset>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Asset {
    pub(crate) name: String,
    pub(crate) browser_download_url: String,
}

/// A release worth downloading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub(crate) version: Version,
    pub(crate) tag: String,
    pub(crate) zip_url: String,
    pub(crate) sha256_url: String,
    pub(crate) release_url: String,
}

/// What the release list says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Nothing newer than the running version.
    UpToDate,
    /// The newest release is newer and has both assets.
    Ready(Candidate),
    /// The newest release is newer but its zip or `.sha256` is not there yet,
    /// usually because the workflow is still uploading. Nothing older is
    /// offered in its place; the next check picks it up.
    Incomplete(Version),
}

/// The release asset names the workflow publishes for `tag`.
pub(crate) fn asset_names(tag: &str) -> (String, String) {
    let zip = format!("Allele-{tag}-macos.zip");
    let sha = format!("{zip}.sha256");
    (zip, sha)
}

/// Pick the highest non-draft release newer than `current`.
pub(crate) fn select(current: Version, releases: &[Release]) -> Selection {
    let newest = releases
        .iter()
        .filter(|r| !r.draft)
        .filter_map(|r| Version::parse(&r.tag_name).map(|v| (v, r)))
        .filter(|(v, _)| *v > current)
        .max_by_key(|(v, _)| *v);
    let Some((version, release)) = newest else {
        return Selection::UpToDate;
    };
    let (zip_name, sha_name) = asset_names(&release.tag_name);
    let url_of = |name: &str| {
        release
            .assets
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.browser_download_url.clone())
    };
    match (url_of(&zip_name), url_of(&sha_name)) {
        (Some(zip_url), Some(sha256_url)) => Selection::Ready(Candidate {
            version,
            tag: release.tag_name.clone(),
            zip_url,
            sha256_url,
            release_url: if release.html_url.is_empty() {
                releases_page()
            } else {
                release.html_url.clone()
            },
        }),
        _ => Selection::Incomplete(version),
    }
}

/// Parse GitHub's release-list JSON.
pub(crate) fn parse_releases(json: &[u8]) -> Result<Vec<Release>, serde_json::Error> {
    serde_json::from_slice(json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap_or_else(|| panic!("bad version {text}"))
    }

    fn release(tag: &str, draft: bool, assets: bool) -> Release {
        let (zip, sha) = asset_names(tag);
        Release {
            tag_name: tag.to_string(),
            draft,
            html_url: format!("https://github.com/devergehq/allele/releases/tag/{tag}"),
            assets: if assets {
                vec![
                    Asset {
                        browser_download_url: format!("https://dl/{zip}"),
                        name: zip,
                    },
                    Asset {
                        browser_download_url: format!("https://dl/{sha}"),
                        name: sha,
                    },
                ]
            } else {
                Vec::new()
            },
        }
    }

    #[test]
    fn versions_parse_with_or_without_v() {
        assert_eq!(v("v0.12.0"), v("0.12.0"));
        assert_eq!(v("0.12.0").to_string(), "0.12.0");
    }

    #[test]
    fn suffixed_and_malformed_tags_are_not_versions() {
        for bad in [
            "v0.12.0-rc1",
            "0.12",
            "0.12.0.1",
            "v",
            "",
            "0.+1.0",
            "latest",
            "0.12.0+b1",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn versions_order_numerically_not_lexically() {
        assert!(v("0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("0.99.99"));
        assert!(v("0.12.1") > v("0.12.0"));
    }

    #[test]
    fn the_running_version_parses() {
        assert!(Version::current().is_some());
    }

    #[test]
    fn picks_the_highest_newer_release_whatever_the_order() {
        let releases = [
            release("v0.12.0", false, true),
            release("v0.13.1", false, true),
            release("v0.13.0", false, true),
        ];
        let Selection::Ready(c) = select(v("0.11.0"), &releases) else {
            panic!("expected a candidate");
        };
        assert_eq!(c.version, v("0.13.1"));
        assert_eq!(c.zip_url, "https://dl/Allele-v0.13.1-macos.zip");
        assert_eq!(c.sha256_url, "https://dl/Allele-v0.13.1-macos.zip.sha256");
        assert!(c.release_url.ends_with("/tag/v0.13.1"));
    }

    #[test]
    fn drafts_are_skipped() {
        let releases = [
            release("v0.14.0", true, true),
            release("v0.12.0", false, true),
        ];
        let Selection::Ready(c) = select(v("0.11.0"), &releases) else {
            panic!("expected a candidate");
        };
        assert_eq!(c.version, v("0.12.0"));
    }

    #[test]
    fn the_same_or_an_older_release_is_up_to_date() {
        let releases = [
            release("v0.11.0", false, true),
            release("v0.10.0", false, true),
        ];
        assert_eq!(select(v("0.11.0"), &releases), Selection::UpToDate);
        assert_eq!(select(v("0.11.0"), &[]), Selection::UpToDate);
    }

    #[test]
    fn a_suffixed_tag_is_never_offered() {
        let releases = [release("v0.12.0-rc1", false, true)];
        assert_eq!(select(v("0.11.0"), &releases), Selection::UpToDate);
    }

    #[test]
    fn a_newest_release_without_assets_waits_rather_than_falling_back() {
        let releases = [
            release("v0.13.0", false, false),
            release("v0.12.0", false, true),
        ];
        assert_eq!(
            select(v("0.11.0"), &releases),
            Selection::Incomplete(v("0.13.0"))
        );
    }

    #[test]
    fn github_release_json_parses() {
        // Trimmed from a real `/releases` response: the updater ignores the
        // prerelease flag and every field it does not name.
        let json = br#"[{
            "url": "https://api.github.com/repos/devergehq/allele/releases/1",
            "html_url": "https://github.com/devergehq/allele/releases/tag/v0.12.0",
            "tag_name": "v0.12.0",
            "draft": false,
            "prerelease": true,
            "assets": [
              {"name": "Allele-v0.12.0-macos.zip", "size": 15539736,
               "browser_download_url": "https://github.com/devergehq/allele/releases/download/v0.12.0/Allele-v0.12.0-macos.zip"},
              {"name": "Allele-v0.12.0-macos.zip.sha256", "size": 91,
               "browser_download_url": "https://github.com/devergehq/allele/releases/download/v0.12.0/Allele-v0.12.0-macos.zip.sha256"}
            ]
        }]"#;
        let releases = parse_releases(json).unwrap_or_default();
        let Selection::Ready(c) = select(v("0.11.0"), &releases) else {
            panic!("expected a candidate");
        };
        assert_eq!(c.tag, "v0.12.0");
    }

    #[test]
    fn the_list_endpoint_is_used_never_latest() {
        let url = releases_url();
        assert!(url.ends_with("/repos/devergehq/allele/releases?per_page=10"));
        assert!(!url.contains("latest"));
    }
}
