//! The address of a repository in a form another Mac can clone (DEV-2030).
//!
//! [`super::identity::canonical_remote`] is for comparing: it is in lower case
//! and has no port, so Git can't always clone it. A [`CloneAddress`] keeps the
//! host and path as they were written. It never holds a user name, password or
//! token, and each Mac signs in to the repository by itself.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::identity::canonical_remote;

/// Longest host or path accepted. Far above any real one.
const MAX_PART: usize = 512;

/// Where a repository is, without how to sign in to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloneAddress {
    pub host: String,
    /// The path on that host, as written. It starts with `/` only when an SSH
    /// address had an absolute path, which some servers need.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<AddressPort>,
}

/// A port, and which of the two ways in it belongs to: a server's SSH and
/// HTTPS ports differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddressPort {
    Ssh(u16),
    Https(u16),
}

/// Why an address can't be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadAddress;

impl fmt::Display for BadAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the repository's address is not one that another Mac can clone")
    }
}

impl CloneAddress {
    /// The address in a Git remote's URL. `Err` for a folder on this Mac, a
    /// scheme other than SSH and HTTP(S), and anything unusual enough that a
    /// part of it could be a credential.
    pub fn from_url(url: &str) -> Result<Self, BadAddress> {
        let url = url.trim();
        let (authority, path, scheme) = match url.split_once("://") {
            Some((scheme, rest)) => {
                let scheme = scheme.to_ascii_lowercase();
                let (authority, path) = rest.split_once('/').ok_or(BadAddress)?;
                // A token can also sit in the query.
                let path = path.split(['?', '#']).next().unwrap_or_default();
                let path = match scheme.as_str() {
                    "ssh" => format!("/{path}"),
                    "https" | "http" => path.to_string(),
                    _ => return Err(BadAddress),
                };
                (authority, path, scheme)
            }
            None if url.contains("::") => return Err(BadAddress),
            // scp-like `user@host:path`. A slash before the colon makes it a path.
            None => {
                let (host, path) = url
                    .split_once(':')
                    .filter(|(host, _)| !host.contains('/'))
                    .ok_or(BadAddress)?;
                (host, path.to_string(), "scp".to_string())
            }
        };
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let (host, port) = match host.rsplit_once(':') {
            Some((h, p)) => (h, Some(p.parse::<u16>().map_err(|_| BadAddress)?)),
            None => (host, None),
        };
        let port = match (scheme.as_str(), port) {
            ("ssh", Some(22)) | ("https", Some(443)) | (_, None) => None,
            ("ssh", Some(p)) => Some(AddressPort::Ssh(p)),
            ("https", Some(p)) => Some(AddressPort::Https(p)),
            // An http port answers neither SSH nor HTTPS.
            _ => None,
        };
        let address = Self {
            host: host.to_string(),
            path: path.trim_end_matches('/').to_string(),
            port,
        };
        address.check()?;
        Ok(address)
    }

    /// Whether every part is plainly a host and a path. Run on what another
    /// Mac sends, before any of it reaches Git: a part that starts with `-`
    /// would be read as an option, and `@` could carry a credential.
    pub fn check(&self) -> Result<(), BadAddress> {
        let host_ok = !self.host.is_empty()
            && self.host.len() <= MAX_PART
            && self.host.starts_with(|c: char| c.is_ascii_alphanumeric())
            && self
                .host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        let path = self.path.strip_prefix('/').unwrap_or(&self.path);
        let path_ok = path.len() <= MAX_PART
            && path
                .chars()
                .all(|c| c.is_alphanumeric() || "/._-~+%".contains(c))
            && path
                .split('/')
                .all(|part| !part.is_empty() && !part.starts_with('-') && part != "..");
        let name = self.folder_name();
        let name_ok = !name.is_empty() && !name.starts_with('.');
        (host_ok && path_ok && name_ok)
            .then_some(())
            .ok_or(BadAddress)
    }

    /// The folder a clone of it gets: the last part of the path.
    pub fn folder_name(&self) -> &str {
        let last = self.path.rsplit('/').next().unwrap_or_default();
        last.strip_suffix(".git").unwrap_or(last)
    }

    /// The form two Macs compare ([`canonical_remote`]).
    pub fn repository(&self) -> String {
        canonical_remote(&self.https_url())
    }

    pub fn ssh_url(&self) -> String {
        let port = match self.port {
            Some(AddressPort::Ssh(p)) => format!(":{p}"),
            _ => String::new(),
        };
        if self.path.starts_with('/') || !port.is_empty() {
            let path = self.path.trim_start_matches('/');
            format!("ssh://git@{}{port}/{path}", self.host)
        } else {
            format!("git@{}:{}", self.host, self.path)
        }
    }

    pub fn https_url(&self) -> String {
        let port = match self.port {
            Some(AddressPort::Https(p)) => format!(":{p}"),
            _ => String::new(),
        };
        let path = self.path.trim_start_matches('/');
        format!("https://{}{port}/{path}", self.host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(url: &str) -> CloneAddress {
        CloneAddress::from_url(url).unwrap_or_else(|_| panic!("{url} is an address"))
    }

    #[test]
    fn both_ways_in_keep_the_case_the_address_was_written_in() {
        for url in [
            "git@github.com:Org/MyApp.git",
            "https://github.com/Org/MyApp.git",
            "https://github.com/Org/MyApp.git/",
        ] {
            assert_eq!(at(url).ssh_url(), "git@github.com:Org/MyApp.git", "{url}");
            assert_eq!(
                at(url).https_url(),
                "https://github.com/Org/MyApp.git",
                "{url}"
            );
            assert_eq!(at(url).folder_name(), "MyApp");
            assert_eq!(at(url).repository(), "github.com/org/myapp");
        }
    }

    #[test]
    fn an_ssh_url_keeps_its_absolute_path() {
        assert_eq!(
            at("ssh://git@host/srv/app").ssh_url(),
            "ssh://git@host/srv/app"
        );
        assert_eq!(at("me@host:/srv/app").ssh_url(), "ssh://git@host/srv/app");
        assert_eq!(at("me@host:srv/app").ssh_url(), "git@host:srv/app");
    }

    #[test]
    fn a_port_is_used_only_for_the_way_in_it_belongs_to() {
        let ssh = at("ssh://git@host:2222/org/app");
        assert_eq!(ssh.ssh_url(), "ssh://git@host:2222/org/app");
        assert_eq!(ssh.https_url(), "https://host/org/app");
        let https = at("https://host:8443/org/app");
        assert_eq!(https.https_url(), "https://host:8443/org/app");
        assert_eq!(https.ssh_url(), "git@host:org/app");
    }

    #[test]
    fn no_user_name_password_or_token_is_kept() {
        for url in [
            "https://alice:s3cret@github.com/org/app.git",
            "https://s3cret@github.com/org/app.git?token=s3cret#s3cret",
            "alice-s3cret@github.com:org/app.git",
            "ssh://alice:s3cret@github.com/org/app.git",
        ] {
            let sent = serde_json::to_string(&at(url)).expect("serialises");
            assert!(!sent.contains("s3cret"), "{url} sent {sent}");
            assert!(!sent.contains("alice"), "{url} sent {sent}");
        }
        // Where the credentials end is unclear: nothing is sent.
        assert!(CloneAddress::from_url("https://a:p/w@host/org/app").is_err());
        assert!(CloneAddress::from_url("git@host:p@ss/app").is_err());
    }

    #[test]
    fn what_another_mac_could_not_clone_is_refused() {
        for url in [
            "",
            "/Users/alice/app",
            "../app",
            "file:///Users/alice/app",
            "ext::sh -c whoami",
            "https://github.com",
            "https://github.com/",
        ] {
            assert!(CloneAddress::from_url(url).is_err(), "{url}");
        }
    }

    /// What `check` guards against comes from another Mac, not from a URL here.
    #[test]
    fn a_part_git_could_read_as_something_else_is_refused() {
        let good = at("git@github.com:org/app");
        let with = |host: &str, path: &str| CloneAddress {
            host: host.into(),
            path: path.into(),
            port: None,
        };
        assert!(good.check().is_ok());
        for bad in [
            with("-oProxyCommand=x", "org/app"),
            with("host", "org/-app"),
            with("host", "-u/app"),
            with("host", "org/../../app"),
            with("host", "org/.git"),
            with("host", "org/.ssh"),
            with("host", "org//app"),
            with("ho st", "org/app"),
            with("host", "org/app\n"),
            with("host:22", "org/app"),
            with("u@host", "org/app"),
            with("host", ""),
            with("", "org/app"),
        ] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
    }
}
