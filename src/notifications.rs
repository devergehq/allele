//! What Allele's macOS notifications say, and what clicking one does
//! (DEV-1191).
//!
//! Four things post one: a local session ([`crate::hook_events`]), a session
//! on a paired Mac ([`crate::remote_attention`]) a pairing request
//! ([`crate::pairing_alert`]) and a frozen Mac ([`crate::freeze`]). All read the same way:
//!
//! ```text
//! fix-login-redirect            title: the session
//! Lighthouse                    subtitle: its project (and Mac, if remote)
//! Needs permission for Bash: Run the tests
//! ```
//!
//! Each carries a [`Target`], which comes back when it is clicked, possibly
//! after the window it was about has closed or Allele has been relaunched.

use std::path::PathBuf;

use gpui::App;
use serde::{Deserialize, Serialize};

use crate::app_state::AppState;
use crate::open_windows;
use crate::platform::{Notification, Notifier};
use crate::remote::PeerId;
use crate::remote_attention::display_text;
use crate::remote_tab::RemoteTabAction;
use crate::session::{AttentionContext, AttentionKind};

/// What a notification is about, and so what clicking it opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Target {
    /// A session on this Mac.
    Session {
        /// Its Allele id, which `/clear` does not change.
        id: String,
        /// The workspace holding it, to open if its window has closed. `None`
        /// for the all-projects window.
        workspace: Option<PathBuf>,
    },
    /// A session on a paired Mac.
    Remote { peer: PeerId, session_id: String },
    /// The pairing approval card in Settings.
    Pairing,
    /// The Mac itself stands still (DEV-2077). Its banner is in every window.
    Freeze,
}

/// One notification, ready to post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Notice {
    pub title: String,
    pub subtitle: String,
    pub body: String,
    pub target: Target,
}

impl Notice {
    /// About a session: its name, then where it lives, then what it wants.
    pub(crate) fn session(label: &str, place: &str, body: String, target: Target) -> Self {
        Self {
            title: display_text(label),
            subtitle: display_text(place),
            body,
            target,
        }
    }

    pub(crate) fn post(self, notifier: &dyn Notifier) {
        let thread = match &self.target {
            Target::Session { id, .. } => id.clone(),
            Target::Remote { peer, session_id } => format!("{peer}-{session_id}"),
            Target::Pairing => "pairing".to_string(),
            Target::Freeze => "freeze".to_string(),
        };
        let target = match serde_json::to_string(&self.target) {
            Ok(target) => target,
            Err(e) => {
                tracing::warn!("notification not posted, its target would not encode: {e}");
                return;
            }
        };
        notifier.post(Notification {
            title: self.title,
            subtitle: self.subtitle,
            body: self.body,
            thread,
            target,
        });
    }
}

/// The body for a finished turn.
pub(crate) const REPLY_READY: &str = "Reply ready";

/// The body for a session that has started waiting: what it waits for, and
/// for a permission what it wants to do.
pub(crate) fn waiting_body(ctx: &AttentionContext) -> String {
    let detail = ctx.tool_input_summary.as_deref().map(display_text);
    let tool = ctx.tool_name.as_deref();
    match ctx.kind {
        AttentionKind::Permission => match (tool, detail) {
            (Some(tool), Some(detail)) => {
                format!("Needs permission for {}: {detail}", tool_label(tool))
            }
            (Some(tool), None) => format!("Needs permission to use {}", tool_label(tool)),
            (None, _) => waiting_body_for(ctx.kind).to_string(),
        },
        AttentionKind::Question if tool == Some("ExitPlanMode") => {
            "Has a plan for you to review".to_string()
        }
        AttentionKind::Question => waiting_body_for(ctx.kind).to_string(),
        AttentionKind::Idle => ctx
            .informative_message()
            .map(display_text)
            .unwrap_or_else(|| waiting_body_for(ctx.kind).to_string()),
    }
}

/// The body when only the kind of wait is known, as for a paired Mac.
pub(crate) fn waiting_body_for(kind: AttentionKind) -> &'static str {
    match kind {
        AttentionKind::Permission => "Needs your permission",
        AttentionKind::Question => "Has a question for you",
        AttentionKind::Idle => "Waiting for your next prompt",
    }
}

/// `mcp__linear__create_issue` reads as `create_issue`.
fn tool_label(tool: &str) -> String {
    let short = tool
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .map_or(tool, |(_server, name)| name);
    display_text(short)
}

/// Listen for clicks. Called once at launch, before the launch callback
/// returns: when a click is what started Allele, macOS delivers it straight
/// after.
pub(crate) fn start(cx: &mut App, enabled: bool) {
    let notifier = crate::platform::global().notifier.clone();
    let (tx, rx) = flume::unbounded::<String>();
    notifier.start(Box::new(move |target| {
        let _ = tx.send(target);
    }));
    // Ask now, while someone is at the Mac, not when the first session
    // finishes and nobody may be.
    if enabled {
        notifier.request_permission();
    }
    cx.spawn(async move |cx| {
        while let Ok(raw) = rx.recv_async().await {
            match serde_json::from_str::<Target>(&raw) {
                Ok(target) => cx.update(|cx| open(cx, target)),
                Err(e) => tracing::warn!("clicked notification not understood: {e}"),
            }
        }
    })
    .detach();
}

/// Open what a clicked notification is about.
pub(crate) fn open(cx: &mut App, target: Target) {
    match target {
        Target::Session { id, workspace } => open_session(cx, &id, workspace),
        Target::Remote { peer, session_id } => open_remote(cx, peer, session_id),
        Target::Pairing => cx.dispatch_action(&crate::pairing_alert::OpenPairingApproval),
        Target::Freeze => {}
    }
    cx.activate(true);
}

fn open_session(cx: &mut App, id: &str, workspace: Option<PathBuf>) {
    if show_in_owner(cx, id) {
        return;
    }
    // No open window has it: its workspace was closed, or Allele quit.
    let opened = match &workspace {
        Some(file) => crate::startup::window::open_workspace(cx, file),
        None => crate::startup::window::open_legacy(cx),
    };
    match opened {
        Ok(_) => {
            crate::welcome::give_way(cx);
            if !show_in_owner(cx, id) {
                say(cx, "That session is no longer in Allele.".to_string());
            }
        }
        Err(e) => say(
            cx,
            format!("Could not open that session\u{2019}s workspace: {e}"),
        ),
    }
}

/// Select the session in the window that holds it, and bring that window
/// forward. False if no open window holds it.
fn show_in_owner(cx: &mut App, id: &str) -> bool {
    let Some(handle) = open_windows::owner_window(cx, id) else {
        return false;
    };
    handle
        .update(cx, |state, window, cx| {
            let shown = state.show_session(id, cx);
            if shown {
                window.activate_window();
            }
            shown
        })
        .unwrap_or(false)
}

fn open_remote(cx: &mut App, peer: PeerId, session_id: String) {
    let Some(handle) = open_windows::handles(cx).into_iter().next() else {
        crate::welcome::show(cx);
        return;
    };
    let _ = handle.update(cx, |state, window, cx| {
        // Unpaired since it was posted: there is nothing to attach to.
        if crate::remote_attention::trusted_host_name(&state.remote, peer).is_some() {
            state.pending_action = Some(RemoteTabAction::Open { peer, session_id }.into());
        } else {
            state.sync_notice = Some("That Mac is no longer paired with this one.".to_string());
        }
        window.activate_window();
        cx.notify();
    });
}

/// Say why a click opened nothing, in the front window's notice banner.
fn say(cx: &mut App, message: String) {
    tracing::warn!("notification click: {message}");
    match open_windows::handles(cx).into_iter().next() {
        Some(handle) => {
            let _ = handle.update(cx, |state: &mut AppState, window, cx| {
                state.sync_notice = Some(message);
                window.activate_window();
                cx.notify();
            });
        }
        None => crate::welcome::show(cx),
    }
}

#[cfg(test)]
#[path = "notifications_tests.rs"]
mod tests;
