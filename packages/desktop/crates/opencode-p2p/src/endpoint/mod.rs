//! Safe `P2pEndpoint` driver thread (thin host shim over `bp_ep_*`) and `P2pConn` handle.

mod drain;
mod driver;

use std::net::SocketAddrV4;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use polling::Poller;

use crate::codec::PathInfo;
use crate::crypto::Identity;
use crate::error::{CloseReason, DEFAULT_RELAY_URL, DEFAULT_STUN_ADDR, P2pError};
use crate::ffi::load_lib;
use crate::stream::P2pStream;

use self::driver::run_driver;

const DRIVER_STACK_BYTES: usize = 1024 * 1024;

static MONO_START: OnceLock<Instant> = OnceLock::new();

pub(crate) fn now_mono_ns() -> u64 {
    let elapsed = MONO_START.get_or_init(Instant::now).elapsed();
    1_000_000_000u64.saturating_add(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
}

#[allow(clippy::disallowed_methods)]
pub(crate) fn now_unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub(crate) type PairReply = Sender<Result<([u8; 32], Vec<u8>), P2pError>>;

pub(crate) enum DriverCmd {
    AddRelays {
        relays: Vec<String>,
    },
    WaitSignalReady {
        reply: Sender<Result<(), P2pError>>,
    },
    StunResolved {
        target: SocketAddrV4,
    },
    Dial {
        req_id: u64,
        peer_id: [u8; 32],
        protocol: String,
        timeout_ms: u64,
        endpoint_inner: Arc<EndpointInner>,
        reply: Sender<Result<P2pConn, P2pError>>,
    },
    CancelDial {
        req_id: u64,
    },
    DisconnectPeer {
        peer_id: [u8; 32],
        protocol: String,
    },
    PairStart {
        req_id: u64,
        token: String,
        role: String,
        name: String,
        platform: String,
        timeout_ms: u64,
        reply: PairReply,
    },
    CancelPair {
        req_id: u64,
    },
    OpenStream {
        conn_id: u64,
        conn_life: Arc<ConnLifetime>,
        reply: Sender<Result<P2pStream, P2pError>>,
    },
    FlushTx {
        conn_id: u64,
    },
    RxConsumed {
        conn_id: u64,
        stream_id: u16,
        bytes: u64,
    },
    CloseStream {
        conn_id: u64,
        stream_id: u16,
        evict: bool,
    },
    ResetStream {
        conn_id: u64,
        stream_id: u16,
        code: u16,
        evict: bool,
    },
    EvictStream {
        conn_id: u64,
        stream_id: u16,
    },
    CloseConn {
        conn_id: u64,
        abort_reason: Option<CloseReason>,
        done: Option<Sender<()>>,
    },
    DescribeConn {
        conn_id: u64,
        reply: Sender<Option<PathInfo>>,
    },
    Shutdown {
        done: Option<Sender<()>>,
    },
}

/// Shared lifetime token keeping the endpoint driver thread alive until all handles drop.
pub(crate) struct EndpointInner {
    pub(super) cmd_tx: Sender<DriverCmd>,
    pub(super) poller: Arc<Poller>,
    pub(super) identity: Identity,
    pub(super) stopped: Arc<AtomicBool>,
    pub(super) unusable: Arc<AtomicBool>,
    pub(super) next_req_id: AtomicU64,
}

impl Drop for EndpointInner {
    fn drop(&mut self) {
        self.cmd_tx.send(DriverCmd::Shutdown { done: None }).ok();
        self.poller.notify().ok();
    }
}

/// Shared lifetime token keeping a connection alive while its `P2pConn` or any `P2pStream` exists.
pub(crate) struct ConnLifetime {
    pub(super) conn_id: u64,
    pub(super) closed: Arc<AtomicBool>,
    pub(super) cmd_tx: Sender<DriverCmd>,
    pub(super) poller: Arc<Poller>,
    pub(super) _endpoint: Arc<EndpointInner>,
}

impl Drop for ConnLifetime {
    fn drop(&mut self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.cmd_tx
                .send(DriverCmd::CloseConn {
                    conn_id: self.conn_id,
                    abort_reason: Some(CloseReason::LocalClose),
                    done: None,
                })
                .ok();
            self.poller.notify().ok();
        }
    }
}

/// Handle to a running `blood-p2p` endpoint (one dedicated driver thread + UDP + relay WS).
#[derive(Clone)]
pub struct P2pEndpoint {
    inner: Arc<EndpointInner>,
}

impl P2pEndpoint {
    /// Starts a new `blood-p2p` endpoint authenticated with `client_seed` and connected to `relays`.
    ///
    /// Pass `stun_addr = None` to use [`DEFAULT_STUN_ADDR`] when `relays` uses only
    /// [`DEFAULT_RELAY_URL`] (skipped for custom relays), or `Some(String::new())` to explicitly
    /// disable STUN.
    pub fn bind(
        client_seed: [u8; 32],
        relays: Vec<String>,
        stun_addr: Option<String>,
    ) -> Result<Self, P2pError> {
        let lib = load_lib()?;
        let poller = Arc::new(Poller::new()?);
        let (cmd_tx, cmd_rx) = channel();
        let (boot_tx, boot_rx) = channel();

        let stopped = Arc::new(AtomicBool::new(false));
        let unusable = Arc::new(AtomicBool::new(false));
        let thread_stopped = Arc::clone(&stopped);
        let thread_unusable = Arc::clone(&unusable);
        let thread_poller = Arc::clone(&poller);
        let thread_cmd_tx = cmd_tx.clone();
        let stun = match stun_addr {
            Some(s) => (!s.trim().is_empty()).then_some(s),
            None => {
                let mut non_empty = relays.iter().map(|r| r.trim()).filter(|r| !r.is_empty()).peekable();
                let default_only = non_empty.peek().is_some()
                    && non_empty.all(|r| r.trim_end_matches('/') == DEFAULT_RELAY_URL);
                default_only.then(|| DEFAULT_STUN_ADDR.to_owned())
            }
        };

        std::thread::Builder::new()
            .name("opencode-p2p-driver".to_owned())
            .stack_size(DRIVER_STACK_BYTES)
            .spawn(move || {
                run_driver(
                    lib,
                    client_seed,
                    relays,
                    stun,
                    thread_poller,
                    thread_cmd_tx,
                    cmd_rx,
                    boot_tx,
                    thread_stopped,
                    thread_unusable,
                );
            })
            .map_err(|e| P2pError::ConnectFailed(format!("failed to spawn p2p driver: {e}")))?;

        let identity = boot_rx
            .recv()
            .map_err(|_| P2pError::ConnectFailed("p2p driver exited during startup".into()))??;

        Ok(Self {
            inner: Arc::new(EndpointInner {
                cmd_tx,
                poller,
                identity,
                stopped,
                unusable,
                next_req_id: AtomicU64::new(1),
            }),
        })
    }

    /// Public identity (`public_key` and hashed v2 `peer_id`) derived by `bp_ep_identity`.
    pub fn identity(&self) -> Identity {
        self.inner.identity
    }

    /// Raw 32-byte Ed25519 public key of this endpoint.
    pub fn public_key(&self) -> &[u8; 32] {
        &self.inner.identity.public_key
    }

    /// Hashed v2 32-byte `peer_id` of this endpoint.
    pub fn peer_id(&self) -> &[u8; 32] {
        &self.inner.identity.peer_id
    }

    /// True if this endpoint's driver thread has exited.
    pub fn is_stopped(&self) -> bool {
        self.inner.stopped.load(Ordering::Acquire)
    }

    /// True while the driver thread is alive and its signaling client has not entered a terminal
    /// fatal state (such as `duplicate_login` or `auth_failed`).
    pub fn is_usable(&self) -> bool {
        !self.inner.stopped.load(Ordering::Acquire) && !self.inner.unusable.load(Ordering::Acquire)
    }

    /// True if two handles refer to the same underlying endpoint driver.
    pub(crate) fn same_endpoint(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Merges newly requested relay URLs into this running endpoint's relay list.
    pub fn add_relays(&self, relays: &[String]) {
        if relays.is_empty() || !self.is_usable() {
            return;
        }
        if self.inner.cmd_tx.send(DriverCmd::AddRelays { relays: relays.to_vec() }).is_ok() {
            self.inner.poller.notify().ok();
        }
    }

    /// Aborts any in-flight or live connection matching `(peer_id, protocol)`.
    pub(crate) fn disconnect_peer(&self, peer_id: [u8; 32], protocol: &str) {
        if self
            .inner
            .cmd_tx
            .send(DriverCmd::DisconnectPeer { peer_id, protocol: protocol.to_owned() })
            .is_ok()
        {
            self.inner.poller.notify().ok();
        }
    }

    /// Flushes any pending close/abort frames and waits up to `timeout` for the driver to exit.
    pub fn shutdown_wait(&self, timeout: Duration) {
        let (tx, rx) = channel();
        if self.inner.cmd_tx.send(DriverCmd::Shutdown { done: Some(tx) }).is_ok() {
            self.inner.poller.notify().ok();
            rx.recv_timeout(timeout).ok();
        }
    }

    /// Waits until the signaling relay WebSocket is connected and authenticated.
    pub fn wait_signal_ready(&self, timeout: Duration) -> Result<(), P2pError> {
        let (tx, rx) = channel();
        self.inner
            .cmd_tx
            .send(DriverCmd::WaitSignalReady { reply: tx })
            .map_err(|_| P2pError::ConnectFailed("p2p driver stopped".into()))?;
        self.inner.poller.notify().ok();
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(RecvTimeoutError::Timeout) => Err(P2pError::Timeout("relay signal auth")),
            Err(RecvTimeoutError::Disconnected) => {
                Err(P2pError::ConnectFailed("p2p driver stopped".into()))
            }
        }
    }

    /// Runs `bp_ep_pair_start` (`pair_lookup` + dial + 1-RTT `TokenReq`/`TokenResp`) and returns
    /// `(host_peer_id, enroll_resp_body)`.
    pub(crate) fn pair_start(
        &self,
        token: &str,
        role: &str,
        name: &str,
        platform: &str,
        timeout: Duration,
    ) -> Result<([u8; 32], Vec<u8>), P2pError> {
        let req_id = self.inner.next_req_id.fetch_add(1, Ordering::Relaxed);
        let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX).max(1);
        let (tx, rx) = channel();
        self.inner
            .cmd_tx
            .send(DriverCmd::PairStart {
                req_id,
                token: token.to_owned(),
                role: role.to_owned(),
                name: name.to_owned(),
                platform: platform.to_owned(),
                timeout_ms,
                reply: tx,
            })
            .map_err(|_| P2pError::ConnectFailed("p2p driver stopped".into()))?;
        self.inner.poller.notify().ok();
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(RecvTimeoutError::Timeout) => {
                self.inner.cmd_tx.send(DriverCmd::CancelPair { req_id }).ok();
                self.inner.poller.notify().ok();
                Err(P2pError::Timeout("pair"))
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(P2pError::ConnectFailed("p2p driver stopped".into()))
            }
        }
    }

    /// Dials hashed v2 `peer_id` with ALPN `protocol` and waits until it reaches `Connected`.
    pub fn connect(
        &self,
        peer_id: [u8; 32],
        protocol: &str,
        timeout: Duration,
    ) -> Result<P2pConn, P2pError> {
        if timeout.is_zero() {
            return Err(P2pError::Timeout("p2p connect"));
        }
        let req_id = self.inner.next_req_id.fetch_add(1, Ordering::Relaxed);
        let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX).max(1);
        let (tx, rx) = channel();
        self.inner
            .cmd_tx
            .send(DriverCmd::Dial {
                req_id,
                peer_id,
                protocol: protocol.to_owned(),
                timeout_ms,
                endpoint_inner: Arc::clone(&self.inner),
                reply: tx,
            })
            .map_err(|_| P2pError::ConnectFailed("p2p driver stopped".into()))?;
        self.inner.poller.notify().ok();
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(RecvTimeoutError::Timeout) => {
                self.inner.cmd_tx.send(DriverCmd::CancelDial { req_id }).ok();
                self.inner.poller.notify().ok();
                Err(P2pError::Timeout("p2p connect"))
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(P2pError::ConnectFailed("p2p driver stopped".into()))
            }
        }
    }
}

/// Live authenticated `blood-p2p` connection to a single peer.
#[derive(Clone)]
pub struct P2pConn {
    pub(super) conn_id: u64,
    pub(super) peer_id: [u8; 32],
    pub(super) closed: Arc<AtomicBool>,
    pub(super) close_info: Arc<Mutex<Option<(CloseReason, bool)>>>,
    pub(super) active_streams: Arc<AtomicUsize>,
    pub(super) life: Arc<ConnLifetime>,
}

impl P2pConn {
    /// Hashed v2 32-byte `peer_id` of the remote peer.
    pub fn peer_id(&self) -> &[u8; 32] {
        &self.peer_id
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// True if two handles refer to the same underlying connection.
    pub(crate) fn same_conn(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.life, &other.life)
    }

    /// Number of currently tracked active streams on this connection.
    pub fn active_stream_count(&self) -> usize {
        self.active_streams.load(Ordering::Acquire)
    }

    pub fn close_reason(&self) -> Option<(CloseReason, bool)> {
        *self.close_info.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens a new 0-RTT bidirectional stream on this connection.
    pub fn open_stream(&self) -> Result<P2pStream, P2pError> {
        if self.is_closed() {
            let (reason, retryable) =
                self.close_reason().unwrap_or((CloseReason::LocalClose, false));
            return Err(P2pError::Closed { reason, retryable });
        }
        let (tx, rx) = channel();
        self.life
            .cmd_tx
            .send(DriverCmd::OpenStream {
                conn_id: self.conn_id,
                conn_life: Arc::clone(&self.life),
                reply: tx,
            })
            .map_err(|_| P2pError::Closed { reason: CloseReason::Shutdown, retryable: true })?;
        self.life.poller.notify().ok();
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(res) => res,
            Err(RecvTimeoutError::Timeout) => Err(P2pError::Timeout("open_stream")),
            Err(RecvTimeoutError::Disconnected) => {
                Err(P2pError::Closed { reason: CloseReason::Shutdown, retryable: true })
            }
        }
    }

    /// Returns the current active transport path and RTT, if still open.
    pub fn path_info(&self) -> Option<PathInfo> {
        if self.is_closed() {
            return None;
        }
        let (tx, rx) = channel();
        self.life
            .cmd_tx
            .send(DriverCmd::DescribeConn { conn_id: self.conn_id, reply: tx })
            .ok()?;
        self.life.poller.notify().ok();
        rx.recv_timeout(Duration::from_secs(1)).ok().flatten()
    }

    /// Begins graceful close of this connection.
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.life
                .cmd_tx
                .send(DriverCmd::CloseConn { conn_id: self.conn_id, abort_reason: None, done: None })
                .ok();
            self.life.poller.notify().ok();
        }
    }

    /// Immediately aborts this connection with `reason`.
    pub fn abort(&self, reason: CloseReason) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.life
                .cmd_tx
                .send(DriverCmd::CloseConn {
                    conn_id: self.conn_id,
                    abort_reason: Some(reason),
                    done: None,
                })
                .ok();
            self.life.poller.notify().ok();
        }
    }

    /// Aborts this connection, flushes the `ABORT` frame onto the transport, and waits up to
    /// `timeout` for the driver to finish evicting it without shutting down the shared endpoint.
    pub fn abort_and_wait(&self, reason: CloseReason, timeout: Duration) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let (tx, rx) = channel();
            if self
                .life
                .cmd_tx
                .send(DriverCmd::CloseConn {
                    conn_id: self.conn_id,
                    abort_reason: Some(reason),
                    done: Some(tx),
                })
                .is_ok()
            {
                self.life.poller.notify().ok();
                rx.recv_timeout(timeout).ok();
            }
        }
    }
}