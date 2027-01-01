//! The host's half of a paired Mac's conversation view (DEV-1272).
//!
//! A conversation stream (`remote::conversation`) runs on the remote
//! runtime and asks the foreground thread two things through the dispatch
//! drain: what a session looks like now ([`AppState::remote_conversation_look`])
//! and to answer one of its permission prompts
//! ([`AppState::answer_remote_permission`]).
//!
//! Both read the same state the host's own UI does. The facts are
//! [`AppState::catch_up_facts_for`]'s, the ones the strip, the sidebar row
//! and the pop-over draw; Allow and Deny go through
//! [`AppState::answer_permission`], the one answering path. Nothing here
//! gathers facts a second way.
//!
//! "Since you looked" stays the host's own record: a paired Mac watching
//! does not move it (decided 3 Dec 2026; see [`counts_as_looking`]).

use std::time::{Duration, Instant};

use gpui::Context;

use crate::actions::SessionCursor;
use crate::app_state::AppState;
use crate::catch_up::facts::WantsNow;
use crate::remote::conversation::{AnswerOutcome, ConversationStatus, SessionLook};
use crate::session::{Session, SessionStatus};

/// How long a watched session's prompt line and change summary may go
/// without a refresh while nothing about it changes. Each refresh reads the
/// transcript tail and snapshots the work tree, so not every look.
const REFRESH_AFTER: Duration = Duration::from_secs(15);

/// Whether a paired Mac watching a session counts as you looking at it, for
/// "since you looked". `false`: the host's record is the one that exists,
/// and watching from the other Mac leaves it alone (DEV-1272, decided 3 Dec
/// 2026). Kept as one named switch so the decision is easy to reverse.
pub(crate) const fn counts_as_looking() -> bool {
    false
}

/// When a watched session's facts were last refreshed, and what it was
/// doing then.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Refreshed {
    at: Instant,
    status: SessionStatus,
    turn: u64,
}

/// Whether a watched session's prompt line and change summary are due a
/// refresh: never done, the session moved on, or it has been a while.
pub(crate) fn refresh_due(last: Option<Refreshed>, session: &Session, now: Instant) -> bool {
    match last {
        None => true,
        Some(r) => {
            r.status != session.status
                || r.turn != session.turn
                || now.duration_since(r.at) >= REFRESH_AFTER
        }
    }
}

/// The id of the permission prompt `session` is waiting on, if it is.
pub(crate) fn waiting_prompt(session: &Session) -> Option<u64> {
    session.permission_prompt().map(|c| c.prompt_id)
}

/// Whether a click naming `prompt_id` may be answered now: the session is
/// still waiting on exactly that permission prompt.
pub(crate) fn check_answer(session: &Session, prompt_id: u64) -> Result<(), AnswerOutcome> {
    match waiting_prompt(session) {
        Some(id) if id == prompt_id => Ok(()),
        _ => Err(AnswerOutcome::Stale),
    }
}

impl AppState {
    pub(crate) fn find_session(&self, session_id: &str) -> Option<(SessionCursor, &Session)> {
        self.projects.iter().enumerate().find_map(|(p, project)| {
            project
                .sessions
                .iter()
                .enumerate()
                .find(|(_, s)| s.id == session_id)
                .map(|(s, session)| {
                    (
                        SessionCursor {
                            project_idx: p,
                            session_idx: s,
                        },
                        session,
                    )
                })
        })
    }

    /// Which agent's transcript format a session writes (DEV-32). Claude
    /// when it has no recorded agent.
    pub(crate) fn agent_kind_of(&self, session: &Session) -> crate::settings::AgentKind {
        session
            .agent_id
            .as_ref()
            .and_then(|id| self.user_settings.agents.iter().find(|a| &a.id == id))
            .map(|a| a.kind)
            .unwrap_or(crate::settings::AgentKind::Claude)
    }

    /// Where Claude Code writes the session's transcript.
    pub(crate) fn transcript_of(&self, session_id: &str) -> Option<std::path::PathBuf> {
        let (cursor, session) = self.find_session(session_id)?;
        let project = self.projects.get(cursor.project_idx)?;
        let cwd = session.clone_path.as_ref().unwrap_or(&project.source_path);
        crate::transcript::expected_session_jsonl(cwd, session.claude_session_id())
    }

    /// What a paired Mac's conversation view needs about `session_id` now:
    /// where its transcript is, which format, and the catch-up facts.
    pub(crate) fn remote_conversation_look(
        &mut self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<SessionLook> {
        let now = Instant::now();
        let (cursor, session) = self.find_session(session_id)?;
        let transcript = self.transcript_of(session_id);
        let agent = self.agent_kind_of(session);
        let mut facts = self.catch_up_facts_for(session);
        // The strip's away time is the host's arrival at the session, which
        // means nothing to the other Mac.
        facts.away_secs = None;
        let prompt_id = match facts.wants {
            WantsNow::Permission { .. } => waiting_prompt(session),
            _ => None,
        };
        let due = refresh_due(
            self.catch_up.remote_refreshed.get(session_id).copied(),
            session,
            now,
        );
        let refreshed = Refreshed {
            at: now,
            status: session.status,
            turn: session.turn,
        };
        if counts_as_looking() {
            if let Some(s) = self
                .projects
                .get_mut(cursor.project_idx)
                .and_then(|p| p.sessions.get_mut(cursor.session_idx))
            {
                s.viewed.at = Some(std::time::SystemTime::now());
            }
        }
        if due {
            self.catch_up
                .remote_refreshed
                .insert(session_id.to_string(), refreshed);
            self.refresh_catch_up(session_id.to_string(), cx);
        }
        Some(SessionLook {
            transcript,
            root: self.session_workspace_root(session_id),
            agent,
            status: ConversationStatus { facts, prompt_id },
        })
    }

    /// A paired Mac's Allow once or Deny for prompt `prompt_id` (DEV-1272).
    /// The control grant was checked on the stream; this checks the session
    /// is still waiting on that prompt, then answers through the one shared
    /// path. An out-of-date click types nothing.
    pub(crate) fn answer_remote_permission(
        &mut self,
        session_id: &str,
        prompt_id: u64,
        allow: bool,
        cx: &mut Context<Self>,
    ) -> AnswerOutcome {
        let Some((cursor, session)) = self.find_session(session_id) else {
            return AnswerOutcome::Gone;
        };
        if let Err(outcome) = check_answer(session, prompt_id) {
            return outcome;
        }
        self.answer_permission(cursor, allow, cx);
        AnswerOutcome::Answered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::AttentionContext;
    use crate::session::AttentionKind;
    use std::time::SystemTime;

    fn session(status: SessionStatus, kind: Option<AttentionKind>, prompt_id: u64) -> Session {
        let now = SystemTime::now();
        let mut s = Session::suspended_from_persisted(
            "s".into(),
            "s".into(),
            now,
            now,
            Duration::ZERO,
            None,
            crate::session::Orchestration::Full,
        );
        s.status = status;
        s.attention_context = kind.map(|kind| AttentionContext {
            kind,
            tool_name: Some("Bash".into()),
            tool_input_summary: None,
            message: None,
            request: None,
            menu: None,
            prompt_id,
        });
        s
    }

    #[test]
    fn the_prompt_it_is_waiting_on_can_be_answered() {
        let s = session(
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Permission),
            7,
        );
        assert_eq!(check_answer(&s, 7), Ok(()));
    }

    #[test]
    fn a_click_on_an_earlier_prompt_is_refused() {
        let s = session(
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Permission),
            8,
        );
        assert_eq!(check_answer(&s, 7), Err(AnswerOutcome::Stale));
    }

    #[test]
    fn a_click_after_the_prompt_was_answered_is_refused() {
        let s = session(SessionStatus::Running, None, 7);
        assert_eq!(check_answer(&s, 7), Err(AnswerOutcome::Stale));
    }

    #[test]
    fn a_menu_is_never_answered_with_allow() {
        // Claude's own menu takes Enter as "pick the highlighted option": an
        // Allow must never land on it, whatever id it names.
        let s = session(
            SessionStatus::AwaitingInput,
            Some(AttentionKind::Question),
            7,
        );
        assert_eq!(waiting_prompt(&s), None);
        assert_eq!(check_answer(&s, 7), Err(AnswerOutcome::Stale));
    }

    #[test]
    fn the_idle_nudge_is_not_a_prompt() {
        let s = session(SessionStatus::AwaitingInput, Some(AttentionKind::Idle), 7);
        assert_eq!(check_answer(&s, 7), Err(AnswerOutcome::Stale));
    }

    #[test]
    fn prompt_ids_are_never_reused() {
        let a = crate::session::next_prompt_id();
        let b = crate::session::next_prompt_id();
        assert_ne!(a, b);
        assert!(b > a);
    }

    #[test]
    fn refresh_runs_first_time_on_change_and_after_a_while() {
        let s = session(SessionStatus::Running, None, 0);
        let now = Instant::now();
        assert!(refresh_due(None, &s, now));
        let r = Refreshed {
            at: now,
            status: SessionStatus::Running,
            turn: s.turn,
        };
        assert!(!refresh_due(Some(r), &s, now + Duration::from_secs(1)));
        assert!(refresh_due(Some(r), &s, now + REFRESH_AFTER));
        let moved = session(SessionStatus::ResponseReady, None, 0);
        assert!(refresh_due(Some(r), &moved, now));
    }

    #[test]
    fn watching_from_another_mac_is_not_looking() {
        assert!(!counts_as_looking());
    }
}
