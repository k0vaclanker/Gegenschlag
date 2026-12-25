//! Loopback-only HTTP listener that receives GSI POST payloads from CS2.
//!
//! Adapted from `cs2-gsi` (MIT OR Apache-2.0) with Gegenschlag changes:
//! constant-time auth validation (default required), bounded raw payload tap
//! (`RawGsiPayload`) so the HTTP response never blocks on disk I/O, loopback
//! address enforcement, and counters/status instead of an event dispatcher.

use crate::error::{Error, Result};
use crate::model::GameState;
use crate::security::token_matches;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use parking_lot::RwLock;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, error, instrument, trace, warn};

const BIND_RETRY_DELAY: Duration = Duration::from_millis(250);
const BIND_RETRY_ATTEMPTS: usize = 3;

/// Hard cap on POST body size (1 MiB).
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

/// Default bounded raw payload channel capacity.
pub const DEFAULT_QUEUE_CAPACITY: usize = 256;

/// Configuration for the GSI listener.
#[derive(Debug, Clone)]
pub struct ListenerConfig {
    /// Loopback bind address.
    pub addr: SocketAddr,
    /// Require a matching `auth.token` on every payload (default true).
    pub require_auth: bool,
    /// Expected auth token; required when `require_auth` is true.
    pub auth_token: Option<String>,
    /// Maximum accepted body size.
    pub max_body_bytes: usize,
}

impl ListenerConfig {
    /// Config bound to `127.0.0.1:<port>`.
    pub fn loopback(port: u16, require_auth: bool, auth_token: Option<String>) -> Self {
        Self {
            addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            require_auth,
            auth_token,
            max_body_bytes: MAX_BODY_BYTES,
        }
    }
}

/// Raw payload delivered to the engine over a bounded channel.
#[derive(Clone, Debug)]
pub struct RawGsiPayload {
    /// Epoch milliseconds when the listener accepted the payload.
    pub received_at_ms: u64,
    /// Exact raw request body bytes received from CS2.
    pub raw: Bytes,
    /// Parsed tolerant model.
    pub state: GameState,
}

/// Snapshot of listener counters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListenerStatsSnapshot {
    /// Accepted payloads (auth passed, parsed).
    pub accepted: u64,
    /// Payloads rejected for missing/wrong auth token.
    pub auth_rejected: u64,
    /// Payloads rejected for malformed JSON.
    pub malformed: u64,
    /// Payloads rejected for exceeding body cap/read errors.
    pub payload_too_large: u64,
    /// Accepted payloads dropped because the raw queue was full.
    pub queue_dropped: u64,
    /// Epoch ms of the last accepted payload (0 = none).
    pub last_payload_at_ms: u64,
}

#[derive(Default)]
struct ListenerStats {
    accepted: AtomicU64,
    auth_rejected: AtomicU64,
    malformed: AtomicU64,
    payload_too_large: AtomicU64,
    queue_dropped: AtomicU64,
    last_payload_at_ms: AtomicU64,
}

impl ListenerStats {
    fn snapshot(&self) -> ListenerStatsSnapshot {
        ListenerStatsSnapshot {
            accepted: self.accepted.load(Ordering::Relaxed),
            auth_rejected: self.auth_rejected.load(Ordering::Relaxed),
            malformed: self.malformed.load(Ordering::Relaxed),
            payload_too_large: self.payload_too_large.load(Ordering::Relaxed),
            queue_dropped: self.queue_dropped.load(Ordering::Relaxed),
            last_payload_at_ms: self.last_payload_at_ms.load(Ordering::Relaxed),
        }
    }
}

struct Shared {
    cfg: ListenerConfig,
    tx: mpsc::Sender<RawGsiPayload>,
    stats: Arc<ListenerStats>,
}

/// Cheap-to-clone handle to the GSI listener.
#[derive(Clone)]
pub struct GameStateListener {
    addr: SocketAddr,
    shared: Arc<Shared>,
    runtime: Arc<RwLock<RuntimeHandle>>,
}

#[derive(Default)]
struct RuntimeHandle {
    shutdown_tx: Option<oneshot::Sender<()>>,
    join: Option<JoinHandle<Result<()>>>,
    bound_addr: Option<SocketAddr>,
}

/// Create a compatible bounded raw payload channel pair.
pub fn raw_payload_channel(
    capacity: usize,
) -> (mpsc::Sender<RawGsiPayload>, mpsc::Receiver<RawGsiPayload>) {
    mpsc::channel(capacity.max(1))
}

impl GameStateListener {
    /// Create a listener bound to `cfg.addr` (must be loopback).
    ///
    /// Payloads that pass auth/parse are delivered through `tx`; if `tx` is
    /// full they are dropped and counted (never blocking the HTTP response).
    pub fn new(cfg: ListenerConfig, tx: mpsc::Sender<RawGsiPayload>) -> Result<Self> {
        if !cfg.addr.ip().is_loopback() {
            return Err(Error::Config(format!(
                "GSI listener must bind a loopback address, got {}",
                cfg.addr
            )));
        }
        if cfg.require_auth
            && cfg
                .auth_token
                .as_deref()
                .map(|t| t.is_empty())
                .unwrap_or(true)
        {
            return Err(Error::Config(
                "require_auth is true but no auth token is configured".to_string(),
            ));
        }
        if cfg.max_body_bytes == 0 {
            return Err(Error::Config("max_body_bytes must be > 0".to_string()));
        }
        Ok(Self {
            addr: cfg.addr,
            shared: Arc::new(Shared {
                cfg,
                tx,
                stats: Arc::new(ListenerStats::default()),
            }),
            runtime: Arc::new(RwLock::new(RuntimeHandle::default())),
        })
    }

    /// Convenience constructor for a loopback listener on `port`.
    pub fn loopback(
        port: u16,
        require_auth: bool,
        auth_token: Option<String>,
        tx: mpsc::Sender<RawGsiPayload>,
    ) -> Result<Self> {
        Self::new(ListenerConfig::loopback(port, require_auth, auth_token), tx)
    }

    /// Configured bind address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Actual bound socket address after a successful start.
    pub fn actual_addr(&self) -> Option<SocketAddr> {
        self.runtime.read().bound_addr
    }

    /// `true` while the serve loop is running.
    pub fn is_running(&self) -> bool {
        self.runtime.read().shutdown_tx.is_some()
    }

    /// Snapshot of counters.
    pub fn stats(&self) -> ListenerStatsSnapshot {
        self.shared.stats.snapshot()
    }

    /// Bind and start the background serve loop.
    pub async fn start(&self) -> Result<()> {
        self.start_with_fallbacks::<std::iter::Empty<SocketAddr>>(std::iter::empty())
            .await
    }

    /// Bind with optional fallback addresses if the primary is busy.
    pub async fn start_with_fallbacks<I>(&self, fallbacks: I) -> Result<()>
    where
        I: IntoIterator<Item = SocketAddr>,
    {
        if self.is_running() {
            return Err(Error::AlreadyStarted);
        }
        let addrs: Vec<SocketAddr> = std::iter::once(self.addr).chain(fallbacks).collect();
        let mut last_err: Option<io::Error> = None;
        let tcp = 'outer: {
            for (index, addr) in addrs.iter().enumerate() {
                if index > 0 && !addr.ip().is_loopback() {
                    return Err(Error::Config(format!(
                        "fallback GSI listener address must be loopback: {addr}"
                    )));
                }
                match bind_with_retry(*addr).await {
                    Ok(t) => break 'outer t,
                    Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                        debug!("address {addr} busy after retries, trying next fallback");
                        last_err = Some(e);
                    }
                    Err(e) => {
                        return Err(Error::Bind {
                            addr: addr.to_string(),
                            source: e,
                        });
                    }
                }
            }
            let source = last_err.unwrap_or_else(|| io::Error::other("no addresses to try"));
            return Err(Error::Bind {
                addr: self.addr.to_string(),
                source,
            });
        };
        let bound = tcp.local_addr()?;

        let shared = self.shared.clone();
        let (tx, rx) = oneshot::channel::<()>();
        let join = tokio::spawn(serve_loop(tcp, shared, rx));

        let mut rt = self.runtime.write();
        rt.shutdown_tx = Some(tx);
        rt.join = Some(join);
        rt.bound_addr = Some(bound);
        debug!("GSI listener bound at {bound}");
        Ok(())
    }

    /// Stop the serve loop and wait for it to finish.
    pub async fn stop(&self) -> Result<()> {
        let (tx, join) = {
            let mut rt = self.runtime.write();
            (rt.shutdown_tx.take(), rt.join.take())
        };
        let tx = tx.ok_or(Error::NotRunning)?;
        let _ = tx.send(());
        if let Some(handle) = join {
            match handle.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(e),
                Err(join_err) => warn!("listener join error: {join_err}"),
            }
        }
        self.runtime.write().bound_addr = None;
        Ok(())
    }
}

async fn bind_with_retry(addr: SocketAddr) -> io::Result<TcpListener> {
    let mut last_err: Option<io::Error> = None;
    for attempt in 0..BIND_RETRY_ATTEMPTS {
        match TcpListener::bind(addr).await {
            Ok(tcp) => return Ok(tcp),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                debug!(
                    "bind {addr} returned AddrInUse (attempt {}/{}), retrying",
                    attempt + 1,
                    BIND_RETRY_ATTEMPTS
                );
                last_err = Some(e);
                if attempt + 1 < BIND_RETRY_ATTEMPTS {
                    tokio::time::sleep(BIND_RETRY_DELAY).await;
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("bind retry exhausted")))
}

#[instrument(level = "debug", skip_all, fields(addr = %tcp.local_addr().map(|a| a.to_string()).unwrap_or_default()))]
async fn serve_loop(
    tcp: TcpListener,
    shared: Arc<Shared>,
    mut shutdown: oneshot::Receiver<()>,
) -> Result<()> {
    loop {
        tokio::select! {
            _ = &mut shutdown => {
                debug!("GSI listener shutdown signal received");
                return Ok(());
            }
            accepted = tcp.accept() => {
                let (stream, peer) = match accepted {
                    Ok(p) => p,
                    Err(e) => {
                        error!("accept error: {e}");
                        continue;
                    }
                };
                trace!("connection from {peer}");
                let shared = shared.clone();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let svc = service_fn(move |req| {
                        let shared = shared.clone();
                        async move { handle_request(req, shared).await }
                    });
                    if let Err(e) = http1::Builder::new()
                        .keep_alive(true)
                        .serve_connection(io, svc)
                        .await
                    {
                        trace!("connection {peer} closed: {e}");
                    }
                });
            }
        }
    }
}

async fn handle_request(
    req: Request<Incoming>,
    shared: Arc<Shared>,
) -> std::result::Result<Response<Full<Bytes>>, hyper::Error> {
    if req.method() != Method::POST {
        return Ok(reply(
            StatusCode::METHOD_NOT_ALLOWED,
            "only POST is supported",
        ));
    }

    let max = shared.cfg.max_body_bytes;
    let body = match Limited::new(req.into_body(), max).collect().await {
        Ok(c) => c.to_bytes(),
        Err(e) => {
            shared
                .stats
                .payload_too_large
                .fetch_add(1, Ordering::Relaxed);
            warn!("GSI body collect failed (cap {max} bytes): {e}");
            return Ok(reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload too large or read error",
            ));
        }
    };

    let state = match GameState::from_slice(&body) {
        Ok(state) => state,
        Err(e) => {
            shared.stats.malformed.fetch_add(1, Ordering::Relaxed);
            warn!("invalid GSI payload: {e}");
            return Ok(reply(StatusCode::BAD_REQUEST, "invalid payload"));
        }
    };

    if shared.cfg.require_auth {
        let expected = shared.cfg.auth_token.as_deref().unwrap_or("");
        let presented = state.auth.get("token");
        if !token_matches(presented, expected) {
            // Never log the presented or expected token or the payload.
            shared.stats.auth_rejected.fetch_add(1, Ordering::Relaxed);
            return Ok(reply(StatusCode::FORBIDDEN, "invalid auth token"));
        }
    }

    let received_at_ms = now_ms();
    let payload = RawGsiPayload {
        received_at_ms,
        raw: body,
        state,
    };
    if shared.tx.try_send(payload).is_err() {
        shared.stats.queue_dropped.fetch_add(1, Ordering::Relaxed);
        warn!("raw GSI payload queue full; dropping payload");
    }
    shared.stats.accepted.fetch_add(1, Ordering::Relaxed);
    shared
        .stats
        .last_payload_at_ms
        .store(received_at_ms, Ordering::Relaxed);
    Ok(reply(StatusCode::OK, ""))
}

fn reply(status: StatusCode, body: &'static str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .body(Full::new(Bytes::from_static(body.as_bytes())))
        .expect("static response builder cannot fail")
}

/// Current epoch milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn post(addr: SocketAddr, body: &[u8]) -> (u16, Vec<u8>) {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let head = format!(
            "POST / HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            addr,
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        let text = String::from_utf8_lossy(&buf);
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        (status, buf)
    }

    async fn get(addr: SocketAddr) -> u16 {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!("GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf)
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0)
    }

    fn payload_with_health(hp: i32, token: Option<&str>) -> String {
        let auth = token
            .map(|t| format!(r#","auth":{{"token":"{t}"}}"#))
            .unwrap_or_default();
        format!(
            r#"{{"provider":{{"name":"Counter-Strike 2","appid":"730","version":"14000","steamid":"76561198000000001"}},"player":{{"steamid":"76561198000000001","name":"alice","team":"CT","activity":"playing","state":{{"health":"{hp}","armor":"100","money":"800","equip_value":"800"}}}}{auth}}}"#
        )
    }

    #[tokio::test]
    async fn accepts_valid_auth_payload_and_taps_raw() {
        let (tx, mut rx) = raw_payload_channel(8);
        let listener = GameStateListener::loopback(0, true, Some("tok-123".into()), tx).unwrap();
        listener.start().await.unwrap();
        let addr = listener.actual_addr().unwrap();
        let (status, _) = post(addr, payload_with_health(100, Some("tok-123")).as_bytes()).await;
        assert_eq!(status, 200);
        let msg = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(String::from_utf8_lossy(&msg.raw).contains("\"health\":\"100\""));
        assert_eq!(msg.state.player.as_ref().unwrap().state.health, 100);
        assert_eq!(listener.stats().accepted, 1);
        assert!(listener.stats().last_payload_at_ms > 0);
        listener.stop().await.unwrap();
        assert!(!listener.is_running());
    }

    #[tokio::test]
    async fn rejects_missing_or_wrong_auth_without_queueing_or_mutation() {
        let (tx, mut rx) = raw_payload_channel(8);
        let listener =
            GameStateListener::loopback(0, true, Some("correct-token".into()), tx).unwrap();
        listener.start().await.unwrap();
        let addr = listener.actual_addr().unwrap();
        let (status_missing, _) = post(addr, payload_with_health(100, None).as_bytes()).await;
        let (status_wrong, _) = post(
            addr,
            payload_with_health(100, Some("wrong-token")).as_bytes(),
        )
        .await;
        assert_eq!(status_missing, 403);
        assert_eq!(status_wrong, 403);
        assert!(
            rx.try_recv().is_err(),
            "rejected payloads must not reach engine"
        );
        let stats = listener.stats();
        assert_eq!(stats.accepted, 0);
        assert_eq!(stats.auth_rejected, 2);
        assert_eq!(stats.last_payload_at_ms, 0);
        listener.stop().await.unwrap();
    }

    #[tokio::test]
    async fn fixture_mode_bypasses_auth() {
        let (tx, mut rx) = raw_payload_channel(8);
        let listener = GameStateListener::loopback(0, false, None, tx).unwrap();
        listener.start().await.unwrap();
        let addr = listener.actual_addr().unwrap();
        let (status, _) = post(addr, payload_with_health(100, None).as_bytes()).await;
        assert_eq!(status, 200);
        assert!(rx.try_recv().is_ok());
        listener.stop().await.unwrap();
    }

    #[tokio::test]
    async fn rejects_non_post_and_malformed_and_oversized() {
        let (tx, _rx) = raw_payload_channel(8);
        let cfg = ListenerConfig {
            max_body_bytes: 256,
            ..ListenerConfig::loopback(0, false, None)
        };
        let listener = GameStateListener::new(cfg, tx).unwrap();
        listener.start().await.unwrap();
        let addr = listener.actual_addr().unwrap();
        assert_eq!(get(addr).await, 405);
        let (status, _) = post(addr, b"{not json").await;
        assert_eq!(status, 400);
        let big = vec![b'x'; 300];
        let (status, _) = post(addr, &big).await;
        assert_eq!(status, 413);
        let stats = listener.stats();
        assert_eq!(stats.malformed, 1);
        assert_eq!(stats.payload_too_large, 1);
        assert_eq!(stats.accepted, 0);
        listener.stop().await.unwrap();
    }

    #[tokio::test]
    async fn queue_full_drops_without_blocking_response() {
        let (tx, _rx) = raw_payload_channel(1);
        let listener = GameStateListener::loopback(0, false, None, tx).unwrap();
        listener.start().await.unwrap();
        let addr = listener.actual_addr().unwrap();
        let (s1, _) = post(addr, payload_with_health(100, None).as_bytes()).await;
        let (s2, _) = post(addr, payload_with_health(90, None).as_bytes()).await;
        assert_eq!(s1, 200);
        assert_eq!(s2, 200);
        let stats = listener.stats();
        assert_eq!(stats.accepted, 2);
        assert_eq!(stats.queue_dropped, 1);
        listener.stop().await.unwrap();
    }

    #[tokio::test]
    async fn rejects_non_loopback_bind() {
        let (tx, _rx) = raw_payload_channel(1);
        let cfg = ListenerConfig {
            addr: SocketAddr::from(([0, 0, 0, 0], 0)),
            require_auth: false,
            auth_token: None,
            max_body_bytes: 1024,
        };
        let err = GameStateListener::new(cfg, tx).err().unwrap();
        assert!(matches!(err, Error::Config(_)));
    }

    #[tokio::test]
    async fn bind_conflict_surfaces_bounded_error() {
        let squatter = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let addr = squatter.local_addr().unwrap();
        let (tx, _rx) = raw_payload_channel(1);
        let listener = GameStateListener::loopback(addr.port(), false, None, tx).unwrap();
        let start = std::time::Instant::now();
        let err = listener.start().await.expect_err("port held");
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(matches!(err, Error::Bind { .. }));
        drop(squatter);
    }

    #[tokio::test]
    async fn fallback_picks_free_port() {
        let squatter = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let busy = squatter.local_addr().unwrap();
        let (tx, _rx) = raw_payload_channel(1);
        let listener = GameStateListener::loopback(busy.port(), false, None, tx).unwrap();
        listener
            .start_with_fallbacks([SocketAddr::from(([127, 0, 0, 1], 0))])
            .await
            .unwrap();
        let bound = listener.actual_addr().unwrap();
        assert_ne!(bound.port(), busy.port());
        assert_ne!(bound.port(), 0);
        listener.stop().await.unwrap();
    }
}
