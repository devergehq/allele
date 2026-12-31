//! A remote session's right-click menu: Interrupt and Discard on the host
//! (DEV-1168). Only opened on a row whose host granted this Mac `control`
//! (see `render_remote_session_row`), so a `view`-only Mac never sees it.
//!
//! Discard asks first, under the session's row, as the row's own button does.

use gpui::*;

use crate::actions::SessionAction;
use crate::app_state::AppState;
use crate::remote_sessions::{Manage, RemoteManage, RemoteMenu, RemoteSessionAction};
use crate::theme::theme;

impl AppState {
    /// Empty when no remote menu is open, so callers can attach it always.
    pub(crate) fn render_remote_session_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div();
        let Some(menu) = self.remote_ui.menu.clone() else {
            return root;
        };
        let item = |id: &'static str, label: String, color: Hsla| {
            div()
                .id(id)
                .debug_selector(move || super::remote_rows::drawn_as(id.into()))
                .px(px(14.0))
                .py(px(6.0))
                .text_size(px(12.0))
                .text_color(color)
                .cursor_pointer()
                .hover(|s| s.bg(theme().bg_hover))
                .child(label)
        };
        let caption = |text: String| {
            div()
                .px(px(14.0))
                .py(px(4.0))
                .max_w(px(260.0))
                .text_size(px(11.0))
                .text_color(theme().text_dim)
                .child(text)
        };

        let body = div()
            .flex()
            .flex_col()
            .min_w(px(200.0))
            .py(px(4.0))
            .bg(theme().bg_surface)
            .border_1()
            .border_color(theme().border_default)
            .rounded(px(6.0))
            .shadow_lg()
            .child(caption(format!("On {}", menu.host_name)))
            .child(
                item(
                    "remote-ctx-interrupt",
                    "Interrupt".to_string(),
                    theme().text_primary,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener({
                        let menu = menu.clone();
                        move |this: &mut Self, _e, _w, cx| {
                            cx.stop_propagation();
                            this.remote_ui.menu = None;
                            this.queue_remote(interrupt(&menu), cx);
                        }
                    }),
                ),
            )
            .child(div().w_full().h(px(1.0)).my(px(4.0)).bg(theme().bg_raised))
            .child(
                item("remote-ctx-discard", "Discard…".to_string(), theme().danger).on_mouse_down(
                    MouseButton::Left,
                    cx.listener({
                        let key = menu.key.clone();
                        move |this: &mut Self, _e, _w, cx| {
                            cx.stop_propagation();
                            this.remote_ui.menu = None;
                            this.remote_ui.confirming_discard = Some(key.clone());
                            cx.notify();
                        }
                    }),
                ),
            );

        root.child(self.dismissable_popover(
            menu.position,
            body,
            |this: &mut Self, cx| {
                this.remote_ui.menu = None;
                cx.notify();
            },
            cx,
        ))
    }

    pub(super) fn queue_remote(&mut self, action: RemoteSessionAction, cx: &mut Context<Self>) {
        self.pending_action = Some(SessionAction::Remote(action).into());
        cx.notify();
    }
}

fn interrupt(menu: &RemoteMenu) -> RemoteSessionAction {
    RemoteSessionAction::Manage(RemoteManage {
        what: Manage::Interrupt,
        key: menu.key.clone(),
        label: menu.label.clone(),
        host_name: menu.host_name.clone(),
    })
}
