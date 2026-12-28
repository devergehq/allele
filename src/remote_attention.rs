//! Remote attention (DEV-1164): sessions on a paired Mac that are waiting for
//! the user show up in this Mac's attention bar, and a session starting to
//! wait raises one local notification.
//!
//! Two inputs, both from [`crate::remote::follow::HostFeeds`]:
//!
//! - **Rows** are read from the feeds' current state at render time, so a row
//!   leaves the bar the moment its session stops waiting. A redraw is driven
//!   by the feeds' change tick, not the render tick (that one stops while the
//!   display sleeps, and a remote host does not).
//! - **Notifications** come only from live transitions
//!   (`subscribe_transitions`). A reconnect snapshot is never broadcast there,
//!   and `SnapshotOutcome::missed` is deliberately not read: a session that
//!   started waiting while we were away is shown, not announced.
//!
//! Everything a remote host sends — machine name, session label, project
//! name — is chosen by the other machine. It is stripped of control and
//! format characters before display. A notification is handed to macOS as
//! plain strings, so there is nothing for them to escape from.

use tokio::sync::broadcast::error::RecvError;

use crate::alerts::{self, Event};
use crate::app_state::AppState;
use crate::hooks;
use crate::notifications::{waiting_body_for, Notice, Target};
use crate::remote::follow::HostTransition;
use crate::remote::peers::is_format_char;
use crate::remote::PeerId;
use crate::remote_tab::TabKey;
use crate::session::AttentionKind;
use crate::settings::AlertSettings;
use crate::status_feed::client::Reachability;
use crate::status_feed::model::FeedAttention;
use crate::status_feed::{RemoteHostState, SessionEntry};

/// Separator between the host's name and the session label, as in
/// `Desk · fix-dispatch`.
const HOST_SEP: &str = " · ";

/// Longest remote string shown, in characters. A label is a sidebar name; a
/// host that sends a page of text gets it cut, not a wall of notification.
const MAX_DISPLAY_CHARS: usize = 80;

/// One remote session waiting for the user, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemoteRow {
    /// Unique across hosts: the peer and the host's session id.
    pub key: String,
    /// The host and its session id: what a click opens (DEV-1167).
    pub peer: PeerId,
    pub session_id: String,
    /// `Host · label`.
    pub label: String,
    pub kind: AttentionKind,
    /// The secondary text: the project, and whether the host is reachable.
    pub detail: String,
}

/// What a remote transition should do here.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Effects {
    /// Play this sound file.
    pub sound: Option<String>,
    /// Show this notification.
    pub notice: Option<Notice>,
}

/// `raw` made safe to draw: control and format characters (newlines, bidi
/// overrides, zero-width spaces) removed, whitespace runs collapsed, length
/// capped.
pub(crate) fn display_text(raw: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    let mut count = 0;
    for c in raw.chars() {
        if c.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if c.is_control() || is_format_char(c) {
            continue;
        }
        // The cap counts the space this character brings with it.
        if count + usize::from(pending_space) >= MAX_DISPLAY_CHARS {
            out.push('…');
            break;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
            count += 1;
        }
        out.push(c);
        count += 1;
    }
    out
}

fn kind_of(attention: Option<FeedAttention>) -> AttentionKind {
    match attention {
        Some(FeedAttention::Question) => AttentionKind::Question,
        Some(FeedAttention::Idle) => AttentionKind::Idle,
        // `None` reads as blocking, as it does for local sessions: under-warning
        // about a stuck agent is the worse error.
        Some(FeedAttention::Permission) | None => AttentionKind::Permission,
    }
}

fn labelled(host: &str, entry: &SessionEntry) -> String {
    format!(
        "{}{HOST_SEP}{}",
        display_text(host),
        display_text(&entry.label)
    )
}

/// Rows for every remote session awaiting input. Hosts are ordered by name
/// so rows don't jump around between renders; sessions keep host order.
/// `host_name` resolves a peer to the name shown; a peer it returns `None`
/// for (no longer trusted) is left out.
pub(crate) fn rows(
    mut hosts: Vec<(PeerId, RemoteHostState)>,
    host_name: impl Fn(PeerId) -> Option<String>,
) -> Vec<RemoteRow> {
    let mut named: Vec<(String, PeerId, RemoteHostState)> = hosts
        .drain(..)
        .filter_map(|(peer, state)| Some((host_name(peer)?, peer, state)))
        .collect();
    named.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut out = Vec::new();
    for (name, peer, state) in &named {
        let reachable = !matches!(state.reachability(), Reachability::Unreachable { .. });
        for entry in state.awaiting_input() {
            let project = display_text(&entry.project_name);
            // An unreachable host's sessions are its last-known state. Say so
            // rather than present a stale "blocked" as current.
            let detail = if reachable {
                project
            } else {
                format!("{project} · last known, {} unreachable", display_text(name))
            };
            out.push(RemoteRow {
                key: format!("{peer}-{}", entry.id),
                peer: *peer,
                session_id: entry.id.clone(),
                label: labelled(name, entry),
                kind: kind_of(entry.attention),
                detail,
            });
        }
    }
    out
}

/// What to do about one live transition. Only a session *entering*
/// `AwaitingInput` does anything, and then only what the local settings allow.
/// `entry` is the session as the feed now holds it (for its label, project and
/// who started it), and `looking` whether its tab is being looked at; a transition for a session we can no longer see does nothing.
pub(crate) fn decide(
    t: &HostTransition,
    host: &str,
    entry: Option<&SessionEntry>,
    settings: &AlertSettings,
    looking: bool,
) -> Effects {
    if !t.transition.enters_awaiting_input() {
        return Effects::default();
    }
    let Some(entry) = entry else {
        return Effects::default();
    };
    let kind = kind_of(entry.attention);
    let response = alerts::respond(
        settings,
        Event::waiting_for(Some(kind)),
        entry.dispatched,
        looking,
    );
    let notice = response.notify.then(|| {
        Notice::session(
            &entry.label,
            &format!(
                "{}{HOST_SEP}{}",
                display_text(host),
                display_text(&entry.project_name)
            ),
            waiting_body_for(kind).to_string(),
            Target::Remote {
                peer: t.peer,
                session_id: entry.id.clone(),
            },
        )
    });
    Effects {
        sound: response.sound,
        notice,
    }
}

/// The name shown for a host, or `None` if it is no longer trusted. A peer
/// that was just unpaired can still have a transition queued, or a feed not
/// yet forgotten; neither may reach the screen.
pub(crate) fn trusted_host_name(
    remote: &crate::remote::RemoteService,
    peer: PeerId,
) -> Option<String> {
    let name = display_text(&remote.peer_name(peer)?);
    Some(if name.is_empty() { peer.short() } else { name })
}

impl AppState {
    /// Every remote session awaiting input, for the attention bar.
    pub(crate) fn remote_attention_rows(&self) -> Vec<RemoteRow> {
        rows(self.remote.hosts().all(), |peer| {
            trusted_host_name(&self.remote, peer)
        })
    }

    /// Act on one live remote transition: chime and notify, as a local
    /// session entering `AwaitingInput` would.
    fn on_remote_transition(&self, t: &HostTransition) {
        let Some(host) = trusted_host_name(&self.remote, t.peer) else {
            return; // unpaired since this was queued
        };
        let state = self.remote.hosts().get(t.peer);
        let entry = state.as_ref().and_then(|s| s.session(&t.transition.id));
        let looking = self.is_looking_at_remote(&TabKey {
            peer: t.peer,
            session_id: t.transition.id.clone(),
        });
        // No workspace here holds it, so Allele's own settings apply.
        let settings = AlertSettings::from_settings(&self.user_settings);
        let effects = decide(t, &host, entry, &settings, looking);
        if let Some(sound) = &effects.sound {
            hooks::play_sound(sound);
        }
        if let Some(notice) = effects.notice {
            notice.post(&*self.platform.notifier);
        }
    }
}

/// Start the two remote-attention tasks. Called once, at launch, at `App`
/// scope: a paired Mac's session is announced once however many workspace
/// windows are open, by the most recent one, and every window redraws
/// (DEV-1506).
pub(crate) fn spawn(cx: &mut gpui::App) {
    // Notifications: live transitions only.
    cx.spawn(async move |cx| {
        let remote = cx.update(|cx| crate::app_services::get(cx).remote.clone());
        let mut transitions = remote.hosts().subscribe_transitions();
        loop {
            let t = match transitions.recv().await {
                Ok(t) => t,
                Err(RecvError::Lagged(n)) => {
                    // The state is intact in HostFeeds; only these
                    // announcements are lost.
                    tracing::warn!("remote attention: skipped {n} transition(s)");
                    continue;
                }
                Err(RecvError::Closed) => break,
            };
            // With no window open, nobody is told: the welcome window shows no
            // sessions.
            if let Some(lead) = cx.update(crate::open_windows::lead) {
                let _ = lead.update(cx, |this: &mut AppState, _cx| this.on_remote_transition(&t));
            }
        }
    })
    .detach();

    // Redraw: the attention bar reads the feeds at render time, so any change
    // to any host only needs a frame.
    cx.spawn(async move |cx| {
        let remote = cx.update(|cx| crate::app_services::get(cx).remote.clone());
        let mut changes = remote.hosts().subscribe_changes();
        while changes.changed().await.is_ok() {
            for window in cx.update(crate::open_windows::states) {
                let _ = window.update(cx, |_: &mut AppState, cx| cx.notify());
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status_feed::model::{FeedStatus, StatusSnapshot};
    use crate::status_feed::Transition;
    use std::time::SystemTime;

    fn peer() -> PeerId {
        crate::remote::LocalIdentity::ephemeral().id()
    }

    fn entry(id: &str, label: &str, status: FeedStatus) -> SessionEntry {
        SessionEntry {
            id: id.into(),
            label: label.into(),
            project_id: "p1".into(),
            project_name: "allele".into(),
            git_remote: None,
            group: None,
            status,
            attention: (status == FeedStatus::AwaitingInput).then_some(FeedAttention::Permission),
            dispatched: false,
            last_activity_ms: 1,
        }
    }

    fn host(sessions: Vec<SessionEntry>) -> RemoteHostState {
        let mut h = RemoteHostState::new();
        h.apply_snapshot(StatusSnapshot { seq: 0, sessions }, SystemTime::now());
        h
    }

    fn into_waiting(p: PeerId, id: &str, from: Option<FeedStatus>) -> HostTransition {
        HostTransition {
            peer: p,
            transition: Transition {
                id: id.into(),
                from,
                to: FeedStatus::AwaitingInput,
            },
        }
    }

    fn all_on() -> AlertSettings {
        AlertSettings {
            notifications_enabled: true,
            ..AlertSettings::default()
        }
    }

    #[test]
    fn a_waiting_remote_session_is_a_row_labelled_with_its_host() {
        let rows = rows(
            vec![(
                peer(),
                host(vec![
                    entry("a", "fix-dispatch", FeedStatus::AwaitingInput),
                    entry("b", "busy", FeedStatus::Running),
                ]),
            )],
            |_| Some("Desktop".into()),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Desktop · fix-dispatch");
        assert_eq!(rows[0].kind, AttentionKind::Permission);
        assert_eq!(rows[0].detail, "allele");
    }

    #[test]
    fn a_session_that_stops_waiting_leaves_the_rows() {
        let mut h = host(vec![entry("a", "one", FeedStatus::AwaitingInput)]);
        assert_eq!(
            rows(vec![(peer(), h.clone())], |_| Some("D".into())).len(),
            1
        );
        h.apply_delta(
            crate::status_feed::StatusDelta {
                seq: 1,
                change: crate::status_feed::StatusChange::StatusChanged {
                    id: "a".into(),
                    status: FeedStatus::Running,
                    attention: None,
                    last_activity_ms: 2,
                },
            },
            SystemTime::now(),
        );
        assert!(rows(vec![(peer(), h)], |_| Some("D".into())).is_empty());
    }

    #[test]
    fn rows_from_an_unreachable_host_say_they_are_last_known() {
        let mut h = host(vec![entry("a", "one", FeedStatus::AwaitingInput)]);
        h.connection_lost(SystemTime::now());
        let rows = rows(vec![(peer(), h)], |_| Some("Desk".into()));
        assert_eq!(rows[0].detail, "allele · last known, Desk unreachable");
    }

    #[test]
    fn rows_are_ordered_by_host_name_and_keyed_per_host() {
        let (zed, alpha) = (peer(), peer());
        let rows = rows(
            vec![
                (
                    alpha,
                    host(vec![entry("a", "z", FeedStatus::AwaitingInput)]),
                ),
                (zed, host(vec![entry("a", "y", FeedStatus::AwaitingInput)])),
            ],
            |p| {
                if p == zed {
                    Some("Zed".into())
                } else {
                    Some("Alpha".into())
                }
            },
        );
        assert_eq!(rows[0].label, "Alpha · z");
        assert_eq!(rows[1].label, "Zed · y");
        assert_ne!(rows[0].key, rows[1].key, "same session id, different hosts");
    }

    #[test]
    fn an_untrusted_hosts_sessions_are_not_rows() {
        let rows = rows(
            vec![(
                peer(),
                host(vec![entry("a", "x", FeedStatus::AwaitingInput)]),
            )],
            |_| None,
        );
        assert!(rows.is_empty());
    }

    #[test]
    fn entering_awaiting_input_notifies_once_with_the_host_name() {
        let e = entry("a", "fix-dispatch", FeedStatus::AwaitingInput);
        let fx = decide(
            &into_waiting(peer(), "a", Some(FeedStatus::Running)),
            "Desktop",
            Some(&e),
            &all_on(),
            false,
        );
        assert!(fx.sound.is_some());
        let notice = fx.notice.expect("a notice");
        assert_eq!(notice.title, "fix-dispatch");
        assert_eq!(notice.subtitle, "Desktop · allele");
        assert_eq!(notice.body, "Needs your permission");
    }

    #[test]
    fn a_new_session_that_arrives_waiting_notifies() {
        let e = entry("a", "new", FeedStatus::AwaitingInput);
        let fx = decide(
            &into_waiting(peer(), "a", None),
            "D",
            Some(&e),
            &all_on(),
            false,
        );
        assert!(fx.notice.is_some());
    }

    #[test]
    fn staying_in_awaiting_input_does_not_notify_again() {
        let e = entry("a", "one", FeedStatus::AwaitingInput);
        let fx = decide(
            &into_waiting(peer(), "a", Some(FeedStatus::AwaitingInput)),
            "D",
            Some(&e),
            &all_on(),
            false,
        );
        assert_eq!(fx, Effects::default());
    }

    #[test]
    fn leaving_awaiting_input_does_not_notify() {
        let e = entry("a", "one", FeedStatus::Running);
        let t = HostTransition {
            peer: peer(),
            transition: Transition {
                id: "a".into(),
                from: Some(FeedStatus::AwaitingInput),
                to: FeedStatus::Running,
            },
        };
        assert_eq!(
            decide(&t, "D", Some(&e), &all_on(), false),
            Effects::default()
        );
    }

    #[test]
    fn local_settings_gate_remote_notifications() {
        let e = entry("a", "one", FeedStatus::AwaitingInput);
        let t = into_waiting(peer(), "a", Some(FeedStatus::Idle));

        let quiet = decide(
            &t,
            "D",
            Some(&e),
            &AlertSettings {
                notifications_enabled: false,
                ..all_on()
            },
            false,
        );
        assert!(quiet.notice.is_none(), "notifications off → no banner");
        assert!(quiet.sound.is_some(), "the sound has its own switch");

        let silent = decide(
            &t,
            "D",
            Some(&e),
            &AlertSettings {
                sound_on_awaiting_input: false,
                ..all_on()
            },
            false,
        );
        assert!(silent.notice.is_some());
        assert!(silent.sound.is_none(), "sound off → no chime");
    }

    #[test]
    fn a_session_dispatched_on_the_other_mac_is_heard_only_when_stuck() {
        let mut e = entry("a", "worker", FeedStatus::AwaitingInput);
        e.dispatched = true;
        let t = into_waiting(peer(), "a", Some(FeedStatus::Running));
        assert!(decide(&t, "D", Some(&e), &all_on(), false).notice.is_some());
        e.attention = Some(FeedAttention::Idle);
        assert_eq!(
            decide(&t, "D", Some(&e), &all_on(), false),
            Effects::default()
        );
        e.dispatched = false;
        assert!(decide(&t, "D", Some(&e), &all_on(), false).notice.is_some());
    }

    /// A Mac on an older Allele leaves the field out.
    #[test]
    fn an_older_host_reads_as_started_by_a_person() {
        let mut json = serde_json::to_value(entry("a", "x", FeedStatus::Idle)).unwrap();
        json.as_object_mut().unwrap().remove("dispatched");
        let e: SessionEntry = serde_json::from_value(json).expect("still reads");
        assert!(!e.dispatched);
    }

    #[test]
    fn a_transition_for_an_unknown_session_does_nothing() {
        let t = into_waiting(peer(), "gone", Some(FeedStatus::Running));
        assert_eq!(decide(&t, "D", None, &all_on(), false), Effects::default());
    }

    #[test]
    fn display_text_strips_line_breaks_and_bidi_overrides() {
        assert_eq!(display_text("a\nb\u{202E}c\u{200B}d"), "a bcd");
        assert_eq!(display_text("  x \t y  "), "x y");
        assert_eq!(
            display_text(&"x".repeat(200)).chars().count(),
            MAX_DISPLAY_CHARS + 1
        );
        // A space just before the cap counts against it too.
        let spaced = format!("{} {}", "x".repeat(MAX_DISPLAY_CHARS - 1), "y".repeat(10));
        let cut = display_text(&spaced);
        assert!(cut.ends_with('…'), "{cut}");
        assert!(cut.chars().count() <= MAX_DISPLAY_CHARS + 1, "{cut}");
    }

    #[test]
    fn a_clicked_remote_notification_names_the_session_on_its_mac() {
        let p = peer();
        let e = entry("a", "fix-dispatch", FeedStatus::AwaitingInput);
        let fx = decide(
            &into_waiting(p, "a", Some(FeedStatus::Running)),
            "Desktop",
            Some(&e),
            &all_on(),
            false,
        );
        assert_eq!(
            fx.notice.expect("a notice").target,
            Target::Remote {
                peer: p,
                session_id: "a".into()
            }
        );
    }

    #[test]
    fn a_remote_session_with_nothing_to_do_is_not_called_blocked() {
        let mut e = entry("a", "one", FeedStatus::AwaitingInput);
        e.attention = Some(FeedAttention::Idle);
        let fx = decide(
            &into_waiting(peer(), "a", None),
            "D",
            Some(&e),
            &all_on(),
            false,
        );
        assert_eq!(
            fx.notice.expect("a notice").body,
            "Waiting for your next prompt"
        );
    }
}
