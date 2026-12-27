//! What a session is for and where it is (DEV-1916). It knows nothing about
//! windows.
//!
//! The agent tells its purpose, step and progress. Whether it is working is
//! only ever what Allele sees: an agent waiting for a person can't say so.

use crate::catch_up::facts::WantsNow;
use crate::catch_up::gather::parse_rfc3339;
use crate::rich::locus_status::StatusFrame;
use crate::session::SessionStatus;

/// How old a status may get before it is drawn faded, in seconds.
const FADES_AFTER: u64 = 15 * 60;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Purpose {
    pub text: String,
    /// Whether the user wrote it.
    pub typed: bool,
}

/// What the user typed, or else what the agent says.
pub(crate) fn purpose(typed: Option<&str>, frame: Option<&StatusFrame>) -> Option<Purpose> {
    if let Some(text) = typed {
        return Some(Purpose {
            text: text.to_string(),
            typed: true,
        });
    }
    frame?
        .brief
        .display_purpose()
        .map(|text| Purpose { text, typed: false })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Now {
    /// What Allele sees the session doing.
    pub state: &'static str,
    /// Whether it waits for the user.
    pub waits: bool,
    /// "BUILD, 4 of 7".
    pub step: Option<String>,
    /// "8 of 13 criteria".
    pub progress: Option<String>,
    pub next: Option<String>,
    /// When the agent sent it (Unix seconds), if it said.
    pub sent_at: Option<u64>,
    /// Too old to rely on, or of an unknown age.
    pub faded: bool,
}

/// `None` when the agent has said nothing that could be shown.
pub(crate) fn now(
    frame: Option<&StatusFrame>,
    status: SessionStatus,
    wants: &WantsNow,
    at: u64,
) -> Option<Now> {
    let frame = frame?;
    let stage = frame.run.stage.as_ref();
    let step = stage.and_then(|stage| {
        let label = stage.display_label()?;
        Some(match (stage.ordinal, stage.total) {
            (Some(n), Some(of)) => format!("{label}, {n} of {of}"),
            _ => label,
        })
    });
    let count = &frame.run.progress;
    let progress = match (count.done, count.total) {
        (Some(done), Some(of)) if of > 0 => {
            let what = count.display_label().map(|what| format!(" {what}"));
            Some(format!("{done} of {of}{}", what.unwrap_or_default()))
        }
        _ => None,
    };
    let next = frame.brief.display_next();
    if step.is_none() && progress.is_none() && next.is_none() {
        return None;
    }
    let (state, waits) = match (wants, status) {
        (WantsNow::Working { .. }, _) => ("Working", false),
        (
            WantsNow::Permission { .. }
            | WantsNow::TerminalOnly { .. }
            | WantsNow::Interrupted { .. },
            _,
        ) => ("Waiting for you", true),
        (WantsNow::Nothing { .. }, SessionStatus::Suspended | SessionStatus::Done) => {
            ("Not running", false)
        }
        (WantsNow::Nothing { .. }, _) => ("Finished its turn", false),
    };
    let sent_at = frame.emitted.as_deref().and_then(parse_rfc3339);
    Some(Now {
        state,
        waits,
        step,
        progress,
        next,
        sent_at,
        faded: sent_at.is_none_or(|sent| at.saturating_sub(sent) > FADES_AFTER),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rich::locus_status::{parse_stdout, FrameOutcome};

    /// The example of the contract, as Locus sends it.
    const EXAMPLE: &str = r#"{"agent.status":{"contract":"agent.status/1",
        "producer":{"name":"locus","version":"0.5.32"},"emitted":"2000-03-01T00:00:00Z",
        "run":{"status":"running","stage":{"id":"build","label":"BUILD","ordinal":4,"total":7},
               "progress":{"done":8,"total":13,"label":"criteria"}},
        "brief":{"purpose":"Show what a session needs and what it has made",
                 "next":"The hidden panel stays hidden after a restart"}}}"#;
    const SENT: u64 = 951_868_800;

    fn frame(json: &str) -> StatusFrame {
        match parse_stdout(json) {
            Some(FrameOutcome::Accepted(frame)) => *frame,
            other => panic!("not accepted: {other:?}"),
        }
    }

    fn working() -> WantsNow {
        WantsNow::Working {
            activity: None,
            since: 0,
        }
    }

    #[test]
    fn it_shows_the_step_the_progress_and_what_is_next() {
        let shown = now(
            Some(&frame(EXAMPLE)),
            SessionStatus::Running,
            &working(),
            SENT,
        );
        let expected = Now {
            state: "Working",
            waits: false,
            step: Some("BUILD, 4 of 7".into()),
            progress: Some("8 of 13 criteria".into()),
            next: Some("The hidden panel stays hidden after a restart".into()),
            sent_at: Some(SENT),
            faded: false,
        };
        assert_eq!(shown, Some(expected));
    }

    #[test]
    fn a_session_that_waits_never_shows_as_working() {
        let frame = frame(EXAMPLE);
        assert_eq!(frame.run.status.as_deref(), Some("running"));
        let permission = WantsNow::Permission {
            tool: "Bash".into(),
            purpose: "run a shell command".into(),
            target: None,
        };
        let quit = WantsNow::Interrupted { quit_at: None };
        let nothing = WantsNow::Nothing { finished_at: None };
        for (wants, status, expected) in [
            (permission, SessionStatus::AwaitingInput, "Waiting for you"),
            (quit, SessionStatus::Suspended, "Waiting for you"),
            (
                nothing.clone(),
                SessionStatus::ResponseReady,
                "Finished its turn",
            ),
            (nothing, SessionStatus::Suspended, "Not running"),
        ] {
            let shown = now(Some(&frame), status, &wants, SENT).unwrap();
            assert_eq!(shown.state, expected);
        }
    }

    #[test]
    fn an_old_status_fades_and_so_does_one_without_a_time() {
        let faded = |json: &str, at| {
            let shown = now(Some(&frame(json)), SessionStatus::Running, &working(), at);
            shown.unwrap().faded
        };
        assert!(!faded(EXAMPLE, SENT + 15 * 60));
        assert!(faded(EXAMPLE, SENT + 15 * 60 + 1));
        assert!(!faded(EXAMPLE, SENT - 5), "a clock that is a little behind");
        assert!(faded(
            &EXAMPLE.replace("\"emitted\"", "\"other\""),
            SENT + 1
        ));
    }

    #[test]
    fn without_a_status_there_is_nothing_to_show() {
        let empty = frame(r#"{"agent.status":{"contract":"agent.status/1"}}"#);
        for frame in [None, Some(&empty)] {
            assert_eq!(purpose(None, frame), None);
            assert_eq!(now(frame, SessionStatus::Running, &working(), SENT), None);
        }
    }

    #[test]
    fn a_typed_purpose_replaces_the_agents() {
        let frame = frame(EXAMPLE);
        let shown = |typed| purpose(typed, Some(&frame)).unwrap();
        assert_eq!(shown(Some("Mine")).text, "Mine");
        assert!(shown(Some("Mine")).typed);
        assert!(shown(None).text.starts_with("Show what a session needs"));
        assert!(!shown(None).typed);
    }
}
