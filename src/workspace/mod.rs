//! Workspaces: named lists of projects, each with its own settings (DEV-1505).
//!
//! A workspace is one file in Allele's own folder, never in a project's:
//!
//! ```text
//! ~/.allele/workspaces/<folder>/workspace.toml
//! ```
//!
//! ```toml
//! name   = "PropertyNow"
//! colour = "blue"
//!
//! [settings]                    # overrides of Allele's values for this workspace
//! git_pull_before_new_session = false
//! rest_after_hours = 2
//!
//! [[project]]                   # one entry per project, in sidebar order
//! path = "/Users/…/propertynow-api"   # absolute, anywhere on disk
//! id   = "4f1c…"                      # what its sessions point at; written on first open
//! [project.settings]            # overrides of the workspace's values
//! remote = "upstream"
//! ```
//!
//! **A project can be in any number of workspaces.** Each workspace's entry
//! for it carries its own settings and is never synced with the others; only
//! `path` is shared. Changing an entry rewrites only its own workspace file.
//!
//! The model keeps both settings tables as the TOML it read
//! ([`toml::Table`]), not as typed structs. That is what makes a file
//! round-trip: a key this build does not know (a newer Allele's, or a typo)
//! is kept on save instead of being dropped, and a wrong-typed value costs
//! only that value, not the file. What the keys *mean*, and which scope may
//! set which, is [`resolve`]'s job.
//!
//! The folder holds only the file. `crate::clone::migrate` treats any
//! sub-directory of `~/.allele/workspaces/<x>/` as a session folder left over
//! from before DEV-1504 and moves it, so nothing here may create one.
//!
//! Each workspace opens in its own window (DEV-1506, `crate::startup::window`).
//! Its sessions live in `~/.allele/state/<folder>.json`, and the welcome
//! window's Recent list in `~/.allele/recent-workspaces.json` ([`recent`]).

// Parts of the loading and saving API are for DEV-1507 (the header menu) and
// DEV-1508 (bringing projects in).
#![allow(dead_code)]

pub mod bring_in;
pub mod recent;
pub mod resolve;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::{error, warn};

use crate::settings::ProjectSettings;

/// The file inside each workspace's folder.
pub const FILE_NAME: &str = "workspace.toml";

/// One workspace, as stored in its `workspace.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    /// The name people see. Its folder is [`folder_name`] of it.
    pub name: String,
    /// The header colour (W0). Free-form so a newer palette name survives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<String>,
    /// This workspace's overrides of Allele's settings, keyed as in
    /// `settings.json`. See [`resolve`] for what may be set here.
    #[serde(default, skip_serializing_if = "toml::Table::is_empty")]
    pub settings: toml::Table,
    /// The projects, in sidebar order.
    #[serde(default, rename = "project", skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<ProjectEntry>,
}

/// One project as one workspace sees it: a folder and that workspace's own
/// settings for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectEntry {
    /// The project's source folder: absolute, anywhere on disk. The only
    /// thing two workspaces' entries for one project share.
    pub path: PathBuf,
    /// The project's id in this workspace: what its sessions in the
    /// workspace's state file point at (DEV-1506). Written the first time the
    /// workspace opens when absent; DEV-1508 writes the id the project had in
    /// `settings.json`, so its sessions carry over unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The name shown in the sidebar. Absent, the folder's own name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The entry's own settings: [`ProjectSettings`] fields (`remote`,
    /// `terminals`, …) and overrides of the workspace's values, in one table.
    #[serde(default, skip_serializing_if = "toml::Table::is_empty")]
    pub settings: toml::Table,
}

impl ProjectEntry {
    /// An entry for `path` that sets nothing, so it follows its workspace.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            id: None,
            name: None,
            settings: toml::Table::new(),
        }
    }

    /// The name the sidebar shows: [`Self::name`], else the folder's name.
    pub fn display_name(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            self.path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.path.display().to_string())
        })
    }

    /// The entry's [`ProjectSettings`] fields, typed. A value of the wrong
    /// type is left at its default (and reported by [`Workspace::check`]);
    /// keys that are not project fields are not part of this view.
    pub fn project_settings(&self) -> ProjectSettings {
        resolve::project_settings_from_table(&self.settings)
    }

    /// Write `settings`' fields into the entry: set ones replace, unset ones
    /// are removed so the entry inherits again. Keys that are not
    /// [`ProjectSettings`] fields (overrides such as `rest_after_hours`
    /// written by hand, or keys this build does not know) are kept.
    pub fn set_project_settings(&mut self, settings: &ProjectSettings) {
        resolve::write_project_settings(&mut self.settings, settings);
    }
}

/// A workspace and the file it was read from or will be written to.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceFile {
    pub path: PathBuf,
    pub workspace: Workspace,
}

/// Why a `workspace.toml` could not be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceError {
    #[error("could not read {path}: {message}")]
    Read { path: PathBuf, message: String },
    /// Not TOML, or not shaped like a workspace. `toml`'s message names the
    /// line and column.
    #[error("{path} is not a valid workspace file: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("{path} has a blank name")]
    BlankName { path: PathBuf },
    #[error("a workspace name needs at least one letter or digit: {name:?}")]
    UnusableName { name: String },
    /// Two names can share a folder ("Trilogy Care", "trilogy-care"); the
    /// second is refused rather than written over the first.
    #[error("{path} already holds the workspace {other:?}")]
    FolderTaken { path: PathBuf, other: String },
    #[error("could not write {path}: {message}")]
    Write { path: PathBuf, message: String },
}

impl Workspace {
    /// A workspace with no projects and no overrides.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            colour: None,
            settings: toml::Table::new(),
            projects: Vec::new(),
        }
    }

    /// Parse a `workspace.toml`'s text. `path` is only for messages.
    pub fn from_toml(path: &Path, text: &str) -> Result<Self, WorkspaceError> {
        let ws: Self = toml::from_str(text).map_err(|e| WorkspaceError::Parse {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        if ws.name.trim().is_empty() {
            return Err(WorkspaceError::BlankName {
                path: path.to_path_buf(),
            });
        }
        Ok(ws)
    }

    /// Read and parse one `workspace.toml`.
    pub fn load(path: &Path) -> Result<Self, WorkspaceError> {
        let text = std::fs::read_to_string(path).map_err(|e| WorkspaceError::Read {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        Self::from_toml(path, &text)
    }

    /// The file's text. Comments in a hand-edited file are not kept.
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string(self)
    }

    /// Write to `path` atomically: a temp file beside it, then a rename, so a
    /// crash leaves either the old file or the new one, never half of one.
    /// Creates the folder. Writes nothing anywhere else, and in particular
    /// nothing into any project's folder.
    pub fn save_to(&self, path: &Path) -> Result<(), WorkspaceError> {
        let fail = |message: String| WorkspaceError::Write {
            path: path.to_path_buf(),
            message,
        };
        let text = self.to_toml().map_err(|e| fail(e.to_string()))?;
        let dir = path
            .parent()
            .ok_or_else(|| fail("the path has no folder".into()))?;
        std::fs::create_dir_all(dir).map_err(|e| fail(e.to_string()))?;
        let tmp = dir.join(format!(".{FILE_NAME}.tmp-{}", std::process::id()));
        if let Err(e) = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(fail(e.to_string()));
        }
        Ok(())
    }

    /// Where this workspace's file goes under `root` (normally
    /// [`crate::paths::workspaces_root`]).
    pub fn file_in(&self, root: &Path) -> Result<PathBuf, WorkspaceError> {
        let folder = folder_name(&self.name).ok_or_else(|| WorkspaceError::UnusableName {
            name: self.name.clone(),
        })?;
        Ok(root.join(folder).join(FILE_NAME))
    }

    /// Save under `root` at [`Self::file_in`], returning the path written.
    ///
    /// For a workspace not yet on disk. Refused when that file holds a
    /// workspace with another name, because two names can share a folder. A
    /// workspace that was loaded is saved back with [`Self::save_to`] at the
    /// path it came from ([`WorkspaceFile::path`]), so a rename keeps its file.
    pub fn save_in(&self, root: &Path) -> Result<PathBuf, WorkspaceError> {
        let path = self.file_in(root)?;
        if path.exists() {
            // Unreadable counts as taken: never write over what we cannot see.
            let other = Self::load(&path).map_or_else(|_| String::new(), |w| w.name);
            if other != self.name {
                return Err(WorkspaceError::FolderTaken { path, other });
            }
        }
        self.save_to(&path)?;
        Ok(path)
    }

    /// This workspace's entries for `path`. Normally one; a hand-edited file
    /// can list a folder twice, which [`Self::check`] reports.
    pub fn entries_for<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = &'a ProjectEntry> {
        self.projects.iter().filter(move |e| e.path == path)
    }

    /// The entry for `path`, if this workspace lists it.
    pub fn entry(&self, path: &Path) -> Option<&ProjectEntry> {
        self.projects.iter().find(|e| e.path == path)
    }

    /// The entry for `path`, mutably.
    pub fn entry_mut(&mut self, path: &Path) -> Option<&mut ProjectEntry> {
        self.projects.iter_mut().find(|e| e.path == path)
    }

    /// Give every entry without one an [`ProjectEntry::id`]. Returns whether
    /// any was added, so the caller knows to save the file.
    pub fn assign_ids(&mut self) -> bool {
        let mut added = false;
        for entry in &mut self.projects {
            if entry.id.as_deref().is_none_or(str::is_empty) {
                entry.id = Some(uuid::Uuid::new_v4().to_string());
                added = true;
            }
        }
        added
    }

    /// The header colour as `0xRRGGBB`: a palette name (`blue`, `teal`, …)
    /// or `#rrggbb`. `None` for no colour or one this build does not know.
    pub fn colour_rgb(&self) -> Option<u32> {
        colour_rgb(self.colour.as_deref()?)
    }

    /// Everything in the file that will be ignored, in words: settings a
    /// scope may not set, wrong-typed values, unknown keys, relative or
    /// repeated project paths. The file is still usable; these keys simply
    /// do not apply. [`load_all`] logs each one.
    pub fn check(&self) -> Vec<String> {
        let mut out: Vec<String> = resolve::check_workspace_table(&self.settings)
            .into_iter()
            .map(|w| format!("[settings] {w}"))
            .collect();
        for (i, entry) in self.projects.iter().enumerate() {
            let at = format!("[[project]] {} ({})", i + 1, entry.path.display());
            if !entry.path.is_absolute() {
                out.push(format!("{at}: path is not absolute, so it names no folder"));
            }
            if self.projects[..i].iter().any(|e| e.path == entry.path) {
                out.push(format!(
                    "{at}: listed again; the first entry for this folder is the one used"
                ));
            }
            out.extend(
                resolve::check_entry_table(&entry.settings)
                    .into_iter()
                    .map(|w| format!("{at}: {w}")),
            );
        }
        out
    }
}

/// The workspace colours by name (Catppuccin Mocha, the app's palette), as
/// `0xRRGGBB`.
pub const PALETTE: &[(&str, u32)] = &[
    ("blue", 0x89b4fa),
    ("lavender", 0xb4befe),
    ("sapphire", 0x74c7ec),
    ("sky", 0x89dceb),
    ("teal", 0x94e2d5),
    ("green", 0xa6e3a1),
    ("yellow", 0xf9e2af),
    ("peach", 0xfab387),
    ("maroon", 0xeba0ac),
    ("red", 0xf38ba8),
    ("mauve", 0xcba6f7),
    ("pink", 0xf5c2e7),
    ("flamingo", 0xf2cdcd),
    ("rosewater", 0xf5e0dc),
];

/// [`Workspace::colour_rgb`] for a colour as written in the file.
pub fn colour_rgb(colour: &str) -> Option<u32> {
    let colour = colour.trim();
    if let Some(hex) = colour.strip_prefix('#') {
        return (hex.len() == 6)
            .then(|| u32::from_str_radix(hex, 16).ok())
            .flatten();
    }
    PALETTE
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(colour))
        .map(|(_, rgb)| *rgb)
}

/// The folder a workspace called `name` lives in: lower-case, with every run
/// of characters that are not letters or digits turned into one `-`
/// ("Trilogy Care" → `trilogy-care`). `None` when nothing is left.
pub fn folder_name(name: &str) -> Option<String> {
    let mut out = String::with_capacity(name.len());
    for c in name.trim().chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    (!out.is_empty()).then_some(out)
}

/// Every workspace under a root, and every file that could not be used.
#[derive(Debug, Default)]
pub struct Loaded {
    /// In folder order.
    pub workspaces: Vec<WorkspaceFile>,
    /// One per `workspace.toml` that could not be read or parsed. Each is
    /// skipped on its own; the rest still load (compare DEV-428).
    pub problems: Vec<WorkspaceError>,
}

/// Load every workspace under [`crate::paths::workspaces_root`], which
/// follows `--sandbox`, `--home` and `ALLELE_HOME`.
pub fn load_installed() -> Loaded {
    crate::paths::workspaces_root()
        .map(|root| load_all(&root))
        .unwrap_or_default()
}

/// Load every `<root>/<folder>/workspace.toml`.
///
/// A folder without the file is not a workspace and is passed over quietly:
/// it may be a session folder the DEV-1504 move has not finished with. A
/// malformed file is reported (logged, and returned in
/// [`Loaded::problems`]) and skipped, without costing any other workspace.
/// A missing root is no workspaces, not an error.
pub fn load_all(root: &Path) -> Loaded {
    let mut loaded = Loaded::default();
    let Ok(dirs) = std::fs::read_dir(root) else {
        return loaded;
    };
    let mut files: Vec<PathBuf> = dirs
        .flatten()
        .filter(|d| d.file_type().is_ok_and(|t| t.is_dir()))
        .map(|d| d.path().join(FILE_NAME))
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    for path in files {
        match Workspace::load(&path) {
            Ok(workspace) => {
                for problem in workspace.check() {
                    warn!("workspace {}: {problem} — ignored", path.display());
                }
                if let Some(other) = loaded
                    .workspaces
                    .iter()
                    .find(|w| w.workspace.name == workspace.name)
                {
                    warn!(
                        "workspaces {} and {} are both called {:?}",
                        other.path.display(),
                        path.display(),
                        workspace.name
                    );
                }
                loaded.workspaces.push(WorkspaceFile { path, workspace });
            }
            Err(e) => {
                error!("{e} — this workspace is skipped; the others still load");
                loaded.problems.push(e);
            }
        }
    }
    loaded
}

mod tests;
