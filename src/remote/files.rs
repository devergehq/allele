//! Files for a message to a session on another Mac (DEV-2018).
//!
//! The viewing Mac sends each file in pieces and then the message, which
//! names them. The host writes them where its own message box keeps what it
//! attaches, so the session reads them the same way. Only a host that offered
//! it in `conversation_open` is sent any.

use super::wire::Frame;
use crate::rich::attachments::{self, mention, with_mentions};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

/// The largest file one message can carry.
pub const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// What all files of a message may come to, and how many there may be.
const MAX_TOTAL_BYTES: u64 = 4 * MAX_FILE_BYTES;
const MAX_FILES: usize = 20;
/// Of a file, in one frame: base64 makes it a third longer.
const PIECE_BYTES: usize = 512 * 1024;

/// A file that a message names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentFile {
    pub id: String,
    /// A pasted image goes by its number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
}

/// A piece of a file on its way to the host, or from it (`fetch`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Piece {
    pub id: String,
    /// What the file is called on the Mac it comes from. A host uses only its
    /// extension.
    pub name: String,
    /// In base64.
    pub data: String,
    /// The file is whole with this piece.
    pub last: bool,
}

/// A file on this Mac, to go with a message.
#[derive(Debug, Clone)]
pub struct Outgoing {
    pub path: PathBuf,
    pub number: Option<u32>,
}

/// Send `files` a piece at a time through `send`, which is false once the
/// stream is gone. Returns how the message names them, or why not: `None` is
/// the stream.
pub async fn send_all<F, Fut>(
    files: Vec<Outgoing>,
    mut send: F,
) -> Result<Vec<SentFile>, Option<String>>
where
    F: FnMut(Frame) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let mut sent = Vec::new();
    for outgoing in files {
        let id = uuid::Uuid::new_v4().to_string();
        send_pieces(&outgoing.path, &id, |piece| send(Frame::SendFile { piece })).await?;
        sent.push(SentFile {
            id,
            number: outgoing.number,
        });
    }
    Ok(sent)
}

/// Send the file at `path` a piece at a time through `send`, as [`send_all`].
pub(super) async fn send_pieces<F, Fut>(
    path: &Path,
    id: &str,
    mut send: F,
) -> Result<(), Option<String>>
where
    F: FnMut(Piece) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let name = file_name(path);
    let failed = |e: std::io::Error| Some(format!("could not read {name}: {e}"));
    let mut file = std::fs::File::open(path).map_err(failed)?;
    loop {
        let read = tokio::task::spawn_blocking(move || {
            let mut piece = Vec::with_capacity(PIECE_BYTES);
            let read = (&mut file).take(PIECE_BYTES as u64).read_to_end(&mut piece);
            (file, read.map(|_| piece))
        });
        let (rest, piece) = read.await.map_err(|e| Some(e.to_string()))?;
        file = rest;
        let piece = piece.map_err(failed)?;
        let last = piece.len() < PIECE_BYTES;
        let piece = Piece {
            id: id.to_string(),
            name: name.clone(),
            data: STANDARD.encode(piece),
            last,
        };
        if !send(piece).await {
            return Err(None);
        }
        if last {
            return Ok(());
        }
    }
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

struct Incoming {
    path: PathBuf,
    bytes: u64,
    whole: bool,
}

/// The files one viewing Mac has sent and no message has taken yet. What is
/// left when the stream ends is deleted.
pub struct Inbox {
    dir: Option<PathBuf>,
    files: HashMap<String, Incoming>,
    /// Why the next message cannot have its files.
    failed: Option<String>,
}

impl Inbox {
    pub fn new(session_id: &str) -> Self {
        Self::within(attachments::attachments_dir(session_id))
    }

    fn within(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            files: HashMap::new(),
            failed: None,
        }
    }

    pub fn take(&mut self, piece: Piece) {
        if self.failed.is_some() {
            return;
        }
        if let Err(why) = self.write(piece) {
            self.clear();
            self.failed = Some(why);
        }
    }

    fn write(&mut self, piece: Piece) -> Result<(), String> {
        let data = STANDARD.decode(&piece.data);
        let data = data.map_err(|_| "a file arrived damaged".to_string())?;
        let size = data.len() as u64;
        let total: u64 = self.files.values().map(|f| f.bytes).sum();
        if total + size > MAX_TOTAL_BYTES {
            let most = MAX_TOTAL_BYTES >> 20;
            return Err(format!("the files are over {most} MB together"));
        }
        if !self.files.contains_key(&piece.id) {
            if self.files.len() >= MAX_FILES {
                return Err(format!("there are over {MAX_FILES} files"));
            }
            let dir = self.dir.as_ref().ok_or("there is no home folder")?;
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            // Named here: nothing the other Mac says picks the place.
            let path = attachments::new_path(dir, Path::new(&piece.name));
            let file = Incoming {
                path,
                bytes: 0,
                whole: false,
            };
            self.files.insert(piece.id.clone(), file);
        }
        let Some(file) = self.files.get_mut(&piece.id) else {
            return Err("a file was lost".into());
        };
        if file.whole {
            return Err("a file arrived twice".into());
        }
        file.bytes += size;
        if file.bytes > MAX_FILE_BYTES {
            return Err(format!("a file is over {} MB", MAX_FILE_BYTES >> 20));
        }
        let mut options = std::fs::OpenOptions::new();
        let open = options.create(true).append(true).open(&file.path);
        let written = open.and_then(|mut f| f.write_all(&data));
        written.map_err(|e| format!("a file could not be written: {e}"))?;
        file.whole = piece.last;
        Ok(())
    }

    /// `text` as the session gets it, naming `files`, and where they are.
    /// Taken either way, so the next message starts with none.
    pub fn message(
        &mut self,
        text: String,
        files: &[SentFile],
    ) -> Result<(String, Vec<PathBuf>), String> {
        let failed = self.failed.take();
        if files.is_empty() {
            return Ok((text, Vec::new()));
        }
        if let Some(why) = failed {
            return Err(why);
        }
        let whole = |f: &SentFile| self.files.get(&f.id).is_some_and(|f| f.whole);
        if !files.iter().all(whole) {
            self.clear();
            return Err("not all of the files arrived".into());
        }
        let (mut mentions, mut paths) = (Vec::new(), Vec::new());
        for file in files {
            if let Some(incoming) = self.files.remove(&file.id) {
                mentions.push(mention(&incoming.path, file.number));
                paths.push(incoming.path);
            }
        }
        // What it doesn't name, nothing will.
        self.clear();
        Ok((with_mentions(&mentions, &text), paths))
    }

    pub fn clear(&mut self) {
        let paths = self.files.drain().map(|(_, f)| f.path).collect::<Vec<_>>();
        remove(&paths);
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        self.clear();
    }
}

pub fn remove(paths: &[PathBuf]) {
    for path in paths {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!("remote: could not remove {}: {e}", path.display());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(id: &str, name: &str, data: &[u8], last: bool) -> Piece {
        Piece {
            id: id.into(),
            name: name.into(),
            data: STANDARD.encode(data),
            last,
        }
    }

    fn named(id: &str, number: Option<u32>) -> SentFile {
        SentFile {
            id: id.into(),
            number,
        }
    }

    fn left(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |d| d.count())
    }

    #[tokio::test]
    async fn a_file_arrives_as_it_left() {
        let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut inbox = Inbox::within(Some(to.path().into()));
        // Over a piece, exactly one, and none at all.
        let sizes = [PIECE_BYTES * 2 + 7, PIECE_BYTES, 0];
        let files = sizes.iter().enumerate().map(|(ix, size)| {
            let path = from.path().join(format!("{ix}.png"));
            let bytes: Vec<u8> = (0..*size).map(|b| (b % 251) as u8).collect();
            std::fs::write(&path, bytes).unwrap();
            let number = (ix == 0).then_some(1);
            Outgoing { path, number }
        });
        let files: Vec<_> = files.collect();
        let sent = send_all(files.clone(), |frame| {
            let Frame::SendFile { piece } = frame else {
                panic!("{frame:?}")
            };
            inbox.take(piece);
            std::future::ready(true)
        });
        let sent = sent.await.unwrap();
        let (text, paths) = inbox.message("look".into(), &sent).unwrap();
        for (file, path) in files.iter().zip(&paths) {
            let same = std::fs::read(&file.path).unwrap() == std::fs::read(path).unwrap();
            assert!(same, "{path:?}");
        }
        let path = |ix: usize| paths[ix].display();
        let (a, b, c) = (path(0), path(1), path(2));
        assert_eq!(text, format!("Image 1: @{a}\n@{b}\n@{c}\nlook"));
        drop(inbox);
        assert_eq!(left(to.path()), 3, "the message has them now");
    }

    #[test]
    fn a_name_cannot_pick_the_place() {
        let dir = tempfile::tempdir().unwrap();
        let mut inbox = Inbox::within(Some(dir.path().join("s")));
        for (ix, name) in ["../../x.sh", "/etc/passwd", "a.p/n\0g", ""]
            .iter()
            .enumerate()
        {
            inbox.take(piece(&format!("../{ix}"), name, b"x", true));
        }
        assert_eq!(left(&dir.path().join("s")), 4);
        assert_eq!(left(dir.path()), 1);
    }

    #[test]
    fn a_message_goes_with_all_its_files_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let mut inbox = Inbox::within(Some(dir.path().into()));
        inbox.take(piece("a", "a.txt", b"x", true));
        inbox.take(piece("b", "b.txt", b"x", false));
        let both = [named("a", None), named("b", None)];
        assert!(inbox.message("look".into(), &both).is_err());
        assert_eq!(left(dir.path()), 0);

        // Too many, then a message with none, then one that is fine.
        for ix in 0..=MAX_FILES {
            inbox.take(piece(&ix.to_string(), "a.txt", b"x", true));
        }
        let why = inbox.message("look".into(), &[named("0", None)]);
        assert!(why.unwrap_err().contains("20 files"));
        assert_eq!(left(dir.path()), 0);
        inbox.take(piece("c", "c.txt", b"x", true));
        assert!(inbox.message("look".into(), &[named("c", None)]).is_ok());

        let mut big = vec![0; MAX_FILE_BYTES as usize];
        inbox.take(piece("d", "d.txt", &big, false));
        inbox.take(piece("d", "d.txt", b"x", true));
        let why = inbox.message("look".into(), &[named("d", None)]);
        assert!(why.unwrap_err().contains("32 MB"));
        big.truncate(8);
        inbox.take(piece("e", "e.txt", &big, true));
        inbox.take(piece("e", "e.txt", &big, true));
        assert!(inbox.message("look".into(), &[named("e", None)]).is_err());

        inbox.take(piece("f", "f.txt", b"x", true));
        drop(inbox);
        assert_eq!(left(dir.path()), 1, "only the message's own is left");
    }
}
