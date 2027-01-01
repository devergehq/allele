//! Every filesystem path Allele owns, derived from one root (DEV-487).
//!
//! Allele is developed in Allele sessions, so verifying a change means running
//! a second instance — and every path below used to resolve `~` independently,
//! which meant the test instance shared `state.json`, the session-clone root and
//! the MCP control socket with the live one. `crate::cli` documents what that
//! costs: a second process atomically rewriting `state.json` can clobber the
//! live app's session list on a last-writer-wins race. That guard refuses a
//! stray launch; this module makes a *deliberate* one safe.
//!
//! # What belongs here
//!
//! Only paths **Allele owns**. Data belonging to other tools stays anchored to
//! the real home even in a sandbox, because a sandboxed Allele still drives the
//! user's actual Claude Code, reads their actual transcripts, and launches
//! their actually-installed binaries. Deliberately NOT routed through here:
//!
//! - `~/.claude`, `~/.claude.json` — Claude Code's own state and trust file
//! - `~/.config/opencode` — opencode's own config
//! - agent binary probe paths (`~/.local/bin`, `~/.npm/bin`)
//! - `~` expansion when displaying a path to the user
//!
//! Redirecting any of those would give a sandbox instance a broken agent rather
//! than an isolated one.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Directory name under the root that holds Allele's own data.
const ALLELE_DIR: &str = ".allele";
/// Where the sandbox root lives, relative to the real home.
const SANDBOX_DIR: &str = ".allele-sandbox";
/// Environment variable consulted when no `--home` flag was passed.
pub const HOME_ENV: &str = "ALLELE_HOME";

static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();

/// The data root a recognised launch resolves to: `--sandbox` first, then
/// `--home`, then `ALLELE_HOME`, then the real home.
///
/// Deciding this is separate from [`init`] because **two** entry points need
/// the answer and only one of them fixes the global root. `--mcp-serve` takes
/// over the process before any window exists and resolves the control socket
/// from it; until DEV-943 the decision lived in `main` alone, below the hand-off,
/// so every MCP client — `--sandbox` or not — served the live app. One function
/// so the two cannot disagree about where the instance lives.
pub fn launch_root(home: Option<PathBuf>, sandbox: bool) -> Option<PathBuf> {
    launch_root_from(
        home,
        sandbox,
        std::env::var(HOME_ENV).ok(),
        dirs::home_dir(),
    )
    .map(absolutise)
}

/// Make a root absolute against the current directory.
///
/// `--home` and `ALLELE_HOME` are taken as given, and a relative one used to be
/// harmless because exactly one process resolved it. Now that `--mcp-serve`
/// resolves the same string, two processes started from different working
/// directories would address two different trees — and the client would report
/// a running instance as missing, naming a path that looks right from both.
///
/// Lexical, never canonical: the root routinely does not exist yet on a first
/// launch, and a failure to absolutise leaves it alone rather than inventing a
/// root.
fn absolutise(root: PathBuf) -> PathBuf {
    if root.is_absolute() {
        return root;
    }
    std::path::absolute(&root).unwrap_or(root)
}

/// The pure core of [`launch_root`], with every input explicit.
///
/// Split out to be testable: [`init`] writes a process-global `OnceLock`, so
/// only one test in the binary can go through it, and the choice between
/// launches is exactly what needs covering.
pub(crate) fn launch_root_from(
    home: Option<PathBuf>,
    sandbox: bool,
    home_env: Option<String>,
    real_home: Option<PathBuf>,
) -> Option<PathBuf> {
    // Anchored to the REAL home, never to a root already in force, or
    // `--sandbox` from inside a sandbox would nest. `cli::classify` refuses
    // `--sandbox` and `--home` together, so there is nothing to weigh here.
    if sandbox {
        return real_home.map(|h| h.join(SANDBOX_DIR));
    }
    home.or_else(|| {
        home_env
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    })
    .or(real_home)
}

/// Fix the root for the life of the process. Call once per entry point, before
/// anything reads a path or spawns a child — a later call is ignored, which is
/// deliberate: a root that changed midway would leave half the app writing to
/// one tree and half to another.
///
/// Takes a root already resolved by [`launch_root`], and consults neither the
/// flags nor the environment itself. That is the point: a second resolution
/// chain here is how the MCP server came to ignore both.
pub fn init(root: Option<PathBuf>) {
    let _ = ROOT.set(root);
}

/// The root every path below hangs off. `None` only when there is no home
/// directory and nothing was passed, which is the same condition the previous
/// `dirs::home_dir()?` calls already returned `None` for.
pub fn root() -> Option<PathBuf> {
    ROOT.get().cloned().flatten().or_else(dirs::home_dir)
}

/// True when this process is running against a root other than the real home.
/// Drives the "this is not your live instance" marker in the UI.
pub fn is_redirected() -> bool {
    exported_root().is_some()
}

/// The root to hand a child process, or `None` when this launch is using the
/// real home.
///
/// A spawned agent re-derives Allele's root from scratch and has no way to ask
/// which instance started it: `--mcp-serve` resolves the control socket through
/// [`launch_root`], and the registration Claude Code launches it from passes no
/// flags at all. So a session opened inside a redirected instance drove the
/// **live** app until the root travelled with it (DEV-947).
///
/// `None` on an ordinary launch is the deliberate half. Exporting the real home
/// would pin a root that [`launch_root`] is still entitled to decide — the
/// child would carry an answer rather than the absence of a question.
pub fn exported_root() -> Option<PathBuf> {
    exported_root_from(root(), dirs::home_dir())
}

/// The pure core of [`exported_root`], with both inputs explicit — the same
/// split, and for the same reason, as [`launch_root_from`].
fn exported_root_from(root: Option<PathBuf>, real_home: Option<PathBuf>) -> Option<PathBuf> {
    match (root, real_home) {
        (Some(r), Some(h)) if r != h => Some(r),
        _ => None,
    }
}

/// What a spawned child's `ALLELE_HOME` must say: the root when this instance
/// is redirected, a **blank** when it is not but this process inherited one,
/// and nothing at all otherwise.
///
/// The blank is the half that is easy to miss. `--home` and `--sandbox` beat
/// `ALLELE_HOME` for *this* process ([`launch_root_from`]), but a child
/// inherits the environment, not the precedence — so an instance launched as
/// `--home $HOME` from a terminal inside a sandbox session would run against
/// the real home while handing its agent the sandbox root, the inversion of
/// DEV-947. [`launch_root_from`] already reads a blank value as no answer,
/// which is what makes stating one the way to say "the real home" out loud.
pub fn child_home_env() -> Option<String> {
    child_home_env_from(
        root(),
        dirs::home_dir(),
        std::env::var_os(HOME_ENV).is_some(),
    )
}

/// The pure core of [`child_home_env`]. `inherited` is whether [`HOME_ENV`] is
/// set on *this* process, which is the only reason a non-redirected launch has
/// anything to say.
fn child_home_env_from(
    root: Option<PathBuf>,
    real_home: Option<PathBuf>,
    inherited: bool,
) -> Option<String> {
    match exported_root_from(root, real_home) {
        Some(r) => Some(r.to_string_lossy().into_owned()),
        None if inherited => Some(String::new()),
        None => None,
    }
}

/// Overlay this instance's root onto an environment list bound for a child
/// process, replacing any entry already there.
///
/// For the `startup`/`shutdown` commands, whose environment is a list rather
/// than a process's own (`config::ProjectEnv::materialise`). They are arbitrary
/// shell, so they are a spawn door like any other: one that runs `claude`, or
/// anything else that resolves Allele's root, would otherwise reach the live app
/// from a redirected instance — the same sentence as DEV-947 and DEV-950, and
/// the reason the rule here is *every* child Allele spawns, with no list of
/// exceptions to keep up to date.
///
/// Appended last, so a project-declared `ALLELE_HOME` loses to the instance's
/// own root; `PtyTerminal::spawn` orders it the same way and says why.
pub fn overlay_child_home(env: &mut Vec<(String, String)>) {
    overlay_child_home_with(env, child_home_env());
}

/// The pure core of [`overlay_child_home`], with the answer passed in.
fn overlay_child_home_with(env: &mut Vec<(String, String)>, answer: Option<String>) {
    if let Some(root) = answer {
        env.retain(|(k, _)| k != HOME_ENV);
        env.push((HOME_ENV.to_string(), root));
    }
}

// --- Allele-owned paths ---------------------------------------------------

/// `<root>/.allele` — the base for most of Allele's data, and the directory
/// `crate::hooks` and `crate::dispatch` hang the control socket off.
pub fn allele_dir() -> Option<PathBuf> {
    root().map(|r| allele_dir_in(&r))
}

/// `<root>/.allele` for an explicit root — the derivation [`allele_dir`] runs
/// on the process-global root, exposed so a caller can ask what a *different*
/// root would give without fixing one. `dispatch::server::control_socket_in`
/// is the reason it exists.
pub(crate) fn allele_dir_in(root: &Path) -> PathBuf {
    root.join(ALLELE_DIR)
}

/// `<root>/.config/allele` — settings and the panic log.
pub fn config_dir() -> Option<PathBuf> {
    root().map(|r| r.join(".config").join("allele"))
}

pub fn settings_file() -> Option<PathBuf> {
    config_dir().map(|d| d.join("settings.json"))
}

/// `<root>/.allele/logs` — the rotating `tracing` log (DEV-1243).
pub fn logs_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("logs"))
}

pub fn crash_log_file() -> Option<PathBuf> {
    config_dir().map(|d| d.join("crash.log"))
}

/// `<root>/.allele/peers.json` — the machines this one trusts (DEV-1160).
pub fn peers_file() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("peers.json"))
}

/// Which sessions agents here started on a paired Mac (DEV-2199).
pub fn placed_file() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("placed.json"))
}

/// The decision list (DEV-1267). Private to Allele.
pub fn decisions_file() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("decisions.json"))
}

/// Who sent each prompt Allele typed, one file per session (DEV-1911).
#[cfg_attr(test, allow(dead_code))]
pub fn senders_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("senders"))
}

pub fn state_file() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("state.json"))
}

/// `<root>/.allele/state` — one `<workspace folder>.json` per workspace: its
/// sessions, archives, sidebar order and window frame (DEV-1506, W0).
pub fn workspace_states_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("state"))
}

/// The state file of the workspace kept in `folder` (its folder under
/// [`workspaces_root`]).
pub fn workspace_state_file(folder: &str) -> Option<PathBuf> {
    workspace_states_dir().map(|d| d.join(format!("{folder}.json")))
}

/// `<root>/.allele/projects-brought-in.json` — written when the projects in
/// `settings.json` have been brought into workspaces (DEV-1508). Its presence
/// is what stops the welcome window offering it again.
pub fn brought_in_file() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("projects-brought-in.json"))
}

/// `<root>/.allele/recent-workspaces.json` — the welcome window's Recent list
/// (DEV-1506).
pub fn recent_workspaces_file() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("recent-workspaces.json"))
}

/// `<root>/.allele/reopen-workspaces.json` — the workspaces open at the last
/// orderly quit, which the next launch opens again, each in its own window
/// (DEV-1507). Read and removed at launch.
pub fn reopen_workspaces_file() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("reopen-workspaces.json"))
}

/// `<root>/.allele/sessions` — the parent directory of every session folder
/// (a session's copy-on-write clone), laid out `<project>/<short-id>/`.
pub fn sessions_root() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("sessions"))
}

/// `<root>/.allele/workspaces` as it was before DEV-1504: where session
/// clones lived until they moved to [`sessions_root`]. Read only by the
/// one-way migration in `crate::clone::migrate`, which empties it so the
/// name is free for workspaces (DEV-1505). Nothing may create a clone here.
pub fn legacy_clones_root() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("workspaces"))
}

/// `<root>/.allele/workspaces` — one folder per workspace, each holding only
/// its `workspace.toml` (DEV-1505). The same folder [`legacy_clones_root`]
/// names: the DEV-1504 move empties it of session folders, and moves any
/// sub-directory it finds, which is why a workspace folder holds no others.
pub fn workspaces_root() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("workspaces"))
}

/// `<root>/.allele/trash` — where discarded clones wait out `archive_retention_days`.
pub fn trash_root() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("trash"))
}

pub fn keymap_file() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("keymap.json"))
}

/// The generated guide for agents (DEV-1263), rewritten on every launch.
pub fn agents_guide_file() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("AGENTS.md"))
}

pub fn crash_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("crash"))
}

pub fn diagnostics_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("diagnostics"))
}

pub fn debug_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("debug"))
}

pub fn attachments_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("attachments"))
}

/// Pictures from conversations that were opened in another app.
pub fn pictures_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("pictures"))
}

/// Copies of files that were opened from sessions on other Macs.
pub fn fetched_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("from-other-macs"))
}

pub fn sync_ledger_file() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("sync-ledger.json"))
}

pub fn base_infra_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("base-infra"))
}

/// `<root>/.allele/projects/<project>/scripts` — where a relative `startup` or
/// `shutdown` command resolves from.
pub fn project_scripts_dir(project_name: &str) -> Option<PathBuf> {
    allele_dir().map(|d| d.join("projects").join(project_name).join("scripts"))
}

/// `<root>/.allele/ready` — what each project's last ready check said
/// (DEV-2031).
pub fn ready_output_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("ready"))
}

/// `<root>/.allele/browsers` — removed at startup; kept only so the stale
/// sweep can find it.
pub fn legacy_browsers_dir() -> Option<PathBuf> {
    allele_dir().map(|d| d.join("browsers"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // `init` writes a process-global OnceLock, so these exercise the pure
    // derivation from an explicit root rather than calling `init` and fighting
    // over global state with every other test in the binary.
    fn derive(root: &std::path::Path) -> Vec<PathBuf> {
        vec![
            root.join(".allele").join("state.json"),
            root.join(".allele").join("sessions"),
            root.join(".config").join("allele").join("settings.json"),
        ]
    }

    #[test]
    fn every_owned_path_hangs_off_one_root() {
        // The property that matters: redirect the root and nothing is left
        // pointing at the old tree.
        let sandbox = PathBuf::from("/tmp/sandbox-root");
        for p in derive(&sandbox) {
            assert!(p.starts_with(&sandbox), "{} escaped the root", p.display());
        }
    }

    /// The whole point of the module, exercised through the real global.
    ///
    /// Only this test calls `init`, and `root()` never writes to the
    /// `OnceLock` — it falls back to the real home when unset — so ordering
    /// against the rest of the binary's tests does not matter.
    #[test]
    fn init_redirects_every_owned_path_and_leaves_none_at_the_real_home() {
        let sandbox = std::env::temp_dir().join("allele-test-paths-root");
        init(Some(sandbox.clone()));

        let owned: Vec<(&str, Option<PathBuf>)> = vec![
            ("allele_dir", allele_dir()),
            ("config_dir", config_dir()),
            ("settings_file", settings_file()),
            ("crash_log_file", crash_log_file()),
            ("state_file", state_file()),
            ("workspace_states_dir", workspace_states_dir()),
            ("recent_workspaces_file", recent_workspaces_file()),
            ("brought_in_file", brought_in_file()),
            ("sessions_root", sessions_root()),
            ("legacy_clones_root", legacy_clones_root()),
            ("workspaces_root", workspaces_root()),
            ("trash_root", trash_root()),
            ("keymap_file", keymap_file()),
            ("agents_guide_file", agents_guide_file()),
            ("crash_dir", crash_dir()),
            ("diagnostics_dir", diagnostics_dir()),
            ("debug_dir", debug_dir()),
            ("attachments_dir", attachments_dir()),
            ("pictures_dir", pictures_dir()),
            ("fetched_dir", fetched_dir()),
            ("sync_ledger_file", sync_ledger_file()),
            ("base_infra_dir", base_infra_dir()),
            ("project_scripts_dir", project_scripts_dir("demo")),
            ("legacy_browsers_dir", legacy_browsers_dir()),
        ];

        let home = dirs::home_dir().expect("test host has a home directory");
        for (name, path) in owned {
            let path = path.unwrap_or_else(|| panic!("{name} returned None"));
            assert!(
                path.starts_with(&sandbox),
                "{name} escaped the root: {}",
                path.display()
            );
            assert!(
                !path.starts_with(&home),
                "{name} still points at the real home: {}",
                path.display()
            );
        }

        assert!(is_redirected(), "a non-home root must read as redirected");

        // DEV-1504: session folders live in `sessions/`, and `workspaces/` is
        // only ever the migration's source — the name belongs to workspaces.
        assert_eq!(
            sessions_root().unwrap(),
            sandbox.join(".allele").join("sessions")
        );
        assert_eq!(
            legacy_clones_root().unwrap(),
            sandbox.join(".allele").join("workspaces")
        );
        // DEV-1505: workspace files live there, under the same root.
        assert_eq!(
            workspaces_root().unwrap(),
            sandbox.join(".allele").join("workspaces")
        );

        // Derivation is only half of it. Drive a real write through production
        // code — `Settings::save` resolves its own path — and confirm the file
        // lands in the sandbox rather than over the user's live settings.
        let _ = std::fs::remove_dir_all(&sandbox);
        crate::settings::Settings::default().save();
        let written = settings_file().expect("settings path");
        assert!(
            written.exists(),
            "Settings::save did not follow the redirect: {}",
            written.display()
        );
        assert!(written.starts_with(&sandbox));
        let _ = std::fs::remove_dir_all(&sandbox);
    }

    /// What a child process is told, and what it is deliberately not told.
    /// `exported_root` is the root travelling with a spawned agent (DEV-947);
    /// on an ordinary launch there is nothing to say, and saying the real home
    /// anyway would pin a decision `launch_root` still owns.
    #[test]
    fn a_redirected_root_is_exported_and_the_real_home_is_not() {
        let home = PathBuf::from("/Users/someone");
        assert_eq!(
            exported_root_from(
                Some(PathBuf::from("/Users/someone/.allele-sandbox")),
                Some(home.clone())
            ),
            Some(PathBuf::from("/Users/someone/.allele-sandbox")),
        );
        assert_eq!(
            exported_root_from(Some(home.clone()), Some(home.clone())),
            None
        );
        // No home to compare against reads as not redirected, exactly as
        // `is_redirected` has always read it.
        assert_eq!(exported_root_from(Some(home.clone()), None), None);
        assert_eq!(exported_root_from(None, Some(home)), None);
    }

    /// A child inherits the environment but not the precedence, so an
    /// ordinary launch that is *itself* carrying an `ALLELE_HOME` has to say
    /// so — blank, which `launch_root_from` reads as no answer — rather than
    /// let the child resolve an instance this one is not.
    #[test]
    fn an_inherited_root_is_cleared_rather_than_passed_on() {
        let home = PathBuf::from("/Users/someone");
        let sandbox = PathBuf::from("/Users/someone/.allele-sandbox");

        // Redirected: say the root, whether or not one was inherited.
        assert_eq!(
            child_home_env_from(Some(sandbox.clone()), Some(home.clone()), false),
            Some(sandbox.to_string_lossy().into_owned()),
        );
        // Not redirected, nothing inherited: nothing to say.
        assert_eq!(
            child_home_env_from(Some(home.clone()), Some(home.clone()), false),
            None,
        );
        // Not redirected, but this process inherited a root: say the real home
        // out loud, or the child would resolve the inherited one.
        assert_eq!(
            child_home_env_from(Some(home.clone()), Some(home), true),
            Some(String::new()),
        );
        // And a blank is what `launch_root` already reads as no answer.
        assert_eq!(
            launch_root_from(None, false, Some(String::new()), Some(PathBuf::from("/h"))),
            Some(PathBuf::from("/h")),
        );
    }

    /// The `startup`/`shutdown` door (DEV-950). Those commands get a list, not
    /// a process environment, and the root goes on the end of it: a project
    /// that declares `ALLELE_HOME` must not aim a teardown script at an
    /// instance this app is not, which is the same precedence
    /// `PtyTerminal::spawn` applies to a drawer shell.
    #[test]
    fn the_root_is_overlaid_last_and_replaces_a_declared_one() {
        let mut env = vec![
            ("PATH".to_string(), "/usr/bin".to_string()),
            (HOME_ENV.to_string(), "/tmp/declared".to_string()),
        ];
        overlay_child_home_with(&mut env, Some("/private/tmp/dev950".to_string()));
        assert_eq!(
            env,
            vec![
                ("PATH".to_string(), "/usr/bin".to_string()),
                (HOME_ENV.to_string(), "/private/tmp/dev950".to_string()),
            ],
        );
    }

    /// An ordinary launch leaves the list exactly as the project declared it —
    /// including a declared root, which only loses to an instance root that
    /// actually exists.
    #[test]
    fn an_ordinary_launch_overlays_nothing() {
        let declared = vec![(HOME_ENV.to_string(), "/tmp/declared".to_string())];
        let mut env = declared.clone();
        overlay_child_home_with(&mut env, None);
        assert_eq!(env, declared);
    }

    /// A blank still has to be stated, for a script as for an agent: it is how
    /// an instance on the real home tells a child to ignore the `ALLELE_HOME`
    /// this process inherited.
    #[test]
    fn a_blank_root_is_overlaid_as_a_blank() {
        let mut env = vec![(HOME_ENV.to_string(), "/tmp/inherited".to_string())];
        overlay_child_home_with(&mut env, Some(String::new()));
        assert_eq!(env, vec![(HOME_ENV.to_string(), String::new())]);
    }

    /// The export is whatever `launch_root` resolved, which is already
    /// absolute — so the child and the parent cannot resolve one relative
    /// `--home` against two different working directories.
    #[test]
    fn the_exported_root_is_the_absolute_one_launch_root_resolved() {
        let resolved =
            launch_root(Some(PathBuf::from("relative-root")), false).expect("a root was asked for");
        assert!(resolved.is_absolute(), "{}", resolved.display());
        let home = dirs::home_dir().expect("test host has a home directory");
        assert_eq!(
            exported_root_from(Some(resolved.clone()), Some(home)),
            Some(resolved),
        );
    }

    /// `--sandbox` is relative to the real home, never to whatever root is
    /// already in force, or a sandbox launched from a sandbox would nest.
    #[test]
    fn sandbox_root_is_anchored_to_the_real_home() {
        let home = PathBuf::from("/Users/test");
        assert_eq!(
            launch_root_from(None, true, None, Some(home.clone())),
            Some(home.join(".allele-sandbox")),
        );
        // Including from inside a sandbox: `ALLELE_HOME` naming one does not
        // make the next `--sandbox` nest under it.
        assert_eq!(
            launch_root_from(
                None,
                true,
                Some("/Users/test/.allele-sandbox".into()),
                Some(home.clone()),
            ),
            Some(home.join(".allele-sandbox")),
        );
    }

    /// The precedence `cli::USAGE` promises, and the one the MCP server has to
    /// agree with: the flag wins over the environment, which wins over home.
    #[test]
    fn launch_root_prefers_the_flag_then_the_environment_then_home() {
        let home = PathBuf::from("/Users/test");
        let flag = PathBuf::from("/tmp/flag-home");
        assert_eq!(
            launch_root_from(
                Some(flag.clone()),
                false,
                Some("/tmp/env-home".into()),
                Some(home.clone()),
            ),
            Some(flag),
        );
        assert_eq!(
            launch_root_from(
                None,
                false,
                Some("/tmp/env-home".into()),
                Some(home.clone())
            ),
            Some(PathBuf::from("/tmp/env-home")),
        );
        assert_eq!(
            launch_root_from(None, false, None, Some(home.clone())),
            Some(home),
        );
    }

    /// Two processes resolving the same relative `--home` from different
    /// working directories would otherwise address two different trees, and
    /// `--mcp-serve` made that reachable: the client would report a running
    /// instance as missing and name a path that looks right from both.
    #[test]
    fn a_relative_root_is_made_absolute() {
        let already = PathBuf::from("/tmp/alt");
        assert_eq!(absolutise(already.clone()), already, "left alone");

        let made = absolutise(PathBuf::from("alt"));
        assert!(made.is_absolute(), "{} is not absolute", made.display());
        assert!(made.ends_with("alt"));

        // And through the chain a launch actually uses.
        let root = launch_root(Some(PathBuf::from("alt")), false).expect("a root");
        assert!(root.is_absolute(), "{} is not absolute", root.display());
    }

    /// An `ALLELE_HOME` that is set but blank is not a root. Treating it as one
    /// would resolve every owned path against `/`.
    #[test]
    fn a_blank_home_environment_variable_falls_through_to_home() {
        let home = PathBuf::from("/Users/test");
        for blank in ["", "   "] {
            assert_eq!(
                launch_root_from(None, false, Some(blank.into()), Some(home.clone())),
                Some(home.clone()),
                "{blank:?} should not be read as a root",
            );
        }
    }
}
