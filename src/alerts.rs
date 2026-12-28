//! Which events make a sound or a notification (DEV-1817).
//!
//! [`respond`] is the one place that decides, for a session on this Mac
//! ([`crate::hook_events`]) and for one on a paired Mac
//! ([`crate::remote_attention`]) alike. It is asked once, when a session
//! starts waiting or finishes a turn; what the sidebar and the attention bar
//! show does not depend on it.
//!
//! A local session's settings resolve Allele → workspace → project, closest
//! first. A paired Mac's session has no workspace here, so Allele's apply.

use std::time::Duration;

use crate::app_state::{AppState, MainTab};
use crate::platform::Presence;
use crate::remote_tab::TabKey;
use crate::session::{AttentionKind, SessionStatus};
use crate::settings::{AlertLevel, AlertSettings, Settings};
use crate::workspace::resolve::Resolution;

/// A window can stay in front long after its reader has left the desk, and
/// that is when the chime matters most. So a session on screen counts as
/// being looked at only this long after the last key press or mouse move.
const LOOKING_FOR: Duration = Duration::from_secs(60);

/// What a session just did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Event {
    /// Stopped until someone answers: a permission, a question, a plan.
    NeedsAnswer,
    /// Waiting for its next prompt.
    Waiting,
    /// Finished a turn.
    ReplyReady,
}

impl Event {
    /// The event a session entering `status` is, if it is one. A wait whose
    /// reason is unknown counts as needing an answer: silence about a stuck
    /// session is the worse mistake.
    pub(crate) fn entering(status: SessionStatus, kind: Option<AttentionKind>) -> Option<Self> {
        match status {
            SessionStatus::AwaitingInput => Some(Self::waiting_for(kind)),
            SessionStatus::ResponseReady => Some(Self::ReplyReady),
            _ => None,
        }
    }

    pub(crate) fn waiting_for(kind: Option<AttentionKind>) -> Self {
        match kind {
            Some(kind) if !kind.is_blocking() => Self::Waiting,
            _ => Self::NeedsAnswer,
        }
    }
}

/// What to do about an [`Event`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Response {
    /// The sound file to play.
    pub sound: Option<String>,
    /// Post a notification.
    pub notify: bool,
}

/// What `settings` ask for when a session does `event`. `dispatched`: another
/// session started it. `looking`: the person at this Mac is looking at it.
pub(crate) fn respond(
    settings: &AlertSettings,
    event: Event,
    dispatched: bool,
    looking: bool,
) -> Response {
    let level = if dispatched {
        settings.dispatched_sessions
    } else {
        settings.own_sessions
    };
    let wanted = match level {
        AlertLevel::Everything => true,
        AlertLevel::NeedsAnswer => event == Event::NeedsAnswer,
        AlertLevel::Nothing => false,
    };
    if !wanted || (looking && settings.skip_visible_session) {
        return Response::default();
    }
    let (on, path) = match event {
        Event::NeedsAnswer | Event::Waiting => (
            settings.sound_on_awaiting_input,
            settings.awaiting_input_sound(),
        ),
        Event::ReplyReady => (
            settings.sound_on_response_ready,
            settings.response_ready_sound(),
        ),
    };
    Response {
        sound: on.then(|| path.to_string()),
        notify: settings.notifications_enabled,
    }
}

/// Whether someone has used this Mac recently enough to be looking at it.
/// Unknown counts as nobody, so the alert goes out.
fn someone_is_here(presence: &dyn Presence) -> bool {
    presence.idle_for().is_some_and(|idle| idle < LOOKING_FOR)
}

impl AppState {
    /// The alert settings for sessions of the project `project_id`.
    pub(crate) fn alert_settings_for(&self, project_id: &str) -> AlertSettings {
        let Some(open) = &self.workspace else {
            return AlertSettings::from_settings(&self.user_settings);
        };
        let mut layers = Resolution::new(&self.user_settings).with_workspace(&open.workspace);
        let entry = open
            .workspace
            .projects
            .iter()
            .find(|e| e.id.as_deref() == Some(project_id));
        if let Some(entry) = entry {
            layers = layers.with_entry(entry);
        }
        let settings: Settings = layers.settings();
        AlertSettings::from_settings(&settings)
    }

    /// Whether the person at this Mac is looking at local session `id`: it is
    /// what this window shows, the window is in front, and the keyboard or
    /// mouse was used just now.
    pub(crate) fn is_looking_at(&self, id: &str) -> bool {
        self.window_focused
            && self.remote_tabs.shown().is_none()
            && matches!(self.main_tab, MainTab::Claude | MainTab::Session)
            && self.active_session().is_some_and(|s| s.id == id)
            && someone_is_here(&*self.platform.presence)
    }

    /// [`Self::is_looking_at`], for a session on a paired Mac.
    pub(crate) fn is_looking_at_remote(&self, key: &TabKey) -> bool {
        self.window_focused
            && self.remote_tabs.shown_key() == Some(key)
            && someone_is_here(&*self.platform.presence)
    }
}

#[cfg(test)]
#[path = "alerts_tests.rs"]
mod tests;

// trial: a changed source file
