//! The side panel of the Session tab (DEV-1914): what needs the user, what the
//! session is for and where it is, and what it has made so far.
//!
//! The panel asks the tools about the session it shows and only while it is
//! shown. What it draws comes from [`made`], which knows nothing about windows.

mod floor;
pub(crate) mod made;
mod now;

use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use crate::app_state::{AppState, MainTab};
use crate::catch_up::facts::{TerminalAsk, WantsNow};
use crate::decisions::{ago, Decision};
use crate::rich::document::{BlockId, FloorNotice};
use crate::terminal::question_menu::{self, Menu};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::{theme, FONT_UI};
use made::{Asked, Opens, Row, Tone};

const WIDTH: f32 = 320.0;

/// How old an answer may get while the panel is on screen.
const ASK_AGAIN: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct SessionPanelState {
    /// What was last asked, and when.
    asked: Option<(Asked, Instant)>,
    /// Whether an answer to `asked` is on its way.
    waiting: bool,
    /// The answer, and the session it is about.
    made: Option<(String, Vec<Row>, floor::Posts)>,
    view: View,
    /// What is unfolded in the Floor view, and for which session.
    unfolded: Option<(String, Unfolded)>,
    /// The purpose being typed, and the session it is for.
    typing: Option<(String, Entity<TextInput>)>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum View {
    #[default]
    Now,
    Floor,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Unfolded {
    /// The notice shown in full.
    notice: Option<BlockId>,
    /// Whether all notices with nothing to do are listed.
    all: bool,
    /// Whether all the posts that were fetched are listed.
    posts: bool,
}

/// How many notices with nothing to do are listed before "Show more".
const FEW: usize = 8;

/// The same for the session's own posts, which are longer.
const FEW_POSTS: usize = 3;

/// Whether to ask now.
fn due(last: Option<&(Asked, Instant)>, waiting: bool, asking: &Asked, now: Instant) -> bool {
    match last {
        None => true,
        Some((asked, at)) => asked != asking || (!waiting && now >= *at + ASK_AGAIN),
    }
}

/// Whether `width` holds the panel and still leaves the conversation enough
/// room to read.
pub(crate) fn fits(width: f32, font_size: f32) -> bool {
    let conversation = f32::from(crate::rich::column::terminal_room(font_size));
    width - WIDTH >= conversation + 24.0
}

/// Ask again now and then while a panel is on screen, also when nothing else
/// redraws the window.
pub(crate) fn spawn_poller(cx: &mut Context<AppState>) {
    cx.spawn(async move |this, cx| loop {
        cx.background_executor().timer(Duration::from_secs(5)).await;
        let polled = this.update(cx, |state: &mut AppState, cx| {
            // Nobody is looking while another app is in front.
            if cx.active_window().is_some() {
                state.ensure_session_panel_fresh(cx);
            }
        });
        if polled.is_err() {
            break;
        }
    })
    .detach();
}

impl AppState {
    /// Width of the main column: what the side bars leave.
    pub(crate) fn main_column_width(&self, window: &Window) -> f32 {
        let mut width = f32::from(window.viewport_size().width);
        if self.sidebar.visible {
            width -= self.sidebar.width;
        }
        if self.right_panel.visible {
            width -= self.right_panel.width;
        }
        width
    }

    /// What to ask for the active session, or `None` while the panel is not
    /// what the user is looking at.
    fn session_panel_asks(&self, cx: &App) -> Option<Asked> {
        if self.main_tab != MainTab::Session || !self.user_settings.session_panel_visible {
            return None;
        }
        let session = self.active_session()?;
        let view = self.rich_view_at(self.active?)?;
        Some(Asked {
            session_id: session.id.clone(),
            claude_session_id: session.claude_session_id().to_string(),
            clone: session.clone_path.clone(),
            pull_requests: view.read(cx).pull_requests().to_vec(),
        })
    }

    /// Ask the tools about the active session, unless a recent answer is
    /// there or on its way.
    fn ensure_session_panel_fresh(&mut self, cx: &mut Context<Self>) {
        let Some(asking) = self.session_panel_asks(cx) else {
            return;
        };
        let panel = &mut self.session_panel;
        let now = Instant::now();
        if !due(panel.asked.as_ref(), panel.waiting, &asking, now) {
            return;
        }
        panel.asked = Some((asking.clone(), now));
        panel.waiting = true;
        self.refresh_changes(cx);
        cx.spawn(async move |this, cx| {
            let (asked, (rows, posts)) = cx
                .background_executor()
                .spawn(async move {
                    let made = made::gather(&asking);
                    (asking, made)
                })
                .await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.session_panel_answered(asked, rows, posts);
                cx.notify();
            });
        })
        .detach();
    }

    fn session_panel_answered(&mut self, asked: Asked, rows: Vec<Row>, posts: floor::Posts) {
        let panel = &mut self.session_panel;
        // Another session, or another pull request, has been asked about
        // since: that answer is the one to show.
        if panel.asked.as_ref().is_some_and(|(last, _)| *last == asked) {
            panel.waiting = false;
            panel.made = Some((asked.session_id, rows, posts));
        }
    }

    /// What a session has asked and nobody has answered. The same record the
    /// decisions list shows, so an answer given in either place clears both.
    fn questions_from(&self, session_id: &str) -> Vec<Decision> {
        let decisions = self.decisions.borrow();
        let open = decisions.book.open().into_iter();
        open.filter(|d| d.session_id == session_id)
            .cloned()
            .collect()
    }

    /// Pick an option of the menu Claude has open. When that menu is not what
    /// the terminal shows, go there instead of typing into something else.
    fn answer_menu(
        &mut self,
        prompt_id: u64,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.active_session();
        let context = session.and_then(|s| s.attention_context.as_ref());
        // Another answer got there first.
        let Some(menu) = context.filter(|c| c.prompt_id == prompt_id) else {
            return cx.notify();
        };
        let menu = menu.menu.clone();
        let terminal = session.and_then(|s| s.terminal_view.clone());
        let key = menu.zip(terminal.as_ref()).and_then(|(menu, terminal)| {
            let pty = terminal.read(cx).pty()?;
            let term = pty.term.lock();
            question_menu::key(&term, &menu, ix)
        });
        let (Some(key), Some(terminal)) = (key, terminal) else {
            return self.open_active_terminal(window, cx);
        };
        terminal.read(cx).send_input(&[key]);
        let session = self.active.and_then(|at| {
            let project = self.projects.get_mut(at.project_idx)?;
            project.sessions.get_mut(at.session_idx)
        });
        if let Some(session) = session {
            session.resolve_permission_prompt(true);
        }
        cx.notify();
    }

    /// The panel, or `None` when it is hidden or `width` is too narrow.
    pub(crate) fn render_session_panel(
        &mut self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.user_settings.session_panel_visible || !fits(width, self.user_settings.font_size) {
            return None;
        }
        self.ensure_session_panel_fresh(cx);
        let session = self.active_session()?;
        let (session_id, clone) = (session.id.clone(), session.clone_path.clone());
        let wants = crate::catch_up::gather::wants_from_session(session);

        let mut asks: Vec<AnyElement> = Vec::new();
        if let WantsNow::Permission {
            purpose, target, ..
        } = &wants
        {
            asks.push(render_permission(purpose, target.as_deref(), cx));
        }
        if let WantsNow::TerminalOnly { ask } = &wants {
            let context = session.attention_context.as_ref();
            let menu = context.and_then(|c| Some((c.prompt_id, c.menu.as_ref()?)));
            asks.push(render_menu(*ask, menu, cx));
        }
        for question in self.questions_from(&session_id) {
            asks.push(render_question(&question, cx));
        }

        let made = self.session_panel.made.as_ref();
        let made = made.filter(|(id, ..)| *id == session_id);
        let view = self.active.and_then(|at| self.rich_view_at(at));
        if matches!(wants, WantsNow::Nothing { .. }) {
            let open = view.as_ref().and_then(|view| view.read(cx).open_question());
            asks.extend(open.map(|question| {
                let ask = needs_you(None).child(asked_for(question));
                ask.into_any_element()
            }));
        }
        let told = view.as_ref().map(|view| view.read(cx).floor_came());
        let line = made.and_then(|(.., posts)| floor::line(&told.unwrap_or_default(), posts));
        // Until the Floor has answered for this session, stay where the user is.
        let on_floor = self.session_panel.view == View::Floor && (line.is_some() || made.is_none());
        let tabs = (on_floor || line.is_some()).then(|| render_tabs(on_floor, cx));
        if on_floor {
            let notices = view.map(|view| view.read(cx).floor_notices());
            let posts = made.map(|(.., posts)| posts.clone());
            let unfolded = self.session_panel.unfolded.as_ref();
            let unfolded = unfolded.filter(|(id, _)| *id == session_id);
            let unfolded = unfolded.map(|(_, u)| *u).unwrap_or_default();
            let groups = render_floor(notices.unwrap_or_default(), posts, unfolded, cx);
            return Some(
                panel()
                    .children(tabs)
                    .children(asks)
                    .children(groups)
                    .into_any_element(),
            );
        }

        let frame = view.and_then(|view| view.read(cx).agent_status().cloned());
        let typed = session.purpose.as_deref();
        let purpose = now::purpose(typed, frame.as_ref());
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let unix = unix.map_or(0, |d| d.as_secs());
        let now = now::now(frame.as_ref(), session.status, &wants, unix);
        let typing = self.session_panel.typing.as_ref();
        let typing = typing.filter(|(id, _)| *id == session_id);
        let purpose = match typing {
            Some((_, input)) => Some(render_typing(input, cx)),
            None => purpose.map(|purpose| render_purpose(purpose, cx)),
        };

        let mut rows: Vec<Row> = made.map(|(_, rows, _)| rows.clone()).unwrap_or_default();
        if self.changes.repo_dir == clone {
            // Under the pull requests, as in the design.
            let at = rows.iter().take_while(|r| r.label.contains("ull request"));
            let at = at.count();
            rows.splice(at..at, made::files_changed(&self.changes));
        }
        let note = match (made, rows.is_empty()) {
            (None, _) => Some("Checking…"),
            (Some(_), true) => Some("Nothing yet."),
            (Some(_), false) => None,
        };

        Some(
            panel()
                .children(tabs)
                .children(asks)
                .children(purpose)
                .children(now.map(render_now))
                .child(
                    section()
                        .child(heading("Made so far", theme().text_secondary))
                        .children(
                            rows.into_iter()
                                .enumerate()
                                .map(|(ix, row)| render_row(ix, row, cx)),
                        )
                        .children(note.map(|note| div().text_color(theme().text_dim).child(note))),
                )
                .children(line.map(|line| render_floor_line(line, cx)))
                .into_any_element(),
        )
    }

    /// Change what is unfolded in the Floor view of the active session.
    fn unfold(&mut self, change: impl FnOnce(&mut Unfolded), cx: &mut Context<Self>) {
        let Some(id) = self.active_session().map(|s| s.id.clone()) else {
            return;
        };
        let now = self.session_panel.unfolded.take();
        let mut now = now.filter(|(of, _)| *of == id).unwrap_or_default().1;
        change(&mut now);
        self.session_panel.unfolded = Some((id, now));
        cx.notify();
    }

    /// Let the user type what the active session is for.
    fn type_purpose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_session() else {
            return;
        };
        let id = session.id.clone();
        let view = self.active.and_then(|at| self.rich_view_at(at));
        let frame = view.and_then(|view| view.read(cx).agent_status().cloned());
        let current = now::purpose(session.purpose.as_deref(), frame.as_ref());
        let current = current.map(|p| p.text).unwrap_or_default();
        let input = cx.new(|cx| TextInput::new(cx, current, "What is this session for?"));
        cx.subscribe(&input, |this: &mut Self, _input, event, cx| {
            if matches!(event, TextInputEvent::Submitted) {
                this.keep_typed_purpose(cx);
            }
        })
        .detach();
        window.focus(&input.focus_handle(cx), cx);
        self.session_panel.typing = Some((id, input));
        cx.notify();
    }

    fn keep_typed_purpose(&mut self, cx: &mut Context<Self>) {
        if let Some((id, input)) = self.session_panel.typing.take() {
            let text = input.read(cx).text().to_string();
            self.set_purpose(&id, &text);
        }
        cx.notify();
    }

    /// An empty one hands the purpose back to the agent.
    fn set_purpose(&mut self, session_id: &str, text: &str) {
        let text = text.trim();
        let mut sessions = self.projects.iter_mut().flat_map(|p| &mut p.sessions);
        if let Some(session) = sessions.find(|s| s.id == session_id) {
            session.purpose = (!text.is_empty()).then(|| text.to_string());
            self.mark_state_dirty();
        }
    }

    /// Shows or hides the panel, from the tab strip.
    pub(crate) fn render_session_panel_toggle(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.main_tab != MainTab::Session || self.active_session().is_none() {
            return None;
        }
        let shown = self.user_settings.session_panel_visible;
        let fits = fits(width, self.user_settings.font_size);
        let label = match (shown, fits) {
            (true, true) => "Hide panel",
            (true, false) => "Panel needs a wider window",
            (false, _) => "Show panel",
        };
        let usable = fits || !shown;
        Some(
            div()
                .id("session-panel-toggle")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .text_size(px(11.0))
                .text_color(theme().text_secondary)
                .child(label)
                .when(usable, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(theme().bg_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this: &mut Self, _e, _w, cx| {
                                this.toggle_session_panel();
                                cx.notify();
                            }),
                        )
                })
                .into_any_element(),
        )
    }

    fn toggle_session_panel(&mut self) {
        let shown = &mut self.user_settings.session_panel_visible;
        *shown = !*shown;
        self.mark_settings_dirty();
    }

    fn open_made(&mut self, opens: &Opens, cx: &mut Context<Self>) {
        match opens {
            Opens::Url(url) => self.platform.shell.open_url(url),
            Opens::ChangesPanel => {
                self.right_panel.visible = true;
                self.mark_settings_dirty();
                self.refresh_changes(cx);
            }
        }
        cx.notify();
    }
}

// ── Pieces ───────────────────────────────────────────────────────

fn panel() -> Stateful<Div> {
    div()
        .id("session-panel")
        .w(px(WIDTH))
        .h_full()
        .flex_shrink_0()
        .overflow_y_scroll()
        .bg(theme().bg_surface)
        .border_l_1()
        .border_color(theme().border_subtle)
        .font_family(FONT_UI)
        .text_size(px(12.0))
}

fn render_tabs(on_floor: bool, cx: &mut Context<AppState>) -> AnyElement {
    let tab = |id, label, view: View, on: bool, cx: &mut Context<AppState>| {
        link(id, label, cx, move |this, _w, cx| {
            this.session_panel.view = view;
            cx.notify();
        })
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .when(on, |d| {
            d.bg(theme().bg_raised).text_color(theme().text_primary)
        })
    };
    div()
        .w_full()
        .px(px(8.0))
        .py(px(6.0))
        .flex()
        .flex_row()
        .gap(px(4.0))
        .border_b_1()
        .border_color(theme().border_subtle)
        .child(tab("panel-tab-now", "Now", View::Now, !on_floor, cx))
        .child(tab("panel-tab-floor", "Floor", View::Floor, on_floor, cx))
        .into_any_element()
}

/// Quiet on purpose: the Floor never asks the user for anything.
fn render_floor_line(line: String, cx: &mut Context<AppState>) -> AnyElement {
    let line = section()
        .child(heading("Floor", theme().text_secondary))
        .child(wrapped(line, theme().text_dim));
    link("panel-floor-line", line, cx, |this, _w, cx| {
        this.session_panel.view = View::Floor;
        cx.notify();
    })
    .into_any_element()
}

fn render_floor(
    notices: Vec<FloorNotice>,
    posts: Option<floor::Posts>,
    unfolded: Unfolded,
    cx: &mut Context<AppState>,
) -> Vec<AnyElement> {
    let [led, during, idle] = floor::groups(notices);
    let mut groups = Vec::new();
    let count = |n: u64| div().text_color(theme().text_dim).child(n.to_string());
    for (name, group) in [
        ("Led to something", led),
        ("Arrived during other work", during),
    ] {
        if !group.is_empty() {
            let head = heading_row(name, count(group.len() as u64));
            let rows = group.into_iter().map(|notice| {
                let id = notice.id;
                notice_row(&notice, theme().text_primary)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this: &mut AppState, _e, _w, cx| {
                            let view = this.active.and_then(|at| this.rich_view_at(at));
                            if let Some(view) = view {
                                view.update(cx, |view, cx| view.show_block(id, cx));
                            }
                        }),
                    )
                    .into_any_element()
            });
            groups.push(
                section()
                    .child(head)
                    .children(rows.collect::<Vec<_>>())
                    .into_any_element(),
            );
        }
    }
    let posted = "Posted by this session";
    groups.extend(
        match posts {
            None => Some(section().child(wrapped("Checking…".into(), theme().text_dim))),
            Some(floor::Posts::Unreadable(why)) => Some(
                section()
                    .child(heading(posted, theme().text_secondary))
                    .child(wrapped(format!("Not shown: {why}"), theme().text_dim)),
            ),
            Some(floor::Posts::Known { count: all, newest }) if all > 0 => {
                let earlier = all.saturating_sub(newest.len() as u64);
                let few = if unfolded.posts {
                    newest.len()
                } else {
                    FEW_POSTS
                };
                let hidden = newest.len().saturating_sub(few);
                let more = (hidden > 0).then(|| {
                    let label = format!("Show {hidden} more");
                    link("panel-floor-posts", label, cx, |this, _w, cx| {
                        this.unfold(|now| now.posts = true, cx);
                    })
                    .text_color(theme().accent)
                });
                let rows = newest.into_iter().take(few).map(|post| {
                    let text = format!("{} #{}: {}", post.kind, post.id, floor::short(&post.body));
                    wrapped(text, theme().text_primary)
                });
                Some(
                    section()
                        .child(heading_row(posted, count(all)))
                        .children(rows)
                        .children(more)
                        .when(earlier > 0 && hidden == 0, |d| {
                            d.child(wrapped(format!("And {earlier} earlier"), theme().text_dim))
                        }),
                )
            }
            Some(_) => None,
        }
        .map(|section| section.into_any_element()),
    );
    if !idle.is_empty() {
        let hidden = if unfolded.all {
            0
        } else {
            idle.len().saturating_sub(FEW)
        };
        let shown = idle.len() - hidden;
        let head = heading_row("Read, nothing to do", count(idle.len() as u64));
        let rows: Vec<_> = idle
            .into_iter()
            .take(shown)
            .map(|notice| render_idle(notice, unfolded.notice, cx))
            .collect();
        let more = (hidden > 0).then(|| {
            let label = format!("Show {hidden} more");
            link("panel-floor-more", label, cx, |this, _w, cx| {
                this.unfold(|now| now.all = true, cx);
            })
            .text_color(theme().accent)
        });
        groups.push(
            section()
                .child(head)
                .children(rows)
                .children(more)
                .into_any_element(),
        );
    }
    groups
}

fn notice_row(notice: &FloorNotice, colour: Hsla) -> Stateful<Div> {
    div()
        .id(("panel-notice", notice.id))
        .w_full()
        .cursor_pointer()
        .hover(|s| s.bg(theme().bg_hover))
        .child(wrapped(floor::short(&floor::gist(&notice.notice)), colour))
}

/// A notice that is not in the conversation. A click shows it in full, with
/// what the session said to it.
fn render_idle(
    notice: FloorNotice,
    open: Option<BlockId>,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let id = notice.id;
    let open = open == Some(id);
    let reply = if notice.reply.is_empty() {
        "No reply.".to_string()
    } else {
        notice.reply.clone()
    };
    let row = notice_row(&notice, theme().text_dim).on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this: &mut AppState, _e, _w, cx| {
            this.unfold(|now| now.notice = (!open).then_some(id), cx);
        }),
    );
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(row)
        .when(open, |d| {
            d.child(
                div()
                    .w_full()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .bg(theme().bg_sunken)
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(wrapped(notice.notice, theme().text_secondary))
                    .child(heading("The session's reply", theme().text_secondary))
                    .child(wrapped(reply, theme().text_primary)),
            )
        })
        .into_any_element()
}

fn section() -> Div {
    div()
        .w_full()
        .px(px(15.0))
        .py(px(14.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .border_b_1()
        .border_color(theme().border_subtle)
}

fn heading(text: &'static str, colour: Hsla) -> Div {
    div()
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colour)
        .child(text)
}

/// A heading with something small at the other end of its line.
fn heading_row(text: &'static str, end: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_row()
        .justify_between()
        .child(heading(text, theme().text_secondary))
        .child(div().text_size(px(11.0)).child(end))
}

fn link(
    id: &'static str,
    label: impl IntoElement,
    cx: &mut Context<AppState>,
    act: impl Fn(&mut AppState, &mut Window, &mut Context<AppState>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .text_size(px(11.0))
        .text_color(theme().text_secondary)
        .cursor_pointer()
        .hover(|s| s.text_color(theme().text_primary))
        .child(label)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut AppState, _e, window, cx| {
                // Or the click would take the focus the text field just got.
                window.prevent_default();
                act(this, window, cx);
            }),
        )
}

fn wrapped(text: String, colour: Hsla) -> Div {
    div().w_full().min_w_0().text_color(colour).child(text)
}

fn render_purpose(purpose: now::Purpose, cx: &mut Context<AppState>) -> AnyElement {
    let edit = link("panel-purpose-edit", "Edit", cx, |this, window, cx| {
        this.type_purpose(window, cx);
    });
    section()
        .child(heading_row("Purpose", edit))
        .child(wrapped(purpose.text, theme().text_primary).text_size(px(13.0)))
        .when(purpose.typed, |d| {
            d.child(wrapped("Written by you".into(), theme().text_dim).text_size(px(11.0)))
        })
        .into_any_element()
}

fn render_typing(input: &Entity<TextInput>, cx: &mut Context<AppState>) -> AnyElement {
    let cancel = link("panel-purpose-cancel", "Cancel", cx, |this, _w, cx| {
        this.session_panel.typing = None;
        cx.notify();
    });
    let save = button("panel-purpose-save", "Save".into(), true).on_mouse_down(
        MouseButton::Left,
        cx.listener(|this: &mut AppState, _e, _w, cx| this.keep_typed_purpose(cx)),
    );
    section()
        .child(heading_row("Purpose", cancel))
        .child(
            div()
                .w_full()
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(theme().border_default)
                .bg(theme().bg_sunken)
                .overflow_hidden()
                .child(input.clone()),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(wrapped("Empty: the agent's own".into(), theme().text_dim))
                .child(save.flex_shrink_0()),
        )
        .into_any_element()
}

fn render_now(now: now::Now) -> AnyElement {
    let age = now.sent_at.map_or("age unknown".into(), ago);
    let state = if now.waits {
        theme().attention
    } else {
        theme().text_primary
    };
    let line = [now.step, now.progress];
    let line = line.into_iter().flatten().collect::<Vec<_>>().join(" · ");
    // What Allele sees is current, however old the agent's own words are.
    section()
        .child(heading_row(
            "Now",
            div().text_color(theme().text_dim).child(age),
        ))
        .child(wrapped(now.state.into(), state).text_size(px(13.0)))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .when(now.faded, |d| d.opacity(0.5))
                .when(!line.is_empty(), |d| {
                    d.child(wrapped(line, theme().text_secondary))
                })
                .children(
                    now.next
                        .map(|next| wrapped(format!("Next: {next}"), theme().text_secondary)),
                ),
        )
        .into_any_element()
}

fn needs_you(waiting: Option<String>) -> Div {
    let head = div()
        .flex()
        .flex_row()
        .justify_between()
        .child(heading("Needs you", theme().attention))
        .children(waiting.map(|text| {
            div()
                .text_size(px(11.0))
                .text_color(theme().text_secondary)
                .child(text)
        }));
    section().bg(theme().bg_attention).child(head)
}

fn asked_for(text: String) -> Div {
    div()
        .w_full()
        .min_w_0()
        .text_size(px(13.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme().text_primary)
        .child(text)
}

fn button(id: impl Into<ElementId>, label: String, main: bool) -> Stateful<Div> {
    let (bg, fg) = if main {
        (theme().accent, theme().text_on_accent)
    } else {
        (theme().bg_raised, theme().text_primary)
    };
    div()
        .id(id)
        .max_w_full()
        .px(px(9.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(bg)
        .text_size(px(12.0))
        .text_color(fg)
        .cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .child(label)
}

fn render_permission(
    purpose: &str,
    target: Option<&str>,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let answer = |id: &'static str, label: &str, allow: bool, cx: &mut Context<AppState>| {
        button(id, label.to_string(), allow).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut AppState, _e, _w, cx| {
                this.answer_active_permission(allow, cx);
            }),
        )
    };
    needs_you(None)
        .child(asked_for(format!("Claude wants to {purpose}")))
        .children(target.map(|target| {
            div()
                .w_full()
                .min_w_0()
                .max_h(px(120.0))
                .overflow_hidden()
                .font_family(crate::theme::FONT_MONO)
                .text_size(px(11.0))
                .text_color(theme().text_secondary)
                .child(target.to_string())
        }))
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(6.0))
                .child(answer("panel-allow", "Allow once", true, cx))
                .child(answer("panel-deny", "Deny", false, cx)),
        )
        .into_any_element()
}

/// Claude's own menu. Options are offered when one of them answers it;
/// everything else is answered in the Claude tab.
fn render_menu(
    ask: TerminalAsk,
    menu: Option<(u64, &Menu)>,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let text = match (ask, menu) {
        (_, Some((_, menu))) => menu.question.clone(),
        (TerminalAsk::Plan, None) => "Claude has a plan for you to approve".to_string(),
        (TerminalAsk::Question, None) => "Claude has a question for you".to_string(),
    };
    let more = menu.map_or(0, |(_, menu)| menu.more);
    let more = match more {
        0 => None,
        1 => Some("and 1 more question".to_string()),
        n => Some(format!("and {n} more questions")),
    };
    let picks = menu.into_iter().flat_map(|(prompt_id, menu)| {
        let options = menu.options.iter().enumerate();
        options.map(move |(ix, option)| (prompt_id, ix, option.clone()))
    });
    let mut buttons: Vec<_> = picks
        .map(|(prompt_id, ix, option)| {
            let name = SharedString::from(format!("panel-menu-{prompt_id}-{ix}"));
            button(name, option, false).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this: &mut AppState, _e, window, cx| {
                    this.answer_menu(prompt_id, ix, window, cx);
                }),
            )
        })
        .collect();
    let (label, main) = match (ask, buttons.is_empty()) {
        (TerminalAsk::Plan, _) => ("Read it in the Claude tab", true),
        (TerminalAsk::Question, true) => ("Answer in the Claude tab", true),
        (TerminalAsk::Question, false) => ("Something else\u{2026}", false),
    };
    buttons.push(
        button("panel-menu-open", label.to_string(), main).on_mouse_down(
            MouseButton::Left,
            cx.listener(|this: &mut AppState, _e, window, cx| {
                this.open_active_terminal(window, cx);
            }),
        ),
    );
    needs_you(None)
        .child(asked_for(text))
        .children(more.map(|more| div().text_color(theme().text_secondary).child(more)))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .children(buttons),
        )
        .into_any_element()
}

fn render_question(question: &Decision, cx: &mut Context<AppState>) -> AnyElement {
    let assumed = question.options.get(question.assumed);
    let options = question.options.iter().enumerate().map(|(ix, option)| {
        let id = question.id.clone();
        let name = SharedString::from(format!("panel-decision-{id}-{ix}"));
        button(name, option.clone(), ix == question.assumed).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut AppState, _e, _w, cx| {
                this.answer_decision(&id, ix, cx);
            }),
        )
    });
    let options: Vec<_> = options.collect();
    needs_you(Some(format!("asked {}", ago(question.posted_at))))
        .child(asked_for(question.question.clone()))
        .children(assumed.map(|assumed| {
            div()
                .w_full()
                .min_w_0()
                .text_color(theme().text_secondary)
                .child(format!("Carrying on as if you chose: {assumed}"))
        }))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .children(options),
        )
        .into_any_element()
}

fn render_row(ix: usize, row: Row, cx: &mut Context<AppState>) -> AnyElement {
    let colour = match row.tone {
        Tone::Plain => theme().text_secondary,
        Tone::Good => theme().success,
        Tone::Attention => theme().attention,
        Tone::Bad => theme().danger,
    };
    div()
        .id(("session-panel-row", ix))
        .w_full()
        .flex()
        .flex_row()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex_shrink_0()
                .text_color(theme().text_primary)
                .child(row.label),
        )
        .child(
            div()
                .min_w_0()
                .text_right()
                .text_color(colour)
                .child(row.value),
        )
        .when_some(row.opens, |d, opens| {
            d.cursor_pointer()
                .hover(|s| s.bg(theme().bg_hover))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this: &mut AppState, _e, _w, cx| {
                        this.open_made(&opens, cx);
                    }),
                )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{due, fits, made::Row, made::Tone, Asked, ASK_AGAIN};
    use crate::actions::SessionCursor;
    use crate::app_state::MainTab;
    use crate::app_state::{fixture::Fixture, AppState};
    use crate::decisions::PostRequest;
    use crate::dispatch::protocol::Request;
    use crate::project::Project;
    use crate::session::SessionStatus;
    use crate::session::{Orchestration, Session};
    use crate::terminal::question_menu;
    use gpui::{Context, TestAppContext, Window};
    use std::time::{Duration, Instant, SystemTime};

    fn asked(session: &str, pulls: usize) -> Asked {
        Asked {
            session_id: session.into(),
            claude_session_id: session.into(),
            clone: None,
            pull_requests: vec!["https://github.com/o/r/pull/1".into(); pulls],
        }
    }

    const NONE: super::floor::Posts = super::floor::Posts::NotInstalled;

    fn row(value: &str) -> Row {
        Row {
            label: "Pull request 1".into(),
            value: value.into(),
            tone: Tone::Plain,
            opens: None,
        }
    }

    #[test]
    fn it_asks_when_something_changed_or_time_passed() {
        let start = Instant::now();
        let last = (asked("a", 1), start);
        let later = start + ASK_AGAIN;
        assert!(due(None, false, &asked("a", 1), start));
        assert!(!due(Some(&last), false, &asked("a", 1), start));
        assert!(due(Some(&last), false, &asked("a", 1), later));
        assert!(!due(Some(&last), true, &asked("a", 1), later), "still busy");
        assert!(due(Some(&last), true, &asked("a", 2), start));
        assert!(due(Some(&last), true, &asked("b", 1), start));
    }

    #[test]
    fn a_narrow_window_keeps_the_conversation() {
        assert!(fits(1150.0, 13.0));
        assert!(!fits(990.0, 13.0));
        // Larger type needs more room for the same measure.
        assert!(!fits(1150.0, 18.0));
    }

    #[gpui::test]
    fn a_late_answer_about_another_session_is_dropped(cx: &mut TestAppContext) {
        let fx = Fixture::new(cx);
        fx.update(cx, |state, _w, _cx| {
            state.session_panel.asked = Some((asked("b", 0), Instant::now()));
            state.session_panel.waiting = true;
            state.session_panel_answered(asked("a", 0), vec![row("Merged")], NONE);
            assert!(state.session_panel.made.is_none());
            assert!(state.session_panel.waiting);
            state.session_panel_answered(asked("b", 0), vec![row("Closed")], NONE);
            let (id, rows, _) = state.session_panel.made.as_ref().unwrap();
            assert_eq!((id.as_str(), rows[0].value.as_str()), ("b", "Closed"));
        });
    }

    #[gpui::test]
    fn hiding_the_panel_is_saved(cx: &mut TestAppContext) {
        let fx = Fixture::new(cx);
        assert!(fx.settings.snapshot().session_panel_visible);
        fx.update(cx, |state, _w, _cx| state.toggle_session_panel());
        fx.checkpoint(cx);
        assert!(!fx.settings.snapshot().session_panel_visible);
    }

    fn session(id: &str) -> Session {
        let now = SystemTime::now();
        let whole = Orchestration::Full;
        Session::suspended_from_persisted(
            id.into(),
            id.into(),
            now,
            now,
            Duration::ZERO,
            None,
            whole,
        )
    }

    fn two_sessions(cx: &mut TestAppContext) -> Fixture {
        let mut project = Project::new("alpha".into(), "/nowhere/alpha".into());
        project.sessions = vec![session("a"), session("b")];
        Fixture::with_projects(vec![project], cx)
    }

    const FIRST: SessionCursor = SessionCursor {
        project_idx: 0,
        session_idx: 0,
    };

    #[gpui::test]
    fn a_question_leaves_the_panel_when_it_is_answered(cx: &mut TestAppContext) {
        let fx = two_sessions(cx);
        let ask =
            |state: &mut AppState, from: &str, window: &mut Window, cx: &mut Context<AppState>| {
                let request = Request::DecisionsPost(PostRequest {
                    question: format!("From {from}?"),
                    options: vec!["Yes".into(), "No".into()],
                    assumed: 0,
                    unblocks: Vec::new(),
                    caller_session_id: Some(from.into()),
                });
                crate::dispatch::handler::handle(request, state, window, cx);
            };
        fx.update(cx, |state, window, cx| {
            ask(state, "a", window, cx);
            ask(state, "b", window, cx);
            let asked = state.questions_from("a");
            assert_eq!(asked.len(), 1);
            assert_eq!(asked[0].question, "From a?");
            state.answer_decision(&asked[0].id, 1, cx);
            assert!(state.questions_from("a").is_empty());
            assert_eq!(state.questions_from("b").len(), 1);
        });
    }

    /// Nothing may be typed when the menu is not on screen: the Claude tab
    /// opens instead, and the session still waits.
    #[gpui::test]
    fn a_menu_that_is_not_on_screen_opens_the_claude_tab(cx: &mut TestAppContext) {
        let fx = two_sessions(cx);
        let asked = serde_json::json!({"questions": [{"question": "Which bread?",
            "options": [{"label": "Rye"}, {"label": "Wheat"}]}]});
        fx.update(cx, |state, window, cx| {
            state.active = Some(FIRST);
            state.main_tab = MainTab::Session;
            let session = &mut state.projects[0].sessions[0];
            session.status = SessionStatus::AwaitingInput;
            session.attention_context = Some(crate::session::AttentionContext {
                kind: crate::session::AttentionKind::Question,
                tool_name: Some("AskUserQuestion".into()),
                tool_input_summary: None,
                message: None,
                request: None,
                menu: question_menu::menu("AskUserQuestion", &asked),
                prompt_id: 5,
            });
            assert!(state.render_session_panel(1500.0, cx).is_some());

            state.answer_menu(4, 0, window, cx);
            assert!(state.main_tab == MainTab::Session, "an earlier menu");
            state.answer_menu(5, 0, window, cx);
            assert!(state.main_tab == MainTab::Claude);
            let session = &state.projects[0].sessions[0];
            assert_eq!(session.status, SessionStatus::AwaitingInput);
        });
    }

    #[gpui::test]
    fn a_typed_purpose_is_saved_for_its_session_and_can_be_cleared(cx: &mut TestAppContext) {
        let fx = two_sessions(cx);
        let saved = |fx: &Fixture| {
            let sessions = fx.state.snapshot().sessions;
            sessions
                .iter()
                .map(|s| s.purpose.clone())
                .collect::<Vec<_>>()
        };
        fx.update(cx, |state, window, cx| {
            state.active = Some(FIRST);
            state.type_purpose(window, cx);
            let (_, input) = state.session_panel.typing.clone().unwrap();
            input.update(cx, |input, cx| input.set_text_silent("  Bake bread ", cx));
            // Looking at another session meanwhile changes nothing.
            state.active = Some(SessionCursor {
                project_idx: 0,
                session_idx: 1,
            });
            state.keep_typed_purpose(cx);
        });
        fx.checkpoint(cx);
        assert_eq!(saved(&fx), [Some("Bake bread".into()), None]);
        // A second save this soon would wait its turn, so only what it would save.
        fx.update(cx, |state, _w, _cx| {
            state.state_dirty = false;
            state.set_purpose("a", " ");
            assert_eq!(state.projects[0].sessions[0].purpose, None);
            assert!(state.state_dirty);
        });
    }

    #[gpui::test]
    fn the_conversation_follows_its_session_not_its_place_in_the_list(cx: &mut TestAppContext) {
        // The transcripts are read on a real thread, which may answer at any time.
        cx.executor().allow_parking();
        let fx = two_sessions(cx);
        fx.update(cx, |state, _w, cx| {
            state.active = Some(FIRST);
            let first = state.ensure_rich_view(cx).unwrap();
            assert_eq!(state.ensure_rich_view(cx).as_ref(), Some(&first), "kept");

            // "b" moves up into the place "a" had.
            state.projects[0].sessions.remove(0);
            assert!(state.rich_view_at(FIRST).is_none());
            let second = state.ensure_rich_view(cx).unwrap();
            assert_ne!(first, second);

            // The same session on to another conversation, as after /clear.
            state.projects[0].sessions[0].claude_session_id = Some("later".into());
            assert_ne!(state.ensure_rich_view(cx).unwrap(), second);
        });
    }

    #[gpui::test]
    fn an_unsent_message_waits_in_its_own_session(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let fx = two_sessions(cx);
        const SECOND: SessionCursor = SessionCursor {
            project_idx: 0,
            session_idx: 1,
        };
        fx.update(cx, |state, window, cx| {
            let message_box = |state: &mut AppState, at, cx: &mut Context<AppState>| {
                state.active = Some(at);
                let view = state.ensure_rich_view(cx).unwrap();
                view.read(cx).compose_bar().clone()
            };
            let unsent = |state: &mut AppState, at, cx: &mut Context<AppState>| {
                message_box(state, at, cx).read(cx).unsent()
            };
            let empty = (String::new(), 0);
            let picture = std::path::Path::new("/nowhere/loaf.png");

            message_box(state, FIRST, cx).update(cx, |b, cx| {
                b.write_for_test("How is this loaf?", picture, cx)
            });
            assert_eq!(unsent(state, SECOND, cx), empty, "not in another session");
            message_box(state, SECOND, cx)
                .update(cx, |b, cx| b.write_for_test("And this?", picture, cx));
            let first = ("How is this loaf?".to_string(), 1);
            assert_eq!(unsent(state, FIRST, cx), first, "still there");

            // Another conversation in the same session, as after /clear.
            state.projects[0].sessions[0].claude_session_id = Some("later".into());
            assert_eq!(unsent(state, FIRST, cx), first, "still there after /clear");

            message_box(state, FIRST, cx).update(cx, |b, cx| b.send_for_test(window, cx));
            assert_eq!(unsent(state, FIRST, cx), empty, "sent");
            assert_eq!(unsent(state, SECOND, cx), ("And this?".to_string(), 1));

            // A session that is gone takes its message with it.
            state.projects[0].sessions.remove(0);
            state.rich.shows = None;
            unsent(state, FIRST, cx);
            assert_eq!(state.rich.message_boxes.len(), 1);
        });
    }
}
