use crate::session::Session;
use crate::settings::ProjectSettings;
use crate::sidebar::groups::{GroupNameTooLong, GroupOrder};
use crate::sidebar::row_order::{RowKey, RowOrder};
use crate::state::ArchivedSession;
use std::path::PathBuf;
use uuid::Uuid;

/// A session that's mid-clone — shown in the sidebar with a "Cloning..." label.
pub struct LoadingSession {
    pub id: String,
    pub label: String,
    /// Operation-specific progress text rendered beside the originating row.
    pub status: String,
    /// It is a discarded session whose folder is being put away, not a new one.
    pub archiving: bool,
}

/// A project is a source directory that hosts zero or more sessions.
/// Each session runs in an APFS clone of the source, stored under
/// `~/.allele/sessions/<project-name>/<session-id>/` — its session folder.
pub struct Project {
    pub id: String,
    pub name: String,
    pub source_path: PathBuf,
    pub sessions: Vec<Session>,
    pub loading_sessions: Vec<LoadingSession>,
    /// Archived session metadata — populated from state.json at startup
    /// and updated on restore/delete actions. The corresponding git refs
    /// live in canonical as `refs/allele/archive/<session-id>`.
    pub archives: Vec<ArchivedSession>,
    /// Per-project settings (default branch, remote, terminals, etc.).
    pub settings: ProjectSettings,
    /// Sidebar group names, in the order this project first saw them (DEV-853).
    ///
    /// Per project because a group belongs to one project: the same name in two
    /// projects is two groups. Stored and rehydrated from `state.json` rather
    /// than derived from the sessions, which is what lets a group that empties
    /// and refills come back in its old position instead of jumping to the end.
    pub group_order: GroupOrder,
    /// Where paired Macs' sessions sit among this Mac's (DEV-2029). Empty
    /// while the project has none.
    pub row_order: RowOrder,
    /// The project's Git remote in the form that may leave this Mac
    /// ([`crate::sync::identity::shareable_remote`]). `None` until
    /// `startup::project_remotes` has read it, or when there is none to send.
    /// Never saved.
    pub git_remote: Option<String>,
    /// What this project's last ready check on this Mac found (DEV-2031).
    /// `None` before the first one, and when it has no check. Never saved.
    pub readiness: Option<crate::ready::Readiness>,
}

impl Project {
    pub fn new(name: String, source_path: PathBuf) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            source_path,
            sessions: Vec::new(),
            loading_sessions: Vec::new(),
            archives: Vec::new(),
            settings: ProjectSettings::default(),
            group_order: GroupOrder::default(),
            row_order: RowOrder::default(),
            git_remote: None,
            readiness: None,
        }
    }

    /// Which project this is, as far as another Mac can tell.
    pub fn identity(&self) -> crate::sync::ProjectIdentity {
        crate::sync::ProjectIdentity {
            name: self.name.clone(),
            git_remote: self.git_remote.clone(),
        }
    }

    /// Move a session row to where `to` is: the drop half of dragging it.
    /// `sessions` follows, so a session on this Mac has one position and not
    /// two. Returns whether anything moved.
    pub(crate) fn move_row(&mut self, from: &RowKey, to: &RowKey) -> bool {
        // A project with no remote session keeps no list between moves.
        let mut order = std::mem::take(&mut self.row_order);
        let only_local = order.is_empty();
        if only_local {
            order = RowOrder::of_local(self.sessions.iter().map(|s| s.id.as_str()));
        }
        let moved = order.move_row(from, to);
        if moved {
            let place: std::collections::HashMap<&str, usize> = order
                .rows()
                .iter()
                .enumerate()
                .filter_map(|(at, row)| match row {
                    RowKey::Local(id) => Some((id.as_str(), at)),
                    RowKey::Remote(_) => None,
                })
                .collect();
            self.sessions
                .sort_by_key(|s| place.get(s.id.as_str()).copied().unwrap_or(usize::MAX));
        }
        if !only_local {
            self.row_order = order;
        }
        moved
    }

    /// Clean a group name and resolve it to this project's spelling of it,
    /// recording a new group at the end of the order.
    ///
    /// The single entry point for assigning a group, so "the first spelling
    /// wins" cannot be bypassed by a caller that merely trims. `Ok(None)` means
    /// the session is ungrouped — an empty field is how the edit modal removes a
    /// session from its group, so it is a value and not an error.
    pub fn intern_group(&mut self, raw: &str) -> Result<Option<String>, GroupNameTooLong> {
        Ok(crate::sidebar::groups::normalise(raw)?.map(|name| self.group_order.intern(&name)))
    }

    /// Group names this project already has, newest last — what the Group field
    /// in both modals offers, so `review` and `reviews` do not become two groups
    /// by accident.
    pub fn group_names(&self) -> &[String] {
        self.group_order.names()
    }

    /// Derive a display name from the source path basename.
    pub fn name_from_path(path: &std::path::Path) -> String {
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string()
    }
}

/// Resolve which project the no-session overview pane should describe.
///
/// `remembered` is the id of the project the user was last in — captured
/// while a session was still selected, because the overview only renders
/// once the active cursor has been cleared (DEV-310). Ids rather than
/// indices, so removing or reordering projects can't silently point the
/// overview at a different one.
///
/// Falls back to the first project when there is nothing remembered or the
/// remembered project has since been closed. Returns `None` only when no
/// projects are open at all.
pub fn resolve_overview_project(projects: &[Project], remembered: Option<&str>) -> Option<usize> {
    if let Some(id) = remembered {
        if let Some(idx) = projects.iter().position(|project| project.id == id) {
            return Some(idx);
        }
    }
    (!projects.is_empty()).then_some(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: &str) -> Project {
        let mut project = Project::new(id.to_string(), PathBuf::from("/tmp").join(id));
        project.id = id.to_string();
        project
    }

    #[test]
    fn resolves_the_remembered_project() {
        let projects = [project("a"), project("b"), project("c")];
        assert_eq!(resolve_overview_project(&projects, Some("b")), Some(1));
    }

    #[test]
    fn falls_back_to_first_when_remembered_project_closed() {
        let projects = [project("a"), project("b")];
        assert_eq!(resolve_overview_project(&projects, Some("gone")), Some(0));
    }

    #[test]
    fn falls_back_to_first_when_nothing_remembered() {
        let projects = [project("a"), project("b")];
        assert_eq!(resolve_overview_project(&projects, None), Some(0));
    }

    #[test]
    fn resolves_nothing_without_projects() {
        assert_eq!(resolve_overview_project(&[], Some("a")), None);
        assert_eq!(resolve_overview_project(&[], None), None);
    }

    #[test]
    fn survives_projects_being_reordered() {
        // The bug this guards: an index captured before a reorder points at
        // whatever moved into that slot. An id follows the project.
        let projects = [project("b"), project("a"), project("c")];
        assert_eq!(resolve_overview_project(&projects, Some("a")), Some(1));
    }
}
