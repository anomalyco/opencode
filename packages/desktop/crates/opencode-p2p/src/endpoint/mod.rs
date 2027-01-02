//! Safe `P2pEndpoint` driver thread, UDP/STUN/Signaling multiplexing, and `P2pConn` handle.

mod drain;
mod driver;

use std::net::SocketAddrV4;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use polling::Poller;

use crate::codec::PathInfo;
use crate::crypto::Identity;
use crate::error::{CloseReason, DEFAULT_STUN_ADDR, P2pError};
use crate::ffi::load_lib;
use crate::signal::PairFound;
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

pub(crate) enum DriverCmd {
    AddRelays {
        relays: Vec<String>,
    },
    WaitSignalReady {
        reply: Sender<Result<(), P2pError>>,
    },
    PairLookup {
        lookup_pub: [u8; 32],
        reply: Sender<Result<Option<PairFound>, P2pError>>,
    },
    StunResolved {
        target: SocketAddrV4,
    },
    Dial {
        conn_id: u64,
        server_pub: [u8; 32],
        protocol: String,
        endpoint_inner: Arc<EndpointInner>,
        reply: Sender<Result<P2pConn, P2pError>>,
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
    pub(super) public_key: [u8; 32],
    pub(super) stopped: Arc<AtomicBool>,
    pub(super) unusable: Arc<AtomicBool>,
    pub(super) next_conn_id: AtomicU64,
}

impl Drop for EndpointInner {
    fn drop(&mut self) {
        self.cmd_tx.send(DriverCmd::Shutdown { done: None }).ok();
        self.poller.notify().ok();
    }
}

/// Shared lifetime token keeping a `bp_conn` alive while its `P2pConn` or any `P2pStream` exists.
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
    pub fn bind(
        client_seed: [u8; 32],
        relays: Vec<String>,
        stun_addr: Option<String>,
    ) -> Result<Self, P2pError> {
        let lib = load_lib()?;
        let identity = Identity::from_seed(client_seed)?;
        let public_key = *identity.public_key();
        let poller = Arc::new(Poller::new()?);
        let (cmd_tx, cmd_rx) = channel();
        let (boot_tx, boot_rx) = channel();

        let stopped = Arc::new(AtomicBool::new(false));
        let unusable = Arc::new(AtomicBool::new(false));
        let thread_stopped = Arc::clone(&stopped);
        let thread_unusable = Arc::clone(&unusable);
        let thread_poller = Arc::clone(&poller);
        let thread_cmd_tx = cmd_tx.clone();
        let stun = stun_addr.or_else(|| {
            (!relays.is_empty()).then(|| DEFAULT_STUN_ADDR.to_owned())
        });
        std::thread::Builder::new()
            .name("opencode-p2p-driver".to_owned())
            .stack_size(DRIVER_STACK_BYTES)
            .spawn(move || {
                run_driver(
                    lib,
                    identity,
                    relays,
                    stun,
                    thread_poller,
                    thread_cmd_tx,
                    cmd_rx,
                    boot_tx,
                    thread_unusable,
                );
                thread_stopped.store(true, Ordering::Release);
            })
            .map_err(|e| P2pError::ConnectFailed(format!("failed to spawn p2p driver: {e}")))?;

        boot_rx
            .recv()
            .map_err(|_| P2pError::ConnectFailed("p2p driver exited during startup".into()))??;

        Ok(Self {
            inner: Arc::new(EndpointInner {
                cmd_tx,
                poller,
                public_key,
                stopped,
                unusable,
                next_conn_id: AtomicU64::new(1),
            }),
        })
    }

    pub fn public_key(&self) -> &[u8; 32] {
        &self.inner.public_key
    }

    /// True if this endpoint's driver thread has exited.
    pub fn is_stopped(&self) -> bool {
        self.inner.stopped.load(Ordering::Acquire)
    }

    /// True while the driver thread is alive and its signaling client has not entered a terminal
    /// fatal state (such as `duplicate_login`).
    pub fn is_usable(&self) -> bool {
        !self.inner.stopped.load(Ordering::Acquire) && !self.inner.unusable.load(Ordering::Acquire)
    }

    /// True if two handles refer to the same underlying endpoint driver.
    pub(crate) fn same_endpoint(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Merges newly requested relay URLs into this running endpoint's signaling candidate list.
    pub fn add_relays(&self, relays: &[String]) {
        if relays.is_empty() || !self.is_usable() {
            return;
        }
        if self.inner.cmd_tx.send(DriverCmd::AddRelays { relays: relays.to_vec() }).is_ok() {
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

    /// Waits until the signaling relay WebSocket is connected and Ed25519-authenticated.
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

    /// Queries a pairing rendezvous record on the authenticated relay.
    pub(crate) fn pair_lookup(
        &self,
        lookup_pub: [u8; 32],
        timeout: Duration,
    ) -> Result<Option<PairFound>, P2pError> {
        let (tx, rx) = channel();
        self.inner
            .cmd_tx
            .send(DriverCmd::PairLookup { lookup_pub, reply: tx })
            .map_err(|_| P2pError::ConnectFailed("p2p driver stopped".into()))?;
        self.inner.poller.notify().ok();
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(RecvTimeoutError::Timeout) => Err(P2pError::Timeout("pair_lookup")),
            Err(RecvTimeoutError::Disconnected) => {
                Err(P2pError::ConnectFailed("p2p driver stopped".into()))
            }
        }
    }

    /// Dials `server_pub` with ALPN `protocol` and waits until the connection reaches `Connected`.
    pub fn connect(
        &self,
        server_pub: [u8; 32],
        protocol: &str,
        timeout: Duration,
    ) -> Result<P2pConn, P2pError> {
        let deadline = Instant::now() + timeout;
        self.wait_signal_ready(timeout)?;
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(P2pError::Timeout("p2p connect"));
        }
        let conn_id = self.inner.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        self.inner
            .cmd_tx
            .send(DriverCmd::Dial {
                conn_id,
                server_pub,
                protocol: protocol.to_owned(),
                endpoint_inner: Arc::clone(&self.inner),
                reply: tx,
            })
            .map_err(|_| P2pError::ConnectFailed("p2p driver stopped".into()))?;
        self.inner.poller.notify().ok();
        match rx.recv_timeout(rem) {
            Ok(res) => res,
            Err(RecvTimeoutError::Timeout) => {
                self.inner
                    .cmd_tx
                    .send(DriverCmd::CloseConn {
                        conn_id,
                        abort_reason: Some(CloseReason::Aborted),
                        done: None,
                    })
                    .ok();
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
    pub(super) server_pub: [u8; 32],
    pub(super) closed: Arc<AtomicBool>,
    pub(super) close_info: Arc<Mutex<Option<(CloseReason, bool)>>>,
    pub(super) active_streams: Arc<std::sync::atomic::AtomicUsize>,
    pub(super) life: Arc<ConnLifetime>,
}

impl P2pConn {
    pub fn server_pub(&self) -> &[u8; 32] {
        &self.server_pub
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
