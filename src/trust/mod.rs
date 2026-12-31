//! Auto-trust helper for Claude Code workspaces.
//!
//! Claude Code persists workspace trust state in `~/.claude.json` under
//! `projects.<absolute-path>.hasTrustDialogAccepted: true`. The key is an
//! exact absolute path — no globs, no parent inheritance.
//!
//! Every Allele session creates a fresh APFS clone at
//! `~/.allele/sessions/<project>/<short-id>/`, and without intervention
//! the user sees Claude Code's "Do you trust the files in this workspace?"
//! prompt on first entry. This module suppresses that prompt by stamping
//! a trusted entry into `~/.claude.json` at clone creation time.
//!
//! Design notes:
//! - Read-modify-write via `serde_json::Value` so unknown top-level fields
//!   and sibling project entries round-trip untouched.
//! - Atomic replacement via tempfile in the same directory + `rename(2)`,
//!   so a crash mid-write can't corrupt the file.
//! - Non-fatal: any failure is logged to stderr and swallowed — clone
//!   creation is not blocked by trust stamping.
//! - Allele's own writes take turns ([`WRITING`]). Two at once would each
//!   write back what they read, and one entry would be lost (DEV-2211).
//! - They also take Claude Code's own lock on the file ([`lock`]), so neither
//!   side writes back what the other has just changed.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::{json, Map, Value};

mod lock;

/// Held from reading `~/.claude.json` until it is written back. It still keeps
/// Allele's own writes apart when Claude Code's lock can't be had.
static WRITING: Mutex<()> = Mutex::new(());

/// How long a new session's folder waits for Claude Code's lock. Always in the
/// background, because making the folder is.
const LOCK_WAIT: Duration = Duration::from_secs(2);

/// The same at launch, on the main thread before there is a window. Only a
/// launch that has entries to move waits at all.
const LAUNCH_LOCK_WAIT: Duration = Duration::from_millis(250);

/// Resolve the path to `~/.claude.json`.
fn claude_json_path() -> anyhow::Result<PathBuf> {
    let home =
        dirs::home_dir().ok_or_else(|| anyhow::anyhow!("Could not determine home directory"))?;
    Ok(home.join(".claude.json"))
}

/// Load `~/.claude.json` as a `serde_json::Value`, returning an empty
/// object if the file does not exist. Parse errors are propagated so the
/// caller can log the specific corruption reason.
fn load_claude_json(path: &Path) -> anyhow::Result<Value> {
    match fs::read_to_string(path) {
        Ok(contents) => {
            let value: Value = serde_json::from_str(&contents)
                .map_err(|e| anyhow::anyhow!("parse {}: {e}", path.display()))?;
            Ok(value)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Object(Map::new())),
        Err(e) => Err(anyhow::anyhow!("read {}: {e}", path.display())),
    }
}

/// Mutate `root` to set `projects.<key>.hasTrustDialogAccepted = true`,
/// preserving any existing sibling fields on the project entry and any
/// other top-level fields. Returns an error only if `root` is not an
/// object (which would indicate a corrupt `~/.claude.json`).
fn stamp_trust(root: &mut Value, key: &str) -> anyhow::Result<()> {
    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("~/.claude.json top-level is not an object"))?;

    // Ensure `projects` exists and is an object.
    let projects = root_obj
        .entry("projects".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let projects_obj = projects
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("~/.claude.json `projects` is not an object"))?;

    // Ensure the per-path entry exists and is an object.
    let entry = projects_obj
        .entry(key.to_string())
        .or_insert_with(|| json!({}));
    let entry_obj = entry
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("projects[{key}] is not an object"))?;

    entry_obj.insert("hasTrustDialogAccepted".to_string(), Value::Bool(true));

    Ok(())
}

/// Atomically write `value` to `target`, using a sibling tempfile and
/// `rename(2)`. Both files must live in the same directory so the rename
/// is a single filesystem operation.
fn atomic_write(target: &Path, value: &Value) -> anyhow::Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| anyhow::anyhow!("target has no parent: {}", target.display()))?;

    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(".claude.json.allele-tmp-{pid}-{nanos}");
    let tmp_path = parent.join(tmp_name);

    let serialized = serde_json::to_string_pretty(value)
        .map_err(|e| anyhow::anyhow!("serialize claude.json: {e}"))?;

    fs::write(&tmp_path, serialized)
        .map_err(|e| anyhow::anyhow!("write {}: {e}", tmp_path.display()))?;

    fs::rename(&tmp_path, target).map_err(|e| {
        // Best-effort cleanup of the tempfile on rename failure.
        let _ = fs::remove_file(&tmp_path);
        anyhow::anyhow!("rename {} -> {}: {e}", tmp_path.display(), target.display())
    })?;

    Ok(())
}

/// Canonicalise `path` so the JSON key matches Claude Code's realpath
/// behaviour (Claude Code uses absolute, symlink-resolved paths).
fn canonical_key(path: &Path) -> anyhow::Result<String> {
    let canonical = fs::canonicalize(path)
        .map_err(|e| anyhow::anyhow!("canonicalize {}: {e}", path.display()))?;
    Ok(canonical.to_string_lossy().into_owned())
}

/// Pre-register `path` as a trusted workspace in `~/.claude.json`, so
/// Claude Code does not prompt the user on first entry.
///
/// Returns `Ok(())` on success. On any failure (missing home, parse
/// error, write error) returns `Err` — callers are expected to log and
/// continue, never propagate as fatal.
pub fn trust_workspace(path: &Path) -> anyhow::Result<()> {
    let target = claude_json_path()?;
    trust_in(&target, &canonical_key(path)?)
}

/// [`trust_workspace`] against the file at `target`.
fn trust_in(target: &Path, key: &str) -> anyhow::Result<()> {
    change(target, LOCK_WAIT, |root| {
        stamp_trust(root, key).map(|()| true)
    })
}

/// Read the file at `target`, let `edit` change it, and write it back if
/// `edit` says that there is something to write. Waits up to `wait` for Claude
/// Code's lock, so not on the UI thread.
fn change(
    target: &Path,
    wait: Duration,
    edit: impl FnOnce(&mut Value) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    // Before `WRITING`, so that several starts wait side by side.
    let _lock = lock::ConfigLock::take(target, wait);
    let _turn = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut root = load_claude_json(target)?;
    if edit(&mut root)? {
        atomic_write(target, &root)?;
    }
    Ok(())
}

/// Move each `projects.<old>` entry to `projects.<new>`, for session folders
/// that moved on disk (DEV-1504). Claude Code keys the entry by absolute
/// path, and it carries more than trust — allowed tools, the last session id,
/// MCP choices — so the whole entry travels, not just the trust flag.
///
/// Where `<new>` already has an entry (a half-finished earlier run, or a
/// trust stamp), its own fields win and the old entry only fills the gaps.
/// Returns how many entries moved; an old key that is absent is not an error,
/// which is what makes a re-run after a crash a no-op.
fn rekey_projects(root: &mut Value, moves: &[(String, String)]) -> anyhow::Result<usize> {
    let Some(projects) = root
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("~/.claude.json top-level is not an object"))?
        .get_mut("projects")
        .and_then(Value::as_object_mut)
    else {
        return Ok(0);
    };

    let mut moved = 0;
    for (old, new) in moves {
        if old == new {
            continue;
        }
        let Some(entry) = projects.remove(old) else {
            continue;
        };
        match (projects.get_mut(new), entry) {
            (Some(Value::Object(existing)), Value::Object(old_fields)) => {
                for (k, v) in old_fields {
                    existing.entry(k).or_insert(v);
                }
            }
            (Some(_), _) => {
                // The new key already holds something; leave it and drop the
                // stale key rather than clobber what Claude Code wrote there.
            }
            (None, entry) => {
                projects.insert(new.clone(), entry);
            }
        }
        moved += 1;
    }
    Ok(moved)
}

/// [`rekey_projects`] against the file at `target` (`~/.claude.json` in
/// production; `crate::clone::migrate` passes it), written back atomically
/// only when something moved. Keys are strings because the old folder no
/// longer exists to canonicalise — the caller builds them from canonical roots.
pub(crate) fn rekey_in(target: &Path, moves: &[(String, String)]) -> anyhow::Result<usize> {
    if moves.is_empty() || !target.exists() {
        return Ok(0);
    }
    // This runs at every launch, and nearly always finds nothing to move.
    if rekey_projects(&mut load_claude_json(target)?, moves)? == 0 {
        return Ok(0);
    }
    let mut moved = 0;
    change(target, LAUNCH_LOCK_WAIT, |root| {
        moved = rekey_projects(root, moves)?;
        Ok(moved > 0)
    })?;
    Ok(moved)
}

// ───────────────────────────── tests ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use tempfile::TempDir;

    /// Exercise `load_claude_json` + `stamp_trust` + `atomic_write` against
    /// a scratch file in a tempdir. We can't point `trust_workspace` at a
    /// custom path (it's hardcoded to `~/.claude.json`), so tests operate
    /// on the inner helpers directly — still covers all failure-mode logic.
    fn round_trip(initial: Option<Value>, key: &str) -> Value {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join(".claude.json");
        if let Some(v) = initial {
            fs::write(&target, serde_json::to_string_pretty(&v).unwrap()).unwrap();
        }
        let mut root = load_claude_json(&target).unwrap();
        stamp_trust(&mut root, key).unwrap();
        atomic_write(&target, &root).unwrap();
        let raw = fs::read_to_string(&target).unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    #[test]
    fn folders_trusted_at_the_same_moment_all_keep_their_entry() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join(".claude.json");
        let keys: Vec<String> = (0..16).map(|n| format!("/folder/{n}")).collect();
        let together = std::sync::Barrier::new(keys.len());
        std::thread::scope(|scope| {
            for key in &keys {
                scope.spawn(|| {
                    together.wait();
                    trust_in(&target, key).unwrap();
                });
            }
        });
        let root = load_claude_json(&target).unwrap();
        for key in &keys {
            assert_eq!(
                root["projects"][key]["hasTrustDialogAccepted"], true,
                "{key}"
            );
        }
    }

    #[test]
    fn stamps_fresh_missing_file() {
        let result = round_trip(None, "/tmp/fake/workspace");
        assert_eq!(
            result["projects"]["/tmp/fake/workspace"]["hasTrustDialogAccepted"],
            Value::Bool(true)
        );
    }

    #[test]
    fn preserves_unrelated_top_level_fields() {
        let initial = json!({
            "userID": "abc-123",
            "numStartups": 42,
            "projects": {}
        });
        let result = round_trip(Some(initial), "/tmp/fake/ws");
        assert_eq!(result["userID"], Value::String("abc-123".into()));
        assert_eq!(result["numStartups"], Value::Number(42.into()));
        assert_eq!(
            result["projects"]["/tmp/fake/ws"]["hasTrustDialogAccepted"],
            Value::Bool(true)
        );
    }

    #[test]
    fn preserves_other_project_entries() {
        let initial = json!({
            "projects": {
                "/other/path": {
                    "hasTrustDialogAccepted": true,
                    "allowedTools": ["Read", "Edit"],
                    "lastCost": 1.23
                }
            }
        });
        let result = round_trip(Some(initial), "/tmp/fake/ws");
        assert_eq!(
            result["projects"]["/other/path"]["hasTrustDialogAccepted"],
            Value::Bool(true)
        );
        assert_eq!(
            result["projects"]["/other/path"]["allowedTools"],
            json!(["Read", "Edit"])
        );
        assert_eq!(result["projects"]["/other/path"]["lastCost"], json!(1.23));
        assert_eq!(
            result["projects"]["/tmp/fake/ws"]["hasTrustDialogAccepted"],
            Value::Bool(true)
        );
    }

    #[test]
    fn updates_existing_project_entry_without_wiping_it() {
        let initial = json!({
            "projects": {
                "/tmp/fake/ws": {
                    "hasTrustDialogAccepted": false,
                    "allowedTools": ["Bash"],
                    "lastSessionId": "session-xyz"
                }
            }
        });
        let result = round_trip(Some(initial), "/tmp/fake/ws");
        assert_eq!(
            result["projects"]["/tmp/fake/ws"]["hasTrustDialogAccepted"],
            Value::Bool(true)
        );
        assert_eq!(
            result["projects"]["/tmp/fake/ws"]["allowedTools"],
            json!(["Bash"])
        );
        assert_eq!(
            result["projects"]["/tmp/fake/ws"]["lastSessionId"],
            Value::String("session-xyz".into())
        );
    }

    #[test]
    fn canonical_key_resolves_real_directory() {
        // Use the tempdir itself (guaranteed to exist and be canonicalisable).
        let tmp = TempDir::new().unwrap();
        let key = canonical_key(tmp.path()).unwrap();
        // The key should be an absolute path string.
        assert!(Path::new(&key).is_absolute(), "key must be absolute: {key}");
        // And the canonicalised form should match std::fs::canonicalize.
        let expected = fs::canonicalize(tmp.path()).unwrap();
        assert_eq!(key, expected.to_string_lossy());
    }

    #[test]
    fn rejects_non_object_root() {
        let mut root = json!([1, 2, 3]);
        let err = stamp_trust(&mut root, "/tmp/x").unwrap_err();
        assert!(err.to_string().contains("not an object"));
    }

    fn moves(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn rekey_moves_the_whole_entry_and_leaves_others_alone() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join(".claude.json");
        let initial = json!({
            "userID": "u",
            "projects": {
                "/h/.allele/workspaces/p/aaaa1111": {
                    "hasTrustDialogAccepted": true,
                    "allowedTools": ["Bash"],
                    "lastSessionId": "s1"
                },
                "/other": { "hasTrustDialogAccepted": true }
            }
        });
        fs::write(&target, serde_json::to_string(&initial).unwrap()).unwrap();

        let n = rekey_in(
            &target,
            &moves(&[(
                "/h/.allele/workspaces/p/aaaa1111",
                "/h/.allele/sessions/p/aaaa1111",
            )]),
        )
        .unwrap();
        assert_eq!(n, 1);

        let v: Value = serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        assert!(v["projects"]["/h/.allele/workspaces/p/aaaa1111"].is_null());
        let moved = &v["projects"]["/h/.allele/sessions/p/aaaa1111"];
        assert_eq!(moved["hasTrustDialogAccepted"], json!(true));
        assert_eq!(moved["allowedTools"], json!(["Bash"]));
        assert_eq!(moved["lastSessionId"], json!("s1"));
        assert_eq!(
            v["projects"]["/other"]["hasTrustDialogAccepted"],
            json!(true)
        );
        assert_eq!(v["userID"], json!("u"));
    }

    #[test]
    fn rekey_into_an_existing_entry_keeps_its_fields_and_fills_gaps() {
        let mut root = json!({
            "projects": {
                "/old": { "allowedTools": ["Bash"], "lastSessionId": "old" },
                "/new": { "hasTrustDialogAccepted": true, "lastSessionId": "new" }
            }
        });
        let n = rekey_projects(&mut root, &moves(&[("/old", "/new")])).unwrap();
        assert_eq!(n, 1);
        assert!(root["projects"]["/old"].is_null());
        assert_eq!(root["projects"]["/new"]["lastSessionId"], json!("new"));
        assert_eq!(root["projects"]["/new"]["allowedTools"], json!(["Bash"]));
        assert_eq!(
            root["projects"]["/new"]["hasTrustDialogAccepted"],
            json!(true)
        );
    }

    #[test]
    fn rekey_is_a_no_op_on_a_rerun_and_leaves_the_file_untouched() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join(".claude.json");
        let body = r#"{"projects":{"/new":{"hasTrustDialogAccepted":true}}}"#;
        fs::write(&target, body).unwrap();
        let n = rekey_in(&target, &moves(&[("/old", "/new")])).unwrap();
        assert_eq!(n, 0);
        assert_eq!(fs::read_to_string(&target).unwrap(), body, "not rewritten");
    }

    #[test]
    fn rekey_without_a_claude_json_creates_nothing() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join(".claude.json");
        assert_eq!(rekey_in(&target, &moves(&[("/a", "/b")])).unwrap(), 0);
        assert!(!target.exists());
    }
}
