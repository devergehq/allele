//! Settings → Projects (frame S2): the remote and base branch every project
//! inherits, then every project with what it sets itself (blue), whether a
//! versioned allele.json in its repo sets values (teal), and filters. *Open*
//! shows a project's own settings at project scope (DEV-1512, frame S6),
//! which is where its startup and shutdown commands, drawer terminals,
//! environment and PATH are now set.
//!
//! The list is the projects of the scope being shown: the workspace's at
//! workspace scope, otherwise this window's own.

use std::path::{Path, PathBuf};

use gpui::*;

use super::repo_defaults::{RepoDefaultsSection, DEFAULT_BASE_BRANCH, DEFAULT_REMOTE};
use super::row::{group, ChipTone, SettingRow};
use super::scope::Target;
use super::scope_ui::ScopeState;
use super::search::SettingSpec;
use super::SettingsWindowState;
use crate::theme::theme;
use crate::workspace::resolve::is_unset_value;

/// What a project can set for itself. Not a row of its own: each project's
/// values are on its page at project scope. It stands for them in search, so
/// "startup" or "env" still finds this pane.
const PROJECT_OWN: SettingSpec = SettingSpec {
    id: "project-own-settings",
    group: "Projects",
    label: "Each project's own settings",
    help: "Startup and shutdown commands, drawer terminals, environment and PATH. Open a \
           project to set them; allele.json in its repo wins where it sets a value.",
    key: None,
    keywords: &[
        "project",
        "repository",
        "repo",
        "per-project",
        "orchestration",
        "precedence",
        "source",
        "terminal",
        "env",
        "variable",
        "config",
        "allele.json",
        "startup",
        "shutdown",
        "ready",
    ],
};

/// Every Projects row search knows, in pane order (DEV-1513). The projects
/// themselves are data, listed under [`PROJECT_OWN`]'s heading.
pub(super) const SETTINGS: &[SettingSpec] = &[DEFAULT_REMOTE, DEFAULT_BASE_BRANCH, PROJECT_OWN];

/// The project list's filter and each repo's allele.json.
pub(super) struct ProjectsSection {
    filter: Filter,
    /// Each project's allele.json, read once per window rather than per frame.
    repo_configs: std::cell::RefCell<std::collections::HashMap<PathBuf, RepoConfig>>,
}

impl ProjectsSection {
    pub(super) fn new(_cx: &mut Context<SettingsWindowState>) -> Self {
        Self {
            filter: Filter::All,
            repo_configs: Default::default(),
        }
    }

    pub(super) fn render(
        &self,
        scope: &ScopeState,
        repo_defaults: &RepoDefaultsSection,
        cx: &mut Context<SettingsWindowState>,
    ) -> impl IntoElement {
        let context = scope.project_context();
        let projects: Vec<ProjectSummary> = scope
            .catalog
            .projects_in(context.as_deref())
            .into_iter()
            .map(|(name, path)| ProjectSummary {
                own: own_count(scope, context.as_deref(), &path),
                repo: self.repo_config(&path),
                path_text: tilde(&path),
                path,
                name,
            })
            .collect();

        let filter = self.filter;
        let mut rows: Vec<AnyElement> = Vec::new();
        for project in projects.iter().filter(|p| filter.admits(p)) {
            rows.push(project_row(project, context.clone(), cx));
        }
        if rows.is_empty() {
            rows.push(
                SettingRow::new("no-projects", "No projects match")
                    .help("Choose All to see every project.")
                    .into_any_element(),
            );
        }

        let saved_in = match &context {
            Some(_) => "workspace.toml",
            None => "settings.json",
        };
        let count = super::scope::count(projects.len(), "project", "projects");
        let description: SharedString = format!(
            "{count}. Open one to set what it does differently; its settings are saved in \
             {saved_in}, and allele.json in its repo wins where it sets a value."
        )
        .into();

        let defaults: Vec<AnyElement> = [&DEFAULT_REMOTE, &DEFAULT_BASE_BRANCH]
            .iter()
            .filter_map(|spec| repo_defaults.setting(spec.id, cx))
            .filter(SettingRow::shown)
            .map(IntoElement::into_any_element)
            .collect();
        let mut pane = super::row::pane(
            "projects-pane",
            "Projects",
            description,
            super::settings_file_link(cx),
        );
        if !defaults.is_empty() {
            pane = pane.child(group(DEFAULT_REMOTE.group, defaults));
        }
        pane.child(self.filters(&projects, cx))
            .child(group(PROJECT_OWN.group, rows))
    }

    /// What `source`'s allele.json does, read once per window.
    fn repo_config(&self, source: &Path) -> RepoConfig {
        self.repo_configs
            .borrow_mut()
            .entry(source.to_path_buf())
            .or_insert_with(|| RepoConfig::read(source))
            .clone()
    }

    /// All / Set their own / Have allele.json, each with its count.
    fn filters(&self, projects: &[ProjectSummary], cx: &mut Context<SettingsWindowState>) -> Div {
        let mut bar = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for filter in [Filter::All, Filter::OwnSettings, Filter::AlleleJson] {
            let n = projects.iter().filter(|p| filter.admits(p)).count();
            let on = self.filter == filter;
            bar = bar.child(
                div()
                    .id(SharedString::from(format!(
                        "project-filter-{}",
                        filter.label()
                    )))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(3.0))
                    .rounded_full()
                    .border_1()
                    .border_color(theme().border_default)
                    .bg(if on {
                        theme().bg_raised
                    } else {
                        theme().bg_base
                    })
                    .text_size(px(11.0))
                    .text_color(if on {
                        theme().text_primary
                    } else {
                        theme().text_secondary
                    })
                    .hover(|s| s.bg(theme().bg_raised))
                    .child(format!("{} \u{b7} {n}", filter.label()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.projects.filter = filter;
                            cx.notify();
                        }),
                    ),
            );
        }
        bar
    }
}

/// One project: name and folder, what it sets itself, and Open › to its
/// page at project scope.
fn project_row(
    project: &ProjectSummary,
    workspace: Option<PathBuf>,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    let target = Target::Project {
        workspace,
        path: project.path.clone(),
    };
    let id = SharedString::from(format!("project-open-{}", project.path.display()));
    let open = div()
        .id(id)
        .cursor_pointer()
        .text_size(px(11.0))
        .text_color(theme().accent)
        .hover(|s| s.text_color(theme().lavender))
        .child("Open \u{203a}")
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.set_target(target.clone(), cx);
            }),
        );
    let (chip_text, tone) = project.chip();
    SettingRow::new(
        SharedString::from(format!("project-{}", project.path.display())),
        project.name.clone(),
    )
    .help(project.path_text.clone())
    .control(open)
    .chip(chip_text, tone)
    .into_any_element()
}

/// How many settings the project at `path` sets itself, in `workspace` (or
/// in settings.json for `None`).
fn own_count(scope: &ScopeState, workspace: Option<&Path>, path: &Path) -> usize {
    match workspace {
        Some(file) => scope
            .catalog
            .workspace(file)
            .and_then(|w| w.workspace.entry(path))
            .map(|e| {
                serde_json::to_value(&e.settings)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default()
                    .values()
                    .filter(|v| !is_unset_value(v))
                    .count()
            })
            .unwrap_or(0),
        None => scope
            .catalog
            .legacy
            .iter()
            .flatten()
            .find(|p| p.path == path)
            .map_or(0, |p| own_settings_count(&p.settings)),
    }
}

/// What the project list shows for one project.
struct ProjectSummary {
    name: String,
    path: PathBuf,
    path_text: String,
    /// How many of its settings it sets itself.
    own: usize,
    repo: RepoConfig,
}

impl ProjectSummary {
    /// The chip: allele.json first (teal), then its own settings (blue), else
    /// it uses Allele's.
    fn chip(&self) -> (String, ChipTone) {
        match (&self.repo, self.own) {
            (RepoConfig::Invalid, _) => ("allele.json invalid".into(), ChipTone::Danger),
            (RepoConfig::Locks(n), _) => (format!("allele.json \u{b7} {n} locked"), ChipTone::Teal),
            (RepoConfig::Absent, 0) => ("Uses Allele's".into(), ChipTone::Plain),
            (RepoConfig::Absent, n) => (format!("{n} of its own"), ChipTone::Accent),
        }
    }
}

/// The project list's filters (frame S2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    OwnSettings,
    AlleleJson,
}

impl Filter {
    fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::OwnSettings => "Set their own",
            Filter::AlleleJson => "Have allele.json",
        }
    }

    fn admits(self, project: &ProjectSummary) -> bool {
        match self {
            Filter::All => true,
            Filter::OwnSettings => project.own > 0,
            Filter::AlleleJson => !matches!(project.repo, RepoConfig::Absent),
        }
    }
}

/// What a repo's versioned allele.json does to a project.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RepoConfig {
    Absent,
    /// It parses and sets this many values, which win over the UI's.
    Locks(usize),
    Invalid,
}

impl RepoConfig {
    fn read(source: &std::path::Path) -> Self {
        if !source.join("allele.json").exists() {
            return RepoConfig::Absent;
        }
        match crate::config::ProjectConfig::load(source) {
            Some(config) => RepoConfig::Locks(locked_count(&config)),
            None => RepoConfig::Invalid,
        }
    }
}

/// How many of a project's settings it sets itself, rather than using
/// Allele's.
fn own_settings_count(s: &crate::settings::ProjectSettings) -> usize {
    [
        s.default_branch.is_some(),
        s.remote.is_some(),
        !s.terminals.is_empty(),
        s.startup.is_some(),
        s.shutdown.is_some(),
        s.ready.is_some(),
        !s.env.is_empty(),
        !s.path_prepend.is_empty(),
        !s.session_cleanup_paths.is_empty(),
        s.git_pull_before_new_session.is_some(),
        s.rest_after_hours.is_some(),
        s.archive_retention_days.is_some(),
    ]
    .into_iter()
    .filter(|set| *set)
    .count()
}

/// How many values a repo's allele.json sets.
fn locked_count(c: &crate::config::ProjectConfig) -> usize {
    [
        !c.terminals.is_empty(),
        c.preview.is_some(),
        c.agent.is_some(),
        c.startup.is_some(),
        c.shutdown.is_some(),
        c.ready.is_some(),
        !c.env.is_empty(),
        !c.path_prepend.is_empty(),
    ]
    .into_iter()
    .filter(|set| *set)
    .count()
}

/// `~/Sites/app` for a path under home.
pub(super) fn tilde(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| {
        path.strip_prefix(home)
            .ok()
            .map(|r| r.display().to_string())
    }) {
        Some(rest) => format!("~/{rest}"),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    // Named imports, not a glob: this module does `use gpui::*`, and gpui
    // exports its own `test` attribute macro. Re-exporting it through
    // `super::*` shadows the built-in one and blows the macro recursion limit.
    use super::{own_settings_count, ChipTone, Filter, ProjectSummary, RepoConfig};
    use crate::settings::ProjectSettings;

    fn summary(own: usize, repo: RepoConfig) -> ProjectSummary {
        ProjectSummary {
            name: "app".into(),
            path: "/Sites/app".into(),
            path_text: "~/Sites/app".into(),
            own,
            repo,
        }
    }

    #[test]
    fn a_fresh_project_sets_nothing_of_its_own() {
        assert_eq!(own_settings_count(&ProjectSettings::default()), 0);
    }

    #[test]
    fn each_set_value_counts_once() {
        let mut s = ProjectSettings {
            remote: Some("upstream".into()),
            startup: Some("start.sh".into()),
            ..ProjectSettings::default()
        };
        s.env.insert("A".into(), "1".into());
        s.env.insert("B".into(), "2".into());
        // Two env vars are one setting: the project's environment.
        assert_eq!(own_settings_count(&s), 3);
    }

    #[test]
    fn the_chip_says_what_a_project_does() {
        assert_eq!(
            summary(0, RepoConfig::Absent).chip(),
            ("Uses Allele's".to_string(), ChipTone::Plain)
        );
        assert_eq!(
            summary(3, RepoConfig::Absent).chip(),
            ("3 of its own".to_string(), ChipTone::Accent)
        );
        assert_eq!(
            summary(3, RepoConfig::Locks(2)).chip(),
            ("allele.json \u{b7} 2 locked".to_string(), ChipTone::Teal)
        );
        assert_eq!(summary(0, RepoConfig::Invalid).chip().1, ChipTone::Danger);
    }

    #[test]
    fn the_filters_pick_their_projects() {
        let plain = summary(0, RepoConfig::Absent);
        let own = summary(2, RepoConfig::Absent);
        let locked = summary(0, RepoConfig::Locks(1));
        assert!([&plain, &own, &locked]
            .iter()
            .all(|p| Filter::All.admits(p)));
        assert!(!Filter::OwnSettings.admits(&plain));
        assert!(Filter::OwnSettings.admits(&own));
        assert!(!Filter::AlleleJson.admits(&own));
        assert!(Filter::AlleleJson.admits(&locked));
        assert!(Filter::AlleleJson.admits(&summary(0, RepoConfig::Invalid)));
    }

    #[test]
    fn allele_json_is_read_from_the_repo() {
        let dir = std::env::temp_dir().join(format!("allele-repo-config-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(RepoConfig::read(&dir), RepoConfig::Absent);
        std::fs::write(dir.join("allele.json"), "{ not json").unwrap();
        assert_eq!(RepoConfig::read(&dir), RepoConfig::Invalid);
        std::fs::write(
            dir.join("allele.json"),
            r#"{"startup": "start.sh", "terminals": [{"label": "web", "command": "npm run dev"}]}"#,
        )
        .unwrap();
        let read = RepoConfig::read(&dir);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(read, RepoConfig::Locks(2));
    }
}
