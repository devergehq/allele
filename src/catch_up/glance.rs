//! The catch-up parts at the sidebar's two sizes (DEV-1359, R2-6 / R2-7 / R2-9).
//!
//! - **The sidebar row.** Under a session that is blocked on you, the
//!   "wants now" row: Allow once and Deny for a permission, or one button that
//!   opens the terminal when only the terminal can answer. Nothing else gets a
//!   row — a finished (★) session would fill the sidebar (maintainer, 2 Dec 2026).
//! - **The pop-over.** Clicking a session's attention marker opens the three
//!   parts beside the sidebar: the prompt line, the change summary and the
//!   "wants now" row. Hover never opens it; a passing mouse would.
//!
//! Both are frames for the parts in `parts.rs`, fed by the same
//! [`CatchUpFacts`](super::facts::CatchUpFacts) the strip uses, through
//! [`AppState::catch_up_facts_for`]. Nothing here reads git or the
//! transcript itself.
//!
//! Allow once and Deny go through [`AppState::answer_permission`], the same
//! path as the permission card, the strip and the attention bar. Every one of
//! them reads the session's own state, so answering in any of them clears the
//! rest. Permissions never enter the decision list (DEV-1267), which holds only
//! the questions sessions post; so there is no second copy to clear there.
//!
//! Sessions on another Mac get neither: their facts do not cross the link
//! until DEV-1272.

use std::rc::Rc;
use std::time::SystemTime;

use gpui::*;

use super::facts::WantsNow;
use super::{gather, parts};
use crate::actions::{SessionAction, SessionCursor};
use crate::app_state::{AppState, MainTab};
use crate::icon::icon;
use crate::session::{AttentionKind, Session, SessionStatus};
use crate::theme::{theme, with_alpha};

/// A sidebar narrower than this puts the row's buttons under its text.
const SIDE_BY_SIDE_MIN_WIDTH: f32 = 340.0;
/// How far the pop-over sits from the sidebar's edge.
const POPOVER_GAP: f32 = 8.0;
const POPOVER_WIDTH: f32 = 600.0;

/// Whether what a session wants earns it a row under it in the sidebar: a
/// permission, or something only the terminal can answer. Finished, working,
/// idle, paused and interrupted sessions get none.
pub(crate) fn shows_sidebar_row(wants: &WantsNow) -> bool {
    matches!(
        wants,
        WantsNow::Permission { .. } | WantsNow::TerminalOnly { .. }
    )
}

/// Whether a session's marker in the sidebar is an attention marker, the one
/// that opens the pop-over: blocked on you (padlock, question mark, or the
/// triangle when Allele does not know why), or finished (★). The idle nudge
/// keeps the plain idle dot and is not one.
pub(crate) fn has_attention_marker(status: SessionStatus, kind: Option<AttentionKind>) -> bool {
    match status {
        SessionStatus::AwaitingInput => kind != Some(AttentionKind::Idle),
        SessionStatus::ResponseReady => true,
        _ => false,
    }
}

/// Whether the pop-over draws its "wants now" row. A finished session wants
/// nothing, and the pop-over says so by leaving the row out (R2-7).
pub(crate) fn popover_shows_wants(wants: &WantsNow) -> bool {
    !matches!(wants, WantsNow::Nothing { .. })
}

fn is_waiting_on_permission(session: &Session) -> bool {
    session.status == SessionStatus::AwaitingInput
        && session
            .attention_context
            .as_ref()
            .is_some_and(|c| c.kind == AttentionKind::Permission)
}

/// The open pop-over.
pub(crate) struct Popover {
    pub(crate) session_id: String,
    /// Top-left corner, in window coordinates.
    position: Point<Pixels>,
    /// Held while it is open so Escape reaches it.
    focus: FocusHandle,
    /// What had the keyboard before it opened, given back when it closes.
    restore: Option<FocusHandle>,
}

impl AppState {
    /// The "wants now" row under `session` in the sidebar, or `None` when it
    /// is not blocked on a permission or a terminal-only ask.
    pub(crate) fn render_sidebar_wants_row(
        &self,
        session: &Session,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let facts = self.catch_up_facts_for(session);
        if !shows_sidebar_row(&facts.wants) {
            return None;
        }
        let now = gather::epoch_secs(SystemTime::now());
        let fit = parts::RowFit::sidebar(self.sidebar.width < SIDE_BY_SIDE_MIN_WIDTH);
        let row = parts::wants_now_row_fit(
            &facts.wants,
            now,
            Some(&self.glance_actions(&session.id, cx)),
            fit,
        );
        Some(
            div()
                .id(SharedString::from(format!("wants-row-{}", session.id)))
                .pl(px(24.0))
                .pr(px(8.0))
                .pt(px(2.0))
                .pb(px(6.0))
                .bg(theme().bg_surface)
                .child(row)
                .into_any_element(),
        )
    }

    /// What the row's and the pop-over's buttons do for session `id`.
    fn glance_actions(&self, id: &str, cx: &mut Context<Self>) -> parts::WantsActions {
        let weak = cx.entity().downgrade();
        let (w1, w2) = (weak.clone(), weak.clone());
        let (id1, id2, id3) = (id.to_string(), id.to_string(), id.to_string());
        parts::WantsActions {
            allow_once: Rc::new(move |window, cx| {
                let _ = w1.update(cx, |this, cx| {
                    this.answer_from_glance(&id1, true, window, cx);
                });
            }),
            deny: Rc::new(move |window, cx| {
                let _ = w2.update(cx, |this, cx| {
                    this.answer_from_glance(&id2, false, window, cx);
                });
            }),
            open_terminal: Rc::new(move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.open_session_from_glance(&id3, window, cx);
                });
            }),
        }
    }

    /// Allow once or Deny from the sidebar row or the pop-over. Through the
    /// shared [`Self::answer_permission`], and only while the session is
    /// still waiting on a permission: answered elsewhere since this was
    /// drawn, Enter would go to Claude's prompt instead. Closes the pop-over.
    pub(crate) fn answer_from_glance(
        &mut self,
        id: &str,
        allow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_wants_popover(window, cx);
        let Some(cursor) = self.cursor_for_session_id(id) else {
            return;
        };
        let waiting = self
            .projects
            .get(cursor.project_idx)
            .and_then(|p| p.sessions.get(cursor.session_idx))
            .is_some_and(is_waiting_on_permission);
        if waiting {
            self.answer_permission(cursor, allow, cx);
        }
    }

    /// "Open the terminal", "Answer in terminal" and "Open session": switch to
    /// the session with the keyboard in its terminal, where Claude's own menu
    /// is answered.
    fn open_session_from_glance(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.close_wants_popover(window, cx);
        let Some(SessionCursor {
            project_idx,
            session_idx,
        }) = self.cursor_for_session_id(id)
        else {
            return;
        };
        self.main_tab = MainTab::Claude;
        // Selecting puts the keyboard in its terminal.
        self.pending_action = Some(
            SessionAction::SelectSession {
                project_idx,
                session_idx,
            }
            .into(),
        );
        cx.notify();
    }

    /// Open the pop-over for session `id` at `position`, and bring its prompt
    /// line and change summary up to date. Clicking the same marker again
    /// closes it.
    pub(crate) fn toggle_wants_popover(
        &mut self,
        id: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .catch_up
            .popover
            .as_ref()
            .is_some_and(|p| p.session_id == id)
        {
            self.close_wants_popover(window, cx);
            return;
        }
        let focus = cx.focus_handle();
        let restore = self
            .catch_up
            .popover
            .take()
            .and_then(|p| p.restore)
            .or_else(|| window.focused(cx));
        window.focus(&focus, cx);
        self.catch_up.popover = Some(Popover {
            session_id: id.to_string(),
            position,
            focus,
            restore,
        });
        self.refresh_catch_up(id.to_string(), cx);
        cx.notify();
    }

    /// Close the pop-over, giving the keyboard back to whatever had it.
    pub(crate) fn close_wants_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popover) = self.catch_up.popover.take() else {
            return;
        };
        if let Some(restore) = popover.restore {
            window.focus(&restore, cx);
        }
        cx.notify();
    }

    /// Where the pop-over opens for a click at `click`: beside the sidebar,
    /// level with the marker.
    pub(crate) fn wants_popover_position(&self, click: Point<Pixels>) -> Point<Pixels> {
        point(px(self.sidebar.width + POPOVER_GAP), click.y - px(18.0))
    }

    /// The pop-over, drawn over everything with a backdrop that closes it on
    /// a click outside. `None` when it is closed.
    pub(crate) fn render_wants_popover(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let popover = self.catch_up.popover.as_ref()?;
        let id = popover.session_id.clone();
        let position = popover.position;
        let focus = popover.focus.clone();
        let Some(session) = self
            .projects
            .iter()
            .flat_map(|p| &p.sessions)
            .find(|s| s.id == id)
        else {
            // Discarded while open.
            self.catch_up.popover = None;
            return None;
        };
        let facts = self.catch_up_facts_for(session);
        let now = gather::epoch_secs(SystemTime::now());
        let t = theme();

        let attention_kind = (session.status == SessionStatus::AwaitingInput)
            .then(|| session.attention_context.as_ref().map(|c| c.kind))
            .flatten();
        let marker = icon(
            attention_kind
                .map(|k| k.icon_name())
                .unwrap_or_else(|| session.status.icon_name()),
            12.0,
            attention_kind
                .map(|k| k.color())
                .unwrap_or_else(|| session.status.color()),
        );
        let actions = self.glance_actions(&id, cx);
        let open_session = actions.open_terminal.clone();

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(marker)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_primary)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(session.label.clone()),
            )
            .child(
                div()
                    .id("wants-popover-open-session")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .px(px(4.0))
                    .rounded(px(4.0))
                    .text_size(px(11.5))
                    .text_color(t.info)
                    .hover(|s| s.bg(t.bg_hover))
                    .child("Open session →")
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        open_session(window, cx);
                    }),
            );

        let mut panel = div()
            .id("wants-popover")
            .track_focus(&focus)
            .occlude()
            .w(px(POPOVER_WIDTH))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(12.0))
            .rounded(px(8.0))
            .bg(t.bg_surface)
            .border_1()
            .border_color(t.border_default)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(
                cx.listener(|this: &mut Self, e: &KeyDownEvent, window, cx| {
                    if e.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.close_wants_popover(window, cx);
                    }
                }),
            )
            .child(header);

        let loading = self.catch_up.sessions.get(&id).is_some_and(|s| s.loading);
        if let Some(prompt) = &facts.prompt {
            panel = panel.child(parts::prompt_line(prompt, now));
        }
        let working = matches!(facts.wants, WantsNow::Working { .. });
        if let Some(summary) = facts
            .changes
            .as_ref()
            .and_then(|c| parts::change_summary(c, working))
        {
            panel = panel.child(summary);
        }
        if facts.prompt.is_none() && loading {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(t.text_faint)
                    .child("Reading what happened…"),
            );
        }
        if popover_shows_wants(&facts.wants) {
            panel = panel.child(parts::wants_now_row_fit(
                &facts.wants,
                now,
                Some(&actions),
                parts::RowFit::POPOVER,
            ));
        }

        Some(
            deferred(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .child(
                        div()
                            .id("wants-popover-backdrop")
                            .occlude()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .bg(with_alpha(t.bg_base, 0.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this: &mut Self, _e, window, cx| {
                                    this.close_wants_popover(window, cx);
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|this: &mut Self, _e, window, cx| {
                                    this.close_wants_popover(window, cx);
                                }),
                            ),
                    )
                    .child(anchored().position(position).snap_to_window().child(panel)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    // Named imports, not `super::*`: the glob would bring in `gpui::test`,
    // which shadows `#[test]` inside `#[gpui::test]`'s expansion and recurses.
    use super::{has_attention_marker, popover_shows_wants, shows_sidebar_row};
    use crate::app_state::fixture::Fixture;
    use crate::catch_up::facts::{TerminalAsk, WantsNow};
    use crate::catch_up::gather::wants_from_session;
    use crate::session::{AttentionContext, AttentionKind, Session, SessionStatus};
    use std::time::{Duration, SystemTime};

    fn session(id: &str, status: SessionStatus, kind: Option<AttentionKind>) -> Session {
        let now = SystemTime::now();
        let mut s = Session::suspended_from_persisted(
            id.into(),
            id.into(),
            now,
            now,
            Duration::ZERO,
            None,
            crate::session::Orchestration::Full,
        );
        s.set_status(status);
        s.attention_context = kind.map(|kind| AttentionContext {
            kind,
            tool_name: Some(match kind {
                AttentionKind::Question => "ExitPlanMode".into(),
                _ => "Bash".into(),
            }),
            tool_input_summary: Some("cargo test".into()),
            message: None,
            request: None,
            prompt_id: 1,
        });
        s
    }

    fn gets_row(s: &Session) -> bool {
        shows_sidebar_row(&wants_from_session(s))
    }

    #[test]
    fn a_permission_gets_a_row() {
        let s = session(
            "a",
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Permission),
        );
        assert!(gets_row(&s));
    }

    #[test]
    fn a_terminal_only_ask_gets_a_row() {
        let s = session(
            "a",
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Question),
        );
        assert_eq!(
            wants_from_session(&s),
            WantsNow::TerminalOnly {
                ask: TerminalAsk::Plan
            }
        );
        assert!(gets_row(&s));
    }

    #[test]
    fn finished_working_idle_and_paused_sessions_get_no_row() {
        for (status, kind) in [
            (SessionStatus::ResponseReady, None),
            (SessionStatus::Running, None),
            (SessionStatus::Idle, None),
            (SessionStatus::Suspended, None),
            (SessionStatus::Done, None),
            // The idle nudge: waiting, but on nothing.
            (SessionStatus::AwaitingInput, Some(AttentionKind::Idle)),
            // Waiting with no reason recorded: nothing to answer from here.
            (SessionStatus::AwaitingInput, None),
        ] {
            assert!(
                !gets_row(&session("a", status, kind)),
                "{status:?} {kind:?}"
            );
        }
    }

    #[test]
    fn a_session_interrupted_by_quit_gets_no_row() {
        let mut s = session("a", SessionStatus::Idle, None);
        s.interrupted_by_quit = Some(crate::reopen::InterruptedByQuit {
            quit_at: None,
            agent_up: false,
        });
        assert!(matches!(
            wants_from_session(&s),
            WantsNow::Interrupted { .. }
        ));
        assert!(!gets_row(&s));
    }

    #[test]
    fn finished_and_blocked_sessions_carry_the_marker_that_opens_the_pop_over() {
        assert!(has_attention_marker(SessionStatus::ResponseReady, None));
        assert!(has_attention_marker(
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Permission)
        ));
        assert!(has_attention_marker(
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Question)
        ));
        assert!(has_attention_marker(SessionStatus::AwaitingInput, None));
        assert!(!has_attention_marker(
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Idle)
        ));
        for status in [
            SessionStatus::Running,
            SessionStatus::Idle,
            SessionStatus::Suspended,
            SessionStatus::Done,
        ] {
            assert!(!has_attention_marker(status, None), "{status:?}");
        }
    }

    #[test]
    fn a_finished_sessions_pop_over_has_no_wants_row() {
        let s = session("a", SessionStatus::ResponseReady, None);
        assert!(!popover_shows_wants(&wants_from_session(&s)));
        let s = session(
            "a",
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Permission),
        );
        assert!(popover_shows_wants(&wants_from_session(&s)));
    }

    fn fixture(sessions: Vec<Session>, cx: &mut gpui::TestAppContext) -> Fixture {
        let mut project =
            crate::project::Project::new("alpha".into(), std::path::PathBuf::from("/tmp/alpha"));
        project.sessions = sessions;
        Fixture::with_projects(vec![project], cx)
    }

    fn row_shown(fx: &Fixture, idx: usize, cx: &mut gpui::TestAppContext) -> bool {
        fx.update(cx, |state, _w, _cx| {
            let s = &state.projects[0].sessions[idx];
            shows_sidebar_row(&state.catch_up_facts_for(s).wants)
        })
    }

    fn blocked(fx: &Fixture, idx: usize, cx: &mut gpui::TestAppContext) -> bool {
        fx.update(cx, |state, _w, _cx| {
            state.projects[0].sessions[idx].status == SessionStatus::AwaitingInput
        })
    }

    #[gpui::test]
    fn answering_from_the_row_clears_the_row_and_the_attention_bar(cx: &mut gpui::TestAppContext) {
        let fx = fixture(
            vec![
                session("on-screen", SessionStatus::Idle, None),
                session(
                    "blocked",
                    SessionStatus::AwaitingInput,
                    Some(AttentionKind::Permission),
                ),
            ],
            cx,
        );
        fx.update(cx, |state, _w, _cx| {
            state.active = Some(crate::actions::SessionCursor {
                project_idx: 0,
                session_idx: 0,
            });
        });
        assert!(row_shown(&fx, 1, cx));
        assert!(blocked(&fx, 1, cx));

        // Deny from the row of a session that is not the one on screen.
        fx.update(cx, |state, w, cx| {
            state.answer_from_glance("blocked", false, w, cx)
        });

        assert!(!row_shown(&fx, 1, cx));
        // The attention bar lists AwaitingInput sessions; this one has left it.
        assert!(!blocked(&fx, 1, cx));
        // The session on screen was not touched.
        let on_screen = fx.update(cx, |state, _w, _cx| state.projects[0].sessions[0].status);
        assert_eq!(on_screen, SessionStatus::Idle);
    }

    #[gpui::test]
    fn answering_on_the_card_or_strip_clears_the_row(cx: &mut gpui::TestAppContext) {
        let fx = fixture(
            vec![session(
                "blocked",
                SessionStatus::AwaitingInput,
                Some(AttentionKind::Permission),
            )],
            cx,
        );
        fx.update(cx, |state, _w, _cx| {
            state.active = Some(crate::actions::SessionCursor {
                project_idx: 0,
                session_idx: 0,
            });
        });
        assert!(row_shown(&fx, 0, cx));
        // The card and the strip answer through this.
        fx.update(cx, |state, _w, cx| state.answer_active_permission(true, cx));
        assert!(!row_shown(&fx, 0, cx));
    }

    #[gpui::test]
    fn answering_on_the_attention_bar_clears_the_row(cx: &mut gpui::TestAppContext) {
        let fx = fixture(
            vec![session(
                "blocked",
                SessionStatus::AwaitingInput,
                Some(AttentionKind::Permission),
            )],
            cx,
        );
        assert!(row_shown(&fx, 0, cx));
        // The attention bar's Allow answers through this.
        fx.update(cx, |state, _w, cx| {
            state.answer_permission(
                crate::actions::SessionCursor {
                    project_idx: 0,
                    session_idx: 0,
                },
                true,
                cx,
            )
        });
        assert!(!row_shown(&fx, 0, cx));
    }

    #[gpui::test]
    fn deny_from_the_row_or_pop_over_leaves_the_session_ready_for_you(
        cx: &mut gpui::TestAppContext,
    ) {
        let fx = fixture(
            vec![session(
                "blocked",
                SessionStatus::AwaitingInput,
                Some(AttentionKind::Permission),
            )],
            cx,
        );
        fx.update(cx, |state, w, cx| {
            state.answer_from_glance("blocked", false, w, cx)
        });
        let status = fx.update(cx, |state, _w, _cx| state.projects[0].sessions[0].status);
        // Claude sends no Stop after a denial, so this is final (DEV-1453).
        assert_eq!(status, SessionStatus::ResponseReady);
        assert!(!row_shown(&fx, 0, cx));
    }

    #[gpui::test]
    fn allow_from_the_row_or_pop_over_leaves_the_session_running(cx: &mut gpui::TestAppContext) {
        let fx = fixture(
            vec![session(
                "blocked",
                SessionStatus::AwaitingInput,
                Some(AttentionKind::Permission),
            )],
            cx,
        );
        fx.update(cx, |state, w, cx| {
            state.answer_from_glance("blocked", true, w, cx)
        });
        let status = fx.update(cx, |state, _w, _cx| state.projects[0].sessions[0].status);
        assert_eq!(status, SessionStatus::Running);
    }

    #[gpui::test]
    fn a_click_after_it_was_answered_elsewhere_does_nothing(cx: &mut gpui::TestAppContext) {
        let fx = fixture(
            vec![session("done", SessionStatus::ResponseReady, None)],
            cx,
        );
        fx.update(cx, |state, w, cx| {
            state.answer_from_glance("done", true, w, cx)
        });
        let status = fx.update(cx, |state, _w, _cx| state.projects[0].sessions[0].status);
        assert_eq!(status, SessionStatus::ResponseReady);
    }

    #[gpui::test]
    fn the_pop_over_opens_and_closes_on_the_same_marker(cx: &mut gpui::TestAppContext) {
        let fx = fixture(
            vec![session("done", SessionStatus::ResponseReady, None)],
            cx,
        );
        let open = |fx: &Fixture, cx: &mut gpui::TestAppContext| {
            fx.update(cx, |state, _w, _cx| {
                state
                    .catch_up
                    .popover
                    .as_ref()
                    .map(|p| p.session_id.clone())
            })
        };
        fx.update(cx, |state, w, cx| {
            state.toggle_wants_popover("done", gpui::point(gpui::px(10.0), gpui::px(10.0)), w, cx)
        });
        assert_eq!(open(&fx, cx).as_deref(), Some("done"));
        fx.update(cx, |state, w, cx| {
            state.toggle_wants_popover("done", gpui::point(gpui::px(10.0), gpui::px(10.0)), w, cx)
        });
        assert_eq!(open(&fx, cx), None);
    }

    #[gpui::test]
    fn answering_in_the_pop_over_closes_it(cx: &mut gpui::TestAppContext) {
        let fx = fixture(
            vec![session(
                "blocked",
                SessionStatus::AwaitingInput,
                Some(AttentionKind::Permission),
            )],
            cx,
        );
        fx.update(cx, |state, w, cx| {
            state.toggle_wants_popover(
                "blocked",
                gpui::point(gpui::px(10.0), gpui::px(10.0)),
                w,
                cx,
            );
            state.answer_from_glance("blocked", true, w, cx);
        });
        let (open, status) = fx.update(cx, |state, _w, _cx| {
            (
                state.catch_up.popover.is_some(),
                state.projects[0].sessions[0].status,
            )
        });
        assert!(!open);
        assert_eq!(status, SessionStatus::Running);
    }
}
