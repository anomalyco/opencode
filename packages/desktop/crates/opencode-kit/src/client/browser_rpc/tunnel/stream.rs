//! Unified upstream stream abstraction (binary WebSocket [`MuxStream`] or legacy chunked RPC)
//! plus an explicit negotiated transport state machine and per-target `tunnel.grant` barrier for
//! [`super::proxy::TunnelProxy`].
//!
//! Matches `packages/gui-plugins/src/browser/network-machine.ts`: retries transient prewarm
//! failures (`Transport`, transient `Ticket` / 408 / 429 / 5xx) in-place with capped exponential
//! backoff (6 attempts), notifies `on_stream_closed` when transient retries exhaust or when a
//! ticket/handshake HTTP 400 or `Auth` race rejects the stale attachment so the host re-attaches
//! with a fresh `connection_id` and ticket instead of permanently wedging the proxy, and keeps
//! permanent infrastructure failures (`Tls`, `Blocked`, `Protocol`) non-downgrading and terminal.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use rune_core::time::Instant;

use super::super::http::AbortHandle;
use super::super::stream_mux::{ClientMux, MuxConfig, MuxStream, ReadOutcome};
use super::super::stream_wire::ResetCode;
use super::super::types::{
    LocationRef, MuxCloseInfo, RpcCallError, STREAM_CAPABILITY, STREAM_PROTOCOL_VERSION,
    TUNNEL_CHUNK_BYTES, TunnelRead, TunnelTarget, TunnelTicket, TunnelUpgradeError,
    TunnelUpgradeFailureKind,
};
use super::client::{PREWARM_WAIT_TIMEOUT, open_authenticated_websocket};
use super::diag::{
    TransportModeTag, TunnelDiag, TunnelDiagSink, UpgradePhase, classify_upgrade_cause,
    is_retryable_upgrade_error, prewarm_backoff,
};
use crate::client::Server;

const GRANT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PREWARM_ATTEMPTS: u32 = 6;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wait_until<'a, T>(cv: &Condvar, guard: std::sync::MutexGuard<'a, T>, until: Instant) -> Option<std::sync::MutexGuard<'a, T>> {
    let now = Instant::now();
    if now >= until {
        return None;
    }
    Some(cv.wait_timeout(guard, until.saturating_duration_since(now)).unwrap_or_else(PoisonError::into_inner).0)
}

/// Shared remote attachment RPC endpoint coordinates (`server`, `location`, `session_id`, `connection_id`).
struct AttachmentEndpoint {
    server: Server,
    location: LocationRef,
    session_id: String,
    connection_id: String,
}

impl AttachmentEndpoint {
    fn ticket(&self, abort: &AbortHandle) -> Result<TunnelTicket, TunnelUpgradeError> {
        self.server.browser_rpc_tunnel_ticket(
            &self.location, &self.session_id, &self.connection_id, STREAM_PROTOCOL_VERSION, abort,
        )
    }

    fn open_ws(&self, ticket: &TunnelTicket) -> Result<tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>, TunnelUpgradeError> {
        open_authenticated_websocket(&self.server, &self.location, &self.session_id, &self.connection_id, ticket)
    }

    fn grant(&self, target: &TunnelTarget, extra_ports: &[u16]) {
        self.server
            .browser_rpc_tunnel_grant(&self.location, &self.session_id, &self.connection_id, target, extra_ports)
            .ok();
    }

    fn open(&self, target: &TunnelTarget, abort: &AbortHandle) -> Result<String, RpcCallError> {
        self.server.browser_rpc_tunnel_open(&self.location, &self.session_id, &self.connection_id, target, abort)
    }

    fn read(&self, tunnel_id: &str, abort: &AbortHandle) -> Result<TunnelRead, RpcCallError> {
        self.server.browser_rpc_tunnel_read(&self.location, &self.session_id, &self.connection_id, tunnel_id, abort)
    }

    fn write(&self, tunnel_id: &str, data: &[u8], end: bool, abort: &AbortHandle) -> Result<(), RpcCallError> {
        self.server.browser_rpc_tunnel_write_abortable(
            &self.location, &self.session_id, &self.connection_id, tunnel_id, data, end, abort,
        )
    }

    fn close(&self, tunnel_id: &str) {
        self.server.browser_rpc_tunnel_close(&self.location, &self.session_id, &self.connection_id, tunnel_id).ok();
    }
}

/// Explicit negotiated transport state machine for one remote attachment.
enum TransportState {
    /// Waiting for `attached` capabilities.
    Pending,
    /// Prewarm worker is running attempt `attempt` (1-based).
    Prewarming { attempt: u32 },
    /// Transient prewarm failure; worker waits on `cv` until `next_at` before attempt `attempt + 1`.
    Retrying { attempt: u32, next_at: Instant },
    /// Prewarmed multiplexed binary WebSocket is live.
    Stream(Arc<ClientMux>),
    /// Permanent non-downgrading failure (or retries exhausted; never falls back to legacy RPC).
    Failed(TunnelUpgradeError),
    /// Server did not advertise `tunnel.ws.v1` or `OPENCODE_BROWSER_TUNNEL_TRANSPORT=legacy`.
    Legacy { advertised_stream: bool },
    /// Attachment disposed; no further prewarm or stream opens allowed.
    Disposed,
}

impl TransportState {
    fn tag(&self) -> TransportModeTag {
        match self {
            Self::Pending => TransportModeTag::Pending,
            Self::Prewarming { .. } => TransportModeTag::Prewarming,
            Self::Retrying { .. } => TransportModeTag::Retrying,
            Self::Stream(_) => TransportModeTag::Stream,
            Self::Failed(_) => TransportModeTag::Failed,
            Self::Legacy { .. } => TransportModeTag::Legacy,
            Self::Disposed => TransportModeTag::Disposed,
        }
    }

    fn advertises_stream(&self) -> bool {
        match self {
            Self::Prewarming { .. } | Self::Retrying { .. } | Self::Stream(_) | Self::Failed(_) => true,
            Self::Legacy { advertised_stream } => *advertised_stream,
            Self::Pending | Self::Disposed => false,
        }
    }
}

enum TransportEvent {
    Activate { server_advertised: bool, forced_legacy: bool },
    PrewarmAttemptFailed { attempt: u32, error: TunnelUpgradeError, now: Instant },
    RetryReady,
    StreamReady(Arc<ClientMux>),
    StreamClosed(MuxCloseInfo),
    Dispose,
}

enum TransportEffect {
    None,
    SpawnPrewarm,
    ScheduleRetry { delay: Duration },
    CloseMux(Arc<ClientMux>),
    NotifyStreamClosed(MuxCloseInfo),
}

/// Whether a terminal prewarm failure should emit `NotifyStreamClosed` so the host tears down
/// the stale attachment and re-attaches with a fresh `connection_id` and ticket instead of
/// leaving the loopback proxy permanently wedged in `TransportState::Failed`.
fn should_notify_stream_closed(err: &TunnelUpgradeError) -> bool {
    is_retryable_upgrade_error(err)
        || matches!(err.kind, TunnelUpgradeFailureKind::Ticket | TunnelUpgradeFailureKind::Auth)
        || err.status_code == Some(400)
}

fn step_transport(state: &mut TransportState, event: TransportEvent) -> TransportEffect {
    match event {
        TransportEvent::Activate { server_advertised, forced_legacy } => {
            if !matches!(*state, TransportState::Pending) {
                return TransportEffect::None;
            }
            if forced_legacy || !server_advertised {
                *state = TransportState::Legacy { advertised_stream: server_advertised };
                return TransportEffect::None;
            }
            *state = TransportState::Prewarming { attempt: 1 };
            TransportEffect::SpawnPrewarm
        }
        TransportEvent::PrewarmAttemptFailed { attempt, error, now } => {
            if !matches!(*state, TransportState::Prewarming { .. }) {
                return TransportEffect::None;
            }
            let retryable = is_retryable_upgrade_error(&error);
            if retryable && attempt < MAX_PREWARM_ATTEMPTS {
                let delay = prewarm_backoff(attempt);
                *state = TransportState::Retrying { attempt, next_at: now + delay };
                return TransportEffect::ScheduleRetry { delay };
            }
            let notify = should_notify_stream_closed(&error);
            let reason = error.message.clone();
            *state = TransportState::Failed(error);
            if notify {
                return TransportEffect::NotifyStreamClosed(MuxCloseInfo {
                    code: 1006,
                    replaced: false,
                    reason,
                });
            }
            TransportEffect::None
        }
        TransportEvent::RetryReady => {
            let TransportState::Retrying { attempt, .. } = *state else {
                return TransportEffect::None;
            };
            *state = TransportState::Prewarming { attempt: attempt.saturating_add(1) };
            TransportEffect::None
        }
        TransportEvent::StreamReady(mux) => {
            if matches!(*state, TransportState::Disposed) {
                return TransportEffect::CloseMux(mux);
            }
            *state = TransportState::Stream(mux);
            TransportEffect::None
        }
        TransportEvent::StreamClosed(info) => {
            if matches!(*state, TransportState::Disposed) {
                return TransportEffect::None;
            }
            let msg = if info.replaced {
                "Browser attachment was replaced.".to_owned()
            } else if info.reason.is_empty() {
                "Browser stream tunnel disconnected.".to_owned()
            } else {
                info.reason.clone()
            };
            *state = TransportState::Failed(TunnelUpgradeError::new(
                TunnelUpgradeFailureKind::Transport,
                msg,
            ));
            TransportEffect::NotifyStreamClosed(info)
        }
        TransportEvent::Dispose => {
            let prev = std::mem::replace(state, TransportState::Disposed);
            match prev {
                TransportState::Stream(m) => TransportEffect::CloseMux(m),
                _ => TransportEffect::None,
            }
        }
    }
}

type StreamClosedSlot = Arc<Mutex<Option<Box<dyn FnOnce(MuxCloseInfo) + Send + 'static>>>>;

enum PrewarmAttempt {
    Connected(Arc<ClientMux>),
    Disposed,
    Failed(UpgradePhase, TunnelUpgradeError),
}

/// Thread-safe controller for negotiated transport state and per-target `tunnel.grant` gates.
pub(super) struct TransportController {
    endpoint: Arc<AttachmentEndpoint>,
    diag: Option<TunnelDiagSink>,
    prewarm_abort: AbortHandle,
    state: Mutex<TransportState>,
    cv: Condvar,
    grants: Mutex<BTreeMap<(String, u16), Arc<(Mutex<bool>, Condvar)>>>,
}

impl TransportController {
    pub fn new(
        server: Server,
        location: LocationRef,
        session_id: String,
        connection_id: String,
        diag: Option<TunnelDiagSink>,
    ) -> Self {
        Self {
            endpoint: Arc::new(AttachmentEndpoint { server, location, session_id, connection_id }),
            diag,
            prewarm_abort: AbortHandle::new(),
            state: Mutex::new(TransportState::Pending),
            cv: Condvar::new(),
            grants: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn emit_diag(&self, event: TunnelDiag) {
        if let Some(sink) = &self.diag {
            sink(event);
        }
    }

    pub fn mode_tag(&self) -> TransportModeTag { lock(&self.state).tag() }

    pub fn stream_active(&self) -> bool {
        let g = lock(&self.state);
        matches!(&*g, TransportState::Stream(m) if !m.is_closed())
    }

    pub fn advertises_stream(&self) -> bool { lock(&self.state).advertises_stream() }

    fn is_disposed(&self) -> bool {
        let g = lock(&self.state);
        matches!(*g, TransportState::Disposed)
    }

    fn step(&self, event: TransportEvent) -> TransportEffect {
        let effect = step_transport(&mut lock(&self.state), event);
        self.cv.notify_all();
        effect
    }

    /// Activates the negotiated transport once `attached` arrives (`network.ts:179-194`).
    pub fn activate(
        self: &Arc<Self>,
        capabilities: &[String],
        on_stream_ready: Box<dyn FnOnce() + Send + 'static>,
        on_stream_closed: Box<dyn FnOnce(MuxCloseInfo) + Send + 'static>,
        on_reset_pools: Arc<dyn Fn() + Send + Sync + 'static>,
    ) {
        let server_advertised = capabilities.iter().any(|c| c == STREAM_CAPABILITY);
        static FORCED_LEGACY: OnceLock<bool> = OnceLock::new();
        let forced_legacy = *FORCED_LEGACY.get_or_init(|| {
            std::env::var_os("OPENCODE_BROWSER_TUNNEL_TRANSPORT")
                .and_then(|v| v.into_string().ok())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("legacy"))
        });
        if matches!(
            self.step(TransportEvent::Activate { server_advertised, forced_legacy }),
            TransportEffect::SpawnPrewarm
        ) {
            let ctrl = self.clone();
            let closed_slot: StreamClosedSlot = Arc::new(Mutex::new(Some(on_stream_closed)));
            let spawn_slot = closed_slot.clone();
            let spawn_pools = on_reset_pools.clone();
            if let Err(err) = std::thread::Builder::new()
                .name("browser-tunnel-prewarm".into())
                .spawn(move || {
                    ctrl.run_prewarm_loop(on_stream_ready, closed_slot, on_reset_pools);
                })
            {
                let upgrade_err = TunnelUpgradeError::new(
                    TunnelUpgradeFailureKind::Transport,
                    format!("Failed to spawn browser tunnel prewarm thread: {err}"),
                );
                if let TransportEffect::NotifyStreamClosed(info) = self.step(
                    TransportEvent::PrewarmAttemptFailed {
                        attempt: MAX_PREWARM_ATTEMPTS,
                        error: upgrade_err,
                        now: Instant::now(),
                    },
                ) {
                    spawn_pools();
                    if let Some(cb) = lock(&spawn_slot).take() {
                        cb(info);
                    }
                }
            }
        }
    }

    fn run_prewarm_loop(
        self: &Arc<Self>,
        on_stream_ready: Box<dyn FnOnce() + Send + 'static>,
        closed_slot: StreamClosedSlot,
        on_reset_pools: Arc<dyn Fn() + Send + Sync + 'static>,
    ) {
        let mut ready_cb = Some(on_stream_ready);
        loop {
            let attempt = {
                let g = lock(&self.state);
                match *g {
                    TransportState::Prewarming { attempt } => attempt,
                    _ => return,
                }
            };
            self.emit_diag(TunnelDiag::PrewarmStarted { attempt });
            match self.attempt_prewarm_once(&closed_slot, &on_reset_pools) {
                PrewarmAttempt::Disposed => return,
                PrewarmAttempt::Connected(mux) => {
                    if let TransportEffect::CloseMux(m) = self.step(TransportEvent::StreamReady(mux)) {
                        m.close(1000, "desktop detached");
                        return;
                    }
                    self.emit_diag(TunnelDiag::PrewarmSucceeded { attempt });
                    if let Some(cb) = ready_cb.take() {
                        cb();
                    }
                    return;
                }
                PrewarmAttempt::Failed(phase, err) => {
                    let (kind, status) = (err.kind, err.status_code);
                    let cause = classify_upgrade_cause(kind, status, &err.message);
                    let retryable = is_retryable_upgrade_error(&err);
                    let effect = {
                        let mut g = lock(&self.state);
                        if matches!(*g, TransportState::Disposed) {
                            return;
                        }
                        step_transport(&mut g, TransportEvent::PrewarmAttemptFailed { attempt, error: err, now: Instant::now() })
                    };
                    self.cv.notify_all();
                    match effect {
                        TransportEffect::ScheduleRetry { delay } => {
                            self.emit_diag(TunnelDiag::PrewarmRetrying {
                                attempt,
                                max_attempts: MAX_PREWARM_ATTEMPTS,
                                delay_ms: delay.as_millis() as u64,
                                kind,
                                phase,
                                status,
                                cause,
                            });
                            if !self.wait_until_retry_or_disposed() {
                                return;
                            }
                            let _ = self.step(TransportEvent::RetryReady);
                        }
                        other => {
                            self.emit_diag(TunnelDiag::PrewarmFailed { attempt, kind, phase, status, cause, retryable });
                            if let TransportEffect::NotifyStreamClosed(info) = other {
                                on_reset_pools();
                                let cb = lock(&closed_slot).take();
                                if let Some(cb) = cb {
                                    cb(info);
                                }
                            }
                            return;
                        }
                    }
                }
            }
        }
    }

    fn wait_until_retry_or_disposed(&self) -> bool {
        let mut g = lock(&self.state);
        while let TransportState::Retrying { next_at, .. } = *g {
            let Some(next) = wait_until(&self.cv, g, next_at) else { return true };
            g = next;
        }
        false
    }

    fn attempt_prewarm_once(
        self: &Arc<Self>,
        closed_slot: &StreamClosedSlot,
        on_reset_pools: &Arc<dyn Fn() + Send + Sync + 'static>,
    ) -> PrewarmAttempt {
        let issued = match self.endpoint.ticket(&self.prewarm_abort) {
            Ok(t) => t,
            Err(err) => {
                return if self.prewarm_abort.is_aborted() {
                    PrewarmAttempt::Disposed
                } else {
                    PrewarmAttempt::Failed(UpgradePhase::Ticket, err)
                };
            }
        };
        if self.is_disposed() {
            return PrewarmAttempt::Disposed;
        }
        let ws = match self.endpoint.open_ws(&issued) {
            Ok(ws) => ws,
            Err(err) => {
                return if self.prewarm_abort.is_aborted() {
                    PrewarmAttempt::Disposed
                } else {
                    PrewarmAttempt::Failed(UpgradePhase::Handshake, err)
                };
            }
        };
        if self.is_disposed() {
            return PrewarmAttempt::Disposed;
        }

        let ctrl_closed = self.clone();
        let reset_pools = on_reset_pools.clone();
        let slot = closed_slot.clone();
        match ClientMux::spawn(
            ws,
            MuxConfig::default(),
            Box::new(move |info| {
                reset_pools();
                ctrl_closed.emit_diag(TunnelDiag::StreamClosed { code: info.code, replaced: info.replaced });
                if let TransportEffect::NotifyStreamClosed(notify_info) =
                    ctrl_closed.step(TransportEvent::StreamClosed(info))
                {
                    let cb = lock(&slot).take();
                    if let Some(cb) = cb {
                        cb(notify_info);
                    }
                }
            }),
        ) {
            Ok(mux) => PrewarmAttempt::Connected(mux),
            Err(msg) => PrewarmAttempt::Failed(
                UpgradePhase::MuxSpawn,
                TunnelUpgradeError::new(TunnelUpgradeFailureKind::Transport, msg),
            ),
        }
    }

    /// Fires `tunnel.grant` on a worker thread and installs a short per-origin gate so any
    /// immediate proxy connect to `(host, port)` waits for the grant before sending `OPEN`.
    pub fn grant_private_target(self: &Arc<Self>, target: TunnelTarget, extra_ports: Vec<u16>) {
        if !self.advertises_stream() {
            return;
        }
        let key = (target.host.to_ascii_lowercase(), target.port);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        lock(&self.grants).insert(key.clone(), gate.clone());
        let ctrl = self.clone();
        let spawn_key = key.clone();
        let spawn_gate = gate.clone();
        if std::thread::Builder::new()
            .name("browser-tunnel-grant".into())
            .spawn(move || {
                ctrl.endpoint.grant(&target, &extra_ports);
                let (done_lock, cv) = &*spawn_gate;
                *lock(done_lock) = true;
                cv.notify_all();
                let mut map = lock(&ctrl.grants);
                if map.get(&spawn_key).is_some_and(|cur| Arc::ptr_eq(cur, &spawn_gate)) {
                    map.remove(&spawn_key);
                }
            })
            .is_err()
        {
            let (done_lock, cv) = &*gate;
            *lock(done_lock) = true;
            cv.notify_all();
            let mut map = lock(&self.grants);
            if map.get(&key).is_some_and(|cur| Arc::ptr_eq(cur, &gate)) {
                map.remove(&key);
            }
        }
    }

    fn wait_pending_grant(&self, target: &TunnelTarget, abort: &AbortHandle) {
        let key = (target.host.to_ascii_lowercase(), target.port);
        let gate = lock(&self.grants).get(&key).cloned();
        let Some(gate) = gate else { return };
        let deadline = Instant::now() + GRANT_WAIT_TIMEOUT;
        let mut abort_lease = None;
        let (done_lock, cv) = &*gate;
        let mut done = lock(done_lock);
        while !*done && !abort.is_aborted() {
            if abort_lease.is_none() {
                let weak = Arc::downgrade(&gate);
                let Some(lease) = abort.register_waiter(move || {
                    if let Some(gate) = weak.upgrade() {
                        drop(lock(&gate.0));
                        gate.1.notify_all();
                    }
                }) else {
                    break;
                };
                abort_lease = Some(lease);
            }
            let Some(next) = wait_until(cv, done, deadline) else { break };
            done = next;
        }
    }

    /// Opens one upstream stream via the negotiated transport (waiting up to 15 s while
    /// `Pending`, `Prewarming`, or `Retrying`).
    pub fn open_stream(self: &Arc<Self>, target: &TunnelTarget, abort: &AbortHandle) -> Result<UpstreamStream, String> {
        self.wait_pending_grant(target, abort);
        let deadline = Instant::now() + PREWARM_WAIT_TIMEOUT;
        let chosen = {
            let mut abort_lease = None;
            let mut g = lock(&self.state);
            loop {
                if abort.is_aborted() {
                    return Err("Browser tunnel open was cancelled.".into());
                }
                match &*g {
                    TransportState::Disposed => return Err("Browser attachment is closed.".into()),
                    TransportState::Stream(mux) => break Ok(Some(mux.clone())),
                    TransportState::Legacy { .. } => break Ok(None),
                    TransportState::Failed(err) => break Err(err.message.clone()),
                    TransportState::Pending | TransportState::Prewarming { .. } | TransportState::Retrying { .. } => {
                        if abort_lease.is_none() {
                            let weak = Arc::downgrade(self);
                            let Some(lease) = abort.register_waiter(move || {
                                if let Some(ctrl) = weak.upgrade() {
                                    drop(lock(&ctrl.state));
                                    ctrl.cv.notify_all();
                                }
                            }) else {
                                return Err("Browser tunnel open was cancelled.".into());
                            };
                            abort_lease = Some(lease);
                        }
                        let Some(next) = wait_until(&self.cv, g, deadline) else {
                            return Err("Browser stream tunnel timed out while connecting.".into());
                        };
                        g = next;
                    }
                }
            }
        }?;

        match chosen {
            Some(mux) => mux.open_stream(target, abort).map(UpstreamStream::Mux),
            None => {
                let tunnel_id = self.endpoint.open(target, abort).map_err(|e| e.to_string())?;
                Ok(UpstreamStream::Legacy(LegacyStream::new(self.endpoint.clone(), tunnel_id)))
            }
        }
    }

    /// Cleanly detaches and closes any live [`ClientMux`] (`1000`, `"desktop detached"`).
    pub fn dispose(&self) {
        self.prewarm_abort.abort();
        if let TransportEffect::CloseMux(m) = self.step(TransportEvent::Dispose) {
            m.close(1000, "desktop detached");
        }
    }
}

/// Legacy RPC tunnel handle matching the [`UpstreamStream`] interface.
#[derive(Clone)]
pub(super) struct LegacyStream {
    inner: Arc<LegacyInner>,
}

struct LegacyInner {
    endpoint: Arc<AttachmentEndpoint>,
    tunnel_id: String,
    closed: AtomicBool,
    eof_seen: AtomicBool,
    read_buf: Mutex<(Vec<u8>, usize)>,
}

impl LegacyStream {
    fn new(endpoint: Arc<AttachmentEndpoint>, tunnel_id: String) -> Self {
        Self {
            inner: Arc::new(LegacyInner {
                endpoint,
                tunnel_id,
                closed: AtomicBool::new(false),
                eof_seen: AtomicBool::new(false),
                read_buf: Mutex::new((Vec::new(), 0)),
            }),
        }
    }

    fn read(&self, buf: &mut [u8], abort: &AbortHandle) -> Result<usize, String> {
        {
            let mut rb = lock(&self.inner.read_buf);
            if rb.1 < rb.0.len() {
                let take = (rb.0.len() - rb.1).min(buf.len());
                buf[..take].copy_from_slice(&rb.0[rb.1..rb.1 + take]);
                rb.1 += take;
                if rb.1 >= rb.0.len() {
                    rb.0.clear();
                    rb.1 = 0;
                }
                return Ok(take);
            }
        }
        if self.inner.eof_seen.load(Ordering::Acquire) {
            return Ok(0);
        }
        let chunk = self.inner.endpoint.read(&self.inner.tunnel_id, abort).map_err(|e| e.to_string())?;
        if chunk.eof {
            self.inner.eof_seen.store(true, Ordering::Release);
            if chunk.data.is_empty() {
                return Ok(0);
            }
        }
        let take = chunk.data.len().min(buf.len());
        buf[..take].copy_from_slice(&chunk.data[..take]);
        if take < chunk.data.len() {
            let mut rb = lock(&self.inner.read_buf);
            rb.0 = chunk.data;
            rb.1 = take;
        }
        Ok(take)
    }

    fn write_all(&self, data: &[u8], end: bool, abort: &AbortHandle) -> Result<(), String> {
        let send = |chunk: &[u8], last: bool| {
            self.inner.endpoint.write(&self.inner.tunnel_id, chunk, last, abort).map_err(|e| e.to_string())
        };
        if data.is_empty() {
            return send(&[], end);
        }
        let total = data.chunks(TUNNEL_CHUNK_BYTES).len();
        for (idx, chunk) in data.chunks(TUNNEL_CHUNK_BYTES).enumerate() {
            send(chunk, end && idx + 1 == total)?;
        }
        Ok(())
    }

    fn close(&self) { self.inner.close_once(); }

    fn is_reusable(&self) -> bool {
        !self.inner.closed.load(Ordering::Acquire) && !self.inner.eof_seen.load(Ordering::Acquire)
    }
}

impl LegacyInner {
    fn close_once(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.endpoint.close(&self.tunnel_id);
        }
    }
}

impl Drop for LegacyInner {
    fn drop(&mut self) { self.close_once(); }
}

/// Unified remote stream over either binary WebSocket [`MuxStream`] or legacy chunked RPC.
#[derive(Clone)]
pub(super) enum UpstreamStream {
    Mux(MuxStream),
    Legacy(LegacyStream),
}

impl UpstreamStream {
    pub fn read(&self, buf: &mut [u8], abort: &AbortHandle) -> Result<usize, String> {
        match self {
            Self::Mux(m) => match m.read_timeout(buf, None, abort)? {
                ReadOutcome::Data(n) => Ok(n),
                ReadOutcome::Eof | ReadOutcome::TimedOut => Ok(0),
            },
            Self::Legacy(l) => l.read(buf, abort),
        }
    }

    pub fn write_all(&self, data: &[u8], abort: &AbortHandle) -> Result<(), String> {
        match self {
            Self::Mux(m) => m.write_all(data, abort),
            Self::Legacy(l) => l.write_all(data, false, abort),
        }
    }

    pub fn finish_write(&self, abort: &AbortHandle) -> Result<(), String> {
        match self {
            Self::Mux(m) => m.finish_write(abort),
            Self::Legacy(l) => l.write_all(&[], true, abort),
        }
    }

    pub fn is_reusable(&self) -> bool {
        match self {
            Self::Mux(m) => m.is_reusable(),
            Self::Legacy(l) => l.is_reusable(),
        }
    }

    pub fn close_or_reset(&self) {
        match self {
            Self::Mux(m) => m.reset(ResetCode::Cancelled, ""),
            Self::Legacy(l) => l.close(),
        }
    }
}
