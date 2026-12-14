//! Sidebar rendering — project tree, session rows, archives, per-project settings.
//!
//! Extracted from src/main.rs per docs/RE-DECOMPOSITION-PLAN.md §5 phase 4.
//! Takes `&mut AppState` + GPUI context and returns the flat list of elements
//! that the top-level render lays out into the left sidebar flex column.

use crate::icon::{icon, name as icons};
use crate::theme::{theme, with_alpha};
use gpui::prelude::FluentBuilder as _;
use gpui::*;

use crate::accessibility::DENSE_CONTROL_MIN_HEIGHT;
use crate::actions::{
    ArchiveAction, DraggedGroup, DraggedProject, DraggedSession, ProjectAction, SessionAction,
    SessionCursor, SidebarAction,
};
use crate::app_state::{AppState, GroupRename};
use crate::project::Project;
use crate::session::rest::{self, LossVerdict};
use crate::session::{AttentionKind, SessionStatus};
use crate::sidebar::groups::{self, GroupCounts, GroupHeader};
use crate::sidebar::machines;
use crate::SimpleTooltip;

/// Left indents matching the rows each confirmation strip sits beneath, so the
/// prompt lines up with the thing it is about to destroy.
mod px_indent {
    /// Matches the session row's `pl(24)`.
    pub(super) const SESSION: f32 = 24.0;
    /// Matches the archive row's `pl(24)`.
    pub(super) const ARCHIVE: f32 = 24.0;
    /// Matches the ARCHIVES section header's `px(16)`. Used by the bulk-delete
    /// strip, which applies to the whole section rather than to one row.
    pub(super) const ARCHIVES_HEADER: f32 = 16.0;
}

/// What a confirmation-strip button does when clicked. Boxed so both buttons
/// go through one construction path regardless of what they capture.
type ConfirmHandler = Box<dyn Fn(&mut AppState, &mut Context<AppState>)>;

/// A destructive-confirmation strip, rendered as its own row *below* the row
/// it applies to.
///
/// Stacked — message on its own full-width line, buttons right-aligned
/// beneath — rather than sharing a line with the buttons. The sidebar is only
/// a few hundred points wide and user-resizable; once the buttons take their
/// share of a single line there is not enough room left for copy that says
/// what is about to be deleted, so an inline layout pushes the buttons out of
/// sight. Stacking holds at any sidebar width.
///
/// The owning row keeps its `danger` tint while this is visible — that, not
/// the copy, is what identifies which row is about to be destroyed, so the
/// message never has to spell out a path.
fn confirm_strip(
    id_prefix: String,
    // Owned rather than `&'static str` so a caller can name what it is about to
    // destroy — the bulk-archive prompt interpolates a count.
    message: impl Into<SharedString>,
    confirm_label: &'static str,
    indent: f32,
    on_confirm: impl Fn(&mut AppState, &mut Context<AppState>) + 'static,
    on_cancel: impl Fn(&mut AppState, &mut Context<AppState>) + 'static,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let button = |id: String,
                  label: &'static str,
                  danger: bool,
                  handler: ConfirmHandler,
                  cx: &mut Context<AppState>| {
        let base = div()
            .id(SharedString::from(id))
            .flex_shrink_0()
            .cursor_pointer()
            .px(px(8.0))
            .py(px(2.0))
            .min_h(px(DENSE_CONTROL_MIN_HEIGHT))
            .rounded(px(6.0))
            .text_size(px(11.0));
        let styled = if danger {
            base.bg(theme().tint_danger)
                .text_color(theme().danger)
                .hover(|s| s.bg(theme().tint_danger_hover))
        } else {
            base.text_color(theme().text_muted)
                .hover(|s| s.text_color(theme().text_primary))
        };
        styled.child(label).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut AppState, _event, _window, cx| {
                cx.stop_propagation();
                handler(this, cx);
            }),
        )
    };

    div()
        .w_full()
        .bg(theme().tint_danger)
        .pl(px(indent))
        .pr(px(12.0))
        .pb(px(6.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .text_size(px(11.0))
                .text_color(theme().danger)
                .child(message.into()),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .justify_end()
                .items_center()
                .gap(px(4.0))
                .child(button(
                    format!("{id_prefix}-confirm"),
                    confirm_label,
                    true,
                    Box::new(on_confirm),
                    cx,
                ))
                .child(button(
                    format!("{id_prefix}-cancel"),
                    "Cancel",
                    false,
                    Box::new(on_cancel),
                    cx,
                )),
        )
        .into_any_element()
}

// ── Active-only view mode (DEV-295) ───────────────────────────────
//
// The predicates below are the single source of truth for what the
// active-only filter hides. `build_sidebar_items` skips rows with them and
// `active_only_hidden_counts` tallies with them, so the "N hidden" hint can
// never drift out of step with what is actually on screen.

/// Does this session survive the active-only filter?
///
/// Inactive means no live agent — `Suspended` or `Done`. The session under
/// the active cursor is always kept regardless: hiding the row you are
/// currently looking at is disorienting, and a failed resume legitimately
/// leaves the selected session `Suspended` with an error + Retry button that
/// must stay reachable.
pub(crate) fn session_survives_active_only(status: SessionStatus, is_active_cursor: bool) -> bool {
    is_active_cursor || status.is_active()
}

/// Does this project survive the active-only filter?
///
/// Kept when any of its sessions survives, or when a clone is still in
/// flight — a brand-new session's project must not vanish mid-clone, which
/// would strand the session being created.
pub(crate) fn project_survives_active_only(
    project: &Project,
    project_idx: usize,
    active: Option<SessionCursor>,
) -> bool {
    !project.loading_sessions.is_empty()
        || project.sessions.iter().enumerate().any(|(session_idx, s)| {
            let is_active_cursor = active
                == Some(SessionCursor {
                    project_idx,
                    session_idx,
                });
            session_survives_active_only(s.status, is_active_cursor)
        })
}

/// Does this session survive the text filter?
///
/// Takes the four strings the decision rests on rather than a `Session`, so it
/// can be checked without a window — and so the project-level and session-level
/// passes cannot drift apart, which is how a project with no visible sessions
/// ends up drawn with a header and nothing under it.
///
/// `filter` is already lowercased by the caller (`AppState::sidebar_filter`).
///
/// A **group** name matches (DEV-853): typing a group's name shows that group's
/// sessions, which is the whole point of having named them. A matching *project*
/// name keeps all its sessions, as it did before groups existed.
pub(crate) fn session_matches_filter(
    label: &str,
    comment: Option<&str>,
    group: Option<&str>,
    project_name: &str,
    filter: &str,
) -> bool {
    label.to_lowercase().contains(filter)
        || comment.is_some_and(|c| c.to_lowercase().contains(filter))
        || group.is_some_and(|g| g.to_lowercase().contains(filter))
        || project_name.to_lowercase().contains(filter)
}

/// How many sessions and projects the active-only filter would hide, as
/// `(sessions, projects)`. Drives the hint row's "N hidden" copy.
///
/// This reports what the *filter* hides, not what happens to be off screen —
/// a project pinned visible by an open settings panel still counts as hidden.
pub(crate) fn active_only_hidden_counts(
    projects: &[Project],
    active: Option<SessionCursor>,
) -> (usize, usize) {
    let mut sessions = 0;
    let mut hidden_projects = 0;
    for (project_idx, project) in projects.iter().enumerate() {
        for (session_idx, s) in project.sessions.iter().enumerate() {
            let is_active_cursor = active
                == Some(SessionCursor {
                    project_idx,
                    session_idx,
                });
            if !session_survives_active_only(s.status, is_active_cursor) {
                sessions += 1;
            }
        }
        if !project_survives_active_only(project, project_idx, active) {
            hidden_projects += 1;
        }
    }
    (sessions, hidden_projects)
}

/// How many sessions across every project have a live agent behind them.
///
/// Counted through [`session_survives_active_only`] rather than by calling
/// [`SessionStatus::is_active`] again, so this number and the rows the sidebar
/// draws cannot disagree — a count that drifts from the filter is the defect
/// DEV-789 exists to fix.
///
/// The cursor exception is deliberately not applied. The filter pins the
/// selected row visible even when it is `Suspended`, which keeps a failed
/// resume reachable; it does not make that session live, and a count that
/// ticked up by one because of where the cursor happens to sit would be
/// reporting the UI's state rather than the machine's.
///
/// Consequence worth knowing: this and [`active_only_hidden_counts`] therefore
/// do **not** sum to the session total while a `Suspended` or `Done` row is
/// selected — that row is on screen, counted neither live nor hidden. Both
/// numbers are right about their own question; the pair is not a partition.
/// Keep them out of one sentence that invites subtracting them.
pub(crate) fn active_session_count(projects: &[Project]) -> usize {
    projects
        .iter()
        .flat_map(|p| p.sessions.iter())
        .filter(|s| session_survives_active_only(s.status, false))
        .count()
}

/// A group header row: the group's name, and how many of its sessions are
/// running, finished and blocked (DEV-853).
///
/// Sits between the project header's indent and the session rows' — the rows it
/// owns are indented past it, so the hierarchy reads without a connecting line.
/// Upper-cased and letter-spaced rather than bold, matching the ARCHIVES
/// section header: it is a divider, and a second bold weight under the project
/// name would compete with it for the eye.
///
/// Every gesture the group has lives here (DEV-937):
///
/// | Gesture | Effect |
/// | -- | -- |
/// | Click | Fold the group's rows away, or unfold them |
/// | Drag onto another header | Move this group to that slot |
/// | Drop a session row on it | Move that session into this group |
/// | Right-click | Move up / move down / collapse / rename |
///
/// **Collapse is an `on_click`, not an `on_mouse_down`.** The header is also
/// draggable, and a mouse-down fires at the start of a drag — so collapsing on
/// mouse-down would fold the group away every time you picked it up to move it.
/// GPUI takes the pending mouse-down when a drag begins, so a click and a drag
/// are mutually exclusive; `on_click` needs the `.id()` this row now carries.
///
/// `rename` is `Some` only when *this* header is the one being renamed. While it
/// is, the name becomes an inline field and the click and drag handlers are not
/// attached at all — a click meant for the text must not fold the group under it.
fn render_group_header(
    header: &GroupHeader,
    p_idx: usize,
    rename: Option<&GroupRenameField>,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let counts: GroupCounts = header.counts;
    let name = header.name.clone();
    let collapsed = header.collapsed;
    let renaming = rename.is_some();

    let mut row = div()
        .id(SharedString::from(format!("group-{p_idx}-{name}")))
        .w_full()
        .pl(px(16.0))
        .pr(px(12.0))
        .pt(px(6.0))
        .pb(px(2.0))
        .bg(theme().bg_surface)
        .flex()
        .flex_row()
        .gap(px(6.0))
        .items_center()
        .justify_between()
        // A session dropped here joins this group. No position is implied — a
        // header sits between rows rather than among them — so this is a
        // regroup and nothing else, unlike a drop on a row.
        .drag_over::<DraggedSession>(move |style, dragged: &DraggedSession, _, _| {
            if dragged.project_idx == p_idx {
                style.bg(theme().bg_hover_soft)
            } else {
                style
            }
        })
        .on_drop(cx.listener({
            let name = name.clone();
            move |this: &mut AppState, dragged: &DraggedSession, _window, cx| {
                // Same project only: a session is a clone of its project's repo
                // and cannot change parents, so neither can its group.
                if dragged.project_idx == p_idx {
                    this.pending_action = Some(
                        SessionAction::RegroupSession {
                            project_idx: p_idx,
                            session_idx: dragged.session_idx,
                            group: Some(name.clone()),
                        }
                        .into(),
                    );
                    cx.notify();
                }
            }
        }))
        // A group dragged from another project is not a drop target: the same
        // name in two projects is two groups, and an order is per project.
        .drag_over::<DraggedGroup>(move |style, dragged: &DraggedGroup, _, _| {
            if dragged.project_idx == p_idx {
                style.bg(theme().bg_hover_soft)
            } else {
                style
            }
        })
        .on_drop(cx.listener({
            let name = name.clone();
            move |this: &mut AppState, dragged: &DraggedGroup, _window, cx| {
                if dragged.project_idx == p_idx {
                    this.pending_action = Some(
                        SidebarAction::ReorderGroup {
                            project_idx: p_idx,
                            from: dragged.name.clone(),
                            to: name.clone(),
                        }
                        .into(),
                    );
                    cx.notify();
                }
            }
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener({
                let name = name.clone();
                move |this: &mut AppState, event: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    this.session_context_menu = None;
                    this.project_context_menu = None;
                    this.remote_ui.menu = None;
                    this.group_headers.context_menu = Some((p_idx, name.clone(), event.position));
                    cx.notify();
                }
            }),
        );

    if !renaming {
        row = row
            .cursor_pointer()
            .hover(|s| s.bg(theme().bg_raised))
            .on_drag(
                DraggedGroup {
                    project_idx: p_idx,
                    name: name.clone(),
                },
                {
                    let preview = name.clone();
                    move |_drag, _offset, _window, cx| {
                        cx.new(|_| crate::DragPreview(preview.to_uppercase()))
                    }
                },
            )
            .on_click(cx.listener({
                let name = name.clone();
                move |this: &mut AppState, _event, _window, cx| {
                    this.pending_action = Some(
                        SidebarAction::ToggleGroupCollapsed {
                            project_idx: p_idx,
                            name: name.clone(),
                        }
                        .into(),
                    );
                    cx.notify();
                }
            }));
    }

    row.child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .min_w(px(0.0))
            .overflow_hidden()
            .child(icon(
                if collapsed {
                    icons::CHEVRON_RIGHT
                } else {
                    icons::CHEVRON_DOWN
                },
                10.0,
                theme().text_faint,
            ))
            .child(match rename {
                Some(field) => render_group_rename_field(field, cx),
                None => render_group_name(&name),
            }),
    )
    .children(counts.summary().map(|summary| {
        // The counts hold their width instead: they are short, bounded, and
        // the reason to look at the header at all.
        div()
            .flex_shrink_0()
            .text_size(px(10.0))
            .text_color(theme().text_dim)
            .child(summary)
    }))
    .into_any_element()
}

/// An in-progress group rename, and the focus handle the field needs.
///
/// The handle lives on `AppState` beside the rename itself but is created
/// lazily, so it is passed in rather than looked up — the render path holds an
/// immutable borrow of `AppState` and cannot create one.
struct GroupRenameField<'a> {
    state: &'a GroupRename,
    focus: Option<FocusHandle>,
}

/// The header's name as an inline editable field.
///
/// Character-by-character on `on_key_down`, the same shape as the drawer's
/// inline tab rename (`drawer/mod.rs`) rather than a `TextInput` entity: a
/// `TextInput` is an entity per field, and a sidebar can hold one header being
/// renamed but any number of headers.
///
/// A refusal keeps the field open with what was typed still in it, so a name
/// over the limit or already taken can be corrected rather than retyped. Typing
/// clears the refusal — it was about the name as it stood, not about the group.
fn render_group_rename_field(field: &GroupRenameField, cx: &mut Context<AppState>) -> AnyElement {
    let refusal = field.state.refusal.clone();
    // A zero-width field would collapse to the caret alone and look broken.
    let display = if field.state.buffer.is_empty() {
        " ".to_string()
    } else {
        field.state.buffer.clone()
    };
    let mut input = div()
        .min_w(px(60.0))
        .px(px(4.0))
        .border_1()
        .border_color(if refusal.is_some() {
            theme().danger
        } else {
            theme().accent
        })
        .rounded(px(4.0))
        .bg(theme().bg_surface)
        .text_size(px(10.0))
        .text_color(theme().text_primary)
        .child(format!("{display}▎"));

    if let Some(fh) = field.focus.clone() {
        input = input.track_focus(&fh).on_key_down(cx.listener(
            |this: &mut AppState, event: &KeyDownEvent, _window, cx| {
                let key = event.keystroke.key.as_str();
                let mods = &event.keystroke.modifiers;
                match key {
                    "enter" => {
                        this.pending_action = Some(SidebarAction::CommitGroupRename.into());
                        cx.notify();
                    }
                    "escape" => {
                        this.pending_action = Some(SidebarAction::CancelGroupRename.into());
                        cx.notify();
                    }
                    "backspace" => {
                        if let Some(rename) = this.group_headers.rename.as_mut() {
                            rename.buffer.pop();
                            rename.refusal = None;
                            cx.notify();
                        }
                    }
                    _ => {
                        if let Some(ref ch) = event.keystroke.key_char {
                            if !mods.control && !mods.platform {
                                if let Some(rename) = this.group_headers.rename.as_mut() {
                                    rename.buffer.push_str(ch);
                                    rename.refusal = None;
                                    cx.notify();
                                }
                            }
                        }
                    }
                }
            },
        ));
    }

    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .min_w(px(0.0))
        .child(input)
        .children(refusal.map(|message| {
            div()
                .text_size(px(9.0))
                .text_color(theme().danger)
                .child(message)
        }))
        .into_any_element()
}

/// The group's name as a label.
fn render_group_name(name: &str) -> AnyElement {
    (
        // Truncates rather than refusing to shrink. A group name is free
        // text up to 40 characters and the sidebar is user-resizable, so a
        // `flex_shrink_0` name would push the counts out entirely at a
        // narrow width — removing the one thing this header exists to say.
        // Matches how the session rows below treat their labels.
        div()
            .min_w(px(0.0))
            .overflow_hidden()
            .text_ellipsis()
            .text_size(px(10.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme().text_faint)
            .child(name.to_uppercase())
    )
    .into_any_element()
}

/// The "Put N to rest" strip (DEV-1260): one click archives every idle
/// session that holds nothing unique. No confirm step, because there is
/// nothing to lose, and each one can be restored from its project's ARCHIVES.
fn render_rest_strip(count: usize, cx: &mut Context<AppState>) -> AnyElement {
    let noun = if count == 1 { "session" } else { "sessions" };
    div()
        .px(px(12.0))
        .py(px(4.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .min_w(px(0.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(11.0))
                .text_color(theme().text_dim)
                .child(format!("{count} idle {noun} hold nothing unique")),
        )
        .child(
            div()
                .id("put-to-rest")
                .flex_shrink_0()
                .cursor_pointer()
                .px(px(8.0))
                .py(px(2.0))
                .min_h(px(DENSE_CONTROL_MIN_HEIGHT))
                .rounded(px(6.0))
                .text_size(px(11.0))
                .text_color(theme().accent)
                .hover(|s| s.bg(theme().bg_raised))
                .child(format!("Put {count} to rest"))
                .tooltip(move |_window, cx| {
                    cx.new(|_| SimpleTooltip {
                        text: "Archive every idle session whose work is all on its base \
                               branch. Restore any of them from ARCHIVES."
                            .into(),
                    })
                    .into()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this: &mut AppState, _event, _window, cx| {
                        cx.stop_propagation();
                        this.pending_action = Some(SessionAction::PutToRest.into());
                        cx.notify();
                    }),
                ),
        )
        .into_any_element()
}

/// Colour of a verdict line: loss in the warning colour so it reads as the
/// decision it is, a missing workspace as broken, the rest quiet.
fn verdict_color(verdict: &LossVerdict) -> Hsla {
    match verdict {
        LossVerdict::NothingUnique => theme().text_dim,
        LossVerdict::Loses { .. } => theme().warning,
        LossVerdict::WorkspaceMissing => theme().danger,
        LossVerdict::Unknown => theme().text_faint,
    }
}

/// The discard prompt's copy, naming what would be lost when it is known.
fn discard_prompt(verdict: Option<&LossVerdict>) -> String {
    match verdict {
        Some(v) if v.would_lose_work() => {
            format!("Discard this session folder? It holds {}.", v.label())
        }
        Some(LossVerdict::WorkspaceMissing) => {
            "Remove this session? Its session folder is already gone.".into()
        }
        _ => "Discard this session folder? Uncommitted work is lost.".into(),
    }
}

pub(crate) fn build_sidebar_items(
    state: &mut AppState,
    _window: &mut Window,
    cx: &mut Context<AppState>,
) -> Vec<AnyElement> {
    // A confirmation armed against a shape the sidebar no longer has would
    // render against whatever now occupies its index — a destructive prompt
    // silently relocated to a row the user never picked. Drop it before it can
    // be drawn; the dispatcher refuses the matching action for the same reason.
    if state.confirmation_is_stale() {
        state.confirming.dismiss_armed();
    }

    // Build sidebar items: for each project, a header then its sessions
    let mut sidebar_items: Vec<AnyElement> = Vec::new();
    let active_cursor = state.active;
    // While a remote tab is on screen the local session under it is not what
    // the user is looking at, so its row is not highlighted (DEV-1167).
    let remote_shown = state.remote_tabs.shown().is_some();
    let filter = &state.sidebar_filter;
    let filtering = !filter.is_empty();
    let active_only = state.user_settings.sidebar_active_only;
    // Cloned up front: the walk below holds an immutable borrow of `state`,
    // and the handle is created lazily by `StartGroupRename` rather than here.
    let group_rename_focus = state.group_headers.rename_focus.clone();
    // One clock for the whole pass, so every row's fade and verdict agree.
    let rest_now = std::time::SystemTime::now();
    // Each project's own `rest_after_hours`, over its workspace's (DEV-1506).
    let rest_scope = state.scope_settings();
    let rest_after = |project: &crate::project::Project| {
        crate::app_state::AppState::rest_after_for(&rest_scope, project)
    };

    // Pure iteration over cached verdicts: no git runs here (DEV-1260).
    if !filtering {
        let resting =
            rest::rest_candidates(&state.projects, &state.loss_verdicts, rest_now, rest_after)
                .len();
        if resting > 0 {
            sidebar_items.push(render_rest_strip(resting, cx));
        }
    }

    for (p_idx, project) in state.projects.iter().enumerate() {
        let project_name = project.name.clone();

        // Active-only: drop projects with nothing live in them. Projects the
        // user is mid-interaction with are pinned visible — otherwise an open
        // settings panel or a confirmation prompt would disappear under them.
        if active_only && !project_survives_active_only(project, p_idx, active_cursor) {
            let has_open_ui = state.editing_project_settings == Some(p_idx)
                || state.confirming.remove_project == Some(p_idx)
                || state.confirming.dirty_session == Some(p_idx);
            if !has_open_ui {
                continue;
            }
        }

        // When filtering, skip projects that have no matching sessions.
        if filtering {
            let project_matches = project_name.to_lowercase().contains(filter);
            let any_session_matches = project.sessions.iter().any(|s| {
                session_matches_filter(
                    &s.label,
                    s.comment.as_deref(),
                    s.group.as_deref(),
                    // Deliberately not `project_name`: this pass asks whether
                    // any *session* matches, and passing the project name in
                    // would make every session match whenever the project does,
                    // which the `project_matches` check beside it already covers.
                    "",
                    filter,
                )
            });
            if !project_matches && !any_session_matches {
                continue;
            }
        }

        let is_confirming_remove = state.confirming.remove_project == Some(p_idx);
        // Folded under its header (DEV-1235). A text filter unfolds every
        // project for as long as it is typed: a search that found a session
        // and then hid it behind a fold would look like it found nothing.
        let collapsed = !filtering
            && state
                .user_settings
                .sidebar_collapsed_projects
                .contains(&project.id);
        let session_count = project.sessions.len();

        // Project header
        let header_drag_label = project_name.clone();
        let project_id = project.id.clone();
        let mut header = div()
            .id(SharedString::from(format!("project-{p_idx}")))
            .group(format!("proj-{p_idx}"))
            .on_drag(DraggedProject(p_idx), move |_drag, _offset, _window, cx| {
                cx.new(|_| crate::DragPreview(header_drag_label.clone()))
            })
            .drag_over::<DraggedProject>(|style, _, _, _| style.bg(theme().bg_hover_soft))
            .on_drop(cx.listener(
                move |this: &mut AppState, dragged: &DraggedProject, _window, cx| {
                    this.pending_action = Some(
                        ProjectAction::ReorderProject {
                            from: dragged.0,
                            to: p_idx,
                        }
                        .into(),
                    );
                    cx.notify();
                },
            ))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(
                    move |this: &mut AppState, event: &MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                        this.session_context_menu = None;
                        this.remote_ui.menu = None;
                        this.project_context_menu = Some((p_idx, event.position));
                        cx.notify();
                    },
                ),
            )
            .when(!is_confirming_remove, |el| {
                // The whole header is the fold control, as a group header is.
                // The hover buttons stop the mouse-down, so clicking one of
                // them never folds the project as well.
                el.cursor_pointer().on_click(cx.listener(
                    move |this: &mut AppState, _event, _window, cx| {
                        this.pending_action =
                            Some(SidebarAction::ToggleProjectCollapsed(project_id.clone()).into());
                        cx.notify();
                    },
                ))
            })
            .px(px(12.0))
            .py(px(6.0))
            .bg(if is_confirming_remove {
                theme().tint_danger
            } else {
                theme().bg_sunken
            })
            .border_b_1()
            .border_color(theme().border_subtle)
            .flex()
            .flex_row()
            .gap(px(6.0))
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .items_center()
                    .child(icon(
                        if collapsed {
                            icons::CHEVRON_RIGHT
                        } else {
                            icons::CHEVRON_DOWN
                        },
                        12.0,
                        theme().text_faint,
                    ))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme().text_primary)
                            .child(project_name),
                    )
                    // A folded project still says how much is under it.
                    .when(collapsed && session_count > 0, |el| {
                        el.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme().text_dim)
                                .child(session_count.to_string()),
                        )
                    }),
            );

        if is_confirming_remove {
            header = header.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .gap(px(4.0))
                    .items_center()
                    .child(
                        div()
                            .id(SharedString::from(format!("confirm-remove-{p_idx}")))
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(theme().bg_hover)
                            .text_size(px(12.0))
                            .text_color(theme().danger)
                            .hover(|s| s.bg(theme().tint_danger_hover))
                            .child("Remove")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.pending_action =
                                        Some(ProjectAction::RemoveProject(p_idx).into());
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("cancel-remove-{p_idx}")))
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .text_size(px(12.0))
                            .text_color(theme().text_muted)
                            .hover(|s| s.text_color(theme().text_primary))
                            .child("Cancel")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this: &mut AppState, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.pending_action =
                                        Some(ProjectAction::CancelRemoveProject.into());
                                    cx.notify();
                                }),
                            ),
                    ),
            );
        } else {
            header = header
                .child(
                    // New session button — revealed on header hover
                    div()
                        .id(SharedString::from(format!("new-session-{p_idx}")))
                        .invisible()
                        .group_hover(format!("proj-{p_idx}"), |s| s.visible())
                        .cursor_pointer()
                        .p(px(4.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(theme().bg_raised))
                        .child(icon(icons::PLUS, 13.0, theme().text_faint))
                        .tooltip(|_window, cx| {
                            cx.new(|_| SimpleTooltip {
                                text: "New session".into(),
                            })
                            .into()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                cx.stop_propagation();
                                this.pending_action =
                                    Some(SessionAction::AddSessionToProject(p_idx).into());
                                cx.notify();
                            }),
                        ),
                )
                .child(
                    // New session with details button — revealed on header hover
                    div()
                        .id(SharedString::from(format!("new-session-details-{p_idx}")))
                        .invisible()
                        .group_hover(format!("proj-{p_idx}"), |s| s.visible())
                        .cursor_pointer()
                        .p(px(4.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(theme().bg_raised))
                        .child(icon(icons::CHEVRON_RIGHT, 13.0, theme().text_faint))
                        .tooltip(|_window, cx| {
                            cx.new(|_| SimpleTooltip {
                                text: "New session with details".into(),
                            })
                            .into()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                cx.stop_propagation();
                                this.pending_action =
                                    Some(SessionAction::OpenNewSessionModal(p_idx).into());
                                cx.notify();
                            }),
                        ),
                )
                .child(
                    // Project settings button — revealed on header hover,
                    // pinned visible while its panel is open
                    div()
                        .id(SharedString::from(format!("settings-project-{p_idx}")))
                        .when(state.editing_project_settings != Some(p_idx), |el| {
                            el.invisible()
                                .group_hover(format!("proj-{p_idx}"), |s| s.visible())
                        })
                        .cursor_pointer()
                        .p(px(4.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(theme().bg_raised))
                        .child(icon(
                            icons::SETTINGS,
                            13.0,
                            if state.editing_project_settings == Some(p_idx) {
                                theme().accent
                            } else {
                                theme().text_ghost
                            },
                        ))
                        .tooltip(|_window, cx| {
                            cx.new(|_| SimpleTooltip {
                                text: "Project settings".into(),
                            })
                            .into()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                cx.stop_propagation();
                                this.toggle_project_settings_panel(p_idx, cx);
                            }),
                        ),
                )
                .child(
                    // Remove project button — revealed on header hover
                    div()
                        .id(SharedString::from(format!("remove-project-{p_idx}")))
                        .invisible()
                        .group_hover(format!("proj-{p_idx}"), |s| s.visible())
                        .cursor_pointer()
                        .p(px(4.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(theme().bg_raised))
                        .child(icon(icons::X, 13.0, theme().text_ghost))
                        .tooltip(|_window, cx| {
                            cx.new(|_| SimpleTooltip {
                                text: "Remove project".into(),
                            })
                            .into()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                cx.stop_propagation();
                                this.pending_action =
                                    Some(ProjectAction::RequestRemoveProject(p_idx).into());
                                cx.notify();
                            }),
                        ),
                );
        }

        sidebar_items.push(header.into_any_element());

        // Dirty-state confirmation prompt
        if state.confirming.dirty_session == Some(p_idx) {
            sidebar_items.push(
                div()
                    .id(SharedString::from(format!("dirty-confirm-{p_idx}")))
                    .pl(px(24.0))
                    .pr(px(12.0))
                    .py(px(5.0))
                    .bg(theme().tint_warning) // subtle amber tint
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.0))
                            .text_color(theme().warning) // yellow
                            .child("Uncommitted changes — proceed?"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("dirty-proceed-{p_idx}")))
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(theme().success)
                            .text_size(px(12.0))
                            .text_color(theme().text_on_accent)
                            .hover(|s| s.bg(theme().teal))
                            .child("Proceed")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.pending_action =
                                        Some(SessionAction::ProceedDirtySession(p_idx).into());
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("dirty-cancel-{p_idx}")))
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(theme().bg_hover)
                            .text_size(px(12.0))
                            .text_color(theme().text_primary)
                            .hover(|s| s.bg(theme().bg_active))
                            .child("Cancel")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.pending_action =
                                        Some(SessionAction::CancelDirtySession.into());
                                    cx.notify();
                                }),
                            ),
                    )
                    .into_any_element(),
            );
        }

        // Inline project settings panel
        if state.editing_project_settings == Some(p_idx) {
            // Settings header
            sidebar_items.push(
                div()
                    .pl(px(24.0))
                    .pr(px(12.0))
                    .py(px(4.0))
                    .bg(theme().bg_base)
                    .border_b_1()
                    .border_color(theme().border_subtle)
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme().accent)
                            .child("PROJECT SETTINGS"),
                    )
                    .into_any_element(),
            );

            // Base branch + remote — live inputs. Empty inherits Allele's
            // value, else detects; the line below says which (DEV-1510).
            let settings_input_row =
                |label: &'static str, input: Entity<crate::text_input::TextInput>| -> AnyElement {
                    div()
                        .pl(px(24.0))
                        .pr(px(12.0))
                        .py(px(3.0))
                        .bg(theme().bg_base)
                        .flex()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme().text_faint)
                                .child(label),
                        )
                        .child(
                            div()
                                .w(px(140.0))
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .bg(theme().bg_sunken)
                                .text_size(px(12.0))
                                .text_color(theme().text_primary)
                                .overflow_hidden()
                                .child(input),
                        )
                        .into_any_element()
                };
            sidebar_items.push(settings_input_row(
                "Base branch",
                state.project_branch_input.clone(),
            ));
            sidebar_items.push(settings_input_row(
                "Remote",
                state.project_remote_input.clone(),
            ));
            if let Some((_, resolved)) = state
                .project_repo_resolved
                .as_ref()
                .filter(|(idx, _)| *idx == p_idx)
            {
                for line in [
                    format!("Remote: {}", resolved.remote),
                    format!("Base branch: {}", resolved.base),
                ] {
                    sidebar_items.push(
                        div()
                            .pl(px(24.0))
                            .pr(px(12.0))
                            .py(px(1.0))
                            .bg(theme().bg_base)
                            .text_size(px(11.0))
                            .text_color(theme().text_faint)
                            .child(line)
                            .into_any_element(),
                    );
                }
            }

            // Bottom border
            sidebar_items.push(
                div()
                    .pl(px(24.0))
                    .pr(px(12.0))
                    .py(px(2.0))
                    .bg(theme().bg_base)
                    .border_b_1()
                    .border_color(theme().border_subtle)
                    .into_any_element(),
            );
        }

        // Loading placeholders (sessions mid-clone)
        for loading in &project.loading_sessions {
            if filtering || collapsed {
                continue;
            }
            sidebar_items.push(
                div()
                    .id(SharedString::from(format!("loading-{}", loading.id)))
                    .pl(px(24.0))
                    .pr(px(12.0))
                    .py(px(5.0))
                    .bg(theme().bg_surface)
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .items_center()
                            .child(icon(icons::LOADER, 12.0, theme().warning).with_animation(
                                SharedString::from(format!("cloning-spin-{p_idx}")),
                                Animation::new(std::time::Duration::from_millis(900)).repeat(),
                                |ic, delta| {
                                    ic.with_transformation(Transformation::rotate(percentage(
                                        delta,
                                    )))
                                },
                            ))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme().text_muted)
                                    .child(loading.label.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme().text_dim)
                                    .child(loading.status.clone()),
                            ),
                    )
                    .into_any_element(),
            );
        }

        // Sessions under this project — attention-needed first (if
        // enabled), then pinned, then the rest by original index.
        let mut session_order: Vec<usize> = (0..project.sessions.len()).collect();
        let promote = state.user_settings.promote_attention_sessions;
        session_order.sort_by_key(|&idx| {
            let s = &project.sessions[idx];
            let attention: u8 = if promote {
                match s.status {
                    // Not every AwaitingInput is a blocker (DEV-788). A session
                    // waiting on a permission or a question is promoted above a
                    // finished one; a session with nothing to do sorts *below*
                    // it, because "ready to review" is the more useful signal.
                    SessionStatus::AwaitingInput => {
                        match s.attention_context.as_ref().map(|c| c.kind) {
                            Some(AttentionKind::Permission) => 0,
                            Some(AttentionKind::Question) => 1,
                            Some(AttentionKind::Idle) => 3,
                            // No context: treat as blocking, the safer default.
                            None => 0,
                        }
                    }
                    SessionStatus::ResponseReady => 2,
                    _ => 4,
                }
            } else {
                4
            };
            (attention, !s.pinned, idx)
        });

        // Which rows will actually be drawn. Decided before grouping, so a
        // group whose every row is hidden by the active-only toggle or the
        // filter contributes no block — and therefore no header — and the counts
        // on the headers that remain describe the rows beside them rather than a
        // membership the user cannot see (the DEV-789 lesson, see
        // `active_session_count`).
        let visible: Vec<usize> = session_order
            .into_iter()
            .filter(|&s_idx| {
                let session = &project.sessions[s_idx];
                let is_active = active_cursor
                    == Some(SessionCursor {
                        project_idx: p_idx,
                        session_idx: s_idx,
                    });
                if active_only && !session_survives_active_only(session.status, is_active) {
                    return false;
                }
                // A folded project keeps only the session on screen, as a
                // folded group does: the row the user is in never vanishes.
                if collapsed && !is_active {
                    return false;
                }
                !filtering
                    || session_matches_filter(
                        &session.label,
                        session.comment.as_deref(),
                        session.group.as_deref(),
                        &project.name,
                        filter,
                    )
            })
            .collect();

        // Blocks in the project's recorded slot order, the ungrouped block among
        // them (DEV-853, slots in DEV-937). The sort above is left untouched and
        // simply partitioned, which is what keeps attention and pinning ordering
        // sessions *inside* their group rather than across the project.
        //
        // Three passes, and the order of the last two matters: counts are taken
        // over the whole visible group, *then* a collapsed group's rows are
        // folded away. Counting after folding would print `0 running` on a
        // header whose group is busy.
        let blocks = groups::group_blocks(
            &visible,
            |s_idx| project.sessions[s_idx].group.clone(),
            |s_idx| {
                let session = &project.sessions[s_idx];
                groups::attention_of(
                    session.status,
                    session.attention_context.as_ref().map(|c| c.kind),
                )
            },
            &project.group_order,
        );
        let active_in_project = active_cursor
            .filter(|c| c.project_idx == p_idx)
            .map(|c| c.session_idx);
        let ordered_rows = groups::draw_order(groups::collapse_blocks(
            blocks,
            &project.group_order,
            active_in_project,
        ));

        for (group_header, s_idx) in ordered_rows {
            if let Some(header) = group_header {
                // `Some` only while this very header is the one being renamed.
                let renaming = state
                    .group_headers
                    .rename
                    .as_ref()
                    .filter(|r| r.project_idx == p_idx && groups::same_group(&r.from, &header.name))
                    .map(|rename| GroupRenameField {
                        state: rename,
                        focus: group_rename_focus.clone(),
                    });
                sidebar_items.push(render_group_header(&header, p_idx, renaming.as_ref(), cx));
            }

            // `None` is a collapsed group's header-only row: the group folded
            // every row away, and the header above is the whole of it.
            let Some(s_idx) = s_idx else {
                continue;
            };

            let session = &project.sessions[s_idx];

            let is_active = !remote_shown
                && active_cursor
                    .map(|c| c.project_idx == p_idx && c.session_idx == s_idx)
                    .unwrap_or(false);

            let is_suspended = session.status == SessionStatus::Suspended;
            // A session in AwaitingInput takes its shape and colour from *why*
            // it is waiting (DEV-788): a padlock for a permission prompt, a
            // question mark for a tool asking something, a receding dot for
            // "nothing to do". The status-level triangle remains the fallback
            // for an AwaitingInput with no context attached.
            let attention_kind = (session.status == SessionStatus::AwaitingInput)
                .then(|| session.attention_context.as_ref().map(|c| c.kind))
                .flatten();
            let status_color = attention_kind
                .map(|k| k.color())
                .unwrap_or_else(|| session.status.color());
            let status_icon = attention_kind
                .map(|k| k.icon_name())
                .unwrap_or_else(|| session.status.icon_name());
            // Reopening after a relaunch (DEV-1449): a row waiting its turn or
            // starting says so on its second line, and a starting row swaps
            // its dot for the loader.
            let reopen_row = state.reopen.row(&session.id);
            let (status_icon, status_color) = match reopen_row {
                Some(crate::reopen::RowState::Starting) => (icons::LOADER, theme().accent),
                _ => (status_icon, status_color),
            };
            let carrying_on = state.reopen.is_carrying_on(&session.id);
            let reopen_line = reopen_row.map(crate::reopen::ui::row_line).or_else(|| {
                session
                    .interrupted_by_quit
                    .filter(|_| {
                        matches!(session.status, SessionStatus::Running | SessionStatus::Idle)
                    })
                    .map(|_| crate::reopen::ui::interrupted_line(carrying_on))
            });
            // Prefer the auto-named label once it's no longer a
            // placeholder ("Claude N" / "Shell N").  Fall back to the
            // terminal's OSC title only while waiting for auto-naming,
            // and to the raw label as a last resort.
            let is_placeholder =
                session.label.starts_with("Claude ") || session.label.starts_with("Shell ");
            let label = if !is_placeholder {
                session.label.clone()
            } else {
                session
                    .terminal_view
                    .as_ref()
                    .and_then(|tv| tv.read(cx).title())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| session.label.clone())
            };
            let elapsed = session.elapsed_display();
            let session_cursor = SessionCursor {
                project_idx: p_idx,
                session_idx: s_idx,
            };
            let is_confirming_discard = state.confirming.discard == Some(session_cursor);
            // What closing this session would lose, once it has been idle long
            // enough to be judged; the row dims further the longer it idles.
            let loss_verdict = rest::shown_verdict(
                session,
                project,
                &state.loss_verdicts,
                rest_now,
                rest_after(project),
            )
            .cloned();
            let row_opacity = if is_active || is_confirming_discard {
                1.0
            } else {
                rest::fade(
                    rest::idle_for(session.last_active, rest_now),
                    rest_after(project),
                )
            };

            let label_color = if is_suspended {
                theme().text_faint // greyed out for Suspended
            } else if is_active {
                theme().text_primary
            } else {
                theme().text_muted
            };

            let row_bg = if is_confirming_discard {
                theme().tint_danger // subtle red tint while confirming discard
            } else if is_active {
                theme().bg_raised
            } else {
                theme().bg_surface
            };

            let row_drag_label = label.clone();
            let mut row = div()
                .id(SharedString::from(format!("session-{p_idx}-{s_idx}")))
                .group(format!("sess-{p_idx}-{s_idx}"))
                .on_drag(
                    DraggedSession {
                        project_idx: p_idx,
                        session_idx: s_idx,
                    },
                    move |_drag, _offset, _window, cx| {
                        cx.new(|_| crate::DragPreview(row_drag_label.clone()))
                    },
                )
                // Every row in the same project is a landing target now
                // (DEV-937): a drop on a row in another group reorders *and*
                // retags, so there is no drop here that is quietly discarded.
                // DEV-853 had to check the dragged session's group, because a
                // cross-group drop did nothing and an affordance for it read as
                // a lost event rather than a refusal.
                .drag_over::<DraggedSession>(move |style, dragged: &DraggedSession, _, _| {
                    if dragged.project_idx == p_idx {
                        style.bg(theme().bg_hover_soft)
                    } else {
                        style
                    }
                })
                .on_drop(cx.listener(
                    move |this: &mut AppState, dragged: &DraggedSession, _window, cx| {
                        // Same-project reorder only — sessions are clones of
                        // their project's repo and can't change parents.
                        if dragged.project_idx == p_idx {
                            this.pending_action = Some(
                                SessionAction::ReorderSession {
                                    project_idx: p_idx,
                                    from: dragged.session_idx,
                                    to: s_idx,
                                }
                                .into(),
                            );
                            cx.notify();
                        }
                    },
                ))
                .pl(px(24.0))
                .pr(px(12.0))
                .py(px(5.0))
                .opacity(row_opacity)
                .bg(row_bg)
                .hover(|s| s.bg(theme().bg_raised))
                .cursor_pointer()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .items_center()
                .justify_between()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this: &mut AppState, _event, _window, cx| {
                        this.session_context_menu = None;
                        this.project_context_menu = None;
                        this.pending_action = Some(
                            SessionAction::SelectSession {
                                project_idx: p_idx,
                                session_idx: s_idx,
                            }
                            .into(),
                        );
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(
                        move |this: &mut AppState, event: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            this.project_context_menu = None;
                            this.remote_ui.menu = None;
                            this.session_context_menu = Some((
                                SessionCursor {
                                    project_idx: p_idx,
                                    session_idx: s_idx,
                                },
                                event.position,
                            ));
                            cx.notify();
                        },
                    ),
                )
                .child({
                    let session_pinned = session.pinned;
                    let session_comment = session.comment.clone();
                    // Attribution for agent-dispatched sessions (DEV-415).
                    // The brief's non-goal is "anything the human cannot see":
                    // an orchestrator quietly running a fleet is worse than the
                    // manual version even when it is faster.
                    let session_dispatched_by = session
                        .origin
                        .dispatched_by()
                        .map(|by| SharedString::from(format!("dispatched by {by}")));
                    let session_startup_status = session.startup_status.clone();
                    let session_operation_error = session.operation_error.clone();
                    // Read through the accessor, not the field — transient
                    // confirmations age out and must stop rendering.
                    let session_operation_result = session
                        .operation_result_message()
                        .map(|m| SharedString::from(m.to_string()));
                    let mut label_row = div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .items_center()
                        .overflow_hidden()
                        .child({
                            // Running sessions breathe; everything else is still.
                            let status_dot = icon(status_icon, 11.0, status_color);
                            // An attention marker opens the pop-over on a click
                            // (DEV-1359). A click, not hover: a passing mouse
                            // would open it by accident.
                            if crate::catch_up::glance::has_attention_marker(
                                session.status,
                                attention_kind,
                            ) && reopen_row.is_none()
                            {
                                let id = session.id.clone();
                                div()
                                    .id(SharedString::from(format!("marker-{p_idx}-{s_idx}")))
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .p(px(2.0))
                                    .m(px(-2.0))
                                    .rounded(px(4.0))
                                    .hover(|s| s.bg(theme().bg_hover))
                                    .child(status_dot)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(
                                            move |this: &mut AppState,
                                                  e: &MouseDownEvent,
                                                  window,
                                                  cx| {
                                                cx.stop_propagation();
                                                let at = this.wants_popover_position(e.position);
                                                this.toggle_wants_popover(&id, at, window, cx);
                                            },
                                        ),
                                    )
                                    .into_any_element()
                            } else if session.status == SessionStatus::Running {
                                status_dot
                                    .with_animation(
                                        SharedString::from(format!("status-pulse-{p_idx}-{s_idx}")),
                                        Animation::new(std::time::Duration::from_millis(2200))
                                            .repeat()
                                            .with_easing(pulsating_between(0.35, 1.0)),
                                        |dot, delta| dot.opacity(delta),
                                    )
                                    .into_any_element()
                            } else {
                                status_dot.into_any_element()
                            }
                        });
                    if session_pinned {
                        label_row = label_row.child(icon(icons::PIN, 11.0, theme().warning));
                    }
                    label_row = label_row
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(12.0))
                                .text_color(label_color)
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.0))
                                .text_color(theme().text_dim)
                                .min_w(px(60.0))
                                .child(elapsed),
                        );
                    let mut info_col = div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(label_row);
                    if let Some(ref verdict) = loss_verdict {
                        info_col = info_col.child(
                            div()
                                .pl(px(16.0))
                                .text_size(px(11.0))
                                .text_color(verdict_color(verdict))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(verdict.label()),
                        );
                    }
                    if let Some((line, color)) = reopen_line.clone() {
                        info_col = info_col.child(
                            div()
                                .pl(px(16.0))
                                .text_size(px(11.0))
                                .text_color(color)
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(line),
                        );
                    }
                    if let Some(ref status) = session_startup_status {
                        info_col = info_col.child(
                            div()
                                .pl(px(16.0))
                                .text_size(px(12.0))
                                .text_color(theme().warning)
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(status.clone()),
                        );
                    } else if let Some(comment) = session_comment {
                        info_col = info_col.child(
                            div()
                                .pl(px(16.0))
                                .text_size(px(12.0))
                                .text_color(theme().text_dim)
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(comment),
                        );
                    }
                    // Rendered after the comment rather than instead of it —
                    // who started a session and what it is for are different
                    // facts, and a dispatched session usually has both.
                    if let Some(by) = session_dispatched_by {
                        info_col = info_col.child(
                            div()
                                .pl(px(16.0))
                                .text_size(px(11.0))
                                .text_color(theme().text_dim)
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(by),
                        );
                    }
                    if let Some(error) = session_operation_error {
                        let retry_kind = error.kind;
                        let retry_label = match retry_kind {
                            crate::session::OperationErrorKind::Resume => "Retry",
                            crate::session::OperationErrorKind::Startup => "Retry",
                        };
                        info_col = info_col.child(
                            div().pl(px(16.0)).flex().items_center().gap(px(6.0))
                                .child(div().flex_1().text_size(px(11.0)).text_color(theme().danger).child(error.message))
                                .child(
                                    div().id(SharedString::from(format!("retry-operation-{p_idx}-{s_idx}")))
                                        .cursor_pointer().text_size(px(11.0)).text_color(theme().accent).child(retry_label)
                                        .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                            cx.stop_propagation();
                                            let action = match retry_kind {
                                                crate::session::OperationErrorKind::Resume => {
                                                    SessionAction::ResumeSession { project_idx: p_idx, session_idx: s_idx }
                                                }
                                                crate::session::OperationErrorKind::Startup => {
                                                    SessionAction::RetryStartup { project_idx: p_idx, session_idx: s_idx }
                                                }
                                            };
                                            this.pending_action = Some(action.into());
                                            cx.notify();
                                        })),
                                ),
                        );
                    } else if let Some(result) = session_operation_result {
                        info_col = info_col.child(
                            div().pl(px(16.0)).text_size(px(11.0)).text_color(theme().text_dim).child(result),
                        );
                    }
                    info_col
                });

            // Normal state: Close (keep clone) and Discard.
            // Action cluster revealed on row hover.
            row = row.child(
                div()
                    .flex_shrink_0()
                    .invisible()
                    .group_hover(format!("sess-{p_idx}-{s_idx}"), |s| s.visible())
                    .flex()
                    .flex_row()
                    .gap(px(2.0))
                    .items_center()
                    .child(
                        div()
                            .id(SharedString::from(format!("sync-up-{p_idx}-{s_idx}")))
                            .cursor_pointer()
                            .p(px(4.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(theme().bg_raised))
                            .child(icon(icons::CLOUD_UPLOAD, 13.0, theme().text_ghost))
                            .tooltip(|_window, cx| {
                                cx.new(|_| SimpleTooltip {
                                    text: "Sync session up".into(),
                                })
                                .into()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.sync_up_session(
                                        SessionCursor {
                                            project_idx: p_idx,
                                            session_idx: s_idx,
                                        },
                                        cx,
                                    );
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("close-{p_idx}-{s_idx}")))
                            .cursor_pointer()
                            .p(px(4.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(theme().bg_raised))
                            .child(icon(icons::X, 13.0, theme().text_ghost))
                            .tooltip(|_window, cx| {
                                cx.new(|_| SimpleTooltip {
                                    text: "Suspend session".into(),
                                })
                                .into()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.pending_action = Some(
                                        SessionAction::CloseSessionKeepClone {
                                            project_idx: p_idx,
                                            session_idx: s_idx,
                                        }
                                        .into(),
                                    );
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("discard-{p_idx}-{s_idx}")))
                            .cursor_pointer()
                            .p(px(4.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(theme().bg_raised))
                            .child(icon(icons::TRASH, 13.0, theme().text_ghost))
                            .tooltip(|_window, cx| {
                                cx.new(|_| SimpleTooltip {
                                    text: "Discard session".into(),
                                })
                                .into()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.pending_action = Some(
                                        SessionAction::RequestDiscardSession {
                                            project_idx: p_idx,
                                            session_idx: s_idx,
                                        }
                                        .into(),
                                    );
                                    cx.notify();
                                }),
                            ),
                    ),
            );

            sidebar_items.push(row.into_any_element());

            // What it wants from you, answerable right here (DEV-1359).
            if let Some(wants_row) = state.render_sidebar_wants_row(session, cx) {
                sidebar_items.push(wants_row);
            }

            if is_confirming_discard {
                sidebar_items.push(confirm_strip(
                    format!("discard-{p_idx}-{s_idx}"),
                    discard_prompt(loss_verdict.as_ref()),
                    "Discard",
                    px_indent::SESSION,
                    move |this, cx| {
                        this.pending_action = Some(
                            SessionAction::DiscardSession {
                                project_idx: p_idx,
                                session_idx: s_idx,
                            }
                            .into(),
                        );
                        cx.notify();
                    },
                    |this, cx| {
                        this.pending_action = Some(SessionAction::CancelDiscard.into());
                        cx.notify();
                    },
                    cx,
                ));
            }
        }

        // Archived sessions for this project. Hidden while text-filtering, and
        // hidden under active-only — an archive is inactive by definition.
        if !project.archives.is_empty() && !filtering && !active_only && !collapsed {
            let archive_count = project.archives.len();
            let is_confirming_delete_all = state.confirming.delete_all_archives == Some(p_idx);

            // Section header
            sidebar_items.push(
                div()
                    .id(SharedString::from(format!("archives-header-{p_idx}")))
                    .group(format!("archives-hdr-{p_idx}"))
                    // Opaque recessed fill: without it the row shows only the
                    // sidebar's 85%-translucent surface and washes out (bright
                    // window content blooms through, text becomes illegible).
                    .bg(theme().bg_sunken)
                    // Lineage rail — archives are variants of the trunk.
                    .border_l_2()
                    .border_color(with_alpha(theme().ready, 0.3))
                    .px(px(16.0))
                    .py(px(4.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme().text_dim)
                            .child(format!("ARCHIVES ({archive_count})")),
                    )
                    .child(
                        // Bulk delete — hover-revealed like the per-row buttons
                        // so a destructive control is never one stray click away.
                        div()
                            .id(SharedString::from(format!("delallarchives-{p_idx}")))
                            .invisible()
                            .group_hover(format!("archives-hdr-{p_idx}"), |s| s.visible())
                            .cursor_pointer()
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(6.0))
                            .text_size(px(11.0))
                            .text_color(theme().text_ghost)
                            .hover(|s| s.bg(theme().bg_raised).text_color(theme().danger))
                            .child("delete all")
                            .tooltip(|_window, cx| {
                                cx.new(|_| SimpleTooltip {
                                    text: "Delete every archive in this project".into(),
                                })
                                .into()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut AppState, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.pending_action = Some(
                                        ArchiveAction::RequestDeleteAllArchives {
                                            project_idx: p_idx,
                                        }
                                        .into(),
                                    );
                                    cx.notify();
                                }),
                            ),
                    )
                    .into_any_element(),
            );

            if is_confirming_delete_all {
                sidebar_items.push(confirm_strip(
                    format!("delallarchives-{p_idx}"),
                    format!(
                        "Delete all {archive_count} recovery refs? Unmerged work in them is \
                         lost. This cannot be undone."
                    ),
                    "Delete all",
                    px_indent::ARCHIVES_HEADER,
                    move |this, cx| {
                        this.pending_action =
                            Some(ArchiveAction::DeleteAllArchives { project_idx: p_idx }.into());
                        cx.notify();
                    },
                    |this, cx| {
                        this.pending_action = Some(ArchiveAction::CancelDeleteAllArchives.into());
                        cx.notify();
                    },
                    cx,
                ));
            }

            for (a_idx, archive) in project.archives.iter().enumerate() {
                let is_confirming_delete = state.confirming.delete_archive == Some((p_idx, a_idx));
                let display_label = archive.label.clone();
                let age = {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let delta = now.saturating_sub(archive.archived_at);
                    if delta < 60 {
                        "just now".to_string()
                    } else if delta < 3600 {
                        format!("{}m ago", delta / 60)
                    } else if delta < 86400 {
                        format!("{}h ago", delta / 3600)
                    } else {
                        format!("{}d ago", delta / 86400)
                    }
                };

                sidebar_items.push(
                    div()
                        .id(SharedString::from(format!("archive-{p_idx}-{a_idx}")))
                        .group(format!("arch-{p_idx}-{a_idx}"))
                        // Opaque recessed fill so the archive row stays legible
                        // over the translucent sidebar (see header note above).
                        .bg(theme().bg_sunken)
                        .border_l_2()
                        .border_color(with_alpha(theme().ready, 0.3))
                        .pl(px(24.0))
                        .pr(px(12.0))
                        .py(px(3.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .items_center()
                                .child(icon(icons::ARCHIVE, 12.0, with_alpha(theme().ready, 0.7)))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(theme().text_faint)
                                        .child(display_label),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(theme().text_ghost)
                                        .child(age),
                                ),
                        )
                        .child(
                            div()
                                .invisible()
                                .group_hover(format!("arch-{p_idx}-{a_idx}"), |s| s.visible())
                                .flex()
                                .flex_row()
                                .gap(px(4.0))
                                .child(
                                    // Restore button — reactivate as a suspended session
                                    div()
                                        .id(SharedString::from(format!("restore-{p_idx}-{a_idx}")))
                                        .cursor_pointer()
                                        .px(px(4.0))
                                        .py(px(1.0))
                                        .rounded(px(6.0))
                                        .text_size(px(12.0))
                                        .text_color(theme().accent)
                                        .hover(|s| s.bg(theme().bg_raised))
                                        .child("restore")
                                        .tooltip(|_window, cx| {
                                            cx.new(|_| SimpleTooltip {
                                                text: "Restore as active session".into(),
                                            })
                                            .into()
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                move |this: &mut AppState, _event, _window, cx| {
                                                    cx.stop_propagation();
                                                    this.pending_action = Some(
                                                        ArchiveAction::RestoreArchive {
                                                            project_idx: p_idx,
                                                            archive_idx: a_idx,
                                                        }
                                                        .into(),
                                                    );
                                                    cx.notify();
                                                },
                                            ),
                                        ),
                                )
                                .child(
                                    // Delete button
                                    div()
                                        .id(SharedString::from(format!(
                                            "delarchive-{p_idx}-{a_idx}"
                                        )))
                                        .cursor_pointer()
                                        .p(px(3.0))
                                        .rounded(px(6.0))
                                        .hover(|s| s.bg(theme().bg_raised))
                                        .child(icon(icons::X, 12.0, theme().text_ghost))
                                        .tooltip(|_window, cx| {
                                            cx.new(|_| SimpleTooltip {
                                                text: "Delete archive".into(),
                                            })
                                            .into()
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                move |this: &mut AppState, _event, _window, cx| {
                                                    cx.stop_propagation();
                                                    this.pending_action = Some(
                                                        ArchiveAction::RequestDeleteArchive {
                                                            project_idx: p_idx,
                                                            archive_idx: a_idx,
                                                        }
                                                        .into(),
                                                    );
                                                    cx.notify();
                                                },
                                            ),
                                        ),
                                ),
                        )
                        .into_any_element(),
                );
                if is_confirming_delete {
                    sidebar_items.push(confirm_strip(
                        format!("delarchive-{p_idx}-{a_idx}"),
                        "Delete this recovery ref? This cannot be undone.",
                        "Delete",
                        px_indent::ARCHIVE,
                        move |this, cx| {
                            this.pending_action = Some(
                                ArchiveAction::DeleteArchive {
                                    project_idx: p_idx,
                                    archive_idx: a_idx,
                                }
                                .into(),
                            );
                            cx.notify();
                        },
                        |this, cx| {
                            this.pending_action = Some(ArchiveAction::CancelDeleteArchive.into());
                            cx.notify();
                        },
                        cx,
                    ));
                }
            }
        }
    }

    let machines = build_machines_section(state, cx);
    if state.user_settings.sidebar_machines_on_top {
        sidebar_items.splice(0..0, machines);
    } else {
        sidebar_items.extend(machines);
    }
    sidebar_items
}

/// The MACHINES section (DEV-1163): every paired host, and under it that
/// host's sessions grouped by project. Empty — so the section is absent — when
/// nothing is paired.
///
/// Remote rows are read-only for now. Clicking one does nothing until attach
/// lands (DEV-1167); the tooltip says so, and the row keeps the default cursor
/// so it never promises more than it does.
fn build_machines_section(state: &AppState, cx: &mut Context<AppState>) -> Vec<AnyElement> {
    let remote = &state.remote;
    let machines = machines::machine_views(&remote.paired(), |id| remote.hosts().get(id));
    if machines.is_empty() {
        return Vec::new();
    }

    let filter = state.sidebar_filter.as_str();
    let active_only = state.user_settings.sidebar_active_only;
    let settings = &state.user_settings;
    // As for local projects, a text filter unfolds everything it searches.
    let folds_apply = filter.is_empty();
    let now = std::time::SystemTime::now();
    let mut items: Vec<AnyElement> = Vec::new();

    for machine in &machines {
        let host_matches = filter.is_empty() || machine.name.to_lowercase().contains(filter);
        let keep = |s: &machines::RemoteSessionView, project: &str| {
            (!active_only || session_survives_active_only(s.status, false))
                && (host_matches
                    || session_matches_filter(&s.label, None, s.group.as_deref(), project, filter))
        };
        let projects: Vec<(&str, Vec<&machines::RemoteSessionView>)> = machine
            .projects
            .iter()
            .map(|p| {
                let rows = p.sessions.iter().filter(|s| keep(s, &p.name)).collect();
                (p.name.as_str(), rows)
            })
            .filter(|(_, rows): &(&str, Vec<_>)| !rows.is_empty())
            .collect();
        // A text filter that matches neither the host nor any of its sessions
        // hides the host, as it hides a local project. Active-only does not:
        // the host row carries reachability, which is news in itself.
        if !host_matches && projects.is_empty() {
            continue;
        }
        let peer_key = machine.id.to_string();
        let machine_collapsed =
            folds_apply && settings.sidebar_collapsed_machines.contains(&peer_key);
        items.push(render_machine_row(
            machine,
            now,
            machine_collapsed,
            peer_key,
            cx,
        ));
        if machine_collapsed {
            continue;
        }
        // Creates sent from the picker and not yet answered (DEV-1168).
        for starting in state.remote_ui.starting_on(machine.id) {
            items.push(render_starting_remote_row(&starting.label));
        }
        let manageable = crate::remote_sessions::can_manage(
            machine.link == machines::MachineLink::Connected,
            remote.hosts().grant(machine.id),
        );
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
                let key = crate::remote_sessions::RemoteSessionKey {
                    peer: machine.id,
                    session_id: session.id.clone(),
                };
                // Highlighted while its tab is the one on screen (DEV-1167).
                let selected = state
                    .remote_tabs
                    .shown_key()
                    .is_some_and(|k| k.peer == key.peer && k.session_id == key.session_id);
                items.push(render_remote_session_row(
                    machine, session, key, selected, manageable, cx,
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

/// A host row: name and how many of its sessions need the user, then a dot
/// and the link state ("connected", "unreachable · last seen 4m ago") on a
/// second line so a narrow sidebar never truncates the part that matters.
fn render_machine_row(
    machine: &machines::MachineView,
    now: std::time::SystemTime,
    collapsed: bool,
    peer_key: String,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let (dot_color, text_color) = match machine.link {
        machines::MachineLink::Connected => (theme().success, theme().text_dim),
        machines::MachineLink::Connecting => (theme().warning, theme().text_dim),
        machines::MachineLink::Unreachable { .. } => (theme().text_faint, theme().text_faint),
    };
    let mut name_row = div()
        .flex()
        .flex_row()
        .gap(px(6.0))
        .items_center()
        .child(icon(
            if collapsed {
                icons::CHEVRON_RIGHT
            } else {
                icons::CHEVRON_DOWN
            },
            10.0,
            theme().text_faint,
        ))
        .child(icon(icons::MONITOR, 12.0, theme().text_muted))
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
        );
    if machine.awaiting_input > 0 {
        name_row = name_row.child(
            div()
                .flex_shrink_0()
                .px(px(6.0))
                .rounded(px(6.0))
                .bg(with_alpha(theme().attention, 0.18))
                .text_size(px(11.0))
                .text_color(theme().attention)
                .child(format!("{} waiting", machine.awaiting_input)),
        );
    }
    div()
        .id(SharedString::from(format!("machine-{peer_key}")))
        .px(px(12.0))
        .py(px(5.0))
        .bg(theme().bg_surface)
        .cursor_pointer()
        .hover(|s| s.bg(theme().bg_raised))
        .on_click(
            cx.listener(move |this: &mut AppState, _event, _window, cx| {
                this.pending_action =
                    Some(SidebarAction::ToggleMachineCollapsed(peer_key.clone()).into());
                cx.notify();
            }),
        )
        .flex()
        .flex_col()
        .gap(px(1.0))
        .child(name_row)
        .child(
            div()
                .pl(px(34.0))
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

/// One remote session: the same status icon and colour as a local row, a
/// monitor marker on the right so it never reads as a session on this Mac,
/// and everything greyed while its host is unreachable.
/// A create in flight on a host: shown at once under the host, so the click
/// visibly did something while the host clones a workspace.
fn render_starting_remote_row(label: &str) -> AnyElement {
    div()
        .pl(px(32.0))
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
                .child(format!("Starting \u{201c}{label}\u{201d}…")),
        )
        .into_any_element()
}

/// `manageable`: this Mac holds `control` on a live host, so a right-click
/// offers Interrupt and Discard (DEV-1168). Otherwise there is no menu.
fn render_remote_session_row(
    machine: &machines::MachineView,
    session: &machines::RemoteSessionView,
    key: crate::remote_sessions::RemoteSessionKey,
    selected: bool,
    manageable: bool,
    cx: &mut Context<AppState>,
) -> AnyElement {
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
    } else {
        theme().text_muted
    };
    let row_key = key;
    let key = format!("{}-{}", machine.id.short(), session.id);
    let status_dot = icon(status_icon, 11.0, status_color);
    let status_dot = if session.status == SessionStatus::Running && !stale {
        status_dot
            .with_animation(
                SharedString::from(format!("remote-pulse-{key}")),
                Animation::new(std::time::Duration::from_millis(2200))
                    .repeat()
                    .with_easing(pulsating_between(0.35, 1.0)),
                |dot, delta| dot.opacity(delta),
            )
            .into_any_element()
    } else {
        status_dot.into_any_element()
    };
    let tooltip = SharedString::from(format!("On {} — click to open it here", machine.name));
    let menu_key = row_key.clone();
    let menu_label = session.label.clone();
    let menu_host = machine.name.clone();
    let row = div()
        .id(SharedString::from(format!("remote-session-{key}")))
        .pl(px(32.0))
        .pr(px(12.0))
        .py(px(5.0))
        .bg(if selected {
            theme().bg_active
        } else {
            theme().bg_surface
        })
        .hover(|s| s.bg(theme().bg_hover_soft))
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
        .child(icon(icons::MONITOR, 10.0, theme().text_faint))
        .tooltip(move |_window, cx| {
            cx.new(|_| SimpleTooltip {
                text: tooltip.clone(),
            })
            .into()
        })
        // Opens the session in a tab, attached (DEV-1167). Stopped here so
        // it never reaches whatever the sidebar does with a click on empty
        // space.
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut AppState, _event, _window, cx| {
                cx.stop_propagation();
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
    row.on_mouse_down(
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
                    confirming_discard: false,
                });
                cx.notify();
            },
        ),
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    // Import explicitly rather than `use super::*` — this module's parent does
    // `use gpui::*`, whose glob shadows the standard `#[test]` attribute with
    // gpui's own `test` macro. See src/session/mod.rs for the same note.
    use super::{
        active_only_hidden_counts, active_session_count, project_survives_active_only,
        session_matches_filter, session_survives_active_only,
    };
    use crate::actions::SessionCursor;
    use crate::project::Project;
    use crate::session::{Session, SessionStatus};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    const LIVE: [SessionStatus; 4] = [
        SessionStatus::Running,
        SessionStatus::Idle,
        SessionStatus::AwaitingInput,
        SessionStatus::ResponseReady,
    ];

    fn session(status: SessionStatus) -> Session {
        let now = SystemTime::now();
        let mut s = Session::suspended_from_persisted(
            "id".into(),
            "label".into(),
            now,
            now,
            Duration::ZERO,
            None,
            crate::session::Orchestration::Full,
        );
        s.status = status;
        s
    }

    fn project(statuses: &[SessionStatus]) -> Project {
        let mut p = Project::new("proj".into(), PathBuf::from("/tmp/proj"));
        p.sessions = statuses.iter().copied().map(session).collect();
        p
    }

    fn cursor(project_idx: usize, session_idx: usize) -> Option<SessionCursor> {
        Some(SessionCursor {
            project_idx,
            session_idx,
        })
    }

    // ── session predicate ──────────────────────────────────────────

    #[test]
    fn suspended_session_is_filtered_out() {
        assert!(!session_survives_active_only(
            SessionStatus::Suspended,
            false
        ));
    }

    #[test]
    fn done_session_is_filtered_out() {
        // Done = the agent process exited; the row's action is "Resume
        // session", same as Suspended. Clutter, not live work.
        assert!(!session_survives_active_only(SessionStatus::Done, false));
    }

    #[test]
    fn live_sessions_survive() {
        for status in LIVE {
            assert!(
                session_survives_active_only(status, false),
                "{status:?} should survive the active-only filter"
            );
        }
    }

    #[test]
    fn selected_session_survives_even_when_inactive() {
        // A failed resume leaves the *selected* session Suspended with an
        // error + Retry button. Hiding it would strand the user.
        assert!(session_survives_active_only(SessionStatus::Suspended, true));
        assert!(session_survives_active_only(SessionStatus::Done, true));
    }

    // ── project predicate ──────────────────────────────────────────

    #[test]
    fn project_with_only_inactive_sessions_is_filtered_out() {
        let p = project(&[SessionStatus::Suspended, SessionStatus::Done]);
        assert!(!project_survives_active_only(&p, 0, None));
    }

    #[test]
    fn project_survives_on_a_single_live_session() {
        let p = project(&[
            SessionStatus::Suspended,
            SessionStatus::Suspended,
            SessionStatus::Running,
        ]);
        assert!(project_survives_active_only(&p, 0, None));
    }

    #[test]
    fn empty_project_is_filtered_out() {
        assert!(!project_survives_active_only(&project(&[]), 0, None));
    }

    #[test]
    fn project_survives_while_a_clone_is_in_flight() {
        // Otherwise a brand-new session's project vanishes mid-clone and the
        // session being created becomes unreachable.
        let mut p = project(&[SessionStatus::Suspended]);
        p.loading_sessions.push(crate::project::LoadingSession {
            id: "loading".into(),
            label: "new session".into(),
            status: "Cloning…".into(),
        });
        assert!(project_survives_active_only(&p, 0, None));
    }

    #[test]
    fn project_survives_because_its_inactive_session_is_selected() {
        let p = project(&[SessionStatus::Suspended]);
        assert!(!project_survives_active_only(&p, 0, None));
        assert!(project_survives_active_only(&p, 0, cursor(0, 0)));
        // …but only for the project the cursor actually points at.
        assert!(!project_survives_active_only(&p, 1, cursor(0, 0)));
    }

    // ── hidden counts ──────────────────────────────────────────────

    #[test]
    fn hidden_counts_tally_sessions_and_projects() {
        let projects = vec![
            // Fully inactive → 2 sessions + 1 project hidden.
            project(&[SessionStatus::Suspended, SessionStatus::Done]),
            // Mixed → 1 session hidden, project stays.
            project(&[SessionStatus::Suspended, SessionStatus::Running]),
            // Fully live → nothing hidden.
            project(&[SessionStatus::Running]),
        ];
        assert_eq!(active_only_hidden_counts(&projects, None), (3, 1));
    }

    #[test]
    fn hidden_counts_exclude_the_selected_session() {
        let projects = vec![project(&[SessionStatus::Suspended, SessionStatus::Done])];
        // Selecting the Suspended row keeps it (and its project) visible.
        assert_eq!(active_only_hidden_counts(&projects, cursor(0, 0)), (1, 0));
    }

    #[test]
    fn hidden_counts_are_zero_when_everything_is_live() {
        let projects = vec![project(&LIVE)];
        assert_eq!(active_only_hidden_counts(&projects, None), (0, 0));
    }

    // ── live session count (DEV-789) ───────────────────────────────

    #[test]
    fn active_count_counts_only_sessions_with_a_live_agent() {
        let projects = vec![
            project(&LIVE),
            project(&[SessionStatus::Suspended, SessionStatus::Done]),
        ];
        assert_eq!(active_session_count(&projects), LIVE.len());
    }

    /// The invariant that keeps the status bar and the hint row honest: with no
    /// row pinned by the cursor, every session is either counted as active or
    /// counted as hidden, never both and never neither. If a future status
    /// lands on one side of `is_active()` and not the other, this is what
    /// fails.
    ///
    /// Scoped to `None` on purpose — see `active_session_count`'s doc comment.
    /// A pinned inactive row is visible, so it is counted neither way, and the
    /// two figures legitimately stop summing.
    #[test]
    fn active_count_plus_hidden_count_is_every_session_with_no_row_pinned() {
        let projects = vec![
            project(&[SessionStatus::Suspended, SessionStatus::Done]),
            project(&[SessionStatus::Suspended, SessionStatus::Running]),
            project(&LIVE),
        ];
        let total: usize = projects.iter().map(|p| p.sessions.len()).sum();
        let (hidden_sessions, _) = active_only_hidden_counts(&projects, None);
        assert_eq!(active_session_count(&projects) + hidden_sessions, total);
    }

    #[test]
    fn active_count_ignores_the_selected_session() {
        // Selecting the Suspended row keeps it on screen, but it is not live
        // and must not be counted as such — so 1 active, and the hidden tally
        // drops it too. The two deliberately fail to account for all 2 here;
        // the pinned row is visible without being either.
        let projects = vec![project(&[SessionStatus::Suspended, SessionStatus::Running])];
        assert_eq!(active_session_count(&projects), 1);
        assert_eq!(active_only_hidden_counts(&projects, cursor(0, 0)), (0, 0));
    }

    /// `hidden_projects` counts projects where *every* session is hidden, so it
    /// is not a container for `hidden_sessions`. The hint row's copy must say
    /// "and", not "in" — this pins the fact that made "in" false.
    #[test]
    fn hidden_sessions_can_span_more_projects_than_are_hidden() {
        let projects = vec![
            project(&[SessionStatus::Done, SessionStatus::Done]),
            project(&[SessionStatus::Running, SessionStatus::Done]),
        ];
        assert_eq!(active_only_hidden_counts(&projects, None), (3, 1));
    }

    // ── DEV-853: the filter matches a group's name ─────────────────────

    /// `filter` arrives lowercased from `AppState::sidebar_filter`, so these
    /// pass it the way the sidebar does.
    fn matches(label: &str, group: Option<&str>, filter: &str) -> bool {
        session_matches_filter(label, None, group, "tc-portal", filter)
    }

    /// The acceptance criterion: typing a group's name shows that group's
    /// sessions, even when the name appears nowhere else on the row.
    #[test]
    fn typing_a_group_name_matches_its_sessions() {
        assert!(matches("Claude 14", Some("review"), "review"));
        assert!(
            !matches("Claude 14", Some("linear"), "review"),
            "a session in another group must not be dragged in with it"
        );
    }

    /// Matching is case-insensitive here too, so a filter does not depend on
    /// the user remembering which spelling the project settled on.
    #[test]
    fn the_group_filter_ignores_case() {
        assert!(matches("Claude 14", Some("Review"), "review"));
    }

    /// An ungrouped session has no group to match on, and must not match a
    /// group filter just because it has no group.
    #[test]
    fn an_ungrouped_session_matches_no_group_filter() {
        assert!(!matches("Claude 14", None, "review"));
    }

    /// The pre-existing matches still work: label, comment and project name.
    #[test]
    fn the_other_filter_matches_are_unchanged() {
        assert!(matches("Review #9586", None, "9586"), "label");
        assert!(
            session_matches_filter("Claude 14", Some("wip on auth"), None, "tc-portal", "auth"),
            "comment"
        );
        assert!(
            matches("Claude 14", None, "tc-portal"),
            "a matching project keeps all its sessions, as it did before groups"
        );
    }
}
