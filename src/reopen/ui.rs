//! Reopening wired into `AppState`: the queue driver, the quit record, and
//! the notices drawn at the top of the main area (DEV-1449, drawings L1–L3).

use std::time::{Instant, SystemTime};

use gpui::*;

use super::carry_on::{self, CarryOn, Qualifies};
use super::{
    counts_as_running, ordinal, start_order, was_mid_task, Batch, Guard, InterruptedByQuit,
    LaunchPlan, Queue, ReopenRecord, RowState, GUARD_WINDOW,
};
use crate::actions::{ResumeMode, SessionCursor};
use crate::app_state::AppState;
use crate::icon::{icon, name as icons};
use crate::session::SessionStatus;
use crate::theme::theme;

/// How often the driver looks again while a reopen is under way. Hook events
/// repaint as well; this covers the start timeout and a quiet machine.
const DRIVE_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// Reopen state for this run.
pub(crate) struct ReopenState {
    /// The tick as last left; `None` until the banner is answered once.
    tick: Option<bool>,
    /// What an orderly quit asks the next launch to reopen. Set only on the
    /// way out.
    quit: Option<Batch>,
    /// On disk from just before the first session starts until a minute
    /// after the last one is back.
    guard: Option<Guard>,
    /// The batch being reopened now.
    batch: Batch,
    queue: Option<Queue>,
    /// Started in the foreground: the session you were looking at at quit.
    first: Option<String>,
    /// Allele went down while reopening this batch last time.
    guarded: Option<Batch>,
    /// A repaint loop is running for the driver.
    ticking: bool,
    /// The launch's first save has been asked for.
    launched: bool,
    /// The last run left a quit record or a guard on disk, which must not
    /// outlive this launch's first moments.
    stale_on_disk: bool,
    /// The ⌘Q banner's "carry on" tick, if touched this run (DEV-1499).
    /// `None` reads as the setting.
    carry_on_tick: Option<bool>,
    /// Whether the batch being reopened carries on is still to be decided,
    /// from what its quit recorded, once the settings can be read.
    carry_on_undecided: Option<Option<bool>>,
    /// The interrupted sessions being prompted to carry on (DEV-1499).
    carry_on: Option<CarryOn>,
    /// When this run last sent a carry-on prompt; on disk until
    /// [`carry_on::CRASH_WINDOW`] later (DEV-1501).
    carried_on_at: Option<SystemTime>,
    /// The last run went down soon after carrying sessions on, so this
    /// launch does not carry any on (DEV-1501).
    crash_loop: bool,
    /// Tests only: the queue treats each resume as started (the session goes
    /// Running) without spawning a PTY, so a real launch's order can be
    /// driven end to end.
    #[cfg(test)]
    fake_resume: bool,
    /// Tests only: each carry-on prompt sent, and how it was answered.
    #[cfg(test)]
    carry_on_sent: Vec<String>,
    #[cfg(test)]
    carry_on_answers: Vec<(String, crate::dispatch::protocol::Response)>,
}

impl Default for ReopenState {
    fn default() -> Self {
        Self {
            tick: None,
            quit: None,
            guard: None,
            batch: Batch::default(),
            queue: None,
            first: None,
            guarded: None,
            ticking: false,
            // Tests start from a fresh state with nothing on disk to clear.
            launched: true,
            stale_on_disk: false,
            carry_on_tick: None,
            carry_on_undecided: None,
            carry_on: None,
            carried_on_at: None,
            crash_loop: false,
            #[cfg(test)]
            fake_resume: false,
            #[cfg(test)]
            carry_on_sent: Vec::new(),
            #[cfg(test)]
            carry_on_answers: Vec::new(),
        }
    }
}

impl ReopenState {
    /// The state a launch starts in, from what the last run left.
    ///
    /// `active` is the session that was selected at quit, which starts first.
    pub(crate) fn from_launch(
        record: Option<&ReopenRecord>,
        plan: LaunchPlan,
        active: Option<&str>,
    ) -> Self {
        let mut state = Self {
            tick: record.and_then(|r| r.tick),
            launched: false,
            stale_on_disk: record.is_some_and(|r| {
                r.quit.is_some() || r.guard.is_some() || r.carried_on_at.is_some()
            }),
            crash_loop: carry_on::crash_loop_suspected(record),
            ..Self::default()
        };
        match plan {
            LaunchPlan::Nothing => {}
            LaunchPlan::Reopen(batch) => state.load(batch, active),
            LaunchPlan::Guarded(batch) => state.guarded = Some(batch),
        }
        state
    }

    fn load(&mut self, batch: Batch, active: Option<&str>) {
        let order = start_order(&batch, active);
        self.first = active
            .filter(|a| order.first().map(String::as_str) == Some(*a))
            .map(str::to_string);
        self.queue = Some(Queue::new(order));
        self.carry_on_undecided = Some(batch.carry_on);
        self.batch = batch;
        // A fresh reopen writes a fresh guard.
        self.guard = None;
    }

    /// The tick's state: the last choice, or ticked.
    pub(crate) fn tick(&self) -> bool {
        self.tick.unwrap_or(true)
    }

    /// What goes into `state.json`.
    pub(crate) fn record(&self) -> ReopenRecord {
        ReopenRecord {
            tick: self.tick,
            quit: self.quit.clone(),
            guard: self.guard.clone(),
            carried_on_at: self.carried_on_at,
        }
    }

    /// A launch is reopening sessions or offering to.
    pub(crate) fn is_reopening(&self) -> bool {
        self.queue.is_some()
    }

    /// How a session's sidebar row reads while it is being reopened.
    pub(crate) fn row(&self, id: &str) -> Option<RowState> {
        self.queue.as_ref().and_then(|q| q.row(id))
    }

    /// Reopened mid-task and still to be prompted to carry on: its row reads
    /// "continuing after restart", not "waiting for you" (DEV-1499).
    pub(crate) fn is_carrying_on(&self, id: &str) -> bool {
        self.carry_on.as_ref().is_some_and(|c| c.is_pending(id))
    }

    /// The driver still has work: sessions to start or prompts to send.
    fn needs_driving(&self) -> bool {
        self.queue.is_some() || self.carry_on.is_some()
    }
}

/// Mid-turn at an orderly quit: working, or stopped on a real prompt. A ⚠
/// that is only Claude's idle nudge ("waiting for your input") was not in a
/// turn, so it comes back plain idle. No context reads as blocking, as the
/// attention bar does.
fn mid_turn(s: &crate::session::Session) -> bool {
    match s.status {
        SessionStatus::AwaitingInput => s
            .attention_context
            .as_ref()
            .map(|c| c.kind.is_blocking())
            .unwrap_or(true),
        status => was_mid_task(status),
    }
}

impl AppState {
    pub(crate) fn cursor_for_session_id(&self, id: &str) -> Option<SessionCursor> {
        self.projects.iter().enumerate().find_map(|(p_idx, p)| {
            p.sessions
                .iter()
                .position(|s| s.id == id)
                .map(|s_idx| SessionCursor {
                    project_idx: p_idx,
                    session_idx: s_idx,
                })
        })
    }

    /// The sessions the quit banner counts: every one whose agent is up.
    pub(crate) fn quit_banner_ids(&self) -> Vec<String> {
        self.projects
            .iter()
            .flat_map(|p| &p.sessions)
            .filter(|s| counts_as_running(s.status))
            .map(|s| s.id.clone())
            .collect()
    }

    /// Flip the quit banner's "Reopen these sessions next time" tick.
    pub(crate) fn toggle_reopen_tick(&mut self, cx: &mut Context<Self>) {
        self.reopen.tick = Some(!self.reopen.tick());
        self.mark_state_dirty();
        cx.notify();
    }

    /// Record an orderly quit, so the next launch reopens what the tick says
    /// and knows the exit was not a crash. The caller flushes to disk.
    pub(crate) fn record_orderly_quit(&mut self) {
        let carry = carry_on::quit_choice(
            self.user_settings.continue_interrupted_sessions,
            self.reopen.carry_on_tick,
        );
        self.record_quit(self.reopen.tick(), carry);
    }

    /// [`Self::record_orderly_quit`] with the reopen answer given rather than
    /// read from the tick. "Quit and update" passes `true`: its confirmation
    /// promises the sessions resume after the update (DEV-1494), so the ones
    /// it cut off mid-task always carry on too (DEV-1499).
    pub(crate) fn record_quit_reopening(&mut self, reopen: bool) {
        self.record_quit(reopen, true);
    }

    /// The ⌘Q banner's "carry on" tick as it stands: as touched, or the
    /// setting.
    pub(crate) fn carry_on_tick(&self) -> bool {
        carry_on::quit_choice(
            self.user_settings.continue_interrupted_sessions,
            self.reopen.carry_on_tick,
        )
    }

    /// Flip the ⌘Q banner's "carry on" tick, for this quit only.
    pub(crate) fn toggle_carry_on_tick(&mut self, cx: &mut Context<Self>) {
        self.reopen.carry_on_tick = Some(!self.carry_on_tick());
        cx.notify();
    }

    /// The sessions the quit banner's "carry on" tick is about: open and
    /// mid-turn, or still marked interrupted from the last quit.
    pub(crate) fn quit_banner_mid_task(&self) -> usize {
        self.projects
            .iter()
            .flat_map(|p| &p.sessions)
            .filter(|s| counts_as_running(s.status))
            .filter(|s| mid_turn(s) || s.interrupted_by_quit.is_some())
            .count()
    }

    /// Record an orderly quit with the answers the quit dialog gave, which
    /// cover every open window (DEV-1507): its reopen tick is this window's
    /// too from now on, and so is its carry-on choice for this quit.
    pub(crate) fn record_quit_answered(&mut self, reopen: bool, carry: bool) {
        self.reopen.tick = Some(reopen);
        self.record_quit(reopen, carry);
    }

    fn record_quit(&mut self, reopen: bool, carry: bool) {
        let queue = self.reopen.queue.as_ref();
        let mut ids = Vec::new();
        let mut mid_task = Vec::new();
        let mut finished = Vec::new();
        if reopen {
            for s in self.projects.iter().flat_map(|p| &p.sessions) {
                // Still waiting its turn from this launch's reopen: it was
                // running at the last quit and has not been seen since, so it
                // goes on the list again rather than being lost.
                let row = queue.and_then(|q| q.row(&s.id));
                let waiting = matches!(row, Some(RowState::Waiting { .. }));
                if !(counts_as_running(s.status) || waiting) {
                    continue;
                }
                ids.push(s.id.clone());
                // Mid-task: working, stopped on a permission prompt, or still
                // marked from the last quit. Finished: a ★ not yet picked up,
                // or one reopened as finished that has not been touched since.
                // A session still starting reports Running before its agent is
                // up, so it carries the last quit's answer instead.
                let (mid, done) = match row {
                    Some(_) => (
                        self.reopen.batch.mid_task.contains(&s.id),
                        self.reopen.batch.finished.contains(&s.id),
                    ),
                    // Reopened ★ and still coming back: finished, whatever
                    // its status says mid-resume.
                    None if s.finished_before_quit => (false, true),
                    None => (
                        mid_turn(s) || s.interrupted_by_quit.is_some(),
                        s.status == SessionStatus::ResponseReady,
                    ),
                };
                if mid {
                    mid_task.push(s.id.clone());
                } else if done {
                    finished.push(s.id.clone());
                }
            }
        }
        self.reopen.quit = Some(Batch {
            ids,
            mid_task,
            finished,
            quit_at: Some(SystemTime::now()),
            carry_on: Some(carry),
        });
        // An orderly quit is not a crash, however soon after a reopen or a
        // carry-on.
        self.reopen.guard = None;
        self.reopen.carried_on_at = None;
        self.mark_state_dirty();
    }

    /// "Reopen them anyway" on the crash notice.
    pub(crate) fn reopen_anyway(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = self.reopen.guarded.take() else {
            return;
        };
        let active = self.active_session().map(|s| s.id.clone());
        self.reopen.load(batch, active.as_deref());
        cx.notify();
    }

    /// "Dismiss" on the crash notice: everything stays paused.
    pub(crate) fn dismiss_reopen_notice(&mut self, cx: &mut Context<Self>) {
        self.reopen.guarded = None;
        cx.notify();
    }

    /// "Stop reopening": what has not started yet stays paused.
    pub(crate) fn stop_reopening(&mut self, cx: &mut Context<Self>) {
        if let Some(q) = self.reopen.queue.as_mut() {
            q.stop();
        }
        self.finish_reopen_if_done(cx);
        cx.notify();
    }

    /// Start the next sessions, three at a time. Called every render.
    ///
    /// Every session goes through `resume_session`, the path a click takes,
    /// so it gets its own agent, conversation and project setup.
    pub(crate) fn drive_reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.reopen.launched {
            // Clear the last run's quit record and guard from disk, so a crash
            // in this run is read as a crash and not as that earlier quit.
            // Written now, not on the debounce, when there is something to
            // clear and no guard write below is about to do it anyway.
            self.reopen.launched = true;
            if self.reopen.stale_on_disk && self.reopen.queue.is_none() {
                self.save_state();
            } else {
                self.mark_state_dirty();
            }
        }
        if let Some(recorded) = self.reopen.carry_on_undecided.take() {
            let carry = carry_on::launch_choice(
                recorded,
                self.user_settings.continue_interrupted_sessions,
                self.reopen.crash_loop,
            );
            if self.reopen.crash_loop {
                tracing::warn!(
                    "reopen: Allele went down within {}s of carrying sessions on last time; \
                     not carrying them on this launch (they reopen waiting for you)",
                    carry_on::CRASH_WINDOW.as_secs()
                );
            }
            let mid_task = self.reopen.batch.mid_task.len();
            if carry && self.reopen.carry_on.is_none() {
                self.reopen.carry_on = Some(CarryOn::default());
                tracing::info!(
                    "reopen: carry-on armed for {mid_task} mid-task session(s); each is \
                     prompted once its agent is up"
                );
            } else if !carry && mid_task > 0 {
                tracing::info!(
                    "reopen: carry-on not armed; {mid_task} mid-task session(s) reopen \
                     waiting for you"
                );
            }
        }
        self.drive_carry_on(cx);
        let Some(mut queue) = self.reopen.queue.take() else {
            return;
        };
        let now = Instant::now();

        if self.reopen.guard.is_none() {
            // On disk before anything starts, written now rather than on the
            // debounce: a crash in the first half second is exactly the one
            // the guard is for.
            self.reopen.guard = Some(Guard {
                since: SystemTime::now(),
                batch: self.reopen.batch.clone(),
            });
            self.save_state();
        }

        // A starting session is back once its agent reports in (SessionStart
        // moves it off Running), or once it has stopped (exited in the resume
        // grace window, discarded).
        for id in queue.starting_ids() {
            let back = match self
                .cursor_for_session_id(&id)
                .and_then(|c| self.projects[c.project_idx].sessions.get(c.session_idx))
            {
                Some(s) => s.status != SessionStatus::Running || s.terminal_view.is_none(),
                None => true,
            };
            if back {
                queue.mark_done(&id);
            }
        }
        queue.expire(now);

        // One action at a time: a resume in the foreground queues FocusActive,
        // and the picker is a person's question. Wait for both, and for a
        // frozen macOS (DEV-2077).
        let held = crate::freeze::watch::holds(cx);
        while !held && self.pending_action.is_none() && self.conversation_picker.is_none() {
            let Some(id) = queue.take_next(now) else {
                break;
            };
            let Some(cursor) = self.cursor_for_session_id(&id) else {
                queue.mark_done(&id);
                continue;
            };
            let session = &mut self.projects[cursor.project_idx].sessions[cursor.session_idx];
            if session.status != SessionStatus::Suspended {
                // Started by hand while it waited its turn.
                queue.mark_done(&id);
                continue;
            }
            if self.reopen.batch.mid_task.contains(&id) {
                session.interrupted_by_quit = Some(InterruptedByQuit {
                    quit_at: self.reopen.batch.quit_at,
                    agent_up: false,
                });
                if let Some(c) = self.reopen.carry_on.as_mut() {
                    // A resume that fails clears the mark, and the next
                    // sweep drops it again.
                    c.push(&id, now);
                }
            }
            if self.reopen.batch.finished.contains(&id) {
                session.finished_before_quit = true;
            }
            let mode = if self.reopen.first.as_deref() == Some(id.as_str())
                && self.active == Some(cursor)
            {
                ResumeMode::Foreground
            } else {
                ResumeMode::Background
            };
            #[cfg(test)]
            let started = if self.reopen.fake_resume {
                session.set_status(SessionStatus::Running);
                true
            } else {
                self.resume_session(cursor, mode, window, cx)
            };
            #[cfg(not(test))]
            let started = self.resume_session(cursor, mode, window, cx);
            if started && mode == ResumeMode::Foreground {
                // As the launch auto-resume did through its action.
                self.sync_browser_to_active();
            }
            if !started {
                if let Some(s) = self
                    .projects
                    .get_mut(cursor.project_idx)
                    .and_then(|p| p.sessions.get_mut(cursor.session_idx))
                {
                    s.interrupted_by_quit = None;
                    s.finished_before_quit = false;
                }
                queue.mark_done(&id);
            }
        }

        self.reopen.queue = Some(queue);
        self.finish_reopen_if_done(cx);
        if self.reopen.needs_driving() {
            self.ensure_reopen_ticking(cx);
        }
    }

    /// Prompt the sessions a quit cut off mid-task to carry on, three at a
    /// time, once each one's agent is up (DEV-1499). Called every render
    /// while there are any.
    ///
    /// Each prompt goes through `sessions_prompt`'s own send-and-confirm
    /// ([`crate::dispatch::manage::prompt_session`]): the same gate, the same
    /// paste, the same refusal to type over a prompt or a running turn.
    fn drive_carry_on(&mut self, cx: &mut Context<Self>) {
        let Some(mut c) = self.reopen.carry_on.take() else {
            return;
        };
        let now = Instant::now();
        for id in c.pending_ids() {
            let session = self
                .cursor_for_session_id(&id)
                .and_then(|cur| self.projects[cur.project_idx].sessions.get(cur.session_idx));
            if session
                .and_then(|s| s.interrupted_by_quit)
                .is_some_and(|i| i.agent_up)
            {
                c.agent_up(&id, now);
            }
        }
        c.sweep(|id| {
            let session = self
                .cursor_for_session_id(id)
                .and_then(|cur| self.projects[cur.project_idx].sessions.get(cur.session_idx));
            match session {
                Some(s) => Qualifies {
                    interrupted: s.interrupted_by_quit.is_some(),
                    typed: s
                        .terminal_view
                        .as_ref()
                        .is_some_and(|tv| tv.read(cx).user_typed()),
                },
                None => Qualifies {
                    interrupted: false,
                    typed: false,
                },
            }
        });
        let held = crate::freeze::watch::holds(cx);
        if held {
            c.postpone(now);
        }
        c.expire(now);
        let mut sent = false;
        while let Some(id) = (!held).then(|| c.take_next(now)).flatten() {
            sent = true;
            tracing::info!("reopen: prompting {id} to carry on after the restart");
            #[cfg(test)]
            self.reopen.carry_on_sent.push(id.clone());
            cx.spawn(async move |this, cx| {
                let response = crate::dispatch::manage::prompt_session(
                    id.clone(),
                    carry_on::PROMPT.to_string(),
                    crate::stream::Sender::Allele,
                    &this,
                    cx,
                )
                .await;
                let outcome = carry_on::outcome(&response);
                if outcome != carry_on::Outcome::Prompted {
                    tracing::info!("reopen: carry-on prompt for {id}: {outcome:?} ({response:?})");
                }
                let _ = this.update(cx, |state: &mut Self, cx| {
                    if let Some(c) = state.reopen.carry_on.as_mut() {
                        c.answered(&id, outcome, Instant::now());
                    }
                    #[cfg(test)]
                    state.reopen.carry_on_answers.push((id.clone(), response));
                    cx.notify();
                });
            })
            .detach();
        }
        // Kept while the reopen queue runs, empty or not: the queue adds the
        // mid-task sessions as it starts them, after this first runs. An
        // empty list reads as finished, so dropping it here dropped carry-on
        // before it had anything to send (DEV-1516).
        let queue_running = self.reopen.queue.is_some();
        self.reopen.carry_on = (queue_running || !c.is_finished()).then_some(c);
        if sent {
            self.mark_carried_on(cx);
        }
        if self.reopen.carry_on.is_some() {
            self.ensure_reopen_ticking(cx);
        }
    }

    /// Put the carry-on mark on disk now, not on the debounce: a crash in the
    /// next few seconds is exactly the one it is for (DEV-1501). Cleared once
    /// [`carry_on::CRASH_WINDOW`] has passed with no newer prompt.
    fn mark_carried_on(&mut self, cx: &mut Context<Self>) {
        let at = SystemTime::now();
        self.reopen.carried_on_at = Some(at);
        self.save_state();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(carry_on::CRASH_WINDOW + std::time::Duration::from_secs(1))
                .await;
            let _ = this.update(cx, |this: &mut Self, _cx| {
                // Only this mark; a later prompt wrote its own.
                if this.reopen.carried_on_at == Some(at) {
                    this.reopen.carried_on_at = carry_on::mark_after(Some(at), SystemTime::now());
                    this.mark_state_dirty();
                }
            });
        })
        .detach();
    }

    fn finish_reopen_if_done(&mut self, cx: &mut Context<Self>) {
        if !self.reopen.queue.as_ref().is_some_and(|q| q.is_finished()) {
            return;
        }
        self.reopen.queue = None;
        self.reopen.first = None;
        // The guard stays on disk for another minute: going down that soon
        // after a reopen still counts against it.
        let since = self.reopen.guard.as_ref().map(|g| g.since);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GUARD_WINDOW).await;
            let _ = this.update(cx, |this: &mut Self, _cx| {
                // Only the guard this reopen wrote; a later "Reopen them
                // anyway" writes its own.
                if this.reopen.guard.as_ref().map(|g| g.since) == since
                    && !this.reopen.is_reopening()
                {
                    this.reopen.guard = None;
                    this.mark_state_dirty();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn ensure_reopen_ticking(&mut self, cx: &mut Context<Self>) {
        if self.reopen.ticking {
            return;
        }
        self.reopen.ticking = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(DRIVE_EVERY).await;
            let keep = this
                .update(cx, |this: &mut Self, cx| {
                    let keep = this.reopen.needs_driving();
                    if keep {
                        cx.notify();
                    } else {
                        this.reopen.ticking = false;
                    }
                    keep
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        })
        .detach();
    }

    /// The tick beside Quit (L1): "Reopen these N sessions next time".
    pub(crate) fn render_reopen_tick(&self, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let label = if count == 1 {
            "Reopen this session next time".to_string()
        } else {
            format!("Reopen these {count} sessions next time")
        };
        tick_box("quit-reopen-tick", label, self.reopen.tick())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this: &mut Self, _e, _w, cx| {
                    cx.stop_propagation();
                    this.toggle_reopen_tick(cx);
                }),
            )
            .into_any_element()
    }

    /// The tick beside the reopen tick (DEV-1499): "Continue the N
    /// interrupted". Only while reopening is ticked and something was cut off.
    pub(crate) fn render_carry_on_tick(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.quit_banner_mid_task();
        if count == 0 || !self.reopen.tick() {
            return None;
        }
        Some(
            tick_box(
                "quit-carry-on-tick",
                carry_on_label(count),
                self.carry_on_tick(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this: &mut Self, _e, _w, cx| {
                    cx.stop_propagation();
                    this.toggle_carry_on_tick(cx);
                }),
            )
            .into_any_element(),
        )
    }

    /// The notice at the top of the main area: "Reopening X of N sessions"
    /// (L2), or after a crash during the last reopen, the amber one (L3).
    pub(crate) fn render_reopen_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(q) = self.reopen.queue.as_ref() {
            return Some(self.render_reopening(q, cx));
        }
        self.reopen
            .guarded
            .as_ref()
            .map(|b| self.render_guarded(b.ids.len(), cx))
    }

    fn render_reopening(&self, q: &Queue, cx: &mut Context<Self>) -> AnyElement {
        let t = theme();
        let total = q.total().max(1);
        let title = if q.total() == 1 {
            "Reopening 1 session".to_string()
        } else {
            format!("Reopening {} of {} sessions", q.begun(), q.total())
        };
        let first_label = self
            .reopen
            .first
            .as_deref()
            .and_then(|id| self.cursor_for_session_id(id))
            .and_then(|c| self.projects[c.project_idx].sessions.get(c.session_idx))
            .map(|s| s.label.clone());
        let detail = match first_label {
            Some(l) => format!("Three at a time. {l} first, because it was open when you quit."),
            None => "Three at a time.".to_string(),
        };
        let fraction = q.back() as f32 / total as f32;
        let bar = div()
            .w(px(260.0))
            .h(px(3.0))
            .rounded(px(2.0))
            .bg(t.bg_hover)
            .child(
                div()
                    .h_full()
                    .rounded(px(2.0))
                    .bg(t.accent)
                    .w(px(260.0 * fraction)),
            );
        div()
            .id("reopen-notice")
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .px(px(16.0))
            .py(px(8.0))
            .bg(t.bg_raised)
            .border_b_1()
            .border_color(t.accent)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .min_w(px(0.0))
                    .child(icon(icons::LOADER, 13.0, t.accent))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.accent)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(t.text_secondary)
                                    .child(detail),
                            )
                            .child(bar),
                    ),
            )
            .child(
                div()
                    .id("reopen-stop-btn")
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(t.bg_hover)
                    .text_size(px(11.0))
                    .text_color(t.text_primary)
                    .hover(|s| s.bg(t.bg_active))
                    .child("Stop reopening")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this: &mut Self, _e, _w, cx| {
                            cx.stop_propagation();
                            this.stop_reopening(cx);
                        }),
                    ),
            )
            .into_any_element()
    }

    fn render_guarded(&self, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = theme();
        let detail = if count == 1 {
            "1 session is paused. Click it to start it, or reopen it anyway.".to_string()
        } else {
            format!(
                "{count} sessions are paused. Click any one to start it, or reopen them all anyway."
            )
        };
        let button = |id: &'static str, label: &'static str, primary: bool| {
            let d = div()
                .id(id)
                .cursor_pointer()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .text_size(px(11.0));
            let d = if primary {
                d.bg(t.accent).text_color(t.text_on_accent)
            } else {
                d.bg(t.bg_hover)
                    .text_color(t.text_primary)
                    .hover(|s| s.bg(t.bg_active))
            };
            d.child(label)
        };
        div()
            .id("reopen-guard-notice")
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .px(px(16.0))
            .py(px(8.0))
            .bg(t.tint_warning_soft)
            .border_b_1()
            .border_color(t.warning)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .min_w(px(0.0))
                    .child(icon(icons::ALERT_TRIANGLE, 13.0, t.warning))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.warning)
                                    .child(
                                        "Allele closed unexpectedly after reopening sessions, \
                                         so nothing was reopened.",
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(t.text_secondary)
                                    .child(detail),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .gap(px(8.0))
                    .child(
                        button("reopen-anyway-btn", "Reopen them anyway", true).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this: &mut Self, _e, _w, cx| {
                                cx.stop_propagation();
                                this.reopen_anyway(cx);
                            }),
                        ),
                    )
                    .child(
                        button("reopen-dismiss-btn", "Dismiss", false).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this: &mut Self, _e, _w, cx| {
                                cx.stop_propagation();
                                this.dismiss_reopen_notice(cx);
                            }),
                        ),
                    ),
            )
            .into_any_element()
    }
}

/// A ticked or empty box with its label, as the quit banner draws its ticks.
pub(crate) fn tick_box(id: &'static str, label: String, ticked: bool) -> Stateful<Div> {
    let t = theme();
    let mut boxed = div()
        .w(px(12.0))
        .h(px(12.0))
        .rounded(px(3.0))
        .border_1()
        .flex()
        .items_center()
        .justify_center();
    boxed = if ticked {
        boxed
            .bg(t.accent)
            .border_color(t.accent)
            .child(icon(icons::CHECK, 9.0, t.text_on_accent))
    } else {
        boxed.border_color(t.text_faint)
    };
    div()
        .id(id)
        .cursor_pointer()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .text_size(px(11.0))
        .text_color(t.text_primary)
        .child(boxed)
        .child(label)
}

/// The "carry on" tick's label.
pub(crate) fn carry_on_label(count: usize) -> String {
    if count == 1 {
        "Continue the interrupted one".to_string()
    } else {
        format!("Continue the {count} interrupted")
    }
}

/// The second line of a row reopened mid-task: about to be prompted to carry
/// on (DEV-1499), or left waiting for you (DEV-1449).
pub(crate) fn interrupted_line(carrying_on: bool) -> (String, Hsla) {
    if carrying_on {
        ("continuing after restart".to_string(), theme().accent)
    } else {
        (
            "interrupted by quit · waiting for you".to_string(),
            theme().warning,
        )
    }
}

/// A sidebar row's second line while it is reopened, and its colour.
pub(crate) fn row_line(row: RowState) -> (String, Hsla) {
    match row {
        RowState::Waiting { place } => (
            format!("waiting its turn · {} in line", ordinal(place)),
            theme().text_faint,
        ),
        RowState::Starting => ("starting · claude --resume".to_string(), theme().accent),
    }
}

#[cfg(test)]
mod tests {
    // Named imports, not `super::*`: the glob would bring in `gpui::test`,
    // which shadows `#[test]` inside `#[gpui::test]`'s expansion.
    use super::ReopenState;
    use crate::actions::SessionCursor;
    use crate::app_state::fixture::{Fixture, FixtureSpec};
    use crate::reopen::{plan_launch, Batch, Guard, LaunchPlan, ReopenRecord, RowState};
    use crate::session::{Orchestration, Session, SessionStatus};
    use gpui::TestAppContext;
    use std::time::{Duration, SystemTime};

    fn session(id: &str, status: SessionStatus) -> Session {
        let now = SystemTime::now();
        let mut s = Session::suspended_from_persisted(
            id.into(),
            id.into(),
            now,
            now,
            Duration::ZERO,
            None,
            Orchestration::Full,
        );
        s.set_status(status);
        s
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// One project with a session in every status the banner cares about.
    fn fleet(cx: &mut TestAppContext) -> Fixture {
        let mut project =
            crate::project::Project::new("alpha".into(), std::path::PathBuf::from("/tmp/alpha"));
        for (id, status) in [
            ("run", SessionStatus::Running),
            ("idle", SessionStatus::Idle),
            ("ready", SessionStatus::ResponseReady),
            ("blocked", SessionStatus::AwaitingInput),
            ("paused", SessionStatus::Suspended),
        ] {
            project.sessions.push(session(id, status));
        }
        Fixture::with_projects(vec![project], cx)
    }

    fn quit_record(fx: &Fixture, cx: &mut TestAppContext) -> Batch {
        fx.update(cx, |state, _w, _cx| {
            state.record_orderly_quit();
            state.flush_persistence_blocking();
        });
        fx.state
            .snapshot()
            .reopen
            .and_then(|r| r.quit)
            .expect("an orderly quit writes a quit record")
    }

    #[gpui::test]
    fn the_banner_counts_finished_and_blocked_sessions_too(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        let ids_ = fx.update(cx, |state, _w, _cx| state.quit_banner_ids());
        assert_eq!(ids_, ids(&["run", "idle", "ready", "blocked"]));
    }

    #[gpui::test]
    fn a_ticked_quit_records_every_session_whose_agent_is_up(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        let quit = quit_record(&fx, cx);
        assert_eq!(quit.ids, ids(&["run", "idle", "ready", "blocked"]));
        assert_eq!(
            quit.mid_task,
            ids(&["run", "blocked"]),
            "mid-turn, or stopped on a permission prompt the resume loses"
        );
        assert_eq!(quit.finished, ids(&["ready"]), "★ comes back finished");
        assert!(quit.quit_at.is_some());
    }

    /// Only the banner's sessions: a ★ alone is enough to ask before quitting.
    #[gpui::test]
    fn a_finished_session_alone_still_asks_before_quitting(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, _cx| {
            for s in &mut state.projects[0].sessions {
                if s.id != "ready" {
                    s.set_status(SessionStatus::Suspended);
                }
            }
            assert_eq!(state.quit_banner_ids(), ids(&["ready"]));
        });
    }

    #[gpui::test]
    fn an_unticked_quit_records_none(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, cx| state.toggle_reopen_tick(cx));
        let quit = quit_record(&fx, cx);
        assert!(quit.ids.is_empty());
        assert!(quit.mid_task.is_empty());
    }

    #[gpui::test]
    fn the_tick_is_ticked_the_first_time(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        assert!(fx.update(cx, |state, _w, _cx| state.reopen.tick()));
        // A launch from a file that never answered it is ticked too.
        assert!(ReopenState::from_launch(None, LaunchPlan::Nothing, None).tick());
    }

    #[gpui::test]
    fn the_tick_comes_back_as_it_was_left(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, cx| state.toggle_reopen_tick(cx));
        quit_record(&fx, cx);
        let record = fx.state.snapshot().reopen.expect("record");
        assert_eq!(record.tick, Some(false));
        let next = ReopenState::from_launch(Some(&record), LaunchPlan::Nothing, None);
        assert!(!next.tick(), "unticked last time, unticked now");

        // Ticked again before the next quit: comes back ticked.
        let fx = fleet(cx);
        fx.update(cx, |state, _w, cx| {
            state.reopen = ReopenState::from_launch(Some(&record), LaunchPlan::Nothing, None);
            state.toggle_reopen_tick(cx);
        });
        quit_record(&fx, cx);
        assert_eq!(fx.state.snapshot().reopen.unwrap().tick, Some(true));
    }

    /// The whole round trip: an orderly ticked quit, then the next launch's
    /// plan reopens what the quit recorded.
    #[gpui::test]
    fn the_next_launch_reopens_what_the_quit_recorded(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        quit_record(&fx, cx);
        let on_disk = fx.state.snapshot();
        match plan_launch(on_disk.reopen.as_ref(), &on_disk.sessions) {
            LaunchPlan::Reopen(b) => {
                assert_eq!(b.ids, ids(&["run", "idle", "ready", "blocked"]));
                assert_eq!(b.finished, ids(&["ready"]));
            }
            other => panic!("expected a reopen, got {other:?}"),
        }
    }

    /// A launch clears the last quit record from disk, so a crash later in
    /// this run reads as a crash and not as that earlier orderly quit.
    #[gpui::test]
    fn a_launch_clears_the_last_quit_record_from_disk(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        let last_run = ReopenRecord {
            tick: Some(true),
            quit: Some(Batch {
                ids: ids(&["run"]),
                ..Batch::default()
            }),
            guard: None,
            carried_on_at: None,
        };
        fx.update(cx, |state, window, cx| {
            state.reopen = ReopenState::from_launch(Some(&last_run), LaunchPlan::Nothing, None);
            state.drive_reopen(window, cx);
        });
        // Written synchronously by the first render: no flush needed.
        let on_disk = fx.state.snapshot().reopen.expect("record");
        assert!(on_disk.quit.is_none());
        assert_eq!(on_disk.tick, Some(true), "the tick survives");
    }

    fn launch_reopening(fx: &Fixture, batch: Batch, active: Option<&str>, cx: &mut TestAppContext) {
        fx.update(cx, |state, _w, _cx| {
            state.reopen = ReopenState::from_launch(
                Some(&ReopenRecord::default()),
                LaunchPlan::Reopen(batch),
                active,
            );
        });
    }

    /// Sessions here have no workspace, so `resume_session` declines each in
    /// the background: this exercises the driver end to end without a PTY.
    #[gpui::test]
    fn the_guard_is_on_disk_before_anything_starts(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        // Suspend them all, as a launch would load them.
        fx.update(cx, |state, _w, _cx| {
            for s in &mut state.projects[0].sessions {
                s.set_status(SessionStatus::Suspended);
            }
        });
        launch_reopening(
            &fx,
            Batch {
                ids: ids(&["run", "idle"]),
                mid_task: ids(&["run"]),
                finished: ids(&["idle"]),
                quit_at: None,
                carry_on: None,
            },
            None,
            cx,
        );
        assert!(fx.state.snapshot().reopen.is_none(), "nothing written yet");
        fx.update(cx, |state, window, cx| state.drive_reopen(window, cx));
        let guard = fx
            .state
            .snapshot()
            .reopen
            .and_then(|r| r.guard)
            .expect("guard written synchronously by the first drive");
        assert_eq!(guard.batch.ids, ids(&["run", "idle"]));
        fx.update(cx, |state, _w, _cx| {
            assert!(!state.reopen.is_reopening(), "declined sessions finish it");
            // Neither came back: no "interrupted" mark is left on a paused row.
            assert!(state.projects[0]
                .sessions
                .iter()
                .all(|s| s.interrupted_by_quit.is_none() && !s.finished_before_quit));
            assert!(state.projects[0]
                .sessions
                .iter()
                .all(|s| s.status == SessionStatus::Suspended));
        });
    }

    /// A background reopen leaves your selection where it is.
    #[gpui::test]
    fn reopening_does_not_move_the_selection(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        let paused = SessionCursor {
            project_idx: 0,
            session_idx: 4,
        };
        fx.update(cx, |state, _w, _cx| state.active = Some(paused));
        launch_reopening(
            &fx,
            Batch {
                ids: ids(&["paused"]),
                ..Batch::default()
            },
            None,
            cx,
        );
        fx.update(cx, |state, window, cx| {
            state.drive_reopen(window, cx);
            assert_eq!(state.active, Some(paused));
        });
    }

    /// A session you started by hand while it waited its turn is not started
    /// a second time.
    #[gpui::test]
    fn a_session_started_by_hand_is_not_started_again(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        launch_reopening(
            &fx,
            Batch {
                ids: ids(&["idle"]),
                ..Batch::default()
            },
            None,
            cx,
        );
        fx.update(cx, |state, window, cx| {
            state.drive_reopen(window, cx);
            // Still Idle, still no terminal: untouched, and done.
            assert_eq!(state.projects[0].sessions[1].status, SessionStatus::Idle);
            assert!(!state.reopen.is_reopening());
        });
    }

    #[gpui::test]
    fn stop_reopening_leaves_the_rest_paused(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        launch_reopening(
            &fx,
            Batch {
                ids: ids(&["paused", "run", "idle", "ready", "blocked"]),
                ..Batch::default()
            },
            None,
            cx,
        );
        fx.update(cx, |state, _w, cx| {
            // Nothing driven yet, so every one is waiting its turn.
            assert_eq!(
                state.reopen.row("blocked"),
                Some(RowState::Waiting { place: 5 })
            );
            state.stop_reopening(cx);
            assert!(!state.reopen.is_reopening(), "the notice goes");
            assert_eq!(state.reopen.row("blocked"), None);
        });
    }

    #[gpui::test]
    fn after_a_crash_nothing_reopens_and_the_notice_offers_it(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        let batch = Batch {
            ids: ids(&["run", "idle", "ready", "blocked", "paused"]),
            ..Batch::default()
        };
        let record = ReopenRecord {
            tick: None,
            quit: None,
            guard: Some(Guard {
                since: SystemTime::now(),
                batch: batch.clone(),
            }),
            carried_on_at: None,
        };
        let plan = LaunchPlan::Guarded(batch.clone());
        fx.update(cx, |state, _w, cx| {
            state.reopen = ReopenState::from_launch(Some(&record), plan, None);
            assert!(!state.reopen.is_reopening(), "nothing reopens");
            assert!(state.render_reopen_notice(cx).is_some(), "amber notice");
            // The guard from the crashed run is cleared from disk.
            assert!(state.reopen.record().guard.is_none());

            state.reopen_anyway(cx);
            assert!(state.reopen.is_reopening());
            // Three at a time, as any reopen.
            assert_eq!(
                state.reopen.row("blocked"),
                Some(RowState::Waiting { place: 4 })
            );
        });
    }

    #[gpui::test]
    fn dismiss_leaves_everything_paused(cx: &mut TestAppContext) {
        let fx = Fixture::build(FixtureSpec::default(), cx);
        fx.update(cx, |state, _w, cx| {
            state.reopen = ReopenState::from_launch(
                None,
                LaunchPlan::Guarded(Batch {
                    ids: ids(&["a"]),
                    ..Batch::default()
                }),
                None,
            );
            state.dismiss_reopen_notice(cx);
            assert!(state.render_reopen_notice(cx).is_none());
            assert!(!state.reopen.is_reopening());
        });
    }

    /// An orderly quit soon after a reopen is not a crash.
    #[gpui::test]
    fn an_orderly_quit_clears_the_guard(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, _cx| {
            state.reopen.guard = Some(Guard {
                since: SystemTime::now(),
                batch: Batch::default(),
            });
        });
        quit_record(&fx, cx);
        assert!(fx.state.snapshot().reopen.unwrap().guard.is_none());
    }

    fn hook(session_id: &str, kind: &str) -> crate::hooks::HookEvent {
        crate::hooks::HookEvent {
            session_id: session_id.into(),
            kind: kind.into(),
            cwd: None,
            payload: None,
        }
    }

    /// L4: a session reopened mid-task comes back waiting. Its own
    /// SessionStart keeps the mark; your next prompt clears it.
    #[gpui::test]
    fn a_mid_task_session_comes_back_waiting(cx: &mut TestAppContext) {
        use crate::catch_up::facts::WantsNow;
        use crate::catch_up::gather::wants_from_session;
        use crate::reopen::InterruptedByQuit;

        let fx = fleet(cx);
        let quit_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fx.update(cx, |state, _w, cx| {
            // As resume_session leaves it: Running, marked by the driver.
            let s = &mut state.projects[0].sessions[0];
            s.interrupted_by_quit = Some(InterruptedByQuit {
                quit_at: Some(quit_at),
                agent_up: false,
            });
            assert_eq!(
                wants_from_session(s),
                WantsNow::Interrupted {
                    quit_at: Some(1_700_000_000)
                },
                "not \"still working\" while it starts"
            );
            assert_eq!(wants_from_session(s).state_label(), "Interrupted by quit");

            // What `claude --resume` fires as it comes back, in this order
            // (seen live, DEV-1449): neither may clear the mark.
            state.apply_hook_event(hook("run", "session_end"), cx);
            state.apply_hook_event(hook("run", "session_start"), cx);
            let s = &state.projects[0].sessions[0];
            assert_eq!(s.status, SessionStatus::Idle, "waiting, not continuing");
            assert!(s.interrupted_by_quit.is_some());
            assert!(
                s.interrupted_by_quit.is_some_and(|i| i.agent_up),
                "its SessionStart says it can be prompted to carry on (DEV-1499)"
            );
            assert!(matches!(
                wants_from_session(s),
                WantsNow::Interrupted { .. }
            ));

            state.apply_hook_event(hook("run", "user_prompt_submit"), cx);
            let s = &state.projects[0].sessions[0];
            assert_eq!(s.status, SessionStatus::Running);
            assert!(s.interrupted_by_quit.is_none(), "you picked it up again");
            assert!(matches!(wants_from_session(s), WantsNow::Working { .. }));
        });
    }

    /// A ★ reopened finished comes back finished: the SessionEnd and
    /// SessionStart that `claude --resume` fires leave it ResponseReady, with
    /// no "Interrupted by quit".
    #[gpui::test]
    fn a_finished_session_comes_back_finished(cx: &mut TestAppContext) {
        use crate::catch_up::facts::WantsNow;
        use crate::catch_up::gather::wants_from_session;

        let fx = fleet(cx);
        fx.update(cx, |state, _w, cx| {
            // As the driver leaves it after resume_session: Running, flagged.
            let s = &mut state.projects[0].sessions[2];
            assert_eq!(s.id, "ready");
            s.set_status(SessionStatus::Running);
            s.finished_before_quit = true;

            state.apply_hook_event(hook("ready", "session_end"), cx);
            let s = &state.projects[0].sessions[2];
            assert_eq!(s.status, SessionStatus::ResponseReady, "after End");
            state.apply_hook_event(hook("ready", "session_start"), cx);
            let s = &state.projects[0].sessions[2];
            assert_eq!(s.status, SessionStatus::ResponseReady, "after Start");
            assert!(s.interrupted_by_quit.is_none());
            assert!(!matches!(
                wants_from_session(s),
                WantsNow::Interrupted { .. }
            ));

            assert!(!s.finished_before_quit, "the resume's Start ends it");

            // A later /clear is an ordinary reset, not the reopen again.
            state.apply_hook_event(hook("ready", "session_end"), cx);
            let s = &state.projects[0].sessions[2];
            assert_eq!(s.status, SessionStatus::Idle);
        });
    }

    /// A ★ still coming back when Allele quits again stays finished, even
    /// though its status mid-resume says Running.
    #[gpui::test]
    fn a_finished_session_still_coming_back_is_recorded_finished(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, _cx| {
            let s = &mut state.projects[0].sessions[2];
            s.set_status(SessionStatus::Running);
            s.finished_before_quit = true;
        });
        let quit = quit_record(&fx, cx);
        assert!(quit.finished.contains(&"ready".to_string()));
        assert!(!quit.mid_task.contains(&"ready".to_string()));
    }

    /// Claude's idle nudge also reads ⚠, but nothing was in progress: it
    /// comes back plain idle, not "Interrupted by quit".
    #[gpui::test]
    fn an_idle_nudge_is_not_mid_task(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, _cx| {
            state.projects[0].sessions[3].attention_context =
                Some(crate::session::AttentionContext {
                    kind: crate::session::AttentionKind::Idle,
                    tool_name: None,
                    tool_input_summary: None,
                    message: Some("Claude is waiting for your input".into()),
                    request: None,
                    menu: None,
                    prompt_id: 1,
                });
        });
        let quit = quit_record(&fx, cx);
        assert!(quit.ids.contains(&"blocked".to_string()), "still reopens");
        assert!(!quit.mid_task.contains(&"blocked".to_string()));
    }

    /// A ⚠ comes back "Interrupted by quit": its permission prompt is gone.
    #[gpui::test]
    fn a_blocked_session_comes_back_interrupted(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        let quit = quit_record(&fx, cx);
        assert!(quit.mid_task.contains(&"blocked".to_string()));
        assert!(!quit.finished.contains(&"blocked".to_string()));
    }

    /// A ★ still waiting its turn at a second quit stays finished.
    #[gpui::test]
    fn quitting_mid_reopen_keeps_a_waiting_finished_session_finished(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, _cx| {
            state.reopen = ReopenState::from_launch(
                Some(&ReopenRecord::default()),
                LaunchPlan::Reopen(Batch {
                    ids: ids(&["paused"]),
                    finished: ids(&["paused"]),
                    ..Batch::default()
                }),
                None,
            );
        });
        let quit = quit_record(&fx, cx);
        assert!(quit.finished.contains(&"paused".to_string()));
        assert!(!quit.mid_task.contains(&"paused".to_string()));
    }

    /// The flag goes with the session's agent.
    #[test]
    fn the_finished_mark_clears_when_the_session_stops() {
        for end in [SessionStatus::Suspended, SessionStatus::Done] {
            let mut s = session("x", SessionStatus::Running);
            s.finished_before_quit = true;
            s.set_status(end);
            assert!(!s.finished_before_quit);
        }
    }

    /// Quitting again while sessions are still waiting their turn keeps
    /// them on the list, with their mid-task mark.
    #[gpui::test]
    fn quitting_mid_reopen_keeps_the_sessions_still_waiting(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, _cx| {
            state.reopen = ReopenState::from_launch(
                Some(&ReopenRecord::default()),
                LaunchPlan::Reopen(Batch {
                    ids: ids(&["paused"]),
                    mid_task: ids(&["paused"]),
                    finished: Vec::new(),
                    quit_at: None,
                    carry_on: None,
                }),
                None,
            );
        });
        let quit = quit_record(&fx, cx);
        assert_eq!(
            quit.ids,
            ids(&["run", "idle", "ready", "blocked", "paused"])
        );
        assert_eq!(quit.mid_task, ids(&["run", "blocked", "paused"]));
    }

    /// A session that stops is no longer back and waiting.
    #[test]
    fn pausing_or_ending_clears_the_interrupted_mark() {
        for end in [SessionStatus::Suspended, SessionStatus::Done] {
            let mut s = session("x", SessionStatus::Idle);
            s.interrupted_by_quit = Some(crate::reopen::InterruptedByQuit {
                quit_at: None,
                agent_up: false,
            });
            s.set_status(end);
            assert!(s.interrupted_by_quit.is_none(), "{end:?}");
        }
    }

    // --- carrying on after the restart (DEV-1499) ---

    #[gpui::test]
    fn an_orderly_quit_records_the_carry_on_setting(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        assert_eq!(quit_record(&fx, cx).carry_on, Some(true), "on by default");
        fx.update(cx, |state, _w, _cx| {
            state.user_settings.continue_interrupted_sessions = false;
        });
        assert_eq!(quit_record(&fx, cx).carry_on, Some(false));
    }

    #[gpui::test]
    fn the_banner_tick_opts_one_quit_out(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, cx| {
            assert!(state.carry_on_tick(), "ticked, as the setting is on");
            state.toggle_carry_on_tick(cx);
            assert!(!state.carry_on_tick());
        });
        assert_eq!(quit_record(&fx, cx).carry_on, Some(false));
        // The setting itself is untouched: the next run asks afresh.
        fx.update(cx, |state, _w, _cx| {
            assert!(state.user_settings.continue_interrupted_sessions);
        });
    }

    #[gpui::test]
    fn quit_and_update_always_carries_on(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, cx| {
            state.user_settings.continue_interrupted_sessions = false;
            state.toggle_carry_on_tick(cx);
            state.toggle_carry_on_tick(cx);
            assert!(!state.carry_on_tick());
            state.record_quit_reopening(true);
            state.flush_persistence_blocking();
        });
        let quit = fx.state.snapshot().reopen.and_then(|r| r.quit).unwrap();
        assert_eq!(quit.carry_on, Some(true));
        assert_eq!(quit.mid_task, ids(&["run", "blocked"]));
    }

    #[gpui::test]
    fn the_carry_on_tick_counts_the_mid_task_sessions(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, _cx| {
            assert_eq!(state.quit_banner_mid_task(), 2, "run and blocked");
            state.projects[0].sessions[0].set_status(SessionStatus::ResponseReady);
            state.projects[0].sessions[3].set_status(SessionStatus::Idle);
            assert_eq!(state.quit_banner_mid_task(), 0, "no tick to show");
        });
        assert_eq!(super::carry_on_label(1), "Continue the interrupted one");
        assert_eq!(super::carry_on_label(3), "Continue the 3 interrupted");
    }

    fn launch_carrying(fx: &Fixture, recorded: Option<bool>, cx: &mut TestAppContext) {
        fx.update(cx, |state, _w, _cx| {
            for s in &mut state.projects[0].sessions {
                s.set_status(SessionStatus::Suspended);
            }
        });
        launch_reopening(
            fx,
            Batch {
                ids: ids(&["run"]),
                mid_task: ids(&["run"]),
                carry_on: recorded,
                ..Batch::default()
            },
            None,
            cx,
        );
    }

    #[gpui::test]
    fn a_quit_that_opted_out_carries_nothing_on(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        launch_carrying(&fx, Some(false), cx);
        fx.update(cx, |state, window, cx| {
            state.drive_reopen(window, cx);
            assert!(state.reopen.carry_on.is_none());
        });
    }

    #[gpui::test]
    fn a_crash_carries_on_as_the_setting_says(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, _cx| {
            state.user_settings.continue_interrupted_sessions = false;
        });
        launch_carrying(&fx, None, cx);
        fx.update(cx, |state, window, cx| {
            state.drive_reopen(window, cx);
            assert!(state.reopen.carry_on.is_none());
        });
    }

    // --- the crash-loop guard (DEV-1501) ---

    /// A crash soon after carrying sessions on: this launch reopens them but
    /// carries none on, and its first write drops the mark so the launch
    /// after behaves normally.
    #[gpui::test]
    fn a_crash_soon_after_carrying_on_skips_it_for_one_launch(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        let crashed = ReopenRecord {
            carried_on_at: Some(SystemTime::now()),
            ..ReopenRecord::default()
        };
        fx.update(cx, |state, _w, _cx| {
            for s in &mut state.projects[0].sessions {
                s.set_status(SessionStatus::Suspended);
            }
        });
        fx.update(cx, |state, window, cx| {
            state.reopen = ReopenState::from_launch(
                Some(&crashed),
                LaunchPlan::Reopen(Batch {
                    ids: ids(&["run"]),
                    mid_task: ids(&["run"]),
                    ..Batch::default()
                }),
                None,
            );
            assert!(state.reopen.crash_loop);
            state.drive_reopen(window, cx);
            assert!(state.reopen.carry_on.is_none(), "setting on, still skipped");
        });
        let on_disk = fx.state.snapshot().reopen.expect("record written");
        assert_eq!(on_disk.carried_on_at, None, "the guard lasts one launch");
        assert!(!crate::reopen::carry_on::crash_loop_suspected(Some(
            &on_disk
        )));
    }

    #[gpui::test]
    fn carrying_on_marks_the_record_at_once(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, cx| state.mark_carried_on(cx));
        let on_disk = fx.state.snapshot().reopen.expect("written synchronously");
        assert!(on_disk.carried_on_at.is_some());
        assert!(on_disk.quit.is_none());
        assert!(crate::reopen::carry_on::crash_loop_suspected(Some(
            &on_disk
        )));
    }

    #[gpui::test]
    fn a_clean_quit_clears_the_carry_on_mark(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, cx| state.mark_carried_on(cx));
        quit_record(&fx, cx);
        let on_disk = fx.state.snapshot().reopen.unwrap();
        assert_eq!(on_disk.carried_on_at, None);
        assert!(!crate::reopen::carry_on::crash_loop_suspected(Some(
            &on_disk
        )));
    }

    #[gpui::test]
    fn quit_and_update_clears_the_carry_on_mark(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        fx.update(cx, |state, _w, cx| {
            state.mark_carried_on(cx);
            state.record_quit_reopening(true);
            state.flush_persistence_blocking();
        });
        let on_disk = fx.state.snapshot().reopen.unwrap();
        assert_eq!(on_disk.carried_on_at, None);
    }

    /// Sessions here have no workspace, so the resume is declined and its
    /// mark cleared: the session drops out of the carry-on queue rather than
    /// being prompted, and nothing is left driving.
    #[gpui::test]
    fn a_session_whose_reopen_fails_is_not_prompted(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        launch_carrying(&fx, Some(true), cx);
        fx.update(cx, |state, window, cx| {
            state.drive_reopen(window, cx);
            assert!(state.projects[0].sessions[0].interrupted_by_quit.is_none());
            state.drive_reopen(window, cx);
            assert!(!state.reopen.is_carrying_on("run"));
            assert!(state.reopen.carry_on.is_none(), "nothing left to send");
        });
    }

    /// DEV-1516: a real launch in its real order. The Reopen plan arms
    /// carry-on with nothing in it, the first drive runs before any session
    /// has started, and only then does the queue add the mid-task sessions.
    /// Carry-on must still be there to take them, and each is prompted once
    /// its SessionStart says the agent is up — a session a person started as
    /// well as a dispatched one: Allele prompts any session, where an agent
    /// may prompt only those agents created.
    #[gpui::test]
    fn a_real_launch_prompts_its_mid_task_sessions_to_carry_on(cx: &mut TestAppContext) {
        use crate::dispatch::protocol::{ErrorCode, Response};
        use crate::session::SessionOrigin;

        let fx = fleet(cx);
        fx.update(cx, |state, _w, _cx| {
            for s in &mut state.projects[0].sessions {
                s.set_status(SessionStatus::Suspended);
            }
            // "run" a person started; "idle" another session dispatched.
            state.projects[0].sessions[1].origin = SessionOrigin::Dispatched {
                by_session_id: "boss".into(),
                by_label: "boss".into(),
                depth: 1,
                chain: Vec::new(),
            };
        });
        assert!(fx.update(cx, |state, _w, _cx| {
            !state.projects[0].sessions[0].origin.is_dispatched()
        }));
        launch_reopening(
            &fx,
            Batch {
                ids: ids(&["run", "idle"]),
                mid_task: ids(&["run", "idle"]),
                carry_on: Some(true),
                ..Batch::default()
            },
            None,
            cx,
        );
        fx.update(cx, |state, window, cx| {
            state.reopen.fake_resume = true;
            assert!(state.reopen.carry_on.is_none(), "armed by the first drive");

            // First render: arms carry-on, then starts the queue.
            state.drive_reopen(window, cx);
            for id in ["run", "idle"] {
                let s = state.projects[0]
                    .sessions
                    .iter()
                    .find(|s| s.id == id)
                    .unwrap();
                assert_eq!(s.status, SessionStatus::Running, "{id} reopened");
                assert!(s.interrupted_by_quit.is_some(), "{id} marked mid-task");
                assert!(
                    state.reopen.is_carrying_on(id),
                    "carry-on survives until the queue has added {id}"
                );
            }
            assert!(state.reopen.carry_on_sent.is_empty(), "agents not up yet");

            // A render before the agents report in changes nothing.
            state.drive_reopen(window, cx);
            assert!(state.reopen.carry_on_sent.is_empty());
            assert!(state.reopen.is_carrying_on("run"));
            assert!(state.reopen.is_carrying_on("idle"));

            // `claude --resume` comes back in both.
            state.apply_hook_event(hook("run", "session_start"), cx);
            state.apply_hook_event(hook("idle", "session_start"), cx);
            state.drive_reopen(window, cx);
            let mut sent = state.reopen.carry_on_sent.clone();
            sent.sort();
            assert_eq!(sent, ids(&["idle", "run"]), "both were prompted");
            assert!(
                state.reopen.carried_on_at.is_some(),
                "and the mark is on disk"
            );
        });

        // Both sends reached the session itself, whoever started it. (With no
        // PTY here the send stops at the terminal gate instead.)
        cx.run_until_parked();
        fx.update(cx, |state, _w, _cx| {
            let answers = &state.reopen.carry_on_answers;
            let mut answered: Vec<_> = answers.iter().map(|(id, _)| id.clone()).collect();
            answered.sort();
            assert_eq!(answered, ids(&["idle", "run"]));
            for (id, response) in answers {
                assert!(
                    !matches!(
                        response,
                        Response::Error {
                            code: ErrorCode::NotDispatched | ErrorCode::SessionNotFound,
                            ..
                        }
                    ),
                    "{id}: {response:?}"
                );
            }
        });
    }

    /// While macOS stands still nothing is reopened or prompted; afterwards
    /// both go on by themselves (DEV-2077).
    #[gpui::test]
    fn a_frozen_mac_holds_reopening_and_carrying_on(cx: &mut TestAppContext) {
        let fx = fleet(cx);
        launch_carrying(&fx, Some(true), cx);
        let frozen = |on, cx: &mut TestAppContext| {
            cx.update(|cx| crate::freeze::watch::set_for_test(on, cx));
        };
        frozen(true, cx);
        fx.update(cx, |state, window, cx| {
            state.reopen.fake_resume = true;
            state.drive_reopen(window, cx);
            assert_eq!(
                state.projects[0].sessions[0].status,
                SessionStatus::Suspended
            );
            assert!(state.reopen.is_reopening(), "still to come");
        });
        frozen(false, cx);
        fx.update(cx, |state, window, cx| {
            state.drive_reopen(window, cx);
            assert_eq!(state.projects[0].sessions[0].status, SessionStatus::Running);
        });
        frozen(true, cx);
        fx.update(cx, |state, window, cx| {
            state.apply_hook_event(hook("run", "session_start"), cx);
            state.drive_reopen(window, cx);
            assert!(state.reopen.carry_on_sent.is_empty());
            assert!(state.reopen.is_carrying_on("run"));
        });
        frozen(false, cx);
        fx.update(cx, |state, window, cx| {
            state.drive_reopen(window, cx);
            assert_eq!(state.reopen.carry_on_sent, ids(&["run"]));
        });
    }

    /// Between its reopen and its prompt the row reads "continuing after
    /// restart"; once you prompt it yourself, it is yours.
    #[gpui::test]
    fn a_session_waiting_for_its_agent_reads_continuing(cx: &mut TestAppContext) {
        use crate::reopen::carry_on::CarryOn;
        use crate::reopen::InterruptedByQuit;
        use std::time::Instant;

        let fx = fleet(cx);
        fx.update(cx, |state, window, cx| {
            state.projects[0].sessions[0].interrupted_by_quit = Some(InterruptedByQuit {
                quit_at: None,
                agent_up: false,
            });
            let mut c = CarryOn::default();
            c.push("run", Instant::now());
            state.reopen.carry_on = Some(c);
            state.drive_reopen(window, cx);
            assert!(
                state.reopen.is_carrying_on("run"),
                "agent not up: no send yet"
            );
            assert_eq!(super::interrupted_line(true).0, "continuing after restart");

            state.apply_hook_event(hook("run", "user_prompt_submit"), cx);
            state.drive_reopen(window, cx);
            assert!(!state.reopen.is_carrying_on("run"), "you got there first");
            assert!(state.reopen.carry_on.is_none());
        });
        assert_eq!(
            super::interrupted_line(false).0,
            "interrupted by quit · waiting for you"
        );
    }

    #[test]
    fn row_lines_match_the_drawing() {
        assert_eq!(
            super::row_line(RowState::Waiting { place: 2 }).0,
            "waiting its turn · 2nd in line"
        );
        assert_eq!(
            super::row_line(RowState::Starting).0,
            "starting · claude --resume"
        );
    }
}
