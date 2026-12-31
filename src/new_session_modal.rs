//! "New Session with Details" modal — lets the user customise session name,
//! branch slug, agent, and initial prompt before creating a session.
//!
//! With a paired Mac connected, a Machine picker comes first (DEV-1168).
//! Choosing a host loads its projects over `projects_list` and the create
//! becomes a `sessions_create` on that host — see [`crate::remote_sessions`].

use crate::accessibility::DENSE_CONTROL_MIN_HEIGHT;
use crate::dispatch::protocol::{CreateRequest, ProjectSummary, Request, Response};
use crate::icon::{icon, name as icons};
use crate::ready::Readiness;
use crate::remote::follow::CallError;
use crate::remote::RemoteService;
use crate::remote_adds::RemoteAdd;
use crate::remote_ready;
use crate::remote_sessions::{failure_text, same_project, PickerHost, RemoteCreate};
use crate::session::Orchestration;
use crate::sidebar::groups::GroupNameTooLong;
use crate::sync::ProjectIdentity;
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::theme;
use gpui::*;

/// Events emitted by the modal that AppState listens for.
#[derive(Debug, Clone)]
pub enum NewSessionModalEvent {
    Create {
        project_idx: usize,
        label: String,
        branch_slug: Option<String>,
        agent_id: Option<String>,
        initial_prompt: Option<String>,
        orchestration: Orchestration,
        /// Sidebar group for the new session, trimmed; `None` for ungrouped.
        /// Not interned — the handler resolves it against the project so the
        /// project's first spelling wins (DEV-853).
        group: Option<String>,
    },
    /// Create on a paired Mac (DEV-1168).
    CreateRemote(RemoteCreate),
    /// Add this project to a paired Mac, then create there (DEV-2030).
    AddRemote(RemoteAdd),
    Close,
}

/// What the Machine picker can offer: the connected hosts, the service to ask
/// them through, and the local project, which preselects the same project on
/// the host.
pub struct MachineChoices {
    pub hosts: Vec<PickerHost>,
    pub remote: RemoteService,
    pub project: ProjectIdentity,
    pub project_id: String,
}

/// Where the session will be created.
enum Target {
    Local,
    Remote { host: usize, projects: HostProjects },
}

/// A host's project list, as far as it has arrived.
enum HostProjects {
    Loading,
    Loaded {
        list: Vec<ProjectSummary>,
        selected: HostProject,
        /// The host doesn't have this project and could clone it.
        can_add: bool,
    },
    Failed(String),
}

/// The project on the host that the session goes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostProject {
    /// Into the host's list.
    There(usize),
    /// The project this window was opened from, added to the host first.
    AddThis,
}

/// What a host's list of projects means for the project `local`.
fn host_projects(host: &str, list: Vec<ProjectSummary>, local: &ProjectIdentity) -> HostProjects {
    let same = same_project(&list, local);
    let can_add = same.is_none() && local.git_remote.is_some();
    let selected = match same {
        Some(at) => HostProject::There(at),
        None if can_add => HostProject::AddThis,
        None if list.is_empty() => {
            return HostProjects::Failed(format!(
                "{host} has no projects yet, and this one has no remote repository to clone. \
                 Add one on {host} first."
            ))
        }
        None => HostProject::There(0),
    };
    HostProjects::Loaded {
        list,
        selected,
        can_add,
    }
}

/// Element ids for the project-setup segments, positionally matched to
/// [`NewSessionModal::ORCHESTRATION_CHOICES`].
const ORCHESTRATION_SEGMENT_IDS: [&str; 3] = [
    "new-session-orchestration-full",
    "new-session-orchestration-startup-only",
    "new-session-orchestration-none",
];

/// The same, for the edit modal — element ids must be unique per surface.
const EDIT_ORCHESTRATION_SEGMENT_IDS: [&str; 3] = [
    "edit-session-orchestration-full",
    "edit-session-orchestration-startup-only",
    "edit-session-orchestration-none",
];

impl EventEmitter<NewSessionModalEvent> for NewSessionModal {}

/// The Group field's state, shared by both modals (DEV-853).
///
/// Holds the input, the project's existing names and the live validation
/// result. Both modals render it with their own listeners — the handful of GPUI
/// lines is duplicated, as the orchestration segments already are, because the
/// listeners are typed to the owning modal. Every *decision* lives here or in
/// [`crate::sidebar::groups`], so the duplicated part decides nothing.
struct GroupField {
    input: Entity<TextInput>,
    /// Group names the owning project already has, offered as suggestions so
    /// `review` and `reviews` do not become two groups by accident.
    existing: Vec<String>,
    /// Character count when the typed name is over the limit, `None` otherwise.
    /// Recomputed on every keystroke; blocks submit while set.
    too_long: Option<usize>,
}

impl GroupField {
    fn new(cx: &mut App, current: &str, existing: Vec<String>) -> Self {
        let current: SharedString = current.to_string().into();
        let input = cx.new(|cx| TextInput::new(cx, current, "none — type to create a group"));
        Self {
            input,
            existing,
            too_long: None,
        }
    }

    /// Re-run validation against the current text. Must be called after
    /// `set_text_silent` too: that deliberately does not fire `Changed`, so a
    /// suggestion clicked into the field would otherwise leave a stale hint.
    fn recompute(&mut self, cx: &mut App) {
        let text = self.input.read(cx).text().to_string();
        self.too_long = match crate::sidebar::groups::normalise(&text) {
            Ok(_) => None,
            Err(e) => Some(e.chars),
        };
    }

    /// The trimmed name to submit, or `None` for ungrouped. `Err` while the
    /// field is over-length, which is what stops submit.
    fn value(&self, cx: &App) -> Result<Option<String>, GroupNameTooLong> {
        crate::sidebar::groups::normalise(self.input.read(cx).text())
    }

    /// The refusal line shown under the field, naming the limit.
    fn error_message(&self) -> Option<String> {
        self.too_long
            .map(|chars| GroupNameTooLong { chars }.message())
    }

    fn suggestions(&self, cx: &App) -> Vec<String> {
        crate::sidebar::groups::suggestions(&self.existing, self.input.read(cx).text())
            .into_iter()
            .map(str::to_string)
            .collect()
    }
}

/// What the branch-name field currently resolves to, used to render a live
/// hint under the input so the user knows whether they're checking out an
/// existing branch or creating a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BranchHint {
    /// Field is empty — a branch name will be auto-generated.
    Empty,
    /// The typed name matches an existing local branch — it'll be checked out.
    ExistingLocal,
    /// The typed name doesn't match a local branch.
    NewOrRemote,
}

pub struct NewSessionModal {
    project_idx: usize,
    name_input: Entity<TextInput>,
    branch_input: Entity<TextInput>,
    prompt_input: Entity<TextInput>,
    /// (id, display_name) for each enabled agent.
    agents: Vec<(String, String)>,
    selected_agent_idx: usize,
    agent_selector_open: bool,
    default_label: String,
    /// Local branch names in the project's source repo, for the live hint.
    existing_branches: Vec<String>,
    branch_hint: BranchHint,
    /// How much of the project's setup the new session runs. See DEV-415.
    orchestration: Orchestration,
    /// Optional sidebar group for the new session (DEV-853).
    group: GroupField,
    /// Paired Macs the session could start on instead (DEV-1168).
    machines: MachineChoices,
    target: Target,
    machine_selector_open: bool,
    project_selector_open: bool,
    /// Ready checks asked for on the chosen host, by project id (DEV-2031).
    ready_asked: std::collections::HashMap<String, remote_ready::Asked>,
    focus_handle: FocusHandle,
}

impl NewSessionModal {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cx: &mut Context<Self>,
        project_idx: usize,
        agents: Vec<(String, String)>,
        default_agent_idx: usize,
        default_label: String,
        existing_branches: Vec<String>,
        existing_groups: Vec<String>,
        machines: MachineChoices,
    ) -> Self {
        let name_input = cx.new(|cx| TextInput::new(cx, "", default_label.to_string()));
        let branch_input =
            cx.new(|cx| TextInput::new(cx, "", "auto-generated, or type an existing branch"));
        let prompt_input = cx.new(|cx| TextInput::new(cx, "", "optional"));
        let group = GroupField::new(cx, "", existing_groups);

        cx.subscribe(
            &group.input,
            |this: &mut Self, _input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submitted => this.submit(cx),
                TextInputEvent::Changed => {
                    this.group.recompute(cx);
                    cx.notify();
                }
            },
        )
        .detach();

        // When name input is submitted (Enter), treat as form submit.
        cx.subscribe(
            &name_input,
            |this: &mut Self, _input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submitted) {
                    this.submit(cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &branch_input,
            |this: &mut Self, _input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submitted => this.submit(cx),
                TextInputEvent::Changed => this.recompute_branch_hint(cx),
            },
        )
        .detach();
        cx.subscribe(
            &prompt_input,
            |this: &mut Self, _input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submitted) {
                    this.submit(cx);
                }
            },
        )
        .detach();

        Self {
            project_idx,
            name_input,
            branch_input,
            prompt_input,
            agents,
            selected_agent_idx: default_agent_idx,
            agent_selector_open: false,
            default_label,
            existing_branches,
            branch_hint: BranchHint::Empty,
            orchestration: Orchestration::default(),
            group,
            machines,
            target: Target::Local,
            machine_selector_open: false,
            project_selector_open: false,
            ready_asked: Default::default(),
            focus_handle: cx.focus_handle(),
        }
    }

    /// The host the session will start on, or `None` for this Mac.
    fn remote_host(&self) -> Option<&PickerHost> {
        match self.target {
            Target::Local => None,
            Target::Remote { host, .. } => self.machines.hosts.get(host),
        }
    }

    /// Pick where to create: `None` for this Mac, else an index into the
    /// hosts. Choosing a host asks it for its projects.
    fn choose_machine(&mut self, choice: Option<usize>, cx: &mut Context<Self>) {
        self.machine_selector_open = false;
        self.project_selector_open = false;
        self.ready_asked.clear();
        let Some(host) = choice.and_then(|i| self.machines.hosts.get(i).map(|h| (i, h.id))) else {
            self.target = Target::Local;
            cx.notify();
            return;
        };
        let (index, peer) = host;
        self.target = Target::Remote {
            host: index,
            projects: HostProjects::Loading,
        };
        let answer = self.machines.remote.call(peer, Request::ProjectsList);
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            let _ = this.update(cx, |this, cx| this.projects_arrived(index, result, cx));
        })
        .detach();
        cx.notify();
    }

    fn projects_arrived(
        &mut self,
        index: usize,
        result: Result<Response, CallError>,
        cx: &mut Context<Self>,
    ) {
        let host_name = match self.machines.hosts.get(index) {
            Some(h) => h.name.clone(),
            None => return,
        };
        let local = self.machines.project.clone();
        // The user may have picked another machine while this one answered.
        let Target::Remote { host, projects } = &mut self.target else {
            return;
        };
        if *host != index {
            return;
        }
        *projects = match result {
            Ok(Response::Projects { projects: list }) => host_projects(&host_name, list, &local),
            other => HostProjects::Failed(
                failure_text(&host_name, None, &other)
                    .unwrap_or_else(|| format!("{host_name} sent an unexpected answer.")),
            ),
        };
        cx.notify();
    }

    /// Have the chosen host check its project. The dialog stays usable.
    fn check_ready(&mut self, project_id: String, cx: &mut Context<Self>) {
        let Target::Remote { host: index, .. } = self.target else {
            return;
        };
        let Some(host) = self.machines.hosts.get(index) else {
            return;
        };
        let (peer, name, remote) = (host.id, host.name.clone(), self.machines.remote.clone());
        self.ready_asked
            .insert(project_id.clone(), remote_ready::Asked::Running);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let answer = remote_ready::check(&remote, peer, &name, project_id.clone()).await;
            let _ = this.update(cx, |this, cx| {
                this.ready_arrived(index, &project_id, answer);
                cx.notify();
            });
        })
        .detach();
    }

    fn ready_arrived(
        &mut self,
        index: usize,
        project_id: &str,
        answer: Result<Option<Readiness>, String>,
    ) {
        // The user may have picked another machine while this one checked.
        let Target::Remote {
            host,
            projects: HostProjects::Loaded { list, .. },
        } = &mut self.target
        else {
            return;
        };
        if *host != index {
            return;
        }
        let asked = match answer {
            Ok(found) => {
                let none = found.is_none();
                if let Some(project) = list.iter_mut().find(|p| p.id == project_id) {
                    project.readiness = found;
                }
                none.then_some(remote_ready::Asked::NoCheck)
            }
            Err(why) => Some(remote_ready::Asked::Failed(why)),
        };
        match asked {
            Some(asked) => self.ready_asked.insert(project_id.to_string(), asked),
            None => self.ready_asked.remove(project_id),
        };
    }

    /// Whether the chosen project is ready there, with a way to ask.
    fn ready_line(&self, project: &ProjectSummary, cx: &mut Context<Self>) -> Option<Div> {
        // Running a check needs control, as starting a session does.
        let host = self.remote_host()?;
        let line = remote_ready::line(
            &host.name,
            project.readiness.as_ref(),
            self.ready_asked.get(&project.id),
        );
        let button = line.button.filter(|_| host.can_create);
        if line.text.is_empty() && button.is_none() {
            return None;
        }
        let id = project.id.clone();
        Some(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .text_size(px(10.0))
                .children((!line.text.is_empty()).then(|| {
                    div()
                        .text_color(if line.warn {
                            theme().warning
                        } else {
                            theme().text_faint
                        })
                        .child(line.text)
                }))
                .children(button.map(|label| {
                    div().flex().child(
                        div()
                            .id("new-session-check-ready")
                            .debug_selector(|| "new-session-check-ready".to_string())
                            .cursor_pointer()
                            .text_color(theme().accent)
                            .hover(|s| s.underline())
                            .child(label)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut Self, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    this.check_ready(id.clone(), cx);
                                }),
                            ),
                    )
                })),
        )
    }

    /// Why Create is unavailable right now, if it is.
    fn blocked_reason(&self) -> Option<String> {
        let Target::Remote { projects, .. } = &self.target else {
            return None;
        };
        let host = self.remote_host()?;
        if !host.can_create {
            return Some(format!(
                "{0} lets this Mac see its sessions but not start them. Turn on control \
                 for this Mac in {0}'s Settings → Machines.",
                host.name
            ));
        }
        match projects {
            HostProjects::Loaded { .. } => None,
            HostProjects::Loading => Some(format!("Loading {}'s projects…", host.name)),
            HostProjects::Failed(why) => Some(why.clone()),
        }
    }

    /// Recompute the branch hint from the current input text. Called on every
    /// keystroke in the branch field.
    fn recompute_branch_hint(&mut self, cx: &mut Context<Self>) {
        let text = self.branch_input.read(cx).text().to_string();
        let trimmed = text.trim();
        self.branch_hint = if trimmed.is_empty() {
            BranchHint::Empty
        } else if self.existing_branches.iter().any(|b| b == trimmed) {
            BranchHint::ExistingLocal
        } else {
            BranchHint::NewOrRemote
        };
        cx.notify();
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        // Refused, not truncated. Truncating would put the session in a group
        // the user did not name, and silently splitting a group is worse than
        // making them shorten the name.
        let Ok(group) = self.group.value(cx) else {
            self.group.recompute(cx);
            cx.notify();
            return;
        };

        let label = {
            let text = self.name_input.read(cx).text().to_string();
            if text.trim().is_empty() {
                self.default_label.clone()
            } else {
                text.trim().to_string()
            }
        };

        let branch_slug = {
            let text = self.branch_input.read(cx).text().to_string();
            let trimmed = text.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        };

        let agent_id = self
            .agents
            .get(self.selected_agent_idx)
            .map(|(id, _)| id.clone());

        let initial_prompt = {
            let text = self.prompt_input.read(cx).text().to_string();
            let trimmed = text.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        };

        if let Target::Remote { projects, .. } = &self.target {
            if self.blocked_reason().is_some() {
                return;
            }
            let (Some(host), HostProjects::Loaded { list, selected, .. }) =
                (self.remote_host(), projects)
            else {
                return;
            };
            // Branch and agent are not sent: the host's dispatch API takes
            // neither, and picks both as it would for any create.
            let request = CreateRequest {
                project: String::new(),
                name: label,
                prompt: initial_prompt.unwrap_or_default(),
                orchestration: self.orchestration,
                caller_session_id: None,
                caller_reply_to: None,
                group,
                machine: None,
                chain: Vec::new(),
                session_id: None,
            };
            let project = match selected {
                HostProject::There(at) => list.get(*at),
                HostProject::AddThis => {
                    cx.emit(NewSessionModalEvent::AddRemote(RemoteAdd {
                        peer: host.id,
                        host_name: host.name.clone(),
                        project_id: self.machines.project_id.clone(),
                        then: Some(request),
                    }));
                    return;
                }
            };
            let Some(project) = project else {
                return;
            };
            cx.emit(NewSessionModalEvent::CreateRemote(RemoteCreate {
                peer: host.id,
                host_name: host.name.clone(),
                project: ProjectIdentity {
                    name: project.name.clone(),
                    git_remote: project.git_remote.clone(),
                },
                request: CreateRequest {
                    project: project.id.clone(),
                    ..request
                },
            }));
            return;
        }

        cx.emit(NewSessionModalEvent::Create {
            project_idx: self.project_idx,
            label,
            branch_slug,
            agent_id,
            initial_prompt,
            orchestration: self.orchestration,
            group,
        });
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(NewSessionModalEvent::Close);
    }

    fn toggle_agent_selector(&mut self, cx: &mut Context<Self>) {
        self.agent_selector_open = !self.agent_selector_open;
        cx.notify();
    }

    fn set_orchestration(&mut self, mode: Orchestration, cx: &mut Context<Self>) {
        self.orchestration = mode;
        cx.notify();
    }

    /// A dropdown's closed face, styled as the Agent selector.
    fn selector_face(id: impl Into<ElementId>, text: String) -> Stateful<Div> {
        div()
            .id(id)
            .cursor_pointer()
            .w_full()
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme().border_default)
            .bg(theme().bg_sunken)
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(12.0))
            .text_color(theme().accent)
            .hover(|s| s.bg(theme().bg_surface))
            .child(text)
            .child(icon(icons::CHEVRON_DOWN, 11.0, theme().text_faint))
    }

    /// One option in an open dropdown.
    fn selector_option(id: impl Into<ElementId>, text: String, selected: bool) -> Stateful<Div> {
        div()
            .id(id)
            .cursor_pointer()
            .px(px(8.0))
            .py(px(5.0))
            .text_size(px(12.0))
            .text_color(if selected {
                theme().accent
            } else {
                theme().text_primary
            })
            .hover(|s| s.bg(theme().bg_hover))
            .child(text)
    }

    fn selector_list() -> Div {
        div()
            .w_full()
            .rounded(px(6.0))
            .border_1()
            .border_color(theme().border_default)
            .bg(theme().bg_surface)
            .flex()
            .flex_col()
    }

    /// The Machine row (DEV-1168): "This Mac", then each connected host.
    /// A host that granted only `view` says so in its option.
    fn machine_row(&self, cx: &mut Context<Self>) -> Div {
        let current = self
            .remote_host()
            .map_or_else(|| "This Mac".to_string(), |h| h.name.clone());
        let mut body = div().w_full().flex().flex_col().gap(px(3.0)).child(
            Self::selector_face("new-session-machine-selector", current).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this: &mut Self, _ev, _w, cx| {
                    cx.stop_propagation();
                    this.machine_selector_open = !this.machine_selector_open;
                    this.project_selector_open = false;
                    cx.notify();
                }),
            ),
        );
        if self.machine_selector_open {
            let mut options = Self::selector_list().child(
                Self::selector_option(
                    "new-session-machine-local",
                    "This Mac".to_string(),
                    matches!(self.target, Target::Local),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this: &mut Self, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.choose_machine(None, cx);
                    }),
                ),
            );
            for (idx, host) in self.machines.hosts.iter().enumerate() {
                let selected = matches!(self.target, Target::Remote { host, .. } if host == idx);
                let text = if host.can_create {
                    host.name.clone()
                } else {
                    format!("{} (view only)", host.name)
                };
                options = options.child(
                    Self::selector_option(
                        SharedString::from(format!("new-session-machine-{idx}")),
                        text,
                        selected,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this: &mut Self, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.choose_machine(Some(idx), cx);
                        }),
                    ),
                );
            }
            body = body.child(options);
        }
        if let Some(host) = self.remote_host() {
            body = body.child(
                div()
                    .text_size(px(10.0))
                    .text_color(theme().text_faint)
                    .child(format!("{} picks the branch and the agent.", host.name)),
            );
        }
        Self::render_form_row("Machine", body)
    }

    /// The host's Project row: its projects once they arrive, or why not.
    fn remote_project_row(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Target::Remote { projects, .. } = &self.target else {
            return None;
        };
        let body = match projects {
            HostProjects::Loading => div()
                .py(px(5.0))
                .text_size(px(12.0))
                .text_color(theme().text_dim)
                .child("Loading projects…"),
            HostProjects::Failed(why) => div()
                .py(px(5.0))
                .text_size(px(11.0))
                .text_color(theme().warning)
                .child(why.clone()),
            HostProjects::Loaded {
                list,
                selected,
                can_add,
            } => {
                let add_text = format!("Add \u{201c}{}\u{201d} first", self.machines.project.name);
                let current = match selected {
                    HostProject::There(at) => {
                        list.get(*at).map(|p| p.name.clone()).unwrap_or_default()
                    }
                    HostProject::AddThis => add_text.clone(),
                };
                let mut body = div().w_full().flex().flex_col().gap(px(3.0)).child(
                    Self::selector_face("new-session-remote-project-selector", current)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this: &mut Self, _ev, _w, cx| {
                                cx.stop_propagation();
                                this.project_selector_open = !this.project_selector_open;
                                this.machine_selector_open = false;
                                cx.notify();
                            }),
                        ),
                );
                if self.project_selector_open {
                    let mut options = Self::selector_list();
                    let add = can_add.then_some((HostProject::AddThis, add_text));
                    let there = list
                        .iter()
                        .enumerate()
                        .map(|(at, p)| (HostProject::There(at), p.name.clone()));
                    for (idx, (choice, name)) in add.into_iter().chain(there).enumerate() {
                        options = options.child(
                            Self::selector_option(
                                SharedString::from(format!("new-session-remote-project-{idx}")),
                                name,
                                choice == *selected,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut Self, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    if let Target::Remote {
                                        projects: HostProjects::Loaded { selected, .. },
                                        ..
                                    } = &mut this.target
                                    {
                                        *selected = choice;
                                    }
                                    this.project_selector_open = false;
                                    cx.notify();
                                }),
                            ),
                        );
                    }
                    body = body.child(options);
                }
                if let HostProject::There(at) = selected {
                    body = body.children(list.get(*at).and_then(|p| self.ready_line(p, cx)));
                }
                if let (HostProject::AddThis, Some(host)) = (selected, self.remote_host()) {
                    let mut text = format!(
                        "{} doesn't have it yet. It clones the repository, and then the \
                         session starts.",
                        host.name
                    );
                    if !host.can_add {
                        text.push_str(&format!(
                            " This needs \u{201c}Add projects\u{201d} turned on for this Mac in \
                             {}'s Settings → Machines.",
                            host.name
                        ));
                    }
                    body = body.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(theme().text_faint)
                            .child(text),
                    );
                }
                body
            }
        };
        Some(Self::render_form_row("Project", body))
    }

    /// The Machine row, shown once any paired Mac is connected.
    fn machine_row_if_paired(&self, cx: &mut Context<Self>) -> Option<Div> {
        (!self.machines.hosts.is_empty()).then(|| self.machine_row(cx))
    }

    fn branch_row(&self) -> Div {
        Self::render_form_row(
            "Branch name",
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(Self::input_frame(self.branch_input.clone()))
                .child(match self.branch_hint {
                    BranchHint::Empty => div().h(px(13.0)),
                    BranchHint::ExistingLocal => div()
                        .text_size(px(10.0))
                        .text_color(theme().success)
                        .child("✓ existing branch — will be checked out"),
                    BranchHint::NewOrRemote => div()
                        .text_size(px(10.0))
                        .text_color(theme().text_faint)
                        .child("new branch — or an existing remote branch is checked out"),
                }),
        )
    }

    fn agent_row(&self, agent_display: String, cx: &mut Context<Self>) -> Div {
        let mut selector = div().w_full().flex().flex_col().gap(px(3.0)).child(
            Self::selector_face("new-session-agent-selector", agent_display).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this: &mut Self, _ev, _w, cx| {
                    cx.stop_propagation();
                    this.toggle_agent_selector(cx);
                }),
            ),
        );
        if self.agent_selector_open {
            let mut options = Self::selector_list();
            for (idx, (_, name)) in self.agents.iter().enumerate() {
                options = options.child(
                    Self::selector_option(
                        SharedString::from(format!("new-session-agent-{idx}")),
                        name.clone(),
                        idx == self.selected_agent_idx,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this: &mut Self, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.selected_agent_idx = idx;
                            this.agent_selector_open = false;
                            cx.notify();
                        }),
                    ),
                );
            }
            selector = selector.child(options);
        }
        Self::render_form_row("Agent", selector)
    }

    fn render_form_row(label_text: &str, content: impl IntoElement) -> Div {
        div()
            .w_full()
            .px(px(20.0))
            .py(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .child(
                div()
                    .w(px(110.0))
                    .flex_shrink_0()
                    .text_size(px(11.0))
                    .text_color(theme().text_faint)
                    .child(label_text.to_string()),
            )
            .child(div().flex_1().min_w(px(0.0)).child(content))
    }

    /// One segment of the three-way project-setup picker (DEV-415).
    ///
    /// A segmented control rather than two checkboxes because the states are
    /// ordered and mutually exclusive — and because "terminals without startup"
    /// is not a shape [`Orchestration`] can express, so the UI should not offer
    /// a way to ask for it.
    fn orchestration_segment(id: &'static str, label: &str, selected: bool) -> Stateful<Div> {
        div()
            .id(id)
            .cursor_pointer()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .min_h(px(DENSE_CONTROL_MIN_HEIGHT))
            .px(px(8.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(if selected {
                theme().accent
            } else {
                theme().border_default
            })
            .bg(if selected {
                theme().accent
            } else {
                theme().bg_sunken
            })
            .text_size(px(11.0))
            .text_color(if selected {
                theme().text_on_accent
            } else {
                theme().text_primary
            })
            .child(label.to_string())
    }

    /// The three modes, in decreasing order of what they start.
    const ORCHESTRATION_CHOICES: [(Orchestration, &'static str); 3] = [
        (Orchestration::Full, "Full"),
        (Orchestration::StartupOnly, "Startup only"),
        (Orchestration::Nothing, "None"),
    ];

    /// One line explaining what the selected mode actually does.
    fn orchestration_hint(mode: Orchestration) -> &'static str {
        match mode {
            Orchestration::Full => {
                "Runs the project's startup command, opens its drawer terminals \
                 and preview, and runs shutdown when the session closes."
            }
            Orchestration::StartupOnly => {
                "Runs the project's startup command — so tests have what they \
                 need — but opens no terminals or preview."
            }
            Orchestration::Nothing => {
                "Starts nothing: no startup command, terminals or preview, and \
                 no shutdown when the session closes."
            }
        }
    }

    /// The Group field's body: the input, a refusal line when the name is too
    /// long, and clickable rows for the group names the project already has
    /// (DEV-853).
    ///
    /// `id_prefix` keeps element ids unique across the two modals, which share
    /// this. `on_pick` is given the chosen name; each modal writes it into its
    /// own field, because `set_text_silent` needs the modal's `Context`.
    fn group_field_body(
        id_prefix: &'static str,
        field: &GroupField,
        suggestions: Vec<String>,
        on_pick: impl Fn(&SharedString, &mut Window, &mut App) + 'static,
    ) -> Div {
        // One `Rc` so each chip's listener can hold a handle. `cx.listener`
        // hands back a closure that is not `Clone`, and one chip per existing
        // group all need the same callback.
        let on_pick: std::rc::Rc<dyn Fn(&SharedString, &mut Window, &mut App)> =
            std::rc::Rc::new(on_pick);
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(Self::input_frame(field.input.clone()));

        if let Some(message) = field.error_message() {
            body = body.child(
                div()
                    .text_size(px(10.0))
                    .text_color(theme().danger)
                    .child(message),
            );
        }

        if !suggestions.is_empty() {
            let mut chips = div().flex().flex_row().flex_wrap().gap(px(4.0)).child(
                div()
                    .text_size(px(10.0))
                    .text_color(theme().text_faint)
                    .child("in this project:"),
            );
            for (idx, name) in suggestions.into_iter().enumerate() {
                let picked: SharedString = name.clone().into();
                let on_pick = on_pick.clone();
                chips = chips.child(
                    div()
                        .id(SharedString::from(format!("{id_prefix}-group-sugg-{idx}")))
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(theme().border_default)
                        .bg(theme().bg_sunken)
                        .text_size(px(10.0))
                        .text_color(theme().text_primary)
                        .hover(|s| s.bg(theme().bg_hover))
                        .child(name)
                        .on_mouse_down(
                            MouseButton::Left,
                            move |_ev, window: &mut Window, cx: &mut App| {
                                cx.stop_propagation();
                                on_pick(&picked, window, cx);
                            },
                        ),
                );
            }
            body = body.child(chips);
        }

        body
    }

    fn input_frame(child: Entity<TextInput>) -> Div {
        div()
            .w_full()
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme().border_default)
            .bg(theme().bg_sunken)
            .text_size(px(12.0))
            .text_color(theme().text_primary)
            .overflow_hidden()
            .child(child)
    }
}

impl Render for NewSessionModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let backdrop = div()
            .id("new-session-backdrop")
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .bg(theme().backdrop)
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this: &mut Self, _ev, _w, cx| {
                    this.close(cx);
                }),
            );

        // Agent selector row
        let agent_display = if let Some((_, name)) = self.agents.get(self.selected_agent_idx) {
            name.clone()
        } else {
            "Shell (no agent)".to_string()
        };

        let local = self.remote_host().is_none();
        let blocked = self.blocked_reason();

        let card = div()
            .id("new-session-card")
            .track_focus(&self.focus_handle)
            .on_key_down(
                cx.listener(|this: &mut Self, event: &KeyDownEvent, _window, cx| {
                    let key = event.keystroke.key.as_str();
                    let mods = &event.keystroke.modifiers;
                    if key == "escape" {
                        this.close(cx);
                    } else if key == "enter" && mods.platform {
                        this.submit(cx);
                    }
                }),
            )
            .w(px(480.0))
            .flex()
            .flex_col()
            .bg(theme().bg_base)
            .border_1()
            .border_color(theme().border_default)
            .rounded(px(8.0))
            .shadow_lg()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                cx.stop_propagation();
            })
            // Header
            .child(
                div()
                    .w_full()
                    .px(px(20.0))
                    .py(px(12.0))
                    .border_b_1()
                    .border_color(theme().border_subtle)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme().text_primary)
                            .child("New Session"),
                    )
                    .child(
                        div()
                            .id("new-session-close-btn")
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(theme().bg_raised))
                            .child(icon(icons::X, 13.0, theme().text_faint))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this: &mut Self, _ev, _w, cx| {
                                    this.close(cx);
                                }),
                            ),
                    ),
            )
            // Form fields
            .child(
                div()
                    .w_full()
                    .py(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(self.machine_row_if_paired(cx))
                    .children(self.remote_project_row(cx))
                    // Session name
                    .child(Self::render_form_row(
                        "Session name",
                        Self::input_frame(self.name_input.clone()),
                    ))
                    // Branch name and agent: this Mac only. A host's dispatch
                    // API takes neither, and picks both itself.
                    .children(local.then(|| self.branch_row()))
                    .children(local.then(|| self.agent_row(agent_display.clone(), cx)))
                    // Initial prompt
                    .child(Self::render_form_row(
                        "Initial prompt",
                        Self::input_frame(self.prompt_input.clone()),
                    ))
                    // Sidebar group (DEV-853). Free text: a group exists
                    // because a session carries its name, so there is no list
                    // to pick from — only the project's existing names, offered
                    // so `review` and `reviews` do not both get created.
                    .child(Self::render_form_row(
                        "Group",
                        Self::group_field_body(
                            "new-session",
                            &self.group,
                            // This project's groups mean nothing on another
                            // Mac; the host matches the name against its own.
                            if local { self.group.suggestions(cx) } else { Vec::new() },
                            cx.listener(|this: &mut Self, name: &SharedString, _w, cx| {
                                this.group
                                    .input
                                    .update(cx, |input, cx| {
                                        input.set_text_silent(name.clone(), cx)
                                    });
                                // `set_text_silent` fires no `Changed`, so the
                                // hint would otherwise keep describing the text
                                // the user replaced.
                                this.group.recompute(cx);
                                cx.notify();
                            }),
                        ),
                    ))
                    // Project setup opt-out. Lives beside the other creation
                    // choices because it is one: a session for a question does
                    // not want the project's dev servers. See DEV-400.
                    .child(Self::render_form_row(
                        "Project setup",
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(4.0))
                                    .children(Self::ORCHESTRATION_CHOICES.iter().enumerate().map(
                                        |(i, (mode, label))| {
                                            let mode = *mode;
                                            Self::orchestration_segment(
                                                ORCHESTRATION_SEGMENT_IDS[i],
                                                label,
                                                self.orchestration == mode,
                                            )
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this: &mut Self, _ev, _w, cx| {
                                                    cx.stop_propagation();
                                                    this.set_orchestration(mode, cx);
                                                }),
                                            )
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme().text_dim)
                                    .child(Self::orchestration_hint(self.orchestration)),
                            ),
                    ))
                    .child(Self::render_form_row(
                        "Outcome",
                        div().text_size(px(11.0)).text_color(theme().text_dim).child(format!(
                            "{}{}",
                            match (self.remote_host(), self.branch_hint) {
                                (Some(host), _) => format!(
                                    "Starts on {} in an isolated session folder on an automatically \
                                     named branch",
                                    host.name
                                ),
                                (None, hint) => match hint {
                                BranchHint::Empty =>
                                    "Creates an isolated session folder on an automatically named branch",
                                BranchHint::ExistingLocal =>
                                    "Creates an isolated session folder on the existing local branch",
                                BranchHint::NewOrRemote =>
                                    "Creates an isolated session folder on a matching remote or new branch",
                                }
                                .to_string(),
                            },
                            match self.orchestration {
                                Orchestration::Full => ", then runs the project's setup.",
                                Orchestration::StartupOnly =>
                                    ", then runs startup without opening terminals.",
                                Orchestration::Nothing => ", and starts nothing else.",
                            },
                        )),
                    )),
            )
            // Footer
            .child(
                div()
                    .w_full()
                    .px(px(20.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(theme().border_subtle)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    // Why Create does nothing yet, beside the button it explains.
                    .children(blocked.clone().map(|why| {
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(11.0))
                            .text_color(theme().text_dim)
                            .child(why)
                    }))
                    .child(
                        div()
                            .id("new-session-cancel-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(5.0))
                            .min_h(px(DENSE_CONTROL_MIN_HEIGHT))
                            .rounded(px(6.0))
                            .bg(theme().bg_hover)
                            .text_size(px(11.0))
                            .text_color(theme().text_primary)
                            .hover(|s| s.bg(theme().bg_active))
                            .child("Cancel")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this: &mut Self, _ev, _w, cx| {
                                    this.close(cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("new-session-create-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(5.0))
                            .min_h(px(DENSE_CONTROL_MIN_HEIGHT))
                            .rounded(px(6.0))
                            .bg(theme().success)
                            .text_size(px(11.0))
                            .text_color(theme().text_on_accent)
                            .hover(|s| s.bg(theme().teal))
                            .opacity(if blocked.is_some() { 0.45 } else { 1.0 })
                            .child("Create")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this: &mut Self, _ev, _w, cx| {
                                    this.submit(cx);
                                }),
                            ),
                    ),
            );

        let card = card.with_animation(
            "modal-card-in",
            Animation::new(std::time::Duration::from_millis(160))
                .with_easing(gpui::ease_out_quint()),
            |card, delta| card.opacity(delta).mt(px(12.0 * (1.0 - delta))),
        );
        backdrop.child(card).with_animation(
            "modal-backdrop-in",
            Animation::new(std::time::Duration::from_millis(120)),
            |el, delta| el.opacity(delta),
        )
    }
}

// ---------------------------------------------------------------------------
// Edit Session Modal
// ---------------------------------------------------------------------------

/// Events emitted by the edit session modal.
#[derive(Debug, Clone)]
pub enum EditSessionModalEvent {
    Apply {
        project_idx: usize,
        session_idx: usize,
        label: String,
        branch_slug: Option<String>,
        comment: Option<String>,
        pinned: bool,
        orchestration: Orchestration,
        /// Sidebar group, trimmed; `None` clears it and returns the session to
        /// the ungrouped block (DEV-853).
        group: Option<String>,
    },
    Close,
}

impl EventEmitter<EditSessionModalEvent> for EditSessionModal {}

pub struct EditSessionModal {
    project_idx: usize,
    session_idx: usize,
    name_input: Entity<TextInput>,
    branch_input: Entity<TextInput>,
    comment_input: Entity<TextInput>,
    pinned: bool,
    /// Editable here so the creation-time choice is not a one-way door: without
    /// it, Retry Startup would be a permanent silent no-op for a session created
    /// without startup, with no recovery short of recreating it. See DEV-400.
    orchestration: Orchestration,
    /// The session's sidebar group. Clearing the field removes the session from
    /// its group (DEV-853).
    group: GroupField,
    focus_handle: FocusHandle,
}

impl EditSessionModal {
    // Every field the modal edits is an independent scalar; bundling them into a
    // parameter struct used at exactly one call site would be indirection, not
    // clarity. Matches `NewSessionModal::new` and `settings_window::agents`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cx: &mut Context<Self>,
        project_idx: usize,
        session_idx: usize,
        current_label: &str,
        current_branch_slug: &str,
        current_comment: &str,
        pinned: bool,
        orchestration: Orchestration,
        current_group: &str,
        existing_groups: Vec<String>,
    ) -> Self {
        let label_owned: SharedString = current_label.to_string().into();
        let branch_owned: SharedString = current_branch_slug.to_string().into();
        let comment_owned: SharedString = current_comment.to_string().into();
        let name_input = cx.new(|cx| TextInput::new(cx, label_owned, "Session name"));
        let branch_input = cx.new(|cx| TextInput::new(cx, branch_owned, "Branch name"));
        let comment_input = cx.new(|cx| TextInput::new(cx, comment_owned, "Add a comment…"));
        let group = GroupField::new(cx, current_group, existing_groups);

        cx.subscribe(
            &group.input,
            |this: &mut Self, _input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submitted => this.submit(cx),
                TextInputEvent::Changed => {
                    this.group.recompute(cx);
                    cx.notify();
                }
            },
        )
        .detach();

        cx.subscribe(
            &name_input,
            |this: &mut Self, _input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submitted) {
                    this.submit(cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &branch_input,
            |this: &mut Self, _input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submitted) {
                    this.submit(cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &comment_input,
            |this: &mut Self, _input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submitted) {
                    this.submit(cx);
                }
            },
        )
        .detach();

        Self {
            project_idx,
            session_idx,
            name_input,
            branch_input,
            comment_input,
            pinned,
            orchestration,
            group,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Type a new name and press Save, as a person renaming the session would.
    /// Test-only: drives the real submit path so a test can check what the
    /// edit hands back for the fields the person did not touch.
    #[cfg(test)]
    pub(crate) fn rename_and_submit(&mut self, label: &str, cx: &mut Context<Self>) {
        let label = label.to_string();
        self.name_input
            .update(cx, |input, cx| input.set_text_silent(label, cx));
        self.submit(cx);
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let label = self.name_input.read(cx).text().trim().to_string();
        if label.is_empty() {
            return;
        }

        // Over-length is refused here too, for the same reason as the new-session
        // modal: a truncated name is a different group.
        let Ok(group) = self.group.value(cx) else {
            self.group.recompute(cx);
            cx.notify();
            return;
        };

        let branch_slug = {
            let text = self.branch_input.read(cx).text().trim().to_string();
            if text.is_empty() {
                None
            } else {
                Some(text)
            }
        };

        let comment = {
            let text = self.comment_input.read(cx).text().trim().to_string();
            if text.is_empty() {
                None
            } else {
                Some(text)
            }
        };

        cx.emit(EditSessionModalEvent::Apply {
            project_idx: self.project_idx,
            session_idx: self.session_idx,
            label,
            branch_slug,
            comment,
            pinned: self.pinned,
            orchestration: self.orchestration,
            group,
        });
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(EditSessionModalEvent::Close);
    }

    fn toggle_pinned(&mut self, cx: &mut Context<Self>) {
        self.pinned = !self.pinned;
        cx.notify();
    }

    fn set_orchestration(&mut self, mode: Orchestration, cx: &mut Context<Self>) {
        self.orchestration = mode;
        cx.notify();
    }
}

impl Render for EditSessionModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let backdrop = div()
            .id("edit-session-backdrop")
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .bg(theme().backdrop)
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this: &mut Self, _ev, _w, cx| {
                    this.close(cx);
                }),
            );

        let pin_label = if self.pinned {
            "Pinned ✓"
        } else {
            "Not pinned"
        };
        let pin_color = if self.pinned {
            theme().warning
        } else {
            theme().text_faint
        };

        let card = div()
            .id("edit-session-card")
            .track_focus(&self.focus_handle)
            .on_key_down(
                cx.listener(|this: &mut Self, event: &KeyDownEvent, _window, cx| {
                    let key = event.keystroke.key.as_str();
                    let mods = &event.keystroke.modifiers;
                    if key == "escape" {
                        this.close(cx);
                    } else if key == "enter" && mods.platform {
                        this.submit(cx);
                    }
                }),
            )
            .w(px(480.0))
            .flex()
            .flex_col()
            .bg(theme().bg_base)
            .border_1()
            .border_color(theme().border_default)
            .rounded(px(8.0))
            .shadow_lg()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                cx.stop_propagation();
            })
            // Header
            .child(
                div()
                    .w_full()
                    .px(px(20.0))
                    .py(px(12.0))
                    .border_b_1()
                    .border_color(theme().border_subtle)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme().text_primary)
                            .child("Edit Session"),
                    )
                    .child(
                        div()
                            .id("edit-session-close-btn")
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(theme().bg_raised))
                            .child(icon(icons::X, 13.0, theme().text_faint))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this: &mut Self, _ev, _w, cx| {
                                    this.close(cx);
                                }),
                            ),
                    ),
            )
            // Form fields
            .child(
                div()
                    .w_full()
                    .py(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(NewSessionModal::render_form_row(
                        "Session name",
                        NewSessionModal::input_frame(self.name_input.clone()),
                    ))
                    .child(NewSessionModal::render_form_row(
                        "Branch name",
                        NewSessionModal::input_frame(self.branch_input.clone()),
                    ))
                    .child(NewSessionModal::render_form_row(
                        "Comment",
                        NewSessionModal::input_frame(self.comment_input.clone()),
                    ))
                    // Clearing this field is how a session leaves its group.
                    // The group's *name* keeps its place in the project's order,
                    // so the group reappears where it was if it refills.
                    .child(NewSessionModal::render_form_row(
                        "Group",
                        NewSessionModal::group_field_body(
                            "edit-session",
                            &self.group,
                            self.group.suggestions(cx),
                            cx.listener(|this: &mut Self, name: &SharedString, _w, cx| {
                                this.group.input.update(cx, |input, cx| {
                                    input.set_text_silent(name.clone(), cx)
                                });
                                this.group.recompute(cx);
                                cx.notify();
                            }),
                        ),
                    ))
                    .child(NewSessionModal::render_form_row(
                        "Pinned",
                        div()
                            .id("edit-session-pin-toggle")
                            .cursor_pointer()
                            .w_full()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(theme().border_default)
                            .bg(theme().bg_sunken)
                            .text_size(px(12.0))
                            .text_color(pin_color)
                            .hover(|s| s.bg(theme().bg_surface))
                            .child(pin_label.to_string())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this: &mut Self, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    this.toggle_pinned(cx);
                                }),
                            ),
                    ))
                    .child(NewSessionModal::render_form_row(
                        "Project setup",
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div().flex().flex_row().gap(px(4.0)).children(
                                    NewSessionModal::ORCHESTRATION_CHOICES
                                        .iter()
                                        .enumerate()
                                        .map(|(i, (mode, label))| {
                                            let mode = *mode;
                                            NewSessionModal::orchestration_segment(
                                                EDIT_ORCHESTRATION_SEGMENT_IDS[i],
                                                label,
                                                self.orchestration == mode,
                                            )
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this: &mut Self, _ev, _w, cx| {
                                                    cx.stop_propagation();
                                                    this.set_orchestration(mode, cx);
                                                }),
                                            )
                                        }),
                                ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme().text_dim)
                                    .child(
                                        "Applies from the next resume onwards. Nothing currently \
                                 running is started or stopped.",
                                    ),
                            ),
                    )),
            )
            // Footer
            .child(
                div()
                    .w_full()
                    .px(px(20.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(theme().border_subtle)
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("edit-session-cancel-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(theme().bg_hover)
                            .text_size(px(11.0))
                            .text_color(theme().text_primary)
                            .hover(|s| s.bg(theme().bg_active))
                            .child("Cancel")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this: &mut Self, _ev, _w, cx| {
                                    this.close(cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("edit-session-apply-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(theme().accent)
                            .text_size(px(11.0))
                            .text_color(theme().text_on_accent)
                            .hover(|s| s.bg(theme().info))
                            .child("Save")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this: &mut Self, _ev, _w, cx| {
                                    this.submit(cx);
                                }),
                            ),
                    ),
            );

        let card = card.with_animation(
            "modal-card-in",
            Animation::new(std::time::Duration::from_millis(160))
                .with_easing(gpui::ease_out_quint()),
            |card, delta| card.opacity(delta).mt(px(12.0 * (1.0 - delta))),
        );
        backdrop.child(card).with_animation(
            "modal-backdrop-in",
            Animation::new(std::time::Duration::from_millis(120)),
            |el, delta| el.opacity(delta),
        )
    }
}

// ---------------------------------------------------------------------------
// Naming Suggestion Modal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum NamingModalEvent {
    Pick { session_id: String, slug: String },
    Close,
}

impl EventEmitter<NamingModalEvent> for NamingModal {}

pub struct NamingModal {
    session_id: String,
    suggestions: Vec<String>,
    custom_input: Entity<TextInput>,
    focus_handle: FocusHandle,
}

impl NamingModal {
    pub fn new(cx: &mut Context<Self>, session_id: String, suggestions: Vec<String>) -> Self {
        let custom_input = cx.new(|cx| TextInput::new(cx, "", "or type your own..."));
        cx.subscribe(
            &custom_input,
            |this: &mut Self, _input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submitted) {
                    this.submit_custom(cx);
                }
            },
        )
        .detach();
        Self {
            session_id,
            suggestions,
            custom_input,
            focus_handle: cx.focus_handle(),
        }
    }

    fn pick(&mut self, slug: String, cx: &mut Context<Self>) {
        cx.emit(NamingModalEvent::Pick {
            session_id: self.session_id.clone(),
            slug,
        });
    }

    fn submit_custom(&mut self, cx: &mut Context<Self>) {
        let value = self.custom_input.read(cx).text().to_string();
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            let slug = crate::git::slugify(trimmed, 50);
            if !slug.is_empty() {
                self.pick(slug, cx);
                return;
            }
        }
        if let Some(first) = self.suggestions.first().cloned() {
            self.pick(first, cx);
        }
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        if let Some(first) = self.suggestions.first().cloned() {
            self.pick(first, cx);
        } else {
            cx.emit(NamingModalEvent::Close);
        }
    }
}

impl Focusable for NamingModal {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NamingModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let backdrop = div()
            .id("naming-modal-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::black().opacity(0.5))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _e, _w, cx| {
                    this.dismiss(cx);
                }),
            );

        let mut card = div()
            .id("naming-modal-card")
            .w(px(340.0))
            .bg(theme().bg_base)
            .rounded(px(12.0))
            .border_1()
            .border_color(theme().border_default)
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .on_mouse_down(MouseButton::Left, |_e, _w, cx| {
                cx.stop_propagation();
            })
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _w, cx| {
                if event.keystroke.key == "escape" {
                    this.dismiss(cx);
                }
            }))
            .child(
                div()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme().text_primary)
                    .child("Name this session"),
            );

        for (i, suggestion) in self.suggestions.iter().enumerate() {
            let slug = suggestion.clone();
            let display = crate::naming::slug_to_label(&slug);
            card = card.child(
                div()
                    .id(SharedString::from(format!("naming-opt-{i}")))
                    .cursor_pointer()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .bg(theme().bg_raised)
                    .hover(|s| s.bg(theme().bg_hover))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _e, _w, cx| {
                            cx.stop_propagation();
                            this.pick(slug.clone(), cx);
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(theme().text_primary)
                            .child(SharedString::from(display)),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(theme().text_faint)
                            .child(SharedString::from(suggestion.clone())),
                    ),
            );
        }

        card = card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_color(theme().text_primary)
                        .child(self.custom_input.clone()),
                )
                .child(
                    div()
                        .id("naming-skip-btn")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(theme().bg_hover)
                        .hover(|s| s.bg(theme().bg_active))
                        .text_size(px(11.0))
                        .text_color(theme().text_secondary)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _e, _w, cx| {
                                cx.stop_propagation();
                                this.dismiss(cx);
                            }),
                        )
                        .child("Skip"),
                ),
        );

        let card = card.with_animation(
            "modal-card-in",
            Animation::new(std::time::Duration::from_millis(160))
                .with_easing(gpui::ease_out_quint()),
            |card, delta| card.opacity(delta).mt(px(12.0 * (1.0 - delta))),
        );
        backdrop.child(card).with_animation(
            "modal-backdrop-in",
            Animation::new(std::time::Duration::from_millis(120)),
            |el, delta| el.opacity(delta),
        )
    }
}

#[cfg(test)]
mod host_project_tests {
    use super::{
        host_projects, HostProject, HostProjects, MachineChoices, NewSessionModal, ProjectIdentity,
        ProjectSummary, Readiness, RemoteService, Target, WindowHandle,
    };

    fn here(git_remote: Option<&str>) -> ProjectIdentity {
        ProjectIdentity {
            name: "app".into(),
            git_remote: git_remote.map(Into::into),
        }
    }

    fn there(name: &str, git_remote: &str) -> ProjectSummary {
        ProjectSummary {
            id: name.into(),
            name: name.into(),
            source_path: String::new(),
            session_count: 0,
            git_remote: Some(git_remote.into()),
            readiness: None,
        }
    }

    fn choice(list: Vec<ProjectSummary>, local: &ProjectIdentity) -> Option<(HostProject, bool)> {
        match host_projects("Studio", list, local) {
            HostProjects::Loaded {
                selected, can_add, ..
            } => Some((selected, can_add)),
            _ => None,
        }
    }

    /// DEV-2030: a host without this project offers to add it, and no longer
    /// preselects one that has nothing to do with it.
    #[test]
    fn a_host_without_this_project_offers_to_add_it() {
        let app = here(Some("host/org/app"));
        let other = there("other", "host/org/other");
        let add = Some((HostProject::AddThis, true));
        assert_eq!(choice(vec![], &app), add);
        assert_eq!(choice(vec![other.clone()], &app), add);
        assert_eq!(
            choice(vec![other.clone(), there("x", "host/org/app")], &app),
            Some((HostProject::There(1), false))
        );

        let local_only = here(None);
        assert_eq!(
            choice(vec![other], &local_only),
            Some((HostProject::There(0), false))
        );
        assert_eq!(choice(vec![], &local_only), None);
    }

    /// The dialog, with a paired Mac chosen that has this project.
    fn with_host(can_create: bool, cx: &mut gpui::TestAppContext) -> WindowHandle<NewSessionModal> {
        cx.add_window(|_, cx| {
            let host = crate::remote_sessions::PickerHost {
                id: crate::remote::LocalIdentity::ephemeral().id(),
                name: "Desk".into(),
                can_create,
                can_add: false,
            };
            let machines = MachineChoices {
                hosts: vec![host],
                remote: RemoteService::offline(&Default::default()),
                project: here(Some("host/org/app")),
                project_id: "local".into(),
            };
            let none = Vec::new;
            let mut modal =
                NewSessionModal::new(cx, 0, vec![], 0, "one".into(), none(), none(), machines);
            let list = vec![there("app", "host/org/app")];
            modal.target = Target::Remote {
                host: 0,
                projects: host_projects("Desk", list, &here(Some("host/org/app"))),
            };
            modal
        })
    }

    fn offers_a_check(modal: WindowHandle<NewSessionModal>, cx: &mut gpui::TestAppContext) -> bool {
        let mut vcx = gpui::VisualTestContext::from_window(modal.into(), cx);
        vcx.run_until_parked();
        vcx.debug_bounds("new-session-check-ready").is_some()
    }

    /// DEV-2031: the dialog shows the check of the chosen project, keeps its
    /// result, and stays usable when that is "not ready".
    #[gpui::test]
    fn a_check_can_be_asked_for_and_blocks_nothing(cx: &mut gpui::TestAppContext) {
        let modal = with_host(true, cx);
        assert!(offers_a_check(modal, cx));
        let bad = Readiness {
            ready: false,
            reason: Some("no .env file".into()),
            checked_at_ms: 1,
        };
        let kept = |modal: &NewSessionModal| match &modal.target {
            Target::Remote {
                projects: HostProjects::Loaded { list, .. },
                ..
            } => list[0].readiness.clone(),
            _ => None,
        };
        modal
            .update(cx, |modal, _, _| {
                // From a Mac that is no longer the chosen one: not for this list.
                modal.ready_arrived(1, "app", Ok(Some(bad.clone())));
                assert_eq!(kept(modal), None);
                modal.ready_arrived(0, "app", Ok(Some(bad.clone())));
                assert_eq!(kept(modal), Some(bad.clone()));
                assert_eq!(modal.blocked_reason(), None, "a session can still start");

                modal.ready_arrived(0, "app", Err("Desk timed out.".into()));
                assert!(modal.ready_asked.contains_key("app"), "and it is said");
                modal.ready_arrived(0, "app", Ok(None));
                assert_eq!(kept(modal), None, "the check was removed there");
            })
            .expect("the dialog is open");
    }

    /// Without control the other Mac would refuse it.
    #[gpui::test]
    fn a_mac_that_only_shows_its_sessions_offers_no_check(cx: &mut gpui::TestAppContext) {
        let modal = with_host(false, cx);
        assert!(!offers_a_check(modal, cx));
    }
}
