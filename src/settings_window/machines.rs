//! Settings → Machines (DEV-1159, frame S4 in DEV-1511). The job comes
//! first: a waiting pairing request, then the paired machines and pairing a
//! new one (DEV-1160, rendered by `super::pairing`). This Mac's name (which
//! other Macs see, and can be edited) and its machine ID (fixed), then the
//! relay, sit below.
//!
//! Opening it is the identity's "first use": the secret key is generated and
//! stored in the Keychain the first time it is needed.

use std::sync::Arc;

use gpui::*;

use super::row::{group, group_with, SettingRow, Source};
use super::search::{grouped, SettingSpec};
use super::widgets::input_frame;
use super::SettingsWindowState;
use crate::remote::pairing::{HostView, Outcome};
use crate::remote::tag::{check_free, MachineTag, TagColor, TagRefused};
use crate::remote::{
    resolve_machine_name, ClientView, LocalIdentity, PeerId, RelayChoice, RemoteService,
    RemoteStatus,
};
use crate::settings::RemoteSettings;
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::theme;
use crate::AppState;

const ALLOW_REMOTE: SettingSpec = SettingSpec {
    id: "allow-remote",
    group: "Paired machines",
    label: "Allow remote connections",
    help: "Off means no paired Mac can connect. Pairing still works. Turns on by itself \
           when you approve your first Mac.",
    key: Some("remote.allow_connections"),
    keywords: &[
        "remote",
        "connection",
        "peer",
        "trusted",
        "control",
        "revoke",
        "multi-machine",
        "network",
    ],
};
const PAIR_NEW: SettingSpec = SettingSpec {
    id: "pair-new",
    group: "Paired machines",
    label: "Pair a new machine",
    help: "Enter the code another Mac is showing, or show this Mac's code there. Nothing is \
           trusted until it is approved. A code works once and expires after five minutes.",
    key: None,
    keywords: &[
        "pair",
        "code",
        "qr",
        "approve",
        "add machine",
        "peer",
        "tag",
        "letters",
        "colour",
        "color",
    ],
};
const MACHINE_NAME: SettingSpec = SettingSpec {
    id: "machine-name",
    group: "This Mac",
    label: "Name",
    help: "Shown to other Macs. Leave blank to use the computer name from System Settings.",
    key: Some("remote.machine_name"),
    keywords: &["machine name", "computer name", "hostname", "identity"],
};
const MACHINE_ID: SettingSpec = SettingSpec {
    id: "machine-id",
    group: "This Mac",
    label: "Machine ID",
    help: "This Mac's public key, and fixed. The secret half is in the macOS Keychain, never \
           in ~/.allele. A sandboxed Allele has an ID of its own.",
    key: None,
    keywords: &["identity", "public key", "fingerprint", "keychain"],
};
const RELAY: SettingSpec = SettingSpec {
    id: "relay-url",
    group: "Connection",
    label: "Relay server",
    help: "Used when two Macs can't reach each other directly. Leave blank for n0's public \
           relays, or enter your own iroh-relay. Traffic stays end-to-end encrypted. Takes \
           effect on the next connection.",
    key: Some("remote.relay_url"),
    keywords: &["relay", "iroh", "n0", "network"],
};

const PROJECTS_FOLDER: SettingSpec = SettingSpec {
    id: "projects-folder",
    group: "This Mac",
    label: "Folder for added projects",
    help: "Where projects that a paired Mac adds here are cloned to. The other Mac can't choose \
           the folder.",
    key: Some("remote.projects_folder"),
    keywords: &["add projects", "clone", "directory", "path"],
};

/// Every Machines row, in pane order (DEV-1513). The paired Macs themselves
/// are data, drawn between the switch and pairing a new one.
pub(super) const SETTINGS: &[SettingSpec] = &[
    ALLOW_REMOTE,
    PAIR_NEW,
    MACHINE_NAME,
    MACHINE_ID,
    PROJECTS_FOLDER,
    RELAY,
];

/// Machine id lookup, which may hit the Keychain (and its permission prompt).
enum IdStatus {
    Loading,
    Ready(String),
    Failed(String),
}

/// Position of the pairing block among the pane's direct children in
/// `render`: the header, then a waiting request or the paired machines.
/// Keep in step with `render` if a child is added above it.
const PAIRING_CHILD_INDEX: usize = 1;

pub(super) struct MachinesSection {
    name_input: Entity<TextInput>,
    relay_input: Entity<TextInput>,
    folder_input: Entity<TextInput>,
    /// Why the folder as typed was not saved, if it was not.
    folder_error: Option<&'static str>,
    /// Why the relay text was not saved, if it was not.
    relay_error: Option<String>,
    id: IdStatus,
    /// Whether `load` has run. It runs once, when the section is first shown.
    load_started: bool,
    /// What the name resolves to when the field is blank.
    computer_name: Option<String>,
    /// The app's remote service, taken on first show.
    remote: Option<RemoteService>,
    /// Its last status, refreshed while the window is open.
    status: Option<RemoteStatus>,
    /// *Add machine*'s code field.
    pub(super) code_input: Entity<TextInput>,
    /// The peer whose *Remove* was clicked once and awaits a second click.
    pub(super) confirm_remove: Option<PeerId>,
    /// The Mac whose letters and colour are being changed: one just paired,
    /// or one whose tag was clicked (DEV-2029).
    pub(super) editing_tag: Option<PeerId>,
    pub(super) tag_input: Entity<TextInput>,
    /// Why the tag as typed was not saved, if it was not.
    pub(super) tag_error: Option<TagRefused>,
    /// The pane's scroll position, so a pairing banner can open it at the
    /// approval card (DEV-1188).
    scroll: ScrollHandle,
}

/// Shown under the relay field while a relay change is taking effect (DEV-1186).
const RECONNECTING_NOTICE: &str = "Reconnecting through the new relay\u{2026}";

impl MachinesSection {
    pub(super) fn new(cx: &mut Context<SettingsWindowState>, settings: &RemoteSettings) -> Self {
        let name_input = cx.new(|cx| {
            TextInput::new(
                cx,
                settings.machine_name.clone().unwrap_or_default(),
                "Computer name",
            )
        });
        cx.subscribe(&name_input, |this, input, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                let value = input.read(cx).text().to_string();
                push(
                    crate::SettingsAction::UpdateMachineName(value),
                    &this.app,
                    cx,
                );
            }
        })
        .detach();

        let relay_input = cx.new(|cx| {
            TextInput::new(
                cx,
                settings.relay_url.clone().unwrap_or_default(),
                "n0 public relays (default)",
            )
        });
        cx.subscribe(&relay_input, |this, input, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                let value = input.read(cx).text().to_string();
                // An invalid URL is shown, never saved: saving it would leave
                // the next bind failing rather than falling back silently.
                match RelayChoice::from_setting(Some(&value)) {
                    Ok(_) => {
                        this.machines.relay_error = None;
                        push(crate::SettingsAction::UpdateRelayUrl(value), &this.app, cx);
                    }
                    Err(e) => this.machines.relay_error = Some(e.to_string()),
                }
                cx.notify();
            }
        })
        .detach();

        let folder_input = cx.new(|cx| {
            TextInput::new(
                cx,
                settings
                    .projects_folder
                    .as_ref()
                    .map(|f| f.display().to_string())
                    .unwrap_or_default(),
                format!("~/{}", RemoteSettings::DEFAULT_PROJECTS_FOLDER),
            )
        });
        cx.subscribe(&folder_input, |this, input, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                let typed = input.read(cx).text().to_string();
                this.machines.folder_error = match RemoteSettings::parse_projects_folder(&typed) {
                    Ok(folder) => {
                        let action = crate::SettingsAction::UpdateProjectsFolder(folder);
                        push(action, &this.app, cx);
                        None
                    }
                    Err(e) => Some(e),
                };
                cx.notify();
            }
        })
        .detach();

        // A saved value that no longer validates (hand-edited settings.json)
        // is flagged from the start, not only once the user edits it.
        let relay_error = RelayChoice::from_setting(settings.relay_url.as_deref())
            .err()
            .map(|e| e.to_string());

        let code_input = cx.new(|cx| TextInput::new(cx, String::new(), "Pairing code"));

        let tag_input = cx.new(|cx| TextInput::new(cx, String::new(), "AB"));
        cx.subscribe(&tag_input, |this, _, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Changed | TextInputEvent::Submitted) {
                this.save_tag(None, cx);
            }
        })
        .detach();

        Self {
            name_input,
            relay_input,
            relay_error,
            folder_input,
            folder_error: None,
            id: IdStatus::Loading,
            load_started: false,
            computer_name: None,
            remote: None,
            status: None,
            code_input,
            confirm_remove: None,
            editing_tag: None,
            tag_input,
            tag_error: None,
            scroll: ScrollHandle::new(),
        }
    }

    /// Scroll so the pairing controls (whose host card holds the Approve
    /// prompt) start at the top of the pane.
    pub(super) fn scroll_to_pairing(&self) {
        self.scroll.scroll_to_top_of_item(PAIRING_CHILD_INDEX);
    }

    /// This machine's name as peers will see it: the field, else the computer
    /// name.
    pub(super) fn machine_name(&self, cx: &App) -> String {
        let typed = self.name_input.read(cx).text().to_string();
        resolve_machine_name(Some(&typed), self.computer_name.clone())
    }

    /// Follow the remote service's status while this window is open. Polled
    /// twice a second: cheap, and it also drives the code's countdown.
    fn watch_remote(&mut self, app: &WeakEntity<AppState>, cx: &mut Context<SettingsWindowState>) {
        let Some(remote) = app.upgrade().map(|a| a.read(cx).remote.clone()) else {
            return;
        };
        self.status = Some(remote.status());
        self.remote = Some(remote);
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            let alive = this.update(cx, |this, cx| {
                let next = this.machines.remote.as_ref().map(RemoteService::status);
                if next != this.machines.status {
                    this.follow_status(next, cx);
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
    }

    /// Resolve the machine id and the computer name off the UI thread, once,
    /// when the section is first selected. Not on window open: reading the
    /// Keychain can raise a macOS permission prompt (ad-hoc signed builds
    /// re-prompt after every update), and the first read also creates the
    /// identity — neither should happen to someone changing the font size.
    pub(super) fn load(
        &mut self,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        if std::mem::replace(&mut self.load_started, true) {
            return;
        }
        self.watch_remote(app, cx);
        let Some(platform) = app.upgrade().map(|a| a.read(cx).platform.clone_arcs()) else {
            return;
        };
        let secrets = Arc::clone(&platform.secrets);
        let shell = Arc::clone(&platform.shell);
        cx.spawn(async move |this, cx| {
            let (id, computer_name) = cx
                .background_executor()
                .spawn(async move {
                    let id =
                        LocalIdentity::for_this_instance(&*secrets).map(|i| i.id().to_string());
                    (id, shell.computer_name())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.machines.id = match id {
                    Ok(id) => IdStatus::Ready(id),
                    Err(e) => {
                        tracing::warn!("machine identity unavailable: {e}");
                        IdStatus::Failed(e.to_string())
                    }
                };
                this.machines.computer_name = computer_name;
                cx.notify();
            });
        })
        .detach();
    }

    /// The letters and colour `peer` has now.
    pub(super) fn tag_of(&self, peer: PeerId) -> Option<MachineTag> {
        let peers = &self.status.as_ref()?.peers;
        peers
            .iter()
            .find(|row| row.peer.id == peer)?
            .peer
            .tag
            .clone()
    }

    /// Whether a pairing request is waiting for an answer, for the nav badge.
    pub(super) fn waiting(&self) -> bool {
        self.status.as_ref().is_some_and(|s| {
            matches!(
                s.host,
                crate::remote::pairing::HostView::AwaitingApproval { .. }
            )
        })
    }

    /// The row `id` names, built as the pane shows it. `None` for the
    /// pairing rows and the machine ID until the pane has loaded (the ID can
    /// prompt for the Keychain, so a search result does not load it).
    pub(super) fn setting(
        &self,
        id: &str,
        cx: &mut Context<SettingsWindowState>,
    ) -> Option<SettingRow> {
        let row = match id {
            id if id == ALLOW_REMOTE.id => {
                let allow = self
                    .remote
                    .as_ref()
                    .is_some_and(RemoteService::allows_connections);
                super::pairing::allow_row(&ALLOW_REMOTE, self.status.as_ref()?, allow, cx)
            }
            id if id == PAIR_NEW.id => {
                super::pairing::pair_row(&PAIR_NEW, self.status.as_ref()?, self, cx)
            }
            id if id == MACHINE_NAME.id => self.name_row(cx),
            id if id == MACHINE_ID.id => {
                if !self.load_started {
                    return None;
                }
                self.id_row()
            }
            id if id == PROJECTS_FOLDER.id => self.folder_row(cx),
            id if id == RELAY.id => self.relay_row(cx),
            _ => return None,
        };
        Some(row)
    }

    fn name_row(&self, cx: &mut Context<SettingsWindowState>) -> SettingRow {
        let typed = self.name_input.read(cx).text().to_string();
        let shown_as = resolve_machine_name(Some(&typed), self.computer_name.clone());
        let name_input = self.name_input.clone();
        SettingRow::of(&MACHINE_NAME)
            .help(format!(
                "Shown to other Macs as \u{201c}{shown_as}\u{201d}. Leave blank to use the \
                 computer name from System Settings."
            ))
            .control(
                div()
                    .w(px(180.0))
                    .flex()
                    .child(input_frame(self.name_input.clone())),
            )
            .source(Source::of(&typed.trim().is_empty(), &true, |_| {
                "computer name".to_string()
            }))
            .on_reset(cx.listener(move |this, _, _, cx| {
                name_input.update(cx, |i, cx| i.set_text_silent("", cx));
                push(
                    crate::SettingsAction::UpdateMachineName(String::new()),
                    &this.app,
                    cx,
                );
                cx.notify();
            }))
    }

    fn id_row(&self) -> SettingRow {
        let (id_text, id_color) = match &self.id {
            IdStatus::Loading => ("Loading\u{2026}".to_string(), theme().text_faint),
            IdStatus::Ready(id) => (short_id(id), theme().text_secondary),
            IdStatus::Failed(e) => (e.clone(), theme().danger),
        };
        let copy_id = match &self.id {
            IdStatus::Ready(id) => Some(id.clone()),
            _ => None,
        };
        SettingRow::of(&MACHINE_ID).control(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_family(crate::theme::FONT_MONO)
                        .text_color(id_color)
                        .child(id_text),
                )
                .children(copy_id.map(|id| {
                    super::row::button("copy-machine-id", "Copy", move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(id.clone()));
                    })
                })),
        )
    }

    fn folder_row(&self, cx: &mut Context<SettingsWindowState>) -> SettingRow {
        let typed = self.folder_input.read(cx).text().to_string();
        let input = self.folder_input.clone();
        let row = SettingRow::of(&PROJECTS_FOLDER)
            .control(
                div()
                    .w(px(180.0))
                    .flex()
                    .child(input_frame(self.folder_input.clone())),
            )
            .source(Source::of(&typed.trim().is_empty(), &true, |_| {
                format!("~/{}", RemoteSettings::DEFAULT_PROJECTS_FOLDER)
            }))
            .on_reset(cx.listener(move |this, _, _, cx| {
                input.update(cx, |i, cx| i.set_text_silent("", cx));
                this.machines.folder_error = None;
                push(
                    crate::SettingsAction::UpdateProjectsFolder(None),
                    &this.app,
                    cx,
                );
                cx.notify();
            }));
        match self.folder_error {
            Some(why) => row.body(
                div()
                    .text_size(px(11.0))
                    .text_color(theme().danger)
                    .child(why),
            ),
            None => row,
        }
    }

    fn relay_row(&self, cx: &mut Context<SettingsWindowState>) -> SettingRow {
        let relay_text = self.relay_input.read(cx).text().to_string();
        let mut relay_body = div().flex().flex_col().gap(px(2.0));
        let mut relay_has_body = false;
        if let Some(err) = &self.relay_error {
            relay_body = relay_body.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme().danger)
                    .child(err.clone()),
            );
            relay_has_body = true;
        }
        if self.status.as_ref().is_some_and(|s| s.reconnecting) {
            relay_body = relay_body.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme().text_faint)
                    .child(RECONNECTING_NOTICE),
            );
            relay_has_body = true;
        }
        let relay_input = self.relay_input.clone();
        let mut row = SettingRow::of(&RELAY)
            .control(
                div()
                    .w(px(180.0))
                    .flex()
                    .child(input_frame(self.relay_input.clone())),
            )
            .source(Source::of(&relay_text.trim().is_empty(), &true, |_| {
                "n0 relays".to_string()
            }))
            .on_reset(cx.listener(move |this, _, _, cx| {
                relay_input.update(cx, |i, cx| i.set_text_silent("", cx));
                this.machines.relay_error = None;
                push(
                    crate::SettingsAction::UpdateRelayUrl(String::new()),
                    &this.app,
                    cx,
                );
                cx.notify();
            }));
        if relay_has_body {
            row = row.body(relay_body);
        }
        row
    }

    pub(super) fn render(&self, cx: &mut Context<SettingsWindowState>) -> impl IntoElement {
        let mut pane = super::row::pane(
            "machines-pane",
            "Machines",
            "Other Macs that can see this Mac's sessions, and how this Mac appears to them.",
            super::settings_file_link(cx),
        )
        .track_scroll(&self.scroll);

        // The job first: a waiting request, then the paired Macs and pairing.
        if let Some(status) = &self.status {
            if let Some(banner) = super::pairing::approval_banner(status, cx) {
                pane = pane.child(banner);
            }
        }
        for (heading, specs) in grouped(SETTINGS) {
            let mut rows: Vec<AnyElement> = Vec::new();
            for spec in specs {
                if spec.id == PAIR_NEW.id {
                    // The paired Macs sit between the switch and pairing a new one.
                    if let Some(status) = &self.status {
                        rows.extend(super::pairing::peer_rows(status, self, cx));
                    }
                }
                rows.extend(
                    self.setting(spec.id, cx)
                        .filter(SettingRow::shown)
                        .map(IntoElement::into_any_element),
                );
            }
            if rows.is_empty() {
                continue;
            }
            pane = if heading == ALLOW_REMOTE.group {
                pane.child(group_with(
                    heading.to_uppercase(),
                    Some(
                        div()
                            .text_size(px(10.0))
                            .font_family(crate::theme::FONT_MONO)
                            .text_color(theme().text_faint)
                            .child("peers.json")
                            .into_any_element(),
                    ),
                    rows,
                ))
            } else {
                pane.child(group(heading, rows))
            };
        }
        pane
    }
}

/// The first 16 hex digits of a machine ID in groups of four, as other Macs
/// show it. Copy copies the whole ID.
fn short_id(id: &str) -> String {
    let head: Vec<char> = id.chars().take(16).collect();
    let groups: Vec<String> = head.chunks(4).map(|c| c.iter().collect()).collect();
    let mut short = groups.join(" ");
    if id.chars().count() > 16 {
        short.push('\u{2026}');
    }
    short
}

fn push(
    action: crate::SettingsAction,
    app: &WeakEntity<AppState>,
    cx: &mut Context<SettingsWindowState>,
) {
    app.update(cx, |state: &mut AppState, cx| {
        state.pending_action = Some(action.into());
        cx.notify();
    })
    .ok();
}

impl SettingsWindowState {
    /// Queue a settings action on the app and redraw. Used by the pairing UI.
    pub(super) fn push_settings(
        &mut self,
        action: crate::SettingsAction,
        cx: &mut Context<SettingsWindowState>,
    ) {
        push(action, &self.app, cx);
        // Pull the change through now rather than on the next poll.
        let status = self.machines.remote.as_ref().map(RemoteService::status);
        if status.is_some() {
            self.follow_status(status, cx);
        }
        cx.notify();
    }

    /// Take the service's latest status. When a pairing has just succeeded,
    /// ask for the new Mac's letters and colour, with the suggestion it was
    /// given filled in.
    fn follow_status(&mut self, next: Option<RemoteStatus>, cx: &mut Context<SettingsWindowState>) {
        let before = self.machines.status.as_ref().and_then(just_paired);
        let paired = next.as_ref().and_then(just_paired);
        self.machines.status = next;
        if paired != before {
            self.edit_tag(paired, cx);
        }
    }

    /// Open the tag editor for `peer`, or close it.
    pub(super) fn edit_tag(&mut self, peer: Option<PeerId>, cx: &mut Context<SettingsWindowState>) {
        let letters = peer
            .and_then(|id| self.machines.tag_of(id))
            .map_or(String::new(), |tag| tag.letters().to_string());
        self.machines
            .tag_input
            .update(cx, |input, cx| input.set_text_silent(letters, cx));
        self.machines.editing_tag = peer;
        self.machines.tag_error = None;
        cx.notify();
    }

    /// Save the tag being edited: the letters as typed, in `color` or the one
    /// it has. A tag that can't be used is explained and not saved, and the
    /// Mac keeps the one it had.
    pub(super) fn save_tag(
        &mut self,
        color: Option<TagColor>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        let Some(peer) = self.machines.editing_tag else {
            return;
        };
        let Some(current) = self.machines.tag_of(peer) else {
            return;
        };
        let letters = self.machines.tag_input.read(cx).text().to_string();
        let peers = self.machines.status.iter().flat_map(|s| &s.peers);
        let tag = MachineTag::new(&letters, color.unwrap_or(current.color())).and_then(|tag| {
            check_free(peers.map(|row| &row.peer), peer, &tag)?;
            Ok(tag)
        });
        match tag {
            Ok(tag) => {
                self.machines.tag_error = None;
                self.push_settings(crate::SettingsAction::SetPeerTag { peer, tag }, cx);
            }
            Err(refused) => self.machines.tag_error = Some(refused),
        }
        cx.notify();
    }
}

/// The Mac a pairing that is still on screen has just added.
pub(super) fn just_paired(status: &RemoteStatus) -> Option<PeerId> {
    match (&status.host, &status.client) {
        (HostView::Ended(Outcome::Paired { peer, .. }), _) => Some(*peer),
        (_, ClientView::Paired { peer, .. }) => Some(*peer),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::short_id;

    #[test]
    fn a_machine_id_shows_its_first_sixteen_digits() {
        assert_eq!(
            short_id("e41c9a0755d2b3f8aa00bb11"),
            "e41c 9a07 55d2 b3f8\u{2026}"
        );
        assert_eq!(short_id("e41c9a07"), "e41c 9a07");
    }
}
