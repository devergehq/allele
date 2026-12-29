//! Asking a paired Mac whether a project of its own is ready (DEV-2031), after
//! adding one there and from New Session. [`crate::ready`] is its side.

use crate::dispatch::protocol::{ErrorCode, Request, Response};
use crate::ready::Readiness;
use crate::remote::follow::CallError;
use crate::remote::{PeerId, RemoteService};
use crate::remote_sessions::failure_text;

/// Have `peer` check its project. `Ok(None)`: the project has no check. `Err`
/// is what to tell the user.
pub(crate) async fn check(
    remote: &RemoteService,
    peer: PeerId,
    host: &str,
    project_id: String,
) -> Result<Option<Readiness>, String> {
    let request = Request::ProjectsCheck {
        project: project_id,
    };
    match remote.call(peer, request).await {
        Ok(Response::ProjectChecked { readiness }) => Ok(readiness),
        answer => Err(refusal_text(host, &answer)),
    }
}

/// What to say when there is no result.
pub(crate) fn refusal_text(host: &str, answer: &Result<Response, CallError>) -> String {
    match answer {
        Ok(Response::Error {
            code: ErrorCode::PermissionDenied,
            ..
        }) => format!(
            "{host} doesn't let this Mac run checks. Turn on control for this Mac in \
             {host}'s Settings → Machines."
        ),
        // An Allele from before this can't read the request.
        Ok(Response::Error {
            code: ErrorCode::BadRequest,
            message,
        }) if message.contains("unknown variant") => {
            format!("Allele on {host} is too old to check projects. Update it there first.")
        }
        other => failure_text(host, None, other)
            .unwrap_or_else(|| format!("{host} sent an unexpected answer.")),
    }
}

/// What New Session knows about a check it asked for. The result itself goes
/// into the host's list of projects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    Running,
    NoCheck,
    Failed(String),
}

/// The line under a chosen project in New Session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    pub text: String,
    pub warn: bool,
    /// What a click offers, unless a check is running.
    pub button: Option<&'static str>,
}

/// Nothing here stops a session from being created: a Mac that isn't ready
/// stays selectable (R-11).
pub(crate) fn line(host: &str, last: Option<&Readiness>, asked: Option<&Asked>) -> Line {
    let (text, warn, button) = match (asked, last) {
        (Some(Asked::Running), _) => {
            let text = format!("{host} is checking whether it is ready\u{2026}");
            (text, false, None)
        }
        (Some(Asked::Failed(why)), _) => (why.clone(), true, Some("Check again")),
        (_, Some(found)) => {
            let when = found.when();
            let text = match found.problem() {
                None => format!("Ready on {host}, checked {when}."),
                Some(why) => format!(
                    "Not ready on {host}: {why} (checked {when}). You can still start a \
                     session there."
                ),
            };
            (text, !found.ready, Some("Check again"))
        }
        (Some(Asked::NoCheck), None) => ("It has no ready check.".to_string(), false, None),
        (None, None) => (String::new(), false, Some("Check if ready")),
    };
    Line { text, warn, button }
}

// Test-only: the file gates itself with `#![cfg(test)]`.
#[path = "remote_ready_tests.rs"]
mod tests;
