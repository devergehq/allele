//! The pairing half of *Settings → Machines* (DEV-1160, laid out to frame S4
//! in DEV-1511): a waiting request first, then the *Allow remote connections*
//! switch, the paired machines, and *Pair a new machine* (code, QR, or
//! another Mac's code).
//!
//! Everything here reads one [`RemoteStatus`] snapshot and emits
//! `SettingsAction`s; no click talks to the network directly.

use std::time::Duration;

use gpui::*;

use super::machines::MachinesSection;
use super::row::{switch, SettingRow, Source};
use super::search::SettingSpec;
use super::widgets::{card, input_frame};
use super::SettingsWindowState;
use crate::remote::pairing::{HostView, Outcome, PairingRequest};
use crate::remote::tag::{MachineTag, TagColor};
use crate::remote::{ClientView, PeerId, PeerRow, RemoteStatus};
use crate::sidebar::remote_rows::tag_chip;
use crate::theme::{theme, with_alpha};
use crate::SettingsAction;

/// Size of one QR module on screen.
const QR_MODULE: f32 = 4.0;
/// Blank modules around the QR, which scanners need.
const QR_QUIET: usize = 4;

/// A pairing request waiting for an answer, as the first thing in the pane
/// (frame S4): a decision with a timer, in the accent colour.
pub(super) fn approval_banner(
    status: &RemoteStatus,
    cx: &mut Context<SettingsWindowState>,
) -> Option<Div> {
    let HostView::AwaitingApproval {
        request,
        expires_in,
    } = &status.host
    else {
        return None;
    };
    Some(
        approval_card(request, *expires_in, cx)
            .border_color(theme().accent)
            .bg(with_alpha(theme().accent, 0.08)),
    )
}

/// Each paired Mac with its access and Remove, after a line if peers.json
/// cannot be read. These are data, not settings, so search does not list them.
pub(super) fn peer_rows(
    status: &RemoteStatus,
    section: &MachinesSection,
    cx: &mut Context<SettingsWindowState>,
) -> Vec<AnyElement> {
    let mut rows = Vec::new();
    if let Some(e) = &status.peers_error {
        rows.push(
            SettingRow::new("peers-error", "Paired machines could not be read")
                .help(format!(
                    "peers.json could not be read, so no machine is trusted until it is fixed: {e}"
                ))
                .into_any_element(),
        );
    }
    for (i, peer) in status.peers.iter().enumerate() {
        rows.push(peer_row(i, peer, status, section, cx));
    }
    rows
}

/// *Allow remote connections*, with whether paired Macs can connect now.
pub(super) fn allow_row(
    spec: &'static SettingSpec,
    status: &RemoteStatus,
    allow: bool,
    cx: &mut Context<SettingsWindowState>,
) -> SettingRow {
    let state = match (allow, status.listening) {
        (true, true) => Some(("Paired machines can connect.", theme().success)),
        (true, false) => Some(("Starting\u{2026}", theme().text_faint)),
        (false, _) if !status.peers.is_empty() => {
            Some(("Paired machines cannot connect.", theme().warning))
        }
        (false, _) => None,
    };
    let mut body = div().flex().flex_col().gap(px(2.0));
    if let Some((text, color)) = state {
        body = body.child(div().text_size(px(11.0)).text_color(color).child(text));
    }
    if let Some(e) = &status.error {
        body = body.child(danger_line(e.clone()));
    }
    SettingRow::of(spec)
        .control(switch(
            "allow-remote-toggle",
            allow,
            cx.listener(move |this, _, _, cx| {
                this.push_settings(SettingsAction::SetAllowRemoteConnections(!allow), cx);
            }),
        ))
        .body(body)
        .source(Source::of_bool(allow, false))
        .on_reset(cx.listener(|this, _, _, cx| {
            this.push_settings(SettingsAction::SetAllowRemoteConnections(false), cx);
        }))
}

/// One paired Mac: when it was paired, whether it is connected, the start
/// of its ID, its access, and Remove.
fn peer_row(
    i: usize,
    peer_row: &PeerRow,
    status: &RemoteStatus,
    section: &MachinesSection,
    cx: &mut Context<SettingsWindowState>,
) -> AnyElement {
    let peer = &peer_row.peer;
    let id = peer.id;
    let confirming = section.confirm_remove == Some(id);
    let control = peer.permissions.control;
    let access = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(switch(
            SharedString::from(format!("peer-control-{i}")),
            control,
            cx.listener(move |this, _, _, cx| {
                this.push_settings(
                    SettingsAction::SetPeerControl {
                        peer: id,
                        allowed: !control,
                    },
                    cx,
                );
            }),
        ))
        .child(
            div()
                .w(px(84.0))
                .text_size(px(11.0))
                .text_color(theme().text_secondary)
                .child(if control {
                    "view + control"
                } else {
                    "view only"
                }),
        );
    let remove = div()
        .id(("peer-remove", i))
        .cursor_pointer()
        .text_size(px(11.0))
        .text_color(theme().danger)
        .hover(|s| s.text_color(theme().text_primary))
        .child(if confirming {
            "Confirm remove"
        } else {
            "Remove"
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if this.machines.confirm_remove == Some(id) {
                    this.machines.confirm_remove = None;
                    this.push_settings(SettingsAction::RemovePeer(id), cx);
                } else {
                    this.machines.confirm_remove = Some(id);
                    cx.notify();
                }
            }),
        );
    // A Mac that has just paired is asked about on the pairing's own card.
    let editing =
        section.editing_tag == Some(id) && super::machines::just_paired(status) != Some(id);
    let tag = peer.tag.as_ref().map(|tag| {
        tag_chip(tag, false)
            .id(("peer-tag", i))
            .debug_selector(move || format!("peer-tag-{i}"))
            .cursor_pointer()
            .tooltip(|_window, cx| {
                cx.new(|_| crate::SimpleTooltip {
                    text: "Change the letters and colour that mark its sessions".into(),
                })
                .into()
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                let open = this.machines.editing_tag == Some(id);
                this.edit_tag((!open).then_some(id), cx);
            }))
    });
    let mut row = SettingRow::new(("peer", i), peer.machine_name.clone())
        .help(format!(
            "paired {} \u{b7} {} \u{b7} ID {}",
            date(peer.paired_at),
            if peer_row.connected {
                "connected now"
            } else {
                "not connected"
            },
            fingerprint(id)
        ))
        .control(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(16.0))
                .children(tag)
                .child(access)
                .child(remove),
        );
    let mut body = div().flex().flex_col().gap(px(6.0));
    // Only means something together with control, so it shows with it.
    if control {
        let (adds, agents) = (peer.permissions.add_projects, peer.permissions.agents);
        body = body
            .child(peer_switch(
                format!("peer-add-projects-{i}"),
                adds,
                move || SettingsAction::SetPeerAddProjects {
                    peer: id,
                    allowed: !adds,
                },
                "Add projects. It can have this Mac clone a repository, and a cloned \
                 project can run its own commands here.",
                cx,
            ))
            .child(peer_switch(
                format!("peer-agents-{i}"),
                agents,
                move || SettingsAction::SetPeerAgents {
                    peer: id,
                    allowed: !agents,
                },
                "Agents. Its agents can start sessions here, send a message to any \
                 session, and stop the ones that agents started.",
                cx,
            ));
    }
    if editing {
        body = body.child(tag_editor(section, id, cx));
    }
    if control || editing {
        row = row.body(body);
    }
    row.into_any_element()
}

/// What a Mac that has control may do besides (DEV-2030, DEV-1194).
fn peer_switch(
    id: String,
    on: bool,
    flip: impl Fn() -> SettingsAction + 'static,
    text: &'static str,
    cx: &mut Context<SettingsWindowState>,
) -> Div {
    row()
        .child(switch(
            SharedString::from(id),
            on,
            cx.listener(move |this, _, _, cx| this.push_settings(flip(), cx)),
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(11.0))
                .text_color(theme().text_secondary)
                .child(text),
        )
}

/// Choose the letters and colour that mark a Mac's sessions in the sidebar.
/// Each change is saved as it is made, so leaving this alone keeps what is
/// there.
fn tag_editor(
    section: &MachinesSection,
    peer: PeerId,
    cx: &mut Context<SettingsWindowState>,
) -> Div {
    let Some(current) = section.tag_of(peer) else {
        return div();
    };
    let mut colors = row();
    for color in TagColor::ALL {
        let chosen = color == current.color();
        // Shown with the letters it has, so a choice looks as it will.
        let Ok(tag) = MachineTag::new(current.letters(), color) else {
            continue;
        };
        colors = colors.child(
            div()
                .id(SharedString::from(format!("tag-{}", color.name())))
                .debug_selector(move || format!("tag-{}", color.name()))
                .cursor_pointer()
                .p(px(2.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(if chosen {
                    theme().text_primary
                } else {
                    gpui::transparent_black()
                })
                .tooltip(move |_window, cx| {
                    cx.new(|_| crate::SimpleTooltip {
                        text: color.name().into(),
                    })
                    .into()
                })
                .child(tag_chip(&tag, false))
                .on_click(cx.listener(move |this, _, _, cx| this.save_tag(Some(color), cx))),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(faint(
            "Its sessions have this tag in the sidebar, on this Mac only.".into(),
        ))
        .child(
            row()
                .gap(px(12.0))
                .child(
                    div()
                        .w(px(48.0))
                        .flex()
                        .child(input_frame(section.tag_input.clone())),
                )
                .child(colors),
        )
        .children(
            section
                .tag_error
                .as_ref()
                .map(|e| danger_line(e.to_string())),
        )
}

/// "Pair a new machine": enter another Mac's code, or show this Mac's. A
/// pairing under way shows its step under the row.
pub(super) fn pair_row(
    spec: &'static SettingSpec,
    status: &RemoteStatus,
    section: &MachinesSection,
    cx: &mut Context<SettingsWindowState>,
) -> SettingRow {
    let code_input = &section.code_input;
    let host_idle = matches!(
        status.host,
        HostView::Idle | HostView::AwaitingApproval { .. }
    );
    let client_idle = matches!(status.client, ClientView::Idle | ClientView::Failed(_));
    let mut row = SettingRow::of(spec);
    let mut body = div().flex().flex_col().gap(px(10.0));
    let mut has_body = false;
    if host_idle && client_idle {
        let input = code_input.clone();
        has_body = true;
        body = body.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .w(px(130.0))
                        .child(input_frame(code_input.clone())),
                )
                .child(super::row::button(
                    "add-machine",
                    "Add",
                    cx.listener(move |this, _, _, cx| {
                        let code = input.read(cx).text().to_string();
                        let machine_name = this.machines.machine_name(cx);
                        this.push_settings(SettingsAction::AddMachine { code, machine_name }, cx);
                    }),
                ))
                .child(super::row::button(
                    "pair-start",
                    "Show this Mac's code",
                    cx.listener(|this, _, _, cx| {
                        let machine_name = this.machines.machine_name(cx);
                        this.push_settings(SettingsAction::StartPairing { machine_name }, cx);
                    }),
                )),
        );
    }
    if let Some(host) = host_body(&status.host, section, cx) {
        body = body.child(host);
        has_body = true;
    }
    if let Some(client) = client_body(&status.client, section, cx) {
        body = body.child(client);
        has_body = true;
    }
    if has_body {
        row = row.body(body);
    }
    row
}

/// This Mac's side of a pairing under way, if one is.
fn host_body(
    host: &HostView,
    section: &MachinesSection,
    cx: &mut Context<SettingsWindowState>,
) -> Option<Div> {
    match host {
        HostView::Idle | HostView::AwaitingApproval { .. } => None,
        HostView::Showing {
            code,
            expires_in,
            failed_attempts,
        } => {
            let copy = code.clone();
            let mut c = card()
                .child(qr(code))
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(12.0))
                        .text_color(theme().text_primary)
                        .child(code.clone()),
                )
                .child(faint(format!("Expires in {}", mm_ss(*expires_in))));
            if *failed_attempts > 0 {
                c = c.child(danger_line(format!(
                    "{failed_attempts} wrong code(s) tried against this one. If that was not \
                     you, cancel it."
                )));
            }
            Some(
                c.child(
                    row()
                        .child(
                            button(
                                "pair-copy",
                                "Copy code",
                                theme().bg_hover,
                                theme().text_primary,
                            )
                            .on_click(cx.listener(move |_this, _e, _w, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            })),
                        )
                        .child(
                            button(
                                "pair-cancel",
                                "Cancel",
                                theme().bg_hover,
                                theme().text_primary,
                            )
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.push_settings(SettingsAction::CancelPairing, cx);
                            })),
                        ),
                ),
            )
        }
        HostView::Finishing {
            machine_name,
            confirmation,
        } => Some(card().child(faint(format!(
            "Waiting for \u{201c}{machine_name}\u{201d} to confirm the number {confirmation}\u{2026}"
        )))),
        HostView::Ended(outcome) => {
            let (text, ok) = outcome_text(outcome);
            Some(
                card()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(if ok { theme().success } else { theme().warning })
                            .child(text),
                    )
                    .children(match outcome {
                        Outcome::Paired { peer, .. } => Some(tag_editor(section, *peer, cx)),
                        _ => None,
                    })
                    .child(
                        button("pair-dismiss", "OK", theme().bg_hover, theme().text_primary)
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.push_settings(SettingsAction::DismissPairing, cx);
                            })),
                    ),
            )
        }
    }
}

/// The approval prompt. The machine name is the peer's *claim*; the
/// confirmation number is the check, so it is the biggest thing on the card.
fn approval_card(
    request: &PairingRequest,
    expires_in: Duration,
    cx: &mut Context<SettingsWindowState>,
) -> Div {
    let id = request.id;
    card()
        .child(
            div()
                .text_size(px(13.0))
                .text_color(theme().text_primary)
                .child(format!(
                    "\u{201c}{}\u{201d} wants to pair with this Mac.",
                    request.machine_name
                )),
        )
        .child(faint(format!(
            "Its ID begins {}",
            fingerprint(request.client)
        )))
        .child(big_number(&request.confirmation))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(theme().text_primary)
                .child(
                    "Approve only if your other Mac is showing this same number. If it \
                     shows a different number, or nothing, decline.",
                ),
        )
        .child(faint(format!(
            "It will be able to view sessions, not control them. Declines itself in {}.",
            mm_ss(expires_in)
        )))
        .child(
            row()
                .child(
                    button("pair-approve", "Approve", theme().accent, theme().bg_base).on_click(
                        cx.listener(move |this, _e, _w, cx| {
                            this.push_settings(
                                SettingsAction::AnswerPairing {
                                    request: id,
                                    approve: true,
                                },
                                cx,
                            );
                        }),
                    ),
                )
                .child(
                    button(
                        "pair-decline",
                        "Decline",
                        theme().bg_hover,
                        theme().text_primary,
                    )
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.push_settings(
                            SettingsAction::AnswerPairing {
                                request: id,
                                approve: false,
                            },
                            cx,
                        );
                    })),
                ),
        )
}

/// This Mac's side of adding another Mac, if one is under way.
fn client_body(
    client: &ClientView,
    section: &MachinesSection,
    cx: &mut Context<SettingsWindowState>,
) -> Option<Div> {
    let dismiss = |cx: &mut Context<SettingsWindowState>| {
        button("add-dismiss", "OK", theme().bg_hover, theme().text_primary).on_click(cx.listener(
            |this, _e, _w, cx| {
                this.push_settings(SettingsAction::DismissAddMachine, cx);
            },
        ))
    };
    Some(match client {
        ClientView::Idle => return None,
        ClientView::Failed(e) => card().child(danger_line(e.clone())),
        ClientView::Connecting => card().child(faint("Connecting to the other Mac\u{2026}".into())),
        ClientView::AwaitingConfirmation { confirmation } => card()
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme().text_primary)
                    .child("Does the other Mac show this number? Confirm only if it matches."),
            )
            .child(big_number(confirmation))
            .child(
                row()
                    .child(
                        button("add-confirm", "Confirm", theme().accent, theme().bg_base).on_click(
                            cx.listener(|this, _e, _w, cx| {
                                this.push_settings(
                                    SettingsAction::ConfirmAddMachine { confirmed: true },
                                    cx,
                                );
                            }),
                        ),
                    )
                    .child(
                        button(
                            "add-cancel",
                            "Cancel",
                            theme().bg_hover,
                            theme().text_primary,
                        )
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.push_settings(
                                SettingsAction::ConfirmAddMachine { confirmed: false },
                                cx,
                            );
                        })),
                    ),
            ),
        ClientView::Confirmed { confirmation } => card()
            .child(faint(
                "Confirmed. Now approve this Mac on the other Mac.".into(),
            ))
            .child(big_number(confirmation)),
        ClientView::Paired { peer, machine_name } => card()
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme().success)
                    .child(format!("Paired with \u{201c}{machine_name}\u{201d}.")),
            )
            .child(tag_editor(section, *peer, cx))
            .child(dismiss(cx)),
    })
}

/// The code as a QR, drawn from divs: dark modules on a light field with a
/// quiet zone. Light in both themes, because scanners expect dark-on-light.
fn qr(text: &str) -> Div {
    let Ok(code) = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M) else {
        return div();
    };
    let width = code.width();
    let colors = code.to_colors();
    let size = width + 2 * QR_QUIET;
    let mut grid = div()
        .flex()
        .flex_col()
        .bg(gpui::white())
        .p(px(QR_MODULE * QR_QUIET as f32))
        .w(px(QR_MODULE * size as f32));
    for y in 0..width {
        let mut line = div().flex().flex_row();
        for x in 0..width {
            let dark = colors[y * width + x] == qrcode::Color::Dark;
            let cell = div().w(px(QR_MODULE)).h(px(QR_MODULE));
            line = line.child(if dark { cell.bg(gpui::black()) } else { cell });
        }
        grid = grid.child(line);
    }
    grid
}

fn outcome_text(outcome: &Outcome) -> (String, bool) {
    match outcome {
        Outcome::Paired { machine_name, .. } => (
            format!("Paired with \u{201c}{machine_name}\u{201d}. It can view sessions; turn on Control below to let it type."),
            true,
        ),
        Outcome::Declined => ("Pairing declined. Nothing was saved.".into(), false),
        Outcome::TimedOut => ("Nobody approved in time. Nothing was saved.".into(), false),
        Outcome::Expired => ("The code expired unused.".into(), false),
        Outcome::Cancelled => ("Pairing cancelled.".into(), false),
        Outcome::Contested => (
            "Two machines used the same code, so the pairing was stopped. Someone else may \
             have seen the code — make a new one."
                .into(),
            false,
        ),
        Outcome::Failed(e) => (format!("Pairing did not complete: {e}"), false),
    }
}

/// The first 16 hex digits of a peer id in groups of four — 64 bits, too many
/// to grind a look-alike key for, few enough to read aloud.
pub(super) fn fingerprint(id: PeerId) -> String {
    let hex = id.to_string();
    hex.as_bytes()[..16]
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ")
}

fn mm_ss(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

/// `YYYY-MM-DD` (UTC) for seconds since the epoch.
pub(super) fn date(secs: u64) -> String {
    // Howard Hinnant's days-to-civil.
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn row() -> Div {
    div().flex().flex_row().items_center().gap(px(8.0))
}

/// A confirmation number, as both Macs show it.
fn big_number(number: &str) -> Div {
    div()
        .font_family("Menlo")
        .text_size(px(28.0))
        .text_color(theme().accent)
        .child(number.to_string())
}

fn faint(text: String) -> Div {
    div()
        .text_size(px(11.0))
        .text_color(theme().text_faint)
        .child(text)
}

fn danger_line(text: String) -> Div {
    div()
        .text_size(px(11.0))
        .text_color(theme().danger)
        .child(text)
}

fn button(id: impl Into<ElementId>, label: &str, bg: Hsla, fg: Hsla) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .px(px(12.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .bg(bg)
        .text_size(px(12.0))
        .text_color(fg)
        .child(label.to_string())
}

#[cfg(test)]
mod tests {
    // Not `use super::*`: that glob brings in `gpui::*`, whose `test`
    // attribute would shadow the standard one.
    use super::{date, fingerprint, mm_ss};
    use crate::remote::PeerId;
    use std::time::Duration;

    #[test]
    fn dates_are_civil_utc() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(1_793_577_600), "2026-11-02");
    }

    #[test]
    fn fingerprints_are_sixteen_hex_digits_in_fours() {
        let id: PeerId = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6"
            .parse()
            .unwrap();
        assert_eq!(fingerprint(id), "ae58 ff88 3324 1ac8");
    }

    #[test]
    fn countdowns_are_minutes_and_seconds() {
        assert_eq!(mm_ss(Duration::from_secs(299)), "4:59");
        assert_eq!(mm_ss(Duration::from_secs(5)), "0:05");
    }

    #[test]
    fn a_pairing_code_fits_in_a_qr() {
        let code = crate::remote::pairing::PairingCode {
            host: crate::remote::LocalIdentity::ephemeral().id(),
            secret: crate::remote::pairing::PairingSecret::generate().unwrap(),
        };
        let qr = qrcode::QrCode::with_error_correction_level(code.to_text(), qrcode::EcLevel::M)
            .unwrap();
        // Alphanumeric mode keeps it small enough to scan off a screen.
        assert!(qr.width() <= 41, "QR is {} modules wide", qr.width());
    }
}
