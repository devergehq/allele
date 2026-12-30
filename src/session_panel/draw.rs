//! How the side panel is drawn, for a session on this Mac and for one on
//! another (DEV-1920). What a click does is the view's to say, through
//! [`PanelHost`].

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::facts::{OpenMenu, PanelFacts};
use super::made::{Item, Opens, Row, Tone};
use super::plan::{self, Draft, Stage};
use super::{floor, now, plan_view, WIDTH};
use crate::catch_up::facts::{clock_time, day_name, TerminalAsk, WantsNow};
use crate::decisions::{ago, Decision};
use crate::rich::agents::Talk;
use crate::rich::asks::Asks;
use crate::rich::compose_bar::ComposeBar;
use crate::rich::document::{BlockId, FloorNotice};
use crate::rich::milestones::{Milestone, What};
use crate::rich::RichView;
use crate::text_input::TextInput;
use crate::theme::{theme, FONT_UI};

/// The widest the panel gets, for a plan: about as wide as its lines.
const WIDE: f32 = 640.0;

/// How many notices with nothing to do are listed before "Show more".
const FEW: usize = 8;

/// The same for the session's own posts, which are longer.
const FEW_POSTS: usize = 3;

/// The same for milestones.
const FEW_MILESTONES: usize = 40;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    #[default]
    Now,
    Plan,
    Agents,
    Floor,
    Time,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Unfolded {
    /// The notice shown in full.
    notice: Option<BlockId>,
    /// Whether all notices with nothing to do are listed.
    all: bool,
    /// Whether all the posts that were fetched are listed.
    posts: bool,
    /// Whether the older of many open questions are listed.
    asked: bool,
    /// Whether all milestones are listed.
    milestones: bool,
    /// The talk shown whole, by its oldest message.
    talk: Option<BlockId>,
    /// The row of "Made so far" whose list is open.
    made: Option<String>,
}

/// What the user is looking at in the panel.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Ui {
    pub(crate) view: View,
    pub(super) unfolded: Unfolded,
}

impl Ui {
    /// The panel came on screen, or shows another session. Time and Plan are
    /// views you choose each time.
    pub(crate) fn opened(&mut self) {
        self.unfolded = Unfolded::default();
        if matches!(self.view, View::Time | View::Plan) {
            self.view = View::Now;
        }
    }
}

pub(crate) enum Edit {
    Start,
    Save,
    Cancel,
}

/// The view a panel belongs to.
pub(crate) trait PanelHost: Sized + 'static {
    /// Where the session's terminal is, after "Answer".
    const TERMINAL: &'static str;
    /// Whether the purpose can be typed here.
    const EDITS_PURPOSE: bool;

    fn ui(&mut self) -> &mut Ui;
    fn conversation(&self) -> Option<Entity<RichView>>;
    /// Where a message to the session is written.
    fn message_box(&self, cx: &App) -> Option<Entity<ComposeBar>>;
    /// Answer the permission prompt it waits on.
    fn allow(&mut self, allow: bool, cx: &mut Context<Self>);
    /// Pick an option of the menu Claude has open.
    fn pick(&mut self, prompt_id: u64, ix: usize, window: &mut Window, cx: &mut Context<Self>);
    fn answer_question(&mut self, id: &str, ix: usize, cx: &mut Context<Self>);
    fn open_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn open_made(&mut self, opens: &Opens, cx: &mut Context<Self>);
    fn purpose(&mut self, _edit: Edit, _window: &mut Window, _cx: &mut Context<Self>) {}
    /// What the user is saying about the plan of the session on screen.
    fn draft(&mut self) -> &mut Draft;
    /// Send Claude a message about its plan. `was` is what is in it, to put
    /// back if it doesn't arrive. False when it can't go at all.
    fn tell(&mut self, text: String, was: Draft, cx: &mut Context<Self>) -> bool;
}

/// Everything one panel shows.
pub(crate) struct Shown<'a> {
    pub facts: &'a PanelFacts,
    pub wants: &'a WantsNow,
    pub conversation: Option<Entity<RichView>>,
    pub ui: Ui,
    /// Why nothing can be answered here. `None` when it can.
    pub cannot: Option<String>,
    /// What the working copy holds that no commit does.
    pub files: Option<Row>,
    /// The purpose being typed.
    pub typing: Option<Entity<TextInput>>,
    pub draft: Draft,
    /// How wide the panel may get for a plan.
    pub widest: f32,
}

pub(crate) fn render_panel<V: PanelHost>(shown: Shown, cx: &mut Context<V>) -> AnyElement {
    let Shown { facts, wants, .. } = shown;
    let cannot = shown.cannot.as_deref();
    let mut asks: Vec<AnyElement> = Vec::new();
    if let WantsNow::Permission {
        purpose, target, ..
    } = wants
    {
        asks.push(render_permission(purpose, target.as_deref(), cannot, cx));
    }
    if let WantsNow::TerminalOnly { ask } = wants {
        asks.push(render_menu(*ask, facts.menu.as_ref(), cannot, cx));
    }
    for question in &facts.questions {
        asks.push(render_question(question, cannot, cx));
    }

    let made = facts.made.as_ref();
    let view = shown.conversation;
    let plan = facts.plan.as_ref().map(|plan| {
        let said = view.as_ref().map(|view| view.read(cx).milestones());
        let stage = said.map_or(Stage::Left, |said| {
            plan::stage(plan.written_at, &said, wants)
        });
        plan_view::Reading::new(plan, stage, &shown.draft, cannot, facts.ended, wants)
    });
    let on_plan = shown.ui.view == View::Plan && plan.is_some();
    if let Some(plan) = plan.as_ref().filter(|_| !on_plan) {
        if plan::waits(plan.stage, wants) {
            asks.push(plan_view::render_ask(plan, cx));
        }
    }
    // Also while it works: a message from another agent answers nothing.
    let asked = view.as_ref().map(|view| view.read(cx).asks());
    let asked = asked.filter(|asked| !asked.open().is_empty());
    asks.extend(asked.map(|asked| render_asked(&asked, shown.ui.unfolded.asked, cannot, cx)));
    let told = view.as_ref().map(|view| view.read(cx).floor_came());
    let line = made.and_then(|made| floor::line(&told.unwrap_or_default(), &made.posts));
    // Until the Floor has answered for this session, stay where the user is.
    let on_floor = shown.ui.view == View::Floor && (line.is_some() || made.is_none());
    let talks = view.as_ref().map(|view| view.read(cx).talks());
    let talks = talks.unwrap_or_default();
    let on = match shown.ui.view {
        View::Plan if on_plan => View::Plan,
        View::Floor if on_floor => View::Floor,
        View::Time if view.is_some() => View::Time,
        View::Agents if !talks.is_empty() => View::Agents,
        _ => View::Now,
    };
    let has_floor = on_floor || line.is_some();
    let tabs = view
        .is_some()
        .then(|| render_tabs(on, plan.is_some(), !talks.is_empty(), has_floor, cx));
    if let Some(plan) = plan.as_ref().filter(|_| on_plan) {
        // What else needs the user stays above, and leaves room to read.
        let asks = (!asks.is_empty()).then(|| {
            let above = div().id("plan-asks").flex_shrink_0().max_h(px(220.0));
            above.overflow_y_scroll().children(asks)
        });
        return frame(shown.widest.clamp(WIDTH, WIDE))
            .flex()
            .flex_col()
            .children(tabs)
            .children(asks)
            .children(plan_view::render(plan, cx))
            .into_any_element();
    }
    if let Some(view) = view.as_ref().filter(|_| on == View::Time) {
        let milestones = view.read(cx).milestones();
        return panel()
            .children(tabs)
            .children(asks)
            .child(render_time(&milestones, shown.ui.unfolded.milestones, cx))
            .into_any_element();
    }
    if on == View::Agents {
        let talks = talks
            .into_iter()
            .map(|talk| render_talk(talk, shown.ui.unfolded.talk, cx));
        return panel()
            .children(tabs)
            .children(asks)
            .children(talks.collect::<Vec<_>>())
            .into_any_element();
    }
    if on_floor {
        let notices = view.map(|view| view.read(cx).floor_notices());
        let posts = made.map(|made| made.posts.clone());
        let groups = render_floor(notices.unwrap_or_default(), posts, shown.ui.unfolded, cx);
        return panel()
            .children(tabs)
            .children(asks)
            .children(groups)
            .into_any_element();
    }

    let frame = view.and_then(|view| view.read(cx).agent_status().cloned());
    let purpose = now::purpose(facts.purpose.as_deref(), frame.as_ref());
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let unix = unix.map_or(0, |d| d.as_secs());
    let now = now::now(frame.as_ref(), facts.ended, wants, unix);
    let purpose = match &shown.typing {
        Some(input) => Some(render_typing(input, cx)),
        None => purpose.map(|purpose| render_purpose(purpose, cx)),
    };

    let mut rows: Vec<Row> = made.map(|made| made.rows.clone()).unwrap_or_default();
    super::made::add_files(&mut rows, shown.files);
    let plan = plan.map(|plan| plan_view::render_row(&plan, wants, cx));
    let note = match (made, rows.is_empty() && plan.is_none()) {
        (None, _) => Some("Checking…"),
        (Some(_), true) => Some("Nothing yet."),
        (Some(_), false) => None,
    };

    panel()
        .children(tabs)
        .children(asks)
        .children(purpose)
        .children(now.map(render_now))
        .child(
            section()
                .child(heading("Made so far", theme().text_secondary))
                .children(plan)
                .children(rows.into_iter().enumerate().map(|(ix, row)| {
                    let open = shown.ui.unfolded.made.as_ref() == Some(&row.label);
                    render_row(ix, row, open, cx)
                }))
                .children(note.map(|note| div().text_color(theme().text_dim).child(note))),
        )
        .children(line.map(|line| render_floor_line(line, cx)))
        .into_any_element()
}

// ── Pieces ───────────────────────────────────────────────────────

fn panel() -> Stateful<Div> {
    frame(WIDTH).overflow_y_scroll()
}

fn frame(width: f32) -> Stateful<Div> {
    div()
        .id("session-panel")
        .debug_selector(|| "session-panel".into())
        .w(px(width))
        .h_full()
        .flex_shrink_0()
        .bg(theme().bg_surface)
        .border_l_1()
        .border_color(theme().border_subtle)
        .font_family(FONT_UI)
        .text_size(px(12.0))
}

fn render_tabs<V: PanelHost>(
    on: View,
    plan: bool,
    agents: bool,
    floor: bool,
    cx: &mut Context<V>,
) -> AnyElement {
    let tab = |id: &'static str, label, view: View, cx: &mut Context<V>| {
        link(id, label, cx, move |this, _w, cx| {
            this.ui().view = view;
            cx.notify();
        })
        .debug_selector(move || id.into())
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .when(on == view, |d| {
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
        .child(tab("panel-tab-now", "Now", View::Now, cx))
        .children(plan.then(|| tab("panel-tab-plan", "Plan", View::Plan, cx)))
        .children(agents.then(|| tab("panel-tab-agents", "Agents", View::Agents, cx)))
        .children(floor.then(|| tab("panel-tab-floor", "Floor", View::Floor, cx)))
        .child(tab("panel-tab-time", "Time", View::Time, cx))
        .into_any_element()
}

/// The talk with one other session. A click on a message goes to it.
fn render_talk<V: PanelHost>(
    talk: Talk,
    whole: Option<BlockId>,
    cx: &mut Context<V>,
) -> AnyElement {
    let oldest = talk.messages.last().map(|m| m.id);
    let count = talk.messages.len();
    let few = if whole == oldest { count } else { FEW_POSTS };
    let hidden = count.saturating_sub(few);
    let rows = talk.messages.into_iter().take(few).map(|message| {
        let id = message.id;
        let (who, colour) = match message.sent {
            true => ("Sent", theme().text_secondary),
            false => ("Got", theme().text_primary),
        };
        div()
            .id(("panel-talk", id))
            .debug_selector(move || format!("talk-{id}"))
            .w_full()
            .flex()
            .gap(px(6.0))
            .cursor_pointer()
            .hover(|s| s.bg(theme().bg_hover))
            .child(
                div()
                    .w(px(28.0))
                    .flex_shrink_0()
                    .text_color(theme().text_dim)
                    .child(who),
            )
            .child(wrapped(floor::short(&message.text), colour))
            .on_click(cx.listener(move |this: &mut V, _e, _w, cx| {
                if let Some(view) = this.conversation() {
                    view.update(cx, |view, cx| view.show_from_top(id, cx));
                }
            }))
    });
    let rows: Vec<_> = rows.collect();
    let more = (hidden > 0).then(|| {
        let label = format!("Show {hidden} more");
        let id = SharedString::from(format!("panel-talk-more-{}", oldest.unwrap_or_default()));
        link(id, label, cx, move |this: &mut V, _w, cx| {
            this.ui().unfolded.talk = oldest;
            cx.notify();
        })
        .text_color(theme().accent)
    });
    let count = div().text_color(theme().text_dim).child(count.to_string());
    section()
        .child(heading_row(talk.name, count))
        .children(rows)
        .children(more)
        .into_any_element()
}

/// The milestones, newest at the top, along a line.
fn render_time<V: PanelHost>(
    milestones: &[Milestone],
    all: bool,
    cx: &mut Context<V>,
) -> AnyElement {
    if milestones.is_empty() {
        let none = wrapped("Nothing to go back to yet.".into(), theme().text_dim);
        return section().child(none).into_any_element();
    }
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let unix = unix.map_or(0, |d| d.as_secs());
    let few = if all {
        milestones.len()
    } else {
        FEW_MILESTONES
    };
    let hidden = milestones.len().saturating_sub(few);
    let mut day = None;
    let mut rows: Vec<AnyElement> = Vec::new();
    for (ix, milestone) in milestones.iter().take(few).enumerate() {
        let on = milestone.at.and_then(|at| day_name(at, unix));
        if on.is_some() && on != day {
            let name = on.clone().unwrap_or_default();
            let head = div().text_size(px(11.0)).text_color(theme().text_dim);
            rows.push(
                head.py(px(6.0))
                    .when(ix > 0, |d| d.pt(px(12.0)))
                    .child(name)
                    .into_any_element(),
            );
            day = on;
        }
        rows.push(render_milestone(ix, milestone, cx));
    }
    let more = (hidden > 0).then(|| {
        let label = format!("Show {hidden} more");
        link("panel-time-more", label, cx, |this: &mut V, _w, cx| {
            this.ui().unfolded.milestones = true;
            cx.notify();
        })
        .pt(px(8.0))
        .text_color(theme().accent)
    });
    section()
        .gap(px(0.0))
        .children(rows)
        .children(more)
        .into_any_element()
}

fn render_milestone<V: PanelHost>(
    ix: usize,
    milestone: &Milestone,
    cx: &mut Context<V>,
) -> AnyElement {
    let (text, colour) = milestone_text(&milestone.what);
    let id = milestone.id;
    let answer = match &milestone.what {
        What::Question { answer, .. } => answer.as_ref(),
        _ => None,
    };
    let line = div()
        .flex_shrink_0()
        .w(px(9.0))
        .flex()
        .flex_col()
        .items_center()
        .child(div().h(px(5.0)).w(px(1.0)).bg(theme().border_default))
        .child(div().size(px(7.0)).rounded_full().bg(colour))
        .child(div().flex_1().w(px(1.0)).bg(theme().border_default));
    div()
        .id(("panel-milestone", ix))
        .debug_selector(move || format!("milestone-{ix}"))
        .w_full()
        .flex()
        .flex_row()
        .gap(px(9.0))
        .cursor_pointer()
        .hover(|s| s.bg(theme().bg_hover))
        .child(
            div()
                .flex_shrink_0()
                .w(px(52.0))
                .text_size(px(11.0))
                .text_color(theme().text_dim)
                .children(milestone.at.map(clock_time)),
        )
        .child(line)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pb(px(12.0))
                .child(wrapped(text, theme().text_primary))
                .children(answer.map(|answer| {
                    let answer = format!("You: {}", floor::short(answer));
                    wrapped(answer, theme().text_secondary)
                })),
        )
        .on_click(cx.listener(move |this: &mut V, _e, _w, cx| {
            if let Some(view) = this.conversation() {
                view.update(cx, |view, cx| view.show_from_top(id, cx));
            }
        }))
        .into_any_element()
}

/// What a milestone says, and the colour of its dot.
fn milestone_text(what: &What) -> (String, Hsla) {
    let s = |n: u64| if n == 1 { "" } else { "s" };
    match what {
        What::Prompt(text) => (format!("You: {}", floor::short(text)), theme().accent),
        What::Brief(text) => (format!("Started: {}", floor::short(text)), theme().accent),
        What::Question { text, .. } => {
            let text = format!("Asked you: {}", floor::short(text));
            (text, theme().attention)
        }
        What::Commit(Some(subject)) => {
            let text = format!("Commit: {}", floor::short(subject));
            (text, theme().success)
        }
        What::Commit(None) => ("Commit".to_string(), theme().success),
        What::PullRequest(name) => {
            let number = name.rsplit_once('#').map(|(_, number)| number);
            let text = match number {
                Some(number) => format!("Pull request {number}"),
                None => "Pull request".to_string(),
            };
            (text, theme().success)
        }
        What::Tests { passed, failed: 0 } => {
            let text = format!("{passed} test{} passed", s(*passed));
            (text, theme().success)
        }
        What::Tests { passed, failed } => {
            let all = passed + failed;
            let text = format!("{failed} of {all} test{} failed", s(all));
            (text, theme().danger)
        }
        What::Floor(notice) => {
            let text = floor::short(&floor::gist(notice));
            (format!("From the Floor: {text}"), theme().teal)
        }
    }
}

/// Quiet on purpose: the Floor never asks the user for anything.
fn render_floor_line<V: PanelHost>(line: String, cx: &mut Context<V>) -> AnyElement {
    let line = section()
        .child(heading("Floor", theme().text_secondary))
        .child(wrapped(line, theme().text_dim));
    link("panel-floor-line", line, cx, |this: &mut V, _w, cx| {
        this.ui().view = View::Floor;
        cx.notify();
    })
    .into_any_element()
}

fn render_floor<V: PanelHost>(
    notices: Vec<FloorNotice>,
    posts: Option<floor::Posts>,
    unfolded: Unfolded,
    cx: &mut Context<V>,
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
                        cx.listener(move |this: &mut V, _e, _w, cx| {
                            if let Some(view) = this.conversation() {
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
                    link("panel-floor-posts", label, cx, |this: &mut V, _w, cx| {
                        this.ui().unfolded.posts = true;
                        cx.notify();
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
            link("panel-floor-more", label, cx, |this: &mut V, _w, cx| {
                this.ui().unfolded.all = true;
                cx.notify();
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
fn render_idle<V: PanelHost>(
    notice: FloorNotice,
    open: Option<BlockId>,
    cx: &mut Context<V>,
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
        cx.listener(move |this: &mut V, _e, _w, cx| {
            this.ui().unfolded.notice = (!open).then_some(id);
            cx.notify();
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

pub(super) fn heading(text: impl Into<SharedString>, colour: Hsla) -> Div {
    div()
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colour)
        .child(text.into())
}

/// A heading with something small at the other end of its line.
fn heading_row(text: impl Into<SharedString>, end: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_row()
        .justify_between()
        .child(heading(text, theme().text_secondary))
        .child(div().text_size(px(11.0)).child(end))
}

pub(super) fn link<V: 'static>(
    id: impl Into<ElementId>,
    label: impl IntoElement,
    cx: &mut Context<V>,
    act: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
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
            cx.listener(move |this: &mut V, _e, window, cx| {
                // Or the click would take the focus the text field just got.
                window.prevent_default();
                act(this, window, cx);
            }),
        )
}

pub(super) fn wrapped(text: String, colour: Hsla) -> Div {
    div().w_full().min_w_0().text_color(colour).child(text)
}

fn render_purpose<V: PanelHost>(purpose: now::Purpose, cx: &mut Context<V>) -> AnyElement {
    let edit = V::EDITS_PURPOSE.then(|| {
        link(
            "panel-purpose-edit",
            "Edit",
            cx,
            |this: &mut V, window, cx| {
                this.purpose(Edit::Start, window, cx);
            },
        )
    });
    section()
        .child(heading_row("Purpose", div().children(edit)))
        .child(wrapped(purpose.text, theme().text_primary).text_size(px(13.0)))
        .when(purpose.typed, |d| {
            d.child(wrapped("Written by you".into(), theme().text_dim).text_size(px(11.0)))
        })
        .into_any_element()
}

fn render_typing<V: PanelHost>(input: &Entity<TextInput>, cx: &mut Context<V>) -> AnyElement {
    let cancel = link(
        "panel-purpose-cancel",
        "Cancel",
        cx,
        |this: &mut V, window, cx| {
            this.purpose(Edit::Cancel, window, cx);
        },
    );
    let save = button("panel-purpose-save", "Save".into(), true).on_mouse_down(
        MouseButton::Left,
        cx.listener(|this: &mut V, _e, window, cx| this.purpose(Edit::Save, window, cx)),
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

pub(super) fn needs_you(waiting: Option<String>) -> Div {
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

pub(super) fn asked_for(text: String) -> Div {
    div()
        .w_full()
        .min_w_0()
        .text_size(px(13.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme().text_primary)
        .child(text)
}

pub(super) fn button(id: impl Into<ElementId>, label: String, main: bool) -> Stateful<Div> {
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

fn render_permission<V: PanelHost>(
    purpose: &str,
    target: Option<&str>,
    cannot: Option<&str>,
    cx: &mut Context<V>,
) -> AnyElement {
    let answer = |id: &'static str, label: &str, allow: bool, cx: &mut Context<V>| {
        button(id, label.to_string(), allow).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut V, _e, _w, cx| {
                this.allow(allow, cx);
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
        .map(|ask| match cannot {
            Some(why) => ask.child(wrapped(why.to_string(), theme().text_secondary)),
            None => ask.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .child(answer("panel-allow", "Allow once", true, cx))
                    .child(answer("panel-deny", "Deny", false, cx)),
            ),
        })
        .into_any_element()
}

/// Claude's own menu. Options are offered when one of them answers it;
/// everything else is answered in the Claude tab.
fn render_menu<V: PanelHost>(
    ask: TerminalAsk,
    menu: Option<&OpenMenu>,
    cannot: Option<&str>,
    cx: &mut Context<V>,
) -> AnyElement {
    let text = match (ask, menu) {
        (_, Some(open)) => open.menu.question.clone(),
        (TerminalAsk::Plan, None) => "Claude has a plan for you to approve".to_string(),
        (TerminalAsk::Question, None) => "Claude has a question for you".to_string(),
    };
    let more = menu.map_or(0, |open| open.menu.more);
    let more = match more {
        0 => None,
        1 => Some("and 1 more question".to_string()),
        n => Some(format!("and {n} more questions")),
    };
    let picks = menu.filter(|_| cannot.is_none()).into_iter();
    let picks = picks.flat_map(|open| {
        let options = open.menu.options.iter().enumerate();
        options.map(|(ix, option)| (open.prompt_id, ix, option.clone()))
    });
    let mut buttons: Vec<_> = picks
        .map(|(prompt_id, ix, option)| {
            let name = SharedString::from(format!("panel-menu-{prompt_id}-{ix}"));
            button(name, option, false).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this: &mut V, _e, window, cx| {
                    this.pick(prompt_id, ix, window, cx);
                }),
            )
        })
        .collect();
    let there = V::TERMINAL;
    let (label, main) = match (ask, buttons.is_empty()) {
        _ if cannot.is_some() => (format!("Look {there}"), false),
        (TerminalAsk::Plan, _) => (format!("Read it {there}"), true),
        (TerminalAsk::Question, true) => (format!("Answer {there}"), true),
        (TerminalAsk::Question, false) => ("Something else\u{2026}".to_string(), false),
    };
    buttons.push(button("panel-menu-open", label, main).on_mouse_down(
        MouseButton::Left,
        cx.listener(|this: &mut V, _e, window, cx| {
            this.open_terminal(window, cx);
        }),
    ));
    needs_you(None)
        .child(asked_for(text))
        .children(more.map(|more| div().text_color(theme().text_secondary).child(more)))
        .children(cannot.map(|why| wrapped(why.to_string(), theme().text_secondary)))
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

/// How many questions are listed before the older ones fold.
const ASKED: usize = 6;

/// What Claude asked in its replies (DEV-2047). A click on one goes to the
/// reply, and a click on an answer it offers writes that in the message box.
fn render_asked<V: PanelHost>(
    asked: &Asks,
    all: bool,
    cannot: Option<&str>,
    cx: &mut Context<V>,
) -> AnyElement {
    let count = asked.open().len();
    // The newest matter most, and the rest of the panel needs its room.
    let hidden = if all { 0 } else { count.saturating_sub(ASKED) };
    let earlier = (hidden > 0).then(|| {
        let label = format!("Show {hidden} earlier");
        link("panel-asked-earlier", label, cx, |this: &mut V, _w, cx| {
            this.ui().unfolded.asked = true;
            cx.notify();
        })
        .debug_selector(|| "asked-earlier".into())
        .text_color(theme().accent)
    });
    let rows = asked
        .open()
        .iter()
        .enumerate()
        .skip(hidden)
        .map(|(ix, ask)| {
            let (block, dismissed) = (ask.block, ask.clone());
            let number = match &ask.id {
                Some(id) => Some(id.clone()),
                None => (count > 1).then(|| format!("{}.", ix + 1)),
            };
            let answers = ask.answers.iter().filter(|_| cannot.is_none());
            let answers = answers.enumerate().map(|(n, answer)| {
                let selector = format!("answer-{ix}-{n}");
                offer(selector, answer.clone(), ask.answered(answer), cx)
            });
            let answers: Vec<_> = answers.collect();
            let row = div()
                .w_full()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(6.0))
                .children(number.map(|number| {
                    div()
                        .flex_shrink_0()
                        .text_size(px(13.0))
                        .text_color(theme().attention)
                        .child(number)
                }))
                .child(
                    asked_for(ask.text.clone())
                        .id(("panel-asked", ix))
                        .debug_selector(move || format!("asked-{ix}"))
                        .flex_1()
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .on_click(cx.listener(move |this: &mut V, _e, _w, cx| {
                            if let Some(view) = this.conversation() {
                                view.update(cx, |view, cx| view.show_from_top(block, cx));
                            }
                        })),
                )
                .child(
                    div()
                        .id(("panel-asked-dismiss", ix))
                        .debug_selector(move || format!("asked-dismiss-{ix}"))
                        .flex_shrink_0()
                        .px(px(4.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme().bg_hover))
                        .text_color(theme().text_secondary)
                        .child("✕")
                        .on_click(cx.listener(move |this: &mut V, _e, _w, cx| {
                            if let Some(view) = this.conversation() {
                                view.update(cx, |view, cx| view.dismiss_ask(&dismissed, cx));
                                cx.notify();
                            }
                        })),
                );
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(row)
                .children(offered(answers))
        });
    let rows: Vec<_> = rows.collect();
    let offers = asked.offers().iter().filter(|_| cannot.is_none());
    let offers = offers.enumerate().map(|(ix, text)| {
        let label = format!("Answer “{text}”");
        offer(format!("offer-{ix}"), label, text.clone(), cx)
    });
    let offers: Vec<_> = offers.collect();
    needs_you((count > 1).then(|| format!("{count} open")))
        .children(earlier)
        .children(rows)
        .children(offered(offers))
        .into_any_element()
}

/// A button that writes `text` in the message box.
fn offer<V: PanelHost>(id: String, label: String, text: String, cx: &mut Context<V>) -> AnyElement {
    button(SharedString::from(id.clone()), label, true)
        .debug_selector(move || id)
        .on_click(cx.listener(move |this: &mut V, _e, window, cx| {
            if let Some(bar) = this.message_box(cx) {
                bar.update(cx, |bar, cx| bar.write_answer(&text, window, cx));
            }
        }))
        .into_any_element()
}

fn offered(buttons: Vec<AnyElement>) -> Option<Div> {
    let row = div().w_full().flex().flex_row().flex_wrap().gap(px(6.0));
    (!buttons.is_empty()).then(|| row.children(buttons))
}

fn render_question<V: PanelHost>(
    question: &Decision,
    cannot: Option<&str>,
    cx: &mut Context<V>,
) -> AnyElement {
    let assumed = question.options.get(question.assumed);
    let options = question.options.iter().enumerate();
    let options = options.filter(|_| cannot.is_none()).map(|(ix, option)| {
        let id = question.id.clone();
        let name = SharedString::from(format!("panel-decision-{id}-{ix}"));
        button(name, option.clone(), ix == question.assumed).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut V, _e, _w, cx| {
                this.answer_question(&id, ix, cx);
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
        .children(cannot.map(|why| wrapped(why.to_string(), theme().text_secondary)))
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

/// A row of "Made so far". One with a list opens it on a click, and what the
/// row itself leads to is then below the list.
fn render_row<V: PanelHost>(ix: usize, row: Row, open: bool, cx: &mut Context<V>) -> AnyElement {
    let folds = !row.items.is_empty();
    let name = row.label.clone();
    let (label, label_at) = (row.label.clone(), row.label.clone());
    let line = div()
        .id(("session-panel-row", ix))
        .debug_selector(move || format!("made-{label_at}"))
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
                .text_color(tone_colour(row.tone))
                .child(match (folds, open) {
                    (false, _) => row.value,
                    (true, false) => format!("{} ▸", row.value),
                    (true, true) => format!("{} ▾", row.value),
                }),
        );
    if !folds {
        return opening(line, row.opens, cx).into_any_element();
    }
    let line = line
        .cursor_pointer()
        .hover(|s| s.bg(theme().bg_hover))
        .on_click(cx.listener(move |this: &mut V, _e, _w, cx| {
            this.ui().unfolded.made = (!open).then(|| label.clone());
            cx.notify();
        }));
    if !open {
        return line.into_any_element();
    }
    let items = row.items.into_iter().enumerate();
    let items: Vec<_> = items
        .map(|(at, item)| render_item(ix, at, item, cx))
        .collect();
    let page = row.opens.map(|opens| {
        // "Open Rulebook".
        link(
            "panel-made-page",
            format!("Open {name}"),
            cx,
            move |this: &mut V, _w, cx| this.open_made(&opens, cx),
        )
        .debug_selector(|| "made-page".into())
        .text_color(theme().accent)
    });
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(line)
        .child(
            div()
                .pl(px(10.0))
                .ml(px(2.0))
                .border_l_1()
                .border_color(theme().border_default)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(items)
                .children(page),
        )
        .into_any_element()
}

fn render_item<V: PanelHost>(row: usize, at: usize, item: Item, cx: &mut Context<V>) -> AnyElement {
    let line = div()
        .id(("session-panel-item", row * 1000 + at))
        .debug_selector(move || format!("made-item-{at}"))
        .w_full()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(theme().text_primary)
                        .child(item.title),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(130.0))
                        .text_right()
                        .text_color(tone_colour(item.tone))
                        .child(item.value),
                ),
        )
        .children(item.note.map(|note| wrapped(note, theme().text_secondary)));
    opening(line, item.opens, cx).into_any_element()
}

fn tone_colour(tone: Tone) -> Hsla {
    match tone {
        Tone::Plain => theme().text_secondary,
        Tone::Good => theme().success,
        Tone::Attention => theme().attention,
        Tone::Bad => theme().danger,
    }
}

/// `line`, opening `opens` on a click if there is something to open.
fn opening<V: PanelHost>(
    line: Stateful<Div>,
    opens: Option<Opens>,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    line.when_some(opens, |d, opens| {
        d.cursor_pointer()
            .hover(|s| s.bg(theme().bg_hover))
            .on_click(cx.listener(move |this: &mut V, _e, _w, cx| this.open_made(&opens, cx)))
    })
}

#[cfg(test)]
mod tests {
    use gpui::{
        px, size, AppContext as _, Context, Entity, IntoElement, Modifiers, Render, TestAppContext,
        VisualTestContext, Window,
    };

    use super::super::facts::{Made, PanelFacts};
    use super::super::floor::Posts;
    use super::{
        milestone_text, render_panel, ComposeBar, Draft, Item, Opens, PanelHost, RichView, Row,
        Shown, Tone, Ui, View, What,
    };
    use crate::rich::Conversation;
    use crate::settings::AgentKind;
    use crate::stream::{RichEvent, Said};

    struct Host {
        ui: Ui,
        rich: Entity<RichView>,
        cannot: Option<String>,
        facts: PanelFacts,
        opened: Vec<Opens>,
        draft: Draft,
        told: Vec<String>,
        wants: crate::catch_up::facts::WantsNow,
    }

    impl PanelHost for Host {
        const TERMINAL: &'static str = "here";
        const EDITS_PURPOSE: bool = false;
        fn ui(&mut self) -> &mut Ui {
            &mut self.ui
        }
        fn conversation(&self) -> Option<Entity<RichView>> {
            Some(self.rich.clone())
        }
        fn message_box(&self, cx: &gpui::App) -> Option<Entity<ComposeBar>> {
            Some(self.rich.read(cx).compose_bar().clone())
        }
        fn allow(&mut self, _: bool, _: &mut Context<Self>) {}
        fn pick(&mut self, _: u64, _: usize, _: &mut Window, _: &mut Context<Self>) {}
        fn answer_question(&mut self, _: &str, _: usize, _: &mut Context<Self>) {}
        fn open_terminal(&mut self, _: &mut Window, _: &mut Context<Self>) {}
        fn open_made(&mut self, opens: &Opens, _: &mut Context<Self>) {
            self.opened.push(opens.clone());
        }
        fn draft(&mut self) -> &mut Draft {
            &mut self.draft
        }
        fn tell(&mut self, text: String, _: Draft, _: &mut Context<Self>) -> bool {
            self.told.push(text);
            true
        }
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let shown = Shown {
                facts: &self.facts,
                wants: &self.wants,
                conversation: Some(self.rich.clone()),
                ui: self.ui.clone(),
                cannot: self.cannot.clone(),
                files: None,
                typing: None,
                draft: self.draft.clone(),
                widest: 700.0,
            };
            render_panel(shown, cx)
        }
    }

    fn host<'a>(
        replies: &[String],
        cannot: Option<&str>,
        cx: &'a mut TestAppContext,
    ) -> (Entity<Host>, &'a mut VisualTestContext) {
        let cannot = cannot.map(str::to_string);
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            ui: Ui::default(),
            rich: cx.new(|cx| {
                RichView::new(cx, "s".into(), 13.0, Default::default(), AgentKind::Claude)
            }),
            cannot,
            facts: PanelFacts::default(),
            opened: Vec::new(),
            draft: Draft::default(),
            told: Vec::new(),
            wants: Default::default(),
        });
        let mut c = Conversation::new(Default::default());
        c.push_user_prompt("bake".into());
        for text in replies {
            c.apply_event(RichEvent::TextBlock {
                text: text.clone(),
                said: Said::Reply,
                parent_agent_id: None,
            });
            c.push_user_prompt(crate::stream::Prompt {
                sender: crate::stream::Sender::Floor,
                ..crate::stream::Prompt::from("news")
            });
        }
        host.update(cx, |host, cx| {
            host.rich.update(cx, |view, cx| view.replace(c, None, cx));
            cx.notify();
        });
        cx.simulate_resize(size(px(300.0), px(900.0)));
        cx.run_until_parked();
        (host, cx)
    }

    fn click(what: &'static str, cx: &mut VisualTestContext) {
        let at = cx.debug_bounds(what).unwrap_or_else(|| panic!("{what}"));
        cx.simulate_click(at.center(), Modifiers::default());
        cx.run_until_parked();
    }

    fn open(host: &Entity<Host>, cx: &mut VisualTestContext) -> usize {
        cx.read(|cx| host.read(cx).rich.read(cx).asks().open().len())
    }

    #[gpui::test]
    fn a_row_with_a_list_opens_it_and_its_lines_lead_somewhere(cx: &mut TestAppContext) {
        let (host, cx) = host(&[], None, cx);
        let url = |at: &str| Some(Opens::Url(format!("https://bakery.test/{at}")));
        let item = Item {
            title: "7 · Bake".into(),
            value: "Merged".into(),
            tone: Tone::Good,
            note: Some("Warm".into()),
            opens: url("7"),
        };
        let row = |label: &str, items| Row {
            label: label.into(),
            value: "1".into(),
            tone: Tone::Plain,
            opens: url(label),
            items,
        };
        host.update(cx, |host, cx| {
            host.facts.made = Some(Made {
                rows: vec![row("Plain", vec![]), row("Listed", vec![item])],
                posts: Posts::NotInstalled,
            });
            cx.notify();
        });
        cx.run_until_parked();
        click("made-Plain", cx);
        assert!(cx.debug_bounds("made-item-0").is_none(), "folded at first");
        click("made-Listed", cx);
        click("made-item-0", cx);
        click("made-page", cx);
        let opened = cx.read(|cx| host.read(cx).opened.clone());
        let expected = [url("Plain"), url("7"), url("Listed")];
        assert_eq!(opened.into_iter().map(Some).collect::<Vec<_>>(), expected);
        click("made-Listed", cx);
        let open = cx.read(|cx| host.read(cx).ui.unfolded.made.clone());
        assert_eq!(open, None, "folded again");
    }

    #[gpui::test]
    fn an_offered_answer_is_written_below_your_unsent_words(cx: &mut TestAppContext) {
        let reply = "May I slice it? Shall I clean the oven? Just write \"yes to both\".";
        let (host, cx) = host(&[reply.into()], None, cx);
        let bar = cx.read(|cx| host.read(cx).rich.read(cx).compose_bar().clone());
        bar.update(cx, |bar, cx| bar.restore("Thin slices.", cx));
        click("offer-0", cx);
        let written = cx.read(|cx| bar.read(cx).unsent().0);
        assert_eq!(written, "Thin slices.\nyes to both");
        assert_eq!(open(&host, cx), 2, "open until it is sent");
    }

    #[gpui::test]
    fn an_answer_names_the_question_it_is_for(cx: &mut TestAppContext) {
        let (host, cx) = host(&["Shall I?".into()], None, cx);
        let rich = cx.read(|cx| host.read(cx).rich.clone());
        let json = r#"{"agent.status": {"contract": "agent.status/1", "reply": {"kind": "asks",
            "open": [{"id": "Q4", "text": "Flour?"},
                     {"id": "Q5", "text": "Slice it?", "answers": ["thin", "thick"]}]}}}"#;
        let outcome = crate::rich::locus_status::parse_stdout(json).unwrap();
        rich.update(cx, |view, cx| {
            view.apply_event(RichEvent::AgentStatus { outcome }, cx)
        });
        host.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        click("answer-1-1", cx);
        let bar = cx.read(|cx| rich.read(cx).compose_bar().clone());
        assert_eq!(cx.read(|cx| bar.read(cx).unsent().0), "Q5: thick");
    }

    #[gpui::test]
    fn a_question_leads_to_its_reply_and_can_be_dismissed(cx: &mut TestAppContext) {
        let replies = [
            "May I slice it?".to_string(),
            "Shall I buy flour?".to_string(),
        ];
        let (host, cx) = host(&replies, None, cx);
        click("asked-1", cx);
        let went = cx.read(|cx| host.read(cx).rich.read(cx).last_jump());
        assert_eq!(went, Some(3), "the second reply");
        click("asked-dismiss-0", cx);
        assert_eq!(open(&host, cx), 1);
    }

    #[gpui::test]
    fn the_talk_with_other_sessions_has_its_own_tab(cx: &mut TestAppContext) {
        let (host, cx) = host(&["Fine.".into()], None, cx);
        assert!(
            cx.debug_bounds("panel-tab-agents").is_none(),
            "nothing in it"
        );
        let rich = cx.read(|cx| host.read(cx).rich.clone());
        rich.update(cx, |view, cx| {
            let from = crate::stream::Sender::Session(Some("Baker".into()));
            let prompt = crate::stream::Prompt {
                sender: from,
                ..crate::stream::Prompt::from("The oven is free.")
            };
            view.push_user_prompt(prompt, cx);
        });
        host.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        click("panel-tab-agents", cx);
        click("talk-3", cx);
        let went = cx.read(|cx| rich.read(cx).last_jump());
        assert_eq!(went, Some(3));
    }

    #[gpui::test]
    fn of_many_questions_the_older_ones_fold(cx: &mut TestAppContext) {
        let ask = |n| format!("May I slice loaf {n}{n}{n}{n}?");
        let replies: Vec<_> = (1..=8).map(ask).collect();
        let (host, cx) = host(&replies, None, cx);
        assert_eq!(open(&host, cx), 8);
        assert!(cx.debug_bounds("asked-1").is_none() && cx.debug_bounds("asked-7").is_some());
        click("asked-earlier", cx);
        assert!(cx.debug_bounds("asked-0").is_some());
    }

    #[gpui::test]
    fn what_cannot_be_answered_here_is_still_listed(cx: &mut TestAppContext) {
        let reply = "May I slice it? Just write \"yes\".";
        let (_host, cx) = host(&[reply.into()], Some("View only."), cx);
        assert!(cx.debug_bounds("offer-0").is_none());
        assert!(cx.debug_bounds("asked-0").is_some());
    }

    #[gpui::test]
    fn a_click_on_a_milestone_goes_to_it(cx: &mut TestAppContext) {
        let replies = ["May I slice it?".to_string(), "Sliced.".to_string()];
        let (host, cx) = host(&replies, None, cx);
        let went = |cx: &VisualTestContext| {
            cx.read(|cx| {
                let view = host.read(cx).rich.read(cx);
                (view.last_jump(), view.top_block())
            })
        };
        click("panel-tab-time", cx);
        // Newest first: the question, then the prompt that started it.
        click("milestone-0", cx);
        assert_eq!(went(cx), (Some(1), Some(1)));
        click("milestone-1", cx);
        assert_eq!(went(cx), (Some(0), Some(0)));
        assert!(cx.debug_bounds("milestone-2").is_none());
    }

    #[test]
    fn it_never_opens_on_time() {
        let mut ui = Ui::default();
        assert_eq!(ui.view, View::Now);
        ui.view = View::Time;
        ui.unfolded.milestones = true;
        ui.opened();
        assert_eq!(ui, Ui::default());
        ui.view = View::Floor;
        ui.opened();
        assert_eq!(ui.view, View::Floor, "stays, as before");
    }

    #[test]
    fn milestones_say_what_happened() {
        let said = |what| milestone_text(&what).0;
        let tests = |passed, failed| said(What::Tests { passed, failed });
        assert_eq!(tests(1, 0), "1 test passed");
        assert_eq!(tests(20, 3), "3 of 23 tests failed");
        let pull = What::PullRequest("pull request o/r#12".into());
        assert_eq!(said(pull), "Pull request 12");
        assert_eq!(said(What::Commit(None)), "Commit");
        let notice = "[From the Floor]\n#7 bread: \"The oven is hot\"";
        let notice = What::Floor(notice.into());
        assert_eq!(said(notice), "From the Floor: The oven is hot");
    }

    fn plan(text: &str, written_at: u64) -> crate::session_panel::plan::Plan {
        crate::session_panel::plan::Plan {
            path: "/plans/bread.md".into(),
            written_at,
            text: text.into(),
            problem: None,
        }
    }

    /// A panel with a plan of three lines: a title and two steps.
    fn with_plan<'a>(
        cannot: Option<&str>,
        cx: &'a mut TestAppContext,
    ) -> (Entity<Host>, &'a mut VisualTestContext) {
        let (host, cx) = host(&[], cannot, cx);
        host.update(cx, |host, cx| {
            host.facts.plan = Some(plan("# Bread\n1. Mix\n2. Bake", 100));
            cx.notify();
        });
        cx.simulate_resize(size(px(800.0), px(900.0)));
        cx.run_until_parked();
        (host, cx)
    }

    fn told(host: &Entity<Host>, cx: &VisualTestContext) -> Vec<String> {
        cx.read(|cx| host.read(cx).told.clone())
    }

    fn comment(line: &'static str, text: &str, cx: &mut VisualTestContext) {
        click(line, cx);
        cx.simulate_input(text);
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_plan_has_its_own_wider_tab_and_waits_under_needs_you(cx: &mut TestAppContext) {
        let (host, cx) = with_plan(None, cx);
        let width =
            |cx: &mut VisualTestContext| cx.debug_bounds("session-panel").unwrap().size.width;
        assert_eq!(width(cx), px(320.0));
        click("plan-read", cx);
        assert_eq!(width(cx), px(640.0));
        click("panel-tab-now", cx);
        click("plan-row", cx);
        assert!(cx.debug_bounds("plan-line-2").is_some());

        host.update(cx, |host, cx| {
            host.facts.plan = None;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(width(cx), px(320.0), "back on Now");
    }

    #[gpui::test]
    fn a_plan_is_started_from_now_with_one_click(cx: &mut TestAppContext) {
        let (host, cx) = with_plan(None, cx);
        click("plan-start-now", cx);
        assert_eq!(told(&host, cx), ["Start the plan"]);
        // `debug_bounds` keeps what is gone, so click where it was.
        click("plan-start-now", cx);
        assert_eq!(told(&host, cx).len(), 1, "not twice");
        host.update(cx, |host, cx| {
            host.rich.update(cx, |view, cx| {
                let mut start = crate::stream::Prompt::from("Start the plan");
                start.at = Some(110);
                view.add(crate::transcript::TranscriptEvent::At(Some(110)), cx);
                view.push_user_prompt(start, cx);
            });
            cx.notify();
        });
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(60));
        click("plan-start-now", cx);
        assert_eq!(told(&host, cx).len(), 1, "needs you no more");
        click("plan-row", cx);
        assert!(cx.debug_bounds("plan-line-2").is_some(), "still in reach");
        assert!(cx.debug_bounds("plan-start").is_none());
    }

    #[gpui::test]
    fn comments_are_written_on_lines_and_sent_together(cx: &mut TestAppContext) {
        let enter = gpui::KeyBinding::new(
            "enter",
            crate::text_input::Submit,
            Some(crate::text_input::KEY_CONTEXT),
        );
        cx.update(|cx| cx.bind_keys([enter]));
        let (host, cx) = with_plan(None, cx);
        click("panel-tab-plan", cx);
        comment("plan-line-2", "Longer", cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let draft = cx.read(|cx| host.read(cx).draft.clone());
        assert_eq!(draft, Draft::default(), "cancelled");

        comment("plan-line-2", "Longer", cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        // Clicking another line keeps what was being typed, and so does Send.
        comment("plan-line-1", "Sift", cx);
        comment("plan-line-0", "Rye", cx);
        click("plan-edit-0", cx);
        cx.simulate_input(" still");
        click("plan-add", cx);
        click("plan-remove-2", cx);
        assert!(told(&host, cx).is_empty());
        click("plan-send", cx);
        let sent = told(&host, cx).remove(0);
        let quoted = "> Mix\nSift\n\n> Bake\nLonger still\n\n";
        assert!(sent.contains(quoted), "{sent}");
        assert!(!sent.contains("Rye") && sent.ends_with("Don't start the plan yet."));
    }

    #[gpui::test]
    fn what_changed_after_your_comments_is_marked(cx: &mut TestAppContext) {
        let (host, cx) = with_plan(None, cx);
        click("panel-tab-plan", cx);
        comment("plan-line-2", "Longer", cx);
        click("plan-send", cx);
        assert!(cx.debug_bounds("plan-changed-2").is_none());
        host.update(cx, |host, cx| {
            host.facts.plan = Some(plan("# Bread\n1. Mix\n2. Bake for an hour", 120));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("plan-changed-2").is_some());
        assert!(cx.debug_bounds("plan-changed-1").is_none());
    }

    #[gpui::test]
    fn a_plan_is_not_answered_into_something_else(cx: &mut TestAppContext) {
        let (host, cx) = with_plan(None, cx);
        let permission = crate::catch_up::facts::WantsNow::Permission {
            tool: "Bash".into(),
            purpose: "run it".into(),
            target: None,
        };
        for ended in [false, true] {
            host.update(cx, |host, cx| {
                host.facts.ended = ended;
                host.wants = match ended {
                    true => Default::default(),
                    false => permission.clone(),
                };
                host.ui.view = View::Now;
                cx.notify();
            });
            cx.run_until_parked();
            click("plan-start-now", cx);
            assert!(told(&host, cx).is_empty(), "{ended}");
            click("panel-tab-plan", cx);
            assert!(cx.debug_bounds("plan-start").is_none(), "{ended}");
        }
        // A comment can be written meanwhile.
        comment("plan-line-1", "Sift", cx);
        assert!(cx.debug_bounds("plan-add").is_some());
        assert!(cx.debug_bounds("plan-send").is_none());
    }

    #[gpui::test]
    fn who_may_only_look_can_read_the_plan(cx: &mut TestAppContext) {
        let (_host, cx) = with_plan(Some("View only."), cx);
        assert!(cx.debug_bounds("plan-start-now").is_none());
        click("plan-read", cx);
        click("plan-line-1", cx);
        assert!(cx.debug_bounds("plan-add").is_none());
        assert!(cx.debug_bounds("plan-start").is_none());
    }
}
