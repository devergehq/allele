// Sidebar UI — project tree + session list + status indicators
// Phase 1: Static list with hardcoded projects
// Phase 3: Dynamic project/workspace/session tree

/// Named session groups (DEV-853) — the pure decisions `render` draws.
pub(crate) mod groups;
/// The MACHINES section (DEV-1163) — paired hosts and their sessions, as data.
pub(crate) mod machines;
/// Which paired Mac's session belongs to which project here (DEV-2029).
pub(crate) mod placement;
/// A remote session's Interrupt / Discard menu (DEV-1168).
pub(crate) mod remote_menu;
/// Drawing a paired Mac's sessions and the MACHINES section (DEV-2029).
pub(crate) mod remote_rows;
// Test-only: the file gates itself with `#![cfg(test)]`.
mod remote_tests;
pub(crate) mod render;
/// The order of rows from several Macs in one project (DEV-2029).
pub(crate) mod row_order;
