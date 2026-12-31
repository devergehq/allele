//! Drawing what runs on paired Macs (DEV-1163, DEV-2029): a session's row,
//! which sits in its project beside this Mac's own, the tag that says which Mac
//! it runs on, and the MACHINES section with one row per Mac.
//!
//! What goes where is decided in `placement.rs`; this file only draws it.

use std::time::SystemTime;

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use crate::actions::{DraggedRow, SessionAction, SidebarAction};
use crate::app_state::AppState;
use crate::icon::{icon, name as icons};
use crate::remote::tag::{MachineTag, TagColor};
use crate::remote_sessions::{Manage, RemoteManage, RemoteSessionAction, RemoteSessionKey};
use crate::session::SessionStatus;
use crate::sidebar::machines::{self, MachineLink, MachineView, RemoteSessionView};
use crate::sidebar::placement::{Placement, Starting};
use crate::sidebar::render::{
    confirm_strip, px_indent, session_matches_filter, session_survives_active_only,
};
use crate::sidebar::row_order::{may_join, RowKey};
use crate::theme::{theme, with_alpha};
use crate::SimpleTooltip;

/// What a test finds an element by. A test window keeps the bounds of elements
/// it no longer draws, so the name carries the number of the draw.
pub(super) fn drawn_as(name: String) -> String {
    #[cfg(test)]
    let name = format!("{name}#{}", super::remote_tests::DRAW.get());
    name
}

pub(crate) fn tag_color(color: TagColor) -> Hsla {
    match color {
        TagColor::Teal => theme().tag_teal,
        TagColor::Indigo => theme().tag_indigo,
        TagColor::Pink => theme().tag_pink,
        TagColor::Brown => theme().tag_brown,
        TagColor::Slate => theme().tag_slate,
        TagColor::Cyan => theme().tag_cyan,
    }
}

/// A Mac's letters on its colour. `offline`: only an outline, with a small
/// sign, so a session that can't be reached differs from one that is resting.
pub(crate) fn tag_chip(tag: &MachineTag, offline: bool) -> Div {
    let color = tag_color(tag.color());
    div()
        .flex_shrink_0()
        .min_w(px(22.0))
        .px(px(4.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(3.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(color)
        .text_size(px(9.0))
        .font_weight(FontWeight::BOLD)
        .map(|chip| {
            if offline {
                chip.text_color(color)
                    .child(icon(icons::WIFI_OFF, 9.0, color))
            } else {
                chip.bg(color).text_color(theme().text_on_accent)
            }
        })
        .child(tag.letters().to_string())
}

/// What hovering a remote row says: the Mac's full name, and when it was last
/// seen if it can't be reached. Then `why` Allele chose that Mac, if it did.
fn row_tooltip(machine: &MachineView, why: Option<&str>, now: SystemTime) -> String {
    let place = match machine.link {
        MachineLink::Unreachable { .. } => {
            format!("On {} \u{b7} {}", machine.name, machine.link.describe(now))
        }
        _ => format!("On {} \u{2014} click to open it here", machine.name),
    };
    match why {
        // One line would be wider than the window.
        Some(why) => format!("{place}\n{}", why.replace(". ", ".\n").replace("; ", ";\n")),
        None => place,
    }
}

/// The MACHINES section: one row per paired Mac, and under a Mac whose count
/// was clicked, its sessions from projects that are not in this window. Empty,
/// so the section is absent, when nothing is paired.
pub(super) fn build_machines_section(
    state: &AppState,
    placement: &Placement,
    cx: &mut Context<AppState>,
) -> Vec<AnyElement> {
    let filter = state.sidebar_filter.as_str();
    let active_only = state.user_settings.sidebar_active_only;
    let settings = &state.user_settings;
    // As for local projects, a text filter unfolds everything it searches.
    let folds_apply = filter.is_empty();
    let now = SystemTime::now();
    let mut items: Vec<AnyElement> = Vec::new();

    for (idx, machine) in placement.machines.iter().enumerate() {
        let host_matches = machine.matches(filter);
        let keep = |s: &RemoteSessionView, project: &str| {
            (!active_only || session_survives_active_only(s.status, false))
                && (host_matches
                    || session_matches_filter(&s.label, None, s.group.as_deref(), project, filter))
        };
        let projects: Vec<(&str, Vec<&RemoteSessionView>)> = machine
            .projects
            .iter()
            .map(|p| {
                let rows = p.sessions.iter().filter(|s| keep(s, &p.name)).collect();
                (p.name.as_str(), rows)
            })
            .filter(|(_, rows): &(&str, Vec<_>)| !rows.is_empty())
            .collect();
        // A text filter that matches neither the Mac nor any session listed
        // under it hides the Mac, as it hides a local project. Active-only does
        // not: the row says whether the Mac can be reached, which is news.
        if !host_matches && projects.is_empty() {
            continue;
        }
        let peer_key = machine.id.to_string();
        let more = projects.iter().map(|(_, rows)| rows.len()).sum();
        let expanded = !folds_apply || settings.sidebar_expanded_machines.contains(&peer_key);
        items.push(render_machine_row(
            machine, now, more, expanded, peer_key, cx,
        ));
        for starting in placement.starting_elsewhere(idx) {
            items.push(render_starting_row(starting, machine));
        }
        if !expanded {
            continue;
        }
        for (project_name, rows) in projects {
            let fold_key = machines::remote_project_key(machine.id, project_name);
            let project_collapsed = folds_apply
                && settings
                    .sidebar_collapsed_remote_projects
                    .contains(&fold_key);
            items.push(render_remote_project_heading(
                project_name,
                rows.len(),
                project_collapsed,
                fold_key,
                cx,
            ));
            if project_collapsed {
                continue;
            }
            for session in rows {
                items.push(render_remote_session_row(
                    state, machine, session, None, now, cx,
                ));
            }
        }
    }

    if items.is_empty() {
        return items;
    }
    items.insert(
        0,
        render_machines_header(settings.sidebar_machines_on_top, cx),
    );
    items
}

/// The MACHINES section header, with a hover-revealed control that moves the
/// whole section above or below the local projects (DEV-1235).
fn render_machines_header(on_top: bool, cx: &mut Context<AppState>) -> AnyElement {
    let move_label = if on_top {
        "Move to bottom"
    } else {
        "Move to top"
    };
    div()
        .id("machines-header")
        .group("machines-hdr")
        .px(px(12.0))
        .py(px(6.0))
        .bg(theme().bg_sunken)
        .border_t_1()
        .border_b_1()
        .border_color(theme().border_subtle)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme().text_faint)
                .child("MACHINES"),
        )
        .child(
            div()
                .id("machines-move")
                .invisible()
                .group_hover("machines-hdr", |s| s.visible())
                .cursor_pointer()
                .px(px(6.0))
                .rounded(px(6.0))
                .text_size(px(10.0))
                .text_color(theme().text_muted)
                .hover(|s| s.bg(theme().bg_raised).text_color(theme().text_primary))
                .child(move_label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this: &mut AppState, _event, _window, cx| {
                        cx.stop_propagation();
                        this.pending_action = Some(SidebarAction::ToggleMachinesPosition.into());
                        cx.notify();
                    }),
                ),
        )
        .into_any_element()
}

/// A project heading under a host, clickable to fold its sessions away
/// (DEV-1235). Folded, it shows how many rows it is hiding.
fn render_remote_project_heading(
    name: &str,
    rows: usize,
    collapsed: bool,
    fold_key: String,
    cx: &mut Context<AppState>,
) -> AnyElement {
    div()
        .id(SharedString::from(format!("remote-project-{fold_key}")))
        .pl(px(24.0))
        .pr(px(12.0))
        .pt(px(4.0))
        .pb(px(2.0))
        .bg(theme().bg_surface)
        .cursor_pointer()
        .hover(|s| s.bg(theme().bg_raised))
        .flex()
        .flex_row()
        .gap(px(4.0))
        .items_center()
        .min_w(px(0.0))
        .child(icon(
            if collapsed {
                icons::CHEVRON_RIGHT
            } else {
                icons::CHEVRON_DOWN
            },
            10.0,
            theme().text_faint,
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme().text_dim)
                .child(name.to_string()),
        )
        .when(collapsed, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(10.0))
                    .text_color(theme().text_dim)
                    .child(rows.to_string()),
            )
        })
        .on_click(
            cx.listener(move |this: &mut AppState, _event, _window, cx| {
                this.pending_action =
                    Some(SidebarAction::ToggleRemoteProjectCollapsed(fold_key.clone()).into());
                cx.notify();
            }),
        )
        .into_any_element()
}

/// A Mac's row: its tag and name, how many of the sessions under it wait for
/// the user, and how many there are; then the link state on a second line, so a
/// narrow sidebar never truncates the part that matters. Clicking lists them.
fn render_machine_row(
    machine: &MachineView,
    now: SystemTime,
    more: usize,
    expanded: bool,
    peer_key: String,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let (dot_color, text_color) = match machine.link {
        MachineLink::Connected => (theme().success, theme().text_dim),
        MachineLink::Connecting => (theme().warning, theme().text_dim),
        MachineLink::Unreachable { .. } => (theme().text_faint, theme().text_faint),
    };
    let awaiting = machine.awaiting_input();
    let name_row = div()
        .flex()
        .flex_row()
        .gap(px(6.0))
        .items_center()
        .child(tag_chip(&machine.tag, machine.is_stale()))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(12.0))
                .font_weight(FontWeight::BOLD)
                .text_color(if machine.is_stale() {
                    theme().text_muted
                } else {
                    theme().text_primary
                })
                .child(machine.name.clone()),
        )
        .when(awaiting > 0, |row| {
            row.child(
                div()
                    .debug_selector(|| drawn_as("machine-waiting".into()))
                    .flex_shrink_0()
                    .px(px(6.0))
                    .rounded(px(6.0))
                    .bg(with_alpha(theme().attention, 0.18))
                    .text_size(px(11.0))
                    .text_color(theme().attention)
                    .child(format!("{awaiting} waiting")),
            )
        })
        .when(more > 0, |row| {
            row.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(3.0))
                    .text_size(px(11.0))
                    .text_color(theme().text_muted)
                    .child(format!("{more} more"))
                    .child(icon(
                        if expanded {
                            icons::CHEVRON_DOWN
                        } else {
                            icons::CHEVRON_RIGHT
                        },
                        10.0,
                        theme().text_faint,
                    )),
            )
        });
    div()
        .id(SharedString::from(format!("machine-{peer_key}")))
        .debug_selector({
            let name = machine.name.clone();
            move || drawn_as(format!("machine-{name}"))
        })
        .px(px(12.0))
        .py(px(5.0))
        .bg(theme().bg_surface)
        .when(more > 0, |row| {
            row.cursor_pointer()
                .hover(|s| s.bg(theme().bg_raised))
                .tooltip(|_window, cx| {
                    cx.new(|_| SimpleTooltip {
                        text: "Sessions in projects that aren\u{2019}t in this window".into(),
                    })
                    .into()
                })
                .on_click(
                    cx.listener(move |this: &mut AppState, _event, _window, cx| {
                        this.pending_action =
                            Some(SidebarAction::ToggleMachineExpanded(peer_key.clone()).into());
                        cx.notify();
                    }),
                )
        })
        .flex()
        .flex_col()
        .gap(px(1.0))
        .child(name_row)
        .child(
            div()
                .pl(px(28.0))
                .flex()
                .flex_row()
                .gap(px(5.0))
                .items_center()
                .child(icon(icons::CIRCLE_FILL, 7.0, dot_color))
                .child(
                    div()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(11.0))
                        .text_color(text_color)
                        .child(machine.link.describe(now)),
                ),
        )
        .into_any_element()
}

/// A create in flight on another Mac, shown at once so that the click visibly
/// did something while that Mac clones a workspace.
pub(super) fn render_starting_row(starting: &Starting, machine: &MachineView) -> AnyElement {
    div()
        .pl(px(24.0))
        .pr(px(12.0))
        .py(px(5.0))
        .bg(theme().bg_surface)
        .flex()
        .flex_row()
        .gap(px(6.0))
        .items_center()
        .child(icon(icons::CIRCLE_FILL, 7.0, theme().text_faint))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(12.0))
                .text_color(theme().text_faint)
                .child(starting.text.clone()),
        )
        .child(tag_chip(&machine.tag, machine.is_stale()))
        .debug_selector({
            let text = starting.text.clone();
            move || drawn_as(text.clone())
        })
        .into_any_element()
}

/// Whether the tab on screen is this session.
pub(super) fn is_shown(state: &AppState, key: &RemoteSessionKey) -> bool {
    state
        .remote_tabs
        .shown_key()
        .is_some_and(|k| k.peer == key.peer && k.session_id == key.session_id)
}

/// A session on another Mac: the same status icon, colour and height as a
/// local row, with its Mac's tag at the end. All grey while the Mac can't be
/// reached.
///
/// `project_idx` is the project here it is listed in. There it can be dragged
/// among the rows of its group; under its Mac (`None`) it can't.
pub(super) fn render_remote_session_row(
    state: &AppState,
    machine: &MachineView,
    session: &RemoteSessionView,
    project_idx: Option<usize>,
    now: SystemTime,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let row_key = RemoteSessionKey {
        peer: machine.id,
        session_id: session.id.clone(),
    };
    let selected = is_shown(state, &row_key);
    // This Mac holds `control` on a live host, so a right-click offers
    // Interrupt and Discard (DEV-1168). Otherwise there is no menu.
    let manageable = crate::remote_sessions::can_manage(
        machine.is_connected(),
        state.remote.hosts().grant(machine.id),
    );
    let confirming = manageable && state.remote_ui.confirming_discard.as_ref() == Some(&row_key);
    let stale = machine.is_stale();
    let attention = (session.status == SessionStatus::AwaitingInput)
        .then_some(session.attention)
        .flatten();
    let status_icon = attention
        .map(|k| k.icon_name())
        .unwrap_or_else(|| session.status.icon_name());
    let status_color = if stale {
        theme().text_faint
    } else {
        attention
            .map(|k| k.color())
            .unwrap_or_else(|| session.status.color())
    };
    let label_color = if stale || session.status == SessionStatus::Suspended {
        theme().text_faint
    } else if selected {
        theme().text_primary
    } else {
        theme().text_muted
    };
    let key = format!("{}-{}", machine.id.short(), session.id);
    let status_dot = icon(status_icon, 11.0, status_color);
    let status_dot = if session.status == SessionStatus::Running && !stale {
        crate::motion::breathing(status_dot).into_any_element()
    } else {
        status_dot.into_any_element()
    };
    let services = cx.try_global::<crate::app_services::AppServices>();
    let why = services.and_then(|s| s.placed.why(&session.id));
    let tooltip = SharedString::from(row_tooltip(machine, why.as_deref(), now));
    let menu_key = row_key.clone();
    let menu_label = session.label.clone();
    let menu_host = machine.name.clone();
    let drag_key = RowKey::Remote(row_key.clone());
    let discard_key = row_key.clone();
    let hover_group = format!("remote-sess-{key}");
    let row = div()
        .id(SharedString::from(format!("remote-session-{key}")))
        .group(hover_group.clone())
        .pl(px(24.0))
        .pr(px(12.0))
        .py(px(5.0))
        .bg(if confirming {
            theme().tint_danger
        } else if selected {
            theme().bg_raised
        } else {
            theme().bg_surface
        })
        .hover(|s| s.bg(theme().bg_raised))
        .flex()
        .flex_row()
        .gap(px(6.0))
        .items_center()
        .child(status_dot)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(12.0))
                .text_color(label_color)
                .child(session.label.clone()),
        )
        // Before the tag, so the tags of all rows stay in one column.
        .when(manageable, |row| {
            let suspend = RemoteManage {
                what: Manage::Suspend,
                key: discard_key.clone(),
                label: session.label.clone(),
                host_name: machine.name.clone(),
            };
            let suspended = session.status == SessionStatus::Suspended;
            row.child(row_buttons(suspend, suspended, hover_group, cx))
        })
        .child(tag_chip(&machine.tag, stale).debug_selector({
            let kind = if stale { "offline-tag" } else { "tag" };
            let id = session.id.clone();
            move || drawn_as(format!("{kind}-{id}"))
        }))
        .debug_selector({
            let id = session.id.clone();
            move || drawn_as(format!("row-{id}"))
        })
        .tooltip(move |_window, cx| {
            cx.new(|_| SimpleTooltip {
                text: tooltip.clone(),
            })
            .into()
        })
        .when_some(project_idx, |row, project_idx| {
            let dragged = DraggedRow {
                project_idx,
                key: drag_key,
                group: session.group.clone(),
            };
            accept_row_drops(row, &dragged, cx).on_drag(dragged, {
                let label = session.label.clone();
                move |_drag, _offset, _window, cx| cx.new(|_| crate::DragPreview(label.clone()))
            })
        })
        // Opens the session in a tab, attached (DEV-1167). Not stopped here:
        // the row has to see the press to begin a drag, as a local one does.
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut AppState, _event, _window, cx| {
                this.session_context_menu = None;
                this.project_context_menu = None;
                let action = crate::remote_tab::RemoteTabAction::Open {
                    peer: row_key.peer,
                    session_id: row_key.session_id.clone(),
                };
                this.pending_action = Some(action.into());
                cx.notify();
            }),
        );
    if !manageable {
        // No menu, and nothing else either: a right-click on a remote row
        // must not fall through to the sidebar's own menus.
        return row
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_this: &mut AppState, _event, _window, cx| {
                    cx.stop_propagation();
                }),
            )
            .into_any_element();
    }
    let row = row.on_mouse_down(
        MouseButton::Right,
        cx.listener(
            move |this: &mut AppState, event: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                this.session_context_menu = None;
                this.project_context_menu = None;
                this.remote_ui.menu = Some(crate::remote_sessions::RemoteMenu {
                    key: menu_key.clone(),
                    label: menu_label.clone(),
                    host_name: menu_host.clone(),
                    position: event.position,
                });
                cx.notify();
            },
        ),
    );
    if !confirming {
        return row.into_any_element();
    }
    let discard = {
        let (label, host_name) = (session.label.clone(), machine.name.clone());
        move |this: &mut AppState, cx: &mut Context<AppState>| {
            this.remote_ui.confirming_discard = None;
            let discard = RemoteManage {
                what: Manage::Discard,
                key: discard_key.clone(),
                label: label.clone(),
                host_name: host_name.clone(),
            };
            this.queue_remote(RemoteSessionAction::Manage(discard), cx);
        }
    };
    div()
        .flex()
        .flex_col()
        .child(row)
        .child(confirm_strip(
            format!("remote-discard-{key}"),
            remote_discard_prompt(&machine.name),
            "Discard",
            px_indent::SESSION,
            discard,
            |this, cx| {
                this.remote_ui.confirming_discard = None;
                cx.notify();
            },
            cx,
        ))
        .into_any_element()
}

/// What discarding a session on `host` asks. Only its session folder goes: a
/// workspace holds projects, and nothing here deletes one (DEV-2204).
pub(super) fn remote_discard_prompt(host: &str) -> String {
    format!(
        "Discard this session folder on {host}? Its work is committed and its branch archived \
         there first."
    )
}

/// Suspend and Discard on a row whose Mac lets this one control its sessions,
/// shown on hover as on a local row. Suspend acts at once, as it does there.
/// Discard only asks; the strip under the row discards.
fn row_buttons(
    suspend: RemoteManage,
    suspended: bool,
    hover_group: String,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let key = suspend.key.clone();
    let button = |name: &'static str, glyph: &'static str, tip: &'static str| {
        let session_id = key.session_id.clone();
        div()
            .id(SharedString::from(format!(
                "remote-{name}-{}-{session_id}",
                key.peer.short()
            )))
            .cursor_pointer()
            .p(px(4.0))
            .rounded(px(6.0))
            .hover(|s| s.bg(theme().bg_raised))
            .child(icon(glyph, 13.0, theme().text_ghost))
            .debug_selector(move || drawn_as(format!("{name}-{session_id}")))
            .tooltip(move |_window, cx| cx.new(|_| SimpleTooltip { text: tip.into() }).into())
    };
    let discard = button("discard", icons::TRASH, "Discard session").on_mouse_down(
        MouseButton::Left,
        cx.listener({
            let key = key.clone();
            move |this: &mut AppState, _event, _window, cx| {
                cx.stop_propagation();
                this.remote_ui.confirming_discard = Some(key.clone());
                cx.notify();
            }
        }),
    );
    let suspend = (!suspended).then(|| {
        button("suspend", icons::X, "Suspend session").on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut AppState, _event, _window, cx| {
                cx.stop_propagation();
                this.queue_remote(RemoteSessionAction::Manage(suspend.clone()), cx);
            }),
        )
    });
    div()
        .flex_shrink_0()
        .invisible()
        .group_hover(hover_group, |s| s.visible())
        .flex()
        .flex_row()
        .gap(px(2.0))
        .items_center()
        .children(suspend)
        .child(discard)
}

/// Make `row` a landing place for the rows that may join `onto`: any row of
/// this Mac in the project, and a remote row of the same group.
pub(super) fn accept_row_drops(
    row: Stateful<Div>,
    onto: &DraggedRow,
    cx: &mut Context<AppState>,
) -> Stateful<Div> {
    let accepts = {
        let onto = onto.clone();
        move |dragged: &DraggedRow| {
            dragged.project_idx == onto.project_idx
                && may_join(
                    &dragged.key,
                    dragged.group.as_deref(),
                    onto.group.as_deref(),
                )
        }
    };
    let lights_up = accepts.clone();
    let to = onto.key.clone();
    row.drag_over::<DraggedRow>(move |style, dragged, _, _| {
        if lights_up(dragged) {
            style.bg(theme().bg_hover_soft)
        } else {
            style
        }
    })
    .on_drop(cx.listener(
        move |this: &mut AppState, dragged: &DraggedRow, _window, cx| {
            if accepts(dragged) {
                this.pending_action = Some(
                    SessionAction::ReorderRow {
                        project_idx: dragged.project_idx,
                        from: dragged.key.clone(),
                        to: to.clone(),
                    }
                    .into(),
                );
                cx.notify();
            }
        },
    ))
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in `gpui::test`, which shadows `#[test]`.
    use std::time::{Duration, SystemTime};

    use gpui::{Hsla, Rgba};

    use super::{row_tooltip, tag_color};
    use crate::remote::tag::{suggest, TagColor};
    use crate::remote::LocalIdentity;
    use crate::session::{AttentionKind, SessionStatus};
    use crate::sidebar::machines::{MachineLink, MachineView};
    use crate::theme::theme;

    #[test]
    fn hovering_a_row_names_its_mac_and_says_when_it_was_last_seen() {
        let now = SystemTime::now();
        let mut mac = MachineView {
            id: LocalIdentity::ephemeral().id(),
            name: "Studio".into(),
            tag: suggest("Studio", &[]),
            link: MachineLink::Connected,
            projects: Vec::new(),
        };
        assert!(row_tooltip(&mac, None, now).starts_with("On Studio"));
        let chosen = row_tooltip(&mac, Some("Allele chose Studio. Left out: Desk"), now);
        assert!(chosen.ends_with("\nAllele chose Studio.\nLeft out: Desk"));
        mac.link = MachineLink::Unreachable {
            last_seen: now - Duration::from_secs(5 * 60),
        };
        assert_eq!(
            row_tooltip(&mac, None, now),
            "On Studio \u{b7} unreachable \u{b7} last seen 5m ago"
        );
    }

    fn parts(color: Hsla) -> [f32; 3] {
        let c = Rgba::from(color);
        [c.r, c.g, c.b]
    }

    /// WCAG relative luminance.
    fn luminance(color: Hsla) -> f32 {
        let [r, g, b] = parts(color).map(|v| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    #[test]
    fn a_tag_can_be_read_and_never_looks_like_a_status() {
        let statuses = [
            SessionStatus::Running,
            SessionStatus::Idle,
            SessionStatus::Done,
            SessionStatus::Suspended,
            SessionStatus::AwaitingInput,
            SessionStatus::ResponseReady,
        ]
        .map(|s| s.color());
        let attention = [
            AttentionKind::Permission,
            AttentionKind::Question,
            AttentionKind::Idle,
        ]
        .map(|k| k.color());
        for tag in TagColor::ALL {
            let color = tag_color(tag);
            let contrast = (luminance(color) + 0.05) / (luminance(theme().text_on_accent) + 0.05);
            assert!(contrast >= 4.5, "{}: {contrast}", tag.name());
            for status in statuses.iter().chain(&attention) {
                let (a, b) = (parts(color), parts(*status));
                let apart = a.iter().zip(b).map(|(x, y)| (x - y).powi(2)).sum::<f32>();
                assert!(apart.sqrt() > 0.15, "{} is close to {b:?}", tag.name());
            }
        }
    }
}
