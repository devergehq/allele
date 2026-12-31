//! `PeerTransport` over iroh 1.4.1 — QUIC dialed by public key, with
//! hole-punching and relay fallback.
//!
//! **This is the only file in the crate that may name `iroh`**
//! (`tests/architecture.rs`). Everything iroh-shaped — key derivation, id
//! parsing, relay URLs, QUIC tuning — is translated to crate types here.
//!
//! Facts from the DEV-1158 spike that shaped this file:
//! - Dialing by a bare id needs n0's address lookup (DNS/pkarr), which the
//!   `N0` preset provides. A relay-less mode is not just a config switch.
//! - A redial after the peer restarts waits behind the dead connection until
//!   QUIC's idle timeout; hence the short [`Heartbeat`] and `PeerLink`'s
//!   close-before-redial.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use iroh::endpoint::{presets, Builder, Connection, IdleTimeout, QuicTransportConfig, VarInt};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey};
use tokio::sync::mpsc;

use crate::errors::{AlleleError, Result};

use super::identity::LocalIdentity;
use super::transport::{
    Heartbeat, PathInfo, PathKind, PeerConnection, PeerId, PeerStream, PeerTransport, RelayChoice,
    TransportConfig, ALPN,
};

fn remote_err(context: &str, e: impl std::fmt::Display) -> AlleleError {
    AlleleError::Remote(format!("{context}: {e}"))
}

// ── key and id helpers, used by `identity` and `transport` ────────────────

/// 32 fresh secret-key bytes from the OS RNG.
pub(super) fn generate_secret() -> [u8; 32] {
    SecretKey::generate().to_bytes()
}

/// The public id for a secret key.
pub(super) fn public_id(secret: &[u8; 32]) -> PeerId {
    peer_id(SecretKey::from_bytes(secret).public())
}

/// Parse a peer id from hex (or base32), checking it is a real public key.
pub(super) fn parse_peer_id(s: &str) -> Result<PeerId> {
    s.parse::<EndpointId>()
        .map(peer_id)
        .map_err(|e| remote_err("not a machine id", e))
}

/// Check a relay URL is one iroh can use: `http(s)://host[:port]`.
///
/// Parsing alone is not enough — `relay.example.com:443` parses, with
/// `relay.example.com` as the *scheme*, and would bind an endpoint that never
/// comes online.
pub(super) fn validate_relay_url(url: &str) -> Result<()> {
    parse_relay_url(url).map(|_| ())
}

fn parse_relay_url(url: &str) -> Result<RelayUrl> {
    let parsed = url
        .parse::<RelayUrl>()
        .map_err(|e| remote_err(&format!("invalid relay URL {url:?}"), e))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(AlleleError::Remote(format!(
            "invalid relay URL {url:?}: expected http(s)://host[:port]"
        )));
    }
    Ok(parsed)
}

fn peer_id(id: EndpointId) -> PeerId {
    PeerId::from_validated(*id.as_bytes())
}

fn endpoint_id(peer: PeerId) -> Result<EndpointId> {
    EndpointId::from_bytes(peer.as_bytes()).map_err(|e| remote_err("invalid machine id", e))
}

fn relay_mode(choice: &RelayChoice) -> Result<RelayMode> {
    Ok(match choice {
        RelayChoice::N0 => RelayMode::Default,
        RelayChoice::Custom(url) => RelayMode::custom([parse_relay_url(url)?]),
    })
}

fn quic_config(heartbeat: &Heartbeat) -> Result<QuicTransportConfig> {
    let idle: IdleTimeout = heartbeat
        .idle_timeout
        .try_into()
        .map_err(|e| remote_err("idle timeout out of range", e))?;
    // Starts from iroh's own tuned defaults (multipath, NAT traversal) and
    // overrides only the heartbeat.
    Ok(QuicTransportConfig::builder()
        .keep_alive_interval(heartbeat.interval)
        .max_idle_timeout(Some(idle))
        .build())
}

// ── transport ─────────────────────────────────────────────────────────────

/// A bound iroh endpoint. Cheap to share: wrap it in an `Arc` and hand it out
/// as `Arc<dyn PeerTransport>`.
pub struct IrohTransport {
    endpoint: Endpoint,
    /// Finished handshakes, fed by a task started on the first `accept`. Each
    /// handshake runs in its own task, so one peer that stalls mid-handshake
    /// cannot hold up everyone else. Never started on a dial-only endpoint.
    incoming: tokio::sync::OnceCell<tokio::sync::Mutex<mpsc::Receiver<Connection>>>,
}

/// Handshakes finished but not yet taken by `accept`. Past this, the accept
/// loop waits — backpressure, rather than an unbounded queue of strangers.
const ACCEPT_BACKLOG: usize = 16;

impl IrohTransport {
    /// Bind an endpoint for `identity`, using n0's address lookup and the
    /// relay and heartbeat in `config`. Must run inside a tokio runtime, and
    /// the endpoint lives on that runtime.
    ///
    /// The relay is read here, once. A changed relay setting takes effect the
    /// next time the transport is bound (DEV-1161 rebinds on change).
    pub async fn bind(identity: &LocalIdentity, config: &TransportConfig) -> Result<Self> {
        Self::bind_from(Endpoint::builder(presets::N0), identity, config).await
    }

    async fn bind_from(
        builder: Builder,
        identity: &LocalIdentity,
        config: &TransportConfig,
    ) -> Result<Self> {
        let endpoint = builder
            .secret_key(SecretKey::from_bytes(identity.secret().expose()))
            .alpns(vec![ALPN.to_vec()])
            .relay_mode(relay_mode(&config.relay)?)
            .transport_config(quic_config(&config.heartbeat)?)
            .bind()
            .await
            .map_err(|e| remote_err("could not start the network endpoint", e))?;
        tracing::info!(
            "remote: endpoint {} bound ({:?})",
            peer_id(endpoint.id()).short(),
            config.relay
        );
        Ok(Self {
            endpoint,
            incoming: tokio::sync::OnceCell::new(),
        })
    }

    /// Wait until the endpoint is reachable (connected to its home relay),
    /// for at most `within`. `false` if it is not online by then.
    #[allow(dead_code)] // first caller: the client dialing a host (DEV-1162)
    pub async fn wait_online(&self, within: Duration) -> bool {
        tokio::time::timeout(within, self.endpoint.online())
            .await
            .is_ok()
    }

    /// The relay URLs this endpoint currently advertises — its home relay
    /// once [`Self::wait_online`] succeeds.
    #[cfg(test)]
    pub fn relay_urls(&self) -> Vec<String> {
        self.endpoint
            .addr()
            .relay_urls()
            .map(|u| u.to_string())
            .collect()
    }
}

#[async_trait]
impl PeerTransport for IrohTransport {
    fn local_id(&self) -> PeerId {
        peer_id(self.endpoint.id())
    }

    async fn dial(&self, peer: PeerId) -> Result<Arc<dyn PeerConnection>> {
        let conn = self
            .endpoint
            .connect(EndpointAddr::new(endpoint_id(peer)?), ALPN)
            .await
            .map_err(|e| remote_err(&format!("could not reach {}", peer.short()), e))?;
        Ok(Arc::new(IrohConnection::new(conn)))
    }

    async fn accept(&self) -> Option<Arc<dyn PeerConnection>> {
        let rx = self
            .incoming
            .get_or_init(|| async {
                tokio::sync::Mutex::new(spawn_accept_loop(self.endpoint.clone()))
            })
            .await;
        let conn = rx.lock().await.recv().await?;
        Some(Arc::new(IrohConnection::new(conn)))
    }

    async fn network_changed(&self) {
        self.endpoint.network_change().await;
    }

    async fn shutdown(&self) {
        self.endpoint.close().await;
    }
}

/// Handshakes in progress at once, counting finished ones still waiting for
/// room in the backlog. Past this, a new connection is refused on arrival
/// rather than given a task: anyone who knows this machine's id can start a
/// handshake, so the number of tasks they can make it run must be bounded.
const MAX_HANDSHAKES: usize = 32;

/// How long one handshake may take. QUIC's idle timeout bounds it too; this
/// makes the bound explicit and independent of the heartbeat setting.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Accept every incoming connection and finish each handshake in its own
/// task, forwarding the ones that complete. A failed handshake is logged and
/// dropped; it never ends the loop. At most [`MAX_HANDSHAKES`] run at once.
/// Stops when the endpoint closes.
fn spawn_accept_loop(endpoint: Endpoint) -> mpsc::Receiver<Connection> {
    let (tx, rx) = mpsc::channel(ACCEPT_BACKLOG);
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_HANDSHAKES));
    tokio::spawn(async move {
        while let Some(incoming) = endpoint.accept().await {
            let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
                tracing::debug!("remote: {MAX_HANDSHAKES} handshakes in progress; one refused");
                incoming.refuse();
                continue;
            };
            let tx = tx.clone();
            tokio::spawn(async move {
                match tokio::time::timeout(HANDSHAKE_TIMEOUT, incoming).await {
                    Ok(Ok(conn)) => {
                        let _ = tx.send(conn).await;
                    }
                    Ok(Err(e)) => tracing::debug!("remote: incoming handshake failed: {e}"),
                    Err(_) => tracing::debug!("remote: incoming handshake timed out"),
                }
                drop(slot);
            });
        }
    });
    rx
}

// ── connection ────────────────────────────────────────────────────────────

struct IrohConnection {
    conn: Connection,
    remote: PeerId,
    /// Logs every change of selected path. It holds a clone of `conn`, which
    /// would keep the connection open on its own, so dropping this wrapper
    /// aborts it.
    path_log: tokio::task::JoinHandle<()>,
    /// Path changes logged so far, for tests.
    #[cfg(test)]
    path_changes: Arc<std::sync::atomic::AtomicUsize>,
}

impl IrohConnection {
    /// Wrap a finished handshake. Must run inside a tokio runtime: it starts
    /// the path observer there.
    fn new(conn: Connection) -> Self {
        let remote = peer_id(conn.remote_id());
        let changes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let path_log = tokio::spawn(log_path_changes(conn.clone(), Arc::clone(&changes)));
        #[cfg(not(test))]
        drop(changes);
        Self {
            conn,
            remote,
            path_log,
            #[cfg(test)]
            path_changes: changes,
        }
    }
}

impl Drop for IrohConnection {
    fn drop(&mut self) {
        self.path_log.abort();
    }
}

/// The selected path in `paths`, as crate types: its id (to tell one direct
/// path from another), what kind it is, its RTT, and its address for the log.
fn selected<'a>(
    paths: &'a iroh::endpoint::PathList<'a>,
) -> Option<(iroh::endpoint::PathId, PathInfo, String)> {
    let path = paths.iter().find(|p| p.is_selected())?;
    let kind = if path.is_relay() {
        PathKind::Relay
    } else {
        PathKind::Direct
    };
    let info = PathInfo {
        kind,
        rtt: path.rtt(),
    };
    Some((path.id(), info, format!("{:?}", path.remote_addr())))
}

/// Follow iroh's path snapshots for `conn` until it closes, and log one line
/// each time the selected path changes: every connection starts on the relay
/// (~1 s RTT) and is expected to move to a direct path within ~2 s
/// (DEV-1243). Without this, "remote typing is slow" cannot be told apart
/// from a relayed link after the fact.
async fn log_path_changes(conn: Connection, changes: Arc<std::sync::atomic::AtomicUsize>) {
    use futures_core::Stream;
    let peer = peer_id(conn.remote_id()).short();
    let mut stream = conn.paths_stream();
    let mut last = None;
    while let Some(paths) =
        std::future::poll_fn(|cx| std::pin::Pin::new(&mut stream).poll_next(cx)).await
    {
        let now = selected(&paths);
        let id = now.as_ref().map(|(id, _, _)| *id);
        if id == last {
            continue;
        }
        last = id;
        changes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match now {
            Some((_, info, addr)) => tracing::info!(
                peer = %peer,
                path = ?info.kind,
                rtt_us = info.rtt.as_micros() as u64,
                "remote: path to {peer} is now {info} ({addr})"
            ),
            None => tracing::info!(peer = %peer, "remote: no path selected to {peer}"),
        }
    }
}

#[async_trait]
impl PeerConnection for IrohConnection {
    fn remote_id(&self) -> PeerId {
        self.remote
    }

    async fn open_stream(&self) -> Result<PeerStream> {
        let (send, recv) = self
            .conn
            .open_bi()
            .await
            .map_err(|e| remote_err("could not open a stream", e))?;
        Ok(PeerStream {
            send: Box::new(send),
            recv: Box::new(recv),
        })
    }

    async fn accept_stream(&self) -> Result<PeerStream> {
        let (send, recv) = self
            .conn
            .accept_bi()
            .await
            .map_err(|e| remote_err("could not accept a stream", e))?;
        Ok(PeerStream {
            send: Box::new(send),
            recv: Box::new(recv),
        })
    }

    async fn closed(&self) -> String {
        self.conn.closed().await.to_string()
    }

    fn is_closed(&self) -> bool {
        self.conn.close_reason().is_some()
    }

    fn close(&self, reason: &str) {
        self.conn.close(VarInt::from_u32(0), reason.as_bytes());
    }

    /// Read live, so the RTT is current rather than the one logged when the
    /// path was selected.
    fn path(&self) -> Option<PathInfo> {
        let paths = self.conn.paths();
        selected(&paths).map(|(_, info, _)| info)
    }
}

#[cfg(test)]
mod tests {
    //! End-to-end over real iroh endpoints on loopback, with a local relay
    //! server and an in-memory address book standing in for n0's — so these
    //! run offline, in CI, in a few seconds each.

    use super::*;
    use crate::remote::link::{LinkState, PeerLink, ReconnectPolicy};
    use iroh::address_lookup::MemoryLookup;
    use iroh::tls::CaTlsConfig;
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::runtime::Runtime;

    fn rt() -> Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    fn config(relay_url: &RelayUrl) -> TransportConfig {
        TransportConfig {
            relay: RelayChoice::Custom(relay_url.to_string()),
            heartbeat: Heartbeat::default(),
        }
    }

    /// Bind like production, but trusting the test relay's self-signed
    /// certificate and finding peers in `book` instead of n0's DNS.
    async fn bind(
        identity: &LocalIdentity,
        relay_url: &RelayUrl,
        book: &Arc<MemoryLookup>,
    ) -> IrohTransport {
        bind_with(identity, &config(relay_url), book).await
    }

    async fn bind_with(
        identity: &LocalIdentity,
        config: &TransportConfig,
        book: &Arc<MemoryLookup>,
    ) -> IrohTransport {
        let builder = Endpoint::builder(presets::Minimal)
            .ca_tls_config(CaTlsConfig::insecure_skip_verify())
            .address_lookup(Arc::clone(book));
        let t = IrohTransport::bind_from(builder, identity, config)
            .await
            .unwrap();
        assert!(t.wait_online(Duration::from_secs(10)).await, "never online");
        book.add_endpoint_info(t.endpoint.addr());
        t
    }

    /// Accept connections forever, echoing every stream.
    fn serve_echo(t: Arc<IrohTransport>) {
        tokio::spawn(async move {
            while let Some(conn) = t.accept().await {
                tokio::spawn(async move {
                    while let Ok(mut s) = conn.accept_stream().await {
                        tokio::spawn(async move {
                            let _ = tokio::io::copy(&mut s.recv, &mut s.send).await;
                        });
                    }
                });
            }
        });
    }

    async fn echo(conn: &dyn PeerConnection, msg: &[u8]) -> Vec<u8> {
        let mut s = conn.open_stream().await.unwrap();
        s.send.write_all(msg).await.unwrap();
        let mut buf = vec![0u8; msg.len()];
        tokio::time::timeout(Duration::from_secs(5), s.recv.read_exact(&mut buf))
            .await
            .expect("echo timed out")
            .unwrap();
        buf
    }

    #[test]
    fn ids_round_trip_between_crate_and_iroh_types() {
        let secret = generate_secret();
        let id = public_id(&secret);
        assert_eq!(
            id.to_string(),
            SecretKey::from_bytes(&secret).public().to_string()
        );
        assert_eq!(parse_peer_id(&id.to_string()).unwrap(), id);
        assert_eq!(peer_id(endpoint_id(id).unwrap()), id);
    }

    #[test]
    fn n0_relay_choice_maps_to_n0_relays() {
        assert_eq!(relay_mode(&RelayChoice::N0).unwrap(), RelayMode::Default);
    }

    #[test]
    fn relay_urls_need_an_http_scheme_and_a_host() {
        assert!(validate_relay_url("https://relay.example.com").is_ok());
        assert!(validate_relay_url("http://localhost:3340").is_ok());
        // These parse as URLs, with the host read as the scheme.
        assert!(validate_relay_url("relay.example.com:443").is_err());
        assert!(validate_relay_url("localhost:3340").is_err());
        assert!(validate_relay_url("ftp://relay.example.com").is_err());
    }

    #[test]
    fn custom_relay_choice_maps_to_exactly_that_relay() {
        let url = "https://relay.example.com";
        let mode = relay_mode(&RelayChoice::Custom(url.into())).unwrap();
        assert_eq!(mode, RelayMode::custom([url.parse::<RelayUrl>().unwrap()]));
    }

    #[test]
    fn heartbeat_is_applied_to_the_quic_config() {
        // Builds without error for the defaults; an absurd idle timeout is refused.
        quic_config(&Heartbeat::default()).unwrap();
        let absurd = Heartbeat {
            interval: Duration::from_secs(1),
            idle_timeout: Duration::from_secs(u64::MAX / 2),
        };
        assert!(quic_config(&absurd).is_err());
    }

    #[test]
    fn same_identity_binds_to_the_same_id() {
        let rt = rt();
        rt.block_on(async {
            let (_map, relay_url, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
            let book = Arc::new(MemoryLookup::new());
            let me = LocalIdentity::ephemeral();
            let a = bind(&me, &relay_url, &book).await;
            assert_eq!(a.local_id(), me.id());
            a.shutdown().await;
            // "Restart": a fresh endpoint from the same identity.
            let b = bind(&me, &relay_url, &book).await;
            assert_eq!(b.local_id(), me.id());
            b.shutdown().await;
        });
    }

    #[test]
    fn the_relay_setting_is_the_relay_the_endpoint_uses() {
        let rt = rt();
        rt.block_on(async {
            let (_map, relay_url, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
            let book = Arc::new(MemoryLookup::new());
            let t = bind(&LocalIdentity::ephemeral(), &relay_url, &book).await;
            assert_eq!(t.relay_urls(), vec![relay_url.to_string()]);
            t.shutdown().await;
        });
    }

    #[test]
    fn dial_by_id_and_echo_a_stream() {
        let rt = rt();
        rt.block_on(async {
            let (_map, relay_url, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
            let book = Arc::new(MemoryLookup::new());
            let server = Arc::new(bind(&LocalIdentity::ephemeral(), &relay_url, &book).await);
            let client = bind(&LocalIdentity::ephemeral(), &relay_url, &book).await;
            serve_echo(Arc::clone(&server));

            let conn = client.dial(server.local_id()).await.unwrap();
            assert_eq!(conn.remote_id(), server.local_id());
            assert_eq!(echo(&*conn, b"hello").await, b"hello");

            conn.close("done");
            assert!(conn.is_closed());
            client.shutdown().await;
            server.shutdown().await;
        });
    }

    /// Loopback is a direct path, so the connection should report one, and
    /// the observer should have logged at least the first selection.
    #[test]
    fn a_connection_reports_and_logs_its_selected_path() {
        // Shows the logged lines under `--nocapture`.
        let _ = tracing_subscriber::fmt().with_test_writer().try_init();
        let rt = rt();
        rt.block_on(async {
            let (_map, relay_url, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
            let book = Arc::new(MemoryLookup::new());
            let server = Arc::new(bind(&LocalIdentity::ephemeral(), &relay_url, &book).await);
            let client = bind(&LocalIdentity::ephemeral(), &relay_url, &book).await;
            serve_echo(Arc::clone(&server));

            let raw = client
                .endpoint
                .connect(EndpointAddr::new(server.endpoint.id()), ALPN)
                .await
                .unwrap();
            let conn = IrohConnection::new(raw);
            assert_eq!(echo(&conn, b"hi").await, b"hi");

            let direct = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if let Some(p) = conn.path().filter(|p| p.kind == PathKind::Direct) {
                        return p;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("no direct path on loopback within 10 s");
            assert!(direct.rtt < Duration::from_secs(1), "{direct:?}");
            let logged = conn.path_changes.load(std::sync::atomic::Ordering::Relaxed);
            assert!(logged >= 1, "no path change was logged");
            eprintln!("loopback path: {direct} after {logged} logged change(s)");

            conn.close("done");
            client.shutdown().await;
            server.shutdown().await;
        });
    }

    /// The path observer holds its own handle on the connection. Dropping the
    /// last `IrohConnection` must still let the connection go, as it did
    /// before the observer existed — or a dropped link would stay open on
    /// heartbeats forever.
    #[test]
    fn dropping_a_connection_still_closes_it() {
        let rt = rt();
        rt.block_on(async {
            let (_map, relay_url, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
            let book = Arc::new(MemoryLookup::new());
            let server = Arc::new(bind(&LocalIdentity::ephemeral(), &relay_url, &book).await);
            let client = bind(&LocalIdentity::ephemeral(), &relay_url, &book).await;

            let accepted = {
                let server = Arc::clone(&server);
                tokio::spawn(async move { server.accept().await.unwrap() })
            };
            let conn = client.dial(server.local_id()).await.unwrap();
            // A stream the server sees, so the handshake is surely finished.
            let mut s = conn.open_stream().await.unwrap();
            s.send.write_all(b"x").await.unwrap();
            let theirs = accepted.await.unwrap();
            drop(s);
            drop(conn);

            tokio::time::timeout(Duration::from_secs(3), theirs.closed())
                .await
                .expect("the dropped connection was kept open");
            client.shutdown().await;
            server.shutdown().await;
        });
    }

    /// The peer process dies without a goodbye: its runtime is torn down, so
    /// it sends nothing more. Only the heartbeat can notice.
    fn kill(server_rt: Runtime, server: Arc<IrohTransport>) {
        server_rt.shutdown_background();
        // Its endpoint must not run Drop on a runtime that no longer exists.
        std::mem::forget(server);
    }

    fn start_server(
        identity: &LocalIdentity,
        relay_url: &RelayUrl,
        book: &Arc<MemoryLookup>,
    ) -> (Runtime, Arc<IrohTransport>) {
        let server_rt = rt();
        let server = server_rt.block_on(async {
            let s = Arc::new(bind(identity, relay_url, book).await);
            serve_echo(Arc::clone(&s));
            s
        });
        (server_rt, server)
    }

    #[test]
    fn a_dead_peer_is_detected_within_fifteen_seconds() {
        let client_rt = rt();
        let (_map, relay_url, _relay) = client_rt
            .block_on(iroh::test_utils::run_relay_server())
            .unwrap();
        let book = Arc::new(MemoryLookup::new());
        let server_identity = LocalIdentity::ephemeral();
        let (server_rt, server) = start_server(&server_identity, &relay_url, &book);

        let client = client_rt.block_on(bind(&LocalIdentity::ephemeral(), &relay_url, &book));
        let link = PeerLink::spawn(
            client_rt.handle(),
            Arc::new(client),
            server_identity.id(),
            ReconnectPolicy::default(),
        );
        client_rt.block_on(async {
            let conn = link.wait_connected().await.unwrap();
            assert_eq!(echo(&*conn, b"up").await, b"up");
        });

        let died = Instant::now();
        kill(server_rt, server);
        client_rt.block_on(async {
            let mut rx = link.subscribe();
            tokio::time::timeout(Duration::from_secs(15), async {
                while rx.borrow_and_update().is_connected() {
                    rx.changed().await.unwrap();
                }
            })
            .await
            .expect("dead peer still looked connected after 15 s");
        });
        let detected = died.elapsed();
        assert!(detected < Duration::from_secs(15), "took {detected:?}");
        eprintln!("dead peer detected in {detected:?}");
    }

    #[test]
    fn a_restarted_peer_is_redialed_within_ten_seconds() {
        let client_rt = rt();
        let (_map, relay_url, _relay) = client_rt
            .block_on(iroh::test_utils::run_relay_server())
            .unwrap();
        let book = Arc::new(MemoryLookup::new());
        let server_identity = LocalIdentity::ephemeral();
        let (server_rt, server) = start_server(&server_identity, &relay_url, &book);

        let client = client_rt.block_on(bind(&LocalIdentity::ephemeral(), &relay_url, &book));
        let link = PeerLink::spawn(
            client_rt.handle(),
            Arc::new(client),
            server_identity.id(),
            ReconnectPolicy::default(),
        );
        let first = client_rt.block_on(link.wait_connected()).unwrap();
        client_rt.block_on(async { assert_eq!(echo(&*first, b"one").await, b"one") });

        // Kill and restart with the same identity: same id, new port.
        kill(server_rt, server);
        let (server_rt, server) = start_server(&server_identity, &relay_url, &book);
        let restarted = Instant::now();

        client_rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                let mut rx = link.subscribe();
                loop {
                    if let LinkState::Connected(c) = &*rx.borrow_and_update() {
                        if !Arc::ptr_eq(c, &first) {
                            break;
                        }
                    }
                    rx.changed().await.unwrap();
                }
            })
            .await
            .expect("not redialed within 10 s of the restart");
            let conn = link.connection().unwrap();
            assert_eq!(echo(&*conn, b"two").await, b"two");
        });
        let took = restarted.elapsed();
        assert!(took < Duration::from_secs(10), "took {took:?}");
        eprintln!("restarted peer redialed in {took:?}");

        client_rt.block_on(link.shutdown());
        server_rt.block_on(server.shutdown());
    }

    /// The other Mac: it echoes, and keeps its own link to `me`, as Allele does.
    fn start_paired(
        identity: &LocalIdentity,
        me: PeerId,
        config: &TransportConfig,
        book: &Arc<MemoryLookup>,
    ) -> (Runtime, Arc<IrohTransport>, PeerLink) {
        let server_rt = rt();
        let server = server_rt.block_on(async {
            let s = Arc::new(bind_with(identity, config, book).await);
            serve_echo(Arc::clone(&s));
            s
        });
        let policy = ReconnectPolicy::default();
        let link = PeerLink::spawn(server_rt.handle(), Arc::clone(&server) as _, me, policy);
        (server_rt, server, link)
    }

    /// A Mac that restarts and connects to us before we notice keeps its old
    /// address chosen here, and our dials go nowhere (DEV-2206). The first
    /// half shows that this happens, the second that `unstick` ends it.
    ///
    /// iroh chooses a new address when a path changes, not when a connection
    /// dies. A new connection's paths change for some seconds (8 s after the
    /// restart, when measured), and iroh gives up a silent path after 15 s. The
    /// old connection must die between the two, or iroh helps itself. With the
    /// app's idle timeout that is a matter of luck, so this test has its own.
    ///
    /// On a busy machine it can still miss, so it runs by hand:
    /// `cargo test --bin Allele a_peer_that_reconnects_first -- --ignored`.
    /// The rules themselves are tested in `unstick`.
    #[test]
    #[ignore = "45 s, and it depends on iroh's own timers"]
    fn a_peer_that_reconnects_first_can_be_reached_again() {
        use crate::remote::peers::TrustedPeer;
        use crate::remote::registry::PeerRegistry;
        use crate::remote::unstick;
        use crate::repositories::fakes::InMemoryPeersRepository;

        let _ = tracing_subscriber::fmt().with_test_writer().try_init();
        let client_rt = rt();
        let (_map, relay_url, _relay) = client_rt
            .block_on(iroh::test_utils::run_relay_server())
            .unwrap();
        let book = Arc::new(MemoryLookup::new());
        let mut config = config(&relay_url);
        config.heartbeat.idle_timeout = Duration::from_secs(11);
        let me = LocalIdentity::ephemeral();
        let client = Arc::new(client_rt.block_on(bind_with(&me, &config, &book)));
        let me = client.local_id();
        let other = LocalIdentity::ephemeral();

        let registry = PeerRegistry::load(Arc::new(InMemoryPeersRepository::default()));
        registry
            .add_paired(TrustedPeer::newly_paired(other.id(), "Desk"))
            .unwrap();
        // Every connection the other Mac makes to us, in order.
        let (arrived, mut arrivals) = mpsc::unbounded_channel();
        client_rt.spawn({
            let (client, registry) = (Arc::clone(&client), registry.clone());
            async move {
                let on = std::sync::atomic::AtomicBool::new(true);
                while let Some(conn) = client.accept().await {
                    registry.admit(&conn, &on);
                    let _ = arrived.send(Arc::clone(&conn));
                    let registry = registry.clone();
                    tokio::spawn(async move {
                        conn.closed().await;
                        registry.release(&conn);
                    });
                }
            }
        });

        let (server_rt, server, their_link) = start_paired(&other, me, &config, &book);
        let link = PeerLink::spawn(
            client_rt.handle(),
            Arc::clone(&client) as _,
            other.id(),
            ReconnectPolicy::default(),
        );
        let within = |secs| Duration::from_secs(secs);
        let first = client_rt.block_on(async {
            let first = link.wait_connected().await.unwrap();
            assert_eq!(echo(&*first, b"one").await, b"one");
            let theirs = tokio::time::timeout(within(10), arrivals.recv()).await;
            theirs.expect("they connect to us too").unwrap();
            first
        });

        kill(server_rt, server);
        // Its connection must not say goodbye either.
        std::mem::forget(their_link);
        let (server_rt, server, their_link) = start_paired(&other, me, &config, &book);

        client_rt.block_on(async {
            let stuck = tokio::time::timeout(within(10), arrivals.recv()).await;
            let stuck = stuck.expect("the restarted Mac connects to us").unwrap();
            assert!(
                !first.is_closed(),
                "it must connect before we notice, or this shows nothing"
            );
            first.closed().await;

            // Without the repair: longer than a whole dial and its waits.
            tokio::time::sleep(within(20)).await;
            assert!(
                link.connection().is_none(),
                "the fault doesn't show: our dial got through"
            );
            assert!(!stuck.is_closed(), "they are still connected to us");
            assert!(stuck.path().is_none(), "the sign of the fault");

            let started = Instant::now();
            tokio::spawn(unstick::watch(
                link.subscribe(),
                link.redial(),
                registry.clone(),
                other.id(),
                within(2),
            ));
            let conn = tokio::time::timeout(within(20), link.wait_connected())
                .await
                .expect("still not reached")
                .unwrap();
            eprintln!("reached again after {:?}", started.elapsed());
            assert_eq!(echo(&*conn, b"two").await, b"two");
            assert!(stuck.is_closed());

            let again = tokio::time::timeout(within(10), arrivals.recv()).await;
            again.expect("they connect to us again").unwrap();
        });

        client_rt.block_on(link.shutdown());
        server_rt.block_on(their_link.shutdown());
        server_rt.block_on(server.shutdown());
        client_rt.block_on(client.shutdown());
    }
}
