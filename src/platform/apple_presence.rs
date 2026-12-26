//! How long since anyone used this Mac (DEV-1817).
//!
//! Reads a counter macOS keeps for the whole login session. It says when the
//! last input was, never what it was, and needs no permission.

use std::time::Duration;

/// `kCGEventSourceStateCombinedSessionState`.
const COMBINED_SESSION: i32 = 0;
/// `kCGAnyInputEventType`.
const ANY_INPUT: u32 = u32::MAX;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: i32, event: u32) -> f64;
}

pub(crate) struct ApplePresence;

impl super::Presence for ApplePresence {
    fn idle_for(&self) -> Option<Duration> {
        // SAFETY: takes two plain numbers and returns one.
        let secs = unsafe { CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION, ANY_INPUT) };
        Duration::try_from_secs_f64(secs).ok()
    }
}
