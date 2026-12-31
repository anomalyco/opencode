//! Upstream binary WebSocket [`MuxStream`] transport controller plus an explicit transport state
//! machine and per-target `tunnel/grant` barrier for [`super::proxy::TunnelProxy`].
//!
//! Targets the per-server browser tunnel endpoints (`/api/experimental/browser/tunnel/{token,grant}`
//! and `GET /api/experimental/browser/tunnel`). Retries transient prewarm failures (`Transport`,
//! transient `Ticket` / 408 / 429 / 5xx) in-place with capped exponential backoff (6 attempts),
//! notifies `on_stream_closed` when transient retries exhaust or when a ticket/handshake HTTP 400
//! or `Auth` race rejects the connection so the host rotates with a fresh `connection_id` and
//! ticket, and keeps permanent infrastructure failures (`Tls`, `Blocked`, `Protocol`) terminal.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use rune_core::time::Instant;

use super::super::http::AbortHandle;
use super::super::stream_mux::{ClientMux, MuxConfig, MuxStream, ReadOutcome};
use super::super::stream_wire::ResetCode;
use super::super::types::{
    MuxCloseInfo, STREAM_PROTOCOL_VERSION, TunnelTarget, TunnelTicket, TunnelUpgradeError,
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

fn wait_until<'a, T>(
    cv: &Condvar,
    guard: std::sync::MutexGuard<'a, T>,
    until: Instant,
) -> Option<std::sync::MutexGuard<'a, T>> {
    let now = Instant::now();
    if now >= until {
        return None;
    }
    Some(
        cv.wait_timeout(guard, until.saturating_duration_since(now))
            .unwrap_or_else(PoisonError::into_inner)
            .0,
    )
}

/// Per-server remote browser tunnel endpoint coordinates (`server`, `connection_id`).
struct TunnelEndpoint {
    server: Server,
    connection_id: String,
}

impl TunnelEndpoint {
    fn ticket(&self, abort: &AbortHandle) -> Result<TunnelTicket, TunnelUpgradeError> {
        self.server
            .browser_rpc_tunnel_ticket(&self.connection_id, STREAM_PROTOCOL_VERSION, abort)
    }

    fn open_ws(
        &self,
        ticket: &TunnelTicket,
    ) -> Result<
        tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>,
        TunnelUpgradeError,
    > {
        open_authenticated_websocket(&self.server, &self.connection_id, ticket)
    }

    fn grant(&self, target: &TunnelTarget, extra_ports: &[u16]) {
        self.server
            .browser_rpc_tunnel_grant(&self.connection_id, target, extra_ports)
            .ok();
    }
}

/// Explicit transport state machine for one per-server tunnel connection.
enum TransportState {
    /// Waiting for `activate`.
    Pending,
    /// Prewarm worker is running attempt `attempt` (1-based).
    Prewarming { attempt: u32 },
    /// Transient prewarm failure; worker waits on `cv` until `next_at` before attempt `attempt + 1`.
    Retrying { attempt: u32, next_at: Instant },
    /// Prewarmed multiplexed binary WebSocket is live.
    Stream(Arc<ClientMux>),
    /// Permanent failure (or retries exhausted).
    Failed(TunnelUpgradeError),
    /// Connection disposed; no further prewarm or stream opens allowed.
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
            Self::Disposed => TransportModeTag::Disposed,
        }
    }

    fn can_grant(&self) -> bool {
        !matches!(self, Self::Pending | Self::Disposed | Self::Failed(_))
    }
}

enum TransportEvent {
    Activate,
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

fn should_notify_stream_closed(err: &TunnelUpgradeError) -> bool {
    is_retryable_upgrade_error(err)
        || matches!(err.kind, TunnelUpgradeFailureKind::Ticket | TunnelUpgradeFailureKind::Auth)
        || err.status_code == Some(400)
}

fn step_transport(state: &mut TransportState, event: TransportEvent) -> TransportEffect {
    match event {
        TransportEvent::Activate => {
            if !matches!(*state, TransportState::Pending) {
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
                "Browser tunnel connection was replaced.".to_owned()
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
type GrantGate = Arc<(Mutex<bool>, Condvar)>;

enum PrewarmAttempt {
    Connected(Arc<ClientMux>),
    Disposed,
    Failed(UpgradePhase, TunnelUpgradeError),
}

/// Thread-safe controller for per-server transport state and per-target `tunnel/grant` gates.
pub(super) struct TransportController {
    endpoint: Arc<TunnelEndpoint>,
    diag: Option<TunnelDiagSink>,
    prewarm_abort: AbortHandle,
    /// Set once `POST /api/experimental/browser/tunnel/token` succeeds so `tunnel/grant` waits
    /// until the server's `BrowserTunnelGateway` knows `connection_id`.
    ticket_issued: AtomicBool,
    state: Mutex<TransportState>,
    cv: Condvar,
    grants: Mutex<BTreeMap<(String, u16), GrantGate>>,
}

impl TransportController {
    pub fn new(server: Server, connection_id: String, diag: Option<TunnelDiagSink>) -> Self {
        Self {
            endpoint: Arc::new(TunnelEndpoint { server, connection_id }),
            diag,
            prewarm_abort: AbortHandle::new(),
            ticket_issued: AtomicBool::new(false),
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
        lock(&self.state).tag()
    }

    pub fn stream_active(&self) -> bool {
        let g = lock(&self.state);
        matches!(&*g, TransportState::Stream(m) if !m.is_closed())
    }

    fn is_disposed(&self) -> bool {
        let g = lock(&self.state);
        matches!(*g, TransportState::Disposed)
    }

    fn step(&self, event: TransportEvent) -> TransportEffect {
        let effect = step_transport(&mut lock(&self.state), event);
        self.cv.notify_all();
        effect
    }

    /// Starts prewarming the per-server binary WebSocket `ClientMux`.
    pub fn activate(
        self: &Arc<Self>,
        on_stream_ready: Box<dyn FnOnce() + Send + 'static>,
        on_stream_closed: Box<dyn FnOnce(MuxCloseInfo) + Send + 'static>,
        on_reset_pools: Arc<dyn Fn() + Send + Sync + 'static>,
    ) {
        if !matches!(self.step(TransportEvent::Activate), TransportEffect::SpawnPrewarm) {
            return;
        }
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
                let cb = lock(&spawn_slot).take();
                if let Some(cb) = cb {
                    cb(info);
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
                            let _ = self.step(TransportEvent::RetryReady);
                        }
                        other => {
                            self.emit_diag(TunnelDiag::PrewarmFailed {
                                attempt,
                                kind,
                                phase,
                                status,
                                cause,
                                retryable,
                            });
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

    fn wait_for_connection_registered(&self) -> bool {
        let deadline = Instant::now() + PREWARM_WAIT_TIMEOUT;
        let mut g = lock(&self.state);
        loop {
            if self.ticket_issued.load(Ordering::Acquire) {
                return !matches!(*g, TransportState::Disposed | TransportState::Failed(_));
            }
            match *g {
                TransportState::Stream(_) => return true,
                TransportState::Disposed | TransportState::Failed(_) => return false,
                TransportState::Pending | TransportState::Prewarming { .. } | TransportState::Retrying { .. } => {
                    let Some(next) = wait_until(&self.cv, g, deadline) else { return false };
                    g = next;
                }
            }
        }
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
        self.ticket_issued.store(true, Ordering::Release);
        self.cv.notify_all();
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

    /// Fires `POST /api/experimental/browser/tunnel/grant` on a worker thread (waiting until the
    /// initial ticket has registered `connection_id` on the server) and installs a short
    /// per-origin gate so any immediate proxy connect to `(host, port)` waits for the grant before
    /// sending `OPEN`.
    pub fn grant_private_target(self: &Arc<Self>, target: TunnelTarget, extra_ports: Vec<u16>) {
        if !lock(&self.state).can_grant() {
            return;
        }
        let key = (target.host.to_ascii_lowercase(), target.port);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        lock(&self.grants).insert(key.clone(), gate.clone());
        let ctrl = self.clone();
        let spawn_key = key.clone();
        let spawn_gate = gate.clone();
        let finish = |ctrl: &TransportController, k: &(String, u16), g: &Arc<(Mutex<bool>, Condvar)>| {
            let (done_lock, cv) = &**g;
            *lock(done_lock) = true;
            cv.notify_all();
            let mut map = lock(&ctrl.grants);
            if map.get(k).is_some_and(|cur| Arc::ptr_eq(cur, g)) {
                map.remove(k);
            }
        };
        if std::thread::Builder::new()
            .name("browser-tunnel-grant".into())
            .spawn(move || {
                if ctrl.wait_for_connection_registered() {
                    ctrl.endpoint.grant(&target, &extra_ports);
                }
                finish(&ctrl, &spawn_key, &spawn_gate);
            })
            .is_err()
        {
            finish(self, &key, &gate);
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

    /// Opens one upstream stream via the binary WebSocket multiplexer (waiting up to 15 s while
    /// `Pending`, `Prewarming`, or `Retrying`).
    pub fn open_stream(
        self: &Arc<Self>,
        target: &TunnelTarget,
        abort: &AbortHandle,
    ) -> Result<UpstreamStream, String> {
        self.wait_pending_grant(target, abort);
        let deadline = Instant::now() + PREWARM_WAIT_TIMEOUT;
        let mux = {
            let mut abort_lease = None;
            let mut g = lock(&self.state);
            loop {
                if abort.is_aborted() {
                    return Err("Browser tunnel open was cancelled.".into());
                }
                match &*g {
                    TransportState::Disposed => return Err("Browser tunnel is closed.".into()),
                    TransportState::Stream(mux) => break Ok(mux.clone()),
                    TransportState::Failed(err) => break Err(err.message.clone()),
                    TransportState::Pending
                    | TransportState::Prewarming { .. }
                    | TransportState::Retrying { .. } => {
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

        mux.open_stream(target, abort).map(UpstreamStream::Mux)
    }

    /// Cleanly detaches and closes any live [`ClientMux`] (`1000`, `"desktop detached"`).
    pub fn dispose(&self) {
        self.prewarm_abort.abort();
        if let TransportEffect::CloseMux(m) = self.step(TransportEvent::Dispose) {
            m.close(1000, "desktop detached");
        }
    }
}

/// Remote stream over the multiplexed binary WebSocket [`MuxStream`].
#[derive(Clone)]
pub(super) enum UpstreamStream {
    Mux(MuxStream),
}

impl UpstreamStream {
    pub fn read(&self, buf: &mut [u8], abort: &AbortHandle) -> Result<usize, String> {
        let Self::Mux(m) = self;
        match m.read_timeout(buf, None, abort)? {
            ReadOutcome::Data(n) => Ok(n),
            ReadOutcome::Eof | ReadOutcome::TimedOut => Ok(0),
        }
    }

    pub fn write_all(&self, data: &[u8], abort: &AbortHandle) -> Result<(), String> {
        let Self::Mux(m) = self;
        m.write_all(data, abort)
    }

    pub fn finish_write(&self, abort: &AbortHandle) -> Result<(), String> {
        let Self::Mux(m) = self;
        m.finish_write(abort)
    }

    pub fn is_reusable(&self) -> bool {
        let Self::Mux(m) = self;
        m.is_reusable()
    }

    pub fn close_or_reset(&self) {
        let Self::Mux(m) = self;
        m.reset(ResetCode::Cancelled, "");
    }
}
