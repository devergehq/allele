//! Finding what you said, what Claude answered and what failed (DEV-2046).
//!
//! The message you are reading an answer to stays in a line above the
//! conversation. ⌥↑ and ⌥↓ go from one of your messages to the next.

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::document::{BlockId, BlockKind, RichDocument};
use super::reader::JumpKind;
use super::rich_view::RichView;
use super::scrollbar;
use super::selection::{NextMessage, PreviousMessage};
use crate::catch_up::facts::{clock_time, first_line};
use crate::theme::theme;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Way {
    Back,
    On,
}

/// Room for the pinned line. Always kept, so that nothing moves when the line
/// comes and goes.
fn pin_height(font_size: f32) -> Pixels {
    px(crate::terminal::line_height(font_size) + 6.0)
}

/// What the pinned line says of a message.
fn line(document: &RichDocument, id: BlockId) -> Option<(SharedString, Option<String>)> {
    let BlockKind::UserPrompt { prompt } = &document.block(id)?.kind else {
        return None;
    };
    let text = match first_line(&prompt.text) {
        "" => "A picture",
        text => text,
    };
    Some((text.to_string().into(), prompt.at.map(clock_time)))
}

impl RichView {
    /// The first block that can be seen. During a frame, once the list has
    /// been laid out, it is that frame's.
    fn first_shown(&self) -> Option<BlockId> {
        let list = self.list_state();
        self.selection()
            .first_below(list.viewport_bounds().top())
            .or_else(|| {
                let top = list.logical_scroll_top().item_ix;
                self.document().blocks().get(top).map(|b| b.id)
            })
    }

    /// Your last message above what can be seen.
    pub(super) fn pinned(&self) -> Option<BlockId> {
        let shown = self.first_shown()?;
        let yours = self.points(JumpKind::Yours);
        let before = yours.partition_point(|id| *id < shown);
        yours.get(before.checked_sub(1)?).copied()
    }

    /// Go to the one before or after what is at the top, or after the last
    /// one gone to while that can be seen.
    pub(super) fn jump(&mut self, kind: JumpKind, way: Way, cx: &mut Context<Self>) {
        let list = self.list_state().clone();
        let top = list.viewport_bounds().top();
        let last = self
            .last_jump()
            .filter(|id| self.selection().shows(*id, &list));
        let points = self.points(kind);
        let to = match (last.or_else(|| self.first_shown()), way) {
            (None, _) => points.last().copied(),
            (Some(from), Way::Back) => {
                // One that began above the window is gone back to first.
                let cut = last.is_none() && self.selection().starts_above(from, top);
                let before = points.partition_point(|id| *id < from || (cut && *id == from));
                before.checked_sub(1).map(|at| points[at])
            }
            (Some(from), Way::On) => points
                .get(points.partition_point(|id| *id <= from))
                .copied(),
        };
        match (to, way) {
            (Some(id), _) => self.go_to(id),
            (None, Way::On) => scrollbar::to_end(&list),
            (None, Way::Back) => return,
        }
        cx.notify();
    }

    /// Go to the one before what is at the top, or else to the last one.
    pub(super) fn jump_round(&mut self, kind: JumpKind, cx: &mut Context<Self>) {
        let before = (
            self.last_jump(),
            self.list_state().logical_scroll_top().item_ix,
        );
        self.jump(kind, Way::Back, cx);
        let after = (
            self.last_jump(),
            self.list_state().logical_scroll_top().item_ix,
        );
        if before == after {
            if let Some(id) = self.points(kind).last().copied() {
                self.go_to(id);
                cx.notify();
            }
        }
    }

    pub(super) fn previous_message(
        &mut self,
        _: &PreviousMessage,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump(JumpKind::Yours, Way::Back, cx);
    }

    pub(super) fn next_message(&mut self, _: &NextMessage, _: &mut Window, cx: &mut Context<Self>) {
        self.jump(JumpKind::Yours, Way::On, cx);
    }

    /// Room for the pinned line above `feed`, and the line. It is made while
    /// the frame is laid out: only then is it known what the list shows.
    pub(super) fn under_pin(&self, feed: Div, cx: &mut Context<Self>) -> Div {
        let font_size = self.font_size();
        let height = pin_height(font_size);
        let view = cx.entity();
        let pin = canvas(
            move |bounds, window, cx| {
                let (id, (text, at)) = {
                    let view = view.read(cx);
                    let id = view.pinned()?;
                    (id, line(view.document(), id)?)
                };
                let mut drawn = render_pin(text, at, font_size, view.downgrade(), id);
                let room = bounds.size.map(AvailableSpace::Definite);
                drawn.prepaint_as_root(bounds.origin, room, window, cx);
                Some(drawn)
            },
            |_, drawn, window, cx| {
                if let Some(mut drawn) = drawn {
                    drawn.paint(window, cx);
                }
            },
        );
        div()
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .pt(height)
            .font_family(crate::theme::FONT_MONO)
            .line_height(px(crate::terminal::line_height(font_size)))
            .child(feed)
            .child(pin.absolute().top_0().left_0().right_0().h(height))
    }
}

fn render_pin(
    text: SharedString,
    at: Option<String>,
    font_size: f32,
    view: WeakEntity<RichView>,
    id: BlockId,
) -> AnyElement {
    let row = div()
        .id("pinned-message")
        .debug_selector(|| "pinned-message".into())
        .size_full()
        .px(px(10.0))
        .flex()
        .items_center()
        .gap(px(10.0))
        .bg(theme().tint_accent_soft)
        .border_l_4()
        .border_color(theme().accent)
        .cursor_pointer()
        .hover(|s| s.bg(theme().bg_hover))
        .text_size(px(font_size))
        .child(
            div()
                .flex_shrink_0()
                .text_color(theme().accent)
                .font_weight(FontWeight::BOLD)
                .child("You"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(theme().text_primary)
                .child(text),
        )
        .when_some(at, |row, at| {
            row.child(
                div()
                    .flex_shrink_0()
                    .text_color(theme().text_secondary)
                    .child(at),
            )
        })
        .on_click(move |_, _, cx| {
            let _ = view.update(cx, |view, cx| {
                view.go_to(id);
                cx.notify();
            });
        });
    div()
        .size_full()
        .px(px(12.0))
        .child(
            super::column::framed(font_size, row)
                .h_full()
                .items_stretch(),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::{px, size, Entity, KeyBinding, ListOffset, TestAppContext, VisualTestContext};

    // Named: gpui's glob hides `#[test]`.
    use super::{BlockId, JumpKind, NextMessage, PreviousMessage, RichView};
    use crate::rich::selection::KEY_CONTEXT;
    use crate::rich::Conversation;
    use crate::settings::AgentKind;
    use crate::stream::{Prompt, RichEvent, Said, Sender};

    fn said(text: String, said: Said) -> RichEvent {
        RichEvent::TextBlock {
            text,
            said,
            parent_agent_id: None,
        }
    }

    /// Ten rounds of: your message, a note, a message of another session, a
    /// long reply. Their ids are 4n to 4n + 3.
    fn window(cx: &mut TestAppContext) -> (Entity<RichView>, &mut VisualTestContext) {
        let (view, cx) = cx.add_window_view(|_, cx| {
            let kind = AgentKind::Claude;
            RichView::new(cx, "s".into(), 13.0, Default::default(), kind)
        });
        view.update(cx, |view, cx| {
            let mut c = Conversation::new(Default::default());
            for n in 0..10 {
                c.push_user_prompt(format!("loaf {n}").as_str().into());
                c.apply_event(said("I'll knead.".into(), Said::Note));
                c.push_user_prompt(Prompt {
                    sender: Sender::Session(None),
                    ..Prompt::from("flour is here")
                });
                c.apply_event(said("baked\n\n".repeat(60), Said::Reply));
            }
            view.replace(c, None, cx);
        });
        cx.update(|window, cx| {
            cx.bind_keys([
                KeyBinding::new("alt-up", PreviousMessage, Some(KEY_CONTEXT)),
                KeyBinding::new("alt-down", NextMessage, Some(KEY_CONTEXT)),
            ]);
            let box_ = view.read(cx).compose_bar().clone();
            window.focus(&gpui::Focusable::focus_handle(&box_, cx), cx);
        });
        cx.simulate_resize(size(px(800.0), px(600.0)));
        cx.run_until_parked();
        (view, cx)
    }

    fn pinned(view: &Entity<RichView>, cx: &mut VisualTestContext) -> Option<BlockId> {
        cx.read(|cx| view.read(cx).pinned())
    }

    fn top(view: &Entity<RichView>, cx: &mut VisualTestContext) -> usize {
        cx.read(|cx| view.read(cx).list_state().logical_scroll_top().item_ix)
    }

    #[gpui::test]
    fn your_message_is_pinned_while_you_read_the_answer(cx: &mut TestAppContext) {
        let (view, cx) = window(cx);
        assert_eq!(pinned(&view, cx), Some(36), "at the end");
        let pin = cx
            .debug_bounds("pinned-message")
            .expect("in the first frame");
        cx.simulate_click(pin.center(), Default::default());
        assert_eq!(top(&view, cx), 36);
        cx.run_until_parked();
        assert_eq!(pinned(&view, cx), Some(32), "that one is in view now");
        // Within the reply to the third.
        view.update(cx, |view, cx| {
            view.list_state().scroll_to(ListOffset {
                item_ix: 11,
                offset_in_item: px(200.0),
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(pinned(&view, cx), Some(8));
        view.update(cx, |view, cx| {
            view.list_state().scroll_to(ListOffset::default());
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(pinned(&view, cx), None);
    }

    #[gpui::test]
    fn the_keys_go_from_message_to_message(cx: &mut TestAppContext) {
        let (view, cx) = window(cx);
        for at in [36, 32, 28] {
            cx.simulate_keystrokes("alt-up");
            cx.run_until_parked();
            assert_eq!(top(&view, cx), at);
        }
        cx.simulate_keystrokes("alt-down");
        cx.run_until_parked();
        assert_eq!(top(&view, cx), 32);
        for _ in 0..12 {
            cx.simulate_keystrokes("alt-up");
            cx.run_until_parked();
        }
        assert_eq!(top(&view, cx), 0, "it stays at the first");
        for _ in 0..10 {
            cx.simulate_keystrokes("alt-down");
            cx.run_until_parked();
        }
        let list = cx.read(|cx| view.read(cx).list_state().clone());
        assert!(crate::rich::scrollbar::is_at_end(&list), "after the last");
    }

    #[gpui::test]
    fn what_others_say_is_one_line_until_opened(cx: &mut TestAppContext) {
        let (view, cx) = window(cx);
        let folded = |id, cx: &mut VisualTestContext| {
            cx.read(|cx| view.read(cx).document().block(id).unwrap().collapsed)
        };
        assert!(!folded(36, cx), "yours");
        assert!(folded(38, cx), "another session's");
        view.update(cx, |view, cx| view.show_block(38, cx));
        cx.run_until_parked();
        assert!(!folded(38, cx), "opened by going there");
        let name = cx.debug_bounds("prompt-38").unwrap();
        cx.simulate_click(name.center(), Default::default());
        assert!(folded(38, cx));
    }

    #[gpui::test]
    fn only_yours_and_real_replies_are_counted(cx: &mut TestAppContext) {
        let (view, cx) = window(cx);
        cx.read(|cx| {
            let view = view.read(cx);
            let tens = |from: usize| (0..10).map(|n| from + 4 * n).collect::<Vec<_>>();
            assert_eq!(view.points(JumpKind::Yours), tens(0));
            assert_eq!(view.points(JumpKind::Reply), tens(3));
            assert!(view.points(JumpKind::Failed).is_empty());
        });
        // The strip goes back through them, and round again.
        for at in [39, 35] {
            view.update(cx, |view, cx| view.jump_round(JumpKind::Reply, cx));
            cx.run_until_parked();
            assert_eq!(top(&view, cx), at);
        }
    }
}
