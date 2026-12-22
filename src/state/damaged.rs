//! State files that exist but cannot be read (DEV-1635).
//!
//! Such a file still says which sessions there are; Allele just cannot tell
//! what it says. Opened as empty and saved over, it would name none, and the
//! next launch's sweep would take every folder it listed for an abandoned one.
//!
//! So it is **set aside**: renamed, bytes untouched, to
//! `<name>.unreadable-<unix seconds>` beside it. The window then starts empty
//! and saves to the original name, so sessions made meanwhile are recorded
//! too. While a set-aside copy exists, on this launch or any later one, no
//! session folder is moved or swept ([`crate::clone::launch`]) and no archive
//! expires ([`crate::archive_retention`]). The user ends that by putting the
//! repaired file back, or by deleting it.

use std::io;
use std::path::{Path, PathBuf};

use super::{state_files, PersistedState};

/// What a set-aside copy has after the state file's own name.
const MARK: &str = ".unreadable-";

/// Read the state file a window is about to open and save to. A missing file
/// is an empty state. One that cannot be read is set aside first; when that
/// fails too, this is an error and the window must not open, since its first
/// save would replace the file.
pub fn open(path: &Path) -> Result<PersistedState, String> {
    PersistedState::try_load_from(path).or_else(|e| {
        tracing::error!("state file {e}");
        set_aside(path)
            .map(|_| PersistedState::default())
            .map_err(|aside| format!("{e}, and could not be set aside ({aside})"))
    })
}

/// Called before `path` is replaced by a save. A file that does not parse is
/// set aside; one that cannot be read at all may be fine, so the save is
/// refused.
pub(super) fn protect(path: &Path) -> io::Result<()> {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<PersistedState>(&bytes) {
            Ok(_) => Ok(()),
            Err(e) => {
                tracing::error!("state file {} is damaged ({e})", path.display());
                set_aside(path).map(|_| ())
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn set_aside(path: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("not a file name"))?
        .to_string_lossy();
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut copy = path.with_file_name(format!("{name}{MARK}{secs}"));
    // Never over an earlier copy: a rename would replace it.
    let mut n = 2;
    while copy.symlink_metadata().is_ok() {
        copy = path.with_file_name(format!("{name}{MARK}{secs}-{n}"));
        n += 1;
    }
    std::fs::rename(path, &copy)?;
    tracing::error!("set aside, unchanged, as {}", copy.display());
    Ok(copy)
}

/// The set-aside copies of the state file `path`, sorted.
pub fn copies_of(path: &Path) -> io::Result<Vec<PathBuf>> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(Vec::new());
    };
    let prefix = format!("{}{MARK}", name.to_string_lossy());
    set_aside_in(dir, |n| n.starts_with(&prefix))
}

/// Every set-aside copy: of `state_json`, and of any workspace's file.
pub fn all_copies(state_json: &Path, states_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut copies = copies_of(state_json)?;
    copies.extend(set_aside_in(states_dir, |n| {
        n.contains(&format!(".json{MARK}"))
    })?);
    Ok(copies)
}

fn set_aside_in(dir: &Path, is_copy: impl Fn(&str) -> bool) -> io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut copies = Vec::new();
    for entry in entries {
        let entry = entry?;
        if is_copy(&entry.file_name().to_string_lossy()) {
            copies.push(entry.path());
        }
    }
    copies.sort();
    Ok(copies)
}

/// Everything unresolved: set-aside copies, and state files that cannot be
/// read and have not been opened yet. An error means it cannot be told.
pub fn unresolved(state_json: &Path, states_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = all_copies(state_json, states_dir)?;
    found.extend(
        state_files(state_json, states_dir)?
            .into_iter()
            .filter(|f| PersistedState::try_load_from(f).is_err()),
    );
    Ok(found)
}

/// [`unresolved`] for the installed locations.
pub fn unresolved_installed() -> io::Result<Vec<PathBuf>> {
    match (
        crate::paths::state_file(),
        crate::paths::workspace_states_dir(),
    ) {
        (Some(state_json), Some(states_dir)) => unresolved(&state_json, &states_dir),
        _ => Ok(Vec::new()),
    }
}

/// The name of the state file that `file`, itself or a set-aside copy, is.
fn original_name(file: &Path) -> String {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    name.split(MARK).next().unwrap_or_default().to_string()
}

/// The workspace folder `file` belongs to; `None` for `state.json`.
pub fn workspace_folder(file: &Path, state_json: &Path) -> Option<String> {
    let name = original_name(file);
    if file.parent() == state_json.parent() {
        return None;
    }
    Some(name.strip_suffix(".json").unwrap_or(&name).to_string())
}

/// What the user is told about one unresolved `file` of `who`, a workspace's
/// name or "All projects".
pub fn notice(who: &str, file: &Path) -> String {
    format!(
        "{who}: Allele could not read its saved sessions. The file is kept, unchanged, at {}. \
         No session folder or archive is cleaned up while it is there. To bring the sessions \
         back, quit Allele, repair the file and save it as {}. If you delete it instead, the \
         folders of sessions listed only there move to the trash.",
        file.display(),
        original_name(file),
    )
}

/// The notice for a window opening the state file `path`, or `None` when no
/// copy of it was set aside, on this launch or an earlier one.
pub fn window_notice(who: &str, path: &Path) -> Option<String> {
    let copies = copies_of(path).unwrap_or_default();
    let notices: Vec<_> = copies.iter().map(|c| notice(who, c)).collect();
    (!notices.is_empty()).then(|| notices.join(" "))
}

// Gated by its own `#![cfg(test)]`, which the architecture tests read.
#[path = "damaged_tests.rs"]
mod tests;
