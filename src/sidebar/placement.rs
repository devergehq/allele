//! Which project here each session on a paired Mac belongs to (DEV-2029).
//!
//! ```text
//!   machine_views ─► place ─┬─► in a project of this window   (its rows)
//!                           └─► left with its Mac             ("3 more")
//! ```
//!
//! [`crate::sync::identity::resolve`] decides, and nothing here compares names
//! or repositories. A project it can't settle stays with its Mac. The answer
//! is worked out afresh for every draw, so renaming a project or changing its
//! Git remote moves its sessions at once, and unpairing a Mac takes them away.
//!
//! `projects` are one window's projects, so each workspace window places only
//! what belongs to it.

use std::collections::HashMap;
use std::time::Instant;

use crate::app_state::AppState;
use crate::project::Project;
use crate::remote::PeerId;
use crate::remote_sessions::{RemoteSessionKey, StartingRemote};
use crate::session::SessionStatus;
use crate::sidebar::machines::{machine_views, MachineLink, MachineView, RemoteSessionView};
use crate::sidebar::row_order::{Presence, RowKey};
use crate::status_feed::client::Reachability;
use crate::sync::identity::{resolve, Candidate};
use crate::sync::ProjectIdentity;

/// A paired Mac's session in one of this window's projects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placed {
    /// Index into [`Placement::machines`].
    pub machine: usize,
    pub session: RemoteSessionView,
}

/// A session, or the project itself, being created on a paired Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Starting {
    pub machine: usize,
    pub text: String,
}

/// One row of a project, as an index into where its session is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Row {
    /// Into `Project.sessions`.
    Local(usize),
    /// Into [`Placement::sessions`] for the project.
    Remote(usize),
}

#[derive(Debug, Default)]
pub(crate) struct Placement {
    /// Every paired Mac, holding only the projects that are not in this window.
    pub machines: Vec<MachineView>,
    here: Vec<Vec<Placed>>,
    starting_here: Vec<Vec<Starting>>,
    starting_elsewhere: Vec<Starting>,
}

impl Placement {
    pub(crate) fn sessions(&self, project_idx: usize) -> &[Placed] {
        self.here.get(project_idx).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn starting(&self, project_idx: usize) -> &[Starting] {
        self.starting_here
            .get(project_idx)
            .map_or(&[], Vec::as_slice)
    }

    /// Creates on `machine` for a project that is not in this window.
    pub(crate) fn starting_elsewhere(&self, machine: usize) -> impl Iterator<Item = &Starting> {
        self.starting_elsewhere
            .iter()
            .filter(move |s| s.machine == machine)
    }

    pub(crate) fn machine_of(&self, placed: &Placed) -> &MachineView {
        &self.machines[placed.machine]
    }

    pub(crate) fn key_of(&self, placed: &Placed) -> RemoteSessionKey {
        RemoteSessionKey {
            peer: self.machine_of(placed).id,
            session_id: placed.session.id.clone(),
        }
    }

    /// `project`'s rows in the order they are kept in, this Mac's and the
    /// paired Macs' together.
    pub(crate) fn rows(&self, project_idx: usize, project: &Project) -> Vec<Row> {
        if project.row_order.is_empty() {
            return (0..project.sessions.len()).map(Row::Local).collect();
        }
        let local = project
            .sessions
            .iter()
            .enumerate()
            .map(|(i, s)| (RowKey::Local(s.id.clone()), Row::Local(i)));
        let remote = self
            .sessions(project_idx)
            .iter()
            .enumerate()
            .map(|(i, p)| (RowKey::Remote(self.key_of(p)), Row::Remote(i)));
        let by_key: HashMap<RowKey, Row> = local.chain(remote).collect();
        project
            .row_order
            .rows()
            .iter()
            .filter_map(|key| by_key.get(key).copied())
            .collect()
    }

    /// The status of every paired Mac's session, in a project here or not.
    pub(crate) fn statuses(&self) -> impl Iterator<Item = (RemoteSessionKey, SessionStatus)> + '_ {
        let here = self
            .here
            .iter()
            .flatten()
            .map(|p| (self.key_of(p), p.session.status));
        let elsewhere = self.machines.iter().flat_map(|m| {
            m.projects.iter().flat_map(|p| &p.sessions).map(|s| {
                let key = RemoteSessionKey {
                    peer: m.id,
                    session_id: s.id.clone(),
                };
                (key, s.status)
            })
        });
        here.chain(elsewhere)
    }
}

/// Put each paired Mac's sessions in the project they belong to.
pub(crate) fn place(
    projects: &[Project],
    mut machines: Vec<MachineView>,
    starting: &[StartingRemote],
) -> Placement {
    let identities: Vec<ProjectIdentity> = projects.iter().map(Project::identity).collect();
    let candidates: Vec<Candidate> = projects
        .iter()
        .zip(&identities)
        .map(|(p, identity)| Candidate {
            project_id: &p.id,
            identity,
        })
        .collect();
    let find = |remote: &ProjectIdentity| {
        resolve(remote, &candidates).and_then(|id| projects.iter().position(|p| p.id == id))
    };

    let mut here = vec![Vec::new(); projects.len()];
    for (machine, view) in machines.iter_mut().enumerate() {
        let mut elsewhere = Vec::new();
        for project in std::mem::take(&mut view.projects) {
            match find(&project.identity()) {
                Some(at) => here[at].extend(
                    project
                        .sessions
                        .into_iter()
                        .map(|session| Placed { machine, session }),
                ),
                None => elsewhere.push(project),
            }
        }
        view.projects = elsewhere;
    }

    let mut starting_here = vec![Vec::new(); projects.len()];
    let mut starting_elsewhere = Vec::new();
    for s in starting {
        // A Mac unpaired meanwhile has no row to show it on.
        let Some(machine) = machines.iter().position(|m| m.id == s.peer) else {
            continue;
        };
        let row = Starting {
            machine,
            text: s.text.clone(),
        };
        match find(&s.project) {
            Some(at) => starting_here[at].push(row),
            None => starting_elsewhere.push(row),
        }
    }

    Placement {
        machines,
        here,
        starting_here,
        starting_elsewhere,
    }
}

impl AppState {
    /// The remote session whose tab is on screen, if one is.
    pub(crate) fn shown_remote_session(&self) -> Option<RemoteSessionKey> {
        self.remote_tabs.shown_key().map(|k| RemoteSessionKey {
            peer: k.peer,
            session_id: k.session_id.clone(),
        })
    }

    /// Where every paired Mac's sessions belong now.
    pub(crate) fn remote_placement(&self) -> Placement {
        let machines = machine_views(&self.remote.paired(), |id| self.remote.hosts().get(id));
        if machines.is_empty() {
            return Placement::default();
        }
        place(&self.projects, machines, &self.remote_ui.starting)
    }

    /// [`Self::remote_placement`], with each project's saved order brought up
    /// to date with it. Called once per draw, before the rows are drawn.
    pub(crate) fn settle_remote_rows(&mut self) -> Placement {
        self.settle_remote_rows_at(Instant::now())
    }

    pub(crate) fn settle_remote_rows_at(&mut self, now: Instant) -> Placement {
        let placement = self.remote_placement();
        let ordered = self.projects.iter().flat_map(|p| p.row_order.rows());
        let places: Vec<RemoteSessionKey> = ordered
            .filter_map(|row| match row {
                RowKey::Remote(key) => Some(key.clone()),
                RowKey::Local(_) => None,
            })
            .collect();
        let paired: Vec<PeerId> = placement.machines.iter().map(|m| m.id).collect();
        let hosts = self.remote.hosts().clone();
        let presence = |key: &RemoteSessionKey| {
            if !paired.contains(&key.peer) {
                return Presence::Unpaired;
            }
            match hosts.get(key.peer) {
                Some(host)
                    if host.reachability() == Reachability::Connected
                        && host.session(&key.session_id).is_none() =>
                {
                    Presence::Missing
                }
                _ => Presence::Kept,
            }
        };
        let gone = self.remote_ui.missing.gone(places, presence, now);

        let mut changed = false;
        for (idx, project) in self.projects.iter_mut().enumerate() {
            let remote: Vec<RemoteSessionKey> = placement
                .sessions(idx)
                .iter()
                .map(|p| placement.key_of(p))
                .collect();
            let local: Vec<&str> = project.sessions.iter().map(|s| s.id.as_str()).collect();
            changed |= project
                .row_order
                .settle(&local, &remote, |key| gone.contains(key));
        }
        if changed {
            self.mark_state_dirty();
        }
        placement
    }

    /// Make `name` a group of the project if only a paired Mac's session has
    /// it so far, so that it can be moved and folded like any other. A name no
    /// session has is left alone: a menu can outlive the group it names.
    pub(crate) fn adopt_remote_group(&mut self, project_idx: usize, name: &str) {
        let is_group_of = |p: &Placed| {
            let group = p.session.group.as_deref();
            group.is_some_and(|g| crate::sidebar::groups::same_group(g, name))
        };
        let known = |p: &Project| p.group_order.position(name).is_some();
        if self.projects.get(project_idx).is_none_or(known)
            || !self
                .remote_placement()
                .sessions(project_idx)
                .iter()
                .any(is_group_of)
        {
            return;
        }
        if let Err(over) = self.projects[project_idx].intern_group(name) {
            tracing::warn!(
                "a paired Mac's group can't be used here: {}",
                over.message()
            );
        }
    }

    /// The group a row is in, whichever Mac its session runs on.
    pub(crate) fn group_of_row(&self, project_idx: usize, row: &RowKey) -> Option<String> {
        match row {
            RowKey::Local(id) => self
                .projects
                .get(project_idx)?
                .sessions
                .iter()
                .find(|s| s.id == *id)?
                .group
                .clone(),
            RowKey::Remote(key) => self
                .remote
                .hosts()
                .get(key.peer)?
                .session(&key.session_id)?
                .group
                .clone(),
        }
    }
}

impl MachineView {
    /// Whether the sidebar's text filter names this Mac. `filter` is already
    /// in lower case.
    pub(crate) fn matches(&self, filter: &str) -> bool {
        self.name.to_lowercase().contains(filter)
            || self.tag.letters().to_lowercase().contains(filter)
    }

    pub(crate) fn is_connected(&self) -> bool {
        self.link == MachineLink::Connected
    }
}
