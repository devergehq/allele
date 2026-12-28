//! Bringing the projects in `settings.json` into workspaces, once (DEV-1508, W5).
//!
//! Before workspaces, every project was registered in `settings.json` and
//! every session lived in `~/.allele/state.json`. A workspace window reads
//! neither: it shows its `workspace.toml`'s entries and the sessions in its
//! own `~/.allele/state/<folder>.json`. This module is the one-time bridge.
//!
//! ```text
//!   settings.json projects ──▶ Grid ──(ticks)──▶ apply
//!                                                 │
//!   ~/.allele/workspaces/<folder>/workspace.toml ◀┤  one per column with a tick
//!   ~/.allele/state/<folder>.json                ◀┤  sessions of the projects whose
//!                                                 │  first tick is that column
//!   ~/.allele/projects-brought-in.json           ◀┤  the "done" marker
//!   ~/.allele/state.json                         ◀┘  what was left behind
//! ```
//!
//! **The grid.** One row per project, one column per workspace. Each project
//! is pre-ticked into the column for the folder it lives in
//! (`~/Sites/clients/lighthouse/api` → *Lighthouse*); that is only a
//! suggestion. A project ticked into several columns gets an entry in each,
//! each starting from a copy of its current [`ProjectSettings`].
//!
//! **Sessions go with one entry.** The first column a project was ticked into
//! keeps the project's id from `settings.json`, so its sessions, archives,
//! scratch-pad history and group order move there unchanged. Its other
//! entries get fresh ids and start empty: nothing shows twice.
//!
//! **Nothing is deleted.** `settings.json` is never written. A project left
//! unticked keeps its sessions in `state.json`; the welcome window keeps the
//! all-projects window reachable while any such project still holds sessions.
//! `state.json` is copied beside itself before it is trimmed.
//!
//! [`ProjectSettings`]: crate::settings::ProjectSettings

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{folder_name, ProjectEntry, Workspace, FILE_NAME};
use crate::reopen::{Batch, Guard, ReopenRecord};
use crate::settings::ProjectSave;
use crate::state::PersistedState;

/// Colours handed to new columns in order (names from [`super::PALETTE`]),
/// chosen so neighbouring columns are easy to tell apart.
const COLUMN_COLOURS: &[&str] = &[
    "blue",
    "mauve",
    "teal",
    "peach",
    "yellow",
    "pink",
    "sapphire",
    "green",
    "maroon",
    "lavender",
    "sky",
    "flamingo",
    "red",
    "rosewater",
];

/// One column of the grid: a workspace to create, or one to add to.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    /// The workspace's name, as typed. Its folder is [`folder_name`] of it.
    pub name: String,
    /// A [`super::PALETTE`] name.
    pub colour: Option<String>,
}

/// One row of the grid: a project from `settings.json`.
#[derive(Debug, Clone)]
pub struct Row {
    pub project: ProjectSave,
    /// Its sessions in `state.json`.
    pub sessions: usize,
    /// Its archived sessions in `state.json`.
    pub archives: usize,
    /// The folder it lives in; rows are grouped by it.
    pub folder: PathBuf,
    /// Column indices it is ticked into, in the order they were ticked. The
    /// first keeps its sessions.
    pub ticks: Vec<usize>,
}

impl Row {
    /// The column that keeps this project's sessions, if any is ticked.
    pub fn home(&self) -> Option<usize> {
        self.ticks.first().copied()
    }
}

/// A workspace that already exists, so a column with its folder adds to it
/// instead of creating it.
#[derive(Debug, Clone, PartialEq)]
pub struct Existing {
    pub folder: String,
    pub name: String,
    pub colour: Option<String>,
    pub file: PathBuf,
}

/// The tick grid (W5).
#[derive(Debug, Clone)]
pub struct Grid {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    /// Workspaces on disk when the grid was built.
    pub existing: Vec<Existing>,
}

/// What the footer counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// Columns with at least one tick: the workspaces saving writes.
    pub workspaces: usize,
    /// Ticks: the entries saving writes.
    pub entries: usize,
    pub projects: usize,
    /// Projects with at least one tick.
    pub placed: usize,
}

impl Summary {
    /// "5 workspaces · 39 entries from 38 projects · every project placed".
    pub fn footer(&self) -> String {
        let left_out = self.projects - self.placed;
        let tail = match left_out {
            0 => "every project placed".to_string(),
            n => format!(
                "{} not in a workspace yet",
                plural(n, "project", "projects")
            ),
        };
        format!(
            "{} · {} from {} · {tail}",
            plural(self.workspaces, "workspace", "workspaces"),
            plural(self.entries, "entry", "entries"),
            plural(self.projects, "project", "projects"),
        )
    }
}

/// "1 project", "3 projects".
pub fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// A folder's name as a workspace name: words split on `-`, `_`, `.` and
/// spaces, each capitalised ("bakery-goods" → "Bakery Goods").
pub fn suggested_name(folder: &str) -> String {
    folder
        .split(['-', '_', '.', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The folder a project lives in, and the column key it suggests.
fn parent_of(project: &ProjectSave) -> (PathBuf, Option<String>) {
    let parent = project
        .source_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let key = parent
        .file_name()
        .and_then(|n| folder_name(&n.to_string_lossy()));
    (parent, key)
}

impl Grid {
    /// The grid as first shown: a column per folder the projects live in,
    /// each project pre-ticked into its folder's column. Folders with the
    /// same name share a column (`~/Sites/clients/deverge` and
    /// `~/Documents/Deverge` both suggest *Deverge*), and a folder matching a
    /// workspace that exists already suggests that workspace.
    pub fn suggest(
        projects: &[ProjectSave],
        state: &PersistedState,
        existing: Vec<Existing>,
    ) -> Self {
        let mut sessions: HashMap<&str, usize> = HashMap::new();
        for s in &state.sessions {
            *sessions.entry(s.project_id.as_str()).or_default() += 1;
        }
        let mut archives: HashMap<&str, usize> = HashMap::new();
        for a in &state.archived_sessions {
            *archives.entry(a.project_id.as_str()).or_default() += 1;
        }

        // Column keys by how many projects suggest them, most first.
        let mut keys: Vec<(String, String, usize)> = Vec::new(); // (key, name, count)
        let parents: Vec<(PathBuf, String)> = projects
            .iter()
            .map(|p| {
                let (parent, key) = parent_of(p);
                (parent, key.unwrap_or_else(|| "projects".into()))
            })
            .collect();
        for (parent, key) in &parents {
            if let Some(k) = keys.iter_mut().find(|(k, _, _)| k == key) {
                k.2 += 1;
                continue;
            }
            let name = existing
                .iter()
                .find(|e| &e.folder == key)
                .map(|e| e.name.clone())
                .unwrap_or_else(|| {
                    let raw = parent
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    match suggested_name(&raw) {
                        n if n.is_empty() => "Projects".into(),
                        n => n,
                    }
                });
            keys.push((key.clone(), name, 1));
        }
        keys.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
        });

        let mut grid = Grid {
            columns: Vec::new(),
            rows: Vec::new(),
            existing,
        };
        for (_, name, _) in &keys {
            grid.push_column(name.clone());
        }
        let mut rows: Vec<Row> = projects
            .iter()
            .zip(parents)
            .map(|(project, (folder, key))| Row {
                sessions: sessions.get(project.id.as_str()).copied().unwrap_or(0),
                archives: archives.get(project.id.as_str()).copied().unwrap_or(0),
                folder,
                ticks: keys
                    .iter()
                    .position(|(k, _, _)| *k == key)
                    .into_iter()
                    .collect(),
                project: project.clone(),
            })
            .collect();
        // Grouped by column, then by folder, then by name.
        rows.sort_by(|a, b| {
            a.ticks
                .cmp(&b.ticks)
                .then_with(|| a.folder.cmp(&b.folder))
                .then_with(|| {
                    a.project
                        .name
                        .to_lowercase()
                        .cmp(&b.project.name.to_lowercase())
                })
        });
        grid.rows = rows;
        grid
    }

    /// The workspace on disk that a column named `name` would add to: one
    /// kept in the folder that name gives, or one already called that name
    /// (a workspace in `deverge/` renamed "Deverge HQ" by hand).
    pub fn existing_for(&self, name: &str) -> Option<&Existing> {
        let folder = folder_name(name)?;
        let name = name.trim();
        self.existing
            .iter()
            .find(|e| e.folder == folder)
            .or_else(|| {
                self.existing
                    .iter()
                    .find(|e| e.name.trim().eq_ignore_ascii_case(name))
            })
    }

    /// Add a column, coloured as an existing workspace of that folder is, or
    /// with the next unused colour. Returns its index.
    fn push_column(&mut self, name: String) -> usize {
        let colour = match self.existing_for(&name) {
            Some(e) => e.colour.clone(),
            None => {
                let used: HashSet<&str> = self
                    .columns
                    .iter()
                    .filter_map(|c| c.colour.as_deref())
                    .chain(self.existing.iter().filter_map(|e| e.colour.as_deref()))
                    .collect();
                let next = COLUMN_COLOURS
                    .iter()
                    .find(|c| !used.contains(**c))
                    .or_else(|| COLUMN_COLOURS.get(self.columns.len() % COLUMN_COLOURS.len()));
                next.map(|c| (*c).to_string())
            }
        };
        self.columns.push(Column { name, colour });
        self.columns.len() - 1
    }

    /// *+ Workspace*: a new empty column named "Workspace", "Workspace 2", ….
    pub fn add_column(&mut self) -> usize {
        let taken = |n: &str| {
            let folder = folder_name(n);
            self.columns.iter().any(|c| folder_name(&c.name) == folder)
        };
        let mut name = "Workspace".to_string();
        let mut i = 2;
        while taken(&name) {
            name = format!("Workspace {i}");
            i += 1;
        }
        self.push_column(name)
    }

    /// Tick or untick `row` in `column`. A new tick goes last, so the column
    /// that keeps the sessions changes only when its own tick is removed.
    pub fn toggle(&mut self, row: usize, column: usize) {
        let Some(r) = self.rows.get_mut(row) else {
            return;
        };
        if let Some(at) = r.ticks.iter().position(|c| *c == column) {
            r.ticks.remove(at);
        } else if column < self.columns.len() {
            r.ticks.push(column);
        }
    }

    /// Projects ticked into `column`.
    pub fn count_in(&self, column: usize) -> usize {
        self.rows
            .iter()
            .filter(|r| r.ticks.contains(&column))
            .count()
    }

    pub fn summary(&self) -> Summary {
        Summary {
            workspaces: (0..self.columns.len())
                .filter(|c| self.count_in(*c) > 0)
                .count(),
            entries: self.rows.iter().map(|r| r.ticks.len()).sum(),
            projects: self.rows.len(),
            placed: self.rows.iter().filter(|r| !r.ticks.is_empty()).count(),
        }
    }

    /// Why saving is refused, in words; empty when it can go ahead. Only
    /// columns with a tick are checked: an empty column is not saved.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen: HashMap<String, &str> = HashMap::new();
        for (i, column) in self.columns.iter().enumerate() {
            if self.count_in(i) == 0 {
                continue;
            }
            let target = match self.existing_for(&column.name) {
                Some(e) => Some(e.folder.clone()),
                None => folder_name(&column.name),
            };
            match target {
                None => out.push(format!(
                    "Column {} needs a name with a letter or a digit.",
                    i + 1
                )),
                Some(folder) => {
                    if let Some(other) = seen.insert(folder, &column.name) {
                        out.push(format!(
                            "\u{201c}{other}\u{201d} and \u{201c}{}\u{201d} would be the same workspace; rename one.",
                            column.name
                        ));
                    }
                }
            }
        }
        out
    }

    /// Where `column` saves: its folder and `workspace.toml` under
    /// `workspaces_root`, or the existing workspace it adds to. `None` for a
    /// name with no letter or digit. [`apply`] writes here, and the welcome
    /// window checks these against open windows before saving, since a
    /// workspace made after the grid opened is not in [`Grid::existing`].
    pub fn target(&self, column: usize, workspaces_root: &Path) -> Option<(String, PathBuf)> {
        let c = self.columns.get(column)?;
        match self.existing_for(&c.name) {
            Some(e) => Some((e.folder.clone(), e.file.clone())),
            None => {
                let folder = folder_name(&c.name)?;
                let file = workspaces_root.join(&folder).join(FILE_NAME);
                Some((folder, file))
            }
        }
    }

    /// [`Self::target`]'s file for every column with a tick.
    pub fn target_files(&self, workspaces_root: &Path) -> Vec<PathBuf> {
        (0..self.columns.len())
            .filter(|c| self.count_in(*c) > 0)
            .filter_map(|c| self.target(c, workspaces_root).map(|(_, f)| f))
            .collect()
    }
}

/// Where [`apply`] reads and writes. [`Targets::installed`] in the app; a temp
/// folder in tests.
#[derive(Debug, Clone)]
pub struct Targets {
    /// `~/.allele/workspaces`.
    pub workspaces_root: PathBuf,
    /// `~/.allele/state`.
    pub states_dir: PathBuf,
    /// `~/.allele/state.json`.
    pub state_json: PathBuf,
    /// `~/.allele/projects-brought-in.json`.
    pub marker: PathBuf,
}

impl Targets {
    /// The real paths, which follow `--sandbox`, `--home` and `ALLELE_HOME`.
    pub fn installed() -> Option<Self> {
        Some(Self {
            workspaces_root: crate::paths::workspaces_root()?,
            states_dir: crate::paths::workspace_states_dir()?,
            state_json: crate::paths::state_file()?,
            marker: crate::paths::brought_in_file()?,
        })
    }
}

/// The marker [`apply`] writes. Its presence means the offer is not made
/// again; its contents record what was done, for whoever looks later.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BroughtIn {
    /// Seconds since the epoch.
    pub at: u64,
    /// The `workspace.toml` files written.
    pub workspaces: Vec<PathBuf>,
    /// Ids (from `settings.json`) of the projects given at least one entry.
    pub placed: Vec<String>,
    /// Ids of the projects left unticked. They stay in `settings.json`, and
    /// their sessions in `state.json`.
    pub left_out: Vec<String>,
    /// Sessions moved out of `state.json`.
    pub sessions_moved: usize,
}

impl BroughtIn {
    pub fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }
}

/// Whether the projects have been brought in already: the marker exists.
pub fn done(marker: &Path) -> bool {
    marker.exists()
}

/// Whether the offer is made: `settings.json` lists projects and they have
/// not been brought in.
pub fn offered(settings_projects: &[ProjectSave], marker: &Path) -> bool {
    !settings_projects.is_empty() && !done(marker)
}

/// Whether `state` holds sessions or archives of any of `projects`. After
/// [`apply`], only projects left unticked can match.
pub fn holds_sessions_of(state: &PersistedState, projects: &[ProjectSave]) -> bool {
    let ids: HashSet<&str> = projects.iter().map(|p| p.id.as_str()).collect();
    state
        .sessions
        .iter()
        .any(|s| ids.contains(s.project_id.as_str()))
        || state
            .archived_sessions
            .iter()
            .any(|a| ids.contains(a.project_id.as_str()))
}

/// Read a state file, refusing one that exists but does not parse:
/// [`PersistedState::load_from`] would read it as empty, and trimming that
/// would write the empty state over sessions that could still be recovered.
/// Refused too while a damaged copy of it is set aside (DEV-1635): the
/// sessions in that copy would be left behind.
pub fn read_state(path: &Path) -> Result<PersistedState, String> {
    let copies = crate::state::damaged::copies_of(path).map_err(|e| e.to_string())?;
    if let Some(copy) = copies.first() {
        return Err(format!(
            "{} is damaged and has to be repaired or deleted first; nothing was changed",
            copy.display()
        ));
    }
    PersistedState::try_load_from(path).map_err(|e| format!("{e}; nothing was changed"))
}

/// Move what belongs to the projects in `ids` from `from` into `into`:
/// sessions, archives, scratch-pad history and sidebar group order, with
/// each item's `project_id` rewritten to the value `ids` maps it to. Items
/// `into` already holds (by id) are dropped from `from` without being added
/// twice, so running this again after a crash is harmless. Returns how many
/// sessions moved.
///
/// Also the step Add project… needs for a project left out of the grid
/// (DEV-1507): move its state from `state.json` into the workspace's.
pub fn move_project_state(
    from: &mut PersistedState,
    into: &mut PersistedState,
    ids: &HashMap<String, String>,
) -> usize {
    let mut moved = 0;
    let have: HashSet<String> = into.sessions.iter().map(|s| s.id.clone()).collect();
    for mut s in std::mem::take(&mut from.sessions) {
        match ids.get(&s.project_id) {
            Some(to) => {
                if !have.contains(&s.id) {
                    s.project_id = to.clone();
                    into.sessions.push(s);
                }
                moved += 1;
            }
            None => from.sessions.push(s),
        }
    }

    let have: HashSet<String> = into
        .archived_sessions
        .iter()
        .map(|a| a.id.clone())
        .collect();
    for mut a in std::mem::take(&mut from.archived_sessions) {
        match ids.get(&a.project_id) {
            Some(to) => {
                if !have.contains(&a.id) {
                    a.project_id = to.clone();
                    into.archived_sessions.push(a);
                }
            }
            None => from.archived_sessions.push(a),
        }
    }

    let have: HashSet<String> = into
        .scratch_pad_history
        .iter()
        .map(|e| e.id.clone())
        .collect();
    for mut e in std::mem::take(&mut from.scratch_pad_history) {
        match ids.get(&e.project_id) {
            Some(to) => {
                if !have.contains(&e.id) {
                    e.project_id = to.clone();
                    into.scratch_pad_history.push(e);
                }
            }
            None => from.scratch_pad_history.push(e),
        }
    }
    // Newest first across projects, as the scratch pad expects.
    into.scratch_pad_history
        .sort_by(|a, b| b.created_at.cmp(&a.created_at));

    for mut g in std::mem::take(&mut from.project_group_order) {
        match ids.get(&g.project_id) {
            Some(to) => {
                if !into.project_group_order.iter().any(|o| &o.project_id == to) {
                    g.project_id = to.clone();
                    into.project_group_order.push(g);
                }
            }
            None => from.project_group_order.push(g),
        }
    }

    for mut order in std::mem::take(&mut from.project_row_order) {
        match ids.get(&order.project_id) {
            Some(to) => {
                if !into.project_row_order.iter().any(|o| &o.project_id == to) {
                    order.project_id = to.clone();
                    into.project_row_order.push(order);
                }
            }
            None => from.project_row_order.push(order),
        }
    }

    // The session that was last in front, and what an orderly quit asked to
    // reopen, follow their sessions.
    let moved_ids: HashSet<String> = into.sessions.iter().map(|s| s.id.clone()).collect();
    if let Some(last) = from.last_active_session_id.clone() {
        if moved_ids.contains(&last) {
            if into.last_active_session_id.is_none() {
                into.last_active_session_id = Some(last);
            }
            from.last_active_session_id = None;
        }
    }
    if let Some(record) = from.reopen.as_mut() {
        let carried = ReopenRecord {
            tick: record.tick,
            quit: record.quit.as_ref().and_then(|b| keep(b, &moved_ids, true)),
            guard: record.guard.as_ref().and_then(|g| {
                keep(&g.batch, &moved_ids, true).map(|batch| Guard {
                    since: g.since,
                    batch,
                })
            }),
            // The crash guard for carrying on (DEV-1501) goes with what it
            // guards, or the workspace would carry the same sessions on again.
            carried_on_at: record.carried_on_at,
        };
        if into.reopen.is_none() && (carried.quit.is_some() || carried.guard.is_some()) {
            into.reopen = Some(carried);
        }
        let left = |b: &Batch| keep(b, &moved_ids, false);
        record.quit = record.quit.as_ref().and_then(left);
        record.guard = record.guard.as_ref().and_then(|g| {
            left(&g.batch).map(|batch| Guard {
                since: g.since,
                batch,
            })
        });
    }
    moved
}

/// `batch` with only the ids in `ids` (`inside`) or only those not in it;
/// `None` when no id is left.
fn keep(batch: &Batch, ids: &HashSet<String>, inside: bool) -> Option<Batch> {
    let pick = |list: &[String]| -> Vec<String> {
        list.iter()
            .filter(|id| ids.contains(*id) == inside)
            .cloned()
            .collect()
    };
    let out = Batch {
        ids: pick(&batch.ids),
        mid_task: pick(&batch.mid_task),
        finished: pick(&batch.finished),
        quit_at: batch.quit_at,
        carry_on: batch.carry_on,
    };
    (!out.ids.is_empty()).then_some(out)
}

/// Remove from `legacy` every session, archive and scratch-pad note that a
/// workspace state file in `states_dir` already holds. Not lost: it is in
/// that workspace.
fn drop_held_elsewhere(legacy: &mut PersistedState, states_dir: &Path) -> Result<(), String> {
    let mut sessions = HashSet::new();
    let mut archives = HashSet::new();
    let mut notes = HashSet::new();
    let files = std::fs::read_dir(states_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"));
    for file in files {
        let state = read_state(&file)?;
        sessions.extend(state.sessions.into_iter().map(|s| s.id));
        archives.extend(state.archived_sessions.into_iter().map(|a| a.id));
        notes.extend(state.scratch_pad_history.into_iter().map(|n| n.id));
    }
    legacy.sessions.retain(|s| !sessions.contains(&s.id));
    legacy
        .archived_sessions
        .retain(|a| !archives.contains(&a.id));
    legacy
        .scratch_pad_history
        .retain(|n| !notes.contains(&n.id));
    Ok(())
}

/// What [`apply`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// The `workspace.toml` files written, in column order.
    pub files: Vec<PathBuf>,
    pub record: BroughtIn,
}

/// One column's workspace as it will be written.
struct Planned {
    file: PathBuf,
    state_file: PathBuf,
    workspace: Workspace,
    /// Legacy project id → the id its sessions point at in this workspace.
    homes: HashMap<String, String>,
}

/// Save the grid: write each ticked column's `workspace.toml`, move each
/// project's sessions into the state file of the first workspace it was
/// ticked into, write the marker, and trim `state.json`.
///
/// Refused, with nothing written, when [`Grid::problems`] has any, when a
/// state file or an existing `workspace.toml` cannot be read, or when no
/// project is ticked.
///
/// Order of writes, so a crash part-way never loses a session: the
/// workspaces' state files, then their `workspace.toml`s, then `state.json`
/// (after a copy of it is kept as `state.json.before-workspaces-<seconds>`),
/// and the marker last. A crash before the marker leaves the offer up;
/// saving again adds to the workspaces already written without adding
/// anything twice, even if the ticks changed in between.
pub fn apply(grid: &Grid, targets: &Targets, now_secs: u64) -> Result<Outcome, String> {
    let problems = grid.problems();
    if !problems.is_empty() {
        return Err(problems.join(" "));
    }
    if grid.summary().entries == 0 {
        return Err("Tick at least one project, or choose Not now.".into());
    }
    let mut legacy = read_state(&targets.state_json)?;

    // Each column with a tick, as the workspace it writes.
    let mut planned: Vec<Planned> = Vec::new();
    let mut column_of: HashMap<usize, usize> = HashMap::new();
    for (c, column) in grid.columns.iter().enumerate() {
        if grid.count_in(c) == 0 {
            continue;
        }
        let (folder, file) = grid
            .target(c, &targets.workspaces_root)
            .ok_or_else(|| format!("{:?} cannot name a workspace", column.name))?;
        let workspace = if file.exists() {
            Workspace::load(&file).map_err(|e| format!("{e}; nothing was changed"))?
        } else {
            let mut w = Workspace::new(column.name.trim());
            w.colour = column.colour.clone();
            w
        };
        column_of.insert(c, planned.len());
        planned.push(Planned {
            file,
            state_file: targets.states_dir.join(format!("{folder}.json")),
            workspace,
            homes: HashMap::new(),
        });
    }

    // Entries, in row order.
    for row in &grid.rows {
        for (n, c) in row.ticks.iter().enumerate() {
            let Some(p) = column_of.get(c).and_then(|i| planned.get_mut(*i)) else {
                continue;
            };
            let keeps_sessions = n == 0;
            let path = &row.project.source_path;
            if let Some(entry) = p.workspace.projects.iter_mut().find(|e| &e.path == path) {
                // Already listed (a workspace made by hand, or a save that
                // was cut short): its entry is kept as it is.
                if keeps_sessions {
                    let id = entry
                        .id
                        .get_or_insert_with(|| uuid::Uuid::new_v4().to_string())
                        .clone();
                    p.homes.insert(row.project.id.clone(), id);
                }
                continue;
            }
            let mut entry = ProjectEntry::new(path.clone());
            entry.id = Some(if keeps_sessions {
                row.project.id.clone()
            } else {
                uuid::Uuid::new_v4().to_string()
            });
            if ProjectEntry::new(path.clone()).display_name() != row.project.name {
                entry.name = Some(row.project.name.clone());
            }
            entry.set_project_settings(&row.project.settings);
            if keeps_sessions {
                p.homes
                    .insert(row.project.id.clone(), row.project.id.clone());
            }
            p.workspace.projects.push(entry);
        }
    }

    // What an earlier, cut-short save already put in some workspace is not
    // moved again: a project re-ticked into a different column first would
    // otherwise show its sessions in both.
    drop_held_elsewhere(&mut legacy, &targets.states_dir)?;

    // Sessions into each workspace's state file.
    let mut states: Vec<PersistedState> = Vec::with_capacity(planned.len());
    let mut sessions_moved = 0;
    for p in &planned {
        let mut state = read_state(&p.state_file)?;
        sessions_moved += move_project_state(&mut legacy, &mut state, &p.homes);
        states.push(state);
    }

    // Writes, in the order the doc comment gives.
    if targets.state_json.exists() {
        let copy = targets
            .state_json
            .with_file_name(format!("state.json.before-workspaces-{now_secs}"));
        std::fs::copy(&targets.state_json, &copy).map_err(|e| {
            format!("could not keep a copy of state.json ({e}); nothing was changed")
        })?;
    }
    for (p, state) in planned.iter().zip(&states) {
        state
            .save_to(&p.state_file)
            .map_err(|e| format!("could not write {}: {e}", p.state_file.display()))?;
    }
    for p in &planned {
        p.workspace.save_to(&p.file).map_err(|e| e.to_string())?;
    }
    let record = BroughtIn {
        at: now_secs,
        workspaces: planned.iter().map(|p| p.file.clone()).collect(),
        placed: grid
            .rows
            .iter()
            .filter(|r| !r.ticks.is_empty())
            .map(|r| r.project.id.clone())
            .collect(),
        left_out: grid
            .rows
            .iter()
            .filter(|r| r.ticks.is_empty())
            .map(|r| r.project.id.clone())
            .collect(),
        sessions_moved,
    };
    if targets.state_json.exists() {
        legacy
            .save_to(&targets.state_json)
            .map_err(|e| format!("could not write {}: {e}", targets.state_json.display()))?;
    }
    // Last: until it is on disk the offer stays, and saving again finishes
    // the job without adding anything twice.
    let text = serde_json::to_string_pretty(&record).map_err(|e| e.to_string())?;
    if let Some(dir) = targets.marker.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&targets.marker, text)
        .map_err(|e| format!("could not write {}: {e}", targets.marker.display()))?;
    Ok(Outcome {
        files: planned.into_iter().map(|p| p.file).collect(),
        record,
    })
}

// Gated by its own `#![cfg(test)]`, which the architecture tests read.
#[path = "bring_in_tests.rs"]
mod tests;
