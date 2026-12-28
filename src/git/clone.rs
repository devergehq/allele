//! `git clone` with progress, for a repository another Mac asked for
//! (DEV-2030). It can take minutes, so it reports as it goes, and it never
//! waits for a person: Git and SSH are told not to ask for anything.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// What a clone is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloneStep {
    Downloading,
    Unpacking,
    Writing,
    /// Not started, or a step a newer Allele names.
    #[default]
    #[serde(other)]
    Starting,
}

/// How far a clone is, as Git last said.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloneProgress {
    #[serde(default)]
    pub step: CloneStep,
    /// Of this step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
}

/// How a clone may run.
#[derive(Clone, Copy, Debug)]
pub struct CloneLimits {
    /// The transports Git may use, also after a redirect or an `insteadOf`.
    pub protocols: &'static str,
    /// Stop a clone that has said nothing for this long.
    pub silence: Duration,
}

impl CloneLimits {
    pub const NETWORK: Self = Self {
        protocols: "ssh:https",
        silence: Duration::from_secs(300),
    };
}

/// How often to see whether Git has ended although something it started still
/// holds its output open.
const LOOK: Duration = Duration::from_millis(200);

/// Longest reason passed on.
const MAX_REASON: usize = 300;

/// Clone `url` into `dest`, which must not exist. `Err` is Git's own reason in
/// one line, without credentials. What it wrote so far is left for the caller
/// to remove.
///
/// Blocking, for as long as the clone takes.
pub fn clone(
    url: &str,
    dest: &Path,
    limits: CloneLimits,
    mut progress: impl FnMut(CloneProgress),
) -> Result<(), String> {
    let mut cmd = Command::new("git");
    // The user's full configuration applies, since it is how they sign in.
    super::never_ask(&mut cmd);
    cmd.env("GIT_ALLOW_PROTOCOL", limits.protocols)
        // Progress and reasons are read, so they have to be in English.
        .env("LC_ALL", "C")
        // No password window either: nobody may be at this Mac.
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .args(["clone", "--progress", "--"])
        .arg(url)
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        // Its own group, so stopping it also stops what it started.
        .process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Git could not be started: {e}"))?;
    let Some(mut stderr) = child.stderr.take() else {
        stop(&mut child);
        return Err("Git's output could not be read".to_string());
    };

    let (tx, rx) = channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut chunk) {
            if n == 0 || tx.send(chunk[..n].to_vec()).is_err() {
                return;
            }
        }
    });

    let mut lines = Lines::default();
    let mut heard = Instant::now();
    let mut last = CloneProgress::default();
    loop {
        match rx.recv_timeout(LOOK) {
            Ok(bytes) => {
                heard = Instant::now();
                for now in lines.take(&bytes) {
                    if now != last {
                        last = now;
                        progress(now);
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
                if heard.elapsed() >= limits.silence {
                    stop(&mut child);
                    return Err(format!(
                        "nothing arrived for {} seconds, so it was stopped",
                        limits.silence.as_secs()
                    ));
                }
            }
        }
    }
    let status = child
        .wait()
        .map_err(|e| format!("Git could not be waited for: {e}"))?;
    if status.success() {
        return Ok(());
    }
    Err(lines
        .reason()
        .unwrap_or_else(|| format!("Git stopped ({status}) without a reason")))
}

fn stop(child: &mut Child) {
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: `child` is not reaped yet, so its id still names the group
        // it leads.
        unsafe { libc::killpg(pid, libc::SIGKILL) };
    }
    let _ = child.wait();
}

/// Git's output, split into lines and into the progress it redraws in place.
#[derive(Default)]
struct Lines {
    partial: Vec<u8>,
    said: Vec<String>,
}

/// Lines kept for the reason. The last ones say why it stopped.
const KEPT: usize = 12;

impl Lines {
    /// Add output, and return the progress it reports.
    fn take(&mut self, bytes: &[u8]) -> Vec<CloneProgress> {
        let mut found = Vec::new();
        for &b in bytes {
            if b != b'\n' && b != b'\r' {
                self.partial.push(b);
                continue;
            }
            found.extend(self.end_line());
        }
        found
    }

    fn end_line(&mut self) -> Option<CloneProgress> {
        let bytes = std::mem::take(&mut self.partial);
        let line = String::from_utf8_lossy(&bytes).trim().to_string();
        if line.is_empty() {
            return None;
        }
        if let Some(progress) = parse_progress(&line) {
            return Some(progress);
        }
        self.said.push(line);
        if self.said.len() > KEPT {
            self.said.remove(0);
        }
        None
    }

    /// Why it failed, in one line.
    fn reason(mut self) -> Option<String> {
        self.end_line();
        const NOISE: [&str; 6] = [
            "Cloning into",
            "warning:",
            "Please make sure you have the correct access rights",
            "and the repository exists.",
            "remote: Enumerating objects",
            "remote: Total",
        ];
        let said: Vec<&str> = self
            .said
            .iter()
            .map(String::as_str)
            .filter(|line| !NOISE.iter().any(|n| line.starts_with(n)))
            .collect();
        let text = without_credentials(&said.join(" "));
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        (!text.is_empty()).then(|| match text.char_indices().nth(MAX_REASON) {
            Some((at, _)) => format!("{}\u{2026}", &text[..at]),
            None => text,
        })
    }
}

/// `Receiving objects:  42% (…)` and its siblings. `None` for anything else.
fn parse_progress(line: &str) -> Option<CloneProgress> {
    let (what, rest) = line.split_once(':')?;
    let step = match what {
        "Receiving objects" => CloneStep::Downloading,
        "Resolving deltas" => CloneStep::Unpacking,
        "Updating files" | "Checking out files" => CloneStep::Writing,
        _ => return None,
    };
    let percent = rest.split_once('%')?.0.trim().parse::<u8>().ok()?;
    Some(CloneProgress {
        step,
        percent: Some(percent.min(100)),
    })
}

/// Drop `user:password@` from every URL in `text`. An `insteadOf` in the
/// user's configuration can put a token in the address Git names.
pub(crate) fn without_credentials(text: &str) -> String {
    let mut parts = text.split("://");
    let mut clean = parts.next().unwrap_or_default().to_string();
    for part in parts {
        clean.push_str("://");
        let end = part
            .find(|c: char| c == '/' || c == '\'' || c.is_whitespace())
            .unwrap_or(part.len());
        let (authority, rest) = part.split_at(end);
        clean.push_str(authority.rsplit_once('@').map_or(authority, |(_, h)| h));
        clean.push_str(rest);
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: CloneLimits = CloneLimits {
        protocols: "file",
        silence: Duration::from_secs(60),
    };

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .expect("spawn git");
        assert!(out.status.success(), "git {args:?}");
    }

    #[test]
    fn it_clones_and_reports_progress() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir(&source).unwrap();
        git(&source, &["init", "-q"]);
        std::fs::write(source.join("a.txt"), "hello").unwrap();
        git(&source, &["add", "."]);
        git(&source, &["commit", "-qm", "one"]);

        let dest = dir.path().join("dest");
        let mut seen = Vec::new();
        clone(&format!("file://{}", source.display()), &dest, LOCAL, |p| {
            seen.push(p)
        })
        .expect("clones");
        assert_eq!(
            std::fs::read_to_string(dest.join("a.txt")).unwrap(),
            "hello"
        );
        assert!(
            seen.contains(&CloneProgress {
                step: CloneStep::Downloading,
                percent: Some(100),
            }),
            "{seen:?}"
        );
    }

    #[test]
    fn a_failure_gives_gits_reason() {
        let dir = tempfile::tempdir().unwrap();
        let why = clone(
            &format!("file://{}/missing", dir.path().display()),
            &dir.path().join("dest"),
            LOCAL,
            |_| {},
        )
        .unwrap_err();
        assert!(why.contains("fatal: "), "{why}");
        assert!(why.contains("missing"), "{why}");
        assert!(!why.contains("Cloning into"), "{why}");
    }

    #[test]
    fn a_transport_that_is_not_allowed_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let why = clone(
            &format!("file://{}", dir.path().display()),
            &dir.path().join("dest"),
            CloneLimits::NETWORK,
            |_| {},
        )
        .unwrap_err();
        assert!(why.contains("transport 'file' not allowed"), "{why}");
    }

    /// `ext::` runs any command, which makes it a server that never answers.
    #[test]
    fn a_clone_that_goes_silent_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let why = clone(
            "ext::sleep 60",
            &dir.path().join("dest"),
            CloneLimits {
                protocols: "ext",
                silence: Duration::from_secs(1),
            },
            |_| {},
        )
        .unwrap_err();
        assert!(why.contains("nothing arrived for 1 seconds"), "{why}");
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn progress_is_read_from_lines_git_redraws() {
        let mut lines = Lines::default();
        let mut seen = lines.take(b"Receiving objects:   7% (1/14)\rReceiving obj");
        seen.extend(
            lines.take(b"ects:  42% (6/14), 1.2 MiB | 3 MiB/s\rResolving deltas: 100% (3/3)\n"),
        );
        seen.extend(lines.take(b"remote: Counting objects:  50% (1/2)\r"));
        let at = |step, percent| CloneProgress {
            step,
            percent: Some(percent),
        };
        assert_eq!(
            seen,
            [
                at(CloneStep::Downloading, 7),
                at(CloneStep::Downloading, 42),
                at(CloneStep::Unpacking, 100),
            ]
        );
    }

    #[test]
    fn a_reason_is_one_line_without_credentials() {
        let mut lines = Lines::default();
        lines.take(
            b"Cloning into '/x'...\nfatal: unable to access \
              'https://alice:s3cret@host/org/app/': The requested URL returned error: 403",
        );
        assert_eq!(
            lines.reason().unwrap(),
            "fatal: unable to access 'https://host/org/app/': The requested URL returned error: 403"
        );
        let mut long = Lines::default();
        long.take("é".repeat(MAX_REASON * 2).as_bytes());
        assert_eq!(long.reason().unwrap().chars().count(), MAX_REASON + 1);
        assert_eq!(Lines::default().reason(), None);
    }

    /// A step a newer Allele adds must not break this one's connection.
    #[test]
    fn an_unknown_step_still_decodes() {
        let progress: CloneProgress =
            serde_json::from_str(r#"{"step":"polishing","percent":3}"#).unwrap();
        assert_eq!(progress.step, CloneStep::Starting);
    }
}
