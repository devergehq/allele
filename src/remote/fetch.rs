//! A file that a session on another Mac names, brought to this one (DEV-2198).
//!
//! The viewing Mac asks for a path as the conversation writes it. Only the
//! host can say which file that is, so it is looked up there. Any file goes:
//! it needs `control`, and with that the session itself could be asked to read
//! it out. What arrives is a copy, kept apart from this Mac's own files.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};

use super::files::{send_pieces, Piece, MAX_FILE_BYTES};
use super::wire::Frame;

/// How long a copy stays on the viewing Mac.
const KEPT_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

// ── host ─────────────────────────────────────────────────────────────────

/// The file that `asked` names in a session that works in `root`, or why there
/// is none to send.
pub fn find(root: Option<&Path>, asked: &str) -> Result<PathBuf, String> {
    let path = crate::reader::deeplink::with_home(PathBuf::from(asked));
    let whole = match root {
        Some(root) => root.join(&path),
        None if path.is_absolute() => path.clone(),
        None => return Err("its session has no folder".into()),
    };
    let file = match whole.canonicalize() {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match root {
            Some(root) if path.is_relative() => named(root, &path)?,
            _ => return Err("it isn't there".into()),
        },
        Err(e) => return Err(e.to_string()),
    };
    let about = file.metadata().map_err(|e| e.to_string())?;
    if about.is_dir() {
        return Err("it is a folder".into());
    }
    // A pipe or a device would never end.
    if !about.is_file() {
        return Err("it isn't an ordinary file".into());
    }
    if about.len() > MAX_FILE_BYTES {
        return Err(too_large());
    }
    Ok(file)
}

/// Agents often shorten a path to its end, as for a session on this Mac.
fn named(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let files = crate::file_search::collect_files_result(root).unwrap_or_default();
    let mut same = files.into_iter().filter(|file| file.ends_with(path));
    match (same.next(), same.count()) {
        (None, _) => Err("it isn't there".into()),
        (Some(file), 0) => root.join(file).canonicalize().map_err(|e| e.to_string()),
        (Some(_), more) => Err(format!("{} files there have that name", more + 1)),
    }
}

fn too_large() -> String {
    format!("it is over {} MB", MAX_FILE_BYTES >> 20)
}

/// Answer one request: the file in pieces, or why not. `out` is written to the
/// stream between everything else, so a large file holds nothing up.
pub async fn answer(
    id: String,
    asked: String,
    root: Option<PathBuf>,
    out: tokio::sync::mpsc::Sender<Frame>,
) {
    let found = tokio::task::spawn_blocking(move || find(root.as_deref(), &asked)).await;
    let failed = match found {
        Ok(Ok(path)) => {
            let sent = send_pieces(&path, &id, |piece| {
                let out = out.clone();
                async move { out.send(Frame::FilePiece { piece }).await.is_ok() }
            });
            sent.await.err().flatten()
        }
        Ok(Err(why)) => Some(why),
        Err(e) => Some(e.to_string()),
    };
    if let Some(message) = failed {
        let _ = out.send(Frame::FileRefused { id, message }).await;
    }
}

// ── viewer ───────────────────────────────────────────────────────────────

/// What came of asking for a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// The path as it was asked for.
    pub asked: String,
    /// The copy on this Mac, or why there is none.
    pub file: Result<PathBuf, String>,
}

/// A file on its way here. What is there of it goes if the rest never comes.
pub struct Arriving {
    pub id: String,
    pub asked: String,
    copy: Option<(PathBuf, std::fs::File)>,
    bytes: u64,
}

impl Arriving {
    pub fn new(asked: &str) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            asked: asked.to_string(),
            copy: None,
            bytes: 0,
        }
    }

    /// Add a piece. The copy's path once it is whole.
    pub fn take(&mut self, piece: &Piece) -> Result<Option<PathBuf>, String> {
        let dir = crate::paths::fetched_dir().ok_or("there is no home folder")?;
        self.take_into(&dir, piece)
    }

    fn take_into(&mut self, dir: &Path, piece: &Piece) -> Result<Option<PathBuf>, String> {
        let data = STANDARD.decode(&piece.data);
        let data = data.map_err(|_| "it arrived damaged".to_string())?;
        self.bytes += data.len() as u64;
        // It may have grown since the other Mac looked.
        if self.bytes > MAX_FILE_BYTES {
            return Err(too_large());
        }
        let (_, file) = match &mut self.copy {
            Some(copy) => copy,
            None => {
                let copy = create(dir, &self.id, &piece.name);
                self.copy
                    .insert(copy.map_err(|e| format!("it could not be kept here: {e}"))?)
            }
        };
        let written = file.write_all(&data);
        written.map_err(|e| format!("it could not be kept here: {e}"))?;
        // Taken, so that dropping this leaves it.
        Ok(piece
            .last
            .then(|| self.copy.take().map(|(path, _)| path))
            .flatten())
    }
}

impl Drop for Arriving {
    fn drop(&mut self) {
        if let Some((path, _)) = self.copy.take() {
            super::files::remove(std::slice::from_ref(&path));
            let _ = path.parent().map(std::fs::remove_dir);
        }
    }
}

/// An empty file in a folder of its own, so it can keep its name. Of what the
/// other Mac says, only the last part of the name is used.
fn create(dir: &Path, id: &str, name: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    remove_old(dir);
    let folder = dir.join(id);
    let mut private = std::fs::DirBuilder::new();
    private.recursive(true).mode(0o700).create(&folder)?;
    let name = Path::new(name).file_name().unwrap_or("file".as_ref());
    let path = folder.join(name);
    let mut options = std::fs::OpenOptions::new();
    let file = options.write(true).create_new(true).mode(0o600);
    let file = file.open(&path)?;
    Ok((path, file))
}

fn remove_old(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let made = entry.metadata().and_then(|m| m.modified());
        if made.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > KEPT_FOR)) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(name: &str, data: &[u8], last: bool) -> Piece {
        Piece {
            id: "a".into(),
            name: name.into(),
            data: STANDARD.encode(data),
            last,
        }
    }

    #[test]
    fn a_path_is_looked_up_where_the_session_works() {
        let (work, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let work = work.path().canonicalize().unwrap();
        let other = other.path().canonicalize().unwrap();
        std::fs::create_dir_all(work.join("docs/old")).unwrap();
        for file in ["docs/loaf.md", "docs/crumb.md", "docs/old/crumb.md"] {
            std::fs::write(work.join(file), "x").unwrap();
        }
        std::fs::write(other.join("notes.md"), "x").unwrap();
        let find = |asked: &str| find(Some(&work), asked);

        assert_eq!(find("docs/loaf.md"), Ok(work.join("docs/loaf.md")));
        assert_eq!(find("loaf.md"), Ok(work.join("docs/loaf.md")), "shortened");
        let outside = other.join("notes.md");
        assert_eq!(find(outside.to_str().unwrap()), Ok(outside));
        assert!(find("crumb.md").unwrap_err().starts_with("2 files"));
        assert!(find("gone.md").unwrap_err().contains("isn't there"));
        assert!(find("/gone/a.md").unwrap_err().contains("isn't there"));
        assert!(find("docs").unwrap_err().contains("folder"));
        assert!(find("/dev/null").unwrap_err().contains("ordinary"));
        // The home folder, and not a folder called "~".
        assert!(find("~").unwrap_err().contains("folder"));

        let large = std::fs::File::create(work.join("large.bin")).unwrap();
        large.set_len(MAX_FILE_BYTES + 1).unwrap();
        assert!(find("large.bin").unwrap_err().contains("32 MB"));
    }

    #[test]
    fn a_copy_keeps_its_name_and_nothing_else_the_other_mac_says() {
        let dir = tempfile::tempdir().unwrap();
        for (name, kept) in [
            ("../../loaf.md", "loaf.md"),
            ("/etc/x", "x"),
            ("..", "file"),
        ] {
            let mut file = Arriving::new("loaf.md");
            assert_eq!(
                file.take_into(dir.path(), &piece(name, b"a", false)),
                Ok(None)
            );
            let path = file.take_into(dir.path(), &piece(name, b"b", true));
            let path = path.unwrap().unwrap();
            assert_eq!(path, dir.path().join(&file.id).join(kept));
            drop(file);
            assert_eq!(std::fs::read(&path).unwrap(), b"ab");
        }
    }

    #[test]
    fn half_a_file_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let mut file = Arriving::new("loaf.md");
        file.take_into(dir.path(), &piece("loaf.md", b"a", false))
            .unwrap();
        let path = dir.path().join(&file.id).join("loaf.md");
        assert!(path.exists());
        drop(file);
        assert!(!path.exists());
    }
}
