//! Sessions settings section — clone cleanup paths, session-creation toggles,
//! keep-awake (DEV-1156), continuing interrupted sessions (DEV-1499), the local tab-usage counters (DEV-1265), and how
//! long archived sessions are kept (DEV-1472).

use gpui::*;

use super::widgets::{card, input_frame, labeled_row, section_note, section_title, toggle_switch};
use super::SettingsWindowState;
use crate::archive_retention::MAX_RETENTION_DAYS_IN_UI;
use crate::icon::{icon, name as icons};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::theme;
use crate::AppState;

/// Owns the cleanup-path list, its draft input, and the session toggles.
pub(super) struct SessionsSection {
    cleanup_paths: Vec<String>,
    draft_input: Entity<TextInput>,
    git_pull_before_new_session: bool,
    promote_attention_sessions: bool,
    keep_awake_while_working: bool,
    continue_interrupted_sessions: bool,
    usage_counting_enabled: bool,
    archive_retention_days: u64,
}

impl SessionsSection {
    pub(super) fn new(
        cx: &mut Context<SettingsWindowState>,
        initial_paths: Vec<String>,
        git_pull_before_new_session: bool,
        promote_attention_sessions: bool,
        keep_awake_while_working: bool,
        continue_interrupted_sessions: bool,
        usage_counting_enabled: bool,
        archive_retention_days: u64,
    ) -> Self {
        let draft_input =
            cx.new(|cx| TextInput::new(cx, "", "Add a path (e.g. tmp/pids/server.pid)"));
        cx.subscribe(&draft_input, |this, input, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Submitted) {
                let value = input.read(cx).text().to_string();
                this.sessions.commit_draft(value, &this.app, cx);
                input.update(cx, |i, cx| i.set_text_silent("", cx));
            }
        })
        .detach();

        Self {
            cleanup_paths: initial_paths,
            draft_input,
            git_pull_before_new_session,
            promote_attention_sessions,
            keep_awake_while_working,
            continue_interrupted_sessions,
            usage_counting_enabled,
            archive_retention_days: archive_retention_days.max(1),
        }
    }

    /// Step the retention by `delta` days, within 1 and the larger of the
    /// UI maximum and a hand-edited value, and push it to the app.
    fn adjust_retention(
        &mut self,
        delta: i64,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let upper = MAX_RETENTION_DAYS_IN_UI.max(self.archive_retention_days);
        let next = self
            .archive_retention_days
            .saturating_add_signed(delta)
            .clamp(1, upper);
        if next == self.archive_retention_days {
            return;
        }
        self.archive_retention_days = next;
        app.update(cx, |state: &mut AppState, cx| {
            state.pending_action =
                Some(crate::SettingsAction::UpdateArchiveRetentionDays(next).into());
            cx.notify();
        })
        .ok();
        cx.notify();
    }

    fn push_cleanup_paths(
        &self,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let paths = self.cleanup_paths.clone();
        app.update(cx, |state: &mut AppState, cx| {
            state.pending_action = Some(crate::SettingsAction::UpdateCleanupPaths(paths).into());
            cx.notify();
        })
        .ok();
    }

    fn commit_draft(
        &mut self,
        value: String,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return;
        }
        if !self.cleanup_paths.iter().any(|p| p == trimmed) {
            self.cleanup_paths.push(trimmed.to_string());
            self.push_cleanup_paths(app, cx);
        }
        cx.notify();
    }

    fn remove_path(
        &mut self,
        idx: usize,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        if idx < self.cleanup_paths.len() {
            self.cleanup_paths.remove(idx);
            self.push_cleanup_paths(app, cx);
            cx.notify();
        }
    }

    fn push_git_pull(&self, app: &WeakEntity<AppState>, cx: &mut Context<SettingsWindowState>) {
        let value = self.git_pull_before_new_session;
        app.update(cx, |state: &mut AppState, cx| {
            state.pending_action =
                Some(crate::SettingsAction::UpdateGitPullBeforeNewSession(value).into());
            cx.notify();
        })
        .ok();
    }

    fn push_promote(&self, app: &WeakEntity<AppState>, cx: &mut Context<SettingsWindowState>) {
        let value = self.promote_attention_sessions;
        app.update(cx, |state: &mut AppState, cx| {
            state.pending_action =
                Some(crate::SettingsAction::UpdatePromoteAttentionSessions(value).into());
            cx.notify();
        })
        .ok();
    }

    fn push_keep_awake(&self, app: &WeakEntity<AppState>, cx: &mut Context<SettingsWindowState>) {
        let value = self.keep_awake_while_working;
        app.update(cx, |state: &mut AppState, cx| {
            state.pending_action = Some(crate::SettingsAction::UpdateKeepAwake(value).into());
            cx.notify();
        })
        .ok();
    }

    fn push_continue_interrupted(
        &self,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let value = self.continue_interrupted_sessions;
        app.update(cx, |state: &mut AppState, cx| {
            state.pending_action =
                Some(crate::SettingsAction::UpdateContinueInterrupted(value).into());
            cx.notify();
        })
        .ok();
    }

    fn push_usage_counting(
        &self,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let value = self.usage_counting_enabled;
        app.update(cx, |state: &mut AppState, cx| {
            state.pending_action = Some(crate::SettingsAction::UpdateUsageCounting(value).into());
            cx.notify();
        })
        .ok();
    }

    pub(super) fn render(&self, cx: &mut Context<SettingsWindowState>) -> impl IntoElement {
        let mut list = div().flex().flex_col().w_full().gap(px(4.0));
        for (idx, path) in self.cleanup_paths.iter().enumerate() {
            let row = div()
                .flex()
                .flex_row()
                .w_full()
                .min_w(px(0.0))
                .items_center()
                .gap(px(8.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(theme().bg_surface)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.0))
                        .text_color(theme().text_primary)
                        .child(path.clone()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("cleanup-remove-{idx}")))
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(theme().bg_raised))
                        .child(icon(icons::X, 12.0, theme().text_faint))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.sessions.remove_path(idx, &this.app, cx);
                            }),
                        ),
                );
            list = list.child(row);
        }

        let input = input_frame(self.draft_input.clone());

        let pull_enabled = self.git_pull_before_new_session;
        let pull_toggle = div()
            .id("git-pull-toggle")
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.sessions.git_pull_before_new_session =
                        !this.sessions.git_pull_before_new_session;
                    this.sessions.push_git_pull(&this.app, cx);
                    cx.notify();
                }),
            )
            .child(toggle_switch("git-pull-knob", pull_enabled))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme().text_primary)
                    .child("Run `git pull` on source before creating a new session"),
            );

        let promote_enabled = self.promote_attention_sessions;
        let promote_toggle = div()
            .id("promote-attention-toggle")
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.sessions.promote_attention_sessions =
                        !this.sessions.promote_attention_sessions;
                    this.sessions.push_promote(&this.app, cx);
                    cx.notify();
                }),
            )
            .child(toggle_switch("promote-knob", promote_enabled))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme().text_primary)
                    .child("Move attention-needed sessions to top of list"),
            );

        let keep_awake_enabled = self.keep_awake_while_working;
        let keep_awake_toggle = div()
            .id("keep-awake-toggle")
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.sessions.keep_awake_while_working =
                        !this.sessions.keep_awake_while_working;
                    this.sessions.push_keep_awake(&this.app, cx);
                    cx.notify();
                }),
            )
            .child(toggle_switch("keep-awake-knob", keep_awake_enabled))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme().text_primary)
                    .child("Keep this Mac awake while sessions are working"),
            );

        let continue_enabled = self.continue_interrupted_sessions;
        let continue_toggle = div()
            .id("continue-interrupted-toggle")
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.sessions.continue_interrupted_sessions =
                        !this.sessions.continue_interrupted_sessions;
                    this.sessions.push_continue_interrupted(&this.app, cx);
                    cx.notify();
                }),
            )
            .child(toggle_switch("continue-interrupted-knob", continue_enabled))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme().text_primary)
                    .child("Continue interrupted sessions after a restart"),
            );

        let usage_enabled = self.usage_counting_enabled;
        let usage_toggle = div()
            .id("usage-counting-toggle")
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.sessions.usage_counting_enabled = !this.sessions.usage_counting_enabled;
                    this.sessions.push_usage_counting(&this.app, cx);
                    cx.notify();
                }),
            )
            .child(toggle_switch("usage-counting-knob", usage_enabled))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme().text_primary)
                    .child("Count time spent on each tab (stays on this Mac)"),
            );

        let days = self.archive_retention_days;
        let retention_upper = MAX_RETENTION_DAYS_IN_UI.max(days);
        let stepper_button = |id: &'static str, label: &'static str, enabled: bool| {
            let base = div()
                .id(SharedString::from(id))
                .w(px(28.0))
                .h(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .border_1()
                .border_color(theme().border_default)
                .bg(theme().bg_sunken)
                .text_size(px(14.0))
                .text_color(if enabled {
                    theme().text_primary
                } else {
                    theme().text_dim
                })
                .child(label);
            if enabled {
                base.cursor_pointer().hover(|s| s.bg(theme().bg_raised))
            } else {
                base.hover(|s| s)
            }
        };
        let retention_minus = stepper_button("archive-retention-minus", "−", days > 1)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.sessions.adjust_retention(-1, &this.app, cx);
                }),
            );
        let retention_plus = stepper_button("archive-retention-plus", "+", days < retention_upper)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.sessions.adjust_retention(1, &this.app, cx);
                }),
            );
        let retention_readout = div()
            .min_w(px(64.0))
            .h(px(24.0))
            .px(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .bg(theme().bg_surface)
            .text_size(px(12.0))
            .text_color(theme().text_primary)
            .child(if days == 1 {
                "1 day".to_string()
            } else {
                format!("{days} days")
            });
        let retention_row = labeled_row(
            "Keep archives for",
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(retention_minus)
                .child(retention_readout)
                .child(retention_plus),
        );

        let add_button = div()
            .id("cleanup-add")
            .cursor_pointer()
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(theme().accent)
            .text_size(px(12.0))
            .text_color(theme().text_on_accent)
            .hover(|s| s.bg(theme().lavender))
            .child("Add")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    let value = this.sessions.draft_input.read(cx).text().to_string();
                    this.sessions.commit_draft(value, &this.app, cx);
                    this.sessions
                        .draft_input
                        .update(cx, |i, cx| i.set_text_silent("", cx));
                }),
            );

        div()
            .id("sessions-pane")
            // The section fills the window and scrolls inside it. Without
            // `min_h`, `min-height: auto` stops this flex item shrinking below
            // its content, so it lays out at content height — taller than the
            // window — and `overflow_y_scroll` above has nothing to scroll,
            // leaving the lower fields clipped and unreachable. See DEV-399.
            .h_full()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            // Horizontal stays clipped as before; vertical scrolls so a short
            // window can still reach the bottom of the section (DEV-399).
            .overflow_x_hidden()
            .overflow_y_scroll()
            .p(px(20.0))
            .gap(px(12.0))
            .child(section_title("Sessions"))
            .child(
                card()
                    .child(pull_toggle)
                    .child(promote_toggle)
                    .child(keep_awake_toggle)
                    .child(continue_toggle)
                    .child(usage_toggle),
            )
            .child(section_note(
                "Keep awake stops the Mac idling into sleep while any session \
                     is running or waiting for input. The display still sleeps.",
            ))
            .child(section_note(
                "Continue interrupted sessions: when a quit or restart cuts \
                     sessions off mid-task, Allele reopens them and asks each to \
                     carry on, three at a time. A session you type into first is \
                     left to you. Quit and update always continues them.",
            ))
            .child(section_note(
                "Tab usage counts seconds each tab, the Changes panel and the \
                     Scratch Pad are visible while Allele is focused. Totals are \
                     in ~/.allele/tab-usage.json and are never sent anywhere.",
            ))
            .child(card().child(retention_row))
            .child(section_note(
                "Discarded sessions are kept as archives you can restore. After \
                     this many days each archive is deleted for good, together \
                     with its copy in ~/.allele/trash. Checked at launch and \
                     hourly.",
            ))
            .child(section_note(
                "Cleanup paths — deleted from each new session clone. \
                     Useful for stale runtime files that the parent working \
                     tree left behind (e.g. .overmind.sock, \
                     tmp/pids/server.pid).",
            ))
            .child(
                card().child(list.w_full()).child(
                    div()
                        .flex()
                        .flex_row()
                        .w_full()
                        .min_w(px(0.0))
                        .gap(px(8.0))
                        .items_center()
                        .child(input)
                        .child(add_button),
                ),
            )
    }
}
