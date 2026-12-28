//! The workspace a window shows (DEV-1506).
//!
//! A workspace window's `AppState` carries an [`OpenWorkspace`]: the
//! `workspace.toml` it was opened from, as last read or written. Its projects
//! are the workspace's entries, in order; their settings are the entries'
//! settings; and Allele's settings reach them through the workspace's own
//! `[settings]` layer ([`AppState::scope_settings`]).
//!
//! What a workspace window never writes is `settings.json`'s project list:
//! that list belongs to the all-projects window (and to DEV-1508's import).
//! Project changes in a workspace window go to its `workspace.toml`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::app_state::AppState;
use crate::project::Project;
use crate::settings::Settings;
use crate::workspace::{ProjectEntry, Workspace};

/// A workspace open in a window.
#[derive(Debug, Clone)]
pub(crate) struct OpenWorkspace {
    /// Its `workspace.toml`.
    pub(crate) file: PathBuf,
    /// As last read or written.
    pub(crate) workspace: Workspace,
}

/// The folder name of the workspace whose file is `file`
/// (`…/workspaces/<folder>/workspace.toml`).
pub(crate) fn folder_of(file: &Path) -> Option<String> {
    Some(file.parent()?.file_name()?.to_string_lossy().into_owned())
}

/// The workspace's projects, built from its entries in order. Every entry
/// must have an id ([`Workspace::assign_ids`]) before this is called.
pub(crate) fn projects_of(workspace: &Workspace) -> Vec<Project> {
    let mut seen = std::collections::HashSet::new();
    workspace
        .projects
        .iter()
        // A folder listed twice: the first entry is the one used
        // (`Workspace::check` reports the rest).
        .filter(|e| seen.insert(e.path.clone()))
        .map(project_of)
        .collect()
}

/// The sidebar project for one entry: its name, folder, id and settings.
pub(crate) fn project_of(entry: &ProjectEntry) -> Project {
    let mut project = Project::new(entry.display_name(), entry.path.clone());
    if let Some(id) = &entry.id {
        project.id = id.clone();
    }
    project.settings = entry.project_settings();
    project
}

/// `workspace` with its entries rebuilt from `projects`, the window's
/// sidebar: same order, each project's settings written into its entry. An
/// entry keeps every key it already had that is not a project setting. A
/// project with no entry yet gets one.
pub(crate) fn with_projects(workspace: &Workspace, projects: &[Project]) -> Workspace {
    let mut out = workspace.clone();
    out.projects = projects
        .iter()
        .map(|project| {
            let mut entry = workspace
                .projects
                .iter()
                .find(|e| e.id.as_deref() == Some(project.id.as_str()))
                .cloned()
                .unwrap_or_else(|| {
                    let mut e = ProjectEntry::new(project.source_path.clone());
                    e.id = Some(project.id.clone());
                    e
                });
            entry.path = project.source_path.clone();
            entry.set_project_settings(&project.settings);
            // The folder's own name is the default, so only a different name
            // is written.
            let default_name = ProjectEntry::new(project.source_path.clone()).display_name();
            entry.name = (project.name != default_name).then(|| project.name.clone());
            entry
        })
        .collect();
    out
}

/// The window title: the workspace's name, or "Allele" for the all-projects
/// window; flagged when the data root is redirected, since the title is the
/// only marker visible while Allele is not in front.
pub(crate) fn window_title(workspace: Option<&OpenWorkspace>) -> String {
    let name = workspace.map_or("Allele", |o| o.workspace.name.as_str());
    if crate::paths::is_redirected() {
        format!("{name} — SANDBOX")
    } else {
        name.to_string()
    }
}

/// [`AppState::scope_settings`] from its parts, for a caller already holding
/// a mutable borrow of `AppState.projects`.
pub(crate) fn scope_settings(allele: &Settings, workspace: Option<&OpenWorkspace>) -> Settings {
    match workspace {
        Some(open) => crate::workspace::resolve::Resolution::new(allele)
            .with_workspace(&open.workspace)
            .settings(),
        None => allele.clone(),
    }
}

/// Write a workspace window's `workspace.toml`. Logged, not surfaced: like
/// `settings.json`, the next change writes it again.
pub(crate) fn save_workspace(open: &OpenWorkspace) {
    if let Err(e) = open.workspace.save_to(&open.file) {
        tracing::warn!("could not save {}: {e}", open.file.display());
    }
}

impl AppState {
    /// Allele's settings as this window's projects see them: `settings.json`
    /// under the workspace's `[settings]` layer, or `settings.json` alone in
    /// the all-projects window. Project settings resolve over this.
    pub(crate) fn scope_settings(&self) -> Settings {
        scope_settings(&self.user_settings, self.workspace.as_ref())
    }

    /// How long `project`'s sessions idle before they fade, resolved from
    /// Allele → workspace → project. `scope` is [`Self::scope_settings`],
    /// passed in so a render resolves the workspace layer once.
    pub(crate) fn rest_after_for(scope: &Settings, project: &Project) -> Duration {
        project.settings.rest_after(scope)
    }

    /// Add `entry` to this window's workspace and its sidebar (Add project…,
    /// DEV-1507). The entry is kept whole, so a copy of another workspace's
    /// entry keeps every key it had, not only the project settings this build
    /// knows. It gets an id of its own: two workspaces' entries for one
    /// folder never share sessions. Refused in the all-projects window, and
    /// for a folder this workspace already has.
    pub(crate) fn add_workspace_entry(
        &mut self,
        mut entry: ProjectEntry,
        cx: &mut gpui::Context<Self>,
    ) -> Result<usize, String> {
        let Some(open) = self.workspace.as_mut() else {
            return Err("This window shows no workspace.".into());
        };
        if self.projects.iter().any(|p| p.source_path == entry.path) {
            return Err(format!("{} is already here.", entry.display_name()));
        }
        entry.id = Some(uuid::Uuid::new_v4().to_string());
        open.workspace.projects.push(entry.clone());
        self.projects.push(project_of(&entry));
        self.mark_settings_dirty();
        cx.notify();
        Ok(self.projects.len() - 1)
    }

    /// The workspace file as it should be written now, or `None` in the
    /// all-projects window.
    pub(crate) fn workspace_snapshot(&self) -> Option<OpenWorkspace> {
        let open = self.workspace.as_ref()?;
        Some(OpenWorkspace {
            file: open.file.clone(),
            workspace: with_projects(&open.workspace, &self.projects),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> Workspace {
        toml::from_str(
            r#"
name = "LightHouse"
colour = "blue"

[[project]]
path = "/src/api"
id = "p-api"
[project.settings]
remote = "upstream"
custom_key = 3

[[project]]
path = "/src/web"
id = "p-web"
name = "Website"
"#,
        )
        .unwrap()
    }

    #[test]
    fn projects_follow_the_entries_in_order_with_their_settings() {
        let projects = projects_of(&workspace());
        let names: Vec<_> = projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["api", "Website"]);
        assert_eq!(projects[0].id, "p-api");
        assert_eq!(projects[0].settings.remote.as_deref(), Some("upstream"));
        assert_eq!(projects[1].settings.remote, None);
    }

    #[test]
    fn writing_back_keeps_unknown_keys_and_takes_order_and_settings() {
        let ws = workspace();
        let mut projects = projects_of(&ws);
        projects.swap(0, 1);
        projects[1].settings.remote = Some("origin".into());
        let mut added = Project::new("tools".into(), PathBuf::from("/src/tools"));
        added.id = "p-tools".into();
        projects.push(added);

        let out = with_projects(&ws, &projects);
        let paths: Vec<_> = out.projects.iter().map(|e| e.path.clone()).collect();
        assert_eq!(
            paths,
            [
                PathBuf::from("/src/web"),
                PathBuf::from("/src/api"),
                PathBuf::from("/src/tools")
            ]
        );
        assert_eq!(out.projects[0].name.as_deref(), Some("Website"));
        let api = &out.projects[1];
        assert_eq!(api.name, None, "the folder's own name is not written");
        assert_eq!(api.project_settings().remote.as_deref(), Some("origin"));
        assert!(api.settings.contains_key("custom_key"), "unknown key kept");
        assert_eq!(out.projects[2].id.as_deref(), Some("p-tools"));
        assert_eq!(out.name, "LightHouse");
    }

    #[test]
    fn missing_ids_are_assigned_once() {
        let mut ws: Workspace =
            toml::from_str("name = \"x\"\n[[project]]\npath = \"/a\"\n").unwrap();
        assert!(ws.assign_ids());
        let id = ws.projects[0].id.clone();
        assert!(id.is_some());
        assert!(!ws.assign_ids(), "nothing new the second time");
        assert_eq!(ws.projects[0].id, id);
    }

    #[test]
    fn a_folder_listed_twice_shows_once() {
        let ws: Workspace = toml::from_str(
            "name = \"x\"\n[[project]]\npath = \"/a\"\nid = \"1\"\n[[project]]\npath = \"/a\"\nid = \"2\"\n",
        )
        .unwrap();
        let projects = projects_of(&ws);
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, "1");
    }

    #[test]
    fn the_folder_names_the_state_file() {
        assert_eq!(
            folder_of(Path::new(
                "/h/.allele/workspaces/light-house/workspace.toml"
            ))
            .as_deref(),
            Some("light-house")
        );
    }

    // ── Through a live window ──────────────────────────────────────────

    use crate::app_state::fixture::{Fixture, FixtureSpec};
    use crate::settings::ProjectSave;

    /// A workspace window over `ws`, saved at a temp `workspace.toml`, with
    /// `settings.json` listing one legacy project.
    fn window_over(
        ws: Workspace,
        dir: &tempfile::TempDir,
        cx: &mut gpui::TestAppContext,
    ) -> (Fixture, PathBuf) {
        let file = dir.path().join("lh").join("workspace.toml");
        ws.save_to(&file).unwrap();
        let mut settings = Settings::default();
        settings.projects.push(ProjectSave {
            id: "legacy".into(),
            name: "legacy".into(),
            source_path: PathBuf::from("/src/legacy"),
            settings: Default::default(),
        });
        let fx = Fixture::build(
            FixtureSpec {
                projects: projects_of(&ws),
                settings: settings.clone(),
                ..FixtureSpec::default()
            },
            cx,
        );
        let open = OpenWorkspace {
            file: file.clone(),
            workspace: ws,
        };
        fx.update(cx, |state, _, _| {
            state.workspace = Some(open);
            state.user_settings = settings;
        });
        (fx, file)
    }

    /// ISC-30: a workspace window's project changes go to its workspace.toml,
    /// and settings.json's project list is written back unchanged.
    #[gpui::test]
    fn project_changes_go_to_the_workspace_file_not_settings_json(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (fx, file) = window_over(workspace(), &dir, cx);
        fx.update(cx, |state, _, _| {
            state.projects[0].settings.remote = Some("fork".into());
            state.projects.swap(0, 1);
            state.mark_settings_dirty();
            state.flush_persistence_blocking();
        });

        let written = Workspace::load(&file).unwrap();
        let ids: Vec<_> = written.projects.iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids, [Some("p-web".into()), Some("p-api".into())]);
        assert_eq!(
            written.projects[1].project_settings().remote.as_deref(),
            Some("fork")
        );
        let saved = fx.settings.snapshot();
        let names: Vec<_> = saved.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["legacy"], "settings.json keeps its own list");
    }

    /// An outside edit to `settings.json` reloads into every open window, and
    /// the file's project list is every project Allele knows. A workspace
    /// window keeps its own members, in memory and in its `workspace.toml`;
    /// only Allele's settings are taken from the file.
    #[gpui::test]
    fn a_settings_reload_does_not_change_the_workspace_members(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (fx, file) = window_over(workspace(), &dir, cx);
        let save = |id: &str, path: &str| ProjectSave {
            id: id.into(),
            name: id.into(),
            source_path: PathBuf::from(path),
            settings: Default::default(),
        };
        let mut edited = Settings::default();
        edited.dispatch.max_sessions = 3;
        // Every project: one of this workspace's (by id), none of p-web, and
        // two that belong to other workspaces.
        // A member's own setting edited in the file, as an agent does.
        let mut api = save("p-api", "/src/api");
        api.name = "api".into();
        api.settings.remote = Some("edited".into());
        edited.projects = vec![
            api,
            save("legacy", "/src/legacy"),
            save("other-ws", "/src/other"),
        ];
        fx.update(cx, |state, window, cx| {
            state.apply_reloaded_settings(edited, window, cx);
            let ids: Vec<_> = state.projects.iter().map(|p| p.id.as_str()).collect();
            assert_eq!(ids, ["p-api", "p-web"], "members unchanged in memory");
            assert_eq!(
                state.user_settings.dispatch.max_sessions, 3,
                "Allele's settings still apply"
            );
            assert_eq!(
                state.projects[0].settings.remote.as_deref(),
                Some("edited"),
                "a member's own settings still follow the file"
            );
            state.mark_settings_dirty();
            state.flush_persistence_blocking();
        });

        let written = Workspace::load(&file).unwrap();
        let ids: Vec<_> = written.projects.iter().map(|e| e.id.clone()).collect();
        assert_eq!(
            ids,
            [Some("p-api".into()), Some("p-web".into())],
            "workspace.toml keeps its own members"
        );
        assert_eq!(
            written.projects[0].project_settings().remote.as_deref(),
            Some("edited")
        );
    }

    /// ISC-29: the sidebar fade resolves Allele → workspace → project.
    #[gpui::test]
    fn rest_after_resolves_through_the_workspace(cx: &mut gpui::TestAppContext) {
        let mut ws = workspace();
        ws.settings.insert("rest_after_hours".into(), 2.into());
        ws.projects[1]
            .settings
            .insert("rest_after_hours".into(), 5.into());
        let dir = tempfile::tempdir().unwrap();
        let (fx, _) = window_over(ws, &dir, cx);
        let hours = fx.update(cx, |state, _, _| {
            let scope = state.scope_settings();
            state
                .projects
                .iter()
                .map(|p| AppState::rest_after_for(&scope, p).as_secs() / 3600)
                .collect::<Vec<_>>()
        });
        assert_eq!(hours, [2, 5], "workspace value, then the entry's own");

        // The all-projects window has no workspace layer: Allele's value.
        let plain = Fixture::with_projects(vec![Project::new("x".into(), "/x".into())], cx);
        let allele_hours = plain.update(cx, |state, _, _| {
            AppState::rest_after_for(&state.scope_settings(), &state.projects[0]).as_secs() / 3600
        });
        assert_eq!(allele_hours, Settings::default().rest_after_hours);
    }

    /// `rest_after` takes a short cut past the resolver (DEV-2081).
    #[test]
    fn rest_after_agrees_with_the_resolver() {
        let allele = Settings {
            rest_after_hours: 7,
            ..Settings::default()
        };
        for own in [None, Some(0), Some(5)] {
            let project = crate::settings::ProjectSettings {
                rest_after_hours: own,
                ..Default::default()
            };
            let resolved = crate::workspace::resolve::Resolution::for_project(&allele, &project)
                .get_as::<u64>("rest_after_hours")
                .unwrap();
            assert_eq!(
                project.rest_after(&allele),
                Duration::from_secs(resolved.value * 3600),
                "{own:?}"
            );
        }
    }

    /// ISC-23: one folder in two workspaces is two projects, each with its
    /// own workspace's settings.
    #[test]
    fn a_project_in_two_workspaces_has_each_ones_settings() {
        let a: Workspace = toml::from_str(
            "name = \"A\"\n[[project]]\npath = \"/src/shared\"\nid = \"a1\"\n[project.settings]\nremote = \"upstream\"\n",
        )
        .unwrap();
        let b: Workspace =
            toml::from_str("name = \"B\"\n[[project]]\npath = \"/src/shared\"\nid = \"b1\"\n")
                .unwrap();
        let (pa, pb) = (&projects_of(&a)[0], &projects_of(&b)[0]);
        assert_eq!(pa.source_path, pb.source_path);
        assert_ne!(pa.id, pb.id, "separate entries, separate sessions");
        assert_eq!(pa.settings.remote.as_deref(), Some("upstream"));
        assert_eq!(pb.settings.remote, None);
    }

    #[test]
    fn the_title_names_the_workspace() {
        let open = OpenWorkspace {
            file: PathBuf::from("/w/lh/workspace.toml"),
            workspace: workspace(),
        };
        assert!(window_title(Some(&open)).starts_with("LightHouse"));
        assert!(window_title(None).starts_with("Allele"));
    }
}
