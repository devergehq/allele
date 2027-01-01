//! Multi-machine transport: who this Allele is on the network, and how it
//! reaches another one (DEV-1159, `Plans/MULTI-MACHINE-PROPOSAL.md` §3.1–3.2).
//!
//! ```text
//!   identity ──► LocalIdentity { PeerId, secret }   secret lives in the Keychain,
//!                                                    one per data root
//!   transport ─► PeerTransport / PeerConnection      the seam everything above uses
//!   link ──────► PeerLink                            keeps one peer connected:
//!                                                    heartbeat, close-stale, redial
//!   iroh_transport ► IrohTransport                   the only implementation, and the
//!                                                    only file that may name `iroh`
//! ```
//!
//! **Nothing outside `iroh_transport.rs` names the `iroh` crate.**
//! `tests/architecture.rs` enforces it, so a later adapter (Tailscale, plain
//! LAN) or a test double can stand in without touching callers.
//!
//! Trust (DEV-1160) sits on top:
//!
//! ```text
//!   peers / registry ► TrustedPeer, PeerRegistry     peers.json (0600) + open
//!                                                    connections, one lock
//!   tag ─────────────► MachineTag                    the letters and colour that
//!                                                    mark its sessions here
//!   pairing ─────────► code, window, host, client    one-time code + host approval
//!   listener ────────► Gate                          who gets in, decided before
//!                                                    anything is read
//!   control ─────────► control stream                what an admitted peer may call:
//!                                                    the dispatch API, per-request
//!                                                    view / control check (DEV-1161)
//!   wire ────────────► Frame                         the one framing, pairing and
//!                                                    control alike
//!   service ─────────► RemoteService                 binds the endpoint only while
//!                                                    something needs it
//! ```
//!
//! `accept` hands back *authenticated* connections — the peer proved it holds
//! the key behind `remote_id()`. [`listener::Gate`] is what *authorises* them,
//! against the trusted list; [`control`] decides, per request, what it may do.

pub mod control;
pub mod conversation;
pub mod conversation_client;
// Test-only: the file gates itself with `#![cfg(test)]`.
mod conversation_tests;
pub mod fetch;
pub mod files;
pub mod follow;
mod follow_tests;
// Test-only: the file gates itself with `#![cfg(test)]`.
mod project_add_tests;
mod ready_tests;
// Test-only: the file gates itself with `#![cfg(test)]`.
mod control_tests;
pub mod endpoint;
pub mod identity;
pub mod iroh_transport;
pub mod link;
pub mod listener;
pub mod pairing;
pub mod peers;
// Test-only: the file gates itself with `#![cfg(test)]`.
mod rebind_tests;
pub mod registry;
pub mod screen;
pub mod tag;
// Test-only: the file gates itself with `#![cfg(test)]`.
mod screen_tests;
pub mod service;
// Test-only: the file gates itself with `#![cfg(test)]`.
pub(crate) mod testing;
pub mod transport;
mod unstick;
pub mod viewer;
// Test-only: the file gates itself with `#![cfg(test)]`.
mod viewer_tests;
pub mod viewers;
pub mod wire;

pub use control::ControlQueue;
pub use identity::{resolve_machine_name, LocalIdentity};
pub use peers::PeerList;
pub use screen::ScreenQueue;
pub use service::{ClientView, PeerRow, RemoteService, RemoteStatus};
pub use transport::{PeerId, RelayChoice};
pub use viewer::{RemoteScreen, ScreenPhase};
