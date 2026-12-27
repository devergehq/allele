//! The updater's UI (DEV-1494): the "Update now?" prompt, the "Quit and
//! update" confirmation, the "Update ready" pill in the sidebar header, and
//! the Updates card in Settings → General.
//!
//! Buttons dispatch the updater's actions rather than mutating state inside
//! the render tree (ARCHITECTURE.md §7.5); the handlers are in
//! [`super::register_actions`].

use gpui::*;

use super::{
    policy, release, CancelQuitAndUpdate, CloseUpdateAnswer, ConfirmQuitAndUpdate,
    OpenReleaseNotes, ShowUpdate, UpdateLater, UpdateNow,
};
use crate::app_state::AppState;
use crate::settings_window::SettingsWindowState;
use crate::theme::theme;

/// Shown wherever Allele cannot update itself from where it is installed.
pub(crate) const MOVE_TO_APPLICATIONS: &str = "Move Allele to Applications to get updates.";

/// The prompt's question.
pub(crate) fn prompt_text(version: &str) -> String {
    format!("Allele v{version} is ready. No sessions are running. Update now?")
}

/// The pill's label.
pub(crate) fn pill_text(version: &str) -> String {
    format!("Update ready \u{00b7} v{version}")
}

/// How a banner button is painted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Plain,
    Primary,
    Danger,
}

impl Kind {
    /// Background, text and hover colours. The hover belongs here, not on the
    /// caller: GPUI panics when an element's hover style is set twice, which
    /// is how the Quit and update confirmation crashed Allele in v0.12.x.
    fn colors(self) -> (Hsla, Hsla, Hsla) {
        let t = theme();
        match self {
            Kind::Plain => (t.bg_hover, t.text_primary, t.bg_active),
            Kind::Primary => (t.accent, t.text_on_accent, t.info),
            Kind::Danger => (t.danger, t.text_on_accent, t.danger_soft),
        }
    }
}

/// A small banner button that dispatches `action`. Its one hover style is set
/// here; never chain another `.hover()` onto the result.
fn button(
    id: &'static str,
    label: &'static str,
    kind: Kind,
    action: impl Action + Clone,
    cx: &mut Context<AppState>,
) -> Stateful<Div> {
    let (bg, fg, hover) = kind.colors();
    div()
        .id(id)
        .flex_shrink_0()
        .cursor_pointer()
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(bg)
        .text_size(px(11.0))
        .text_color(fg)
        .hover(move |s| s.bg(hover))
        .child(label)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_this: &mut AppState, _event, window, cx| {
                window.dispatch_action(action.boxed_clone(), cx);
            }),
        )
}

/// The banner frame every main-window banner uses (see the pairing banner).
/// A chrome strip, not an overlay (DEV-1497): it sits in the layout above the
/// session area, so the session moves down instead of being covered. `tint`
/// must be opaque.
fn banner(tint: Hsla, border: Hsla) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .px(px(16.0))
        .py(px(10.0))
        .bg(tint)
        .border_b_1()
        .border_color(border)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
}

fn banner_text(text: String, color: Hsla) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .text_size(px(13.0))
        .text_color(color)
        .child(text)
}

fn row() -> Div {
    div().flex().flex_row().items_center().gap(px(8.0))
}

/// The main-window banner: the confirmation before interrupting sessions, or
/// the "Update now?" prompt.
/// The line naming a failed install, for the prompt and Settings (DEV-1498).
pub(crate) fn failure_text(why: &str) -> String {
    format!("Last update failed: {why}")
}

pub(crate) fn render_banner(state: &AppState, cx: &mut Context<AppState>) -> Option<Div> {
    let u = state.update.borrow();
    let Some(version) = u.staged_version().map(|v| v.to_string()) else {
        // The staged update vanished before it could install: say it is
        // being downloaded again (DEV-1498).
        // Or it answers "Check for Updates…" (DEV-1976).
        if let Some((answer, settled)) = u.answer() {
            return Some(
                banner(theme().bg_raised, theme().accent)
                    .child(banner_text(answer, theme().text_primary))
                    .children(settled.then(|| {
                        button(
                            "update-answer-btn",
                            "OK",
                            Kind::Plain,
                            CloseUpdateAnswer,
                            cx,
                        )
                    })),
            );
        }
        let notice = u.notice()?.to_string();
        return Some(
            banner(theme().bg_raised, theme().accent)
                .child(banner_text(notice, theme().text_primary)),
        );
    };
    if u.confirming() {
        // Nothing busy any more: the confirmation is moot, but "Quit and
        // update" still quits straight away from it.
        let text = if u.busy() == 0 {
            format!("Allele v{version} is ready. Quit and update now?")
        } else {
            policy::interrupt_text(u.busy())
        };
        return Some(
            banner(theme().tint_danger_soft, theme().danger)
                .child(banner_text(text, theme().danger))
                .child(
                    row()
                        .child(button(
                            "update-notes-btn",
                            "Release notes",
                            Kind::Plain,
                            OpenReleaseNotes,
                            cx,
                        ))
                        .child(button(
                            "update-cancel-btn",
                            "Cancel",
                            Kind::Plain,
                            CancelQuitAndUpdate,
                            cx,
                        ))
                        .child(button(
                            "update-force-btn",
                            "Quit and update",
                            Kind::Danger,
                            ConfirmQuitAndUpdate,
                            cx,
                        )),
                ),
        );
    }
    if !u.prompt_visible() {
        return None;
    }
    Some(
        banner(theme().tint_accent_soft, theme().accent)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(banner_text(prompt_text(&version), theme().text_primary))
                    .children(u.last_failure().map(|why| {
                        div()
                            .text_size(px(11.0))
                            .text_color(theme().danger)
                            .child(failure_text(why))
                    })),
            )
            .child(
                row()
                    .child(button(
                        "update-notes-btn",
                        "Release notes",
                        Kind::Plain,
                        OpenReleaseNotes,
                        cx,
                    ))
                    .child(button(
                        "update-later-btn",
                        "Later",
                        Kind::Plain,
                        UpdateLater,
                        cx,
                    ))
                    .child(button(
                        "update-now-btn",
                        "Update now",
                        Kind::Primary,
                        UpdateNow,
                        cx,
                    )),
            ),
    )
}

/// The sidebar-header pill: "Update ready · vX.Y.Z" while an update is
/// staged, or a quiet note when Allele is installed where it cannot update.
pub(crate) fn render_pill(state: &AppState, cx: &mut Context<AppState>) -> Option<AnyElement> {
    let u = state.update.borrow();
    if let Some(version) = u.staged_version() {
        return Some(
            div()
                .id("update-ready-pill")
                .flex_shrink_0()
                .cursor_pointer()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(theme().accent)
                .text_size(px(9.0))
                .font_weight(FontWeight::BOLD)
                .text_color(theme().text_on_accent)
                .hover(|s| s.bg(theme().info))
                .child(pill_text(&version.to_string()))
                .tooltip(|_window, cx| {
                    cx.new(|_| crate::SimpleTooltip {
                        text: "A new version is downloaded and verified. Click to update, \
                               or it installs when you quit."
                            .into(),
                    })
                    .into()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_this: &mut AppState, _event, window, cx| {
                        window.dispatch_action(ShowUpdate.boxed_clone(), cx);
                    }),
                )
                .into_any_element(),
        );
    }
    u.location_problem()?;
    Some(
        div()
            .id("update-move-pill")
            .flex_shrink_0()
            .px(px(6.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(theme().border_default)
            .text_size(px(9.0))
            .text_color(theme().text_faint)
            .child("No updates")
            .tooltip(|_window, cx| {
                cx.new(|_| crate::SimpleTooltip {
                    text: MOVE_TO_APPLICATIONS.into(),
                })
                .into()
            })
            .into_any_element(),
    )
}

/// The Updates card in Settings → General.
pub(crate) fn render_settings(
    app: &WeakEntity<AppState>,
    cx: &mut Context<SettingsWindowState>,
) -> Div {
    use crate::settings_window::widgets::{card, section_header};

    let (status, last, can_check, failure) = app
        .upgrade()
        .map(|app| {
            let shared = app.read(cx).update.clone();
            let u = shared.borrow();
            (
                u.status_line(),
                u.last_check(),
                u.can_check(),
                u.last_failure().map(failure_text),
            )
        })
        .unwrap_or_default();
    let last = last
        .map(crate::conversations::relative_time)
        .unwrap_or_else(|| "never".to_string());

    let check_btn = div()
        .id("check-for-updates-btn")
        .flex_shrink_0()
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .text_size(px(12.0))
        .child("Check for updates");
    let check_btn = if can_check {
        let app = app.clone();
        check_btn
            .cursor_pointer()
            .bg(theme().accent)
            .text_color(theme().text_on_accent)
            .hover(|s| s.bg(theme().info))
            .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                app.update(cx, |state: &mut AppState, cx| {
                    state.update.borrow_mut().request_check();
                    cx.notify();
                })
                .ok();
            })
    } else {
        check_btn
            .bg(theme().bg_hover)
            .text_color(theme().text_faint)
    };

    let app_for_link = app.clone();
    let notes_link = div()
        .id("updates-release-page-link")
        .cursor_pointer()
        .text_size(px(12.0))
        .text_color(theme().accent)
        .hover(|s| s.underline())
        .child("Release notes and manual downloads")
        .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
            app_for_link
                .update(cx, |state: &mut AppState, _cx| {
                    state.platform.shell.open_url(&release::releases_page());
                })
                .ok();
        });

    card()
        .child(section_header("Updates"))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(theme().text_primary)
                .child(format!("Allele v{}", env!("CARGO_PKG_VERSION"))),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(theme().text_secondary)
                .child(status),
        )
        .children(failure.map(|text| {
            div()
                .text_size(px(12.0))
                .text_color(theme().danger)
                .child(text)
        }))
        .child(
            row()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme().text_faint)
                        .child(format!("Last checked: {last}")),
                )
                .child(check_btn),
        )
        .child(notes_link)
}

#[cfg(test)]
mod tests {
    use super::{failure_text, pill_text, prompt_text};

    #[test]
    fn a_failed_install_is_named() {
        assert_eq!(
            failure_text("the installer did not start"),
            "Last update failed: the installer did not start"
        );
    }

    #[test]
    fn the_prompt_asks_with_the_version() {
        assert_eq!(
            prompt_text("0.12.1"),
            "Allele v0.12.1 is ready. No sessions are running. Update now?"
        );
    }

    #[test]
    fn the_pill_names_the_version() {
        assert_eq!(pill_text("0.12.1"), "Update ready \u{00b7} v0.12.1");
    }

    /// Builds the banner in each of its states. Building is where GPUI panics
    /// on a hover style set twice, which crashed Allele whenever the Quit and
    /// update confirmation appeared (v0.12.0 and v0.12.1).
    #[gpui::test]
    fn every_banner_state_builds(cx: &mut gpui::TestAppContext) {
        use crate::update::check::Staged;
        use crate::update::release::Version;

        let fixture = crate::app_state::fixture::Fixture::new(cx);
        fixture
            .window
            .update(cx, |state, _window, cx| {
                assert!(super::render_banner(state, cx).is_none(), "nothing staged");
                state.update.borrow_mut().notice = Some(crate::update::REDOWNLOADING.to_string());
                assert!(
                    super::render_banner(state, cx).is_some(),
                    "downloading again"
                );
                state.update.borrow_mut().notice = None;
                state.update.borrow_mut().asked = true;
                assert!(super::render_banner(state, cx).is_some(), "the answer");
                state.update.borrow_mut().last_failure = Some("the installer did not start".into());
                state.update.borrow_mut().staged = Some(Staged {
                    version: Version::parse("0.12.2").unwrap_or_else(|| panic!("version")),
                    app: std::path::PathBuf::from("/cache/Allele.app"),
                    release_url: "https://example/r".into(),
                });
                assert!(super::render_banner(state, cx).is_some(), "the prompt");
                state.update.borrow_mut().confirming = true;
                assert!(super::render_banner(state, cx).is_some(), "idle confirm");
                state.update.borrow_mut().busy = 2;
                assert!(super::render_banner(state, cx).is_some(), "busy confirm");
            })
            .unwrap_or_else(|e| panic!("window: {e}"));
    }
}
