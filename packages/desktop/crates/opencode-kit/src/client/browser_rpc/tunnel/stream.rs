//! Unified upstream stream abstraction (binary WebSocket [`MuxStream`] or legacy chunked RPC)
//! plus an explicit negotiated transport state machine and per-target `tunnel.grant` barrier for
//! [`super::proxy::TunnelProxy`].
//!
//! Matches `packages/gui-plugins/src/browser/network-machine.ts`: retries transient prewarm
//! failures (`Transport`, transient `Ticket` / 408 / 429 / 5xx) in-place with capped exponential
//! backoff (6 attempts), notifies `on_stream_closed` if transient retries exhaust so the host can
//! re-register cleanly, and keeps permanent failures (`Auth`, `Tls`, `Blocked`, `Protocol`)
//! non-downgrading and terminal.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use rune_core::time::Instant;

use super::super::http::AbortHandle;
use super::super::stream_mux::{ClientMux, MuxConfig, MuxStream, ReadOutcome};
use super::super::stream_wire::ResetCode;
use super::super::types::{
    LocationRef, MuxCloseInfo, STREAM_CAPABILITY, STREAM_PROTOCOL_VERSION, TUNNEL_CHUNK_BYTES,
    TunnelTarget, TunnelUpgradeError, TunnelUpgradeFailureKind,
};
use super::client::{PREWARM_WAIT_TIMEOUT, open_authenticated_websocket};
use super::diag::{
    TransportModeTag, TunnelDiag, TunnelDiagSink, UpgradePhase, classify_upgrade_cause,
    is_retryable_upgrade_error, prewarm_backoff,
};
use crate::client::Server;

const GRANT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const MODE_WAIT_SLICE: Duration = Duration::from_millis(100);
const MAX_PREWARM_ATTEMPTS: u32 = 6;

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
            Self::Prewarming { .. }
            | Self::Retrying { .. }
            | Self::Stream(_)
            | Self::Failed(_) => true,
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
            *state = TransportState::Failed(error);
            if retryable {
                return TransportEffect::NotifyStreamClosed(MuxCloseInfo {
                    code: 1006,
                    replaced: false,
                    reason: String::new(),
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

/// Thread-safe controller for negotiated transport state and per-target `tunnel.grant` gates.
type StreamClosedSlot = Arc<Mutex<Option<Box<dyn FnOnce(MuxCloseInfo) + Send + 'static>>>>;

enum PrewarmAttempt {
    Connected(Arc<ClientMux>),
    Disposed,
    Failed(UpgradePhase, TunnelUpgradeError),
}

pub(super) struct TransportController {
    server: Server,
    location: LocationRef,
    session_id: String,
    connection_id: String,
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
            server,
            location,
            session_id,
            connection_id,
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

    pub fn mode_tag(&self) -> TransportModeTag {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).tag()
    }

    pub fn stream_active(&self) -> bool {
        let g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(&*g, TransportState::Stream(m) if !m.is_closed())
    }

    pub fn advertises_stream(&self) -> bool {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).advertises_stream()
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
        #[allow(clippy::disallowed_methods)]
        let forced_legacy = std::env::var("OPENCODE_BROWSER_TUNNEL_TRANSPORT")
            .ok()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("legacy"));
        let effect = {
            let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            step_transport(&mut g, TransportEvent::Activate { server_advertised, forced_legacy })
        };
        self.cv.notify_all();
        if matches!(effect, TransportEffect::SpawnPrewarm) {
            let ctrl = self.clone();
            std::thread::Builder::new()
                .name("browser-tunnel-prewarm".into())
                .spawn(move || {
                    ctrl.run_prewarm_loop(on_stream_ready, on_stream_closed, on_reset_pools);
                })
                .ok();
        }
    }

    fn run_prewarm_loop(
        self: &Arc<Self>,
        on_stream_ready: Box<dyn FnOnce() + Send + 'static>,
        on_stream_closed: Box<dyn FnOnce(MuxCloseInfo) + Send + 'static>,
        on_reset_pools: Arc<dyn Fn() + Send + Sync + 'static>,
    ) {
        let mut ready_cb = Some(on_stream_ready);
        let closed_slot: StreamClosedSlot = Arc::new(Mutex::new(Some(on_stream_closed)));
        loop {
            let attempt = match *self.state.lock().unwrap_or_else(PoisonError::into_inner) {
                TransportState::Prewarming { attempt } => attempt,
                _ => return,
            };
            self.emit_diag(TunnelDiag::PrewarmStarted { attempt });
            match self.attempt_prewarm_once(&closed_slot, &on_reset_pools) {
                PrewarmAttempt::Disposed => return,
                PrewarmAttempt::Connected(mux) => {
                    let effect = {
                        let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                        step_transport(&mut g, TransportEvent::StreamReady(mux))
                    };
                    self.cv.notify_all();
                    if let TransportEffect::CloseMux(m) = effect {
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
                    let kind = err.kind;
                    let status = err.status_code;
                    let cause = classify_upgrade_cause(kind, status, &err.message);
                    let retryable = is_retryable_upgrade_error(&err);
                    let effect = {
                        let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                        if matches!(*g, TransportState::Disposed) {
                            return;
                        }
                        step_transport(
                            &mut g,
                            TransportEvent::PrewarmAttemptFailed {
                                attempt,
                                error: err,
                                now: Instant::now(),
                            },
                        )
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
                            let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                            let _ = step_transport(&mut g, TransportEvent::RetryReady);
                            drop(g);
                            self.cv.notify_all();
                        }
                        TransportEffect::NotifyStreamClosed(info) => {
                            self.emit_diag(TunnelDiag::PrewarmFailed {
                                attempt,
                                kind,
                                phase,
                                status,
                                cause,
                                retryable,
                            });
                            if let Some(cb) = closed_slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
                                cb(info);
                            }
                            return;
                        }
                        _ => {
                            self.emit_diag(TunnelDiag::PrewarmFailed {
                                attempt,
                                kind,
                                phase,
                                status,
                                cause,
                                retryable,
                            });
                            return;
                        }
                    }
                }
            }
        }
    }

    fn wait_until_retry_or_disposed(&self) -> bool {
        let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while let TransportState::Retrying { next_at, .. } = *g {
            let now = Instant::now();
            if now >= next_at {
                return true;
            }
            let wait = next_at.saturating_duration_since(now).min(MODE_WAIT_SLICE);
            let (next, _) = self.cv.wait_timeout(g, wait).unwrap_or_else(PoisonError::into_inner);
            g = next;
        }
        false
    }

    fn attempt_prewarm_once(
        self: &Arc<Self>,
        closed_slot: &StreamClosedSlot,
        on_reset_pools: &Arc<dyn Fn() + Send + Sync + 'static>,
    ) -> PrewarmAttempt {
        let issued = match self.server.browser_rpc_tunnel_ticket(
            &self.location,
            &self.session_id,
            &self.connection_id,
            STREAM_PROTOCOL_VERSION,
            &self.prewarm_abort,
        ) {
            Ok(t) => t,
            Err(err) => {
                if self.prewarm_abort.is_aborted() {
                    return PrewarmAttempt::Disposed;
                }
                return PrewarmAttempt::Failed(UpgradePhase::Ticket, err);
            }
        };
        if matches!(*self.state.lock().unwrap_or_else(PoisonError::into_inner), TransportState::Disposed) {
            return PrewarmAttempt::Disposed;
        }
        let ws = match open_authenticated_websocket(
            &self.server,
            &self.location,
            &self.session_id,
            &self.connection_id,
            &issued,
        ) {
            Ok(ws) => ws,
            Err(err) => {
                if self.prewarm_abort.is_aborted() {
                    return PrewarmAttempt::Disposed;
                }
                return PrewarmAttempt::Failed(UpgradePhase::Handshake, err);
            }
        };
        if matches!(*self.state.lock().unwrap_or_else(PoisonError::into_inner), TransportState::Disposed) {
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
                ctrl_closed.emit_diag(TunnelDiag::StreamClosed {
                    code: info.code,
                    replaced: info.replaced,
                });
                let effect = {
                    let mut g = ctrl_closed.state.lock().unwrap_or_else(PoisonError::into_inner);
                    step_transport(&mut g, TransportEvent::StreamClosed(info))
                };
                ctrl_closed.cv.notify_all();
                if let TransportEffect::NotifyStreamClosed(notify_info) = effect
                    && let Some(cb) = slot.lock().unwrap_or_else(PoisonError::into_inner).take()
                {
                    cb(notify_info);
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
        self.grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone(), gate.clone());
        let ctrl = self.clone();
        std::thread::Builder::new()
            .name("browser-tunnel-grant".into())
            .spawn(move || {
                let _ = ctrl.server.browser_rpc_tunnel_grant(
                    &ctrl.location,
                    &ctrl.session_id,
                    &ctrl.connection_id,
                    &target,
                    &extra_ports,
                );
                let (lock, cv) = &*gate;
                *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
                cv.notify_all();
                let mut map = ctrl.grants.lock().unwrap_or_else(PoisonError::into_inner);
                if map.get(&key).is_some_and(|cur| Arc::ptr_eq(cur, &gate)) {
                    map.remove(&key);
                }
            })
            .ok();
    }

    fn wait_pending_grant(&self, target: &TunnelTarget, abort: &AbortHandle) {
        let key = (target.host.to_ascii_lowercase(), target.port);
        let gate = self
            .grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned();
        let Some(gate) = gate else { return };
        let deadline = Instant::now() + GRANT_WAIT_TIMEOUT;
        let (lock, cv) = &*gate;
        let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !*done && !abort.is_aborted() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let wait = deadline.saturating_duration_since(now).min(MODE_WAIT_SLICE);
            let (next, _) = cv.wait_timeout(done, wait).unwrap_or_else(PoisonError::into_inner);
            done = next;
        }
    }

    /// Opens one upstream stream via the negotiated transport (waiting up to 15 s while
    /// `Pending`, `Prewarming`, or `Retrying`).
    pub fn open_stream(
        &self,
        target: &TunnelTarget,
        abort: &AbortHandle,
    ) -> Result<UpstreamStream, String> {
        self.wait_pending_grant(target, abort);
        let deadline = Instant::now() + PREWARM_WAIT_TIMEOUT;
        let chosen = {
            let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if abort.is_aborted() {
                    return Err("Browser tunnel open was cancelled.".into());
                }
                match &*g {
                    TransportState::Disposed => return Err("Browser attachment is closed.".into()),
                    TransportState::Stream(mux) => break Ok(Some(mux.clone())),
                    TransportState::Legacy { .. } => break Ok(None),
                    TransportState::Failed(err) => break Err(err.message.clone()),
                    TransportState::Pending
                    | TransportState::Prewarming { .. }
                    | TransportState::Retrying { .. } => {
                        let now = Instant::now();
                        if now >= deadline {
                            return Err("Browser stream tunnel timed out while connecting.".into());
                        }
                        let wait = deadline.saturating_duration_since(now).min(MODE_WAIT_SLICE);
                        let (next, _) = self
                            .cv
                            .wait_timeout(g, wait)
                            .unwrap_or_else(PoisonError::into_inner);
                        g = next;
                    }
                }
            }
        }?;

        match chosen {
            Some(mux) => mux.open_stream(target, abort).map(UpstreamStream::Mux),
            None => {
                let tunnel_id = self
                    .server
                    .browser_rpc_tunnel_open(
                        &self.location,
                        &self.session_id,
                        &self.connection_id,
                        target,
                        abort,
                    )
                    .map_err(|e| e.to_string())?;
                Ok(UpstreamStream::Legacy(LegacyStream::new(
                    self.server.clone(),
                    self.location.clone(),
                    self.session_id.clone(),
                    self.connection_id.clone(),
                    tunnel_id,
                )))
            }
        }
    }

    /// Cleanly detaches and closes any live [`ClientMux`] (`1000`, `"desktop detached"`).
    pub fn dispose(&self) {
        self.prewarm_abort.abort();
        let effect = {
            let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            step_transport(&mut g, TransportEvent::Dispose)
        };
        self.cv.notify_all();
        if let TransportEffect::CloseMux(m) = effect {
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
    server: Server,
    location: LocationRef,
    session_id: String,
    connection_id: String,
    tunnel_id: String,
    closed: AtomicBool,
    eof_seen: AtomicBool,
    read_buf: Mutex<(Vec<u8>, usize)>,
}

impl LegacyStream {
    fn new(
        server: Server,
        location: LocationRef,
        session_id: String,
        connection_id: String,
        tunnel_id: String,
    ) -> Self {
        Self {
            inner: Arc::new(LegacyInner {
                server,
                location,
                session_id,
                connection_id,
                tunnel_id,
                closed: AtomicBool::new(false),
                eof_seen: AtomicBool::new(false),
                read_buf: Mutex::new((Vec::new(), 0)),
            }),
        }
    }

    fn read(&self, buf: &mut [u8], abort: &AbortHandle) -> Result<usize, String> {
        {
            let mut rb = self.inner.read_buf.lock().unwrap_or_else(PoisonError::into_inner);
            if rb.1 < rb.0.len() {
                let avail = rb.0.len() - rb.1;
                let take = avail.min(buf.len());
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
        let chunk = self
            .inner
            .server
            .browser_rpc_tunnel_read(
                &self.inner.location,
                &self.inner.session_id,
                &self.inner.connection_id,
                &self.inner.tunnel_id,
                abort,
            )
            .map_err(|e| e.to_string())?;
        if chunk.eof && chunk.data.is_empty() {
            self.inner.eof_seen.store(true, Ordering::Release);
            return Ok(0);
        }
        if chunk.eof {
            self.inner.eof_seen.store(true, Ordering::Release);
        }
        let take = chunk.data.len().min(buf.len());
        buf[..take].copy_from_slice(&chunk.data[..take]);
        if take < chunk.data.len() {
            let mut rb = self.inner.read_buf.lock().unwrap_or_else(PoisonError::into_inner);
            rb.0 = chunk.data;
            rb.1 = take;
        }
        Ok(take)
    }

    fn write_all(&self, data: &[u8], end: bool, abort: &AbortHandle) -> Result<(), String> {
        if data.is_empty() {
            return self
                .inner
                .server
                .browser_rpc_tunnel_write_abortable(
                    &self.inner.location,
                    &self.inner.session_id,
                    &self.inner.connection_id,
                    &self.inner.tunnel_id,
                    &[],
                    end,
                    abort,
                )
                .map_err(|e| e.to_string());
        }
        let total = data.chunks(TUNNEL_CHUNK_BYTES).len();
        for (idx, chunk) in data.chunks(TUNNEL_CHUNK_BYTES).enumerate() {
            let is_last = end && idx + 1 == total;
            self.inner
                .server
                .browser_rpc_tunnel_write_abortable(
                    &self.inner.location,
                    &self.inner.session_id,
                    &self.inner.connection_id,
                    &self.inner.tunnel_id,
                    chunk,
                    is_last,
                    abort,
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn close(&self) {
        if self.inner.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.inner.server.browser_rpc_tunnel_close(
            &self.inner.location,
            &self.inner.session_id,
            &self.inner.connection_id,
            &self.inner.tunnel_id,
        );
    }

    fn is_reusable(&self) -> bool {
        !self.inner.closed.load(Ordering::Acquire) && !self.inner.eof_seen.load(Ordering::Acquire)
    }
}

impl Drop for LegacyInner {
    fn drop(&mut self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self.server.browser_rpc_tunnel_close(
                &self.location,
                &self.session_id,
                &self.connection_id,
                &self.tunnel_id,
            );
        }
    }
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
