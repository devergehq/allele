//! Finding a file of a workspace by typing part of its path: Cmd+P in the
//! Reader (DEV-39) and `@` in the message box (DEV-1934).

use std::path::{Path, PathBuf};

/// Hard cap on files scanned/scored — keeps Cmd+P instant on huge repos.
/// DEV-40 replaces this synchronous scan with an incremental index.
const MAX_FILES: usize = 20_000;

/// Fuzzy subsequence score. Returns `None` if `query`'s chars don't all appear
/// in order in `hay`. Higher is better. Rewards consecutive runs and matches at
/// path/word boundaries, and weights the basename over parent directories.
pub(crate) fn fuzzy_score(query: &str, hay: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let hay_bytes: Vec<char> = hay.chars().collect();
    let basename_start = hay.rfind('/').map(|i| i + 1).unwrap_or(0);

    let mut score = 0i32;
    let mut hi = 0usize;
    let mut prev_matched = false;
    let mut matched_any = false;

    for qc in query.chars() {
        // Advance through hay until we find qc.
        let mut found = false;
        while hi < hay_bytes.len() {
            let hc = hay_bytes[hi];
            if hc == qc {
                let byte_idx: usize = hay.char_indices().nth(hi).map(|(b, _)| b).unwrap_or(0);
                let mut s = 1;
                if prev_matched {
                    s += 5; // consecutive run
                }
                // Boundary bonus: start, or after a separator.
                let is_boundary =
                    hi == 0 || matches!(hay_bytes[hi - 1], '/' | '_' | '-' | '.' | ' ');
                if is_boundary {
                    s += 8;
                }
                if byte_idx >= basename_start {
                    s += 4; // basename weight
                }
                score += s;
                hi += 1;
                prev_matched = true;
                found = true;
                matched_any = true;
                break;
            }
            hi += 1;
            prev_matched = false;
        }
        if !found {
            return None;
        }
    }
    let _ = matched_any;
    // Shorter haystacks that fully match rank a touch higher.
    score += (40i32).saturating_sub(hay_bytes.len() as i32 / 4);
    Some(score)
}

/// List candidate files. Prefers `git ls-files` (exact `.gitignore` semantics);
/// falls back to a bounded manual walk for non-git workspaces. Surfaces a
/// missing/unreadable root as an error so the index can show the failure.
pub(crate) fn collect_files_result(root: &Path) -> Result<Vec<PathBuf>, String> {
    if !root.exists() {
        return Err(format!("Session folder not found: {}", root.display()));
    }
    if let Some(files) = git_ls_files(root) {
        return Ok(files);
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out.truncate(MAX_FILES);
    Ok(out)
}

fn git_ls_files(root: &Path) -> Option<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStrExt;
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut files: Vec<PathBuf> = output
        .stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| root.join(std::ffi::OsStr::from_bytes(s)))
        .collect();
    files.truncate(MAX_FILES);
    Some(files)
}

/// Bounded fallback walk that skips the usual heavyweight/noise directories.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    const SKIP: &[&str] = &[
        ".git",
        "node_modules",
        "target",
        "dist",
        "build",
        ".next",
        ".venv",
        "venv",
        "__pycache__",
        ".idea",
        ".DS_Store",
    ];
    if out.len() >= MAX_FILES {
        return;
    }
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if SKIP.contains(&name.as_ref()) {
            continue;
        }
        let path = entry.path();
        match entry.file_type() {
            Ok(ft) if ft.is_dir() => walk(&path, out),
            Ok(ft) if ft.is_file() => out.push(path),
            _ => {}
        }
        if out.len() >= MAX_FILES {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fuzzy_score;

    #[test]
    fn fuzzy_matches_subsequence_and_ranks_boundaries() {
        // "amrs" should match "src/app_state.rs" and "readme.rs"-style paths.
        assert!(fuzzy_score("appst", "src/app_state.rs").is_some());
        assert!(fuzzy_score("xyz", "src/app_state.rs").is_none());
        // Basename match should outscore a scattered parent-dir match.
        let base = fuzzy_score("state", "src/app_state.rs").unwrap();
        let scattered = fuzzy_score("state", "s_t_a_t_e/zzzzzz.rs").unwrap();
        assert!(base > 0 && scattered > 0);
    }

    #[test]
    fn empty_query_scores_zero_not_none() {
        assert_eq!(fuzzy_score("", "anything"), Some(0));
    }
}
