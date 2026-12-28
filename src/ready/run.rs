//! Running a project's `ready` command: never longer than allowed, never
//! waiting for a person, and never keeping more output than fits.

use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// How often to see whether the command has ended.
const LOOK: Duration = Duration::from_millis(50);

/// How long to read on after it ended, for what is still in the pipe. Something
/// it started can hold the pipe open for good.
const REST: Duration = Duration::from_millis(500);

/// The end of the output that is kept.
const KEPT: usize = 256 * 1024;

/// Longest reason passed on.
const MAX_REASON: usize = 300;

pub(super) enum End {
    Exited(ExitStatus),
    TimedOut,
}

pub(super) struct Ran {
    pub end: End,
    /// Both its outputs in the order they came, cut at the front.
    pub output: Vec<u8>,
}

/// Run `command` in `folder`. `Err` is why it could not be run.
pub(super) fn run(
    command: &str,
    folder: &Path,
    env: Vec<(String, String)>,
    limit: Duration,
) -> Result<Ran, String> {
    let could_not = |e: std::io::Error| format!("the check could not be started: {e}");
    let (reader, writer) = std::io::pipe().map_err(could_not)?;
    let mut child = {
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(command)
            .current_dir(folder)
            .envs(env)
            .stdin(Stdio::null())
            .stdout(writer.try_clone().map_err(could_not)?)
            .stderr(writer)
            // Its own group, so stopping it also stops what it started.
            .process_group(0);
        // `cmd` holds this side's copies of the pipe, and goes at the brace.
        cmd.spawn().map_err(could_not)?
    };
    let started = Instant::now();
    let chunks = read_on_a_thread(reader);
    let mut output = Vec::new();
    loop {
        match chunks.recv_timeout(LOOK) {
            Ok(chunk) => keep(&mut output, &chunk),
            Err(RecvTimeoutError::Timeout) => {}
            // It closed its output and still runs.
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(LOOK),
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let until = Instant::now() + REST;
                while let Ok(chunk) =
                    chunks.recv_timeout(until.saturating_duration_since(Instant::now()))
                {
                    keep(&mut output, &chunk);
                }
                return Ok(Ran {
                    end: End::Exited(status),
                    output,
                });
            }
            Ok(None) => {}
            Err(e) => {
                stop(&mut child);
                return Err(format!("the check could not be waited for: {e}"));
            }
        }
        if started.elapsed() >= limit {
            stop(&mut child);
            return Ok(Ran {
                end: End::TimedOut,
                output,
            });
        }
    }
}

/// The channel is short, so a command that floods waits instead of filling
/// memory. The thread ends when nobody listens any more.
fn read_on_a_thread(mut reader: std::io::PipeReader) -> Receiver<Vec<u8>> {
    let (tx, rx) = sync_channel(16);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = reader.read(&mut chunk) {
            if n == 0 || tx.send(chunk[..n].to_vec()).is_err() {
                return;
            }
        }
    });
    rx
}

fn keep(output: &mut Vec<u8>, chunk: &[u8]) {
    output.extend_from_slice(chunk);
    if output.len() > KEPT {
        output.drain(..output.len() - KEPT);
    }
}

fn stop(child: &mut Child) {
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: `child` is not reaped yet, so its id still names the group
        // it leads.
        unsafe { libc::killpg(pid, libc::SIGKILL) };
    }
    let _ = child.wait();
}

impl Ran {
    /// Why this is not "ready", or `None` when it is.
    pub(super) fn problem(&self, limit: Duration) -> Option<String> {
        match &self.end {
            End::TimedOut => Some(format!(
                "the check did not finish within {} seconds",
                limit.as_secs()
            )),
            End::Exited(status) if status.success() => None,
            End::Exited(status) => Some(last_line(&self.output).unwrap_or_else(|| {
                match (status.code(), status.signal()) {
                    (Some(code), _) => format!("the check ended with exit code {code}"),
                    (None, Some(signal)) => format!("the check was stopped by signal {signal}"),
                    (None, None) => "the check failed".to_string(),
                }
            })),
        }
    }
}

/// The last line that says something, fit to be shown and sent: no colours or
/// other control codes, no password from an address, no home folder.
fn last_line(output: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(output);
    let line = text
        .rsplit(['\n', '\r'])
        .map(without_codes)
        .find(|line| !line.is_empty())?;
    let mut line = crate::git::clone::without_credentials(&line);
    if let Some(home) = dirs::home_dir().filter(|h| h.parent().is_some()) {
        line = line.replace(&*home.to_string_lossy(), "~");
    }
    Some(match line.char_indices().nth(MAX_REASON) {
        Some((at, _)) => format!("{}\u{2026}", &line[..at]),
        None => line,
    })
}

/// `line` without ANSI escape sequences and control characters.
fn without_codes(line: &str) -> String {
    let mut clean = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if !c.is_control() {
                clean.push(c);
            }
            continue;
        }
        match chars.next() {
            // CSI: up to its final byte.
            Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
            // OSC (a title, a link): up to BEL or ESC \.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            // The other sequences are one character, some after a prefix.
            Some('(' | ')' | '#' | '%') => {
                chars.next();
            }
            _ => {}
        }
    }
    clean.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_is_the_last_line_that_says_something() {
        let line = |s: &str| last_line(s.as_bytes());
        assert_eq!(line("one\ntwo\n\n  \n").as_deref(), Some("two"));
        assert_eq!(line("10%\r50%\rno .env").as_deref(), Some("no .env"));
        assert_eq!(line(" \n\u{1b}[0m\n"), None);
        assert_eq!(line(""), None);
    }

    #[test]
    fn a_reason_has_no_codes_no_password_and_no_home() {
        let line = |s: &str| last_line(s.as_bytes()).expect("a line");
        assert_eq!(line("\u{1b}[1;31mNo database\u{1b}[0m\u{7}"), "No database");
        let link = "\u{1b}]8;;https://x.test\u{1b}\\docs\u{1b}]8;;\u{7} say so";
        assert_eq!(line(link), "docs say so");
        assert_eq!(
            line("can't reach postgres://app:s3cret@db.test/app"),
            "can't reach postgres://db.test/app"
        );
        let home = dirs::home_dir().expect("a home");
        assert_eq!(line(&format!("{}/app/.env", home.display())), "~/app/.env");
        assert_eq!(line(&"é".repeat(400)).chars().count(), MAX_REASON + 1);
    }

    #[test]
    fn only_the_end_of_the_output_is_kept() {
        let mut output = Vec::new();
        for i in 0..100u8 {
            keep(&mut output, &[i; 8192]);
        }
        assert_eq!(output.len(), KEPT);
        assert_eq!(output.last(), Some(&99));
    }
}
