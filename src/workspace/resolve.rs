//! Settings resolution: closest wins (DEV-1505).
//!
//! ```text
//! Allele default ──▶ workspace [settings] ──▶ project entry ──▶ allele.json
//! settings.json      workspace.toml           workspace.toml    in the repo, read-only
//! ```
//!
//! Every value comes back with the [`Scope`] that set it, because the
//! Settings window has to say where a value comes from (S5, S6, S8).
//!
//! **Everything is overridable at workspace and project scope by default**
//! (maintainer, 14 Dec 2026), and pared back only where an override would break
//! something. So nothing here lists what *may* be overridden; it lists what
//! may not:
//!
//! | List | Who cannot set it | Why |
//! |---|---|---|
//! | [`ALLELE_ONLY`] | workspace, project | there is one Mac |
//! | [`WINDOW_LEVEL`] | project | appearance and sidebar layout belong to the window, so to the workspace |
//! | [`NOT_A_SETTING`] | workspace, project | structure, not a preference |
//! | all but [`REPO_KEYS`] | `allele.json` | a cloned repo must not reach the developer's own settings |
//!
//! A key on one of those lists, a key this build does not know, or a value of
//! the wrong type is ignored, and reported as a [`Warning`]; the rest of the
//! scope still applies. The file keeps the key ([`super::Workspace`] stores
//! tables as read), so a newer Allele that knows it still finds it.
//!
//! **How values combine.** Scalars and lists replace. Tables (`naming`,
//! `tool_visibility`) merge key by key, so a workspace can change one field
//! of `naming` without resetting the rest — except `env`, which replaces
//! whole, the field-level rule `allele.json` has always had (DEV-488).
//! [`ADDITIVE`] lists add up instead: Allele's, then the workspace's, then the
//! project's, so no scope can switch off the global cleanup paths (DEV-1473).
//!
//! **Unset.** At workspace, project and repo scope a missing key, a blank
//! string, an empty list or an empty table all mean "not set here": the
//! scope inherits. That is how `allele.json` already spells "undeclared"
//! (DEV-488), and how a typed [`ProjectSettings`] in `settings.json` spells
//! it. Allele's own value is always set, even when it is empty.
//!
//! **Keys.** Workspace keys are `settings.json` keys ([`Settings`] fields).
//! Project entry keys are [`ProjectSettings`] fields plus `settings.json`
//! keys. `remote` is the one name both structs use: at project scope, and in
//! everything this module returns, it is the project's git remote. The
//! machine's `remote` settings are Allele-only and read from [`Settings`]
//! directly. Field names are read from serde itself (see [`fields_of`]), so a
//! new setting is overridable the moment it exists.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::sync::OnceLock;

use serde::de::{DeserializeOwned, Visitor};
use serde_json::{Map, Value};
use tracing::error;

use super::{ProjectEntry, Workspace};
use crate::settings::{ProjectSettings, Settings};

/// Where a value was set, least specific first. `Ord` follows precedence:
/// a later scope wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// `~/.config/allele/settings.json`, or Allele's built-in default.
    Allele,
    /// The workspace's `[settings]` table.
    Workspace,
    /// The project's entry in its workspace (or, until DEV-1508 moves
    /// projects into workspaces, its `settings.json` project settings).
    Project,
    /// A versioned `allele.json` in the repo. Wins, and is read-only.
    Repo,
}

impl Scope {
    /// How a Settings row names the scope ("set for this project"). The UI
    /// substitutes real names ("From LightHouse") where it has them.
    pub fn label(self) -> &'static str {
        match self {
            Scope::Allele => "all projects",
            Scope::Workspace => "this workspace",
            Scope::Project => "this project",
            Scope::Repo => "allele.json",
        }
    }
}

/// A value and the scope it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved<T> {
    pub value: T,
    pub scope: Scope,
}

/// One scope's part in a value's chain (S8, "Where this value comes from").
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub scope: Scope,
    /// What this scope sets, or `None` when it inherits.
    pub value: Option<Value>,
}

/// Settings that are about this Mac and the person at it, so there is one
/// value however many workspaces there are: machine name and id, remote
/// access and sync, keep awake, tab usage counting, cleaning up on
/// discard, the dispatch cap, the
/// list of agents (the *default* agent is overridable), browser integration,
/// base infra, and the environment loaded once into the whole process.
pub const ALLELE_ONLY: &[&str] = &[
    "remote",
    "sync",
    "keep_awake_while_working",
    "usage_counting_enabled",
    "discard_cleans_up",
    "build_folder_places",
    "dispatch",
    "agents",
    "browser_integration_enabled",
    "base_infra_enabled",
    "shell_env",
    "env_files",
];

/// Settings about the window itself, appearance and sidebar layout. A
/// workspace owns its window, so it may set these; a project entry may not.
pub const WINDOW_LEVEL: &[&str] = &[
    "sidebar_width",
    "font_size",
    "window_x",
    "window_y",
    "window_width",
    "window_height",
    "sidebar_visible",
    "drawer_height",
    "drawer_visible",
    "right_sidebar_visible",
    "right_sidebar_width",
    "sidebar_active_only",
    "attention_bar_collapsed",
    "session_panel_visible",
    "sidebar_collapsed_projects",
    "sidebar_expanded_machines",
    "sidebar_collapsed_remote_projects",
    "sidebar_machines_on_top",
    "promote_attention_sessions",
];

/// `settings.json` keys that are structure rather than preference.
pub const NOT_A_SETTING: &[&str] = &["projects"];

/// Lists that add up across scopes instead of replacing.
pub const ADDITIVE: &[&str] = &["session_cleanup_paths"];

/// What a repo's `allele.json` may set, as resolution keys (its `agent` is
/// `default_agent`). The same fields [`crate::config::ProjectConfig`] reads,
/// and no more: a cloned repo must not reach the developer's own settings,
/// such as the editor command Allele runs.
pub const REPO_KEYS: &[&str] = &[
    "terminals",
    "startup",
    "shutdown",
    "ready",
    "env",
    "path_prepend",
    "default_agent",
];

/// Allele- and workspace-wide names for settings a project spells as its own
/// field: a project entry sets `remote`, not `git_remote` (DEV-1510).
const PROJECT_SPELLING: &[(&str, &str)] = &[
    ("git_remote", "remote"),
    ("git_base_branch", "default_branch"),
];

/// How `key` (a `settings.json` key) is spelled in `scope`'s table: a project
/// entry and `allele.json` say `remote`, not `git_remote` (DEV-1512 reads and
/// writes each scope's own table by this).
pub fn spelled_at(scope: Scope, key: &str) -> &str {
    match scope {
        Scope::Project | Scope::Repo => PROJECT_SPELLING
            .iter()
            .find(|(k, _)| *k == key)
            .map_or(key, |(_, field)| field),
        Scope::Allele | Scope::Workspace => key,
    }
}

/// Is `value` "not set here"? See the module docs.
pub fn is_unset_value(value: &Value) -> bool {
    is_unset(value)
}

/// Tables that replace whole instead of merging key by key (DEV-488).
const REPLACE_WHOLE: &[&str] = &["env"];

/// Why a key in a workspace file or `allele.json` does not apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    AlleleOnly,
    WindowLevel,
    NotASetting,
    /// A [`ProjectSettings`]-only key in a workspace's `[settings]`.
    ProjectOnly,
    Unknown,
    /// A workspace-wide name in a project entry; the project field to use.
    UseProjectKey(&'static str),
    /// A key `allele.json` may not set ([`REPO_KEYS`]).
    NotFromRepo,
    /// The value is the wrong type or out of range; serde's message.
    Invalid(String),
}

/// A key that was ignored, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub scope: Scope,
    pub key: String,
    pub problem: Problem,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = &self.key;
        match &self.problem {
            Problem::AlleleOnly => write!(
                f,
                "`{key}` is set once for this Mac, under Allele; a workspace or project cannot \
                 change it"
            ),
            Problem::WindowLevel => write!(
                f,
                "`{key}` is about the window; set it for the workspace, not one project"
            ),
            Problem::NotASetting => write!(f, "`{key}` cannot be overridden"),
            Problem::ProjectOnly => write!(
                f,
                "`{key}` is set per project; put it in a [project.settings] table"
            ),
            Problem::Unknown => write!(f, "`{key}` is not a setting this Allele knows"),
            Problem::UseProjectKey(field) => {
                write!(f, "`{key}` is spelled `{field}` in a project entry")
            }
            Problem::NotFromRepo => write!(
                f,
                "`{key}` cannot be set from allele.json; only {} can",
                REPO_KEYS.join(", ")
            ),
            Problem::Invalid(why) => write!(f, "`{key}` has an unusable value: {why}"),
        }
    }
}

// --- field names --------------------------------------------------------------

/// A `Deserializer` that answers nothing and records the field list a
/// derived `Deserialize` hands to `deserialize_struct`. That list is serde's
/// own, renames applied, so it cannot drift from the struct the way a
/// hand-kept list (or a serialised default, which drops
/// `skip_serializing_if` fields) would.
struct FieldProbe<'a>(&'a mut &'static [&'static str]);

impl<'de> serde::Deserializer<'de> for FieldProbe<'_> {
    type Error = serde::de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
        Err(serde::de::Error::custom("field probe"))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Self::Error> {
        *self.0 = fields;
        Err(serde::de::Error::custom("field probe"))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
        byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map
        enum identifier ignored_any
    }
}

/// The serialized field names of a derived-`Deserialize` struct, in
/// declaration order. Empty for anything that is not a struct.
pub fn fields_of<T: DeserializeOwned>() -> &'static [&'static str] {
    let mut fields: &'static [&'static str] = &[];
    let _ = T::deserialize(FieldProbe(&mut fields));
    fields
}

/// Every `settings.json` key.
pub fn settings_keys() -> &'static BTreeSet<&'static str> {
    static KEYS: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    KEYS.get_or_init(|| fields_of::<Settings>().iter().copied().collect())
}

/// Every [`ProjectSettings`] key.
pub fn project_keys() -> &'static BTreeSet<&'static str> {
    static KEYS: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    KEYS.get_or_init(|| fields_of::<ProjectSettings>().iter().copied().collect())
}

// --- layers ---------------------------------------------------------------------

/// Which struct checks a key's value.
#[derive(Clone, Copy)]
enum Target {
    Setting,
    Project,
}

/// May `scope` set `key`, and if so, what checks its value?
fn classify(scope: Scope, key: &str) -> Result<Target, Problem> {
    let settings = settings_keys().contains(key);
    let project = project_keys().contains(key);
    match scope {
        Scope::Allele => Ok(if project && !settings {
            Target::Project
        } else {
            Target::Setting
        }),
        Scope::Workspace => {
            if NOT_A_SETTING.contains(&key) {
                Err(Problem::NotASetting)
            } else if ALLELE_ONLY.contains(&key) {
                Err(Problem::AlleleOnly)
            } else if settings {
                Ok(Target::Setting)
            } else if project {
                Err(Problem::ProjectOnly)
            } else {
                Err(Problem::Unknown)
            }
        }
        // Project-field names first: `remote` here is the git remote.
        Scope::Repo if !REPO_KEYS.contains(&key) => Err(Problem::NotFromRepo),
        Scope::Project | Scope::Repo => {
            if let Some((_, field)) = PROJECT_SPELLING.iter().find(|(k, _)| *k == key) {
                Err(Problem::UseProjectKey(field))
            } else if project {
                Ok(Target::Project)
            } else if NOT_A_SETTING.contains(&key) {
                Err(Problem::NotASetting)
            } else if ALLELE_ONLY.contains(&key) {
                Err(Problem::AlleleOnly)
            } else if WINDOW_LEVEL.contains(&key) {
                Err(Problem::WindowLevel)
            } else if settings {
                Ok(Target::Setting)
            } else {
                Err(Problem::Unknown)
            }
        }
    }
}

/// Does `value` deserialize as `key` of the target struct? Every field of
/// both structs has a serde default, so a one-key object isolates the value.
fn check_value(target: Target, key: &str, value: &Value) -> Result<(), String> {
    let one = Value::Object(Map::from_iter([(key.to_string(), value.clone())]));
    match target {
        Target::Setting => serde_json::from_value::<Settings>(one).map(drop),
        Target::Project => serde_json::from_value::<ProjectSettings>(one).map(drop),
    }
    .map_err(|e| e.to_string())
}

/// "Not set here": see the module docs.
fn is_unset(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// Keep what `scope` may set and has set, with a usable value.
fn build_layer(scope: Scope, raw: Map<String, Value>) -> (Map<String, Value>, Vec<Warning>) {
    let mut layer = Map::new();
    let mut warnings = Vec::new();
    for (key, value) in raw {
        if is_unset(&value) {
            continue;
        }
        let checked = classify(scope, &key)
            .and_then(|target| check_value(target, &key, &value).map_err(Problem::Invalid));
        match checked {
            Ok(()) => {
                layer.insert(key, value);
            }
            Err(problem) => warnings.push(Warning {
                scope,
                key,
                problem,
            }),
        }
    }
    (layer, warnings)
}

fn toml_to_json(table: &toml::Table) -> Map<String, Value> {
    table
        .iter()
        // A TOML datetime becomes a marker object here, which then fails the
        // value check and is reported, rather than vanishing.
        .map(|(k, v)| (k.clone(), serde_json::to_value(v).unwrap_or(Value::Null)))
        .collect()
}

fn object(value: Result<Value, serde_json::Error>) -> Map<String, Value> {
    match value {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// Allele's layer: every settings key with its value, plus the project-only
/// keys at their built-in defaults. The machine's `remote` and the project
/// list are left out; see the module docs.
fn allele_layer(settings: &Settings) -> Map<String, Value> {
    let mut layer = object(serde_json::to_value(ProjectSettings::default()));
    let mut own = object(serde_json::to_value(settings));
    own.remove("remote");
    for key in NOT_A_SETTING {
        own.remove(*key);
    }
    layer.extend(own);
    layer
}

/// An `allele.json` object as a layer: `agent` is the default-agent
/// override, `preview` is not a setting.
fn repo_raw(allele_json: &Value) -> Map<String, Value> {
    let mut raw = allele_json.as_object().cloned().unwrap_or_default();
    raw.remove("preview");
    if let Some(agent) = raw.remove("agent") {
        raw.insert("default_agent".into(), agent);
    }
    raw
}

/// What would be ignored in a workspace's `[settings]`.
pub fn check_workspace_table(table: &toml::Table) -> Vec<Warning> {
    build_layer(Scope::Workspace, toml_to_json(table)).1
}

/// What would be ignored in a project entry's `[project.settings]`.
pub fn check_entry_table(table: &toml::Table) -> Vec<Warning> {
    build_layer(Scope::Project, toml_to_json(table)).1
}

/// The [`ProjectSettings`] fields of an entry table, typed. Unusable values
/// are left at their defaults.
pub(super) fn project_settings_from_table(table: &toml::Table) -> ProjectSettings {
    let (layer, _) = build_layer(Scope::Project, toml_to_json(table));
    let fields: Map<String, Value> = layer
        .into_iter()
        .filter(|(k, _)| project_keys().contains(k.as_str()))
        .collect();
    serde_json::from_value(Value::Object(fields)).unwrap_or_default()
}

/// Replace an entry table's [`ProjectSettings`] fields with `settings`',
/// leaving its other keys alone. Unset fields are removed.
pub(super) fn write_project_settings(table: &mut toml::Table, settings: &ProjectSettings) {
    for key in project_keys() {
        table.remove(*key);
    }
    for (key, value) in object(serde_json::to_value(settings)) {
        if is_unset(&value) {
            continue;
        }
        match toml::Value::try_from(&value) {
            Ok(v) => {
                table.insert(key, v);
            }
            Err(e) => error!("workspace entry: could not store `{key}`: {e}"),
        }
    }
}

/// Merge `top` over `base`: tables key by key, anything else replaced.
fn deep_merge(base: &mut Value, top: &Value) {
    match (base, top) {
        (Value::Object(b), Value::Object(t)) => {
            for (k, v) in t {
                match b.get_mut(k) {
                    Some(existing) => deep_merge(existing, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (base, top) => *base = top.clone(),
    }
}

/// How an [`ADDITIVE`] entry is compared: trimmed, without a trailing `/`,
/// as [`crate::settings::merge_cleanup_paths`] does.
fn additive_item(value: &Value) -> Option<Value> {
    match value {
        Value::String(s) => {
            let s = s.trim().trim_end_matches('/');
            (!s.is_empty()).then(|| Value::String(s.to_string()))
        }
        Value::Null => None,
        other => Some(other.clone()),
    }
}

// --- resolution -----------------------------------------------------------------

/// The layers for one project (or one workspace, or Allele alone), ready to
/// answer "what is this setting, and who set it?".
///
/// ```ignore
/// let r = Resolution::new(&settings)
///     .with_workspace(&workspace)
///     .with_entry(workspace.entry(path)?)
///     .with_repo_at(path);
/// let rest = r.get_as::<u64>("rest_after_hours"); // value + Scope
/// ```
///
/// Building one serialises the settings once; querying is cheap. It reads no
/// disk except [`Self::with_repo_at`]. Do not build one per frame in render.
#[derive(Debug, Clone)]
pub struct Resolution {
    allele: Settings,
    /// Allele's layer first, then the others in [`Scope`] order.
    layers: Vec<(Scope, Map<String, Value>)>,
    warnings: Vec<Warning>,
}

impl Resolution {
    /// Allele's values alone.
    pub fn new(allele: &Settings) -> Self {
        Self {
            allele: allele.clone(),
            layers: vec![(Scope::Allele, allele_layer(allele))],
            warnings: Vec::new(),
        }
    }

    /// Allele's values under one project's `settings.json` settings, with no
    /// workspace: what every consumer sees until windows open a workspace
    /// (DEV-1506).
    pub fn for_project(allele: &Settings, project: &ProjectSettings) -> Self {
        Self::new(allele).with_project(project)
    }

    fn with_layer(mut self, scope: Scope, raw: Map<String, Value>) -> Self {
        let (layer, warnings) = build_layer(scope, raw);
        self.layers.retain(|(s, _)| *s != scope);
        self.warnings.retain(|w| w.scope != scope);
        self.layers.push((scope, layer));
        self.layers.sort_by_key(|(s, _)| *s);
        self.warnings.extend(warnings);
        self
    }

    /// Add (or replace) the workspace layer.
    pub fn with_workspace(self, workspace: &Workspace) -> Self {
        self.with_layer(Scope::Workspace, toml_to_json(&workspace.settings))
    }

    /// Add (or replace) the project layer from a workspace entry.
    pub fn with_entry(self, entry: &ProjectEntry) -> Self {
        self.with_layer(Scope::Project, toml_to_json(&entry.settings))
    }

    /// Add (or replace) the project layer from `settings.json`'s project
    /// settings.
    pub fn with_project(self, project: &ProjectSettings) -> Self {
        self.with_layer(Scope::Project, object(serde_json::to_value(project)))
    }

    /// Add (or replace) the repo layer from a parsed `allele.json`.
    pub fn with_repo(self, allele_json: &Value) -> Self {
        self.with_layer(Scope::Repo, repo_raw(allele_json))
    }

    /// Add the repo layer from `<project_root>/allele.json`, if there is a
    /// readable one. Reads the disk: not for render. A malformed file is
    /// already reported by [`crate::config::ProjectConfig::load`].
    pub fn with_repo_at(self, project_root: &Path) -> Self {
        let parsed = std::fs::read_to_string(project_root.join("allele.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        match parsed {
            Some(json) => self.with_repo(&json),
            None => self,
        }
    }

    /// Keys that were ignored, and why, across the layers added.
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }

    /// The keys `scope` sets ("LightHouse · 4 overrides", S8).
    pub fn set_at(&self, scope: Scope) -> Vec<&str> {
        if scope == Scope::Allele {
            return Vec::new();
        }
        self.layers
            .iter()
            .filter(|(s, _)| *s == scope)
            .flat_map(|(_, layer)| layer.keys().map(String::as_str))
            .collect()
    }

    /// Every scope's part in `key`, least specific first. Scopes that were
    /// not added are left out; added ones that set nothing say `None`.
    pub fn chain(&self, key: &str) -> Vec<Step> {
        self.layers
            .iter()
            .map(|(scope, layer)| Step {
                scope: *scope,
                value: layer.get(key).cloned(),
            })
            .collect()
    }

    /// The value of `key` and the most specific scope that set any of it.
    /// `None` for a key that is not a setting.
    pub fn get(&self, key: &str) -> Option<Resolved<Value>> {
        if ADDITIVE.contains(&key) {
            let items = self.additive(key);
            let scope = self
                .layers
                .iter()
                .filter(|(_, layer)| layer.contains_key(key))
                .map(|(s, _)| *s)
                .max()?;
            return Some(Resolved {
                value: Value::Array(items.into_iter().map(|r| r.value).collect()),
                scope,
            });
        }
        let mut out: Option<Resolved<Value>> = None;
        for (scope, layer) in &self.layers {
            let Some(value) = layer.get(key) else {
                continue;
            };
            match &mut out {
                Some(acc) if !REPLACE_WHOLE.contains(&key) => {
                    deep_merge(&mut acc.value, value);
                    acc.scope = *scope;
                }
                _ => {
                    out = Some(Resolved {
                        value: value.clone(),
                        scope: *scope,
                    })
                }
            }
        }
        out
    }

    /// [`Self::get`], typed. `None` also when the resolved value does not
    /// fit `T`, which only a wrong `T` can cause: values are checked as
    /// layers are added.
    pub fn get_as<T: DeserializeOwned>(&self, key: &str) -> Option<Resolved<T>> {
        let r = self.get(key)?;
        let value = serde_json::from_value(r.value).ok()?;
        Some(Resolved {
            value,
            scope: r.scope,
        })
    }

    /// An [`ADDITIVE`] list, each entry with the scope that added it:
    /// Allele's first, then the workspace's, the project's, the repo's.
    /// Blank entries and repeats are dropped; a repeat keeps its first scope.
    fn additive(&self, key: &str) -> Vec<Resolved<Value>> {
        let mut out: Vec<Resolved<Value>> = Vec::new();
        for (scope, layer) in &self.layers {
            let Some(Value::Array(items)) = layer.get(key) else {
                continue;
            };
            for item in items.iter().filter_map(additive_item) {
                if !out.iter().any(|r| r.value == item) {
                    out.push(Resolved {
                        value: item,
                        scope: *scope,
                    });
                }
            }
        }
        out
    }

    /// The cleanup paths for this project's sessions, each with its scope
    /// ("7 from Allele, 2 from LightHouse", S6). The union of every scope,
    /// in scope order.
    pub fn cleanup_paths(&self) -> Vec<Resolved<String>> {
        self.additive("session_cleanup_paths")
            .into_iter()
            .filter_map(|r| match r.value {
                Value::String(s) => Some(Resolved {
                    value: s,
                    scope: r.scope,
                }),
                _ => None,
            })
            .collect()
    }

    /// The effective `settings.json` values: Allele's, with every override
    /// applied. Allele-only settings and the project list are Allele's.
    ///
    /// Built through serde, so a field marked `skip_serializing` comes back
    /// at its default (today only `NamingModelConfig`'s two unused ones).
    /// Use it to read values; save Allele's own `Settings`, never this.
    pub fn settings(&self) -> Settings {
        let mut merged = object(serde_json::to_value(&self.allele));
        for key in settings_keys() {
            if ALLELE_ONLY.contains(key) || NOT_A_SETTING.contains(key) {
                continue;
            }
            if let Some(r) = self.get(key).filter(|r| r.scope != Scope::Allele) {
                merged.insert((*key).to_string(), r.value);
            }
        }
        serde_json::from_value(Value::Object(merged)).unwrap_or_else(|e| {
            // Unreachable while values are checked as layers are added; if it
            // ever happens, Allele's own values are the safe answer.
            error!("settings resolution produced unusable settings ({e}); using Allele's");
            self.allele.clone()
        })
    }

    /// The effective project settings: every [`ProjectSettings`] field
    /// resolved, including the ones it shares with `settings.json`
    /// (`git_pull_before_new_session`, `rest_after_hours`,
    /// `archive_retention_days`, and the merged cleanup paths).
    pub fn project_settings(&self) -> ProjectSettings {
        let fields: Map<String, Value> = project_keys()
            .iter()
            .filter_map(|key| self.get(key).map(|r| ((*key).to_string(), r.value)))
            .collect();
        serde_json::from_value(Value::Object(fields)).unwrap_or_else(|e| {
            error!("project settings resolution failed ({e}); using defaults");
            ProjectSettings::default()
        })
    }
}

#[path = "resolve_tests.rs"]
mod tests;
