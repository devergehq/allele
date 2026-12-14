//! Closing a workspace, and quitting (W8).
//!
//! ```text
//!   close (✕, ⇧⌘W, the menu) ── working or waiting? ── no ──▶ suspend, close
//!                                     │ yes
//!                                     ▼
//!                      "Close PropertyNow?"  Cancel │ Close PropertyNow
//!
//!   ⌘Q ── any agent up in any window? ── no ──▶ write, exit
//!                │ yes
//!                ▼
//!   one "Quit Allele?" over the window in front, totalling every window
//! ```
//!
//! Closing a window is quitting for that workspace alone: its sessions stop
//! and those the tick says reopen when it is next opened (DEV-1449), the
//! tick remembered per workspace in its state file. A workspace with only
//! finished or idle sessions just closes, as W8 draws it; quit keeps asking
//! whenever any agent is up, as it always has.
//!
//! Every workspace open at an orderly quit is written to
//! `reopen-workspaces.json` ([`remember`]), and the next launch opens each
//! in a window of its own ([`reopen_at_launch`]).

use std::path::PathBuf;

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::chrome;
use crate::app_state::AppState;
use crate::session::SessionStatus;
use crate::theme::theme;

/// A window's sessions by what their agent is doing. Sessions with no agent
/// up (done, suspended) are not counted: closing changes nothing for them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub(crate) running: usize,
    pub(crate) waiting: usize,
    pub(crate) finished: usize,
    pub(crate) idle: usize,
}

impl Tally {
    pub(crate) fn add(&mut self, status: SessionStatus) {
        match status {
            SessionStatus::Running => self.running += 1,
            SessionStatus::AwaitingInput => self.waiting += 1,
            SessionStatus::ResponseReady => self.finished += 1,
            SessionStatus::Idle => self.idle += 1,
            SessionStatus::Done | SessionStatus::Suspended => {}
        }
    }

    /// The tally of every session in `state`.
    pub(crate) fn of(state: &AppState) -> Self {
        let mut t = Self::default();
        for s in state.projects.iter().flat_map(|p| &p.sessions) {
            t.add(s.status);
        }
        t
    }

    /// Every session whose agent is up: what closing stops.
    pub(crate) fn total(&self) -> usize {
        self.running + self.waiting + self.finished + self.idle
    }

    /// Something is working or waiting on you, so closing asks first.
    pub(crate) fn needs_confirm(&self) -> bool {
        self.running + self.waiting > 0
    }

    fn parts(&self) -> Vec<(usize, &'static str)> {
        [
            (self.running, "running"),
            (self.waiting, "waiting on you"),
            (self.finished, "finished"),
            (self.idle, "idle"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .collect()
    }

    /// "1 running · 2 waiting on you · 3 finished", for a quit row.
    pub(crate) fn short(&self) -> String {
        let parts = self.parts();
        if parts.is_empty() {
            return "nothing running".into();
        }
        parts
            .iter()
            .map(|(n, what)| format!("{n} {what}"))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// "1 session is running, 3 are finished and 4 are idle. Closing stops
    /// all 8.", for the close confirmation.
    pub(crate) fn sentence(&self) -> String {
        let parts = self.parts();
        let mut phrases: Vec<String> = Vec::new();
        for (i, (n, what)) in parts.iter().enumerate() {
            let verb = if *n == 1 { "is" } else { "are" };
            phrases.push(if i == 0 {
                format!("{} {verb} {what}", chrome::count(*n, "session"))
            } else {
                format!("{n} {verb} {what}")
            });
        }
        let listed = match phrases.len() {
            0 => return "No session is running.".into(),
            1 => phrases.remove(0),
            _ => {
                let last = phrases.pop().unwrap_or_default();
                format!("{} and {last}", phrases.join(", "))
            }
        };
        let stops = match self.total() {
            1 => "Closing stops it.".to_string(),
            n => format!("Closing stops all {n}."),
        };
        format!("{listed}. {stops}")
    }
}

/// "Quit Allele?"'s line under the title.
pub(crate) fn quit_summary(workspaces: usize, sessions: usize) -> String {
    let stops = format!("Quitting stops {}.", chrome::count(sessions, "session"));
    if workspaces > 1 {
        format!("{workspaces} workspaces are open. {stops}")
    } else {
        stops
    }
}

/// The record of the workspaces to reopen at launch, in the order to open
/// them: the one that was in front last.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ReopenWorkspaces {
    #[serde(default)]
    pub(crate) workspaces: Vec<PathBuf>,
}

/// Write the workspaces to reopen at the next launch, in the order to open
/// them. An empty list removes the record, so a quit with nothing open
/// leaves nothing behind.
pub(crate) fn remember(files: Vec<PathBuf>) {
    let Some(path) = crate::paths::reopen_workspaces_file() else {
        return;
    };
    remember_at(&path, files);
}

fn remember_at(path: &std::path::Path, files: Vec<PathBuf>) {
    if files.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    let record = ReopenWorkspaces { workspaces: files };
    let write = serde_json::to_string_pretty(&record)
        .map_err(std::io::Error::other)
        .and_then(|text| {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, text)?;
            std::fs::rename(&tmp, path)
        });
    if let Err(e) = write {
        warn!("could not write {}: {e}", path.display());
    }
}

/// Read and remove the record: whatever happens next, it is used once, so a
/// workspace that crashes Allele as it opens is not opened again and again.
fn take_at(path: &std::path::Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let _ = std::fs::remove_file(path);
    match serde_json::from_str::<ReopenWorkspaces>(&text) {
        Ok(r) => r.workspaces,
        Err(e) => {
            warn!("{} is not a list of workspaces ({e})", path.display());
            Vec::new()
        }
    }
}

/// At launch: open every workspace that was open at the last orderly quit,
/// each in its own window. Returns whether any opened; when none did, the
/// caller shows the welcome window.
pub(crate) fn reopen_at_launch(cx: &mut App) -> bool {
    let Some(path) = crate::paths::reopen_workspaces_file() else {
        return false;
    };
    let mut opened = false;
    for file in take_at(&path) {
        match crate::startup::window::open_workspace(cx, &file) {
            Ok(_) => opened = true,
            Err(e) => warn!("could not reopen workspace {}: {e}", file.display()),
        }
    }
    opened
}

/// The workspace files to reopen, given every open window's file and tick,
/// most recently active first: those ticked, in the order to open them (the
/// front one last, so it ends in front).
pub(crate) fn to_reopen(windows: Vec<(Option<PathBuf>, bool)>) -> Vec<PathBuf> {
    windows
        .into_iter()
        .rev()
        .filter(|(_, tick)| *tick)
        .filter_map(|(file, _)| file)
        .collect()
}

impl AppState {
    /// This window's file and its reopen tick, for [`to_reopen`].
    pub(crate) fn reopen_entry(&self) -> (Option<PathBuf>, bool) {
        (
            self.workspace.as_ref().map(|o| o.file.clone()),
            self.reopen.tick(),
        )
    }

    /// The close confirmation (W8 1), over the main area, or `None`.
    pub(crate) fn render_close_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.workspace_ui.confirming_close {
            return None;
        }
        let t = theme();
        let name = self
            .workspace
            .as_ref()
            .map_or("All projects".to_string(), |o| o.workspace.name.clone());
        let colour = self
            .workspace
            .as_ref()
            .and_then(|o| o.workspace.colour_rgb());
        let tally = Tally::of(self);
        let reopening = self.quit_banner_ids().len();
        let up: Vec<(String, String, SessionStatus)> = self
            .projects
            .iter()
            .flat_map(|p| p.sessions.iter().map(move |s| (p, s)))
            .filter(|(_, s)| crate::reopen::counts_as_running(s.status))
            .map(|(p, s)| (p.name.clone(), s.label.clone(), s.status))
            .collect();
        let shown = 6;
        let more = up.len().saturating_sub(shown);

        let list = div()
            .p(px(10.0))
            .rounded(px(6.0))
            .bg(t.bg_base)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .children(up.into_iter().take(shown).map(|(project, label, status)| {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(11.0))
                    .text_color(t.text_secondary)
                    .child(crate::icon::icon(status.icon_name(), 11.0, status.color()))
                    .child(format!("{project} / {label}"))
            }))
            .when(more > 0, |d| {
                d.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(t.text_faint)
                        .child(format!("and {more} more")),
                )
            });

        let tick = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(self.render_reopen_tick(reopening, cx))
            .child(
                div()
                    .pl(px(22.0))
                    .text_size(px(10.0))
                    .text_color(t.text_faint)
                    .child("Remembered for this workspace"),
            );

        let card =
            chrome::card("close-card", 440.0)
                .child(
                    div()
                        .p(px(18.0))
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(chrome::dot(colour, 8.0))
                                .child(chrome::title(format!("Close {name}?"))),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(t.text_secondary)
                                .child(format!(
                                    "{} Their work stays in their folders.",
                                    tally.sentence()
                                )),
                        )
                        .child(list)
                        .child(tick),
                )
                .child(
                    chrome::footer()
                        .child(div().flex_1())
                        .child(chrome::button("close-cancel", "Cancel", false).on_click(
                            cx.listener(|this: &mut Self, _, _, cx| {
                                this.workspace_ui.confirming_close = false;
                                cx.notify();
                            }),
                        ))
                        .child(
                            chrome::button("close-confirm", format!("Close {name}"), true)
                                .on_click(cx.listener(|this: &mut Self, _, window, cx| {
                                    this.workspace_ui.confirming_close = false;
                                    crate::startup::window::close_now(this, window, cx);
                                })),
                        ),
                );

        Some(
            deferred(
                chrome::backdrop("close-backdrop")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this: &mut Self, _, _, cx| {
                            this.workspace_ui.confirming_close = false;
                            cx.notify();
                        }),
                    )
                    .child(card),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// The quit confirmation (W8 2): one dialog over the window in front,
    /// totalling every open window, or `None`.
    pub(crate) fn render_quit_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.confirming.quit {
            return None;
        }
        let t = theme();
        // This window first, then the others, most recently used first.
        let mut rows: Vec<(String, Option<u32>, Tally)> = vec![(
            self.workspace
                .as_ref()
                .map_or("All projects".to_string(), |o| o.workspace.name.clone()),
            self.workspace
                .as_ref()
                .and_then(|o| o.workspace.colour_rgb()),
            Tally::of(self),
        )];
        let mut sessions = self.quit_banner_ids().len();
        for other in crate::open_windows::others(cx) {
            let other = other.read(cx);
            sessions += other.quit_banner_ids().len();
            rows.push((
                other
                    .workspace
                    .as_ref()
                    .map_or("All projects".to_string(), |o| o.workspace.name.clone()),
                other
                    .workspace
                    .as_ref()
                    .and_then(|o| o.workspace.colour_rgb()),
                Tally::of(other),
            ));
        }
        let windows = rows.len();

        let list = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .children(
                rows.into_iter()
                    .enumerate()
                    .map(|(i, (name, colour, tally))| {
                        div()
                            .id(("quit-row", i))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .bg(t.bg_base)
                            .child(chrome::dot(colour, 8.0))
                            .child(div().w(px(120.0)).text_size(px(12.0)).child(name))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(11.0))
                                    .text_color(if tally.needs_confirm() {
                                        t.attention
                                    } else {
                                        t.text_faint
                                    })
                                    .child(tally.short()),
                            )
                    }),
            );

        let reopen_label = if windows > 1 {
            format!("Reopen these {windows} workspaces, and their sessions, next launch")
        } else {
            "Reopen this workspace, and its sessions, next launch".to_string()
        };
        let tick = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                crate::reopen::ui::tick_box("quit-reopen-tick", reopen_label, self.reopen.tick())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this: &mut Self, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_reopen_tick(cx);
                        }),
                    ),
            )
            .child(
                div()
                    .pl(px(22.0))
                    .text_size(px(10.0))
                    .text_color(t.text_faint)
                    .child("Each reopens in its own window, as it was"),
            )
            // One quit's opt-out from carrying on (DEV-1499).
            .children(self.render_carry_on_tick(cx));

        let card = chrome::card("quit-card", 460.0)
            .child(
                div()
                    .p(px(18.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(chrome::title("Quit Allele?"))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(t.text_secondary)
                            .child(quit_summary(windows, sessions)),
                    )
                    .child(list)
                    .child(tick),
            )
            .child(
                chrome::footer()
                    .child(div().flex_1())
                    .child(chrome::button("quit-cancel-btn", "Cancel", false).on_click(
                        cx.listener(|this: &mut Self, _, _, cx| {
                            this.confirming.quit = false;
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .id("quit-confirm-btn")
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .text_size(px(12.0))
                            .cursor_pointer()
                            .bg(t.tint_danger)
                            .text_color(t.danger)
                            .hover(|s| s.bg(t.tint_danger_hover))
                            .child("Quit Allele")
                            .on_click(cx.listener(|this: &mut Self, _, _, cx| {
                                this.confirming.quit = false;
                                this.quit_every_window(cx);
                            })),
                    ),
            );

        Some(
            deferred(
                chrome::backdrop("quit-backdrop")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this: &mut Self, _, _, cx| {
                            this.confirming.quit = false;
                            cx.notify();
                        }),
                    )
                    .child(card),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{quit_summary, remember_at, take_at, to_reopen, Tally};
    use crate::session::SessionStatus as S;
    use std::path::PathBuf;

    fn tally(list: &[S]) -> Tally {
        let mut t = Tally::default();
        for s in list {
            t.add(*s);
        }
        t
    }

    /// ISC-23: only finished or idle sessions close without asking.
    #[test]
    fn only_working_or_waiting_sessions_make_closing_ask() {
        assert!(!tally(&[]).needs_confirm());
        assert!(!tally(&[S::Idle, S::ResponseReady, S::Done, S::Suspended]).needs_confirm());
        assert!(tally(&[S::Running]).needs_confirm());
        assert!(tally(&[S::AwaitingInput]).needs_confirm());
    }

    /// ISC-24: the confirmation names the count, as W8 words it.
    #[test]
    fn the_confirmation_names_what_closing_stops() {
        let mut list = vec![S::Running];
        list.extend([S::ResponseReady; 3]);
        list.extend([S::Idle; 4]);
        list.push(S::Suspended);
        assert_eq!(
            tally(&list).sentence(),
            "1 session is running, 3 are finished and 4 are idle. Closing stops all 8."
        );
        assert_eq!(
            tally(&[S::Running]).sentence(),
            "1 session is running. Closing stops it."
        );
        assert_eq!(
            tally(&[S::Running, S::Running, S::AwaitingInput]).sentence(),
            "2 sessions are running and 1 is waiting on you. Closing stops all 3."
        );
    }

    /// ISC-26: the quit dialog totals every window.
    #[test]
    fn quit_totals_every_workspace() {
        assert_eq!(
            quit_summary(2, 17),
            "2 workspaces are open. Quitting stops 17 sessions."
        );
        assert_eq!(quit_summary(1, 1), "Quitting stops 1 session.");
        let mut list = vec![S::Running, S::Running];
        list.extend([S::AwaitingInput; 2]);
        list.extend([S::ResponseReady; 3]);
        list.extend([S::Idle; 2]);
        assert_eq!(
            tally(&list).short(),
            "2 running · 2 waiting on you · 3 finished · 2 idle"
        );
    }

    /// ISC-27: what reopens is every ticked workspace, the front one last;
    /// the all-projects window (no file) is not one of them.
    #[test]
    fn the_ticked_workspaces_reopen_with_the_front_one_last() {
        let f = |s: &str| Some(PathBuf::from(format!("/w/{s}/workspace.toml")));
        let files = to_reopen(vec![
            (f("front"), true),
            (None, true),
            (f("unticked"), false),
            (f("back"), true),
        ]);
        assert_eq!(files, [f("back").unwrap(), f("front").unwrap()]);
    }

    /// ISC-27: the record survives one read and no more, and an empty list
    /// leaves no file behind.
    #[test]
    fn the_record_is_read_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reopen-workspaces.json");
        let files = vec![
            PathBuf::from("/w/a/workspace.toml"),
            PathBuf::from("/w/b/workspace.toml"),
        ];
        remember_at(&path, files.clone());
        assert_eq!(take_at(&path), files);
        assert!(take_at(&path).is_empty(), "used once");
        remember_at(&path, files);
        remember_at(&path, Vec::new());
        assert!(!path.exists());
    }

    mod window {
        use std::path::PathBuf;
        use std::time::{Duration, SystemTime};

        use gpui::TestAppContext;

        use crate::app_state::fixture::Fixture;
        use crate::project::Project;
        use crate::session::{Orchestration, Session, SessionStatus};

        fn workspace_with(statuses: &[SessionStatus], cx: &mut TestAppContext) -> Fixture {
            let mut p = Project::new("alpha".into(), PathBuf::from("/tmp/alpha"));
            for (i, status) in statuses.iter().enumerate() {
                let now = SystemTime::now();
                let mut s = Session::suspended_from_persisted(
                    format!("s{i}"),
                    format!("s{i}"),
                    now,
                    now,
                    Duration::ZERO,
                    None,
                    Orchestration::Full,
                );
                s.status = *status;
                p.sessions.push(s);
            }
            Fixture::with_projects(vec![p], cx)
        }

        fn statuses(fx: &Fixture, cx: &mut TestAppContext) -> Vec<SessionStatus> {
            fx.update(cx, |state, _, _| {
                state.projects[0]
                    .sessions
                    .iter()
                    .map(|s| s.status)
                    .collect()
            })
        }

        /// ISC-23: nothing working or waiting, so the window may close at
        /// once, with no dialog, and an orderly close is recorded.
        #[gpui::test]
        fn idle_and_finished_sessions_close_without_asking(cx: &mut TestAppContext) {
            let fx = workspace_with(&[SessionStatus::Idle, SessionStatus::ResponseReady], cx);
            let (closes, asking) = fx.update(cx, |state, window, cx| {
                let closes = crate::startup::window::request_close(state, window, cx);
                (closes, state.workspace_ui.confirming_close)
            });
            assert!(closes);
            assert!(!asking);
            let quit = fx.state.snapshot().reopen.and_then(|r| r.quit);
            assert_eq!(
                quit.map(|q| q.ids.len()),
                Some(2),
                "both reopen when the workspace next opens"
            );
        }

        /// ISC-24, ISC-25: a running session makes closing ask; until it is
        /// answered nothing is stopped or recorded, and Cancel leaves every
        /// session as it was.
        #[gpui::test]
        fn a_running_session_makes_closing_ask_and_cancel_keeps_it(cx: &mut TestAppContext) {
            let before = [
                SessionStatus::Running,
                SessionStatus::AwaitingInput,
                SessionStatus::Idle,
            ];
            let fx = workspace_with(&before, cx);
            let (closes, asking) = fx.update(cx, |state, window, cx| {
                let closes = crate::startup::window::request_close(state, window, cx);
                (closes, state.workspace_ui.confirming_close)
            });
            assert!(!closes, "the window stays open");
            assert!(asking, "the confirmation is up");
            let text = fx.update(cx, |state, _, _| super::Tally::of(state).sentence());
            assert!(
                text.starts_with("1 session is running, 1 is waiting on you"),
                "{text}"
            );
            // Cancel.
            fx.update(cx, |state, _, _| {
                state.workspace_ui.confirming_close = false
            });
            assert_eq!(statuses(&fx, cx), before);
            assert!(
                fx.state.snapshot().reopen.and_then(|r| r.quit).is_none(),
                "no close was recorded"
            );
            cx.update(|cx| assert_eq!(crate::open_windows::count(cx), 1));
        }
    }
}
