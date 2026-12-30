//! Reach a peer again that came back at another address (DEV-2206).
//!
//! iroh keeps one chosen address for each peer, and forgets it only when the
//! last connection with that peer closes. When a peer restarts, it can connect
//! to us before we notice that its old connection is dead. Its new connection
//! then keeps the old address alive, and every dial of ours goes to a port
//! where nobody listens, for as long as the peer stays connected.
//!
//! [`watch`] recognises that by three things that hold together for
//! [`STUCK_FOR`]:
//!
//! - our own link to the peer is down;
//! - the peer has a connection open to us;
//! - none of its connections has a selected path. The chosen address belongs
//!   to none of them.
//!
//! It then closes the peer's connections, so that iroh forgets the address,
//! and dials again. The peer redials by itself. That happens once for each
//! outage: if it doesn't help, closing more connections won't either.
//!
//! To be removed when iroh does this itself (n0-computer/iroh#4665).

use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use super::link::{LinkState, Redial};
use super::registry::PeerRegistry;
use super::transport::PeerId;

/// How long the signs must hold before the peer's connections are closed. A
/// new connection has no selected path for a moment, and a dial may take ten
/// seconds.
pub(super) const STUCK_FOR: Duration = Duration::from_secs(15);

const CHECK_EVERY: Duration = Duration::from_secs(1);

/// What the peer is told, for its log.
pub(super) const REASON: &str = "this machine can't connect back; starting over";

/// What was done about the current outage.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tried {
    Nothing,
    Closed,
    GaveUp,
}

/// Watch `link`, our own link to `peer`, until it stops.
pub(super) async fn watch(
    mut link: watch::Receiver<LinkState>,
    redial: Redial,
    registry: PeerRegistry,
    peer: PeerId,
    stuck_for: Duration,
) {
    let mut tried = Tried::Nothing;
    let mut since: Option<Instant> = None;
    loop {
        // Not kept past this line: it can hold the connection open.
        let connected = match &*link.borrow_and_update() {
            LinkState::Stopped => return,
            state => state.is_connected(),
        };
        if connected {
            (tried, since) = (Tried::Nothing, None);
            if link.changed().await.is_err() {
                return;
            }
            continue;
        }
        if tried != Tried::GaveUp && is_stuck(&registry, peer) {
            if since.get_or_insert_with(Instant::now).elapsed() >= stuck_for {
                since = None;
                tried = match tried {
                    Tried::Nothing => {
                        start_over(&registry, peer, &redial);
                        Tried::Closed
                    }
                    _ => {
                        tracing::warn!(
                            "remote: still no way back to {}; its connections stay open",
                            peer.short()
                        );
                        Tried::GaveUp
                    }
                };
            }
        } else {
            since = None;
        }
        tokio::select! {
            changed = link.changed() => if changed.is_err() { return },
            _ = tokio::time::sleep(CHECK_EVERY) => {}
        }
    }
}

/// The peer is connected to us, over an address that isn't the chosen one.
fn is_stuck(registry: &PeerRegistry, peer: PeerId) -> bool {
    let open = registry.open_connections(peer);
    !open.is_empty() && open.iter().all(|conn| conn.path().is_none())
}

fn start_over(registry: &PeerRegistry, peer: PeerId, redial: &Redial) {
    let open = registry.open_connections(peer);
    tracing::warn!(
        "remote: {} is connected to this machine but can't be reached; closing its {} connection(s) to forget its old address",
        peer.short(),
        open.len()
    );
    for conn in open {
        conn.close(REASON);
    }
    redial.now();
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    use super::*;
    use crate::remote::link::{PeerLink, ReconnectPolicy};
    use crate::remote::peers::TrustedPeer;
    use crate::remote::testing::{MemNet, MemTransport};
    use crate::remote::transport::{PathInfo, PathKind, PeerConnection};
    use crate::repositories::fakes::InMemoryPeersRepository;

    /// This Mac, and a paired one whose dials arrive but who can't be dialed.
    struct Rig {
        net: Arc<MemNet>,
        me: Arc<MemTransport>,
        other: Arc<MemTransport>,
        registry: PeerRegistry,
        state: watch::Sender<LinkState>,
        _link: PeerLink,
    }

    impl Rig {
        async fn new() -> Self {
            let net = MemNet::new();
            let (me, other) = (net.endpoint(), net.endpoint());
            let peer = other.id();
            let registry = PeerRegistry::load(Arc::new(InMemoryPeersRepository::default()));
            registry
                .add_paired(TrustedPeer::newly_paired(peer, "Desk"))
                .unwrap();
            // Only for its `Redial`. The state the watch sees is `state`.
            let link = PeerLink::spawn(
                &tokio::runtime::Handle::current(),
                Arc::clone(&me) as _,
                peer,
                ReconnectPolicy::default(),
            );
            let (state, seen) = watch::channel(LinkState::Connecting { attempt: 1 });
            tokio::spawn(watch(
                seen,
                link.redial(),
                registry.clone(),
                peer,
                STUCK_FOR,
            ));
            Self {
                net,
                me,
                other,
                registry,
                state,
                _link: link,
            }
        }

        /// The other Mac connects to this one.
        async fn incoming(&self) -> Arc<dyn PeerConnection> {
            use crate::remote::transport::PeerTransport as _;
            let _theirs = self.other.dial_mem(self.me.local_id()).await;
            let conn = self.me.accept().await.unwrap();
            let on = AtomicBool::new(true);
            assert!(self.registry.admit(&conn, &on).is_some());
            conn
        }

        async fn own_link_connects(&self) {
            let conn = self.me.dial_mem(self.other.id()).await;
            self.state.send_replace(LinkState::Connected(conn));
            tokio::time::sleep(CHECK_EVERY).await;
            self.state
                .send_replace(LinkState::Connecting { attempt: 1 });
        }
    }

    fn some_path() -> Option<PathInfo> {
        Some(PathInfo {
            kind: PathKind::Direct,
            rtt: Duration::from_millis(1),
        })
    }

    const LONG: Duration = Duration::from_secs(120);

    #[tokio::test(start_paused = true)]
    async fn a_connection_without_a_path_is_closed_after_a_while() {
        let rig = Rig::new().await;
        let conn = rig.incoming().await;
        tokio::time::sleep(STUCK_FOR - CHECK_EVERY).await;
        assert!(!conn.is_closed(), "too early");
        tokio::time::sleep(CHECK_EVERY * 3).await;
        assert!(conn.is_closed());
        assert_eq!(conn.closed().await, REASON);
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_with_a_path_stays_open() {
        let rig = Rig::new().await;
        rig.net.set_path(some_path());
        let conn = rig.incoming().await;
        tokio::time::sleep(LONG).await;
        assert!(!conn.is_closed());
    }

    /// A peer that was away for long comes back. Its connection is new, and
    /// has no path for a moment.
    #[tokio::test(start_paused = true)]
    async fn the_wait_starts_with_the_connection_not_with_the_outage() {
        let rig = Rig::new().await;
        tokio::time::sleep(LONG).await;
        let conn = rig.incoming().await;
        tokio::time::sleep(CHECK_EVERY * 3).await;
        rig.net.set_path(some_path());
        tokio::time::sleep(LONG).await;
        assert!(!conn.is_closed());
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_closed_while_our_own_link_is_up() {
        let rig = Rig::new().await;
        let ours = rig.me.dial_mem(rig.other.id()).await;
        rig.state.send_replace(LinkState::Connected(ours));
        let conn = rig.incoming().await;
        tokio::time::sleep(LONG).await;
        assert!(!conn.is_closed());
    }

    #[tokio::test(start_paused = true)]
    async fn it_happens_once_for_each_outage() {
        let rig = Rig::new().await;
        let first = rig.incoming().await;
        tokio::time::sleep(STUCK_FOR * 2).await;
        assert!(first.is_closed());
        rig.registry.release(&first);

        let second = rig.incoming().await;
        tokio::time::sleep(LONG).await;
        assert!(!second.is_closed(), "the same outage");

        rig.own_link_connects().await;
        tokio::time::sleep(STUCK_FOR * 2).await;
        assert!(second.is_closed(), "a new outage");
    }
}
