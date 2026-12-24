//! The environment Allele hands to everything it starts (DEV-16, DEV-424,
//! DEV-1538).
//!
//! Launched from Finder/Dock/Spotlight, Allele inherits launchd's minimal GUI
//! environment, so every session, and everything a session spawns, would lack
//! whatever the user's rc files export. The fix is the one VS Code and Zed
//! use: ask the user's login shell once at startup and adopt the answer
//! process-wide before anything spawns. From then on every child inherits it.
//!
//! Layers, each overriding the one before:
//!
//! 1. what Allele was started with;
//! 2. the login shell's environment (`shell_env` in `settings.json`);
//! 3. the files in `env_files`, in order;
//! 4. the project's `env` and `path_prepend` (`config::ProjectEnv`);
//! 5. what the terminal and the agent adapter set (`terminal::pty_terminal`).
//!
//! This module owns 1 to 3. They are read once, at launch.
//!
//! **Values are secrets.** Nothing here may put one in a log line or an error,
//! and that includes a panic: `std::env::set_var` prints the value when it
//! panics, so everything is checked by [`is_settable`] first.
//!
//! # Telling the launch styles apart
//!
//! launchd's PATH is not the bare `/usr/bin:/bin:/usr/sbin:/sbin` you might
//! expect — `path_helper` builds it from `/etc/paths` and `/etc/paths.d/*`,
//! and `/usr/local/bin` is line 1 of stock `/etc/paths`. So the presence of
//! any particular system directory says nothing about how we were launched. An
//! entry `path_helper` could never have produced can only come from a shell rc.
//!
//! That alone is not enough for the whole environment. An in-app update
//! reopens Allele through a helper that inherits the *old* process's
//! environment, enriched PATH included, and `launchctl setenv PATH` does the
//! same for every GUI app. Neither has a `TERM`, and every terminal sets one,
//! so a missing `TERM` also means "not from a terminal".

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

type Env = BTreeMap<OsString, OsString>;

/// How long the login shell and the env files, read side by side, may take
/// before Allele starts without them.
const LOAD_TIMEOUT: Duration = Duration::from_secs(3);

/// Most output the login shell may produce. The kernel refuses to start a
/// process with more than 1 MB of environment, so this is only ever a runaway
/// rc file.
const MAX_OUTPUT: usize = 16 * 1024 * 1024;

/// `shell_env` in `settings.json`: how much to take from the login shell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellEnvMode {
    /// Every variable the login shell exports.
    #[default]
    Login,
    /// Only PATH, and only when the inherited one is launchd's (DEV-16).
    PathOnly,
    /// Nothing; the login shell is not run.
    Off,
}

/// The files `path_helper` reads to assemble a stock macOS PATH.
const PATH_HELPER_FILE: &str = "/etc/paths";
const PATH_HELPER_DIR: &str = "/etc/paths.d";

/// Stock `/etc/paths` contents, used only when the real files are unreadable.
/// Deliberately generous: over-listing risks one needless probe, while
/// under-listing would misread a launchd PATH as a terminal one.
const FALLBACK_STOCK_DIRS: &[&str] = &[
    "/usr/local/bin",
    "/System/Cryptexes/App/usr/bin",
    "/usr/bin",
    "/bin",
    "/usr/sbin",
    "/sbin",
    "/Library/Apple/usr/bin",
];

/// Collect the newline-separated directories in a `path_helper` config file.
fn absorb_path_file(contents: &str, dirs: &mut BTreeSet<String>) {
    dirs.extend(
        contents
            .lines()
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned),
    );
}

/// Every directory macOS supplies on its own — the union of `/etc/paths` and
/// `/etc/paths.d/*`, which is exactly what launchd hands a GUI app.
fn stock_system_dirs() -> BTreeSet<String> {
    let mut dirs = BTreeSet::new();

    if let Ok(contents) = std::fs::read_to_string(PATH_HELPER_FILE) {
        absorb_path_file(&contents, &mut dirs);
    }
    if let Ok(entries) = std::fs::read_dir(PATH_HELPER_DIR) {
        for entry in entries.flatten() {
            if let Ok(contents) = std::fs::read_to_string(entry.path()) {
                absorb_path_file(&contents, &mut dirs);
            }
        }
    }

    if dirs.is_empty() {
        warn!("could not read {PATH_HELPER_FILE}; using the built-in stock PATH list");
        dirs.extend(FALLBACK_STOCK_DIRS.iter().map(|dir| (*dir).to_owned()));
    }
    dirs
}

/// True when every entry on `path` is a directory macOS itself supplies, so
/// nothing on it came from a shell rc. Entries are matched whole:
/// `/usr/bin-extra` is not `/usr/bin`. An empty PATH counts as bare.
fn is_stock_only(path: &str, stock: &BTreeSet<String>) -> bool {
    path.split(':')
        .filter(|entry| !entry.is_empty())
        .all(|entry| stock.contains(entry))
}

/// True when PATH looks like launchd's GUI default rather than a shell's.
fn looks_launchd_bare(path: &str) -> bool {
    is_stock_only(path, &stock_system_dirs())
}

/// Variables that say which Claude Code session a process belongs to.
const CLAUDE_SESSION_VARS: &[&str] = &[
    "AI_AGENT",
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "CLAUDE_PROJECT_DIR",
];

/// Variables that describe one shell or one terminal, not the user's setup.
/// The probe has neither, so its answers would be wrong everywhere else.
const TERMINAL_VARS: &[&str] = &[
    "COLUMNS",
    "GPG_TTY",
    "LINES",
    "OLDPWD",
    "PWD",
    "SHLVL",
    "TERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "TERM_SESSION_ID",
    "TTY",
    "_",
];

/// True for a variable neither the shell nor an env file may set.
///
/// `ALLELE_*` says which instance this is (`paths::HOME_ENV`), and `HOME` is
/// what every path is compared with after the data root was already chosen, so
/// a different answer now would leave the app and its children disagreeing.
fn is_reserved(name: &OsStr) -> bool {
    name.as_bytes().starts_with(b"ALLELE_")
        || name == "HOME"
        || TERMINAL_VARS.iter().any(|v| name == *v)
        || CLAUDE_SESSION_VARS.iter().any(|v| name == *v)
}

/// True when `std::env::set_var` accepts the pair. It panics otherwise, with
/// the value in the message.
fn is_settable(name: &OsStr, value: &OsStr) -> bool {
    let name = name.as_bytes();
    !name.is_empty()
        && !name.contains(&b'=')
        && !name.contains(&0)
        && !value.as_bytes().contains(&0)
}

/// The names of an outer Claude Code session's variables in `env`.
///
/// Allele started from inside a session (an agent testing a build) inherits
/// that session's identity, and every agent it opened would claim it. When a
/// session is there, every `CLAUDE_CODE_*` goes, because the list of what
/// Claude Code sets grows with its releases. Without one they are the user's
/// own configuration and stay.
///
/// `TERM` goes with them. It is that session's, and one agent's environment is
/// not the user's: without it Allele reads the login shell, now and when an
/// update reopens it.
fn outer_session_vars(env: &Env) -> Vec<OsString> {
    let nested = ["CLAUDECODE", "CLAUDE_CODE_SESSION_ID"]
        .iter()
        .any(|v| env.contains_key(OsStr::new(v)));
    if !nested {
        return Vec::new();
    }
    env.keys()
        .filter(|name| {
            *name == "TERM"
                || name.as_bytes().starts_with(b"CLAUDE_CODE_")
                || CLAUDE_SESSION_VARS.iter().any(|v| *name == v)
        })
        .cloned()
        .collect()
}

// ── Layer 2: the login shell ──────────────────────────────────────

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| i + from)
}

/// Run `shell` as an interactive login shell with exactly `env`, and return
/// the environment it ends up with. Takes at most `timeout`. An error never
/// carries any of the shell's output.
fn probe_login_shell(shell: &OsStr, env: &Env, timeout: Duration) -> Result<Env, String> {
    // rc files print banners, and `env -0` alone cannot be told from one.
    let mark = format!("allele-env-{}", uuid::Uuid::new_v4());
    let script =
        format!("command printf '%s' '{mark}'; /usr/bin/env -0; command printf '%s' '{mark}'");
    let mut command = Command::new(shell);
    command
        // -i so ~/.zshrc-style rc files run, -l for the login profile
        // chain (path_helper lives there on macOS).
        .args(["-ilc", &script])
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches no memory. A session of
    // its own keeps an interactive shell away from the terminal Allele may
    // have been started from, and makes the shell a group leader, so a timeout
    // can stop what the rc file started too.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("{} did not start: {e}", shell.to_string_lossy()))?;

    let result = match child.stdout.take() {
        Some(stdout) => read_marked(stdout, mark.as_bytes(), timeout),
        None => Err("its output could not be read".to_string()),
    };
    if result.is_err() {
        // SAFETY: the child has not been waited on, so its pid, which is also
        // its group's id, cannot have been reused.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
    }
    // Never waited for here: a shell can print everything and then hang in a
    // logout hook.
    crate::proc::reap(child);

    let env = parse_env(&result?);
    if env.get(OsStr::new("PATH")).is_none_or(|p| p.is_empty()) {
        return Err("it reported no PATH".to_string());
    }
    Ok(env)
}

/// Read `stdout` up to the second `mark` and return what lies between the two.
///
/// Stops at the mark, not at the end of the pipe: a background process an rc
/// file started can hold the pipe open for as long as it lives.
fn read_marked(
    mut stdout: std::process::ChildStdout,
    mark: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    use std::io::Read;

    let deadline = Instant::now() + timeout;
    let mut out: Vec<u8> = Vec::new();
    let mut start: Option<usize> = None;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("it took longer than {timeout:?}"));
        }
        let mut fd = libc::pollfd {
            fd: stdout.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, for the length of the call.
        let ready = unsafe { libc::poll(&mut fd, 1, left.as_millis().max(1) as libc::c_int) };
        if ready < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("waiting for it failed: {e}"));
        }
        if ready == 0 {
            continue;
        }
        let n = match stdout.read(&mut chunk) {
            Ok(0) => return Err("it ended before reporting its environment".to_string()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("reading from it failed: {e}")),
        };
        // A mark can straddle two reads.
        let rescan = out.len().saturating_sub(mark.len());
        out.extend_from_slice(&chunk[..n]);
        if start.is_none() {
            start = find(&out, mark, rescan).map(|i| i + mark.len());
        }
        if let Some(start) = start {
            if let Some(end) = find(&out, mark, rescan.max(start)) {
                return Ok(out[start..end].to_vec());
            }
        }
        if out.len() > MAX_OUTPUT {
            return Err("it printed too much".to_string());
        }
    }
}

/// Parse `env -0` output.
fn parse_env(bytes: &[u8]) -> Env {
    bytes
        .split(|b| *b == 0)
        .filter_map(|entry| {
            let eq = entry.iter().position(|b| *b == b'=')?;
            Some((
                OsString::from_vec(entry[..eq].to_vec()),
                OsString::from_vec(entry[eq + 1..].to_vec()),
            ))
        })
        .collect()
}

/// `path` with every repeated entry dropped but its first. The search order is
/// unchanged. An rc file that prepends to a PATH which already went through it
/// (see the module docs on updates) lists its directories twice.
fn dedupe_path(path: &OsStr) -> OsString {
    let mut seen = HashSet::new();
    let entries: Vec<&[u8]> = path
        .as_bytes()
        .split(|b| *b == b':')
        .filter(|entry| seen.insert(*entry))
        .collect();
    OsString::from_vec(entries.join(&b':'))
}

/// What layer 2 changes in `inherited`.
fn login_shell_layer(mode: ShellEnvMode, inherited: &Env, timeout: Duration) -> Env {
    let path = inherited.get(OsStr::new("PATH"));
    let bare_path = looks_launchd_bare(&path.map(|p| p.to_string_lossy()).unwrap_or_default());
    let from_terminal = inherited.contains_key(OsStr::new("TERM"));
    // A terminal start keeps what the user set there. Only a PATH no shell has
    // touched is replaced, as DEV-16 always did.
    let (wanted, path_only) = match mode {
        ShellEnvMode::Off => (false, false),
        ShellEnvMode::Login if !from_terminal => (true, false),
        ShellEnvMode::Login | ShellEnvMode::PathOnly => (bare_path, true),
    };
    if !wanted {
        info!(
            "login shell not read: {}",
            if mode == ShellEnvMode::Off {
                "shell_env is off"
            } else {
                "Allele already has a shell's environment"
            }
        );
        return Env::new();
    }

    let shell = inherited
        .get(OsStr::new("SHELL"))
        .cloned()
        .unwrap_or_else(|| "/bin/zsh".into());
    let started = Instant::now();
    let mut reported = match probe_login_shell(&shell, inherited, timeout) {
        Ok(env) => env,
        Err(why) => {
            warn!(
                "the login shell's environment was not loaded: {why}. Sessions get only what \
                 Allele was started with, so tools and keys set in shell startup files will be \
                 missing. Fix the startup files, or see `shell_env` and `env_files` in \
                 settings.json, then restart Allele"
            );
            return Env::new();
        }
    };
    if path_only {
        reported.retain(|name, _| name == "PATH");
    } else if let Some(path) = reported.get_mut(OsStr::new("PATH")) {
        *path = dedupe_path(path);
    }
    reported.retain(|name, value| {
        !is_reserved(name) && is_settable(name, value) && inherited.get(name) != Some(value)
    });
    info!(
        "login shell read in {:?}: {} variables added or changed",
        started.elapsed(),
        reported.len()
    );
    debug!("from the login shell: {}", names(&reported));
    reported
}

fn names(env: &Env) -> String {
    env.keys()
        .map(|name| name.to_string_lossy())
        .collect::<Vec<_>>()
        .join(", ")
}

// ── Layer 3: env files ────────────────────────────────────────────

/// Parse an env file: `NAME=value` lines, each optionally after `export`.
///
/// Quotes, backslashes and comments work as in a shell, and a quoted value may
/// span lines. Nothing is run or expanded: a value that needs that is refused
/// rather than passed on as its literal text.
///
/// Reading stops at the first line that is refused. What follows may be the
/// rest of a multi-line secret, and a line of base64 ending in `=` reads as a
/// variable named after it. For the same reason a problem is reported by line
/// number, never by name.
fn parse_env_file(text: &str) -> (Env, Vec<String>) {
    let mut vars = Env::new();
    let mut problems = Vec::new();
    let mut rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    while !rest.is_empty() {
        let line_no = text[..text.len() - rest.len()].matches('\n').count() + 1;
        let line = rest.split('\n').next().unwrap_or_default();
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            rest = &rest[(line.len() + 1).min(rest.len())..];
            continue;
        }
        match parse_assignment(rest) {
            Ok((name, value, after)) => {
                rest = after;
                let (name, value) = (OsString::from(name), OsString::from(value));
                if is_reserved(&name) {
                    problems.push(format!(
                        "line {line_no}: this variable cannot be set from a file; ignored"
                    ));
                } else if is_settable(&name, &value) {
                    vars.insert(name, value);
                } else {
                    problems.push(format!("line {line_no}: the value holds a NUL; ignored"));
                }
            }
            Err(why) => {
                problems.push(format!(
                    "line {line_no}: {why}. This line and everything after it were not read"
                ));
                break;
            }
        }
    }
    (vars, problems)
}

/// Parse one assignment at the start of `text`, returning what follows it.
fn parse_assignment(text: &str) -> Result<(String, String, &str), &'static str> {
    const NOT_ONE: &str = "not a NAME=value line";
    let line = text.split('\n').next().unwrap_or_default();
    let eq = line.find('=').ok_or(NOT_ONE)?;
    let name = line[..eq].trim();
    let name = name
        .strip_prefix("export")
        .filter(|n| n.starts_with([' ', '\t']))
        .unwrap_or(name)
        .trim();
    let valid = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        return Err(NOT_ONE);
    }
    const EXPANSION: &str =
        "shell expansion is not supported; put the value in single quotes to use it as written";

    let body = text[eq + 1..].trim_start_matches([' ', '\t']);
    if body.starts_with('~') {
        return Err(EXPANSION);
    }
    let expands = |next: Option<&char>| {
        next.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '{' | '('))
    };
    let mut value = String::new();
    let mut quote: Option<char> = None;
    let mut chars = body.chars().peekable();
    let mut used = 0;
    while let Some(&c) = chars.peek() {
        if quote.is_none() && matches!(c, ' ' | '\t' | '\r' | '\n') {
            break;
        }
        chars.next();
        used += c.len_utf8();
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => value.push(c),
            (None, '\'' | '"') => quote = Some(c),
            (_, '\\') => {
                let Some(next) = chars.next() else {
                    return Err("ends in a backslash");
                };
                used += next.len_utf8();
                match (quote, next) {
                    (_, '\n') => {}
                    (Some(_), '"' | '\\' | '$' | '`') | (None, _) => value.push(next),
                    (Some(_), _) => value.extend(['\\', next]),
                }
            }
            (_, '`') => return Err(EXPANSION),
            (_, '$') if expands(chars.peek()) => return Err(EXPANSION),
            (None, ';') => return Err("one assignment per line; quote a value containing `;`"),
            _ => value.push(c),
        }
    }
    if quote.is_some() {
        return Err("a quote is never closed");
    }
    let after = &body[used..];
    let tail = after.split('\n').next().unwrap_or_default();
    if !(tail.trim().is_empty() || tail.trim_start().starts_with('#')) {
        return Err("text after the value; quote a value containing spaces");
    }
    let after = &after[(tail.len() + 1).min(after.len())..];
    Ok((name.to_string(), value, after))
}

/// `~/…` against the user's real home, else an absolute path as it is.
fn env_file_path(entry: &str, home: Option<&Path>) -> Result<PathBuf, &'static str> {
    let entry = entry.trim();
    if let Some(rest) = entry.strip_prefix("~/") {
        return home
            .map(|h| h.join(rest))
            .ok_or("there is no home directory");
    }
    let path = PathBuf::from(entry);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err("the path must start with / or ~/")
    }
}

/// Largest env file read. Far more than a process could be started with.
const MAX_ENV_FILE: u64 = 1024 * 1024;

fn read_env_file(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    // Opening a named pipe waits for a writer, possibly forever.
    if !meta.is_file() {
        return Err("not a regular file".to_string());
    }
    if meta.len() > MAX_ENV_FILE {
        return Err("larger than 1 MB".to_string());
    }
    std::fs::read_to_string(path).map_err(|e| e.to_string())
}

/// An env file being read on a thread of its own.
struct PendingFile {
    entry: String,
    text: mpsc::Receiver<Result<String, String>>,
}

/// Start reading the files in `entries`. A network drive that does not answer,
/// or a file a cloud service has yet to download, can block a read for as long
/// as it likes, so none happens on the calling thread.
fn start_env_files(
    entries: &[String],
    home: Option<&Path>,
    read: fn(&Path) -> Result<String, String>,
) -> Vec<PendingFile> {
    let mut pending = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let path = match env_file_path(entry, home) {
            Ok(path) => path,
            Err(why) => {
                // Not quoted back: it may be a NAME=value pasted here by mistake.
                warn!("env_files entry {} skipped: {why}", i + 1);
                continue;
            }
        };
        let (tx, text) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("env-file".to_string())
            .spawn(move || {
                let _ = tx.send(read(&path));
            });
        if let Err(e) = started {
            warn!("env file {entry} skipped: {e}");
            continue;
        }
        pending.push(PendingFile {
            entry: entry.clone(),
            text,
        });
    }
    pending
}

/// What the `pending` files set, a later one overriding an earlier one. A file
/// that cannot be used, or is not read by `deadline`, is logged and skipped.
fn env_files_layer(pending: Vec<PendingFile>, deadline: Instant) -> Env {
    let mut out = Env::new();
    for PendingFile { entry, text } in pending {
        let left = deadline.saturating_duration_since(Instant::now());
        let text = text
            .recv_timeout(left)
            .unwrap_or_else(|_| Err("it could not be read in time".to_string()));
        let text = match text {
            Ok(text) => text,
            Err(why) => {
                warn!("env file {entry} skipped: {why}");
                continue;
            }
        };
        let (mut vars, problems) = parse_env_file(&text);
        for problem in problems {
            warn!("env file {entry}, {problem}");
        }
        info!("env file {entry}: {} variables", vars.len());
        out.append(&mut vars);
    }
    out
}

// ── Applying it ───────────────────────────────────────────────────

/// What layers 2 and 3 change in `inherited`.
fn resolve(
    inherited: &Env,
    mode: ShellEnvMode,
    env_files: &[String],
    home: Option<&Path>,
    timeout: Duration,
) -> Env {
    let deadline = Instant::now() + timeout;
    // Started before the shell, so a shell that uses up the time does not cost
    // the files too: they are the way round a slow one.
    let files = start_env_files(env_files, home, read_env_file);
    let mut changes = login_shell_layer(mode, inherited, timeout);
    changes.append(&mut env_files_layer(files, deadline));
    changes
}

static LAUNCH_ENV: OnceLock<Env> = OnceLock::new();

/// Load the environment into this process. Call once from `main`, before
/// anything spawns (PTYs, git checks, agent detection) and before any window
/// opens: it can take as long as [`LOAD_TIMEOUT`].
pub fn load(mode: ShellEnvMode, env_files: &[String]) {
    let mut inherited: Env = std::env::vars_os().collect();
    let outer = outer_session_vars(&inherited);
    if !outer.is_empty() {
        info!(
            "started from inside a Claude Code session; dropping {} of its variables",
            outer.len()
        );
    }
    for name in outer {
        std::env::remove_var(&name);
        inherited.remove(&name);
    }

    let changes = resolve(
        &inherited,
        mode,
        env_files,
        dirs::home_dir().as_deref(),
        LOAD_TIMEOUT,
    );
    let _ = LAUNCH_ENV.set(inherited);
    for (name, value) in changes {
        std::env::set_var(name, value);
    }
}

/// Give `command`, which reopens Allele, the environment this process was
/// launched with. The reopened app reads layers 2 and 3 afresh; handing it
/// this process's would keep variables the user has since removed.
pub(crate) fn as_launched(command: &mut Command) {
    if let Some(env) = LAUNCH_ENV.get() {
        command.env_clear().envs(env);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stock() -> BTreeSet<String> {
        FALLBACK_STOCK_DIRS
            .iter()
            .map(|dir| (*dir).to_owned())
            .collect()
    }

    #[test]
    fn bare_launchd_path_is_detected() {
        assert!(is_stock_only("/usr/bin:/bin:/usr/sbin:/sbin", &stock()));
        assert!(is_stock_only("", &stock()));
    }

    #[test]
    fn stock_usr_local_bin_is_not_a_terminal_marker() {
        // The DEV-424 regression: /usr/local/bin is line 1 of stock
        // /etc/paths, so launchd hands it to every GUI app. A PATH built
        // only from stock directories is bare no matter how long it looks.
        assert!(is_stock_only(
            "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
            &stock()
        ));
    }

    #[test]
    fn terminal_paths_are_left_alone() {
        // Anything path_helper could not have produced means a shell rc ran.
        assert!(!is_stock_only(
            "/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin",
            &stock()
        ));
        assert!(!is_stock_only(
            "/usr/local/bin:/Users/someone/.cargo/bin:/usr/bin:/bin",
            &stock()
        ));
    }

    #[test]
    fn stock_dirs_match_whole_entries() {
        // A near-miss like /usr/bin-extra is user-supplied, not stock.
        assert!(!is_stock_only("/usr/bin-extra:/usr/bin:/bin", &stock()));
    }

    #[test]
    fn path_files_parse_into_directories() {
        let mut dirs = BTreeSet::new();
        absorb_path_file("/usr/local/bin\n\n  /usr/bin  \n", &mut dirs);
        assert_eq!(dirs.len(), 2);
        assert!(dirs.contains("/usr/local/bin"));
        assert!(dirs.contains("/usr/bin"));
    }

    #[test]
    fn stock_dirs_include_the_system_defaults() {
        // Reads the real /etc/paths on macOS; falls back if unreadable.
        let dirs = stock_system_dirs();
        assert!(dirs.contains("/usr/bin"));
        assert!(dirs.contains("/usr/local/bin"));
    }

    #[test]
    fn a_path_of_only_real_stock_dirs_is_bare() {
        // End-to-end over this machine's actual /etc/paths + /etc/paths.d:
        // reassembling PATH from nothing but those directories must read as
        // launchd-bare, which is what a Finder launch actually hands us.
        let dirs = stock_system_dirs();
        let path = dirs.iter().cloned().collect::<Vec<_>>().join(":");
        assert!(looks_launchd_bare(&path));
    }

    // ── The login shell, run for real against made-up homes ───────────

    /// Long enough for a loaded machine; the timeout tests pass their own.
    const PATIENT: Duration = Duration::from_secs(30);
    const STOCK_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
    const AGENT_PATH: &str = "/agent/bin:/usr/bin:/bin";
    /// Set by [`run_alone`]'s caller for a test that must not run by hand.
    const CHILD_ENV: &str = "TEST_SHELL_ENV_CHILD";

    /// Run the ignored test `name` of this module alone, in a copy of the test
    /// binary started with `env`.
    fn run_alone(name: &str, env: &Env) {
        let module = module_path!();
        let module = module.split_once("::").map_or(module, |(_, rest)| rest);
        let out = Command::new(std::env::current_exe().expect("test binary path"))
            .args([
                &format!("{module}::{name}"),
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .envs(env)
            .output()
            .expect("re-run the test binary");
        let stdout = String::from_utf8_lossy(&out.stdout);
        // A filter that matched nothing also exits 0; make sure it ran.
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs.iter().map(|(k, v)| (k.into(), v.into())).collect()
    }

    fn get<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
        env.get(OsStr::new(name)).and_then(|v| v.to_str())
    }

    /// A home whose `rc` file holds `text`, and what launchd would hand an app
    /// started by its owner.
    fn home(shell: &str, rc: &str, text: &str) -> (tempfile::TempDir, Env) {
        let dir = tempfile::tempdir().expect("temp home");
        std::fs::write(dir.path().join(rc), text).expect("write rc file");
        let inherited = env(&[
            ("HOME", dir.path().to_str().expect("utf-8 temp path")),
            ("PATH", STOCK_PATH),
            ("SHELL", shell),
        ]);
        (dir, inherited)
    }

    fn zsh_home(zshrc: &str) -> (tempfile::TempDir, Env) {
        home("/bin/zsh", ".zshrc", zshrc)
    }

    fn login(inherited: &Env) -> Env {
        login_shell_layer(ShellEnvMode::Login, inherited, PATIENT)
    }

    #[test]
    fn everything_the_rc_file_exports_is_loaded() {
        let (_home, inherited) = zsh_home(
            "echo a banner\n\
             export MADE_UP_TOKEN='two\nlines = here'\n\
             export PATH=\"/made/up/bin:$PATH\"\n\
             NOT_EXPORTED=1\n",
        );
        let got = login(&inherited);
        assert_eq!(get(&got, "MADE_UP_TOKEN"), Some("two\nlines = here"));
        assert!(get(&got, "PATH").is_some_and(|p| p.starts_with("/made/up/bin:")));
        assert_eq!(get(&got, "NOT_EXPORTED"), None);
    }

    #[test]
    fn bash_is_read_too() {
        let (_home, inherited) = home("/bin/bash", ".bash_profile", "export MADE_UP=yes\n");
        assert_eq!(get(&login(&inherited), "MADE_UP"), Some("yes"));
    }

    #[test]
    fn an_environment_larger_than_a_pipe_buffer_is_read() {
        let (_home, inherited) =
            zsh_home("export BIG=\"$(/usr/bin/head -c 200000 /dev/zero | /usr/bin/tr '\\0' x)\"\n");
        assert_eq!(get(&login(&inherited), "BIG").map(str::len), Some(200_000));
    }

    #[test]
    fn a_background_process_holding_the_pipe_does_not_hold_up_the_launch() {
        let (_home, inherited) = zsh_home("/bin/sleep 20 &!\nexport MADE_UP=yes\n");
        let started = Instant::now();
        assert_eq!(get(&login(&inherited), "MADE_UP"), Some("yes"));
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn a_hung_rc_file_costs_the_timeout_and_is_stopped() {
        let (home, inherited) =
            zsh_home("export MADE_UP=yes\necho $$ > \"$HOME/pid\"\n/bin/sleep 60\n");
        let started = Instant::now();
        let got = login_shell_layer(ShellEnvMode::Login, &inherited, Duration::from_secs(3));
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(got.is_empty(), "a half-read environment is not used");

        let pid: libc::pid_t = std::fs::read_to_string(home.path().join("pid"))
            .expect("the rc file ran")
            .trim()
            .parse()
            .expect("a pid");
        // Signal 0 to the group: gone only once the shell and its `sleep` are.
        let deadline = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::kill(-pid, 0) } == 0 {
            assert!(Instant::now() < deadline, "the hung shell was left running");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_shell_that_fails_or_does_not_exist_changes_nothing() {
        let (_home, inherited) = zsh_home("exit 1\n");
        assert!(login(&inherited).is_empty());
        let (_home, inherited) = home("/nonexistent/shell", ".zshrc", "");
        assert!(login(&inherited).is_empty());
    }

    #[test]
    fn what_belongs_to_allele_a_session_or_a_terminal_is_not_taken() {
        let (_home, inherited) = zsh_home(
            "export ALLELE_HOME=/elsewhere CLAUDE_CODE_SESSION_ID=x CLAUDECODE=1 \
             TERM=dumb GPG_TTY=x CLAUDE_CODE_USE_BEDROCK=1\n\
             export HOME=/elsewhere\n",
        );
        let got = login(&inherited);
        // The user's own Claude Code configuration is theirs to export.
        assert_eq!(get(&got, "CLAUDE_CODE_USE_BEDROCK"), Some("1"));
        let reserved: Vec<_> = got.keys().filter(|name| is_reserved(name)).collect();
        assert!(reserved.is_empty(), "{reserved:?}");
    }

    #[test]
    fn off_and_path_only_take_no_more_than_they_say() {
        let rc = "touch \"$HOME/ran\"\nexport MADE_UP=yes PATH=\"/made/up/bin:$PATH\"\n";
        let (home, mut inherited) = zsh_home(rc);
        let ran = home.path().join("ran");
        let layer = |mode, env: &Env| login_shell_layer(mode, env, PATIENT);

        assert!(layer(ShellEnvMode::Off, &inherited).is_empty());
        assert!(!ran.exists(), "off must not run the shell");

        let got = layer(ShellEnvMode::PathOnly, &inherited);
        assert_eq!(names(&got), "PATH");
        std::fs::remove_file(&ran).expect("the shell ran");

        // DEV-16 looks at nothing but PATH.
        inherited.insert("PATH".into(), "/made/up/bin:/usr/bin:/bin".into());
        assert!(layer(ShellEnvMode::PathOnly, &inherited).is_empty());
        assert!(!ran.exists());
    }

    #[test]
    fn a_terminal_launch_is_left_alone_and_an_update_relaunch_is_not() {
        let (home, mut inherited) =
            zsh_home("touch \"$HOME/ran\"\nexport MADE_UP=new PATH=\"/made/up/bin:$PATH\"\n");
        inherited.insert("PATH".into(), "/made/up/bin:/usr/bin:/bin".into());
        inherited.insert("MADE_UP".into(), "old".into());

        // Reopened by the updater: a shell's PATH, but no terminal.
        let got = login(&inherited);
        assert_eq!(get(&got, "MADE_UP"), Some("new"));
        let path = get(&got, "PATH")
            .or(get(&inherited, "PATH"))
            .unwrap_or_default();
        assert_eq!(path.matches("/made/up/bin").count(), 1, "{path}");
        std::fs::remove_file(home.path().join("ran")).expect("the shell ran");

        inherited.insert("TERM".into(), "xterm-256color".into());
        assert!(login(&inherited).is_empty());
        assert!(!home.path().join("ran").exists());

        // A terminal whose shell added nothing to PATH: that alone is filled in.
        inherited.insert("PATH".into(), STOCK_PATH.into());
        assert_eq!(names(&login(&inherited)), "PATH");
    }

    #[test]
    fn dedupe_keeps_the_first_of_each_entry_in_order() {
        assert_eq!(dedupe_path(OsStr::new("/a:/b:/a:/c:/b")), "/a:/b:/c");
    }

    #[test]
    fn an_outer_session_is_dropped_and_a_users_own_settings_are_not() {
        let own = env(&[("CLAUDE_CODE_USE_BEDROCK", "1"), ("PATH", "/bin")]);
        assert!(outer_session_vars(&own).is_empty());

        let nested = env(&[
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_SESSION_ID", "x"),
            ("CLAUDE_CODE_SOMETHING_NEW", "x"),
            ("CLAUDE_PROJECT_DIR", "/x"),
            ("CLAUDE_CONFIG_DIR", "/x"),
            ("PATH", "/bin"),
            ("TERM", "xterm"),
        ]);
        assert_eq!(
            outer_session_vars(&nested),
            [
                "CLAUDECODE",
                "CLAUDE_CODE_SESSION_ID",
                "CLAUDE_CODE_SOMETHING_NEW",
                "CLAUDE_PROJECT_DIR",
                "TERM"
            ]
        );
    }

    #[test]
    fn a_pair_that_would_panic_is_never_set() {
        for (name, value) in [("", "x"), ("A=B", "x"), ("A\0", "x"), ("A", "x\0")] {
            assert!(!is_settable(OsStr::new(name), OsStr::new(value)));
        }
        assert!(is_settable(OsStr::new("A"), OsStr::new("")));
    }

    // ── Env files ─────────────────────────────────────────────────────

    #[test]
    fn env_file_values_read_as_a_shell_would_read_them() {
        let text = concat!(
            "# a comment\n",
            "\n",
            "A=plain\r\n",
            "export B='single $HOME `x` \\n'  # comment\n",
            "\texport\tC=\"double \\\"quoted\\\" \\$HOME \\n\"\n",
            "D=http://example.test/?a=1&b=#c\n",
            "E=\n",
            "F='two\n",
            "lines'\n",
            "G=a\\ b'c'\"d\"\n",
            "H=cost$\n",
            "I = spaced\n",
            "A=again",
        );
        let (vars, problems) = parse_env_file(text);
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(
            vars,
            env(&[
                ("A", "again"),
                ("B", "single $HOME `x` \\n"),
                ("C", "double \"quoted\" $HOME \\n"),
                ("D", "http://example.test/?a=1&b=#c"),
                ("E", ""),
                ("F", "two\nlines"),
                ("G", "a bcd"),
                ("H", "cost$"),
                ("I", "spaced"),
            ])
        );
    }

    #[test]
    fn a_line_that_cannot_be_honoured_is_refused_by_number_and_ends_the_file() {
        for bad in [
            "BAD=$SECRET",
            "BAD=\"x${SECRET}\"",
            "BAD=$(SECRET)",
            "BAD=`SECRET`",
            "BAD=~/SECRET",
            "BAD=two SECRET",
            "BAD=SECRET; export C=2",
            "BAD='SECRET",
            "BAD=SECRET\\",
            "source SECRET",
            "SECRET-x=1",
            "export SECRET",
        ] {
            let (vars, problems) = parse_env_file(&format!("A=1\n{bad}\nZ=2\n"));
            // A trailing backslash joins the next line, as in a shell.
            if !bad.ends_with('\\') {
                assert_eq!(names(&vars), "A", "{bad}");
                assert_eq!(problems.len(), 1, "{bad}");
                assert!(problems[0].starts_with("line 2: "), "{bad}: {problems:?}");
            }
            assert!(!problems.concat().contains("SECRET"), "{problems:?}");
        }
    }

    #[test]
    fn no_line_of_a_badly_quoted_key_becomes_a_variable() {
        const KEY: &str = "-----BEGIN MADE UP KEY-----\nSECRET/x\nzzSECRETzz==\n-----END-----\n";
        const SHORT: &str = "-----BEGIN MADE UP KEY-----\nzzSECRETzz= $x\n-----END-----\n";
        for key in [KEY, SHORT] {
            for quote in ["", "'", "\""] {
                let (vars, problems) = parse_env_file(&format!("A=1\nKEY={quote}{key}"));
                assert_eq!(names(&vars), "A", "{quote}");
                assert_eq!(problems.len(), 1, "{quote}: {problems:?}");
                assert!(!problems[0].contains("SECRET"), "{quote}: {problems:?}");
            }
        }
    }

    #[test]
    fn an_env_file_that_does_not_answer_costs_the_timeout_and_only_itself() {
        fn read(path: &Path) -> Result<String, String> {
            if path.ends_with("stuck") {
                std::thread::sleep(Duration::from_secs(20));
            }
            Ok("A=1\n".to_string())
        }
        let started = Instant::now();
        let files = start_env_files(&["/stuck".to_string(), "/fine".to_string()], None, read);
        // The slow shell of the real thing: the time is up before the files
        // are asked for, and the one that was read still counts.
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(names(&env_files_layer(files, Instant::now())), "A");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_huge_env_file_or_one_that_is_not_a_file_is_skipped() {
        assert!(read_env_file(Path::new("/dev/null")).is_err());
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("huge.env");
        let file = std::fs::File::create(&path).expect("create");
        file.set_len(MAX_ENV_FILE + 1).expect("grow");
        assert!(read_env_file(&path).is_err());
    }

    #[test]
    fn env_files_apply_in_order_over_the_shell_and_a_bad_one_is_skipped() {
        let (home, inherited) = zsh_home("export FROM_SHELL=shell FIRST=shell BOTH=shell\n");
        let write = |name: &str, text: &str| {
            std::fs::write(home.path().join(name), text).expect("write env file");
        };
        write("one.env", "export FIRST=one\nexport BOTH=one\n");
        write(
            "two.env",
            "BOTH=two\nHOME=/elsewhere\nALLELE_HOME=/elsewhere\n",
        );
        // Opening a pipe nobody writes to would wait forever.
        let pipe = home.path().join("pipe.env");
        let made = Command::new("/usr/bin/mkfifo").arg(&pipe).status();
        assert!(made.is_ok_and(|s| s.success()));

        let files = [
            "~/one.env",
            "~/missing.env",
            "relative.env",
            pipe.to_str().expect("utf-8 temp path"),
            "~/two.env",
        ]
        .map(str::to_string);
        let got = resolve(
            &inherited,
            ShellEnvMode::Login,
            &files,
            Some(home.path()),
            PATIENT,
        );
        assert_eq!(get(&got, "FROM_SHELL"), Some("shell"));
        assert_eq!(get(&got, "FIRST"), Some("one"));
        assert_eq!(get(&got, "BOTH"), Some("two"));
        assert_eq!(get(&got, "HOME"), None);
        assert_eq!(get(&got, "ALLELE_HOME"), None);
    }

    /// `tracing` caches, per process, whether anything listens to a log line,
    /// so another test reaching one first can switch it off for this one.
    #[test]
    fn no_value_reaches_the_log() {
        run_alone("log_in_isolation", &std::env::vars_os().collect());
    }

    #[test]
    #[ignore = "run in its own process by no_value_reaches_the_log"]
    fn log_in_isolation() {
        #[derive(Clone, Default)]
        struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("sink").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();

        let (home, inherited) = zsh_home("echo SECRET\nexport FROM_SHELL=SECRET\n");
        let (_failing, failing) = zsh_home("echo SECRET\nexport FROM_SHELL=SECRET\nexit 1\n");
        std::fs::write(
            home.path().join("keys.env"),
            "HOME=SECRET\nFROM_FILE=SECRET\nzzSECRETzz==\nBAD=$SECRET\nSECRET\n",
        )
        .expect("write env file");
        let files = ["~/keys.env".to_string(), "PASTED=SECRET".to_string()];
        tracing::subscriber::with_default(subscriber, || {
            for env in [&inherited, &failing] {
                resolve(env, ShellEnvMode::Login, &files, Some(home.path()), PATIENT);
            }
        });

        let log = String::from_utf8(sink.0.lock().expect("sink").clone()).expect("utf-8 log");
        // The log was captured, and says which variables were taken.
        assert!(
            log.contains("FROM_SHELL") && log.contains("line 4"),
            "{log}"
        );
        assert!(log.contains("was not loaded"), "{log}");
        assert!(!log.contains("SECRET"), "{log}");
    }

    // ── The whole of it, in a process of its own ──────────────────────

    /// `load` changes this process's environment, which every other test
    /// shares, so it runs in a copy of the test binary started the way
    /// launchd would start the app.
    #[test]
    fn loaded_variables_reach_terminals_and_scripts() {
        let (home, inherited) = zsh_home(
            "export FROM_SHELL=shell BOTH=shell PROJECT=shell PATH=\"/made/up/bin:$PATH\"\n",
        );
        std::fs::write(home.path().join("keys.env"), "BOTH=file\nPROJECT=file\n")
            .expect("write env file");
        let mut env = inherited;
        env.insert(CHILD_ENV.into(), "1".into());
        // Opened by an agent: its shell's PATH and terminal, not the user's.
        env.insert("PATH".into(), AGENT_PATH.into());
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("CLAUDECODE".into(), "1".into());
        env.insert("CLAUDE_CODE_SESSION_ID".into(), "outer".into());
        env.insert(crate::update::TEST_ZIP_ENV.into(), "x".into());
        run_alone("load_in_isolation", &env);
    }

    #[test]
    #[ignore = "run in its own process by loaded_variables_reach_terminals_and_scripts"]
    fn load_in_isolation() {
        use crate::terminal::pty_terminal::{PtyTerminal, ShellCommand, TermSize};

        if std::env::var_os(CHILD_ENV).is_none() {
            return;
        }
        load(ShellEnvMode::Login, &["~/keys.env".to_string()]);

        let home = dirs::home_dir().expect("the made-up home");
        let project = crate::config::ProjectEnv {
            vars: [("PROJECT".to_string(), "project".to_string())].into(),
            path_prepend: vec!["/project/bin".to_string()],
        };
        let path = std::env::var("PATH").ok();
        let extra = project.materialise(None, &home, path.as_deref());
        let script = "printf '%s|' \"$FROM_SHELL\" \"$BOTH\" \"$PROJECT\" \
                      \"${CLAUDECODE-none}\" \"${CLAUDE_CODE_SESSION_ID-none}\" \"$PATH\"";
        let expected = "shell|file|project|none|none|/project/bin:/made/up/bin:";

        // `startup` and `shutdown` run this way.
        let out = Command::new("sh")
            .args(["-c", script])
            .envs(extra.clone())
            .output()
            .expect("run sh");
        let got = String::from_utf8_lossy(&out.stdout);
        assert!(got.starts_with(expected), "{got}");

        // The agent and every drawer terminal run this way.
        let file = home.join("from-terminal");
        let _terminal = PtyTerminal::spawn(
            TermSize::default(),
            Some(ShellCommand::with_args_env(
                "/bin/sh",
                vec![
                    "-c".to_string(),
                    format!("({script}) > '{0}.tmp'; mv '{0}.tmp' '{0}'", file.display()),
                ],
                Vec::new(),
            )),
            Some(home.clone()),
            extra,
        )
        .expect("open a terminal");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !file.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let got = std::fs::read_to_string(&file).expect("the terminal ran");
        assert!(got.starts_with(expected), "{got}");

        // What reopens Allele after an update gets neither layer.
        let mut reopen = Command::new("/usr/bin/env");
        as_launched(&mut reopen);
        let out = reopen.output().expect("run env");
        let got = String::from_utf8_lossy(&out.stdout);
        assert!(got.contains(AGENT_PATH), "{got}");
        assert!(
            !got.contains("FROM_SHELL") && !got.contains("CLAUDECODE"),
            "{got}"
        );

        use crate::update::install::{helper_command, relaunch_command, SwapRequest};
        let swap = SwapRequest {
            pid: 1,
            target: "/made/up/Allele.app".into(),
            staged: "/made/up/staged".into(),
            relaunch: true,
            script: "/made/up/script".into(),
            log: "/made/up/log".into(),
            failure: "/made/up/failure".into(),
        };
        for command in [
            helper_command(&swap),
            relaunch_command(1, Path::new("/made/up/Allele.app")),
        ] {
            // An explicit PATH is there only if the command was given the
            // launch environment instead of inheriting this process's.
            let given: Env = command
                .get_envs()
                .filter_map(|(k, v)| Some((k.to_owned(), v?.to_owned())))
                .collect();
            assert_eq!(get(&given, "PATH"), Some(AGENT_PATH));
            for name in [
                "FROM_SHELL",
                "BOTH",
                "CLAUDECODE",
                "TERM",
                crate::update::TEST_ZIP_ENV,
            ] {
                assert_eq!(get(&given, name), None, "{name}");
            }
        }
    }
}
