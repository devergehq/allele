mod accessibility;
mod actions;
mod agent_guide;
mod agents;
mod alerts;
mod app_services;
mod app_state;
mod archive_retention;
mod assets;
mod attention_bar;
mod away;
mod base_infra;
mod browser;
mod catch_up;
mod changes;
mod cli;
mod clone;
mod commands;
mod config;
mod conversation_picker;
mod conversations;
mod debug_capture;
mod decisions;
mod decisions_panel;
mod dispatch;
mod drawer;
mod errors;
mod fd_limit;
mod file_search;
mod freeze;
mod git;
mod hook_events;
mod hooks;
mod icon;
mod import_grid;
mod interrupted;
mod keymap;
mod live_text;
mod log_file;
mod mac_menu;
mod memory_watchdog;
mod motion;
mod naming;
mod new_session_modal;
mod notifications;
mod open_windows;
mod open_workspace;
mod pairing_alert;
mod paths;
mod pending_actions;
mod platform;
mod proc;
mod project;
mod project_adds;
mod reader;
mod ready;
mod remote;
mod remote_adds;
mod remote_attention;
mod remote_browser;
mod remote_conversation;
mod remote_ready;
mod remote_sessions;
mod remote_tab;
mod render;
mod reopen;
mod repo_prefs;
mod repositories;
mod rich;
mod rt;
mod runner;
mod sandbox;
mod scratch_pad;
mod senders;
mod session;
mod session_ops;
mod session_panel;
mod settings;
mod settings_reload;
mod settings_window;
mod shell_env;
mod sidebar;
mod startup;
mod state;
mod status_feed;
mod stream;
mod suggestion;
mod sync;
mod syntax;
mod terminal;
mod text_input;
mod theme;
mod transcript;
mod transcript_reader;
mod trust;
mod update;
mod usage;
mod welcome;
mod workspace;
mod workspace_ui;

use crate::theme::theme;
use actions::{ProjectAction, SessionAction, SessionCursor, SettingsAction};
use app_state::{AppState, ConfirmationState, MainTab, Shown, StructuralStamp};
use gpui::*;
use project::Project;
actions!(
    allele,
    [
        About,
        Quit,
        ToggleSidebarAction,
        ToggleActiveOnlyAction,
        ToggleDrawerAction,
        OpenSettings,
        OpenScratchPadAction,
        ToggleTranscriptTabAction,
        CycleAttentionSession,
        CaptureUi,
        OpenFilePaletteAction,
        OpenSearchAction,
        OpenCommandPaletteAction
    ]
);
use session::{Session, SessionStatus};
use settings::{ProjectSave, Settings};
use state::{PersistedSession, PersistedState};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{error, info, warn};

/// Ghost chip rendered under the cursor while dragging a sidebar row.
pub(crate) struct DragPreview(pub String);

impl Render for DragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .bg(theme().bg_raised)
            .border_1()
            .border_color(theme().border_default)
            .shadow_lg()
            .text_size(px(12.0))
            .text_color(theme().text_primary)
            .child(self.0.clone())
    }
}

/// What the session summary header's single action button does when clicked.
///
/// Kept as a value rather than a closure so the label and the behaviour are
/// decided together in one `match` — the header previously rendered an
/// accent-coloured string that looked like a button and did nothing.
#[derive(Clone, Copy)]
enum HeaderAction {
    GoToTerminal,
    GoToTranscript,
    ReviewChanges,
    Resume,
}

/// A minimal tooltip view for hover text on buttons.
pub(crate) struct SimpleTooltip {
    pub(crate) text: SharedString,
}

impl Render for SimpleTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .bg(theme().bg_base)
            .border_1()
            .border_color(theme().border_default)
            .text_size(px(11.0))
            .text_color(theme().text_primary)
            .child(self.text.clone())
    }
}

impl AppState {
    /// Get the currently active session, if any.
    pub(crate) fn active_session(&self) -> Option<&Session> {
        let cursor = self.active?;
        self.projects
            .get(cursor.project_idx)?
            .sessions
            .get(cursor.session_idx)
    }

    /// The single header action, and what clicking it does.
    ///
    /// Every variant except `Resume` is pure navigation — it moves the user to
    /// the place where they act, and nothing else. `Resume` is the one
    /// side-effectful case (it spawns a PTY and runs the project's startup
    /// command), so it is only ever offered behind the same resumability gate
    /// the "Session ended" overlay uses.
    fn header_action(
        status: SessionStatus,
        dirty: bool,
        resumable: bool,
    ) -> (&'static str, HeaderAction) {
        match status {
            SessionStatus::AwaitingInput => ("Answer in terminal", HeaderAction::GoToTerminal),
            SessionStatus::ResponseReady => ("Review transcript", HeaderAction::GoToTranscript),
            SessionStatus::Done | SessionStatus::Suspended if resumable => {
                ("Resume session", HeaderAction::Resume)
            }
            // Not resumable: send the user to the tab that owns the
            // Resume/Restart overlay rather than offering a dead action.
            SessionStatus::Done | SessionStatus::Suspended => {
                ("Open session", HeaderAction::GoToTerminal)
            }
            _ if dirty => ("Review changes", HeaderAction::ReviewChanges),
            _ => ("Open terminal", HeaderAction::GoToTerminal),
        }
    }

    /// Open the scratch pad compose overlay, or re-focus it if already open.
    pub(crate) fn open_scratch_pad(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Collect per-project history entries before creating the overlay so
        // we can seed the history panel with them.
        let project_id = self
            .active
            .and_then(|cursor| self.projects.get(cursor.project_idx))
            .map(|p| p.id.clone());
        let entries: Vec<scratch_pad::HistoryEntry> = match project_id.as_deref() {
            Some(pid) => self
                .scratch_pad_history
                .iter()
                .filter(|e| e.project_id == pid)
                .map(|e| scratch_pad::HistoryEntry {
                    id: e.id.clone(),
                    text: e.text.clone(),
                    created_at: e.created_at,
                })
                .collect(),
            None => Vec::new(),
        };

        if self.scratch_pad.is_none() {
            let entity = cx.new(|cx| {
                let mut pad = scratch_pad::ScratchPad::new(cx);
                pad.set_history(entries.clone());
                pad
            });
            cx.subscribe(
                &entity,
                |this: &mut Self, _pad, event: &scratch_pad::ScratchPadEvent, cx| match event {
                    scratch_pad::ScratchPadEvent::Send { text, attachments } => {
                        let mentions = attachments
                            .iter()
                            .map(|path| format!("@{}", path.to_string_lossy()))
                            .collect();
                        this.scratch_pad_send(text.clone(), mentions, cx);
                        this.scratch_pad = None;
                        this.pending_action = Some(SessionAction::FocusActive.into());
                        cx.notify();
                    }
                    scratch_pad::ScratchPadEvent::Close => {
                        this.scratch_pad = None;
                        this.pending_action = Some(SessionAction::FocusActive.into());
                        cx.notify();
                    }
                    scratch_pad::ScratchPadEvent::DeleteHistoryEntry { id } => {
                        this.delete_scratch_history_entry(id.clone(), cx);
                    }
                },
            )
            .detach();
            self.scratch_pad = Some(entity);
        } else if let Some(pad) = self.scratch_pad.as_ref() {
            // Overlay already open — refresh history in case it has changed
            // since it was first opened.
            pad.update(cx, |pad, _| pad.set_history(entries));
        }
        if let Some(pad) = self.scratch_pad.as_ref() {
            let fh = pad.read(cx).focus_handle();
            fh.focus(window, cx);
        }
        cx.notify();
    }

    /// Flush the composed scratch-pad payload to the active session's PTY.
    ///
    /// Delivered through [`crate::dispatch::pty::deliver`], which is what
    /// actually matches the clipboard path in `terminal_view.rs`: it checks
    /// `TermMode::BRACKETED_PASTE` before emitting the markers. This comment
    /// used to claim the logic was mirrored here while omitting that check —
    /// a doc asserting a mirror that is not there tells the next reader not
    /// to look (DEV-603).
    pub(crate) fn scratch_pad_send(
        &mut self,
        text: String,
        mentions: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.active_session() else {
            return;
        };
        let Some(tv) = session.terminal_view.clone() else {
            return;
        };

        // Capture this submission into per-project scratch history. Keyed
        // by the active session's project so the next Cmd+K in the same
        // project can recall it.
        if !text.trim().is_empty() {
            if let Some(cursor) = self.active {
                if let Some(project) = self.projects.get(cursor.project_idx) {
                    let entry = state::ScratchPadEntry {
                        id: uuid::Uuid::new_v4().to_string(),
                        project_id: project.id.clone(),
                        text: text.clone(),
                        created_at: std::time::SystemTime::now(),
                    };
                    self.scratch_pad_history.insert(0, entry);
                    // Trim this project's entries to the per-project limit.
                    let pid = project.id.clone();
                    let mut count = 0usize;
                    self.scratch_pad_history.retain(|e| {
                        if e.project_id != pid {
                            return true;
                        }
                        count += 1;
                        count <= state::SCRATCH_HISTORY_PER_PROJECT_LIMIT
                    });
                    self.mark_state_dirty();
                }
            }
        }

        let payload = rich::attachments::with_mentions(&mentions, &text);

        // Delivered through the shared primitive so this path gets the same
        // readiness gate as session creation: the bracketed-paste markers are
        // only meaningful once the agent has enabled the mode, and writing
        // them before that puts escape bytes in the input box.
        //
        // No submit retries, deliberately. This targets the session the user
        // is looking at, and they may be typing in it — a late extra Enter
        // could submit a half-written message of theirs. A newly created
        // session has nobody at the keyboard, which is why creation retries
        // and this does not. See `dispatch::pty::deliver` (DEV-603).
        if let Some(pty) = tv.read(cx).pty() {
            pty.note_sent();
        }
        dispatch::pty::deliver(&tv, payload, &[], cx);
    }

    /// Remove a scratch pad history entry by id, persist the change, and
    /// refresh the open overlay so the row disappears immediately.
    fn delete_scratch_history_entry(&mut self, id: String, cx: &mut Context<Self>) {
        let before = self.scratch_pad_history.len();
        self.scratch_pad_history.retain(|e| e.id != id);
        if self.scratch_pad_history.len() == before {
            return;
        }
        self.mark_state_dirty();

        // Refresh the overlay's in-memory history list so the UI updates
        // without waiting for re-open.
        if let Some(pad) = self.scratch_pad.as_ref() {
            let project_id = self
                .active
                .and_then(|cursor| self.projects.get(cursor.project_idx))
                .map(|p| p.id.clone());
            let entries: Vec<scratch_pad::HistoryEntry> = match project_id.as_deref() {
                Some(pid) => self
                    .scratch_pad_history
                    .iter()
                    .filter(|e| e.project_id == pid)
                    .map(|e| scratch_pad::HistoryEntry {
                        id: e.id.clone(),
                        text: e.text.clone(),
                        created_at: e.created_at,
                    })
                    .collect(),
                None => Vec::new(),
            };
            pad.update(cx, |pad, pad_cx| {
                pad.set_history(entries);
                pad_cx.notify();
            });
        }
        cx.notify();
    }

    // ── Rich Sidecar (Transcript tab) ────────────────────────────────
    //
    // A read-only structured view of the active session's Claude Code
    // transcript. Tails `~/.claude/projects/<dashed-cwd>/<session>.jsonl`
    // (+ subagent sidechains) and renders via `rich::RichView`. Prompts
    // composed here are routed into the active PTY via `scratch_pad_send`
    // — identical path to the Scratch Pad overlay, never any programmatic
    // drive of `claude`.

    /// Answer the active session's permission prompt: Enter grants it once,
    /// Esc declines — Claude Code's permission prompt treats Esc as "No"
    /// (DEV-78). The one path for every Allow/Deny button: the permission
    /// card (DEV-34) and the catch-up strip (DEV-1353).
    pub(crate) fn answer_active_permission(&mut self, allow: bool, cx: &mut Context<Self>) {
        if let Some(cursor) = self.active {
            self.answer_permission(cursor, allow, cx);
        } else {
            cx.notify();
        }
    }

    /// Answer the permission prompt `cursor`'s session is showing: Enter for
    /// Allow once, Esc for Deny.
    ///
    /// The one way a permission is answered from Allele's own UI — the
    /// permission card, the catch-up strip, the attention bar's Allow, the
    /// sidebar's "wants now" row and the pop-over (DEV-1359) all come here.
    /// Each of them reads the session's own state, so once this clears it
    /// every one of them stops offering the answer together.
    pub(crate) fn answer_permission(
        &mut self,
        cursor: SessionCursor,
        allow: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self
            .projects
            .get_mut(cursor.project_idx)
            .and_then(|p| p.sessions.get_mut(cursor.session_idx))
            // Enter would pick an option in a question menu (DEV-1991).
            .filter(|session| session.permission_prompt().is_some())
        {
            if let Some(ref tv) = session.terminal_view {
                tv.read(cx).send_input(if allow {
                    b"\r".as_slice()
                } else {
                    b"\x1b".as_slice()
                });
            }
            session.resolve_permission_prompt(allow);
            // No hook does it: after Allow the next one finds the status
            // unchanged, and after Deny none comes (DEV-2255).
            self.sync_permission_card(cursor, cx);
        }
        cx.notify();
    }

    /// The conversation view, if it shows what the session at `cursor` is
    /// talking about now. The one place that decides whether it does.
    fn rich_view_at(&self, cursor: SessionCursor) -> Option<Entity<rich::RichView>> {
        let project = self.projects.get(cursor.project_idx)?;
        let session = project.sessions.get(cursor.session_idx)?;
        let shows = self.rich.shows.as_ref()?;
        (*shows == Shown::of(session))
            .then(|| self.rich.view.clone())
            .flatten()
    }

    /// The message box of a session, with whatever is unsent in it.
    fn message_box(
        &mut self,
        session_id: &str,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> Entity<rich::compose_bar::ComposeBar> {
        let projects = &self.projects;
        self.rich.message_boxes.retain(|id, _| {
            let mut sessions = projects.iter().flat_map(|p| &p.sessions);
            sessions.any(|s| s.id == *id)
        });
        let boxes = &mut self.rich.message_boxes;
        let message_box = boxes
            .entry(session_id.to_string())
            .or_insert_with(|| {
                cx.new(|cx| rich::RichView::message_box(cx, session_id.to_string(), font_size))
            })
            .clone();
        // What the last view told it may be out of date.
        message_box.update(cx, |message_box, cx| {
            message_box.set_font_size(font_size, cx);
            message_box.set_busy(false, cx);
        });
        message_box
    }

    /// Build the RichView for the active session and start reading into it,
    /// rebuilding when the active session changes. Returns the entity
    /// to render, or `None` when there is no active session.
    fn ensure_rich_view(&mut self, cx: &mut Context<Self>) -> Option<Entity<rich::RichView>> {
        let active = self.active?;
        if let Some(view) = self.rich_view_at(active) {
            return Some(view);
        }

        let (shows, cwd, agent_kind) = {
            let project = self.projects.get(active.project_idx)?;
            let session = project.sessions.get(active.session_idx)?;
            let cwd = session
                .clone_path
                .clone()
                .unwrap_or_else(|| project.source_path.clone());
            // Attachments scope by the stable workspace id (must not move on
            // /clear); the transcript tails the *current* Claude conversation.
            //
            // Resolve which agent format the transcript is in, so the tailer
            // uses the matching normalizing adapter (DEV-32).
            let agent_kind = self.agent_kind_of(session);
            (Shown::of(session), cwd, agent_kind)
        };
        let allele_session_id = shows.session_id.clone();
        // The conversation reads like the terminal, so it is set at the
        // terminal's size (DEV-1909).
        let font_size = crate::terminal::clamp_font_size(self.user_settings.font_size);

        let tool_visibility = self.user_settings.tool_visibility.clone();
        let message_box = self.message_box(&allele_session_id, font_size, cx);
        let view = cx.new(|cx| {
            rich::RichView::around(
                cx,
                message_box,
                font_size,
                tool_visibility.clone(),
                agent_kind,
            )
            .with_files_in(cwd.clone())
        });

        let link_session_id = allele_session_id.clone();
        // ComposeBar submits bubble up as RichViewEvent::Submit. Route
        // them into the active PTY via the same bracketed-paste path
        // the Scratch Pad uses. Nothing here spawns or talks to the
        // `claude` binary directly.
        cx.subscribe(
            &view,
            move |this: &mut Self, _v, event: &rich::RichViewEvent, cx| match event {
                rich::RichViewEvent::Submit { text, attachments } => {
                    let mentions = attachments.iter().map(|a| a.mention()).collect();
                    this.scratch_pad_send(text.clone(), mentions, cx);
                    // A menu it opens is drawn only there (DEV-1934).
                    if rich::completion::answers_in_terminal(text) {
                        this.main_tab = MainTab::Claude;
                        cx.notify();
                    }
                }
                rich::RichViewEvent::AllowPermission => {
                    this.answer_active_permission(true, cx);
                }
                rich::RichViewEvent::RejectPermission => {
                    this.answer_active_permission(false, cx);
                }
                rich::RichViewEvent::OpenTerminal => {
                    // Hand the prompt to the raw terminal so the user can
                    // resolve it manually — switch to the terminal tab without
                    // resolving the prompt ourselves (DEV-78).
                    this.main_tab = MainTab::Claude;
                    cx.notify();
                }
                rich::RichViewEvent::Stop => {
                    let working = this.active_session().filter(|s| {
                        s.id == link_session_id && s.status == session::SessionStatus::Running
                    });
                    // Escape would do something else in a session that waits.
                    if let Some(id) = working.map(|s| s.id.clone()) {
                        dispatch::pty::interrupt(this, &id, cx);
                    }
                }
                rich::RichViewEvent::SendSuggestion { text } => {
                    if this
                        .active_session()
                        .is_some_and(|s| s.id == link_session_id)
                    {
                        this.send_suggestion(text, cx);
                    }
                }
                rich::RichViewEvent::OpenPlan => this.open_plan(cx),
                rich::RichViewEvent::OpenLink { url } => {
                    // The agent wrote this link, so it is confined to the clone
                    // of the session the view belongs to — not whichever
                    // session happens to be active (DEV-1252).
                    this.open_deep_link(
                        url,
                        reader::deeplink::LinkOrigin::Agent {
                            session: link_session_id.clone(),
                        },
                        cx,
                    );
                }
            },
        )
        .detach();

        // Read the active session's JSONL. We point at the ANTICIPATED path
        // (derived from session id + dashed cwd) even if the file doesn't
        // exist yet: a missing file reads as nothing, and is read from byte 0
        // the moment Claude Code writes it. So opening the Transcript tab on a
        // brand-new session shows the internal empty state ("Send a message to
        // start.") and fills in as soon as the first turn lands on disk.
        self.rich.reading =
            transcript::expected_session_jsonl(&cwd, &shows.claude_session_id).map(|jsonl| {
                let source = transcript_reader::Source {
                    live: hooks::live_text_path(&shows.claude_session_id),
                    jsonl,
                    agent_kind,
                    tool_visibility,
                    session_id: allele_session_id,
                };
                transcript_reader::read_into(&view, source, cx)
            });
        view.update(cx, |view, cx| view.set_files_root(cwd, cx));
        self.rich.view = Some(view);
        self.rich.shows = Some(shows);
        // It may have asked while another session was on screen (DEV-2258).
        self.sync_permission_card(active, cx);
        self.rich.view.clone()
    }

    /// Activate the active session's Chrome tab, creating one if the id
    /// is unset or stale. Updates `browser_status` for UI feedback and
    /// persists the resolved tab id.
    pub(crate) fn sync_browser_to_active(&mut self) {
        if !self.user_settings.browser_integration_enabled {
            self.browser_status.clear();
            return;
        }
        let Some(cursor) = self.active else {
            self.browser_status.clear();
            return;
        };
        // Lightweight sessions get no automatic Chrome tab. This path is
        // independent of `apply_project_config`, so without the guard a session
        // created to ask one question would still pop an about:blank tab — the
        // exact ceremony the flag exists to avoid. Explicit "Open in Chrome"
        // still works; only the automatic sync is suppressed. Keyed on
        // terminals rather than startup: the preview points at a dev server
        // only the terminals bring up. See DEV-400 and DEV-415.
        if self
            .projects
            .get(cursor.project_idx)
            .and_then(|p| p.sessions.get(cursor.session_idx))
            .is_some_and(|s| !s.orchestration.runs_terminals())
        {
            self.browser_status.clear();
            return;
        }
        if !browser::chrome_running() {
            self.browser_status = "Start Google Chrome and try again.".to_string();
            return;
        }

        let stored = self
            .projects
            .get(cursor.project_idx)
            .and_then(|p| p.sessions.get(cursor.session_idx))
            .and_then(|s| s.browser_tab_id);
        let fallback_url = self
            .projects
            .get(cursor.project_idx)
            .and_then(|p| p.sessions.get(cursor.session_idx))
            .and_then(|s| s.browser_last_url.clone())
            .unwrap_or_else(|| "about:blank".to_string());

        if let Some(id) = stored {
            if browser::activate_tab(id) {
                self.browser_status = format!("Activated tab #{id}");
                return;
            }
        }

        match browser::create_tab(&fallback_url) {
            Some(new_id) => {
                if let Some(session) = self
                    .projects
                    .get_mut(cursor.project_idx)
                    .and_then(|p| p.sessions.get_mut(cursor.session_idx))
                {
                    session.browser_tab_id = Some(new_id);
                    if session.browser_last_url.is_none() {
                        session.browser_last_url = Some(fallback_url);
                    }
                }
                self.browser_status = format!("Created tab #{new_id}");
                self.mark_state_dirty();
            }
            None => {
                self.browser_status = "Could not create the Chrome tab. Allow Allele to control Google Chrome in System Settings > Privacy & Security > Automation, then click Open in Chrome to retry."
                    .to_string();
            }
        }
    }

    /// Toggle the inline project-settings panel, seeding the branch/remote
    /// inputs from the project's settings when opening.
    pub(crate) fn toggle_project_settings_panel(&mut self, p_idx: usize, cx: &mut Context<Self>) {
        if self.editing_project_settings == Some(p_idx) {
            self.editing_project_settings = None;
        } else {
            self.editing_project_settings = Some(p_idx);
            let (branch, remote) = self
                .projects
                .get(p_idx)
                .map(|p| {
                    (
                        p.settings.default_branch.clone().unwrap_or_default(),
                        p.settings.remote.clone().unwrap_or_default(),
                    )
                })
                .unwrap_or_default();
            self.project_branch_input
                .update(cx, |i, cx| i.set_text_silent(&branch, cx));
            self.project_remote_input
                .update(cx, |i, cx| i.set_text_silent(&remote, cx));
            self.refresh_project_repo_resolved(p_idx, cx);
        }
        cx.notify();
    }

    /// Resolve project `p_idx`'s remote and base branch off the foreground, for
    /// the inline settings panel's "Detected: …" line (DEV-1510).
    pub(crate) fn refresh_project_repo_resolved(&mut self, p_idx: usize, cx: &mut Context<Self>) {
        let Some(project) = self.projects.get(p_idx) else {
            return;
        };
        let prefs = repo_prefs::RepoPrefs::for_project(&self.scope_settings(), &project.settings);
        let source = project.source_path.clone();
        cx.spawn(async move |this, cx| {
            let resolved = cx
                .background_executor()
                .spawn(async move { prefs.resolve(&source) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.project_repo_resolved = Some((p_idx, resolved));
                cx.notify();
            });
        })
        .detach();
    }

    /// Float `menu` at `position`, and `dismiss` it on a press of any button
    /// outside it. This is the one place that decides how Allele's right-click
    /// menus close (DEV-67, DEV-2203). The press still reaches what it landed
    /// on, so a right-click on another row opens that row's menu.
    ///
    /// Only for a `menu` drawn within its own bounds: a press on a child that
    /// hangs outside them counts as outside. Use [`Self::backdrop_popover`] then.
    pub(crate) fn dismissable_popover(
        &self,
        position: Point<Pixels>,
        menu: impl IntoElement,
        dismiss: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        deferred(
            anchored().position(position).snap_to_window().child(
                div()
                    .occlude()
                    .on_mouse_down_out(
                        cx.listener(move |this: &mut Self, _e, _w, cx| dismiss(this, cx)),
                    )
                    .child(menu),
            ),
        )
    }

    /// Float `menu` over a transparent backdrop that takes the press outside it
    /// and calls `dismiss`. The menu's own presses must `stop_propagation`.
    ///
    /// The backdrop is as large as the element this is put in, so add it to the
    /// window's root directly: inside an empty `div()` it has no size and never
    /// sees a press (DEV-2203).
    pub(crate) fn backdrop_popover(
        &self,
        position: Point<Pixels>,
        menu: impl IntoElement,
        dismiss: impl Fn(&mut Self, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on_left = dismiss.clone();
        let on_right = dismiss;
        deferred(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(
                    div()
                        .occlude()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this: &mut Self, _e, _w, cx| on_left(this, cx)),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this: &mut Self, _e, _w, cx| on_right(this, cx)),
                        ),
                )
                .child(anchored().position(position).snap_to_window().child(menu)),
        )
    }

    /// Open the edit-session modal for an existing session.
    pub(crate) fn open_edit_session_modal(
        &mut self,
        project_idx: usize,
        session_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.get(project_idx) else {
            return;
        };
        let Some(session) = project.sessions.get(session_idx) else {
            return;
        };

        // Extract the current branch name from the clone.
        // If it's a placeholder (session-<8hex> or legacy allele/session/<id>),
        // show empty so the placeholder text appears.
        let current_branch = session
            .clone_path
            .as_ref()
            .and_then(|cp| git::current_branch(cp))
            .unwrap_or_default();
        let default_branch = git::session_branch_name(&session.id);
        let legacy_branch = git::legacy_session_branch_name(&session.id);
        let branch_slug = if current_branch == default_branch
            || current_branch == legacy_branch
            || current_branch.starts_with("allele/session/")
        {
            String::new()
        } else {
            current_branch
        };

        let entity = cx.new(|cx| {
            new_session_modal::EditSessionModal::new(
                cx,
                project_idx,
                session_idx,
                &session.label,
                &branch_slug,
                session.comment.as_deref().unwrap_or(""),
                session.pinned,
                session.orchestration,
                session.group.as_deref().unwrap_or(""),
                project.group_names().to_vec(),
            )
        });

        cx.subscribe(
            &entity,
            |this: &mut Self, _modal, event: &new_session_modal::EditSessionModalEvent, cx| {
                match event {
                    new_session_modal::EditSessionModalEvent::Apply {
                        project_idx,
                        session_idx,
                        label,
                        branch_slug,
                        comment,
                        pinned,
                        orchestration,
                        group,
                    } => {
                        this.edit_session_modal = None;
                        this.pending_action = Some(
                            SessionAction::ApplySessionEdit {
                                project_idx: *project_idx,
                                session_idx: *session_idx,
                                label: label.clone(),
                                branch_slug: branch_slug.clone(),
                                comment: comment.clone(),
                                pinned: *pinned,
                                orchestration: *orchestration,
                                group: group.clone(),
                            }
                            .into(),
                        );
                        cx.notify();
                    }
                    new_session_modal::EditSessionModalEvent::Close => {
                        this.edit_session_modal = None;
                        this.pending_action = Some(SessionAction::FocusActive.into());
                        cx.notify();
                    }
                }
            },
        )
        .detach();

        let fh = entity.read(cx).focus_handle().clone();
        self.edit_session_modal = Some(entity);
        fh.focus(window, cx);
        cx.notify();
    }

    /// Reveal a path in macOS Finder. For files, Finder selects the file
    /// inside its containing folder; for directories, it opens them.
    pub(crate) fn reveal_in_finder(path: &std::path::Path) {
        let mut command = std::process::Command::new("open");
        command.arg("-R").arg(path);
        if let Err(e) = crate::proc::spawn_and_reap(command) {
            tracing::warn!("reveal_in_finder({}): spawn failed: {e}", path.display());
        }
    }

    /// Spawn the user-configured external editor with `path` as an argument.
    /// Defaults to Sublime Text's `subl` CLI when no override is set.
    pub(crate) fn open_in_external_editor(&self, path: &std::path::Path) {
        let cmd = self
            .user_settings
            .external_editor_command
            .as_deref()
            .unwrap_or(settings::DEFAULT_EXTERNAL_EDITOR);
        settings::spawn_external_editor(cmd, path, None);
    }

    /// Private to `checkpoint_persistence()`. External callers must use
    /// `mark_settings_dirty()` — see ARCHITECTURE.md §4.4.
    /// The in-memory snapshot that gets written to `settings.json`.
    ///
    /// Split from the write for the same reason as `state_snapshot`: building
    /// it needs `&self` and is cheap, writing it blocks and is not (DEV-623).
    pub(crate) fn settings_snapshot(&self) -> Settings {
        // Start from the live user_settings so attention preferences
        // (sound/notification opt-ins) are preserved on every write, then
        // override only the fields that the AppState is the source of truth
        // for (sidebar width, project list, etc.).
        let settings = Settings {
            sidebar_visible: self.sidebar.visible,
            sidebar_width: self.sidebar.width,
            window_x: None,
            window_y: None,
            window_width: None,
            window_height: None,
            // A workspace window's projects are its workspace's, written to
            // its workspace.toml; settings.json's list is left as it is
            // (DEV-1506).
            projects: if self.workspace.is_some() {
                self.user_settings.projects.clone()
            } else {
                self.projects
                    .iter()
                    .map(|p| ProjectSave {
                        id: p.id.clone(),
                        name: p.name.clone(),
                        source_path: p.source_path.clone(),
                        settings: p.settings.clone(),
                    })
                    .collect()
            },
            drawer_height: self.drawer.height,
            drawer_visible: false,
            right_sidebar_visible: self.right_panel.visible,
            right_sidebar_width: self.right_panel.width,
            ..self.user_settings.clone()
        };
        settings
    }

    /// Write `settings.json` synchronously.
    ///
    /// Private to `checkpoint_persistence()` and the quit path — everything
    /// else must use `mark_settings_dirty()`, see ARCHITECTURE.md §4.4.
    pub(crate) fn save_settings(&mut self) {
        if let Err(e) = self.repos.settings.save(&self.settings_snapshot()) {
            warn!("Failed to save settings.json: {e}");
        }
        if let Some(open) = self.take_workspace_snapshot() {
            crate::open_workspace::save_workspace(&open);
        }
    }

    /// The workspace file as it should be written now, kept as this window's
    /// copy (so ids and unknown keys carry into the next write). `None` in
    /// the all-projects window.
    pub(crate) fn take_workspace_snapshot(
        &mut self,
    ) -> Option<crate::open_workspace::OpenWorkspace> {
        let open = self.workspace_snapshot()?;
        self.workspace = Some(open.clone());
        Some(open)
    }

    /// The in-memory snapshot that gets written to `state.json`.
    ///
    /// Split out from the write so the value can be built on the foreground —
    /// where the data lives — and handed to a background task to write. The
    /// write is the part that blocks, and it was blocking the thread that
    /// draws. See `AppState::checkpoint_persistence` (DEV-609).
    pub(crate) fn state_snapshot(&self) -> PersistedState {
        let mut persisted = PersistedState::default();
        for project in &self.projects {
            for session in &project.sessions {
                persisted
                    .sessions
                    .push(PersistedSession::from_session(session, &project.id));
            }
            persisted
                .archived_sessions
                .extend(project.archives.iter().cloned());
            // Written even when no session currently carries a name, which is
            // the point: a group that empties must come back in its old
            // position after a restart, so the order is persisted rather than
            // re-derived from the sessions on load (DEV-853). The ungrouped
            // block's slot and the folded groups ride along, so a reordered or
            // collapsed sidebar comes back as it was left (DEV-937).
            if !project.group_order.names().is_empty() {
                persisted
                    .project_group_order
                    .push(crate::state::ProjectGroupOrder {
                        project_id: project.id.clone(),
                        groups: project.group_order.names().to_vec(),
                        ungrouped_at: project.group_order.ungrouped_at(),
                        collapsed: project.group_order.collapsed_names().to_vec(),
                    });
            }
            if !project.row_order.is_empty() {
                persisted
                    .project_row_order
                    .push(crate::state::ProjectRowOrder {
                        project_id: project.id.clone(),
                        rows: project.row_order.to_saved(),
                    });
            }
        }
        persisted.last_active_session_id = self.active.and_then(|cursor| {
            self.projects
                .get(cursor.project_idx)
                .and_then(|p| p.sessions.get(cursor.session_idx))
                .map(|s| s.id.clone())
        });
        persisted.scratch_pad_history = self.scratch_pad_history.clone();
        persisted.reopen = Some(self.reopen.record());
        persisted.window = self.saved_bounds;
        persisted
    }

    /// Persist every session across every project to `~/.allele/state.json`,
    /// synchronously.
    ///
    /// Errors are logged but not surfaced — losing a state write is survivable,
    /// the orphan sweep cleans up any mismatch on next startup.
    ///
    /// Private to `checkpoint_persistence()`, the quit path and the reopen
    /// guard (DEV-1449), which must be on disk before the first session
    /// starts — everything else must use `mark_state_dirty()`, see
    /// ARCHITECTURE.md §4.4.
    pub(crate) fn save_state(&self) {
        if let Err(e) = self.repos.state.save(&self.state_snapshot()) {
            warn!("Failed to save state.json: {e}");
        }
    }

    /// Open the native folder picker and queue an action to create a project.
    fn open_folder_picker(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select project folder".into()),
        });

        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this: &mut Self, cx| {
                        this.pending_action = Some(ProjectAction::OpenProjectAtPath(path).into());
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Create a new project from a source path. Does NOT auto-create a session.
    /// Returns the index of the new project.
    ///
    /// This is the sole user-triggered project-add path — rehydration from
    /// saved settings bypasses it and goes straight through `Project::new`,
    /// so the silent `git_init` below only runs on genuinely new adds.
    pub(crate) fn create_project(&mut self, source_path: PathBuf, cx: &mut Context<Self>) -> usize {
        let name = Project::name_from_path(&source_path);

        // Phase B: ensure the project is a git repo so session clones have
        // a base to anchor against. `git_init` is idempotent — a no-op on
        // existing repos — and non-fatal on failure.
        if let Err(e) = git::git_init(&source_path) {
            warn!(
                "git_init: {} failed: {e} (continuing without git integration)",
                source_path.display()
            );
        }

        let project = Project::new(name, source_path);
        self.projects.push(project);
        let idx = self.projects.len() - 1;
        self.mark_settings_dirty();
        cx.notify();
        idx
    }

    /// Open the "New session with details" modal for a project.
    pub(crate) fn open_new_session_modal(
        &mut self,
        project_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Build the list of enabled agents with resolved paths.
        let agents: Vec<(String, String)> = self
            .user_settings
            .agents
            .iter()
            .filter(|a| a.enabled && a.path.is_some())
            .map(|a| (a.id.clone(), a.display_name.clone()))
            .collect();

        // Determine which agent index is the default for this project.
        let project_override = self
            .projects
            .get(project_idx)
            .and_then(|p| config::ProjectConfig::load(&p.source_path))
            .and_then(|c| c.agent);
        let resolved = agents::resolve(
            &self.user_settings.agents,
            self.user_settings.default_agent.as_deref(),
            project_override.as_deref(),
            None,
        );
        let default_agent_idx = resolved
            .and_then(|a| agents.iter().position(|(id, _)| id == &a.id))
            .unwrap_or(0);

        // Compute the default label that the + button would have used.
        let session_count = self
            .projects
            .get(project_idx)
            .map(|p| p.sessions.len() + p.loading_sessions.len() + 1)
            .unwrap_or(1);
        let default_label = resolved
            .map(|a| format!("{} {session_count}", a.display_name))
            .unwrap_or_else(|| format!("Shell {session_count}"));

        // Existing local branches in the project's source repo, so the modal
        // can flag when a typed branch name will be checked out vs. created.
        let existing_branches = self
            .projects
            .get(project_idx)
            .map(|p| git::list_local_branches(&p.source_path))
            .unwrap_or_default();

        // Group names this project already has, so the Group field can offer
        // them rather than letting `review` and `reviews` both get created
        // (DEV-853).
        let existing_groups = self
            .projects
            .get(project_idx)
            .map(|p| p.group_names().to_vec())
            .unwrap_or_default();

        let machines = self.machine_choices(project_idx);
        let entity = cx.new(|cx| {
            new_session_modal::NewSessionModal::new(
                cx,
                project_idx,
                agents,
                default_agent_idx,
                default_label,
                existing_branches,
                existing_groups,
                machines,
            )
        });

        cx.subscribe(
            &entity,
            |this: &mut Self, _modal, event: &new_session_modal::NewSessionModalEvent, cx| {
                match event {
                    new_session_modal::NewSessionModalEvent::Create {
                        project_idx,
                        label,
                        branch_slug,
                        agent_id,
                        initial_prompt,
                        orchestration,
                        group,
                    } => {
                        this.new_session_modal = None;
                        this.pending_action = Some(
                            SessionAction::AddSessionWithDetails {
                                project_idx: *project_idx,
                                label: label.clone(),
                                branch_slug: branch_slug.clone(),
                                agent_id: agent_id.clone(),
                                initial_prompt: initial_prompt.clone(),
                                orchestration: *orchestration,
                                group: group.clone(),
                            }
                            .into(),
                        );
                        cx.notify();
                    }
                    new_session_modal::NewSessionModalEvent::CreateRemote(create) => {
                        this.new_session_modal = None;
                        let action = remote_sessions::RemoteSessionAction::Create(create.clone());
                        this.pending_action = Some(SessionAction::Remote(action).into());
                        cx.notify();
                    }
                    new_session_modal::NewSessionModalEvent::AddRemote(add) => {
                        this.new_session_modal = None;
                        let action = remote_sessions::RemoteSessionAction::Add(add.clone());
                        this.pending_action = Some(SessionAction::Remote(action).into());
                        cx.notify();
                    }
                    new_session_modal::NewSessionModalEvent::Close => {
                        this.new_session_modal = None;
                        this.pending_action = Some(SessionAction::FocusActive.into());
                        cx.notify();
                    }
                }
            },
        )
        .detach();

        let fh = entity.read(cx).focus_handle().clone();
        self.new_session_modal = Some(entity);
        fh.focus(window, cx);
        cx.notify();
    }

    /// Read `allele.json` from the session's clone path and apply it:
    /// allocate a port, pre-spawn a drawer tab per `terminals[]` entry, show
    /// the drawer, and open the preview URL in the system browser.
    ///
    /// No-op when the file is missing or malformed. Called from both
    /// `add_session_to_project` (after the clone lands) and `resume_session`
    /// (on every cold-resume), so edits to allele.json pick up naturally.
    fn apply_project_config(
        &mut self,
        cursor: SessionCursor,
        initial_focus: terminal::InitialFocus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A session that runs none of the project's setup opts out of the whole
        // of this: no port allocation, no `startup` command, no drawer
        // terminals, no preview URL. Checked here rather than at the call sites
        // because this runs on cold-resume and on Retry Startup as well as at
        // creation, and every one of those must stay quiet. See DEV-400.
        //
        // `StartupOnly` continues past this point and is gated further down, in
        // `spawn_terminals_and_preview` — the port is still allocated, because
        // the startup command's `{port}` substitution depends on it. See DEV-415.
        if self
            .projects
            .get(cursor.project_idx)
            .and_then(|p| p.sessions.get(cursor.session_idx))
            .is_some_and(|s| !s.orchestration.runs_startup())
        {
            return;
        }

        let (clone_path, project_settings) = match self.projects.get(cursor.project_idx) {
            Some(project) => {
                let cp = project
                    .sessions
                    .get(cursor.session_idx)
                    .and_then(|s| s.clone_path.clone());
                (cp, project.settings.clone())
            }
            None => return,
        };
        let Some(clone_path) = clone_path else { return };
        // allele.json in the project root takes precedence (backwards compat),
        // then fall back to orchestration fields in project settings.
        let Some(cfg) = config::ProjectConfig::load(&clone_path)
            .or_else(|| config::ProjectConfig::from_settings(&project_settings))
        else {
            return;
        };

        // Skip ports already claimed by other sessions. Two sources of
        // truth, unioned: (1) the durable Traefik route files, which a
        // suspended session keeps even with its dev server down, and (2)
        // in-memory ports held by other live sessions this run. Without
        // this, a resumed session can be handed a port a suspended session
        // still owns, colliding on a single port. The current session's own
        // route file is excluded so it can reclaim its previous port.
        let self_stem = clone_path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| format!("session-{s}"));
        let mut reserved = crate::base_infra::registered_ports(self_stem.as_deref());
        for (pi, project) in self.projects.iter().enumerate() {
            for (si, session) in project.sessions.iter().enumerate() {
                if (pi, si) == (cursor.project_idx, cursor.session_idx) {
                    continue;
                }
                if let Some(p) = session.allocated_port {
                    reserved.insert(p);
                }
            }
        }
        let port = config::allocate_port(&reserved);

        // Drop any pre-existing drawer tabs from a prior materialisation —
        // the config is the source of truth for this session's layout.
        if let Some(session) = self
            .projects
            .get_mut(cursor.project_idx)
            .and_then(|p| p.sessions.get_mut(cursor.session_idx))
        {
            session.drawer_tabs.clear();
            session.parked_drawer_tabs.clear();
            session.drawer_parked_at = None;
            session.drawer_active_tab = 0;
            session.allocated_port = port;
        }

        let project_name = self
            .projects
            .get(cursor.project_idx)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let startup = cfg
            .startup
            .as_ref()
            .map(|s| config::resolve_script_command(s, &project_name))
            .map(|s| config::substitute(&s, port, &clone_path))
            .filter(|s| !s.trim().is_empty());

        // How long a per-project `startup` command may run before we treat it
        // as wedged, kill it, and surface a retryable error. Generous headroom
        // for a legitimate first-run migrate + seed; a healthy run finishes in
        // seconds.
        const STARTUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

        // The project's declared environment reaches `startup` too, so a
        // migrate/seed script resolves the same toolchain the session will
        // (DEV-485). `cfg` is already loaded, so no second config read.
        let inherited_path = std::env::var("PATH").ok();
        let mut startup_env = config::ProjectEnv::from_config(&cfg, &project_settings).materialise(
            port,
            &clone_path,
            inherited_path.as_deref(),
        );
        // A startup script is arbitrary shell, so it is a spawn door like the
        // agent and the drawer: one that runs `claude` from a redirected
        // instance would otherwise reach the live app (DEV-950).
        paths::overlay_child_home(&mut startup_env);

        if let Some(startup_cmd) = startup {
            // Show initial status in sidebar while startup runs.
            if let Some(session) = self
                .projects
                .get_mut(cursor.project_idx)
                .and_then(|p| p.sessions.get_mut(cursor.session_idx))
            {
                session.startup_status = Some("Starting…".into());
            }
            cx.notify();

            let clone_for_task = clone_path.clone();
            cx.spawn(async move |this, cx| {
                let (tx, rx) = std::sync::mpsc::channel::<String>();
                // Carries the child's process-group id back to the poll loop so
                // it can kill the whole startup tree (sh → script → php …) if the
                // command hangs past the timeout.
                let (pgid_tx, pgid_rx) = std::sync::mpsc::channel::<u32>();

                // Run the startup command on the background executor.
                // Lines from stdout are sent via the channel so the UI
                // thread can poll them without blocking.
                cx.background_executor()
                    .spawn({
                        let cmd = startup_cmd.clone();
                        let cwd = clone_for_task.clone();
                        let env = startup_env.clone();
                        async move {
                            use std::os::unix::process::CommandExt;
                            let child = std::process::Command::new("sh")
                                .arg("-c")
                                .arg(&cmd)
                                .current_dir(&cwd)
                                .envs(env)
                                .stdout(std::process::Stdio::piped())
                                .stderr(std::process::Stdio::piped())
                                // New process group (pgid == child pid) so a
                                // timeout can SIGKILL the entire tree at once.
                                .process_group(0)
                                .spawn();
                            match child {
                                Ok(mut child) => {
                                    let _ = pgid_tx.send(child.id());
                                    // Drain stderr on its own thread. If we leave
                                    // the stderr pipe unread, a startup command that
                                    // logs verbosely (e.g. a first-run DB seed) fills
                                    // the OS pipe buffer (~64 KB) and then blocks on
                                    // its next write — the child never exits, stdout
                                    // stops, and the sidebar status freezes forever.
                                    let stderr_drain = child.stderr.take().map(|stderr| {
                                        std::thread::spawn(move || {
                                            use std::io::BufRead;
                                            for line in std::io::BufReader::new(stderr)
                        .lines()
                        .map_while(Result::ok)
                    {
                                                warn!("allele: startup command (stderr): {line}");
                                            }
                                        })
                                    });
                                    if let Some(stdout) = child.stdout.take() {
                                        use std::io::BufRead;
                                        for line in std::io::BufReader::new(stdout)
                        .lines()
                        .map_while(Result::ok)
                    {
                                            let _ = tx.send(line);
                                        }
                                    }
                                    if let Some(handle) = stderr_drain {
                                        let _ = handle.join();
                                    }
                                    match child.wait() {
                                        Ok(s) if !s.success() => {
                                            warn!("allele: startup command exited with {s} — continuing");
                                        }
                                        Err(e) => {
                                            warn!("allele: failed to wait on startup command: {e} — continuing");
                                        }
                                        _ => {}
                                    }
                                }
                                Err(e) => {
                                    warn!("allele: failed to run startup command: {e} — continuing");
                                }
                            }
                            drop(tx);
                        }
                    })
                    .detach();

                // Poll the channel for status lines and update the sidebar.
                // A startup command that hangs (e.g. a DB seed blocked on a
                // contended shared server) would otherwise freeze the status
                // forever and never spawn the drawer terminals — so we bound
                // the wait and kill the tree if it overruns.
                let deadline = std::time::Instant::now() + STARTUP_TIMEOUT;
                let mut child_pgid: Option<u32> = None;
                let mut last_status: Option<String> = None;
                let mut timed_out = false;
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(100))
                        .await;

                    if child_pgid.is_none() {
                        if let Ok(pgid) = pgid_rx.try_recv() {
                            child_pgid = Some(pgid);
                        }
                    }

                    let mut last_line = None;
                    let mut done = false;
                    loop {
                        match rx.try_recv() {
                            Ok(line) => { last_line = Some(line); }
                            Err(std::sync::mpsc::TryRecvError::Empty) => break,
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                done = true;
                                break;
                            }
                        }
                    }
                    if let Some(line) = last_line {
                        let trimmed = line.trim().to_string();
                        if !trimmed.is_empty() {
                            last_status = Some(trimmed.clone());
                            let _ = this.update(cx, |this: &mut Self, cx| {
                                if let Some(session) = this
                                    .projects
                                    .get_mut(cursor.project_idx)
                                    .and_then(|p| p.sessions.get_mut(cursor.session_idx))
                                {
                                    session.startup_status = Some(trimmed);
                                }
                                cx.notify();
                            });
                        }
                    }
                    if done { break; }
                    if std::time::Instant::now() >= deadline {
                        timed_out = true;
                        // SIGKILL the whole process group. The reader task's
                        // stdout then hits EOF, `child.wait()` reaps sh, and the
                        // background closure ends on its own.
                        if let Some(pgid) = child_pgid {
                            unsafe { libc::kill(-(pgid as i32), libc::SIGKILL) };
                        }
                        break;
                    }
                }

                if timed_out {
                    // Leave the session in a recoverable error state: surface
                    // the failure with a one-click Retry instead of spawning
                    // half-configured terminals. Retry re-runs the whole flow.
                    let stalled_on = last_status
                        .map(|s| format!(" during: {s}"))
                        .unwrap_or_default();
                    warn!("allele: startup command timed out{stalled_on} — killed");
                    let _ = this.update(cx, move |this: &mut Self, cx| {
                        if let Some(session) = this
                            .projects
                            .get_mut(cursor.project_idx)
                            .and_then(|p| p.sessions.get_mut(cursor.session_idx))
                        {
                            session.startup_status = None;
                            session.operation_error = Some(crate::session::OperationError {
                                kind: crate::session::OperationErrorKind::Startup,
                                message: format!("Startup timed out{stalled_on}"),
                            });
                        }
                        cx.notify();
                    });
                    return;
                }

                // Clear status and spawn terminals — needs window access,
                // so we schedule a pending action that the render loop picks up.
                let _ = this.update(cx, move |this: &mut Self, cx| {
                    if let Some(session) = this
                        .projects
                        .get_mut(cursor.project_idx)
                        .and_then(|p| p.sessions.get_mut(cursor.session_idx))
                    {
                        session.startup_status = None;
                    }
                    this.pending_startup = Some((cursor, cfg, port, clone_path, initial_focus));
                    this.pending_action = Some(SessionAction::SpawnStartupTerminals(cursor).into());
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.spawn_terminals_and_preview(
                cursor,
                &cfg,
                port,
                &clone_path,
                initial_focus,
                window,
                cx,
            );
        }
    }

    /// Spawn the drawer terminals and open the preview URL for a session
    /// whose `allele.json` has already been loaded. Split out of
    /// `apply_project_config` so it can be deferred until after an
    /// optional `startup` command has finished running.
    fn spawn_terminals_and_preview(
        &mut self,
        cursor: SessionCursor,
        cfg: &config::ProjectConfig,
        port: Option<u16>,
        clone_path: &Path,
        initial_focus: terminal::InitialFocus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `StartupOnly` gets the startup command but none of this (DEV-415):
        // a session that needs a database provisioned so it can run tests does
        // not need a server, a queue worker, a scheduler and a bundler it will
        // never look at. Gated here rather than at the two call sites so both
        // the with-startup and without-startup paths are covered by one check.
        if self
            .projects
            .get(cursor.project_idx)
            .and_then(|p| p.sessions.get(cursor.session_idx))
            .is_some_and(|s| !s.orchestration.runs_terminals())
        {
            return;
        }

        for term in &cfg.terminals {
            let substituted = config::substitute(&term.command, port, clone_path);
            // Always spawn an interactive shell (inherit default — None).
            // If a startup command was declared, push it into the PTY's
            // stdin buffer so the freshly-loaded shell reads and executes
            // it as if the user had typed it. When the command exits or is
            // interrupted (Ctrl+C), the shell is still there for the user
            // to restart or run anything else.
            self.spawn_drawer_tab(
                cursor,
                Some(term.label.clone()),
                None,
                Some(substituted),
                initial_focus,
                window,
                cx,
            );
        }

        if !cfg.terminals.is_empty() {
            if let Some(session) = self
                .projects
                .get_mut(cursor.project_idx)
                .and_then(|p| p.sessions.get_mut(cursor.session_idx))
            {
                session.drawer_active_tab = 0;
                session.drawer_visible = true;
            }
        }

        if let Some(preview) = &cfg.preview {
            let url = config::substitute(&preview.url, port, clone_path);
            // Always record the preview URL on the session so the Browser
            // tab visibility logic can key off it regardless of whether
            // Chrome integration is on right now.
            let tab_id = if let Some(session) = self
                .projects
                .get_mut(cursor.project_idx)
                .and_then(|p| p.sessions.get_mut(cursor.session_idx))
            {
                session.browser_last_url = Some(url.clone());
                session.browser_tab_id
            } else {
                None
            };
            if self.user_settings.browser_integration_enabled {
                // Navigate an existing linked tab so allele.json edits pick
                // up on resume; if this session is active, run a full sync
                // so Chrome ends up on the right tab.
                if let Some(id) = tab_id {
                    let _ = browser::navigate_tab(id, &url);
                }
                if self.active == Some(cursor) {
                    self.sync_browser_to_active();
                }
            } else {
                // Integration off — fall back to the legacy "open in
                // default browser" behaviour so the preview URL still
                // lands somewhere useful. Routed through the Platform
                // adapter trait (phase 14 wiring); on macOS this ends
                // up as `open(1)`, on other OSes as `xdg-open`.
                self.platform.shell.open_url(&url);
            }
        }
    }

    /// Snapshot the sidebar's current shape. See `StructuralStamp`.
    pub(crate) fn structural_stamp(&self) -> StructuralStamp {
        app_state::structural_stamp(&self.projects)
    }

    /// Arm a confirmation gate, recording the shape of the world it was armed
    /// against.
    ///
    /// Every gate goes through here rather than assigning the field directly,
    /// so a confirmation added later inherits the staleness check for free
    /// instead of depending on someone remembering it exists.
    pub(crate) fn arm_confirmation(&mut self, arm: impl FnOnce(&mut ConfirmationState)) {
        let stamp = self.structural_stamp();
        arm(&mut self.confirming);
        self.confirming.armed_at = Some(stamp);
    }

    /// True when a gate is armed against a shape the sidebar no longer has —
    /// something was added or removed underneath the prompt, so whatever index
    /// it holds can no longer be trusted to mean what the user picked.
    ///
    /// A pure reorder leaves all three counts untouched and so is invisible
    /// here; the reorder handlers clear the gates themselves.
    pub(crate) fn confirmation_is_stale(&self) -> bool {
        self.confirming.any_armed()
            && self
                .confirming
                .armed_at
                .is_some_and(|armed| armed != self.structural_stamp())
    }

    /// Remove a project and all its sessions (deleting all clones asynchronously).
    pub(crate) fn remove_project(
        &mut self,
        project_idx: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if project_idx >= self.projects.len() {
            return;
        }

        // Remove the project from the list immediately. The terminal entities
        // are dropped, which kills the PTYs.
        let project = self.projects.remove(project_idx);
        crate::ready::forget_output(&project.id);

        // Collect all clone paths for background deletion
        let clone_paths: Vec<PathBuf> = project
            .sessions
            .iter()
            .filter_map(|s| s.clone_path.clone())
            .collect();

        // Adjust the active cursor — if the removed project was active or
        // before the active one, shift accordingly.
        self.active = match self.active {
            Some(active) if active.project_idx == project_idx => {
                // Active was in the removed project — pick any other session
                self.projects.iter().enumerate().find_map(|(p_idx, p)| {
                    if !p.sessions.is_empty() {
                        Some(SessionCursor {
                            project_idx: p_idx,
                            session_idx: 0,
                        })
                    } else {
                        None
                    }
                })
            }
            Some(active) if active.project_idx > project_idx => Some(SessionCursor {
                project_idx: active.project_idx - 1,
                session_idx: active.session_idx,
            }),
            other => other,
        };

        // Every later project just shifted index. The stamp check would catch
        // this on the next render anyway, but dismissing here means the prompt
        // never survives even one frame past the removal.
        self.confirming.dismiss_armed();

        self.mark_settings_dirty();
        self.mark_state_dirty();
        cx.notify();

        // Spawn background cleanup for all clones — trash (rename) instead
        // of delete so this completes near-instantly. The trash purge at
        // startup handles actual deletion asynchronously.
        if !clone_paths.is_empty() {
            let rebuildable = project
                .settings
                .cleanup_paths(&self.user_settings.session_cleanup_paths);
            cx.spawn(async move |_this, cx| {
                cx.background_executor()
                    .spawn(async move {
                        for path in clone_paths {
                            if let Err(e) = clone::trash_clone(&path, &rebuildable) {
                                warn!("Failed to trash clone at {}: {e}", path.display());
                            }
                        }
                    })
                    .await;
            })
            .detach();
        }
    }
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Log to ~/.config/allele/crash.log
        if let Some(log_path) = paths::crash_log_file() {
            if let Some(log_dir) = log_path.parent() {
                let _ = std::fs::create_dir_all(log_dir);
            }
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);

            let location = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "<unknown>".to_string());

            let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
                s.to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "<non-string panic>".to_string()
            };

            let entry = format!(
                "\n=== PANIC @ {timestamp} ===\nLocation: {location}\nMessage: {payload}\n",
            );

            let _ = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
                .and_then(|mut f| {
                    use std::io::Write;
                    f.write_all(entry.as_bytes())
                });

            error!("\n*** allele crashed ***");
            error!("{entry}");
            error!("Crash log: {}", log_path.display());
        }

        // Call the default hook to print the normal backtrace too
        default_hook(info);
    }));
}

fn main() {
    // Refuse unrecognised arguments before anything with a side effect runs.
    // Allele has no CLI, and everything below this point — tracing, the
    // descriptor ceiling, the orphan sweep, `state.json` — assumes it is the
    // app. `allele sessions status <id>` used to reach all of it and open a
    // second window. See `cli` for why that is worse than it looks.
    //
    // This is the one thing that may precede the `--mcp-serve` hand-off below:
    // `classify` is pure, and a refusal goes to stderr. See ARCHITECTURE.md
    // §7.8 for what that ordering protects.
    let (home_override, sandbox_mode) =
        match cli::classify(&std::env::args().skip(1).collect::<Vec<_>>()) {
            cli::Launch::Usage { code } => {
                eprintln!("{}", cli::USAGE);
                std::process::exit(code);
            }
            cli::Launch::Gui { home, sandbox } => (home, sandbox),
        };

    // Decide the data root before ANYTHING reads a path or spawns a child.
    // Every line below — tracing, the panic hook, the orphan sweep, state.json,
    // the MCP control socket — resolves through `paths`, so a root chosen any
    // later would leave half the process writing to one tree and half to
    // another.
    let root = paths::launch_root(home_override, sandbox_mode);

    // `--mcp-serve` never returns; it must claim stdout before anything logs.
    // It is handed the *same* root value the app would use, which is what makes
    // a sandboxed MCP client reach the sandbox rather than the live app
    // (DEV-943). It seeds nothing and starts nothing: it is a client.
    dispatch::mcp::exit_if_serving(&root);

    paths::init(root);
    if sandbox_mode {
        sandbox::seed();
    }

    errors::init_tracing();
    install_panic_hook();

    // Raise the descriptor ceiling before anything spawns. launchd gives GUI
    // apps a soft RLIMIT_NOFILE of 256, which a few dozen sessions' worth of
    // PTYs exhausts — new sessions then die with EMFILE. Children inherit the
    // limit in force when they fork, so this has to come first.
    fd_limit::raise_open_file_limit();

    // Load the login shell's environment and the configured env files before
    // anything spawns — PTY sessions, the git availability check, and agent
    // detection all inherit them.
    let (shell_env_mode, env_files) = settings::shell_env_settings();
    shell_env::load(shell_env_mode, &env_files);

    if std::env::args().any(|arg| arg == "--capture-ui") {
        match debug_capture::request_capture_and_wait() {
            Ok(path) => println!("{}", path.display()),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    // Write `~/.allele/AGENTS.md` for agents asked to configure Allele
    // (DEV-1263). Generated from code; rewritten only when it changed.
    agent_guide::install();

    // OS-abstraction layer. Detected once and installed into the
    // process-wide OnceLock so call sites without an AppState handle
    // (panic hooks, early-error paths) can still reach the platform
    // via platform::global(). AppState construction reads the global
    // via clone_arcs() to obtain its own owned bundle. See
    // ARCHITECTURE.md §3.2 + §4.1.
    platform::Platform::detect().install_global();

    // Hard dependency check: Allele treats git as non-optional. Fail
    // loudly before any window opens if it's missing.
    if !git::git_available() {
        const MSG: &str = "Allele requires git but none was found on PATH.\n\n\
                           Install the Xcode Command Line Tools with:\n\n    xcode-select --install";
        error!("{MSG}");
        hooks::show_fatal_dialog("Allele", MSG);
        std::process::exit(1);
    }

    // One-shot cleanup of `~/.allele/browsers/` — stale per-task Chrome
    // user-data-dirs from an earlier embedding approach. Safe to delete;
    // browser integration now lives entirely in AppleScript against the
    // user's real Chrome.
    if let Some(stale) = paths::legacy_browsers_dir() {
        if stale.exists() {
            let _ = std::fs::remove_dir_all(&stale);
        }
    }

    let application = Application::new().with_assets(crate::assets::Assets);

    // macOS: clicking the dock icon with no window open brings the welcome
    // window back (DEV-1506).
    application.on_reopen(|cx: &mut App| {
        if cx.windows().is_empty() {
            welcome::show(cx);
        }
        cx.activate(true);
    });

    application.run(move |cx: &mut App| {
        // Load bundled fonts so we have a deterministic monospace font
        // regardless of what's installed on the system.
        cx.text_system()
            .add_fonts(vec![
                std::borrow::Cow::Borrowed(
                    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf").as_slice(),
                ),
                std::borrow::Cow::Borrowed(
                    include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf").as_slice(),
                ),
            ])
            .expect("failed to load bundled fonts");

        mac_menu::install_app_menu(cx);

        // Load persisted settings
        let loaded_settings = Settings::load();
        info!(
            "Loaded settings: sidebar_width={}, font_size={}",
            loaded_settings.sidebar_width, loaded_settings.font_size
        );

        // Every project's name by id, and source by name: Allele's list, then
        // each workspace's.
        let mut project_names: HashMap<String, String> = HashMap::new();
        let mut project_sources: HashMap<String, PathBuf> = HashMap::new();
        for p in &loaded_settings.projects {
            project_names.insert(p.id.clone(), p.name.clone());
            project_sources.insert(p.name.clone(), p.source_path.clone());
        }
        for ws in workspace::load_installed().workspaces {
            for entry in &ws.workspace.projects {
                let name = entry.display_name();
                if let Some(id) = &entry.id {
                    project_names
                        .entry(id.clone())
                        .or_insert_with(|| name.clone());
                }
                project_sources
                    .entry(name)
                    .or_insert_with(|| entry.path.clone());
            }
        }

        // DEV-1504: session folders moved from `~/.allele/workspaces/` to
        // `~/.allele/sessions/`. Runs before anything rehydrates or reopens a
        // session, so every consumer below sees only new paths, and before
        // anything can create one, so a new session's folder is never among
        // the abandoned ones (DEV-1631).
        let abandoned_folders = clone::launch::Places::installed()
            .map(|places| {
                clone::launch::settle(&places, &project_names, &mut clone::migrate::in_use_probe())
            })
            .unwrap_or_default();

        // Install the Allele hook receiver and settings file so every
        // claude spawn can route attention signals back into the UI. Failure
        // is non-fatal — the app still runs, it just won't get hook events.
        let hooks_settings_path: Option<PathBuf> = match hooks::install_if_missing() {
            Ok(path) => {
                info!("Installed Allele hooks at {}", path.display());
                Some(path)
            }
            Err(e) => {
                warn!("Failed to install Allele hooks: {e} (attention routing disabled)");
                None
            }
        };

        // Install each agent adapter's on-disk event integration (e.g. the
        // opencode events plugin). Idempotent; failures are logged and
        // swallowed so a broken integration never blocks launch.
        agents::install_integrations();

        // Memory watchdog — monitors RSS and force-quits at 8 GB to
        // prevent runaway leaks from bricking the system.
        memory_watchdog::spawn(cx);

        // Trash the abandoned session folders found above. On a background
        // thread so the UI opens immediately — these are pure filesystem/git
        // operations with no UI interaction, and no session has these folders,
        // so the sidebar is unaffected; the sweep just reclaims disk space.
        let rebuildable = loaded_settings.session_cleanup_paths.clone();
        std::thread::spawn(move || {
            match clone::trash_orphans(&abandoned_folders, &project_sources, &rebuildable) {
                Ok(0) => {}
                Ok(n) => info!("Orphan sweep trashed {n} unreferenced clone(s)"),
                Err(e) => warn!("Orphan sweep failed: {e}"),
            }
        });

        // Log resolved agent paths at startup for diagnostics. Agent
        // detection is owned by the Settings seeder (runs on load).
        for agent in &loaded_settings.agents {
            match &agent.path {
                Some(p) => info!("Agent '{}' at: {p}", agent.id),
                None => warn!("Agent '{}' not found", agent.id),
            }
        }

        // What there is one of per process: the control socket, the remote
        // endpoint, the updater, the app-scope actions (DEV-1506).
        app_services::start(cx, &loaded_settings, hooks_settings_path);

        // Launch reopens the workspaces open at the last quit, each in its
        // own window (DEV-1507); with none, it opens the welcome window (W1).
        if !workspace_ui::closing::reopen_at_launch(cx) {
            welcome::show(cx);
        }
        app_services::get(cx).status_feed.windows_opened();
        startup::window::test_open_from_env(cx);
        welcome::test_bring_in_from_env(cx);
    });
}
