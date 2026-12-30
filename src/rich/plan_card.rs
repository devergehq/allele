//! The card that points to a plan (DEV-2191). The side panel shows the plan.

use gpui::*;

use super::column::framed;
use super::{RichView, RichViewEvent};
use crate::theme::theme;

/// Points to a plan that waits for the user (DEV-2191).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanCard {
    pub title: String,
    pub summary: String,
}

impl RichView {
    pub fn set_plan(&mut self, plan: Option<PlanCard>, cx: &mut Context<Self>) {
        if self.plan != plan {
            self.plan = plan;
            cx.notify();
        }
    }

    /// Below what Claude said about it, and in sight while it waits.
    pub(super) fn render_plan(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let plan = self.plan.as_ref()?;
        let size = self.font_size();
        let card = div()
            .id("plan-card")
            .debug_selector(|| "plan-card".into())
            .w_full()
            .min_w_0()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme().accent)
            .cursor_pointer()
            .hover(|s| s.bg(theme().bg_hover))
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_color(theme().text_primary)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(plan.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(size - 1.0))
                            .text_color(theme().text_secondary)
                            .child(plan.summary.clone()),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(size - 1.0))
                    .text_color(theme().text_secondary)
                    .child("Open in the panel"),
            )
            .on_click(cx.listener(|_this, _event, _window, cx| cx.emit(RichViewEvent::OpenPlan)));
        Some(
            div()
                .flex_shrink_0()
                .px(px(12.0))
                .py(px(6.0))
                .text_size(px(size))
                .child(framed(size, card))
                .into_any_element(),
        )
    }
}
