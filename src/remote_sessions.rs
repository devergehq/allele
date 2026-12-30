//! Starting, interrupting, suspending, resuming and discarding sessions on a
//! paired Mac (DEV-1168, DEV-2205, proposal §3.8).
//!
//! ```text
//!   New Session picker ── RemoteCreate ──► sessions_create ─┐
//!   remote row menu ──── Interrupt ──────► sessions_interrupt ├─► RemoteService::call
//!   its button, too ─┴── Discard ────────► sessions_discard ─┘   (the follower's
//!                                                                 control stream)
//!   row button ───────── Suspend ────────► sessions_suspend
//!   open, if suspended ─ Resume ─────────► sessions_resume
//!   answer ─► Created: select the new row (attach is DEV-1167)
//!          └► error:   the warning banner, as a local create's error is
//! ```
//!
//! **Human-initiated only.** Everything here starts from a click in this
//! Mac's window. Neither `control.sock` nor the MCP server can reach
//! [`crate::remote::RemoteService::call`] — `tests/architecture.rs` keeps
//! `src/dispatch/` from naming it — so an agent cannot start sessions on
//! another Mac, and a remote create's depth-0 on the host stays honest
//! (DEV-1187).
//!
//! The host decides everything that matters: its dispatch cap, its project
//! list, and this Mac's grant, re-read on every request. What this Mac knows
//! of the grant (from the host's hello) only decides what the UI offers.

use gpui::{Context, Pixels, Point};

use crate::app_state::AppState;
use crate::dispatch::protocol::{CreateRequest, ErrorCode, ProjectSummary, Request, Response};
use crate::git::clone::CloneProgress;
use crate::remote::follow::CallError;
use crate::remote::peers::{PeerPermissions, TrustedPeer};
use crate::remote::PeerId;
use crate::remote_adds::RemoteAdd;
use crate::sidebar::row_order::Missing;
use crate::status_feed::client::Reachability;
use crate::status_feed::model::FeedStatus;
use crate::sync::identity::{resolve, Candidate};
use crate::sync::ProjectIdentity;

/// One session on one host.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RemoteSessionKey {
    pub peer: PeerId,
    pub session_id: String,
}

/// A create the New Session picker asked for.
#[derive(Clone, Debug)]
pub(crate) struct RemoteCreate {
    pub peer: PeerId,
    pub host_name: String,
    /// The host's project it goes in, to be matched with one here.
    pub project: ProjectIdentity,
    pub request: CreateRequest,
}

/// What a click on a remote session asks for. Queued as a
/// [`crate::actions::SessionAction::Remote`].
#[derive(Debug)]
pub(crate) enum RemoteSessionAction {
    Create(RemoteCreate),
    Add(RemoteAdd),
    Manage(RemoteManage),
}

/// Something to do to a session that is already there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteManage {
    pub what: Manage,
    pub key: RemoteSessionKey,
    /// The session and its Mac, as the banner names them if it fails.
    pub label: String,
    pub host_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Manage {
    Interrupt,
    Suspend,
    Resume,
    Discard,
}

impl Manage {
    fn request(self, session_id: String) -> Request {
        match self {
            Manage::Interrupt => Request::SessionsInterrupt { session_id },
            Manage::Suspend => Request::SessionsSuspend { session_id },
            Manage::Resume => Request::SessionsResume { session_id },
            Manage::Discard => Request::SessionsDiscard { session_id },
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Manage::Interrupt => "interrupt",
            Manage::Suspend => "suspend",
            Manage::Resume => "resume",
            Manage::Discard => "discard",
        }
    }

    /// Whether a tab here has nothing left to show once it is done.
    fn closes_tab(self) -> bool {
        matches!(self, Manage::Suspend | Manage::Discard)
    }
}

/// A remote session's right-click menu.
#[derive(Clone, Debug)]
pub(crate) struct RemoteMenu {
    pub key: RemoteSessionKey,
    pub label: String,
    pub host_name: String,
    pub position: Point<Pixels>,
}

/// Something another Mac is starting and has not finished, drawn in its
/// project: a session, or adding the project itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartingRemote {
    pub peer: PeerId,
    pub project: ProjectIdentity,
    /// What its row says.
    pub text: String,
    /// Set while the project is being added (DEV-2030).
    adding: Option<String>,
    token: u64,
}

/// The remote-session UI state on `AppState`.
#[derive(Default)]
pub(crate) struct RemoteUi {
    pub starting: Vec<StartingRemote>,
    pub menu: Option<RemoteMenu>,
    /// The session whose row asks to confirm a discard (DEV-2204). Held by its
    /// key, so the question can't move to another row.
    pub confirming_discard: Option<RemoteSessionKey>,
    /// The project menu is asking which Mac to add the project to.
    pub picking_host: bool,
    /// Sessions with a saved place that their Mac has stopped listing.
    pub missing: Missing,
    next_token: u64,
}

impl RemoteUi {
    pub(crate) fn start(&mut self, peer: PeerId, project: ProjectIdentity, label: String) -> u64 {
        let text = format!("Starting \u{201c}{label}\u{201d}…");
        self.push(peer, project, text, None)
    }

    /// `label` is the session that starts once the project is there.
    pub(crate) fn start_adding(
        &mut self,
        peer: PeerId,
        project: ProjectIdentity,
        host: &str,
        label: Option<String>,
    ) -> u64 {
        let what = match label {
            Some(label) => format!("\u{201c}{label}\u{201d}: adding to {host}"),
            None => format!("Adding to {host}"),
        };
        self.push(peer, project, format!("{what}…"), Some(what))
    }

    fn push(
        &mut self,
        peer: PeerId,
        project: ProjectIdentity,
        text: String,
        adding: Option<String>,
    ) -> u64 {
        self.next_token += 1;
        let token = self.next_token;
        self.starting.push(StartingRemote {
            peer,
            project,
            text,
            adding,
            token,
        });
        token
    }

    pub(crate) fn is_adding(&self, peer: PeerId, project: &ProjectIdentity) -> bool {
        self.starting
            .iter()
            .any(|s| s.adding.is_some() && s.peer == peer && s.project == *project)
    }

    pub(crate) fn set_progress(&mut self, token: u64, progress: CloneProgress) {
        if let Some(row) = self.starting.iter_mut().find(|s| s.token == token) {
            if let Some(what) = &row.adding {
                row.text = format!("{what}… {}", crate::remote_adds::progress_text(progress));
            }
        }
    }

    pub(crate) fn finish(&mut self, token: u64) {
        self.starting.retain(|s| s.token != token);
    }
}

/// A host the New Session picker offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PickerHost {
    pub id: PeerId,
    pub name: String,
    /// The host granted this Mac `control`. Without it the picker still lists
    /// the host — it is connected, and hiding it would look like a bug — but
    /// explains why Create is unavailable.
    pub can_create: bool,
    /// It also said that this Mac may add projects. Only for a hint: that can
    /// have changed since, and the host decides.
    pub can_add: bool,
}

/// The hosts the picker lists after "This Mac": every paired host whose feed
/// is live, in pairing order. An unreachable or still-connecting host is left
/// out — creating there is out of scope, and nothing could answer.
pub(crate) fn picker_hosts(
    peers: &[TrustedPeer],
    reachability: impl Fn(PeerId) -> Option<Reachability>,
    grant: impl Fn(PeerId) -> Option<PeerPermissions>,
) -> Vec<PickerHost> {
    peers
        .iter()
        .filter(|p| reachability(p.id) == Some(Reachability::Connected))
        .map(|p| PickerHost {
            id: p.id,
            name: p.machine_name.clone(),
            can_create: grant(p.id).is_some_and(|g| g.control),
            can_add: grant(p.id).is_some_and(PeerPermissions::may_add_projects),
        })
        .collect()
}

/// Which of a host's projects is the one the modal was opened from
/// ([`crate::sync::identity::resolve`]), if it has it.
pub(crate) fn same_project(projects: &[ProjectSummary], local: &ProjectIdentity) -> Option<usize> {
    let identities: Vec<ProjectIdentity> = projects
        .iter()
        .map(|p| ProjectIdentity {
            name: p.name.clone(),
            git_remote: p.git_remote.clone(),
        })
        .collect();
    let candidates: Vec<Candidate> = projects
        .iter()
        .zip(&identities)
        .map(|(p, identity)| Candidate {
            project_id: &p.id,
            identity,
        })
        .collect();
    resolve(local, &candidates).and_then(|id| projects.iter().position(|p| p.id == id))
}

/// Whether a remote row offers Interrupt, Suspend and Discard: the host is live and
/// granted this Mac `control`. A `view`-only Mac sees no menu at all.
pub(crate) fn can_manage(connected: bool, grant: Option<PeerPermissions>) -> bool {
    connected && grant.is_some_and(|g| g.control)
}

/// The banner text for a remote op that did not succeed, or `None` when it
/// did. Host refusals keep the host's own words, prefixed with its name so
/// the banner says which Mac refused — except `not_dispatched`, whose host
/// wording speaks to an agent, not a person at another Mac.
pub(crate) fn failure_text(
    host: &str,
    session_label: Option<&str>,
    result: &Result<Response, CallError>,
) -> Option<String> {
    match result {
        Err(e) => Some(format!("{host} {e}.")),
        Ok(Response::Error {
            code: ErrorCode::NotDispatched,
            ..
        }) => Some(format!(
            "{} was started by hand on {host}, so it can only be interrupted there.",
            session_label.map_or("That session".to_string(), |l| format!(
                "\u{201c}{l}\u{201d}"
            ))
        )),
        Ok(Response::Error {
            code: ErrorCode::PermissionDenied,
            ..
        }) => Some(format!(
            "{host} doesn't let this Mac change its sessions. Turn on control for this Mac \
             in {host}'s Settings → Machines."
        )),
        Ok(Response::Error { message, .. }) => Some(format!("{host}: {message}")),
        Ok(_) => None,
    }
}

/// [`failure_text`] for what a row's buttons and menu ask. An older Allele
/// can't read some of it, or still refuses to discard what was started by hand.
pub(crate) fn manage_failure_text(
    what: Manage,
    host: &str,
    label: &str,
    result: &Result<Response, CallError>,
) -> Option<String> {
    let too_old = match result {
        Ok(Response::Error {
            code: ErrorCode::BadRequest,
            message,
        }) => message.contains("unknown variant"),
        Ok(Response::Error {
            code: ErrorCode::NotDispatched,
            ..
        }) => what == Manage::Discard,
        _ => false,
    };
    if too_old {
        return Some(format!(
            "Allele on {host} is too old to {} \u{201c}{label}\u{201d} from here. Update it there \
             first.",
            what.verb()
        ));
    }
    failure_text(host, Some(label), result)
}

/// [`failure_text`] for a create. A create the host never answered may still
/// be running there — the host keeps cloning after this Mac stops waiting —
/// so the text says to look before trying again, not that it failed.
pub(crate) fn create_failure_text(
    host: &str,
    label: &str,
    result: &Result<Response, CallError>,
) -> Option<String> {
    match result {
        Err(CallError::TimedOut | CallError::Dropped) => Some(format!(
            "{host} didn't confirm \u{201c}{label}\u{201d}. It may still start there; look for it in \
             the sidebar before creating it again."
        )),
        other => failure_text(host, None, other),
    }
}

/// The grant to keep after a host's answer. A `permission_denied` means the
/// host took `control` away since its hello said otherwise; dropping it here
/// stops the UI offering what the host will refuse. (A grant *added*
/// mid-connection shows on the next hello.)
pub(crate) fn grant_after(
    known: Option<PeerPermissions>,
    result: &Result<Response, CallError>,
) -> Option<PeerPermissions> {
    match result {
        Ok(Response::Error {
            code: ErrorCode::PermissionDenied,
            ..
        }) => known.map(|g| PeerPermissions {
            control: false,
            ..g
        }),
        _ => known,
    }
}

impl AppState {
    /// Record what a host's answer says about this Mac's grant.
    fn note_grant(&self, peer: PeerId, result: &Result<Response, CallError>) {
        let feeds = self.remote.hosts();
        let known = feeds.grant(peer);
        if let Some(grant) = grant_after(known, result).filter(|g| Some(*g) != known) {
            feeds.set_grant(peer, grant);
        }
    }

    /// The paired Macs that are connected.
    pub(crate) fn connected_hosts(&self) -> Vec<PickerHost> {
        let feeds = self.remote.hosts();
        picker_hosts(
            &self.remote.paired(),
            |id| feeds.get(id).map(|h| h.reachability()),
            |id| feeds.grant(id),
        )
    }

    /// What the New Session picker offers for the project at `project_idx`.
    pub(crate) fn machine_choices(
        &self,
        project_idx: usize,
    ) -> crate::new_session_modal::MachineChoices {
        let project_id = self.projects.get(project_idx).map(|p| p.id.clone());
        crate::new_session_modal::MachineChoices {
            hosts: self.connected_hosts(),
            project_id: project_id.unwrap_or_default(),
            remote: self.remote.clone(),
            project: self.projects.get(project_idx).map_or_else(
                || ProjectIdentity {
                    name: String::new(),
                    git_remote: None,
                },
                crate::project::Project::identity,
            ),
        }
    }

    pub(crate) fn handle_remote_session_action(
        &mut self,
        action: RemoteSessionAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            RemoteSessionAction::Create(create) => self.create_remote_session(create, cx),
            RemoteSessionAction::Add(add) => self.add_remote_project(add, cx),
            RemoteSessionAction::Manage(manage) => self.manage_remote_session(manage, cx),
        }
    }

    pub(crate) fn create_remote_session(&mut self, create: RemoteCreate, cx: &mut Context<Self>) {
        let RemoteCreate {
            peer,
            host_name,
            project,
            request,
        } = create;
        let label = request.name.clone();
        let token = self.remote_ui.start(peer, project, label.clone());
        let answer = self.remote.call(peer, Request::SessionsCreate(request));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.remote_ui.finish(token);
                if let Ok(Response::Created { session }) = &result {
                    // Opens attached (DEV-1167). The sidebar row arrives on
                    // the status feed; the tab does not wait for it.
                    this.pending_action = Some(
                        crate::remote_tab::RemoteTabAction::Open {
                            peer,
                            session_id: session.session_id.clone(),
                        }
                        .into(),
                    );
                }
                this.note_grant(peer, &result);
                if let Some(text) = create_failure_text(&host_name, &label, &result) {
                    this.pull_warning = Some(text);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Start a session on another Mac again if it is suspended there, as a
    /// click on a suspended session of this Mac does (DEV-2205).
    pub(crate) fn resume_if_suspended(&mut self, key: RemoteSessionKey, cx: &mut Context<Self>) {
        let feeds = self.remote.hosts();
        let Some(host) = feeds.get(key.peer) else {
            return;
        };
        let connected = host.reachability() == Reachability::Connected;
        let Some(session) = host.session(&key.session_id) else {
            return;
        };
        if session.status != FeedStatus::Suspended || !can_manage(connected, feeds.grant(key.peer))
        {
            return;
        }
        let label = session.label.clone();
        let host_name = self
            .remote
            .paired()
            .into_iter()
            .find(|p| p.id == key.peer)
            .map_or_else(|| key.peer.short(), |p| p.machine_name);
        let manage = RemoteManage {
            what: Manage::Resume,
            key,
            label,
            host_name,
        };
        self.manage_remote_session(manage, cx);
    }

    fn manage_remote_session(&mut self, manage: RemoteManage, cx: &mut Context<Self>) {
        let RemoteManage {
            what,
            key,
            label,
            host_name,
        } = manage;
        let request = what.request(key.session_id.clone());
        let answer = self.remote.call(key.peer, request);
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            let _ = this.update(cx, |this, cx| {
                let done = matches!(
                    result,
                    Ok(Response::Discarded { .. } | Response::Suspended { .. })
                );
                if done && what.closes_tab() {
                    this.remote_tabs.close_session(key.peer, &key.session_id);
                }
                this.note_grant(key.peer, &result);
                // Success needs no message: the row's status (or its
                // disappearing) arrives on the feed.
                if let Some(text) = manage_failure_text(what, &host_name, &label, &result) {
                    this.pull_warning = Some(text);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::protocol::{CreatedSession, SessionState};

    fn peer() -> PeerId {
        crate::remote::LocalIdentity::ephemeral().id()
    }

    const CONTROL: PeerPermissions = PeerPermissions {
        view: true,
        control: true,
        add_projects: false,
    };

    #[test]
    fn the_picker_lists_connected_hosts_in_pairing_order() {
        let (desk, studio, attic) = (peer(), peer(), peer());
        let peers = [
            TrustedPeer::newly_paired(desk, "Desk"),
            TrustedPeer::newly_paired(studio, "Studio"),
            TrustedPeer::newly_paired(attic, "Attic"),
        ];
        let hosts = picker_hosts(
            &peers,
            |id| {
                Some(if id == studio {
                    Reachability::Unreachable {
                        since: std::time::SystemTime::now(),
                    }
                } else {
                    Reachability::Connected
                })
            },
            |id| (id == desk).then_some(CONTROL),
        );
        let names: Vec<_> = hosts.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["Desk", "Attic"], "an unreachable host is left out");
        assert!(hosts[0].can_create);
        assert!(!hosts[1].can_create, "view only: listed, but cannot create");
    }

    #[test]
    fn a_host_not_yet_heard_from_is_not_offered() {
        let peers = [TrustedPeer::newly_paired(peer(), "Desk")];
        assert!(picker_hosts(&peers, |_| Some(Reachability::Connecting), |_| None).is_empty());
        assert!(picker_hosts(&peers, |_| None, |_| None).is_empty());
    }

    #[test]
    fn the_host_project_named_like_the_local_one_is_preselected() {
        let project = |name: &str| ProjectSummary {
            id: name.into(),
            name: name.into(),
            source_path: String::new(),
            session_count: 0,
            git_remote: None,
            readiness: None,
        };
        let list = [project("web"), project("Allele"), project("api")];
        let local = |name: &str| ProjectIdentity {
            name: name.into(),
            git_remote: None,
        };
        assert_eq!(same_project(&list, &local("allele")), Some(1));
        assert_eq!(same_project(&list, &local("elsewhere")), None);
    }

    #[test]
    fn the_same_repository_is_preselected_though_another_project_has_the_name() {
        let project = |id: &str, name: &str, remote: &str| ProjectSummary {
            id: id.into(),
            name: name.into(),
            source_path: String::new(),
            session_count: 0,
            git_remote: Some(remote.into()),
            readiness: None,
        };
        let list = [
            project("1", "web", "github.com/other/web"),
            project("2", "website", "github.com/org/web"),
        ];
        let local = ProjectIdentity {
            name: "web".into(),
            git_remote: Some("github.com/org/web".into()),
        };
        assert_eq!(same_project(&list, &local), Some(1));
    }

    #[test]
    fn interrupt_and_discard_need_control_on_a_live_host() {
        assert!(can_manage(true, Some(CONTROL)));
        assert!(
            !can_manage(true, Some(PeerPermissions::NEW_PEER)),
            "view only"
        );
        assert!(!can_manage(true, None), "never greeted");
        assert!(!can_manage(false, Some(CONTROL)), "unreachable");
    }

    #[test]
    fn a_hosts_cap_error_is_shown_in_its_own_words() {
        let capped = Ok(Response::Error {
            code: ErrorCode::CapacityExceeded,
            message: "6 dispatched sessions already running (limit 6)".into(),
        });
        assert_eq!(
            failure_text("Desk", None, &capped).as_deref(),
            Some("Desk: 6 dispatched sessions already running (limit 6)")
        );
        let unknown = Ok(Response::Error {
            code: ErrorCode::ProjectNotRegistered,
            message: "no project named web".into(),
        });
        assert_eq!(
            failure_text("Desk", None, &unknown).as_deref(),
            Some("Desk: no project named web")
        );
    }

    #[test]
    fn permission_and_human_session_refusals_speak_to_a_person() {
        let denied = Ok(Response::Error {
            code: ErrorCode::PermissionDenied,
            message: "needs control".into(),
        });
        assert!(failure_text("Desk", None, &denied)
            .unwrap()
            .contains("Turn on control for this Mac in Desk's Settings"));
        let by_hand = Ok(Response::Error {
            code: ErrorCode::NotDispatched,
            message: "not an agent's to do".into(),
        });
        let text = failure_text("Desk", Some("fix tests"), &by_hand).unwrap();
        assert!(text.contains("\u{201c}fix tests\u{201d} was started by hand on Desk"));
        assert!(!text.contains("agent"));
    }

    #[test]
    fn transport_failures_name_the_host() {
        assert_eq!(
            failure_text("Desk", None, &Err(CallError::Unreachable)).as_deref(),
            Some("Desk isn't connected right now.")
        );
    }

    #[test]
    fn an_unanswered_create_may_still_be_starting() {
        let text = create_failure_text("Desk", "fix tests", &Err(CallError::TimedOut)).unwrap();
        assert!(text.contains("may still start there"), "{text}");
        assert!(
            create_failure_text("Desk", "x", &Err(CallError::Unreachable))
                .unwrap()
                .contains("isn't connected")
        );
    }

    #[test]
    fn a_permission_refusal_withdraws_control_from_the_ui() {
        let denied = Ok(Response::Error {
            code: ErrorCode::PermissionDenied,
            message: "needs control".into(),
        });
        assert_eq!(
            grant_after(Some(CONTROL), &denied),
            Some(PeerPermissions::NEW_PEER)
        );
        assert_eq!(grant_after(None, &denied), None);
        assert_eq!(
            grant_after(Some(CONTROL), &Err(CallError::Dropped)),
            Some(CONTROL)
        );
    }

    #[test]
    fn success_shows_nothing() {
        let created = Ok(Response::Created {
            session: CreatedSession {
                session_id: "s".into(),
                name: "n".into(),
                project: "p".into(),
                state: SessionState::Running,
                reply_to: None,
            },
        });
        assert_eq!(failure_text("Desk", None, &created), None);
    }

    #[test]
    fn a_starting_row_lasts_until_its_answer() {
        let project = ProjectIdentity {
            name: "web".into(),
            git_remote: None,
        };
        let mut ui = RemoteUi::default();
        let a = ui.start(peer(), project.clone(), "one".into());
        ui.start(peer(), project, "two".into());
        ui.finish(a);
        let left: Vec<_> = ui.starting.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(left, ["Starting \u{201c}two\u{201d}…"]);
    }

    #[test]
    fn an_older_allele_is_named_as_too_old() {
        // What it answers to a request it can't read: serde's own words.
        let why = serde_json::from_str::<Request>(r#"{"op":"sessions_from_the_future"}"#)
            .expect_err("not an op")
            .to_string();
        let unread = Ok(Response::Error {
            code: ErrorCode::BadRequest,
            message: why,
        });
        for (what, verb) in [(Manage::Suspend, "suspend"), (Manage::Resume, "resume")] {
            let text = manage_failure_text(what, "Desk", "fix tests", &unread).unwrap();
            assert!(text.contains("too old to"), "{text}");
            assert!(text.contains(verb), "{text}");
        }
        // It refuses to discard what was started by hand; this one doesn't.
        let by_hand = Ok(Response::Error {
            code: ErrorCode::NotDispatched,
            message: "not an agent's to do".into(),
        });
        let discard = manage_failure_text(Manage::Discard, "Desk", "x", &by_hand).unwrap();
        assert!(discard.contains("too old to discard"), "{discard}");
        let interrupt = manage_failure_text(Manage::Interrupt, "Desk", "x", &by_hand).unwrap();
        assert!(
            interrupt.contains("only be interrupted there"),
            "{interrupt}"
        );
    }
}
