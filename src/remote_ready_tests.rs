//! What New Session and an add say about a check.

#![cfg(test)]

use super::*;

fn found(reason: Option<&str>) -> Readiness {
    Readiness {
        ready: reason.is_none(),
        reason: reason.map(Into::into),
        checked_at_ms: 0,
    }
}

/// R-11: the reason is shown, and says that a session can still start.
#[test]
fn a_mac_that_is_not_ready_shows_why_and_stays_usable() {
    let bad = found(Some("no .env file"));
    let shown = line("Desk", Some(&bad), None);
    assert!(shown.warn);
    assert!(shown.text.contains("Not ready on Desk: no .env file"));
    assert!(shown.text.contains("You can still start a session"));
    assert_eq!(shown.button, Some("Check again"));
}

/// A result without a reason is still not a pass.
#[test]
fn a_missing_reason_is_said_and_not_taken_for_ready() {
    let mut bad = found(Some(""));
    bad.reason = None;
    let shown = line("Desk", Some(&bad), None);
    assert!(shown.warn && shown.text.contains("it gave no reason"));
}

#[test]
fn each_state_has_its_line() {
    let good = found(None);
    let text = |last, asked: Option<&Asked>| {
        let shown = line("Desk", last, asked);
        (shown.text, shown.warn, shown.button)
    };
    assert_eq!(
        text(None, None),
        (String::new(), false, Some("Check if ready"))
    );
    let (ready, warn, _) = text(Some(&good), None);
    assert!(ready.starts_with("Ready on Desk") && !warn);
    let (running, _, button) = text(Some(&good), Some(&Asked::Running));
    assert!(running.contains("checking") && button.is_none());
    assert!(text(None, Some(&Asked::NoCheck))
        .0
        .contains("no ready check"));
    // An old result doesn't hide that the new check failed to run.
    let failed = Asked::Failed("Desk timed out.".into());
    let (why, warn, _) = text(Some(&good), Some(&failed));
    assert_eq!((why.as_str(), warn), ("Desk timed out.", true));
}
