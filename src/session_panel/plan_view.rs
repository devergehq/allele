//! How the plan is drawn in the side panel, and what clicks on it do
//! (DEV-2191). The same for a session on this Mac and on another.

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::draw::{asked_for, button, heading, link, needs_you, wrapped, PanelHost, View};
use super::plan::{self, Comment, Draft, Kind, Line, Plan, Stage, Typing};
use crate::catch_up::facts::{clock_time, WantsNow};
use crate::decisions::ago;
use crate::rich::markdown::{self, TypeStyle};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::{theme, with_alpha};

/// Everything the panel says about one plan.
pub(super) struct Reading<'a> {
    pub plan: &'a Plan,
    pub lines: Vec<Line>,
    pub stage: Stage,
    pub draft: &'a Draft,
    /// Why this Mac can do nothing with it.
    pub cannot: Option<&'a str>,
    /// Why nothing can be sent just now. A comment can still be written.
    pub stuck: Option<String>,
}

impl<'a> Reading<'a> {
    pub fn new(
        plan: &'a Plan,
        stage: Stage,
        draft: &'a Draft,
        cannot: Option<&'a str>,
        ended: bool,
        wants: &WantsNow,
    ) -> Self {
        let blocked = matches!(
            wants,
            WantsNow::Permission { .. } | WantsNow::TerminalOnly { .. }
        );
        let stuck = if let Some(why) = cannot {
            Some(why.to_string())
        } else if ended {
            Some("Resume the session first.".into())
        } else if blocked {
            // Typed now, it would land on that.
            Some("Claude asks something else first.".into())
        } else if draft.on_its_way() && matches!(stage, Stage::Waiting | Stage::Left) {
            // Nothing in the conversation says that it arrived.
            Some("Sending…".into())
        } else {
            None
        };
        Self {
            plan,
            lines: plan::lines(&plan.text),
            stage,
            draft,
            cannot,
            stuck,
        }
    }

    fn unsent(&self) -> usize {
        let new = self.draft.typing.as_ref();
        let new = new.is_some_and(|typing| typing.is_new());
        self.draft.comments.len() + usize::from(new)
    }
}

// ── What clicks do ───────────────────────────────────────────────

fn write<V: PanelHost>(
    this: &mut V,
    (ix, line): (usize, String),
    changes: Option<usize>,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    // What was being typed on another line is not lost.
    keep(this, cx);
    let old = changes.and_then(|at| this.draft().comments.get(at));
    let old = old.map(|c| c.text.clone()).unwrap_or_default();
    let input = cx.new(|cx| TextInput::new(cx, old, "What should change?"));
    cx.subscribe(&input, |this: &mut V, _, event, cx| match event {
        TextInputEvent::Submitted => keep(this, cx),
        // "Send" counts it once there is something in it.
        TextInputEvent::Changed => cx.notify(),
    })
    .detach();
    window.focus(&input.focus_handle(cx), cx);
    this.draft().type_on(ix, &line, changes, input);
    cx.notify();
}

fn keep<V: PanelHost>(this: &mut V, cx: &mut Context<V>) {
    let typed = this.draft().typing.as_ref().map(|t| t.input.clone());
    if let Some(input) = typed {
        let text = input.read(cx).text().to_string();
        this.draft().keep(&text);
        cx.notify();
    }
}

fn send<V: PanelHost>(this: &mut V, plan: &Plan, start: bool, cx: &mut Context<V>) {
    if this.draft().on_its_way() {
        return;
    }
    keep(this, cx);
    let was = this.draft().clone();
    let Some(text) = was.message(plan, start) else {
        return;
    };
    if this.tell(text, was, cx) {
        this.draft().went(plan);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(plan::ON_ITS_WAY).await;
            // The buttons come back if it never arrived.
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
    cx.notify();
}

fn sends<V: PanelHost>(
    id: &'static str,
    label: String,
    main: bool,
    start: bool,
    plan: &Plan,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let plan = plan.clone();
    button(id, label, main)
        .debug_selector(move || id.into())
        .flex_shrink_0()
        .on_click(cx.listener(move |this: &mut V, _e, _w, cx| send(this, &plan, start, cx)))
}

pub(super) fn open<V: PanelHost>(this: &mut V, cx: &mut Context<V>) {
    this.ui().view = View::Plan;
    cx.notify();
}

// ── On Now ───────────────────────────────────────────────────────

/// Under "Needs you".
pub(super) fn render_ask<V: PanelHost>(on: &Reading, cx: &mut Context<V>) -> AnyElement {
    let text = match (&on.plan.problem, plan::title(&on.lines)) {
        (Some(why), _) => format!("Allele can't read it: {why}."),
        (None, title) => match plan::summary(&on.lines) {
            Some(summary) => format!("{title}. {summary}."),
            None => title,
        },
    };
    let read = button("plan-read", "Read the plan".into(), true)
        .debug_selector(|| "plan-read".into())
        .on_click(cx.listener(|this: &mut V, _e, _w, cx| open(this, cx)));
    let start = on.stuck.is_none().then(|| {
        let label = match on.unsent() {
            0 => plan::START,
            _ => "Send comments and start",
        };
        sends("plan-start-now", label.into(), false, true, on.plan, cx)
    });
    needs_you(Some(format!("written {}", ago(on.plan.written_at))))
        .child(asked_for("Claude has a plan for you to read".into()))
        .child(wrapped(text, theme().text_secondary))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .child(read)
                .children(start),
        )
        .children(
            on.stuck
                .clone()
                .map(|why| wrapped(why, theme().text_secondary)),
        )
        .into_any_element()
}

/// Its row in "Made so far".
pub(super) fn render_row<V: PanelHost>(
    on: &Reading,
    wants: &WantsNow,
    cx: &mut Context<V>,
) -> AnyElement {
    let (value, colour) = match on.stage {
        _ if plan::waits(on.stage, wants) => ("Waiting for you".into(), theme().attention),
        Stage::Waiting => ("Written".into(), theme().text_secondary),
        Stage::Commented => ("Has your comments".into(), theme().text_secondary),
        Stage::Started { at } => (
            format!("Started {}", clock_time(at)),
            theme().text_secondary,
        ),
        Stage::Left => ("Not started".into(), theme().text_secondary),
    };
    div()
        .id("plan-row")
        .debug_selector(|| "plan-row".into())
        .w_full()
        .flex()
        .flex_row()
        .justify_between()
        .gap(px(12.0))
        .cursor_pointer()
        .hover(|s| s.bg(theme().bg_hover))
        .child(div().text_color(theme().text_primary).child("Plan"))
        .child(div().text_color(colour).child(value))
        .on_click(cx.listener(|this: &mut V, _e, _w, cx| open(this, cx)))
        .into_any_element()
}

// ── The plan itself ──────────────────────────────────────────────

/// The plan, and below it what can be done with it.
pub(super) fn render<V: PanelHost>(on: &Reading, cx: &mut Context<V>) -> Vec<AnyElement> {
    let mut body = div()
        .id("plan-text")
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .px(px(15.0))
        .py(px(14.0))
        .flex()
        .flex_col()
        .gap(px(2.0));
    if let Some(why) = &on.plan.problem {
        let text = format!(
            "The plan is in {}, but Allele can't read it: {why}.",
            on.plan.path
        );
        return vec![body.child(wrapped(text, theme().danger)).into_any_element()];
    }

    let changed = changed(on);
    let has_title = on.lines.first().is_some_and(|l| l.kind == Kind::Title);
    if !has_title {
        body = body.child(
            wrapped(caption(on), theme().text_dim)
                .text_size(px(11.0))
                .px(px(8.0)),
        );
    }
    for (ix, line) in on.lines.iter().enumerate() {
        body = body.child(render_line(on, ix, line, changed[ix], cx));
        if line.kind == Kind::Title {
            let caption = wrapped(caption(on), theme().text_dim);
            body = body.child(caption.text_size(px(11.0)).px(px(8.0)).pb(px(8.0)));
        }
        body = body.children(render_comments(on, Some(ix), cx));
    }
    let gone = render_comments(on, None, cx);
    if !gone.is_empty() {
        body = body
            .child(
                heading(
                    "On lines that are not in the plan any more",
                    theme().text_secondary,
                )
                .pt(px(14.0)),
            )
            .children(gone);
    }
    let mut all = vec![body.into_any_element()];
    all.extend(render_actions(on, cx));
    all
}

/// Which lines are not as they were when the user last commented.
fn changed(on: &Reading) -> Vec<bool> {
    let before = on.draft.before.as_ref();
    // Once it runs, a change is Claude ticking something off.
    let before = before.filter(|_| !matches!(on.stage, Stage::Started { .. }));
    match before {
        Some(before) => plan::changed(&plan::lines(&before.text), &on.lines),
        None => vec![false; on.lines.len()],
    }
}

fn comments(n: usize) -> String {
    match n {
        1 => "comment".to_string(),
        n => format!("{n} comments"),
    }
}

fn caption(on: &Reading) -> String {
    let when = ago(on.plan.written_at);
    match (on.stage, &on.draft.before) {
        (Stage::Started { at }, _) => format!("Started {}", clock_time(at)),
        (_, Some(before)) if before.text != on.plan.text => {
            format!("Changed {when}, after your {}", comments(before.comments))
        }
        (_, Some(before)) => format!("Not changed since your {}", comments(before.comments)),
        _ => format!("Written {when}"),
    }
}

fn render_line<V: PanelHost>(
    on: &Reading,
    ix: usize,
    line: &Line,
    changed: bool,
    cx: &mut Context<V>,
) -> AnyElement {
    let (size, colour) = match line.kind {
        Kind::Title => (17.0, theme().text_primary),
        Kind::Heading => (13.0, theme().text_primary),
        _ => (12.5, theme().text_body),
    };
    let text = match line.kind {
        Kind::Code => div()
            .font_family(crate::theme::FONT_MONO)
            .text_size(px(11.5))
            .text_color(colour)
            .child(line.text.clone()),
        _ => {
            let style = TypeStyle::Document { size };
            // Escaped, or "1. " in a heading would become a list of its own.
            let text = match line.text.split_once(". ") {
                Some((n, rest)) if n.chars().all(|c| c.is_ascii_digit()) => {
                    format!("{n}\\. {rest}")
                }
                _ => line.text.clone(),
            };
            let text = match line.kind {
                // The renderer sets the weight itself.
                Kind::Title | Kind::Heading => format!("**{}**", text.replace("**", "")),
                _ => text,
            };
            markdown::render(&text, colour, style, ix as u64, None)
        }
    };
    let marker = match &line.kind {
        Kind::Item { marker, depth } => Some((marker.clone(), *depth)),
        _ => None,
    };
    let depth = marker.as_ref().map_or(0, |(_, depth)| *depth);
    let group = SharedString::from(format!("plan-line-{ix}"));
    let commented = on.draft.comments.iter();
    let commented = commented.filter(|c| c.place(&on.lines) == Some(ix)).count() > 0;
    let can = on.cannot.is_none();
    let what = line.text.clone();
    let note = |text: &'static str, colour| {
        div()
            .flex_shrink_0()
            .pt(px(3.0))
            .text_size(px(11.0))
            .text_color(colour)
            .child(text)
    };
    div()
        .id(("plan-line", ix))
        .debug_selector(move || format!("plan-line-{ix}"))
        .group(group.clone())
        .relative()
        .w_full()
        .px(px(8.0))
        .py(px(1.0))
        .when(line.kind == Kind::Heading, |d| d.mt(px(12.0)))
        .rounded(px(5.0))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .when(commented, |d| d.bg(theme().bg_raised))
        .when(changed, |d| d.bg(with_alpha(theme().success, 0.10)))
        .children(marker.map(|(marker, _)| {
            div()
                .flex_shrink_0()
                .ml(px(14.0 * depth as f32))
                .min_w(px(16.0))
                .pt(px(3.0))
                .text_size(px(size))
                .text_color(theme().text_secondary)
                .child(marker)
        }))
        .child(div().flex_1().min_w_0().child(text))
        .children(changed.then(|| {
            note("Changed", theme().success).debug_selector(move || format!("plan-changed-{ix}"))
        }))
        .when(can, |d| {
            // Over the end of the line, so it takes no room from it.
            let label = note("Comment", theme().accent)
                .absolute()
                .top(px(1.0))
                .right(px(8.0))
                .pl(px(8.0))
                .bg(theme().bg_hover)
                .invisible()
                .group_hover(group, |s| s.visible());
            d.cursor_pointer()
                .hover(|s| s.bg(theme().bg_hover))
                .child(label)
                .on_click(cx.listener(move |this: &mut V, _e, window, cx| {
                    write(this, (ix, what.clone()), None, window, cx);
                }))
        })
        .into_any_element()
}

/// The comments on one line, and the one being typed there. `None` for those
/// on lines that are gone.
fn render_comments<V: PanelHost>(
    on: &Reading,
    at: Option<usize>,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let mut all = Vec::new();
    let typing = on.draft.typing.as_ref();
    let typing = typing.filter(|typing| typing.place(&on.lines) == at);
    for (n, comment) in on.draft.comments.iter().enumerate() {
        if comment.place(&on.lines) != at {
            continue;
        }
        match typing.filter(|typing| typing.changes(n)) {
            Some(typing) => all.push(render_typing(typing, cx)),
            None => all.push(render_comment(n, comment, at, cx)),
        }
    }
    all.extend(typing.filter(|t| t.is_new()).map(|t| render_typing(t, cx)));
    all
}

fn render_comment<V: PanelHost>(
    n: usize,
    comment: &Comment,
    at: Option<usize>,
    cx: &mut Context<V>,
) -> AnyElement {
    let line = (at.unwrap_or(usize::MAX), comment.quoted().to_string());
    let edit = link(("plan-edit", n), "Edit", cx, move |this: &mut V, w, cx| {
        write(this, line.clone(), Some(n), w, cx);
    });
    let remove = link(
        ("plan-remove", n),
        "Remove",
        cx,
        move |this: &mut V, _, cx| {
            this.draft().remove(n);
            cx.notify();
        },
    );
    let quote = at
        .is_none()
        .then(|| wrapped(format!("> {}", comment.quoted()), theme().text_dim).text_size(px(11.0)));
    div()
        .ml(px(32.0))
        .my(px(2.0))
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(5.0))
        .bg(with_alpha(theme().accent, 0.14))
        .flex()
        .flex_col()
        .children(quote)
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(
                    wrapped(comment.text.clone(), theme().text_primary)
                        .w_auto()
                        .flex_1(),
                )
                .child(
                    edit.flex_shrink_0()
                        .debug_selector(move || format!("plan-edit-{n}")),
                )
                .child(
                    remove
                        .flex_shrink_0()
                        .debug_selector(move || format!("plan-remove-{n}")),
                ),
        )
        .into_any_element()
}

fn render_typing<V: PanelHost>(typing: &Typing, cx: &mut Context<V>) -> AnyElement {
    let cancel = |this: &mut V, cx: &mut Context<V>| {
        this.draft().typing = None;
        cx.notify();
    };
    let label = match typing.is_new() {
        true => "Add comment",
        false => "Save comment",
    };
    div()
        .ml(px(32.0))
        .my(px(3.0))
        .p(px(8.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(theme().accent)
        .bg(theme().bg_sunken)
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_key_down(cx.listener(move |this: &mut V, e: &KeyDownEvent, _w, cx| {
            if e.keystroke.key == "escape" {
                cx.stop_propagation();
                cancel(this, cx);
            }
        }))
        .child(
            div()
                .w_full()
                .overflow_hidden()
                .text_color(theme().text_primary)
                .child(typing.input.clone()),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    wrapped("Return adds it, Escape cancels".into(), theme().text_dim)
                        .text_size(px(11.0))
                        .w_auto()
                        .flex_1(),
                )
                .child(
                    button("plan-cancel", "Cancel".into(), false)
                        .debug_selector(|| "plan-cancel".into())
                        .flex_shrink_0()
                        .on_click(cx.listener(move |this: &mut V, _e, _w, cx| cancel(this, cx))),
                )
                .child(
                    button("plan-add", label.into(), true)
                        .debug_selector(|| "plan-add".into())
                        .flex_shrink_0()
                        .on_click(cx.listener(|this: &mut V, _e, _w, cx| keep(this, cx))),
                ),
        )
        .into_any_element()
}

/// The bar below the plan. A plan that has started needs none, unless the
/// user has more to say about it.
fn render_actions<V: PanelHost>(on: &Reading, cx: &mut Context<V>) -> Option<AnyElement> {
    let unsent = on.unsent();
    let started = matches!(on.stage, Stage::Started { .. });
    if started && unsent == 0 {
        return None;
    }
    let says = match (&on.stuck, unsent) {
        (Some(why), _) => why.clone(),
        (None, 0) => "Click a line to comment on it".to_string(),
        (None, 1) => "1 comment, not sent yet".to_string(),
        (None, n) => format!("{n} comments, not sent yet"),
    };
    let mut buttons = Vec::new();
    if on.stuck.is_none() {
        if !started {
            let label = if unsent == 0 {
                plan::START
            } else {
                "Send and start"
            };
            let main = unsent == 0;
            buttons.push(sends("plan-start", label.into(), main, true, on.plan, cx));
        }
        if unsent > 0 {
            let label = if unsent == 1 {
                "Send comment"
            } else {
                "Send comments"
            };
            buttons.push(sends("plan-send", label.into(), true, false, on.plan, cx));
        }
    }
    Some(
        div()
            .w_full()
            .flex_shrink_0()
            .px(px(15.0))
            .py(px(10.0))
            .border_t_1()
            .border_color(theme().border_subtle)
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                wrapped(says, theme().text_secondary)
                    .w_auto()
                    .flex_1()
                    .min_w(px(120.0)),
            )
            .children(buttons)
            .into_any_element(),
    )
}
