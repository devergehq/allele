//! AppState event-handler methods that react to parsed hook events
//! delivered by src/hooks/mod.rs (which owns the receiver / watcher).
//!
//! Extracted from src/main.rs per docs/RE-DECOMPOSITION-PLAN.md §5 phase 8.
//! See ARCHITECTURE.md §2 for the distinction between this module and
//! src/hooks/mod.rs.

use crate::rich::permissions::PermissionRequest;
use std::path::PathBuf;

use gpui::*;
use tracing::{info, warn};

use crate::alerts::{self, Event};
use crate::app_state::AppState;
use crate::naming::{self, NamingMode, NamingRequest};
use crate::notifications::{waiting_body, Notice, Target, REPLY_READY};
use crate::session::{AttentionContext, PreToolUseContext};
use crate::settings::AgentKind;
use crate::{git, hooks, session};

impl AppState {
    /// Re-associate a hook event whose Claude session id matches no known
    /// session back to the workspace it fired in, by matching the event's
    /// `cwd` against each session's working directory (its clone dir, or the
    /// project source for fallback sessions). On a *unique* match this adopts
    /// the new id as the session's `claude_session_id` — the workspace `id`
    /// stays put — and returns the session's cursor so the caller processes
    /// the event normally.
    ///
    /// Guards against mis-attachment: it only re-keys when exactly one live
    /// session's cwd matches. Zero or multiple matches → `None` (drop).
    /// Whether this window should take `event` (DEV-1506): it holds the
    /// event's session, or — after a `/clear` rotated the id — a session in
    /// the event's working directory. Mirrors the lookup in
    /// [`Self::apply_hook_event`], without changing anything.
    pub(crate) fn claims_hook_event(&self, event: &hooks::HookEvent) -> bool {
        if self.holds_session(&event.session_id) {
            return true;
        }
        let Some(raw_cwd) = event.cwd.as_ref() else {
            return false;
        };
        let target =
            std::fs::canonicalize(raw_cwd).unwrap_or_else(|_| std::path::PathBuf::from(raw_cwd));
        self.projects.iter().any(|p| {
            p.sessions.iter().any(|s| {
                let cwd = s.clone_path.as_deref().unwrap_or(&p.source_path);
                std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf()) == target
            })
        })
    }

    fn rekey_session_by_cwd(
        &mut self,
        event: &hooks::HookEvent,
        cx: &mut Context<Self>,
    ) -> Option<crate::actions::SessionCursor> {
        // No cwd (jq unavailable on the receiver) → nothing to anchor on.
        let raw_cwd = event.cwd.as_ref()?;
        let target =
            std::fs::canonicalize(raw_cwd).unwrap_or_else(|_| std::path::PathBuf::from(raw_cwd));

        // Resolve each session's working directory and compare to the event's.
        let same_dir = |dir: &std::path::Path| -> bool {
            let canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
            canon == target
        };

        let mut matches = self.projects.iter().enumerate().flat_map(|(p_idx, p)| {
            p.sessions.iter().enumerate().filter_map(move |(s_idx, s)| {
                let cwd = s
                    .clone_path
                    .clone()
                    .unwrap_or_else(|| p.source_path.clone());
                if same_dir(&cwd) {
                    Some((p_idx, s_idx))
                } else {
                    None
                }
            })
        });

        let (p_idx, s_idx) = matches.next()?;
        if matches.next().is_some() {
            // Ambiguous — more than one session lives in this cwd. Don't guess.
            warn!(
                "hook-event: cwd {:?} matches multiple sessions; not re-keying {:?}",
                raw_cwd, event.session_id
            );
            return None;
        }

        let session = self.projects.get_mut(p_idx)?.sessions.get_mut(s_idx)?;
        let old_id = session.claude_session_id().to_string();
        tracing::info!(
            "hook-event: re-keying session {} claude id {} -> {} (cwd {:?}, kind {:?})",
            session.id,
            old_id,
            event.session_id,
            raw_cwd,
            event.kind
        );
        session.claude_session_id = Some(event.session_id.clone());
        self.mark_state_dirty();

        // If the re-keyed session is the one on screen, `ensure_rich_view`
        // opens the new conversation's `.jsonl` on the next render.
        let cursor = crate::actions::SessionCursor {
            project_idx: p_idx,
            session_idx: s_idx,
        };
        cx.notify();

        Some(cursor)
    }

    /// Apply a single agent event to the matching session.
    ///
    /// Interpretation is delegated to the session's [`AgentAdapter`]: the raw
    /// native `kind` string is translated into a canonical
    /// [`agents::Lifecycle`] (plus a cache directive), and this method maps
    /// that onto [`SessionStatus`]. The mapping is agent-agnostic — Claude,
    /// opencode, and any future agent share this code path and differ only in
    /// their adapter's `interpret_event`.
    ///
    /// Canonical transitions:
    /// - `Start`         → `Idle`          (session started / context reset)
    /// - `Busy`          → `Running`       (tool ran / user submitted / streaming)
    /// - `AwaitingInput` → `AwaitingInput` (blocked on a permission / idle wait)
    /// - `TurnComplete`  → `ResponseReady` (finished a response turn)
    /// - `End`           → `Idle`          (PTY watcher handles real exit → Done)
    pub(crate) fn apply_hook_event(&mut self, event: hooks::HookEvent, cx: &mut Context<Self>) {
        // Find the matching session by the Claude conversation id currently
        // backing it. This is `id` for sessions that never `/clear`ed, or the
        // rotated id for those that did.
        let matched = self.projects.iter().enumerate().find_map(|(p_idx, p)| {
            p.sessions
                .iter()
                .position(|s| s.claude_session_id() == event.session_id)
                .map(|s_idx| (p_idx, s_idx))
        });

        let (p_idx, s_idx) = match matched {
            Some(cursor) => cursor,
            None => {
                // No session owns this id. The likeliest cause is a `/clear`
                // (or `/compact`): Claude Code rotated to a fresh session id +
                // transcript while staying in the same workspace. Re-associate
                // by cwd — the workspace directory is stable across a rotation
                // — and adopt the new id so status, resume, and the transcript
                // all follow the live conversation. Falls through to a drop if
                // no unique workspace matches (a genuinely stale/foreign event).
                match self.rekey_session_by_cwd(&event, cx) {
                    Some(cursor) => (cursor.project_idx, cursor.session_idx),
                    None => {
                        warn!(
                            "hook-event: no matching session for {:?} kind={:?} cwd={:?}",
                            event.session_id, event.kind, event.cwd
                        );
                        return;
                    }
                }
            }
        };

        // Any event proves this agent process is past its startup dialogs,
        // which is what lets Away trust its `Idle` (DEV-1157).
        self.note_hook_from(
            crate::actions::SessionCursor {
                project_idx: p_idx,
                session_idx: s_idx,
            },
            cx,
        );

        // The catch-up strip's prompt line and change summary follow the
        // displayed session as it works (DEV-1353) — on every event, not only
        // on status transitions, since a tool finishing mid-turn changes files
        // without changing status. Coalesced inside.
        if self.active
            == Some(crate::actions::SessionCursor {
                project_idx: p_idx,
                session_idx: s_idx,
            })
        {
            self.refresh_active_catch_up(cx);
        }

        // Resolve the adapter for this session's agent BEFORE taking a mutable
        // borrow of the session. Sessions with no recorded agent (legacy)
        // default to Claude, preserving prior behaviour.
        let agent_kind = self
            .projects
            .get(p_idx)
            .and_then(|p| p.sessions.get(s_idx))
            .and_then(|s| s.agent_id.as_ref())
            .and_then(|aid| self.user_settings.agents.iter().find(|a| &a.id == aid))
            .map(|a| a.kind)
            .unwrap_or(AgentKind::Claude);
        let adapter = crate::agents::adapter_for(agent_kind);
        let signal = adapter.interpret_event(&event.kind);

        let Some(session) = self
            .projects
            .get_mut(p_idx)
            .and_then(|p| p.sessions.get_mut(s_idx))
        else {
            return;
        };

        let prior = session.status;
        let now = std::time::SystemTime::now();
        session.last_active = now;

        use crate::agents::{CacheOp, Lifecycle};
        use session::SessionStatus;

        // --- Auto-naming: trigger on any event while label is a placeholder ---
        // Fires on the first event (usually session start) to start polling
        // for the .prompt file. If that attempt times out (user hadn't typed
        // yet), a retry fires on the user-prompt-submit event when the .prompt
        // file is guaranteed to exist. Placeholder prefixes cover every
        // built-in agent's default label plus the bare shell.
        let is_placeholder = session.label.starts_with("Claude ")
            || session.label.starts_with("opencode ")
            || session.label.starts_with("Shell ");
        // Fire exactly once per session. `auto_naming_fired` guards against
        // spawning a second task while the first is still polling for the
        // prompt file. It is reset back to `false` only if that task times out
        // waiting for the prompt (see `trigger_auto_naming`), which lets a
        // later event retry — without ever running two naming tasks at once.
        // (An unconditional retry on `user_prompt_submit` used to live here and
        // caused a duplicate naming task — and a second modal with different
        // suggestions — on every session.)
        //
        // `branch_locked` rides along so the naming task knows whether the user
        // pinned the branch — it still suggests a label but must not rename.
        let auto_name_data = if is_placeholder && !session.auto_naming_fired {
            session.auto_naming_fired = true;
            info!(
                "auto-naming: triggered for {} label={:?} on {:?}",
                session.id, session.label, event.kind
            );
            Some((
                session.id.clone(),
                session.clone_path.clone(),
                session.branch_locked,
            ))
        } else {
            None
        };

        session.note_tool_event(&event.kind, event.payload.as_ref());

        // Apply the adapter's tool-context cache directive. Claude caches on
        // PreToolUse (to enrich a later Notification that lacks the tool name)
        // and clears on PostToolUse; opencode carries the tool inline so it
        // always leaves the cache untouched.
        match signal.cache_op {
            CacheOp::Set => {
                if let Some(ref payload) = event.payload {
                    if let Some(ref name) = payload.tool_name {
                        session.last_pre_tool_use = Some(PreToolUseContext {
                            tool_name: name.clone(),
                            tool_input: payload.tool_input.clone(),
                        });
                    }
                }
            }
            CacheOp::Clear => {
                session.last_pre_tool_use = None;
            }
            CacheOp::Leave => {}
        }

        // Populate attention context whenever we enter AwaitingInput. Prefer
        // tool details carried inline on the event (opencode); otherwise fall
        // back to the cached PreToolUse context (Claude, whose Notification
        // hook doesn't carry the tool name itself).
        if signal.lifecycle == Lifecycle::AwaitingInput {
            let message = event.payload.as_ref().and_then(|p| p.message.clone());
            let inline_tool = event.payload.as_ref().and_then(|p| p.tool_name.clone());

            let menu = crate::terminal::question_menu::menu;
            let (tool_name, tool_summary, request, menu) = if let Some(name) = inline_tool {
                let input = event.payload.as_ref().and_then(|p| p.tool_input.as_ref());
                let summary = summarise_tool_input(&name, input);
                let request = input.map(|i| PermissionRequest::from_tool(&name, i));
                let menu = input.and_then(|i| menu(&name, i));
                (Some(name), summary, request, menu)
            } else if let Some(ctx) = session.last_pre_tool_use.take() {
                let summary = summarise_tool_input(&ctx.tool_name, ctx.tool_input.as_ref());
                let request = ctx
                    .tool_input
                    .as_ref()
                    .map(|i| PermissionRequest::from_tool(&ctx.tool_name, i));
                let input = ctx.tool_input.as_ref();
                let menu = input.and_then(|i| menu(&ctx.tool_name, i));
                (Some(ctx.tool_name), summary, request, menu)
            } else {
                (None, None, None, None)
            };

            // Classify here, not at render time: `last_pre_tool_use.take()`
            // above has already consumed the cached tool name, so this is the
            // last point at which the kind can be determined (DEV-788).
            let kind = session::classify_attention(tool_name.as_deref(), message.as_deref());

            session.attention_context = Some(AttentionContext {
                kind,
                tool_name,
                tool_input_summary: tool_summary,
                message,
                request,
                menu,
                prompt_id: session::next_prompt_id(),
            });
        }

        // Clear attention context on any real transition OUT of AwaitingInput
        // (an Ignore event isn't a transition, and re-entering AwaitingInput
        // keeps the freshly-set context above).
        if prior == SessionStatus::AwaitingInput
            && !matches!(
                signal.lifecycle,
                Lifecycle::AwaitingInput | Lifecycle::Ignore
            )
        {
            session.attention_context = None;
        }

        // A session reopened mid-task stays "interrupted by quit" until it
        // works again: a prompt, a tool, a finished turn (DEV-1449). Not on
        // Start or End — `claude --resume` fires SessionEnd then SessionStart
        // as it comes back, and that is the session returning, not you
        // picking it up. Not on a notification either: the idle nudge means
        // it is still waiting.
        if matches!(signal.lifecycle, Lifecycle::Busy | Lifecycle::TurnComplete) {
            session.interrupted_by_quit = None;
            session.finished_before_quit = false;
        }
        // Likewise a session reopened finished (★) is still finished as it
        // comes back: the SessionEnd and SessionStart that `claude --resume`
        // fires mean ResponseReady, and arrive quietly — that turn finished
        // before the quit, so it gets no second sound or notification. Start
        // is the last of the pair; from then on (a `/clear`, say) the
        // session is an ordinary one.
        let back_finished = session.finished_before_quit
            && matches!(signal.lifecycle, Lifecycle::Start | Lifecycle::End);
        if matches!(signal.lifecycle, Lifecycle::Start) {
            session.finished_before_quit = false;
            // Its agent is up: a session interrupted by the quit can now be
            // prompted to carry on (DEV-1499).
            if let Some(i) = session.interrupted_by_quit.as_mut() {
                i.agent_up = true;
            }
        }

        let new_status = match signal.lifecycle {
            _ if back_finished => Some(SessionStatus::ResponseReady),
            Lifecycle::Start => Some(SessionStatus::Idle),
            Lifecycle::Busy => Some(SessionStatus::Running),
            Lifecycle::AwaitingInput => Some(SessionStatus::AwaitingInput),
            Lifecycle::TurnComplete => Some(SessionStatus::ResponseReady),
            // Real process exits are caught by the PTY watcher (→ Done); an
            // End signal (e.g. /clear) just means the context was reset and
            // the session is alive and waiting for new input.
            Lifecycle::End => Some(SessionStatus::Idle),
            Lifecycle::Ignore => None,
        };

        let Some(new_status) = new_status else {
            // No status change, but still trigger auto-naming if applicable.
            if let Some((session_id, clone_path, branch_locked)) = auto_name_data {
                info!("auto-naming: trigger fired for session {session_id}");
                self.trigger_auto_naming(session_id, clone_path, branch_locked, cx);
            }
            return;
        };
        let idle_nudge_on_finished_turn = absorbs_idle_nudge(
            prior,
            new_status,
            session.attention_context.as_ref().map(|c| c.kind),
        );

        if new_status == prior || idle_nudge_on_finished_turn {
            if idle_nudge_on_finished_turn {
                // Undo the context written above: the session is staying
                // ResponseReady, and a stale attention context would make the
                // attention bar list a session that is not in AwaitingInput.
                session.attention_context = None;
            }
            // It can wait for something else now, under the same status.
            if new_status == SessionStatus::AwaitingInput && !idle_nudge_on_finished_turn {
                let cursor = crate::actions::SessionCursor {
                    project_idx: p_idx,
                    session_idx: s_idx,
                };
                self.sync_permission_card(cursor, cx);
            }
            // No status transition, but still trigger auto-naming if applicable.
            if let Some((session_id, clone_path, branch_locked)) = auto_name_data {
                info!("auto-naming: trigger fired for session {session_id}");
                self.trigger_auto_naming(session_id, clone_path, branch_locked, cx);
            }
            return;
        }

        session.set_status(new_status);

        // Capture the label for notifications BEFORE we drop the borrow.
        let session_label = session.label.clone();
        let target = Target::Session {
            id: session.id.clone(),
            workspace: self.workspace.as_ref().map(|w| w.file.clone()),
        };
        let waiting_body = session.attention_context.as_ref().map(waiting_body);
        let attention_kind = session.attention_context.as_ref().map(|c| c.kind);
        let dispatched = session.origin.is_dispatched();
        let alerted_id = session.id.clone();
        let (project_id, project_name) = self
            .projects
            .get(p_idx)
            .map(|p| (p.id.clone(), p.name.clone()))
            .unwrap_or_default();

        // Persist the updated status.
        self.mark_state_dirty();

        // Fire sound + notification affordances — ONLY on transitions INTO
        // an attention state, never on transitions out of one. Not for a ★
        // coming back after a relaunch (DEV-1449): nothing new happened.
        // Which of them, `alerts` decides (DEV-1817).
        if let Some(event) = Event::entering(new_status, attention_kind).filter(|_| !back_finished)
        {
            let response = alerts::respond(
                &self.alert_settings_for(&project_id),
                event,
                dispatched,
                self.is_looking_at(&alerted_id),
            );
            if let Some(sound) = &response.sound {
                self.platform.shell.play_sound(sound);
            }
            if response.notify {
                let body = match event {
                    Event::ReplyReady => REPLY_READY.to_string(),
                    Event::NeedsAnswer | Event::Waiting => {
                        waiting_body.unwrap_or_else(|| "Waiting for you".to_string())
                    }
                };
                Notice::session(&session_label, &project_name, body, target)
                    .post(&*self.platform.notifier);
            }
        }

        cx.notify();

        let cursor = crate::actions::SessionCursor {
            project_idx: p_idx,
            session_idx: s_idx,
        };
        self.sync_permission_card(cursor, cx);

        // Trigger auto-naming after all borrows are released.
        if let Some((session_id, clone_path, branch_locked)) = auto_name_data {
            info!("auto-naming: trigger fired for session {session_id}");
            self.trigger_auto_naming(session_id, clone_path, branch_locked, cx);
        }

        // Keep the changes panel live: tool activity in the displayed
        // session likely touched the working tree. The refresh runs on the
        // background executor and newer generations supersede older ones,
        // so firing per-event is safe.
        // Refresh when a tool completed (Claude PostToolUse) or the turn
        // finished (any agent's TurnComplete → ResponseReady) — both imply the
        // working tree may have changed. `new_status` is set by this point.
        // Not gated on the panel being open: the Claude terminal's path chips
        // read the same data (DEV-1262). Same-directory refreshes coalesce to
        // one `git status` in flight, so a burst of tool calls costs one.
        if self.active == Some(cursor)
            && !back_finished
            && (event.kind == "post_tool_use" || new_status == SessionStatus::ResponseReady)
        {
            self.refresh_changes(cx);
        }
    }

    /// Show the Allow / Reject card in the conversation on screen while its
    /// session is blocked on a permission prompt, and only then. A question
    /// menu and a plan are in the side panel's "Needs you" (DEV-1991).
    pub(crate) fn sync_permission_card(
        &mut self,
        cursor: crate::actions::SessionCursor,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.rich_view_at(cursor) else {
            return;
        };
        let session = self
            .projects
            .get(cursor.project_idx)
            .and_then(|p| p.sessions.get(cursor.session_idx));
        let prompt = session.and_then(|s| s.permission_prompt());
        // The tool's input is gone from the session by now, so the risk is the
        // one assessed when the prompt came (DEV-2257).
        let card = prompt.map(|ctx| {
            let request = ctx.request.clone().or_else(|| {
                let tool = ctx.tool_name.as_deref()?;
                Some(PermissionRequest::from_tool(tool, &serde_json::Value::Null))
            });
            (request, ctx.tool_input_summary.clone())
        });
        view.update(cx, |rv, cx| match card {
            Some((request, summary)) => rv.push_permission_request(request, summary, cx),
            None => rv.clear_permission_request(cx),
        });
    }

    /// Spawn a background task that reads the first prompt, generates a branch
    /// name (via LLM or keyword extraction), renames the branch, and updates
    /// the session label.
    pub(crate) fn trigger_auto_naming(
        &self,
        session_id: String,
        clone_path: Option<PathBuf>,
        branch_locked: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(events_dir) = hooks::events_dir() else {
            return;
        };

        // Snapshot the naming config and resolve the agent kind + binary for this session.
        let naming_config = self.user_settings.naming.clone();
        let agent_kind = self
            .projects
            .iter()
            .flat_map(|p| &p.sessions)
            .find(|s| s.id == session_id)
            .and_then(|s| s.agent_id.as_ref())
            .and_then(|aid| self.user_settings.agents.iter().find(|a| &a.id == aid))
            .map(|a| a.kind)
            .unwrap_or(AgentKind::Claude);
        let agent_binary = crate::agents::detect_path(agent_kind)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();

        cx.spawn(async move |this, cx| {
            // All blocking work (file polling, LLM subprocess, git rename)
            // runs on the background executor so the UI thread stays free.
            let result = cx
                .background_executor()
                .spawn(async move {
                    // Poll for the .prompt file (written by the hook receiver on first
                    // UserPromptSubmit). 120 attempts × 2s = 4 minutes.
                    let prompt_path = events_dir.join(format!("{session_id}.prompt"));
                    let mut prompt_text = None;
                    for attempt in 0..120 {
                        if let Ok(text) = std::fs::read_to_string(&prompt_path) {
                            if !text.trim().is_empty() {
                                prompt_text = Some(text);
                                break;
                            }
                        }
                        std::thread::sleep(std::time::Duration::from_millis(2000));
                        if attempt == 0 {
                            info!("auto-naming: waiting for prompt file for {session_id}");
                        }
                    }

                    let Some(prompt) = prompt_text else {
                        warn!("auto-naming: no prompt file found after 4min for {session_id}");
                        return NamingOutcome::TimedOut { session_id };
                    };
                    info!(
                        "auto-naming: prompt file read for {session_id} ({} chars)",
                        prompt.len()
                    );

                    let short_id: String = session_id.chars().take(8).collect();
                    let mode = naming_config.mode;

                    let suggestions_count = match mode {
                        NamingMode::Interactive => 3,
                        _ => 1,
                    };

                    // Attempt LLM naming (Auto or Interactive modes).
                    let naming_result =
                        if mode != NamingMode::Legacy && !agent_binary.is_empty() {
                            let request = NamingRequest {
                                prompt_text: &prompt,
                                agent_kind,
                                agent_binary: &agent_binary,
                                short_id: &short_id,
                                suggestions_count,
                            };
                            match naming::generate(&naming_config, &request) {
                                Ok(result) => Some(result),
                                Err(reason) => {
                                    warn!("auto-naming: LLM naming failed ({reason}), falling back to keyword extraction");
                                    None
                                }
                            }
                        } else {
                            None
                        };

                    // Determine final branch name and label.
                    let (branch_name, display_label, suggestions) =
                        if let Some(result) = naming_result {
                            (
                                result.branch_name,
                                result.display_label,
                                Some(result.suggestions),
                            )
                        } else {
                            // Fallback: keyword extraction (legacy mode or LLM failure).
                            let slug_raw = git::extract_slug_from_prompt(&prompt, 4);
                            if slug_raw.is_empty() {
                                warn!("auto-naming: empty slug from keyword extraction");
                                return NamingOutcome::Skip;
                            }
                            let slug = git::slugify(&slug_raw, 50);
                            if slug.is_empty() {
                                return NamingOutcome::Skip;
                            }
                            let branch = naming::branch_name_from_slug(&slug, &short_id);
                            let label = naming::slug_to_label(&slug);
                            (branch, label, None)
                        };

                    info!(
                        "auto-naming: generated branch_name={branch_name:?} for {session_id}"
                    );

                    // Rename git branch (also blocking I/O). Skipped when the
                    // user pinned a specific branch — only the label is suggested.
                    if !branch_locked && (mode != NamingMode::Interactive || suggestions.is_none()) {
                        if let Some(ref cp) = clone_path {
                            if let Err(e) =
                                git::rename_session_branch(cp, &session_id, &branch_name)
                            {
                                warn!("auto-naming: branch rename failed: {e}");
                            }
                        }
                    }

                    NamingOutcome::Named {
                        session_id,
                        mode,
                        branch_name,
                        display_label,
                        suggestions,
                    }
                })
                .await;

            // Back on the foreground — apply results to UI state.
            let (session_id, mode, branch_name, display_label, suggestions) = match result {
                NamingOutcome::Named {
                    session_id,
                    mode,
                    branch_name,
                    display_label,
                    suggestions,
                } => (session_id, mode, branch_name, display_label, suggestions),
                NamingOutcome::TimedOut { session_id } => {
                    // No task is in flight now — reset the guard so a later
                    // event can retry naming for this session.
                    let _ = this.update(cx, |this: &mut AppState, _cx| {
                        for project in &mut this.projects {
                            for session in &mut project.sessions {
                                if session.id == session_id {
                                    session.auto_naming_fired = false;
                                    break;
                                }
                            }
                        }
                    });
                    return;
                }
                NamingOutcome::Skip => return,
            };

            // In Interactive mode, hand off to the main thread to show the
            // selection modal. The branch rename happens after user picks.
            if mode == NamingMode::Interactive {
                if let Some(suggestions) = suggestions {
                    let _ = this.update(cx, |this: &mut AppState, cx| {
                        for project in &mut this.projects {
                            for session in &mut project.sessions {
                                if session.id == session_id {
                                    session.naming_suggestions = Some(suggestions.clone());
                                    break;
                                }
                            }
                        }
                        cx.notify();
                    });
                    return;
                }
            }

            // Auto mode (or fallback): update label immediately.
            let _ = this.update(cx, |this: &mut AppState, cx| {
                for project in &mut this.projects {
                    for session in &mut project.sessions {
                        if session.id == session_id {
                            info!(
                                "auto-naming: label updated {:?} -> {:?} for {session_id}",
                                session.label, display_label
                            );
                            session.label = display_label.clone();
                            // Keep the real branch when the user pinned one —
                            // only adopt the generated branch name if we renamed.
                            if !branch_locked {
                                session.branch_name = Some(branch_name.clone());
                            }
                            break;
                        }
                    }
                }
                this.mark_state_dirty();
                cx.notify();
            });
        })
        .detach();
    }
}

/// Outcome of the background auto-naming task, interpreted on the foreground.
enum NamingOutcome {
    /// The prompt file never appeared within the poll window. No naming task is
    /// in flight anymore, so `auto_naming_fired` is reset to allow a retry.
    TimedOut { session_id: String },
    /// Naming completed and produced a result to apply.
    Named {
        session_id: String,
        mode: NamingMode,
        branch_name: String,
        display_label: String,
        suggestions: Option<Vec<String>>,
    },
    /// Naming produced nothing usable (genuine failure); retrying won't help.
    Skip,
}

fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.rsplit('/').take(2).collect();
    if parts.len() == 2 {
        format!("{}/{}", parts[1], parts[0])
    } else {
        parts.first().unwrap_or(&"?").to_string()
    }
}

/// Extract a human-readable summary from a tool's input JSON.
/// Returns `None` if no meaningful summary can be derived.
fn summarise_tool_input(tool_name: &str, input: Option<&serde_json::Value>) -> Option<String> {
    let obj = input?.as_object()?;

    let raw = match tool_name {
        "Bash" => obj
            .get("description")
            .and_then(|v| v.as_str())
            .map(String::from)
            .or_else(|| {
                obj.get("command")
                    .and_then(|v| v.as_str())
                    .map(String::from)
            }),
        "Read" => obj
            .get("file_path")
            .and_then(|v| v.as_str())
            .map(short_path),
        "Edit" => obj
            .get("file_path")
            .and_then(|v| v.as_str())
            .map(short_path),
        "Write" => obj
            .get("file_path")
            .and_then(|v| v.as_str())
            .map(short_path),
        _ => {
            // MCP tools and others — try description, then first string field
            obj.get("description")
                .and_then(|v| v.as_str())
                .map(String::from)
                .or_else(|| obj.values().find_map(|v| v.as_str()).map(String::from))
        }
    }?;

    if raw.len() > 80 {
        Some(format!(
            "{}…",
            crate::rich::truncate_to_char_boundary(&raw, 77)
        ))
    } else {
        Some(raw)
    }
}

/// Whether this transition is the sixty-second idle nudge landing on a session
/// that has already finished its turn — in which case it is absorbed and the
/// session keeps `ResponseReady` (DEV-788).
///
/// Claude Code fires `Notification` about a minute after `Stop` when the user
/// has not replied. Taking it at face value repainted every cleanly-finished
/// session from "ready to review" (mauve star) to "needs input" (peach
/// triangle) one minute later, which is most of what made twenty-odd waiting
/// sessions impossible to triage: the status that said *nothing is wrong, look
/// when you can* was overwritten by the one reserved for *an agent is stuck*.
///
/// `ResponseReady` is both accurate and strictly more informative here, so it
/// stands. This is the guard the rule documented at `hooks/mod.rs` always
/// claimed existed for the other direction, and never did.
///
/// A *blocking* notification is never absorbed: a permission prompt arriving
/// on a finished session is real news. Only an `Idle` kind is dropped, and a
/// notification with no attention context at all is treated as blocking,
/// because under-warning about a stuck agent is the worse error.
fn absorbs_idle_nudge(
    prior: session::SessionStatus,
    new_status: session::SessionStatus,
    kind: Option<session::AttentionKind>,
) -> bool {
    new_status == session::SessionStatus::AwaitingInput
        && prior == session::SessionStatus::ResponseReady
        && kind.map(|k| !k.is_blocking()).unwrap_or(false)
}

#[cfg(test)]
mod attention_tests {
    use super::absorbs_idle_nudge;
    use crate::session::{AttentionKind, SessionStatus};

    #[test]
    fn idle_nudge_after_a_finished_turn_is_absorbed() {
        // The headline case: `stop` -> ResponseReady, then 60s later the idle
        // Notification. The star must survive it.
        assert!(absorbs_idle_nudge(
            SessionStatus::ResponseReady,
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Idle),
        ));
    }

    #[test]
    fn a_permission_prompt_still_wins_over_response_ready() {
        // A finished session that then blocks on a permission is real news and
        // must escalate.
        assert!(!absorbs_idle_nudge(
            SessionStatus::ResponseReady,
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Permission),
        ));
        assert!(!absorbs_idle_nudge(
            SessionStatus::ResponseReady,
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Question),
        ));
    }

    #[test]
    fn missing_context_is_treated_as_blocking() {
        assert!(!absorbs_idle_nudge(
            SessionStatus::ResponseReady,
            SessionStatus::AwaitingInput,
            None,
        ));
    }

    #[test]
    fn an_idle_nudge_on_a_running_session_is_not_absorbed() {
        // Only ResponseReady is protected. A session mid-turn that goes quiet
        // genuinely is waiting for input and should say so.
        for prior in [
            SessionStatus::Running,
            SessionStatus::Idle,
            SessionStatus::AwaitingInput,
        ] {
            assert!(
                !absorbs_idle_nudge(
                    prior,
                    SessionStatus::AwaitingInput,
                    Some(AttentionKind::Idle)
                ),
                "{prior:?}"
            );
        }
    }

    #[test]
    fn non_attention_transitions_are_untouched() {
        assert!(!absorbs_idle_nudge(
            SessionStatus::ResponseReady,
            SessionStatus::Running,
            Some(AttentionKind::Idle),
        ));
    }
}

#[cfg(test)]
mod permission_card_tests {
    use crate::actions::SessionCursor;
    use crate::app_state::fixture::Fixture;
    use crate::hooks::{HookEvent, HookPayload};
    use crate::project::Project;
    use crate::session::{Orchestration, Session, SessionStatus};
    use gpui::TestAppContext;
    use serde_json::json;
    use std::time::{Duration, SystemTime};

    const AT: SessionCursor = SessionCursor {
        project_idx: 0,
        session_idx: 0,
    };

    /// A conversation on screen whose session runs `tool`, then notifies
    /// with `message`. Says whether the card shows, before and after an Allow,
    /// and the status Allow left it in.
    fn asked(
        fx: &Fixture,
        tool: Option<&str>,
        message: &str,
        cx: &mut TestAppContext,
    ) -> (bool, bool, SessionStatus) {
        let event = |kind: &str, tool: Option<&str>, message: Option<&str>| HookEvent {
            session_id: "a".into(),
            kind: kind.into(),
            cwd: None,
            payload: Some(HookPayload {
                message: message.map(str::to_string),
                tool_name: tool.map(str::to_string),
                tool_input: tool.map(|_| {
                    json!({"command": "ls", "plan": "Bake", "questions": [{"question": "Which?",
                        "options": [{"label": "Rye"}, {"label": "Wheat"}]}]})
                }),
                by_subagent: false,
                context_window: None,
            }),
        };
        fx.update(cx, |state, _w, cx| {
            if tool.is_some() {
                state.apply_hook_event(event("pre_tool_use", tool, None), cx);
            }
            state.apply_hook_event(event("notification", None, Some(message)), cx);
            let view = state.rich_view_at(AT).unwrap();
            let before = view.read(cx).shows_permission_card();
            assert_eq!(
                state.projects[0].sessions[0].status,
                SessionStatus::AwaitingInput
            );
            state.answer_permission(AT, true, cx);
            let after = view.read(cx).shows_permission_card();
            (before, after, state.projects[0].sessions[0].status)
        })
    }

    fn on_screen(cx: &mut TestAppContext) -> Fixture {
        // The transcript is read on a real thread, which may answer at any time.
        cx.executor().allow_parking();
        let mut project = Project::new("alpha".into(), "/nowhere/alpha".into());
        let (now, age) = (SystemTime::now(), Duration::ZERO);
        let whole = Orchestration::Full;
        let session =
            Session::suspended_from_persisted("a".into(), "a".into(), now, now, age, None, whole);
        project.sessions = vec![session];
        let fx = Fixture::with_projects(vec![project], cx);
        fx.update(cx, |state, _w, cx| {
            state.active = Some(AT);
            state.projects[0].sessions[0].status = SessionStatus::Running;
            state.ensure_rich_view(cx).unwrap();
        });
        fx
    }

    const NEEDS: &str = "Claude needs your permission";

    #[gpui::test]
    fn a_question_or_a_plan_is_never_offered_or_sent_allow(cx: &mut TestAppContext) {
        for tool in ["AskUserQuestion", "ExitPlanMode"] {
            let fx = on_screen(cx);
            let still = SessionStatus::AwaitingInput;
            assert_eq!(
                asked(&fx, Some(tool), NEEDS, cx),
                (false, false, still),
                "{tool}"
            );
        }
    }

    #[gpui::test]
    fn a_permission_prompt_still_is(cx: &mut TestAppContext) {
        let fx = on_screen(cx);
        let (before, after, status) = asked(&fx, Some("Bash"), NEEDS, cx);
        assert!(before);
        assert_eq!(status, SessionStatus::Running, "Allow was taken");
        assert!(!after, "the card goes with the answer (DEV-2255)");
        let (again, _, _) = asked(&fx, Some("Bash"), NEEDS, cx);
        assert!(again, "the next prompt has a card of its own");
    }

    #[gpui::test]
    fn the_card_shows_the_risk_of_the_whole_command(cx: &mut TestAppContext) {
        let fx = on_screen(cx);
        let event = |kind: &str, payload| HookEvent {
            session_id: "a".into(),
            kind: kind.into(),
            cwd: None,
            payload: Some(payload),
        };
        let tool = HookPayload {
            message: None,
            tool_name: Some("Bash".into()),
            tool_input: Some(json!({"command": "rm -rf build/", "description": "Tidy up"})),
            by_subagent: false,
            context_window: None,
        };
        let asks = HookPayload {
            message: Some(NEEDS.into()),
            tool_name: None,
            tool_input: None,
            by_subagent: false,
            context_window: None,
        };
        fx.update(cx, |state, _w, cx| {
            state.apply_hook_event(event("pre_tool_use", tool), cx);
            state.apply_hook_event(event("notification", asks), cx);
            let view = state.rich_view_at(AT).unwrap();
            let request = view.read(cx).carded_request().unwrap();
            assert_eq!(request.risk, crate::rich::permissions::RiskLevel::High);
            assert_eq!(request.target.as_deref(), Some("rm -rf build/"));
        });
    }

    /// Claude Code fires no hook after a denial, so nothing later would take
    /// the card away (DEV-2255).
    #[gpui::test]
    fn the_card_goes_with_a_reject(cx: &mut TestAppContext) {
        let fx = on_screen(cx);
        fx.update(cx, |state, _w, cx| {
            let session = &mut state.projects[0].sessions[0];
            session.status = SessionStatus::AwaitingInput;
            session.attention_context = Some(crate::session::AttentionContext {
                kind: crate::session::AttentionKind::Permission,
                tool_name: Some("Bash".into()),
                tool_input_summary: None,
                message: None,
                request: None,
                menu: None,
                prompt_id: crate::session::next_prompt_id(),
            });
            state.sync_permission_card(AT, cx);
            let view = state.rich_view_at(AT).unwrap();
            assert!(view.read(cx).shows_permission_card());
            state.answer_permission(AT, false, cx);
            assert!(!view.read(cx).shows_permission_card());
        });
    }

    /// The conversation is only drawn once you look at the session, which is
    /// after the prompt came (DEV-2258).
    #[gpui::test]
    fn a_session_that_already_waits_shows_its_card_when_opened(cx: &mut TestAppContext) {
        use crate::session::AttentionKind::{Permission, Question};
        for (kind, shows) in [(Permission, true), (Question, false)] {
            let fx = on_screen(cx);
            fx.update(cx, |state, _w, cx| {
                state.rich.view = None;
                state.rich.shows = None;
                let session = &mut state.projects[0].sessions[0];
                session.status = SessionStatus::AwaitingInput;
                session.attention_context = Some(crate::session::AttentionContext {
                    kind,
                    tool_name: Some("Bash".into()),
                    tool_input_summary: None,
                    message: None,
                    request: None,
                    menu: None,
                    prompt_id: crate::session::next_prompt_id(),
                });
                let view = state.ensure_rich_view(cx).unwrap();
                assert_eq!(view.read(cx).shows_permission_card(), shows, "{kind:?}");
            });
        }
    }

    /// The status stays the same, so nothing else would take the card away.
    #[gpui::test]
    fn the_card_goes_when_the_same_wait_is_for_something_else(cx: &mut TestAppContext) {
        let fx = on_screen(cx);
        fx.update(cx, |state, _w, cx| {
            let view = state.rich_view_at(AT).unwrap();
            view.update(cx, |v, cx| v.push_permission_request(None, None, cx));
            state.projects[0].sessions[0].status = SessionStatus::AwaitingInput;
        });
        let idle = "Claude is waiting for your input";
        let still = SessionStatus::AwaitingInput;
        assert_eq!(asked(&fx, None, idle, cx), (false, false, still));
    }
}
