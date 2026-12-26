//! Scopes in the Settings window (DEV-1512, frames S5, S6, S8).
//!
//! The window shows settings for one [`Target`]: Allele itself, a workspace,
//! or one project in a workspace. Values resolve closest-wins through
//! [`crate::workspace::resolve`], and every row says where its value comes
//! from in words ([`RowState`]):
//!
//! | Row                         | Chip                              | Reset |
//! |-----------------------------|-----------------------------------|-------|
//! | inherited                   | "From Allele" / "From LightHouse" | —     |
//! | overridden here             | "Overrides LightHouse: 24 hours"  | yes   |
//! | set here, nothing above     | "Set here"                        | yes   |
//! | set by the repo             | "From allele.json" (teal, locked) | Repo ›|
//! | a list that adds up         | "Adds 2 to Allele's 7"            | yes   |
//! | not settable at this scope  | "Allele only" (dimmed)            | Open ›|
//!
//! **Writing.** Panes keep pushing the same `SettingsAction`s they always
//! have. At Allele scope those go to the app as before. At a lower scope the
//! window turns the action into [`Edit`]s ([`action_leaves`], [`edits_for`])
//! and writes only the keys whose value changes, so a pane that sends five
//! alert settings at once sets only the one you touched. A workspace open in
//! a window is written through that window's `AppState`, which rewrites
//! `workspace.toml` from its own copy on every save; a closed one is written
//! to disk ([`write`]).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use gpui::{App, WeakEntity};
use serde_json::{Map, Value};

use crate::open_windows::{self, Shows};
use crate::settings::{ProjectSettings, Settings};
use crate::workspace::resolve::{
    is_unset_value, project_keys, settings_keys, spelled_at, Resolution, Scope, ADDITIVE,
    ALLELE_ONLY, NOT_A_SETTING, WINDOW_LEVEL,
};
use crate::workspace::Workspace;
use crate::{AppState, SettingsAction};

/// What the window shows settings for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Allele,
    /// The workspace whose `workspace.toml` this is.
    Workspace(PathBuf),
    /// One project. `workspace` is its workspace's file, or `None` for a
    /// project of the all-projects window, kept in `settings.json`.
    Project {
        workspace: Option<PathBuf>,
        path: PathBuf,
    },
}

impl Target {
    pub(crate) fn scope(&self) -> Scope {
        match self {
            Target::Allele => Scope::Allele,
            Target::Workspace(_) => Scope::Workspace,
            Target::Project { .. } => Scope::Project,
        }
    }

    /// The workspace this target is in, if any.
    pub(crate) fn workspace(&self) -> Option<&Path> {
        match self {
            Target::Allele => None,
            Target::Workspace(file) => Some(file),
            Target::Project { workspace, .. } => workspace.as_deref(),
        }
    }

    /// A project of the all-projects window, whose settings are
    /// `ProjectSettings` in `settings.json` and nothing else.
    pub(crate) fn is_legacy_project(&self) -> bool {
        matches!(
            self,
            Target::Project {
                workspace: None,
                ..
            }
        )
    }
}

/// A workspace the window can show: from disk, or from the window it is
/// open in, which holds the newer copy.
#[derive(Clone, Debug)]
pub(crate) struct KnownWorkspace {
    pub file: PathBuf,
    pub workspace: Workspace,
    pub open: bool,
}

/// A project of the all-projects window.
#[derive(Clone, Debug)]
pub(crate) struct LegacyProject {
    pub name: String,
    pub path: PathBuf,
    pub settings: ProjectSettings,
}

/// Everything the scope control can pick from.
#[derive(Clone, Debug, Default)]
pub(crate) struct Catalog {
    pub workspaces: Vec<KnownWorkspace>,
    /// `settings.json`'s projects, when this Settings window belongs to the
    /// all-projects window.
    pub legacy: Option<Vec<LegacyProject>>,
    /// The workspace of the window this Settings window belongs to.
    pub own_workspace: Option<PathBuf>,
}

impl Catalog {
    /// Every workspace on disk (following `--sandbox` and `--home`), with
    /// the copy held by each open workspace window in place of its file.
    pub(crate) fn load(app: &WeakEntity<AppState>, cx: &mut App) -> Self {
        // Tests never read the workspaces installed on this Mac.
        let loaded = if cfg!(test) {
            crate::workspace::Loaded::default()
        } else {
            crate::workspace::load_installed()
        };
        let mut workspaces: Vec<KnownWorkspace> = loaded
            .workspaces
            .into_iter()
            .map(|w| KnownWorkspace {
                file: w.path,
                workspace: w.workspace,
                open: false,
            })
            .collect();
        for file in open_windows::open_workspaces(cx) {
            let Some(state) = open_windows::state_showing(cx, &Shows::Workspace(file.clone()))
            else {
                continue;
            };
            let Some(open) = state.read(cx).workspace_snapshot() else {
                continue;
            };
            match workspaces.iter_mut().find(|w| w.file == file) {
                Some(known) => {
                    known.workspace = open.workspace;
                    known.open = true;
                }
                None => workspaces.push(KnownWorkspace {
                    file,
                    workspace: open.workspace,
                    open: true,
                }),
            }
        }
        let mut catalog = Self {
            workspaces,
            ..Self::default()
        };
        if let Some(app) = app.upgrade() {
            let state = app.read(cx);
            match state.workspace_snapshot() {
                Some(open) => {
                    // The window's own workspace, even where the registry
                    // does not list it (a test fixture).
                    if let Some(known) = catalog.workspaces.iter_mut().find(|w| w.file == open.file)
                    {
                        known.workspace = open.workspace;
                        known.open = true;
                    } else {
                        catalog.workspaces.push(KnownWorkspace {
                            file: open.file.clone(),
                            workspace: open.workspace,
                            open: true,
                        });
                    }
                    catalog.own_workspace = Some(open.file);
                }
                None => {
                    catalog.legacy = Some(
                        state
                            .projects
                            .iter()
                            .map(|p| LegacyProject {
                                name: p.name.clone(),
                                path: p.source_path.clone(),
                                settings: p.settings.clone(),
                            })
                            .collect(),
                    );
                }
            }
        }
        catalog
    }

    pub(crate) fn workspace(&self, file: &Path) -> Option<&KnownWorkspace> {
        self.workspaces.iter().find(|w| w.file == file)
    }

    /// The projects listed under `workspace` (or, for `None`, the
    /// all-projects window's), as (name, folder), each folder once.
    pub(crate) fn projects_in(&self, workspace: Option<&Path>) -> Vec<(String, PathBuf)> {
        match workspace {
            Some(file) => {
                let mut seen = BTreeSet::new();
                self.workspace(file)
                    .map(|w| {
                        w.workspace
                            .projects
                            .iter()
                            .filter(|e| seen.insert(e.path.clone()))
                            .map(|e| (e.display_name(), e.path.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            }
            None => self
                .legacy
                .iter()
                .flatten()
                .map(|p| (p.name.clone(), p.path.clone()))
                .collect(),
        }
    }

    /// Whether `target` still names something this catalog holds.
    pub(crate) fn holds(&self, target: &Target) -> bool {
        match target {
            Target::Allele => true,
            Target::Workspace(file) => self.workspace(file).is_some(),
            Target::Project { workspace, path } => self
                .projects_in(workspace.as_deref())
                .iter()
                .any(|(_, p)| p == path),
        }
    }

    /// The name a scope goes by for `target`: "Allele", the workspace's
    /// name, the project's, or "allele.json".
    pub(crate) fn name(&self, target: &Target, scope: Scope) -> String {
        match scope {
            Scope::Allele => "Allele".into(),
            Scope::Workspace => target
                .workspace()
                .and_then(|f| self.workspace(f))
                .map_or_else(|| "this workspace".into(), |w| w.workspace.name.clone()),
            Scope::Project => match target {
                Target::Project { workspace, path } => self
                    .projects_in(workspace.as_deref())
                    .into_iter()
                    .find(|(_, p)| p == path)
                    .map_or_else(|| "this project".into(), |(n, _)| n),
                _ => "this project".into(),
            },
            Scope::Repo => "allele.json".into(),
        }
    }

    /// `target`'s values: Allele's, under its workspace's, under its
    /// project's and its repo's `allele.json`. Reads the repo's file, so
    /// build it on a change, not per frame.
    pub(crate) fn resolution(&self, target: &Target, allele: &Settings) -> Resolution {
        let base = Resolution::new(allele);
        match target {
            Target::Allele => base,
            Target::Workspace(file) => match self.workspace(file) {
                Some(w) => base.with_workspace(&w.workspace),
                None => base,
            },
            Target::Project {
                workspace: Some(file),
                path,
            } => {
                let Some(w) = self.workspace(file) else {
                    return base;
                };
                let r = base.with_workspace(&w.workspace);
                match w.workspace.entry(path) {
                    Some(entry) => r.with_entry(entry),
                    None => r,
                }
                .with_repo_at(path)
            }
            Target::Project {
                workspace: None,
                path,
            } => match self.legacy.iter().flatten().find(|p| &p.path == path) {
                Some(p) => base.with_project(&p.settings).with_repo_at(path),
                None => base,
            },
        }
    }

    /// How many of each key's projects follow Allele, and what overrides it,
    /// for every key in `keys` (S8, "Editing Allele's value").
    pub(crate) fn impacts<'a>(
        &self,
        keys: impl IntoIterator<Item = &'a str>,
    ) -> HashMap<String, Impact> {
        keys.into_iter()
            .map(|key| (key.to_string(), self.impact(key)))
            .collect()
    }

    fn impact(&self, key: &str) -> Impact {
        let mut out = Impact::default();
        for known in &self.workspaces {
            let ws = &known.workspace;
            let ws_sets = table_sets(&toml_json(&ws.settings), Scope::Workspace, key);
            if ws_sets {
                out.workspaces.push(ws.name.clone());
            }
            let mut seen = BTreeSet::new();
            for entry in ws.projects.iter().filter(|e| seen.insert(e.path.clone())) {
                out.projects += 1;
                if table_sets(&toml_json(&entry.settings), Scope::Project, key) {
                    out.overriding_projects.push(format!(
                        "{} \u{203a} {}",
                        ws.name,
                        entry.display_name()
                    ));
                } else if !ws_sets {
                    out.following += 1;
                }
            }
        }
        for project in self.legacy.iter().flatten() {
            out.projects += 1;
            let table = match serde_json::to_value(&project.settings) {
                Ok(Value::Object(map)) => map,
                _ => Map::new(),
            };
            if table_sets(&table, Scope::Project, key) {
                out.overriding_projects.push(project.name.clone());
            } else {
                out.following += 1;
            }
        }
        out
    }
}

/// Who follows an Allele value and who overrides it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Impact {
    /// Every project in every workspace (a project in two counts twice).
    pub projects: usize,
    /// Projects that use Allele's value.
    pub following: usize,
    /// Workspaces that set their own.
    pub workspaces: Vec<String>,
    /// Projects that set their own ("LightHouse › api").
    pub overriding_projects: Vec<String>,
}

impl Impact {
    /// "19 of 38 projects use this. 1 workspace and 1 project override it."
    /// `None` when nothing overrides it.
    pub(crate) fn line(&self, additive: bool) -> Option<String> {
        let (w, p) = (self.workspaces.len(), self.overriding_projects.len());
        if w == 0 && p == 0 {
            return None;
        }
        let who = match (w, p) {
            (0, p) => count(p, "project", "projects"),
            (w, 0) => count(w, "workspace", "workspaces"),
            (w, p) => format!(
                "{} and {}",
                count(w, "workspace", "workspaces"),
                count(p, "project", "projects")
            ),
        };
        let plural = w + p > 1;
        if additive {
            let verb = if plural { "add to" } else { "adds to" };
            return Some(format!(
                "Every project starts with these. {who} {verb} them."
            ));
        }
        let verb = if plural { "override" } else { "overrides" };
        Some(format!(
            "{} of {} use this. {who} {verb} it.",
            self.following,
            count(self.projects, "project", "projects"),
        ))
    }
}

/// "1 project", "3 projects".
pub(crate) fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

fn toml_json(table: &toml::Table) -> Map<String, Value> {
    match serde_json::to_value(table) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// Does `table` (one scope's own, as JSON) set `key`?
fn table_sets(table: &Map<String, Value>, scope: Scope, key: &str) -> bool {
    let (top, tail) = split(key);
    table
        .get(spelled_at(scope, top))
        .and_then(|v| walk(v, &tail))
        .is_some_and(|v| !is_unset_value(v))
}

/// `"naming.claude.model"` → `("naming", ["claude", "model"])`.
fn split(key: &str) -> (&str, Vec<&str>) {
    let mut parts = key.split('.');
    let top = parts.next().unwrap_or(key);
    (top, parts.collect())
}

fn walk<'a>(value: &'a Value, tail: &[&str]) -> Option<&'a Value> {
    tail.iter().try_fold(value, |v, part| v.get(*part))
}

// --- where a value comes from --------------------------------------------------

/// One scope's part in a key's chain: what it sets, or `None`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Link {
    pub scope: Scope,
    pub value: Option<Value>,
}

/// Every scope's part in `key` (a `settings.json` key, dotted for a field of
/// a table), least specific first. Allele's value is always there for a
/// `settings.json` key, even when it is empty ("Detect").
pub(crate) fn chain(res: &Resolution, key: &str) -> Vec<Link> {
    let (top, tail) = split(key);
    let own = res.chain(top);
    let project_spelling = spelled_at(Scope::Project, top);
    let spelled = (project_spelling != top).then(|| res.chain(project_spelling));
    let allele_has = settings_keys().contains(top);
    own.iter()
        .enumerate()
        .map(|(i, step)| {
            let raw = match (&spelled, spelled_at(step.scope, top) != top) {
                (Some(other), true) => other.get(i).and_then(|s| s.value.clone()),
                _ => step.value.clone(),
            };
            let value = raw.and_then(|v| walk(&v, &tail).cloned());
            let value = if step.scope == Scope::Allele && allele_has {
                Some(value.unwrap_or(Value::Null))
            } else {
                value.filter(|v| !is_unset_value(v))
            };
            Link {
                scope: step.scope,
                value,
            }
        })
        .collect()
}

/// The value `scope` sees for `key`: the nearest scope at or above it that
/// sets one.
pub(crate) fn effective(res: &Resolution, scope: Scope, key: &str) -> Option<Value> {
    chain(res, key)
        .into_iter()
        .filter(|l| l.scope <= scope)
        .filter_map(|l| l.value)
        .next_back()
}

/// Why a row cannot be changed at this scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lock {
    /// About this Mac: set once, under Allele.
    AlleleOnly,
    /// About the window: a workspace sets it, a project does not.
    WorkspaceOnly,
    /// A project of the all-projects window keeps only its own project
    /// settings in `settings.json`.
    NotHere,
}

/// Where a row's value comes from at a workspace or project scope (S8).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RowState {
    /// Not set here: the named scope's value is used.
    Inherited {
        from: String,
    },
    /// Set nowhere.
    NotSet,
    /// Set here, replacing the named scope's value.
    Overrides {
        scope: String,
        value: String,
    },
    /// Set here, and nothing above sets it. `detail` counts a list.
    SetHere {
        detail: Option<usize>,
    },
    /// A list that adds up: `own` entries added to `onto` ("Allele's 7").
    Adds {
        own: usize,
        onto: String,
    },
    /// The repo's `allele.json` sets it, and wins.
    FromRepo,
    Locked(Lock),
}

impl RowState {
    pub(crate) fn chip_text(&self) -> String {
        match self {
            RowState::Inherited { from } => format!("From {from}"),
            RowState::NotSet => "Not set".into(),
            RowState::Overrides { scope, value } => format!("Overrides {scope}: {value}"),
            RowState::SetHere { detail: None } => "Set here".into(),
            RowState::SetHere { detail: Some(n) } => format!("Set here \u{b7} {n}"),
            RowState::Adds { own, onto } => format!("Adds {own} to {onto}"),
            RowState::FromRepo => "From allele.json".into(),
            RowState::Locked(Lock::AlleleOnly) => "Allele only".into(),
            RowState::Locked(Lock::WorkspaceOnly) => "Set for the workspace".into(),
            RowState::Locked(Lock::NotHere) => "Not per project here".into(),
        }
    }

    /// Set at this scope: tinted, counted, kept by "Show only overrides",
    /// and Reset goes back to the inherited value.
    pub(crate) fn is_own(&self) -> bool {
        matches!(
            self,
            RowState::Overrides { .. } | RowState::SetHere { .. } | RowState::Adds { .. }
        )
    }

    /// The control is shown but cannot be used.
    pub(crate) fn is_locked(&self) -> bool {
        matches!(self, RowState::Locked(_) | RowState::FromRepo)
    }
}

/// What a row of `key` says at `scope` (never Allele). `key` is `None` for a
/// row that is not a setting; such a row is locked only in a pane that is
/// about this Mac (`pane_allele_only`). `name` names each scope.
pub(crate) fn row_state(
    res: &Resolution,
    scope: Scope,
    legacy: bool,
    key: Option<&str>,
    pane_allele_only: bool,
    name: &dyn Fn(Scope) -> String,
) -> Option<RowState> {
    if scope == Scope::Allele {
        return None;
    }
    let Some(key) = key else {
        return pane_allele_only.then_some(RowState::Locked(Lock::AlleleOnly));
    };
    let (top, _) = split(key);
    if pane_allele_only || ALLELE_ONLY.contains(&top) || NOT_A_SETTING.contains(&top) {
        return Some(RowState::Locked(Lock::AlleleOnly));
    }
    if scope >= Scope::Project && WINDOW_LEVEL.contains(&top) {
        return Some(RowState::Locked(Lock::WorkspaceOnly));
    }
    if scope >= Scope::Project && legacy && !project_keys().contains(spelled_at(scope, top)) {
        return Some(RowState::Locked(Lock::NotHere));
    }
    let links = chain(res, key);
    if scope == Scope::Project
        && links
            .iter()
            .any(|l| l.scope == Scope::Repo && l.value.is_some())
    {
        return Some(RowState::FromRepo);
    }
    if ADDITIVE.contains(&top) {
        return Some(additive_state(res, scope, name));
    }
    let own = links
        .iter()
        .find(|l| l.scope == scope)
        .and_then(|l| l.value.clone());
    let above = links.iter().rfind(|l| l.scope < scope && l.value.is_some());
    Some(match (own, above) {
        (Some(_), Some(above)) => RowState::Overrides {
            scope: name(above.scope),
            value: describe(key, above.value.as_ref()),
        },
        (Some(own), None) => RowState::SetHere {
            detail: match &own {
                Value::Array(a) => Some(a.len()),
                Value::Object(o) => Some(o.len()),
                _ => None,
            },
        },
        (None, Some(above)) => RowState::Inherited {
            from: name(above.scope),
        },
        (None, None) => RowState::NotSet,
    })
}

/// Cleanup paths: Allele's, then the workspace's, then the project's.
fn additive_state(res: &Resolution, scope: Scope, name: &dyn Fn(Scope) -> String) -> RowState {
    let items = res.cleanup_paths();
    let own = items.iter().filter(|r| r.scope == scope).count();
    let above: Vec<Scope> = items
        .iter()
        .filter(|r| r.scope < scope)
        .map(|r| r.scope)
        .collect();
    let mut scopes = above.clone();
    scopes.dedup();
    match (own, scopes.as_slice()) {
        (0, []) => RowState::NotSet,
        (0, scopes) => RowState::Inherited {
            from: scopes
                .iter()
                .map(|s| name(*s))
                .collect::<Vec<_>>()
                .join(" and "),
        },
        (own, []) => RowState::SetHere { detail: Some(own) },
        (own, [one]) => RowState::Adds {
            own,
            onto: format!("{}'s {}", name(*one), above.len()),
        },
        (own, _) => RowState::Adds {
            own,
            onto: format!("{} above", above.len()),
        },
    }
}

/// A value in a chip's words: "On", "24 hours", "13 pt", "Detect".
pub(crate) fn describe(key: &str, value: Option<&Value>) -> String {
    use super::sessions::{days, hours, minutes};
    let value = value.filter(|v| !v.is_null());
    let Some(value) = value else {
        return match key {
            "git_remote" | "git_base_branch" => "Detect".into(),
            "naming.claude.model" | "naming.opencode.model" => "Agent's own".into(),
            "external_editor_command" => "None".into(),
            "default_agent" => "First available".into(),
            _ => "Not set".into(),
        };
    };
    match (key, value) {
        (_, Value::Bool(b)) => super::row::on_off(*b).into(),
        ("rest_after_hours", Value::Number(n)) => n.as_u64().map_or(n.to_string(), hours),
        ("drawer_park_idle_mins", Value::Number(n)) => n.as_u64().map_or(n.to_string(), minutes),
        ("archive_retention_days", Value::Number(n)) => n.as_u64().map_or(n.to_string(), days),
        ("font_size", Value::Number(n)) => format!("{n} pt"),
        ("naming.mode", v) => serde_json::from_value::<crate::naming::NamingMode>(v.clone())
            .map_or_else(|_| v.to_string(), |m| m.label().to_string()),
        ("alert_own_sessions" | "alert_dispatched_sessions", v) => {
            serde_json::from_value::<crate::settings::AlertLevel>(v.clone())
                .map_or_else(|_| v.to_string(), |l| l.label().to_string())
        }
        (_, Value::Number(n)) => n.to_string(),
        (_, Value::String(s)) if s.chars().count() > 28 => {
            let cut: String = s.chars().take(27).collect();
            format!("{cut}\u{2026}")
        }
        (_, Value::String(s)) => s.clone(),
        ("session_cleanup_paths", Value::Array(a)) => count(a.len(), "path", "paths"),
        ("terminals", Value::Array(a)) => count(a.len(), "terminal", "terminals"),
        (_, Value::Array(a)) => count(a.len(), "entry", "entries"),
        ("env", Value::Object(o)) => count(o.len(), "variable", "variables"),
        (_, Value::Object(o)) => count(o.len(), "field", "fields"),
        (_, Value::Null) => "Not set".into(),
    }
}

// --- writing --------------------------------------------------------------------

/// One change to one scope's table: `value` set, or the key removed so the
/// scope inherits again.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Edit {
    /// The `settings.json` key, dotted for a field of a table.
    pub key: String,
    pub value: Option<Value>,
}

impl Edit {
    pub(crate) fn remove(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: None,
        }
    }
}

/// The settings `action` sets, as (dotted key, value). Empty for an action
/// that sets nothing a workspace or project may set (machine, sync, the
/// agents list), which then has no effect at those scopes.
pub(crate) fn action_leaves(action: &SettingsAction) -> Vec<(String, Value)> {
    use SettingsAction as A;
    let one = |key: &str, value: Value| vec![(key.to_string(), value)];
    let opt = |s: &Option<String>| s.clone().map_or(Value::Null, Value::String);
    match action {
        A::UpdateCleanupPaths(paths) => one("session_cleanup_paths", Value::from(paths.clone())),
        A::UpdateExternalEditor(cmd) => one("external_editor_command", Value::from(cmd.trim())),
        A::UpdateAgents { default_agent, .. } => one("default_agent", opt(default_agent)),
        A::UpdateGitPullBeforeNewSession(b) => one("git_pull_before_new_session", (*b).into()),
        A::UpdateRepoDefaults {
            remote,
            base_branch,
        } => vec![
            ("git_remote".into(), opt(remote)),
            ("git_base_branch".into(), opt(base_branch)),
        ],
        A::UpdatePromoteAttentionSessions(b) => one("promote_attention_sessions", (*b).into()),
        A::UpdateContinueInterrupted(b) => one("continue_interrupted_sessions", (*b).into()),
        A::UpdateArchiveRetentionDays(d) => one("archive_retention_days", (*d).into()),
        A::UpdateRestAfterHours(h) => one("rest_after_hours", (*h).into()),
        A::UpdateDrawerParkIdleMins(m) => one("drawer_park_idle_mins", (*m).into()),
        A::UpdateAlerts(alerts) => vec![
            (
                "sound_on_awaiting_input".into(),
                alerts.sound_on_awaiting_input.into(),
            ),
            (
                "sound_on_response_ready".into(),
                alerts.sound_on_response_ready.into(),
            ),
            (
                "notifications_enabled".into(),
                alerts.notifications_enabled.into(),
            ),
            (
                "alert_own_sessions".into(),
                serde_json::to_value(alerts.own_sessions).unwrap_or_default(),
            ),
            (
                "alert_dispatched_sessions".into(),
                serde_json::to_value(alerts.dispatched_sessions).unwrap_or_default(),
            ),
            (
                "alert_skip_visible_session".into(),
                alerts.skip_visible_session.into(),
            ),
            (
                "awaiting_input_sound_path".into(),
                opt(&alerts.awaiting_input_sound_path),
            ),
            (
                "response_ready_sound_path".into(),
                opt(&alerts.response_ready_sound_path),
            ),
        ],
        A::SetSidebarMachinesOnTop(b) => one("sidebar_machines_on_top", (*b).into()),
        A::SetSidebarActiveOnly(b) => one("sidebar_active_only", (*b).into()),
        A::UpdateFontSize(size) => one("font_size", Value::from(*size as f64)),
        A::UpdateNamingConfig(config) => {
            let mut out = Vec::new();
            if let Ok(value) = serde_json::to_value(config) {
                flatten("naming", &value, &mut out);
            }
            out
        }
        _ => Vec::new(),
    }
}

/// A table's leaves as dotted keys.
fn flatten(prefix: &str, value: &Value, out: &mut Vec<(String, Value)>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                flatten(&format!("{prefix}.{k}"), v, out);
            }
        }
        leaf => out.push((prefix.to_string(), leaf.clone())),
    }
}

/// A cleanup path as compared: trimmed, without a trailing `/`.
fn cleanup_item(s: &str) -> Option<String> {
    let s = s.trim().trim_end_matches('/');
    (!s.is_empty()).then(|| s.to_string())
}

/// The edits that bring `scope` to `leaves`: only the keys whose value
/// changes, so a pane that sends a whole group of settings sets only the one
/// that was touched. A blank value removes the key, so the scope inherits.
/// A list that adds up keeps only this scope's own entries.
pub(crate) fn edits_for(res: &Resolution, scope: Scope, leaves: Vec<(String, Value)>) -> Vec<Edit> {
    let mut edits = Vec::new();
    for (key, value) in leaves {
        let (top, _) = split(&key);
        if ALLELE_ONLY.contains(&top) || NOT_A_SETTING.contains(&top) {
            continue;
        }
        if ADDITIVE.contains(&top) {
            let items = res.cleanup_paths();
            let others: BTreeSet<String> = items
                .iter()
                .filter(|r| r.scope != scope)
                .map(|r| r.value.clone())
                .collect();
            let current: Vec<String> = items
                .iter()
                .filter(|r| r.scope == scope)
                .map(|r| r.value.clone())
                .collect();
            let mut own: Vec<String> = Vec::new();
            for item in value
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(cleanup_item)
            {
                if !others.contains(&item) && !own.contains(&item) {
                    own.push(item);
                }
            }
            if own != current {
                edits.push(Edit {
                    key,
                    value: (!own.is_empty()).then(|| Value::from(own)),
                });
            }
            continue;
        }
        if effective(res, scope, &key).as_ref() == Some(&value) {
            continue;
        }
        edits.push(Edit {
            value: (!is_unset_value(&value)).then_some(value),
            key,
        });
    }
    edits
}

/// `value` without nulls inside it, which TOML cannot hold.
fn without_nulls(value: Value) -> Option<Value> {
    match value {
        Value::Null => None,
        Value::Object(map) => Some(Value::Object(
            map.into_iter()
                .filter_map(|(k, v)| without_nulls(v).map(|v| (k, v)))
                .collect(),
        )),
        Value::Array(items) => Some(Value::Array(
            items.into_iter().filter_map(without_nulls).collect(),
        )),
        other => Some(other),
    }
}

/// Apply `edit` to one scope's own table. Removing the last field of a
/// table removes the table, so an emptied `naming` inherits whole again.
pub(crate) fn apply(table: &mut toml::Table, scope: Scope, edit: &Edit) -> Result<(), String> {
    let (top, tail) = split(&edit.key);
    let top = spelled_at(scope, top).to_string();
    let value = match edit.value.clone().and_then(without_nulls) {
        Some(v) => Some(toml::Value::try_from(&v).map_err(|e| e.to_string())?),
        None => None,
    };
    set_path(table, &top, &tail, value);
    Ok(())
}

fn set_path(table: &mut toml::Table, key: &str, tail: &[&str], value: Option<toml::Value>) {
    match tail.split_first() {
        None => match value {
            Some(v) => {
                table.insert(key.to_string(), v);
            }
            None => {
                table.remove(key);
            }
        },
        Some((next, rest)) => {
            if value.is_none() && !table.contains_key(key) {
                return;
            }
            let slot = table
                .entry(key.to_string())
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if !slot.is_table() {
                *slot = toml::Value::Table(toml::Table::new());
            }
            if let Some(inner) = slot.as_table_mut() {
                set_path(inner, next, rest, value);
                if inner.is_empty() {
                    table.remove(key);
                }
            }
        }
    }
}

/// Apply `edits` to a project of the all-projects window: only its
/// `ProjectSettings` fields can be kept.
fn apply_legacy(settings: &mut ProjectSettings, edits: &[Edit]) {
    let mut map = match serde_json::to_value(&*settings) {
        Ok(Value::Object(map)) => map,
        _ => return,
    };
    for edit in edits {
        let (top, tail) = split(&edit.key);
        let top = spelled_at(Scope::Project, top);
        if !tail.is_empty() || !project_keys().contains(top) {
            continue;
        }
        match &edit.value {
            Some(v) => {
                map.insert(top.to_string(), v.clone());
            }
            None => {
                map.remove(top);
            }
        }
    }
    match serde_json::from_value(Value::Object(map)) {
        Ok(next) => *settings = next,
        Err(e) => tracing::warn!("settings: could not apply a project setting: {e}"),
    }
}

/// Apply `edits` to `target`'s table in `ws`.
fn edit_workspace(ws: &mut Workspace, target: &Target, edits: &[Edit]) -> Result<(), String> {
    let (table, scope) = match target {
        Target::Workspace(_) => (&mut ws.settings, Scope::Workspace),
        Target::Project { path, .. } => match ws.entry_mut(path) {
            Some(entry) => (&mut entry.settings, Scope::Project),
            None => return Err(format!("{} is not in this workspace", path.display())),
        },
        Target::Allele => return Err("Allele's settings are not in a workspace".into()),
    };
    edits.iter().try_for_each(|edit| apply(table, scope, edit))
}

/// Write `edits` to `target`'s own settings. A workspace open in a window is
/// changed in that window's `AppState`, which then saves `workspace.toml`; a
/// closed one is saved here. A project of the all-projects window is changed
/// in `app`, which saves `settings.json`.
pub(crate) fn write(
    target: &Target,
    edits: &[Edit],
    app: &WeakEntity<AppState>,
    cx: &mut App,
) -> Result<(), String> {
    if edits.is_empty() {
        return Ok(());
    }
    match target {
        Target::Allele => Err("Allele's settings are written by the app".into()),
        Target::Project {
            workspace: None,
            path,
        } => app
            .update(cx, |state, cx| {
                if let Some(project) = state.projects.iter_mut().find(|p| &p.source_path == path) {
                    apply_legacy(&mut project.settings, edits);
                    state.mark_settings_dirty();
                    cx.notify();
                }
            })
            .map_err(|e| e.to_string()),
        Target::Workspace(file)
        | Target::Project {
            workspace: Some(file),
            ..
        } => {
            let holder =
                open_windows::state_showing(cx, &Shows::Workspace(file.clone())).or_else(|| {
                    // The Settings window's own workspace, where the registry
                    // does not list its window.
                    app.upgrade().filter(|a| {
                        a.read(cx)
                            .workspace
                            .as_ref()
                            .is_some_and(|o| &o.file == file)
                    })
                });
            match holder {
                Some(state) => state.update(cx, |state, cx| {
                    let Some(open) = state.workspace.as_ref() else {
                        return Err("that window no longer shows a workspace".to_string());
                    };
                    let mut ws =
                        crate::open_workspace::with_projects(&open.workspace, &state.projects);
                    edit_workspace(&mut ws, target, edits)?;
                    // The window saves its projects' settings into their
                    // entries, so they take the edit too.
                    for project in state.projects.iter_mut() {
                        if let Some(entry) = ws
                            .projects
                            .iter()
                            .find(|e| e.id.as_deref() == Some(project.id.as_str()))
                        {
                            project.settings = entry.project_settings();
                        }
                    }
                    if let Some(open) = state.workspace.as_mut() {
                        open.workspace = ws;
                    }
                    state.mark_settings_dirty();
                    cx.notify();
                    Ok(())
                }),
                None => {
                    let mut ws = Workspace::load(file).map_err(|e| e.to_string())?;
                    edit_workspace(&mut ws, target, edits)?;
                    ws.save_to(file).map_err(|e| e.to_string())
                }
            }
        }
    }
}

/// What every row needs to know about the scope it is drawn at, set for the
/// length of one render by [`super::row::with_scope`].
pub(crate) struct ScopeView {
    pub target: Target,
    pub resolution: std::rc::Rc<Resolution>,
    /// The name of each scope, in [`Scope`] order.
    pub names: [String; 4],
    pub only_overrides: bool,
    /// Rows whose chain is open, by element id.
    pub expanded: std::collections::HashSet<String>,
    /// Who follows and who overrides each key, at Allele scope.
    pub impact: std::rc::Rc<HashMap<String, Impact>>,
    pub window: WeakEntity<super::SettingsWindowState>,
}

impl ScopeView {
    pub(crate) fn scope(&self) -> Scope {
        self.target.scope()
    }

    pub(crate) fn name(&self, scope: Scope) -> String {
        self.names[scope as usize].clone()
    }

    /// What the row of `key` says here; `None` at Allele scope, or for a row
    /// that is not a setting outside a This Mac pane.
    pub(crate) fn state(&self, key: Option<&str>, pane_allele_only: bool) -> Option<RowState> {
        row_state(
            &self.resolution,
            self.scope(),
            self.target.is_legacy_project(),
            key,
            pane_allele_only,
            &|s| self.name(s),
        )
    }
}

/// Every key a row can show, for [`Catalog::impacts`].
pub(crate) fn row_keys<'a>(
    specs: impl IntoIterator<Item = &'a super::search::SettingSpec>,
) -> Vec<&'static str> {
    specs.into_iter().filter_map(|s| s.key).collect()
}

#[path = "scope_tests.rs"]
mod tests;

#[path = "scope_window_tests.rs"]
mod window_tests;
