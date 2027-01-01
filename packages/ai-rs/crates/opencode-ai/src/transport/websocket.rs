//! WebSocket transport pool, direct executor, channel abstractions, and live `tokio-tungstenite`
//! connector (behind the `websocket` feature).
//!
//! Port of `packages/ai/src/route/transport/{websocket,websocket-channel,websocket-pool}.ts`.

use std::collections::{BTreeMap, HashMap};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_core::Stream;
use futures_util::StreamExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::error::{
    AiError, AiErrorReason, HttpContext, NetworkDelivery, NetworkPhase, NetworkRecovery, Result,
    TransportOperation, TransportType,
};
use crate::schema::options::Timeout;
use crate::schema::request::TextRequest;
pub use crate::transport::continuation::ChannelCheckpoint;
use crate::transport::ws_trait::{
    SplitWebSocketChannel, WebSocketChannel, WebSocketConnector, WebSocketFrame,
    WebSocketHandshake, WebSocketOptions, WebSocketSink, WsBoxFuture,
};

pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_ROTATE_AFTER: Duration = Duration::from_secs(55 * 60);
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Frames a pooled duplex socket reads ahead of a slow consumer before it stops reading.
pub(crate) const EXCHANGE_FRAME_BUFFER: usize = 128;
/// Consecutive exchanges lost to the socket before a sticky session stays on HTTP.
pub const MAX_STREAM_FAILURES: usize = 5;
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const OVERSIZED_BODY_PREFIX: usize = 2000;

/// Fallback policy when a WebSocket connection fails or rejects a request.
///
/// - `Sticky`: keeps a failed session on HTTP until it is closed.
/// - `Request`: falls back to HTTP for that request only and retries WebSocket next time.
/// - `Never`: surfaces the WebSocket failure without falling back to HTTP.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebSocketFallback {
    /// Sticky variant.
    #[default]
    Sticky,
    /// Request variant.
    Request,
    /// Never variant.
    Never,
}

/// Lifecycle events emitted by [`WebSocketPool`] to `on_event`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WebSocketEventType {
    /// Connect variant.
    Connect,
    /// Connect failure variant.
    ConnectFailure,
    /// Reuse variant.
    Reuse,
    /// Rotation variant.
    Rotation,
    /// Reconnect variant.
    Reconnect,
    /// Send variant.
    Send,
    /// Terminal variant.
    Terminal,
    /// Rejection variant.
    Rejection,
    /// Cancellation variant.
    Cancellation,
    /// Ambiguous delivery variant.
    AmbiguousDelivery,
    /// Protocol failure variant.
    ProtocolFailure,
    /// Fallback variant.
    Fallback,
    /// Close variant.
    Close,
}

impl WebSocketEventType {
    /// Return the canonical string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::ConnectFailure => "connect-failure",
            Self::Reuse => "reuse",
            Self::Rotation => "rotation",
            Self::Reconnect => "reconnect",
            Self::Send => "send",
            Self::Terminal => "terminal",
            Self::Rejection => "rejection",
            Self::Cancellation => "cancellation",
            Self::AmbiguousDelivery => "ambiguous-delivery",
            Self::ProtocolFailure => "protocol-failure",
            Self::Fallback => "fallback",
            Self::Close => "close",
        }
    }
}

/// Event delivered to [`WebSocketPoolSettings::on_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebSocketEvent {
    /// Event type.
    pub event_type: WebSocketEventType,
    /// Session.
    pub session: String,
    /// Attributes.
    pub attributes: BTreeMap<String, String>,
}

impl WebSocketEvent {
    /// Create a new `WebSocketEvent`.
    pub fn new(event_type: WebSocketEventType, session: impl Into<String>) -> Self {
        Self {
            event_type,
            session: session.into(),
            attributes: BTreeMap::new(),
        }
    }

    /// Set event attributes.
    pub fn attributes(mut self, attributes: BTreeMap<String, String>) -> Self {
        self.attributes = attributes;
        self
    }
}

/// Context passed to pool hooks (`on_handshake`, `on_send`, `on_receive`).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct WebSocketHookContext {
    /// Session.
    pub session: String,
    /// Request.
    pub request: Option<TextRequest>,
}

impl WebSocketHookContext {
    /// Create a new `WebSocketHookContext`.
    pub fn new(session: impl Into<String>) -> Self {
        Self {
            session: session.into(),
            request: None,
        }
    }

    /// Attach the associated request.
    pub fn request(mut self, request: TextRequest) -> Self {
        self.request = Some(request);
        self
    }
}

pub type HandshakeHook = Arc<
    dyn Fn(
            WebSocketHookContext,
            WebSocketHandshake,
        ) -> WsBoxFuture<'static, Result<WebSocketHandshake>>
        + Send
        + Sync,
>;
pub type FrameHook =
    Arc<dyn Fn(WebSocketHookContext, String) -> WsBoxFuture<'static, Result<String>> + Send + Sync>;
pub type EventHook = Arc<dyn Fn(WebSocketEvent) + Send + Sync>;

/// Configuration for [`WebSocketPool`].
#[derive(Clone)]
#[non_exhaustive]
pub struct WebSocketPoolSettings {
    /// Connector used to open new sockets. Defaults to `TungsteniteConnector` when `websocket`
    /// feature is enabled.
    pub connector: Option<Arc<dyn WebSocketConnector>>,
    /// Handshake timeout (default: 15s).
    pub connect_timeout: Duration,
    /// Connection age after which a socket rotates between calls (default: provider's, else 55m).
    pub rotate_after: Option<Duration>,
    /// HTTP fallback policy (default: [`WebSocketFallback::Sticky`]).
    pub fallback: WebSocketFallback,
    /// Close a session's socket after staying idle between calls for this long (default: off).
    pub close_idle_after: Option<Duration>,
    /// On event.
    pub on_event: Option<EventHook>,
    /// On handshake.
    pub on_handshake: Option<HandshakeHook>,
    /// On send.
    pub on_send: Option<FrameHook>,
    /// On receive.
    pub on_receive: Option<FrameHook>,
}

impl Default for WebSocketPoolSettings {
    fn default() -> Self {
        Self {
            connector: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            rotate_after: None,
            fallback: WebSocketFallback::Sticky,
            close_idle_after: None,
            on_event: None,
            on_handshake: None,
            on_send: None,
            on_receive: None,
        }
    }
}

impl WebSocketPoolSettings {
    /// Create a new `WebSocketPoolSettings`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set connector.
    pub fn connector(mut self, connector: Arc<dyn WebSocketConnector>) -> Self {
        self.connector = Some(connector);
        self
    }

    /// Set connect timeout.
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Set rotate after.
    pub fn rotate_after(mut self, age: Duration) -> Self {
        self.rotate_after = Some(age);
        self
    }

    /// Set fallback.
    pub fn fallback(mut self, fallback: WebSocketFallback) -> Self {
        self.fallback = fallback;
        self
    }

    /// Set close idle after.
    pub fn close_idle_after(mut self, idle: Duration) -> Self {
        self.close_idle_after = Some(idle);
        self
    }

    /// Set on event.
    pub fn on_event(mut self, f: impl Fn(WebSocketEvent) + Send + Sync + 'static) -> Self {
        self.on_event = Some(Arc::new(f));
        self
    }

    /// Set on handshake.
    pub fn on_handshake<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(WebSocketHookContext, WebSocketHandshake) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<WebSocketHandshake>> + Send + 'static,
    {
        self.on_handshake = Some(Arc::new(move |ctx, hs| Box::pin(f(ctx, hs))));
        self
    }

    /// Set on send.
    pub fn on_send<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(WebSocketHookContext, String) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<String>> + Send + 'static,
    {
        self.on_send = Some(Arc::new(move |ctx, frame| Box::pin(f(ctx, frame))));
        self
    }

    /// Set on receive.
    pub fn on_receive<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(WebSocketHookContext, String) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<String>> + Send + 'static,
    {
        self.on_receive = Some(Arc::new(move |ctx, frame| Box::pin(f(ctx, frame))));
        self
    }
}

/// Whether a WebSocket request was sent with full context or as an incremental continuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelMode {
    Full,
    Incremental,
}

/// Prepared outbound WebSocket client message produced by a [`WebSocketChannelDriver`].
#[derive(Debug, Clone)]
pub struct ChannelCreate {
    pub message: String,
    pub mode: ChannelMode,
}

/// Observation produced by a [`WebSocketChannelDriver`] for each inbound WebSocket frame.
#[derive(Debug)]
pub enum ChannelObservation {
    Frame {
        frame: String,
    },
    Completed {
        frame: String,
        checkpoint: Option<ChannelCheckpoint>,
    },
    Incomplete {
        frame: String,
    },
    ProviderFailure {
        error: AiError,
    },
    Rejected {
        error: AiError,
        recovery: NetworkRecovery,
    },
}

/// Protocol driver for a WebSocket channel exchange (e.g. OpenAI Responses continuation).
pub trait WebSocketChannelDriver: Send {
    fn create(&mut self, checkpoint: Option<&ChannelCheckpoint>) -> Result<ChannelCreate>;
    fn observe(&mut self, create: &ChannelCreate, frame: &str) -> Result<ChannelObservation>;
}

pub type FrameStream = Pin<Box<dyn Stream<Item = Result<String>> + Send>>;
pub type FallbackFactory = Box<dyn FnOnce() -> WsBoxFuture<'static, Result<FrameStream>> + Send>;

/// Parameters for one WebSocket channel exchange.
pub struct WebSocketChannelExchange {
    pub handshake: WebSocketHandshake,
    pub rotate_after: Option<Duration>,
    pub fallback: FallbackFactory,
    pub driver: Box<dyn WebSocketChannelDriver>,
    pub request: Option<TextRequest>,
}

/// Active WebSocket exchange returned by a pool or direct executor.
pub struct WebSocketChannelExecution {
    pub frames: FrameStream,
    pub http: Arc<Mutex<Option<HttpContext>>>,
    commit: Option<Box<dyn FnOnce() + Send>>,
}

impl WebSocketChannelExecution {
    /// Construct a [`WebSocketChannelExecution`] from a raw frame stream (no commit hook).
    pub fn from_frames(frames: FrameStream, http: Option<HttpContext>) -> Self {
        Self {
            frames,
            http: Arc::new(Mutex::new(http)),
            commit: None,
        }
    }

    /// Commit staged continuation state once the outer protocol stream finishes cleanly.
    pub fn commit(&mut self) {
        if let Some(commit) = self.commit.take() {
            commit();
        }
    }

    /// Take the commit closure to invoke when an outer stream finishes.
    pub fn take_commit(&mut self) -> Option<Box<dyn FnOnce() + Send>> {
        self.commit.take()
    }

    pub fn http_context(&self) -> Option<HttpContext> {
        self.http.lock().ok().and_then(|g| g.clone())
    }
}

/// Either a reusable session [`WebSocketPool`] or a direct [`WebSocketConnector`] (one socket per call).
#[derive(Clone)]
#[non_exhaustive]
pub enum WebSocketSource {
    /// Pool variant.
    Pool(Arc<WebSocketPool>),
    /// Connector variant.
    Connector(Arc<dyn WebSocketConnector>),
}

impl WebSocketSource {
    /// Execute a WebSocket exchange using either the pool or a direct one-shot socket.
    pub async fn execute(
        &self,
        options: &WebSocketOptions,
        exchange: WebSocketChannelExchange,
    ) -> Result<WebSocketChannelExecution> {
        match self {
            Self::Pool(pool) => pool.execute(options, exchange).await,
            Self::Connector(connector) => {
                execute_direct(connector.clone(), options, exchange).await
            }
        }
    }
}

/// Convert an HTTP(S) endpoint URL to its corresponding WS(S) URL.
pub fn to_websocket_url(value: &str) -> Result<String> {
    let mut parsed = url::Url::parse(value).map_err(|err| {
        ws_transport_error(
            format!("Invalid WebSocket URL: {err}"),
            TransportOperation::Request,
            Some(value),
            Some("invalid-url"),
            Some(NetworkPhase::Prepare),
            Some(NetworkDelivery::NotSent),
            None,
        )
    })?;
    match parsed.scheme() {
        "https" => {
            let _ = parsed.set_scheme("wss");
            Ok(parsed.to_string())
        }
        "http" => {
            let _ = parsed.set_scheme("ws");
            Ok(parsed.to_string())
        }
        "wss" | "ws" => Ok(parsed.to_string()),
        other => Err(ws_transport_error(
            format!("Unsupported WebSocket URL protocol {other}:"),
            TransportOperation::Request,
            Some(value),
            Some("invalid-url"),
            Some(NetworkPhase::Prepare),
            Some(NetworkDelivery::NotSent),
            None,
        )),
    }
}

// =============================================================================
// Direct one-socket-per-request executor (WebSocketTransport.makeDirect)
// =============================================================================

async fn execute_direct(
    connector: Arc<dyn WebSocketConnector>,
    options: &WebSocketOptions,
    mut exchange: WebSocketChannelExchange,
) -> Result<WebSocketChannelExecution> {
    let idle_timeout = resolve_idle_timeout(options, exchange.request.as_ref())?;
    let url = exchange.handshake.url.clone();
    let mut channel = connector
        .connect(&options.session, exchange.handshake)
        .await
        .map_err(|err| annotate_ws_error(err, NetworkPhase::Connect, NetworkDelivery::NotSent))?;
    let http_ctx = channel.http().cloned();
    let http_slot = Arc::new(Mutex::new(http_ctx.clone()));

    let mut create = match exchange.driver.create(None) {
        Ok(c) => c,
        Err(err) => {
            let _ = channel.close().await;
            return Err(err);
        }
    };
    // Drain the serialized payload on send; drivers only inspect `create.mode` in `observe`.
    if let Err(err) = channel
        .send(WebSocketFrame::Text(std::mem::take(&mut create.message)))
        .await
    {
        let _ = channel.close().await;
        return Err(attach_http_if_missing(err, http_ctx.as_ref()));
    }

    let frames: FrameStream = Box::pin(DirectWsStream {
        phase: DirectStreamPhase::Ready(DirectWsState {
            channel,
            driver: exchange.driver,
            create,
            url,
            http: http_ctx,
            idle_timeout,
            idle_sleep: None,
            observed: false,
            done: false,
        }),
    });

    Ok(WebSocketChannelExecution {
        frames,
        http: http_slot,
        commit: None,
    })
}

struct DirectWsState {
    channel: Box<dyn WebSocketChannel>,
    driver: Box<dyn WebSocketChannelDriver>,
    create: ChannelCreate,
    url: String,
    http: Option<HttpContext>,
    idle_timeout: Option<Duration>,
    /// Single lazily-allocated reusable timer for per-frame idle deadlines.
    idle_sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    observed: bool,
    done: bool,
}

type DirectStepFuture =
    Pin<Box<dyn std::future::Future<Output = (Option<Result<String>>, DirectWsState)> + Send>>;

enum DirectStreamPhase {
    Ready(DirectWsState),
    Polling(DirectStepFuture),
    Done,
}

struct DirectWsStream {
    phase: DirectStreamPhase,
}

impl Stream for DirectWsStream {
    type Item = Result<String>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            match std::mem::replace(&mut self.phase, DirectStreamPhase::Done) {
                DirectStreamPhase::Done => return Poll::Ready(None),
                DirectStreamPhase::Ready(state) if state.done => return Poll::Ready(None),
                DirectStreamPhase::Ready(state) => {
                    self.phase = DirectStreamPhase::Polling(Box::pin(direct_next_step(state)));
                }
                DirectStreamPhase::Polling(mut fut) => match fut.as_mut().poll(cx) {
                    Poll::Pending => {
                        self.phase = DirectStreamPhase::Polling(fut);
                        return Poll::Pending;
                    }
                    Poll::Ready((item, state)) => {
                        if state.done {
                            let mut ch = state.channel;
                            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                handle.spawn(async move {
                                    let _ = ch.close().await;
                                });
                            }
                            self.phase = DirectStreamPhase::Done;
                        } else {
                            self.phase = DirectStreamPhase::Ready(state);
                        }
                        return Poll::Ready(item);
                    }
                },
            }
        }
    }
}

impl Drop for DirectWsStream {
    fn drop(&mut self) {
        if let DirectStreamPhase::Ready(mut state) =
            std::mem::replace(&mut self.phase, DirectStreamPhase::Done)
            && !state.done
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let _ = state.channel.close().await;
            });
        }
    }
}

async fn direct_next_step(mut state: DirectWsState) -> (Option<Result<String>>, DirectWsState) {
    let recv_res = match state
        .idle_timeout
        .and_then(|dur| Instant::now().checked_add(dur))
    {
        Some(deadline) => {
            let sleep = match state.idle_sleep.as_mut() {
                Some(sleep) => {
                    sleep.as_mut().reset(deadline);
                    sleep.as_mut()
                }
                None => state
                    .idle_sleep
                    .insert(Box::pin(tokio::time::sleep_until(deadline)))
                    .as_mut(),
            };
            tokio::select! {
                biased;
                res = state.channel.recv() => res,
                () = sleep => {
                    state.done = true;
                    let delivery = if state.observed {
                        NetworkDelivery::Accepted
                    } else {
                        NetworkDelivery::Ambiguous
                    };
                    let err = ws_read_error(
                        "Timed out waiting for WebSocket data",
                        "idle-timeout",
                        &state.url,
                        Some(delivery),
                    );
                    return (
                        Some(Err(attach_http_if_missing(err, state.http.as_ref()))),
                        state,
                    );
                }
            }
        }
        None => state.channel.recv().await,
    };
    match recv_res {
        Ok(Some(frame)) => {
            state.observed = true;
            let text = match decode_ws_frame(frame, &state.url) {
                Ok(t) => t,
                Err(err) => {
                    state.done = true;
                    return (
                        Some(Err(attach_http_if_missing(err, state.http.as_ref()))),
                        state,
                    );
                }
            };
            match state.driver.observe(&state.create, &text) {
                Ok(ChannelObservation::Frame { frame }) => (Some(Ok(frame)), state),
                Ok(
                    ChannelObservation::Completed { frame, .. }
                    | ChannelObservation::Incomplete { frame },
                ) => {
                    state.done = true;
                    (Some(Ok(frame)), state)
                }
                Ok(
                    ChannelObservation::ProviderFailure { error }
                    | ChannelObservation::Rejected { error, .. },
                ) => {
                    state.done = true;
                    let err = attach_body_if_missing(error, &text);
                    (
                        Some(Err(attach_http_if_missing(err, state.http.as_ref()))),
                        state,
                    )
                }
                Err(err) => {
                    state.done = true;
                    let err = attach_body_if_missing(err, &text);
                    (
                        Some(Err(attach_http_if_missing(err, state.http.as_ref()))),
                        state,
                    )
                }
            }
        }
        Ok(None) => {
            state.done = true;
            let err = ws_transport_error(
                "WebSocket closed before terminal event",
                TransportOperation::Read,
                Some(&state.url),
                Some("close"),
                Some(NetworkPhase::Close),
                Some(if state.observed {
                    NetworkDelivery::Accepted
                } else {
                    NetworkDelivery::Ambiguous
                }),
                None,
            );
            (
                Some(Err(attach_http_if_missing(err, state.http.as_ref()))),
                state,
            )
        }
        Err(err) => {
            state.done = true;
            let phase = match err.reason() {
                AiErrorReason::Network {
                    phase: Some(NetworkPhase::Close),
                    ..
                } => NetworkPhase::Close,
                _ => NetworkPhase::Receive,
            };
            let delivery = if state.observed {
                NetworkDelivery::Accepted
            } else {
                NetworkDelivery::Ambiguous
            };
            let err = annotate_ws_error(err, phase, delivery);
            (
                Some(Err(attach_http_if_missing(err, state.http.as_ref()))),
                state,
            )
        }
    }
}

// =============================================================================
// Session-pooled WebSocket executor (WebSocketPool)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveDelivery {
    SendAttempted,
    ProviderObserved,
    Terminal,
}

struct ActiveExchange {
    tx: mpsc::UnboundedSender<Result<String>>,
    /// Frames the reader may queue ahead of the consumer. Failures skip it, so a full buffer never blocks them.
    credits: Arc<Semaphore>,
    /// Data frames claimed by the duplex reader for this exchange (including any not yet sent to `tx`).
    claimed: usize,
    delivery: ActiveDelivery,
}

/// Explicit state machine for exclusive async transport access without holding any lock across `.await`.
enum TransportSlot<T> {
    Available(T),
    CheckedOut { close_on_return: bool },
    Closed,
}

impl<T> TransportSlot<T> {
    fn checkout(slot: &Mutex<Self>) -> Option<T> {
        let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
        match std::mem::replace(&mut *guard, Self::Closed) {
            Self::Available(t) => {
                *guard = Self::CheckedOut {
                    close_on_return: false,
                };
                Some(t)
            }
            other => {
                *guard = other;
                None
            }
        }
    }

    /// Return a checked-out transport. Returns `Some(t)` if closure was requested while checked out.
    fn checkin(slot: &Mutex<Self>, transport: T) -> Option<T> {
        let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
        match std::mem::replace(&mut *guard, Self::Closed) {
            Self::CheckedOut {
                close_on_return: false,
            } => {
                *guard = Self::Available(transport);
                None
            }
            Self::CheckedOut {
                close_on_return: true,
            }
            | Self::Closed
            | Self::Available(_) => {
                *guard = Self::Closed;
                Some(transport)
            }
        }
    }

    /// Mark the slot closed; returns `Some(t)` if available immediately, otherwise marks `close_on_return`.
    fn close_or_mark(slot: &Mutex<Self>) -> Option<T> {
        let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
        match std::mem::replace(&mut *guard, Self::Closed) {
            Self::Available(t) => Some(t),
            Self::CheckedOut { .. } => {
                *guard = Self::CheckedOut {
                    close_on_return: true,
                };
                None
            }
            Self::Closed => None,
        }
    }
}

trait CloseableTransport: Send + 'static {
    fn close_transport(&mut self) -> WsBoxFuture<'_, Result<()>>;
}

impl CloseableTransport for Box<dyn WebSocketSink> {
    fn close_transport(&mut self) -> WsBoxFuture<'_, Result<()>> {
        self.as_mut().close()
    }
}

impl CloseableTransport for Box<dyn WebSocketChannel> {
    fn close_transport(&mut self) -> WsBoxFuture<'_, Result<()>> {
        self.as_mut().close()
    }
}

/// RAII guard for a checked-out `TransportSlot` value so dropping mid-`.await` returns it to
/// the slot (or spawns `close()` if retirement already requested closure).
struct TransportCheckout<T: CloseableTransport> {
    slot: Arc<Mutex<TransportSlot<T>>>,
    transport: Option<T>,
}

impl<T: CloseableTransport> TransportCheckout<T> {
    fn checkout(slot: &Arc<Mutex<TransportSlot<T>>>) -> Option<Self> {
        TransportSlot::checkout(slot).map(|transport| Self {
            slot: slot.clone(),
            transport: Some(transport),
        })
    }

    fn as_mut(&mut self) -> Option<&mut T> {
        self.transport.as_mut()
    }

    async fn checkin(mut self) {
        if let Some(transport) = self.transport.take()
            && let Some(mut to_close) = TransportSlot::checkin(&self.slot, transport)
        {
            let _ = to_close.close_transport().await;
        }
    }
}

impl<T: CloseableTransport> Drop for TransportCheckout<T> {
    fn drop(&mut self) {
        if let Some(transport) = self.transport.take()
            && let Some(mut to_close) = TransportSlot::checkin(&self.slot, transport)
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let _ = to_close.close_transport().await;
            });
        }
    }
}

enum ConnectionTransport {
    Duplex {
        sink: Arc<Mutex<TransportSlot<Box<dyn WebSocketSink>>>>,
        reader: Mutex<Option<JoinHandle<()>>>,
    },
    HalfDuplex {
        channel: Arc<Mutex<TransportSlot<Box<dyn WebSocketChannel>>>>,
    },
}

/// Explicit connection lifecycle state machine.
///
/// Illegal combinations (an active exchange or checkpoint on a closing connection, or a staged
/// checkpoint without an exchange) are unrepresentable by construction.
enum ConnectionLifecycle {
    /// Ready for the next exchange. `pending` holds a checkpoint staged by the just-finished
    /// exchange until the outer stream commits it; starting a new exchange without commit clears it.
    Idle {
        checkpoint: Option<Arc<ChannelCheckpoint>>,
        pending: Option<(u64, Arc<ChannelCheckpoint>)>,
    },
    /// Serving one in-flight exchange.
    Active {
        exchange: ActiveExchange,
        pending: Option<(u64, Arc<ChannelCheckpoint>)>,
    },
    /// Terminal state after retirement or close.
    Closing,
}

impl ConnectionLifecycle {
    fn idle() -> Self {
        Self::Idle {
            checkpoint: None,
            pending: None,
        }
    }

    fn is_idle(&self) -> bool {
        matches!(self, Self::Idle { .. })
    }

    fn is_closing(&self) -> bool {
        matches!(self, Self::Closing)
    }

    /// Read the committed checkpoint before starting a new exchange, discarding any uncommitted
    /// pending checkpoint left by an abandoned previous exchange.
    fn checkpoint_for_create(&mut self) -> Option<Arc<ChannelCheckpoint>> {
        match self {
            Self::Idle {
                checkpoint,
                pending,
            } => {
                if pending.is_some() {
                    *pending = None;
                    *checkpoint = None;
                }
                checkpoint.clone()
            }
            Self::Active { .. } | Self::Closing => None,
        }
    }

    fn clear_checkpoint(&mut self) {
        match self {
            Self::Idle {
                checkpoint,
                pending,
            } => {
                *checkpoint = None;
                *pending = None;
            }
            Self::Active { pending, .. } => {
                *pending = None;
            }
            Self::Closing => {}
        }
    }

    fn begin_exchange(
        &mut self,
        tx: mpsc::UnboundedSender<Result<String>>,
        credits: Arc<Semaphore>,
    ) {
        if !matches!(self, Self::Closing) {
            *self = Self::Active {
                exchange: ActiveExchange {
                    tx,
                    credits,
                    claimed: 0,
                    delivery: ActiveDelivery::SendAttempted,
                },
                pending: None,
            };
        }
    }

    fn abort_before_send(&mut self) {
        if let Self::Active { .. } = self {
            *self = Self::idle();
        }
    }

    /// Record that a provider frame arrived on the active exchange; returns `Err(closing)` when no
    /// exchange is active (`true` if already closing, `false` if unsolicited idle data).
    fn on_provider_frame(&mut self) -> std::result::Result<(), bool> {
        match self {
            Self::Active { exchange, .. } => {
                exchange.delivery = ActiveDelivery::ProviderObserved;
                Ok(())
            }
            Self::Closing => Err(true),
            Self::Idle { .. } => Err(false),
        }
    }

    fn active_sender(&mut self) -> Option<(mpsc::UnboundedSender<Result<String>>, Arc<Semaphore>)> {
        match self {
            Self::Active { exchange, .. } => {
                exchange.claimed += 1;
                Some((exchange.tx.clone(), exchange.credits.clone()))
            }
            Self::Idle { .. } | Self::Closing => None,
        }
    }

    fn active_delivery(&self) -> Option<ActiveDelivery> {
        match self {
            Self::Active { exchange, .. } => Some(exchange.delivery),
            Self::Idle { .. } | Self::Closing => None,
        }
    }

    fn stage_terminal(&mut self, staged: Option<(u64, ChannelCheckpoint)>) {
        if let Self::Active { exchange, pending } = self {
            exchange.delivery = ActiveDelivery::Terminal;
            *pending = staged.map(|(token, cp)| (token, Arc::new(cp)));
        }
    }

    /// Transition `Active -> Idle`, returning the delivery phase and duplex frames claimed.
    fn finish_exchange(&mut self) -> (ActiveDelivery, usize) {
        let prev = std::mem::replace(self, Self::idle());
        match prev {
            Self::Active { exchange, pending } => {
                *self = Self::Idle {
                    checkpoint: None,
                    pending,
                };
                (exchange.delivery, exchange.claimed)
            }
            other => {
                *self = other;
                (ActiveDelivery::SendAttempted, 0)
            }
        }
    }

    /// Promote a staged checkpoint to committed once the outer consumer finishes cleanly.
    fn commit_pending(&mut self, token: u64) {
        if let Self::Idle {
            checkpoint,
            pending,
        } = self
            && let Some((pending_token, cp)) = pending.take()
        {
            if pending_token == token {
                *checkpoint = Some(cp);
            } else {
                *pending = Some((pending_token, cp));
            }
        }
    }

    /// Transition to `Closing` (idempotent). Returns `Some(active_exchange)` if this call
    /// performed the transition, or `None` if the connection was already closing.
    fn transition_to_closing(&mut self) -> Option<Option<ActiveExchange>> {
        if matches!(self, Self::Closing) {
            return None;
        }
        let prev = std::mem::replace(self, Self::Closing);
        match prev {
            Self::Active { exchange, .. } => Some(Some(exchange)),
            Self::Idle { .. } => Some(None),
            Self::Closing => None,
        }
    }
}

struct PooledConnection {
    id: u64,
    affinity: String,
    opened_at: Instant,
    http: Option<HttpContext>,
    transport: ConnectionTransport,
    close_tx: watch::Sender<bool>,
    lifecycle: Mutex<ConnectionLifecycle>,
}

impl PooledConnection {
    fn is_duplex(&self) -> bool {
        matches!(self.transport, ConnectionTransport::Duplex { .. })
    }
}

/// Explicit per-session lifecycle state machine.
///
/// Neither `HttpFallback` nor `Closed` can hold a live socket or idle timer.
enum SessionLifecycle {
    Active {
        socket: Option<Arc<PooledConnection>>,
        idle_timer: Option<JoinHandle<()>>,
        stream_failures: usize,
    },
    HttpFallback,
    Closed,
}

impl SessionLifecycle {
    fn new() -> Self {
        Self::Active {
            socket: None,
            idle_timer: None,
            stream_failures: 0,
        }
    }

    fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }

    fn socket(&self) -> Option<Arc<PooledConnection>> {
        match self {
            Self::Active { socket, .. } => socket.clone(),
            Self::HttpFallback | Self::Closed => None,
        }
    }

    fn install_socket(&mut self, sock: Arc<PooledConnection>) -> bool {
        match self {
            Self::Active { socket, .. } => {
                *socket = Some(sock);
                true
            }
            Self::HttpFallback | Self::Closed => false,
        }
    }

    fn detach_socket_if(&mut self, id: u64) {
        if let Self::Active { socket, .. } = self
            && socket.as_ref().is_some_and(|s| s.id == id)
        {
            *socket = None;
        }
    }

    fn take_idle_timer(&mut self) -> Option<JoinHandle<()>> {
        match self {
            Self::Active { idle_timer, .. } => idle_timer.take(),
            Self::HttpFallback | Self::Closed => None,
        }
    }

    fn set_idle_timer(&mut self, handle: JoinHandle<()>) {
        if let Self::Active { idle_timer, .. } = self {
            if let Some(prev) = idle_timer.replace(handle) {
                prev.abort();
            }
        } else {
            handle.abort();
        }
    }

    fn reset_stream_failures(&mut self) {
        if let Self::Active {
            stream_failures, ..
        } = self
        {
            *stream_failures = 0;
        }
    }

    /// Increment consecutive stream failures; transitions `Active -> HttpFallback` when threshold
    /// is met under sticky fallback and returns
    /// `(became_sticky, orphaned_idle_timer, orphaned_socket)`.
    fn record_stream_failure(
        &mut self,
        sticky: bool,
    ) -> (bool, Option<JoinHandle<()>>, Option<Arc<PooledConnection>>) {
        let should_fallback = match self {
            Self::Active {
                stream_failures, ..
            } => {
                *stream_failures += 1;
                sticky && *stream_failures >= MAX_STREAM_FAILURES
            }
            Self::HttpFallback | Self::Closed => false,
        };
        if !should_fallback {
            return (false, None, None);
        }
        let (idle, socket) = self.enter_http_fallback();
        (true, idle, socket)
    }

    fn enter_http_fallback(&mut self) -> (Option<JoinHandle<()>>, Option<Arc<PooledConnection>>) {
        if matches!(self, Self::Closed) {
            return (None, None);
        }
        let prev = std::mem::replace(self, Self::HttpFallback);
        match prev {
            Self::Active {
                socket, idle_timer, ..
            } => (idle_timer, socket),
            Self::HttpFallback | Self::Closed => (None, None),
        }
    }

    fn transition_to_closed(&mut self) -> (Option<JoinHandle<()>>, Option<Arc<PooledConnection>>) {
        let prev = std::mem::replace(self, Self::Closed);
        match prev {
            Self::Active {
                socket, idle_timer, ..
            } => (idle_timer, socket),
            Self::HttpFallback | Self::Closed => (None, None),
        }
    }
}

struct SessionState {
    session: String,
    lock: Arc<Semaphore>,
    /// Calls currently waiting to acquire `lock`.
    users: AtomicUsize,
    lifecycle: Mutex<SessionLifecycle>,
}

/// Explicit cleanup state for an in-flight `WebSocketPool::execute` call holding the session lock.
enum ExecuteGuardState {
    /// Holds the session lock before an exchange is sent; reschedules idle close on drop.
    Idle,
    /// Socket is mid-setup (`on_send` or `send`); retire it before releasing the lock on drop.
    Retire(Arc<PooledConnection>),
    /// Disarmed after transferring the permit to `PooledExchangeState` or releasing explicitly.
    Disarmed,
}

struct SessionExecuteGuard {
    pool: Arc<WebSocketPool>,
    owner: Arc<SessionState>,
    permit: Option<OwnedSemaphorePermit>,
    state: ExecuteGuardState,
}

impl SessionExecuteGuard {
    fn new(
        pool: Arc<WebSocketPool>,
        owner: Arc<SessionState>,
        permit: OwnedSemaphorePermit,
    ) -> Self {
        Self {
            pool,
            owner,
            permit: Some(permit),
            state: ExecuteGuardState::Idle,
        }
    }

    fn retire_on_drop(&mut self, socket: Arc<PooledConnection>) {
        self.state = ExecuteGuardState::Retire(socket);
    }

    fn release(mut self) {
        self.cleanup_and_release();
    }

    fn into_permit(mut self) -> Option<OwnedSemaphorePermit> {
        self.state = ExecuteGuardState::Disarmed;
        self.permit.take()
    }

    fn cleanup_and_release(&mut self) {
        match std::mem::replace(&mut self.state, ExecuteGuardState::Disarmed) {
            ExecuteGuardState::Idle => {
                self.pool.schedule_idle_close(&self.owner);
            }
            ExecuteGuardState::Retire(socket) => {
                self.pool.spawn_retire(&self.owner, &socket, None);
                self.pool.schedule_idle_close(&self.owner);
            }
            ExecuteGuardState::Disarmed => return,
        }
        self.permit.take();
    }
}

impl Drop for SessionExecuteGuard {
    fn drop(&mut self) {
        self.cleanup_and_release();
    }
}

struct SessionUserGuard(Arc<SessionState>);

impl Drop for SessionUserGuard {
    fn drop(&mut self) {
        self.0.users.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Reusable pool keeping one WebSocket per session across requests.
pub struct WebSocketPool {
    connector: Arc<dyn WebSocketConnector>,
    settings: WebSocketPoolSettings,
    sessions: Mutex<HashMap<String, Arc<SessionState>>>,
    next_id: AtomicU64,
}

impl WebSocketPool {
    /// Create a new WebSocket pool with the given settings.
    pub fn new(settings: WebSocketPoolSettings) -> Result<Arc<Self>> {
        let connector = match settings.connector.clone() {
            Some(c) => c,
            None => {
                #[cfg(feature = "websocket")]
                {
                    Arc::new(TungsteniteConnector)
                }
                #[cfg(not(feature = "websocket"))]
                {
                    return Err(AiError::invalid_request(
                        "No WebSocket connector configured (enable the `websocket` Cargo feature or pass `.connector(...)`)",
                    ));
                }
            }
        };
        Ok(Arc::new(Self {
            connector,
            settings,
            sessions: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }))
    }

    fn emit(&self, session: &str, event_type: WebSocketEventType, attrs: &[(&str, &str)]) {
        if let Some(hook) = &self.settings.on_event {
            let mut attributes = BTreeMap::new();
            for (k, v) in attrs {
                attributes.insert((*k).to_owned(), (*v).to_owned());
            }
            hook(WebSocketEvent {
                event_type,
                session: session.to_owned(),
                attributes,
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    #[cfg(test)]
    pub(crate) fn session_lock_and_fallback(&self, session: &str) -> Option<(bool, bool)> {
        let owner = self
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session)?
            .clone();
        let locked = owner.lock.available_permits() == 0;
        let is_fallback = matches!(
            *owner
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            SessionLifecycle::HttpFallback
        );
        Some((locked, is_fallback))
    }

    fn acquire_session(&self, session: &str) -> (Arc<SessionState>, SessionUserGuard) {
        let mut map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let state = match map.get(session) {
            Some(existing) => existing.clone(),
            None => {
                let state = Arc::new(SessionState {
                    session: session.to_owned(),
                    lock: Arc::new(Semaphore::new(1)),
                    users: AtomicUsize::new(0),
                    lifecycle: Mutex::new(SessionLifecycle::new()),
                });
                map.insert(session.to_owned(), state.clone());
                state
            }
        };
        state.users.fetch_add(1, Ordering::AcqRel);
        (state.clone(), SessionUserGuard(state))
    }

    /// Close one session's socket and forget its state (including HTTP fallback).
    pub async fn close(&self, session: &str) {
        let removed = {
            let mut map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            map.remove(session)
        };
        if let Some(owner) = removed {
            self.close_owner(&owner).await;
        }
    }

    /// Close all pooled sessions and their sockets.
    pub async fn close_all(&self) {
        let owners: Vec<Arc<SessionState>> = {
            let mut map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            map.drain().map(|(_, v)| v).collect()
        };
        for owner in owners {
            self.close_owner(&owner).await;
        }
    }

    /// Synchronously mark all pooled sessions closed and spawn transport teardown when a Tokio
    /// runtime is active (used by `Client`'s `Drop` impl to mirror TS `await using`).
    pub(crate) fn close_all_sync(self: &Arc<Self>) {
        let owners: Vec<Arc<SessionState>> = {
            let mut map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            map.drain().map(|(_, v)| v).collect()
        };
        for owner in owners {
            let (idle, socket) = owner
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .transition_to_closed();
            if let Some(handle) = idle {
                handle.abort();
            }
            if let Some(sock) = socket {
                self.spawn_retire(&owner, &sock, None);
            }
        }
    }

    async fn close_owner(&self, owner: &Arc<SessionState>) {
        let (idle, socket) = owner
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .transition_to_closed();
        if let Some(handle) = idle {
            handle.abort();
        }
        if let Some(sock) = socket {
            self.retire(owner, &sock, None, false).await;
        }
    }

    async fn enter_http_fallback(&self, owner: &Arc<SessionState>) {
        let (idle, socket) = owner
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .enter_http_fallback();
        if let Some(h) = idle {
            h.abort();
        }
        if let Some(sock) = socket {
            self.retire(owner, &sock, None, false).await;
        }
    }

    fn record_stream_failure(&self, owner: &Arc<SessionState>) {
        let (became_sticky, idle, socket) = owner
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .record_stream_failure(self.settings.fallback == WebSocketFallback::Sticky);
        if let Some(h) = idle {
            h.abort();
        }
        if let Some(sock) = socket
            && self.retire_sync_mark(owner, &sock, None, false)
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                Self::close_connection_transport(&sock).await;
            });
        }
        if became_sticky {
            self.emit(
                &owner.session,
                WebSocketEventType::Fallback,
                &[("reason", "stream-failures")],
            );
        }
    }

    fn retire_sync_mark(
        &self,
        owner: &Arc<SessionState>,
        socket: &Arc<PooledConnection>,
        error: Option<AiError>,
        skip_reader_abort: bool,
    ) -> bool {
        owner
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .detach_socket_if(socket.id);
        let Some(active) = socket
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .transition_to_closing()
        else {
            return false;
        };
        let had_active = active.is_some();
        let is_poison = error.is_some();
        // Record the failure before waking the consumer so it cannot settle, release the session
        // permit, or reset `stream_failures` ahead of this increment.
        if is_poison && had_active {
            self.record_stream_failure(owner);
        }
        let _ = socket.close_tx.send(true);
        if let Some(active) = active {
            let delivery = if active.delivery == ActiveDelivery::SendAttempted {
                NetworkDelivery::Ambiguous
            } else {
                NetworkDelivery::Accepted
            };
            let fail_err = error.unwrap_or_else(|| {
                ws_transport_error(
                    "Session WebSocket closed",
                    TransportOperation::Read,
                    None,
                    Some("close"),
                    Some(NetworkPhase::Close),
                    Some(delivery),
                    None,
                )
            });
            let _ = active.tx.send(Err(fail_err));
        }
        self.emit(
            &owner.session,
            if is_poison {
                WebSocketEventType::ProtocolFailure
            } else {
                WebSocketEventType::Close
            },
            &[],
        );
        if !skip_reader_abort
            && let ConnectionTransport::Duplex { reader, .. } = &socket.transport
            && let Some(handle) = reader.lock().unwrap_or_else(PoisonError::into_inner).take()
        {
            handle.abort();
        }
        true
    }

    async fn close_connection_transport(socket: &Arc<PooledConnection>) {
        match &socket.transport {
            ConnectionTransport::Duplex { sink, .. } => {
                if let Some(mut s) = TransportSlot::close_or_mark(sink) {
                    let _ = s.close().await;
                }
            }
            ConnectionTransport::HalfDuplex { channel } => {
                if let Some(mut ch) = TransportSlot::close_or_mark(channel) {
                    let _ = ch.close().await;
                }
            }
        }
    }

    async fn retire(
        &self,
        owner: &Arc<SessionState>,
        socket: &Arc<PooledConnection>,
        error: Option<AiError>,
        skip_reader_abort: bool,
    ) {
        if !self.retire_sync_mark(owner, socket, error, skip_reader_abort) {
            return;
        }
        Self::close_connection_transport(socket).await;
    }

    fn spawn_retire(
        self: &Arc<Self>,
        owner: &Arc<SessionState>,
        socket: &Arc<PooledConnection>,
        error: Option<AiError>,
    ) {
        if !self.retire_sync_mark(owner, socket, error, false) {
            return;
        }
        let sock = socket.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                Self::close_connection_transport(&sock).await;
            });
        }
    }

    fn cancel_idle(owner: &Arc<SessionState>) {
        let handle = owner
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_idle_timer();
        if let Some(h) = handle {
            h.abort();
        }
    }

    fn schedule_idle_close(self: &Arc<Self>, owner: &Arc<SessionState>) {
        let Some(idle_after) = self.settings.close_idle_after else {
            return;
        };
        let Some(socket) = owner
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .socket()
        else {
            return;
        };
        let Some(deadline) = Instant::now().checked_add(idle_after) else {
            return;
        };
        let pool_weak: Weak<WebSocketPool> = Arc::downgrade(self);
        let owner_clone = owner.clone();
        let socket_id = socket.id;
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let handle = rt.spawn(async move {
            tokio::time::sleep_until(deadline).await;
            let Some(pool) = pool_weak.upgrade() else {
                return;
            };
            let _permit = match owner_clone.lock.clone().acquire_owned().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let target = owner_clone
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .socket()
                .filter(|s| {
                    s.id == socket_id
                        && s.lifecycle
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .is_idle()
                });
            if let Some(sock) = target {
                pool.retire(&owner_clone, &sock, None, false).await;
                let mut map = pool.sessions.lock().unwrap_or_else(PoisonError::into_inner);
                if owner_clone.users.load(Ordering::Acquire) == 0
                    && map
                        .get(&owner_clone.session)
                        .is_some_and(|existing| Arc::ptr_eq(existing, &owner_clone))
                {
                    map.remove(&owner_clone.session);
                }
            }
        });
        owner
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_idle_timer(handle);
    }

    async fn open_socket(
        self: &Arc<Self>,
        owner: &Arc<SessionState>,
        handshake: WebSocketHandshake,
        affinity: String,
    ) -> Result<Arc<PooledConnection>> {
        let url = handshake.url.clone();
        let connect_fut = self.connector.connect(&owner.session, handshake);
        let mut channel =
            match tokio::time::timeout(self.settings.connect_timeout, connect_fut).await {
                Ok(Ok(ch)) => ch,
                Ok(Err(err)) => return Err(err),
                Err(_) => {
                    return Err(ws_transport_error(
                        "Timed out opening the Session WebSocket",
                        TransportOperation::Request,
                        Some(&url),
                        Some("connect-timeout"),
                        Some(NetworkPhase::Connect),
                        Some(NetworkDelivery::NotSent),
                        None,
                    ));
                }
            };

        if owner
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_closed()
        {
            let _ = channel.close().await;
            return Err(owner_closed_error(
                "Session WebSocket owner closed while connecting",
                NetworkPhase::Connect,
            ));
        }

        let http = channel.http().cloned();
        let (close_tx, _close_rx) = watch::channel(false);
        let conn_id = self.next_id.fetch_add(1, Ordering::Relaxed);

        let socket = if let Some(SplitWebSocketChannel {
            sink,
            mut stream,
            http: split_http,
        }) = channel.take_split()
        {
            let socket = Arc::new(PooledConnection {
                id: conn_id,
                affinity,
                opened_at: Instant::now(),
                http: split_http.or(http),
                transport: ConnectionTransport::Duplex {
                    sink: Arc::new(Mutex::new(TransportSlot::Available(sink))),
                    reader: Mutex::new(None),
                },
                close_tx,
                lifecycle: Mutex::new(ConnectionLifecycle::idle()),
            });

            if !owner
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .install_socket(socket.clone())
            {
                Self::close_connection_transport(&socket).await;
                return Err(owner_closed_error(
                    "Session WebSocket owner closed while connecting",
                    NetworkPhase::Connect,
                ));
            }

            let pool_weak: Weak<WebSocketPool> = Arc::downgrade(self);
            let owner_clone = owner.clone();
            let sock_clone = socket.clone();
            let reader_url = url.clone();
            let reader_handle = tokio::spawn(async move {
                loop {
                    match stream.recv().await {
                        Ok(Some(frame)) => {
                            let frame_state = {
                                let mut conn = sock_clone
                                    .lifecycle
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                conn.on_provider_frame().map(|()| conn.active_sender())
                            };
                            let active = match frame_state {
                                Ok(active) => active,
                                Err(true) => break,
                                Err(false) => {
                                    let err = ws_read_error(
                                        "WebSocket data arrived without an active exchange",
                                        "idle-data",
                                        &reader_url,
                                        None,
                                    );
                                    if let Some(pool) = pool_weak.upgrade() {
                                        pool.retire(&owner_clone, &sock_clone, Some(err), true)
                                            .await;
                                    }
                                    break;
                                }
                            };
                            match decode_ws_frame(frame, &reader_url) {
                                Ok(text) => {
                                    // Wait outside the lifecycle lock: a slow consumer pauses reads
                                    // instead of buffering every frame.
                                    let delivered = if let Some((tx, credits)) = active
                                        && let Ok(credit) = credits.acquire_owned().await
                                    {
                                        credit.forget();
                                        tx.send(Ok(text)).is_ok()
                                    } else {
                                        false
                                    };
                                    if !delivered {
                                        // The exchange settled (or closed) after `on_provider_frame`;
                                        // retire the socket so it is never left pooled without a reader.
                                        if let Some(pool) = pool_weak.upgrade() {
                                            let err = ws_read_error(
                                                "WebSocket data arrived without an active exchange",
                                                "idle-data",
                                                &reader_url,
                                                None,
                                            );
                                            pool.retire(&owner_clone, &sock_clone, Some(err), true)
                                                .await;
                                        }
                                        break;
                                    }
                                }
                                Err(err) => {
                                    if let Some(pool) = pool_weak.upgrade() {
                                        pool.retire(&owner_clone, &sock_clone, Some(err), true)
                                            .await;
                                    }
                                    break;
                                }
                            }
                        }
                        Ok(None) => {
                            let delivery = {
                                let conn = sock_clone
                                    .lifecycle
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                if conn.is_closing() {
                                    break;
                                }
                                match conn.active_delivery() {
                                    Some(d) if d != ActiveDelivery::SendAttempted => {
                                        NetworkDelivery::Accepted
                                    }
                                    _ => NetworkDelivery::Ambiguous,
                                }
                            };
                            let err = ws_transport_error(
                                "WebSocket closed",
                                TransportOperation::Read,
                                Some(&reader_url),
                                Some("close"),
                                Some(NetworkPhase::Close),
                                Some(delivery),
                                None,
                            );
                            if let Some(pool) = pool_weak.upgrade() {
                                pool.retire(&owner_clone, &sock_clone, Some(err), true)
                                    .await;
                            }
                            break;
                        }
                        Err(err) => {
                            let (phase, code) = match err.reason() {
                                AiErrorReason::Network { phase, .. } => {
                                    (*phase, err.code().map(str::to_owned))
                                }
                                _ => (None, None),
                            };
                            let delivery = {
                                let conn = sock_clone
                                    .lifecycle
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                if conn.is_closing() {
                                    break;
                                }
                                match conn.active_delivery() {
                                    Some(d) if d != ActiveDelivery::SendAttempted => {
                                        NetworkDelivery::Accepted
                                    }
                                    _ if code.as_deref() == Some("1009") => {
                                        NetworkDelivery::Rejected
                                    }
                                    _ => NetworkDelivery::Ambiguous,
                                }
                            };
                            let final_phase = if phase == Some(NetworkPhase::Close) {
                                NetworkPhase::Close
                            } else {
                                NetworkPhase::Receive
                            };
                            let annotated = annotate_ws_error(err, final_phase, delivery);
                            if let Some(pool) = pool_weak.upgrade() {
                                pool.retire(&owner_clone, &sock_clone, Some(annotated), true)
                                    .await;
                            }
                            break;
                        }
                    }
                }
            });

            if let ConnectionTransport::Duplex { reader, .. } = &socket.transport {
                *reader.lock().unwrap_or_else(PoisonError::into_inner) = Some(reader_handle);
            }
            socket
        } else {
            let socket = Arc::new(PooledConnection {
                id: conn_id,
                affinity,
                opened_at: Instant::now(),
                http,
                transport: ConnectionTransport::HalfDuplex {
                    channel: Arc::new(Mutex::new(TransportSlot::Available(channel))),
                },
                close_tx,
                lifecycle: Mutex::new(ConnectionLifecycle::idle()),
            });
            if !owner
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .install_socket(socket.clone())
            {
                Self::close_connection_transport(&socket).await;
                return Err(owner_closed_error(
                    "Session WebSocket owner closed while connecting",
                    NetworkPhase::Connect,
                ));
            }
            socket
        };

        self.emit(&owner.session, WebSocketEventType::Connect, &[]);
        Ok(socket)
    }

    /// Execute one exchange on `options.session` through the pool.
    pub async fn execute(
        self: &Arc<Self>,
        options: &WebSocketOptions,
        mut exchange: WebSocketChannelExchange,
    ) -> Result<WebSocketChannelExecution> {
        let idle_timeout = resolve_idle_timeout(options, exchange.request.as_ref())?;
        let (owner, user_guard) = self.acquire_session(&options.session);
        let permit = owner.lock.clone().acquire_owned().await.map_err(|_| {
            owner_closed_error("Session WebSocket owner is closed", NetworkPhase::Queue)
        })?;
        let mut guard = SessionExecuteGuard::new(self.clone(), owner.clone(), permit);
        drop(user_guard);

        Self::cancel_idle(&owner);

        enum ExecuteEntry {
            Closed,
            HttpFallback,
            Active(Option<Arc<PooledConnection>>),
        }
        let entry = match &*owner
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            SessionLifecycle::Closed => ExecuteEntry::Closed,
            SessionLifecycle::HttpFallback => ExecuteEntry::HttpFallback,
            SessionLifecycle::Active { socket, .. } => ExecuteEntry::Active(socket.clone()),
        };
        let existing = match entry {
            ExecuteEntry::Closed => {
                guard.release();
                return Err(owner_closed_error(
                    "Session WebSocket owner is closed",
                    NetworkPhase::Queue,
                ));
            }
            ExecuteEntry::HttpFallback => {
                guard.release();
                let frames = (exchange.fallback)().await?;
                return Ok(WebSocketChannelExecution {
                    frames,
                    http: Arc::new(Mutex::new(None)),
                    commit: None,
                });
            }
            ExecuteEntry::Active(socket) => socket,
        };

        if let Some(hook) = &self.settings.on_handshake {
            let ctx = WebSocketHookContext {
                session: owner.session.clone(),
                request: exchange.request.clone(),
            };
            exchange.handshake = hook(ctx, exchange.handshake).await?;
        }

        let affinity = handshake_affinity(&exchange.handshake);
        let rotate_age = self
            .settings
            .rotate_after
            .or(exchange.rotate_after)
            .unwrap_or(DEFAULT_ROTATE_AFTER);

        if let Some(current) = existing {
            let rotation_reason = if current.affinity != affinity {
                Some("affinity")
            } else if current.opened_at.elapsed() >= rotate_age {
                Some("age")
            } else {
                None
            };
            if let Some(reason) = rotation_reason {
                self.emit(
                    &owner.session,
                    WebSocketEventType::Rotation,
                    &[("reason", reason)],
                );
                self.emit(&owner.session, WebSocketEventType::Reconnect, &[]);
                self.retire(&owner, &current, None, false).await;
            }
        }

        let reused = owner
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .socket();
        let socket = if let Some(sock) = reused {
            self.emit(&owner.session, WebSocketEventType::Reuse, &[]);
            sock
        } else {
            match self
                .open_socket(&owner, exchange.handshake.clone(), affinity)
                .await
            {
                Ok(sock) => sock,
                Err(err) => {
                    let is_owner_closed = matches!(err.reason(), AiErrorReason::Network { .. })
                        && err.code() == Some("owner-closed");
                    if is_owner_closed {
                        guard.release();
                        return Err(err);
                    }
                    if self.settings.fallback == WebSocketFallback::Never {
                        guard.release();
                        return Err(annotate_ws_error(
                            err,
                            NetworkPhase::Connect,
                            NetworkDelivery::NotSent,
                        ));
                    }
                    if self.settings.fallback == WebSocketFallback::Sticky {
                        self.enter_http_fallback(&owner).await;
                    }
                    self.emit(&owner.session, WebSocketEventType::ConnectFailure, &[]);
                    self.emit(&owner.session, WebSocketEventType::Fallback, &[]);
                    guard.release();
                    let frames = (exchange.fallback)().await?;
                    return Ok(WebSocketChannelExecution {
                        frames,
                        http: Arc::new(Mutex::new(None)),
                        commit: None,
                    });
                }
            }
        };

        let checkpoint = socket
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .checkpoint_for_create();

        let mut create = match exchange.driver.create(checkpoint.as_deref()) {
            Ok(c) => c,
            Err(err) => {
                self.retire(&owner, &socket, None, false).await;
                guard.release();
                return Err(err);
            }
        };
        drop(checkpoint);
        if create.mode == ChannelMode::Full {
            socket
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear_checkpoint();
        }
        guard.retire_on_drop(socket.clone());

        // Drain the serialized payload on send; drivers only inspect `create.mode` in `observe`.
        let message = std::mem::take(&mut create.message);
        let outbound = if let Some(hook) = &self.settings.on_send {
            let ctx = WebSocketHookContext {
                session: owner.session.clone(),
                request: exchange.request.clone(),
            };
            match hook(ctx, message).await {
                Ok(frame) => frame,
                Err(err) => {
                    self.retire(&owner, &socket, None, false).await;
                    guard.release();
                    return Err(err);
                }
            }
        } else {
            message
        };

        let (tx, rx) = mpsc::unbounded_channel::<Result<String>>();
        let credits = Arc::new(Semaphore::new(EXCHANGE_FRAME_BUFFER));
        socket
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .begin_exchange(tx, credits.clone());

        let not_open_err = || {
            ws_transport_error(
                "WebSocket is not open",
                TransportOperation::Write,
                Some(&exchange.handshake.url),
                Some("closed"),
                Some(NetworkPhase::Send),
                Some(NetworkDelivery::NotSent),
                None,
            )
        };
        let send_res = match &socket.transport {
            ConnectionTransport::Duplex { sink, .. } => match TransportCheckout::checkout(sink) {
                Some(mut checkout) => {
                    let res = match checkout.as_mut() {
                        Some(s) => s.send(WebSocketFrame::Text(outbound)).await,
                        None => Err(not_open_err()),
                    };
                    checkout.checkin().await;
                    res
                }
                None => Err(not_open_err()),
            },
            ConnectionTransport::HalfDuplex { channel } => {
                match TransportCheckout::checkout(channel) {
                    Some(mut checkout) => {
                        let res = match checkout.as_mut() {
                            Some(ch) => ch.send(WebSocketFrame::Text(outbound)).await,
                            None => Err(not_open_err()),
                        };
                        checkout.checkin().await;
                        res
                    }
                    None => Err(not_open_err()),
                }
            }
        };

        if let Err(err) = send_res {
            let failure = attach_http_if_missing(err, socket.http.as_ref());
            let not_sent = matches!(
                failure.reason(),
                AiErrorReason::Network {
                    delivery: Some(NetworkDelivery::NotSent),
                    ..
                }
            );
            socket
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .abort_before_send();
            self.retire(&owner, &socket, None, false).await;
            if not_sent && self.settings.fallback == WebSocketFallback::Never {
                guard.release();
                return Err(failure);
            }
            if not_sent {
                self.emit(&owner.session, WebSocketEventType::Fallback, &[]);
                guard.release();
                let frames = (exchange.fallback)().await?;
                return Ok(WebSocketChannelExecution {
                    frames,
                    http: Arc::new(Mutex::new(None)),
                    commit: None,
                });
            }
            self.emit(&owner.session, WebSocketEventType::AmbiguousDelivery, &[]);
            self.record_stream_failure(&owner);
            guard.release();
            return Err(annotate_ws_error(
                failure,
                NetworkPhase::Send,
                NetworkDelivery::Ambiguous,
            ));
        }

        self.emit(&owner.session, WebSocketEventType::Send, &[]);

        let token = self.next_id.fetch_add(1, Ordering::Relaxed);
        let http_slot = Arc::new(Mutex::new(socket.http.clone()));

        let commit_owner = owner.clone();
        let commit_socket = socket.clone();
        let commit: Box<dyn FnOnce() + Send> = Box::new(move || {
            let still_current = commit_owner
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .socket()
                .is_some_and(|s| s.id == commit_socket.id);
            if !still_current {
                return;
            }
            commit_socket
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .commit_pending(token);
        });

        let close_rx = socket.close_tx.subscribe();
        let stream_state = PooledExchangeState {
            pool: self.clone(),
            owner,
            socket,
            permit: guard.into_permit(),
            rx,
            credits,
            received: 0,
            close_rx,
            driver: exchange.driver,
            create,
            url: exchange.handshake.url,
            request: if self.settings.on_receive.is_some() {
                exchange.request
            } else {
                None
            },
            fallback: (self.settings.fallback != WebSocketFallback::Never)
                .then_some(exchange.fallback),
            fallback_stream: None,
            idle_timeout,
            token,
            terminal: None,
            settled: false,
            done: false,
        };

        let frames: FrameStream = Box::pin(PooledExchangeStream {
            phase: PooledStreamPhase::Ready(Box::new(stream_state)),
            idle_sleep: None,
            idle_armed: false,
        });

        Ok(WebSocketChannelExecution {
            frames,
            http: http_slot,
            commit: Some(commit),
        })
    }
}

impl Drop for WebSocketPool {
    fn drop(&mut self) {
        let Ok(mut sessions) = self.sessions.lock() else {
            return;
        };
        let handle = tokio::runtime::Handle::try_current().ok();
        for (_, owner) in sessions.drain() {
            let (idle, socket) = match owner.lifecycle.lock() {
                Ok(mut st) => st.transition_to_closed(),
                Err(_) => continue,
            };
            if let Some(timer) = idle {
                timer.abort();
            }
            if let Some(sock) = socket {
                self.retire_sync_mark(&owner, &sock, None, false);
                if let Some(rt) = &handle {
                    rt.spawn(async move {
                        Self::close_connection_transport(&sock).await;
                    });
                }
            }
        }
    }
}

fn handshake_affinity(hs: &WebSocketHandshake) -> String {
    let entries: Vec<(&String, &String)> = hs.headers.iter().collect();
    let headers_json = serde_json::to_string(&entries).unwrap_or_default();
    format!("{}:{headers_json}", hs.url)
}

fn resolve_idle_timeout(
    options: &WebSocketOptions,
    request: Option<&TextRequest>,
) -> Result<Option<Duration>> {
    let request_timeout = request.and_then(|req| req.model.http().merge(&req.http).timeout);
    if let Some(cfg) = request_timeout {
        cfg.validate()?;
    }
    if let Some(t) = options.idle_timeout {
        t.validate()?;
        return Ok(match t {
            Timeout::Duration(d) => Some(d),
            Timeout::Disabled => None,
        });
    }
    if let Some(chunk) = request_timeout.and_then(|cfg| cfg.chunk) {
        return Ok(match chunk {
            Timeout::Duration(d) => Some(d),
            Timeout::Disabled => None,
        });
    }
    Ok(Some(DEFAULT_IDLE_TIMEOUT))
}

struct PooledExchangeState {
    pool: Arc<WebSocketPool>,
    owner: Arc<SessionState>,
    socket: Arc<PooledConnection>,
    permit: Option<OwnedSemaphorePermit>,
    rx: mpsc::UnboundedReceiver<Result<String>>,
    credits: Arc<Semaphore>,
    /// Data frames popped from `rx` on the duplex path, compared against `ActiveExchange::claimed`.
    received: usize,
    close_rx: watch::Receiver<bool>,
    driver: Box<dyn WebSocketChannelDriver>,
    create: ChannelCreate,
    url: String,
    request: Option<TextRequest>,
    fallback: Option<FallbackFactory>,
    fallback_stream: Option<FrameStream>,
    idle_timeout: Option<Duration>,
    token: u64,
    terminal: Option<TerminalKind>,
    settled: bool,
    done: bool,
}

#[derive(Debug, Clone, Copy)]
enum TerminalKind {
    Completed,
    Incomplete,
    ProviderFailure,
    Rejected(NetworkRecovery),
}

impl TerminalKind {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Incomplete => "incomplete",
            Self::ProviderFailure => "provider-failure",
            Self::Rejected(_) => "rejected",
        }
    }
}

impl PooledExchangeState {
    /// Perform the synchronous half of settlement (idempotent). Returns `true` when the caller
    /// must also close the socket's transport asynchronously.
    fn settle_sync_core(&mut self) -> bool {
        if self.settled {
            return false;
        }
        self.settled = true;

        let (delivery, claimed) = self
            .socket
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .finish_exchange();
        self.credits.close();
        // Prevent the reader from enqueueing a stray frame after we drain `rx` below; any
        // subsequent `tx.send` fails and triggers socket retirement in the reader.
        self.rx.close();

        // Any frame the duplex reader already claimed under the lifecycle lock beyond what we
        // popped is trailing data (even if still awaiting a credit or preempted before `tx.send`),
        // so retire the socket before releasing `self.permit` rather than letting a later exchange
        // reuse and get poisoned by it.
        let mut has_trailing = claimed > self.received;
        let mut has_queued_error = false;
        while let Ok(item) = self.rx.try_recv() {
            match item {
                Ok(_) => has_trailing = true,
                Err(_) => has_queued_error = true,
            }
        }

        if let Some(term) = self.terminal
            && !has_trailing
        {
            self.owner
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .reset_stream_failures();
            self.pool.emit(
                &self.owner.session,
                WebSocketEventType::Terminal,
                &[("type", term.as_str())],
            );
            if let TerminalKind::Rejected(rec) = term {
                self.pool.emit(
                    &self.owner.session,
                    WebSocketEventType::Rejection,
                    &[("recovery", recovery_str(rec))],
                );
            }
            let needs_close = match term {
                TerminalKind::Completed | TerminalKind::Incomplete if !has_queued_error => false,
                TerminalKind::Completed
                | TerminalKind::Incomplete
                | TerminalKind::ProviderFailure
                | TerminalKind::Rejected(_) => {
                    self.pool
                        .retire_sync_mark(&self.owner, &self.socket, None, false)
                }
            };
            self.pool.schedule_idle_close(&self.owner);
            return needs_close;
        }

        self.pool
            .emit(&self.owner.session, WebSocketEventType::Cancellation, &[]);
        self.socket
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear_checkpoint();
        let reason = if self.terminal.is_some() {
            ws_read_error(
                "WebSocket data arrived after the terminal event",
                "idle-data",
                &self.url,
                Some(NetworkDelivery::Accepted),
            )
        } else {
            ws_read_error(
                "Session WebSocket exchange did not reach a terminal event",
                "incomplete",
                &self.url,
                Some(if delivery == ActiveDelivery::ProviderObserved {
                    NetworkDelivery::Accepted
                } else {
                    NetworkDelivery::Ambiguous
                }),
            )
        };
        self.pool
            .retire_sync_mark(&self.owner, &self.socket, Some(reason), false)
    }

    fn settle_sync(&mut self) {
        if self.settle_sync_core()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let sock = self.socket.clone();
            handle.spawn(async move {
                WebSocketPool::close_connection_transport(&sock).await;
            });
        }
        self.permit.take();
    }

    async fn settle_async(&mut self) {
        if self.settle_sync_core() {
            WebSocketPool::close_connection_transport(&self.socket).await;
        }
        self.permit.take();
    }
}

impl Drop for PooledExchangeState {
    fn drop(&mut self) {
        self.settle_sync();
    }
}

type PooledStepFuture = Pin<
    Box<dyn std::future::Future<Output = (Option<Result<String>>, PooledExchangeState)> + Send>,
>;

enum PooledStreamPhase {
    Ready(Box<PooledExchangeState>),
    AsyncStep(PooledStepFuture),
    Done,
}

struct PooledExchangeStream {
    phase: PooledStreamPhase,
    /// Single lazily-allocated reusable timer for per-frame idle deadlines on the duplex fast path.
    idle_sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    idle_armed: bool,
}

impl PooledExchangeStream {
    /// Handle one received frame synchronously on the duplex fast path without allocating a boxed future.
    fn process_duplex_frame(state: &mut PooledExchangeState, frame: String) -> Result<String> {
        match state.driver.observe(&state.create, &frame) {
            Ok(ChannelObservation::Frame { frame }) => Ok(frame),
            Ok(ChannelObservation::Completed { frame, checkpoint }) => {
                state.terminal = Some(TerminalKind::Completed);
                state
                    .socket
                    .lifecycle
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stage_terminal(checkpoint.map(|cp| (state.token, cp)));
                state.settle_sync();
                state.done = true;
                Ok(frame)
            }
            Ok(ChannelObservation::Incomplete { frame }) => {
                state.terminal = Some(TerminalKind::Incomplete);
                state
                    .socket
                    .lifecycle
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stage_terminal(None);
                state.settle_sync();
                state.done = true;
                Ok(frame)
            }
            Ok(ChannelObservation::ProviderFailure { error }) => {
                state.terminal = Some(TerminalKind::ProviderFailure);
                state
                    .socket
                    .lifecycle
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stage_terminal(None);
                let err = attach_body_if_missing(error, &frame);
                Err(attach_http_if_missing(err, state.socket.http.as_ref()))
            }
            Ok(ChannelObservation::Rejected { error, recovery }) => {
                state.terminal = Some(TerminalKind::Rejected(recovery));
                state
                    .socket
                    .lifecycle
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stage_terminal(None);
                let err = attach_body_if_missing(error, &frame);
                Err(attach_http_if_missing(err, state.socket.http.as_ref()))
            }
            Err(err) => {
                let err = attach_body_if_missing(err, &frame);
                Err(attach_http_if_missing(err, state.socket.http.as_ref()))
            }
        }
    }
}

impl Stream for PooledExchangeStream {
    type Item = Result<String>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            match std::mem::replace(&mut this.phase, PooledStreamPhase::Done) {
                PooledStreamPhase::Done => return Poll::Ready(None),
                PooledStreamPhase::Ready(mut state) => {
                    if state.done {
                        return Poll::Ready(None);
                    }
                    // Fast path: duplex channel with no async on_receive hook and no active HTTP fallback.
                    // Polls rx directly with a single reusable Sleep timer — zero per-frame allocations!
                    if state.fallback_stream.is_none()
                        && state.socket.is_duplex()
                        && state.pool.settings.on_receive.is_none()
                    {
                        match state.rx.poll_recv(cx) {
                            Poll::Ready(Some(Ok(frame))) => {
                                this.idle_armed = false;
                                state.fallback = None;
                                state.received += 1;
                                state.credits.add_permits(1);
                                match Self::process_duplex_frame(&mut state, frame) {
                                    Ok(out_frame) => {
                                        this.phase = if state.done {
                                            PooledStreamPhase::Done
                                        } else {
                                            PooledStreamPhase::Ready(state)
                                        };
                                        return Poll::Ready(Some(Ok(out_frame)));
                                    }
                                    Err(err) => {
                                        this.phase = PooledStreamPhase::AsyncStep(Box::pin(
                                            settle_and_yield_err(*state, err),
                                        ));
                                        continue;
                                    }
                                }
                            }
                            Poll::Ready(Some(Err(err))) => {
                                this.idle_armed = false;
                                let is_1009_rejected = matches!(
                                    err.reason(),
                                    AiErrorReason::Network {
                                        delivery: Some(NetworkDelivery::Rejected),
                                        ..
                                    }
                                ) && err.code() == Some("1009");
                                if is_1009_rejected
                                    && state.pool.settings.fallback != WebSocketFallback::Never
                                    && state.fallback.is_some()
                                {
                                    this.phase = PooledStreamPhase::AsyncStep(Box::pin(
                                        handle_1009_fallback(*state),
                                    ));
                                    continue;
                                }
                                let err = attach_http_if_missing(err, state.socket.http.as_ref());
                                this.phase = PooledStreamPhase::AsyncStep(Box::pin(
                                    settle_and_yield_err(*state, err),
                                ));
                                continue;
                            }
                            Poll::Ready(None) => {
                                this.idle_armed = false;
                                let err = attach_http_if_missing(
                                    ws_transport_error(
                                        "Session WebSocket closed",
                                        TransportOperation::Read,
                                        Some(&state.url),
                                        Some("close"),
                                        Some(NetworkPhase::Close),
                                        Some(NetworkDelivery::Ambiguous),
                                        None,
                                    ),
                                    state.socket.http.as_ref(),
                                );
                                this.phase = PooledStreamPhase::AsyncStep(Box::pin(
                                    settle_and_yield_err(*state, err),
                                ));
                                continue;
                            }
                            Poll::Pending => {
                                if let Some(dur) = state.idle_timeout {
                                    if !this.idle_armed
                                        && let Some(deadline) = Instant::now().checked_add(dur)
                                    {
                                        match this.idle_sleep.as_mut() {
                                            Some(sleep) => sleep.as_mut().reset(deadline),
                                            None => {
                                                this.idle_sleep = Some(Box::pin(
                                                    tokio::time::sleep_until(deadline),
                                                ));
                                            }
                                        }
                                        this.idle_armed = true;
                                    }
                                    if this.idle_armed
                                        && let Some(sleep) = this.idle_sleep.as_mut()
                                        && sleep.as_mut().poll(cx).is_ready()
                                    {
                                        this.idle_armed = false;
                                        let delivery = match state
                                            .socket
                                            .lifecycle
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner)
                                            .active_delivery()
                                        {
                                            Some(ActiveDelivery::ProviderObserved) => {
                                                NetworkDelivery::Accepted
                                            }
                                            _ => NetworkDelivery::Ambiguous,
                                        };
                                        let err = attach_http_if_missing(
                                            ws_read_error(
                                                "Timed out waiting for WebSocket data",
                                                "idle-timeout",
                                                &state.url,
                                                Some(delivery),
                                            ),
                                            state.socket.http.as_ref(),
                                        );
                                        this.phase = PooledStreamPhase::AsyncStep(Box::pin(
                                            settle_and_yield_err(*state, err),
                                        ));
                                        continue;
                                    }
                                }
                                this.phase = PooledStreamPhase::Ready(state);
                                return Poll::Pending;
                            }
                        }
                    }

                    // Fallback / async-hook / half-duplex path: drive async step.
                    this.phase = PooledStreamPhase::AsyncStep(Box::pin(pooled_next_step(*state)));
                }
                PooledStreamPhase::AsyncStep(mut fut) => match fut.as_mut().poll(cx) {
                    Poll::Pending => {
                        this.phase = PooledStreamPhase::AsyncStep(fut);
                        return Poll::Pending;
                    }
                    Poll::Ready((item, state)) => {
                        this.phase = if state.done {
                            PooledStreamPhase::Done
                        } else {
                            PooledStreamPhase::Ready(Box::new(state))
                        };
                        return Poll::Ready(item);
                    }
                },
            }
        }
    }
}

async fn settle_and_yield_err(
    mut state: PooledExchangeState,
    err: AiError,
) -> (Option<Result<String>>, PooledExchangeState) {
    state.settle_async().await;
    state.done = true;
    (Some(Err(err)), state)
}

async fn handle_1009_fallback(
    mut state: PooledExchangeState,
) -> (Option<Result<String>>, PooledExchangeState) {
    let needs_close = state.settle_sync_core();
    // Transition to `HttpFallback` before releasing `state.permit` so a queued caller cannot
    // observe `Active` and open another WebSocket for this session.
    if state.pool.settings.fallback == WebSocketFallback::Sticky {
        state.pool.enter_http_fallback(&state.owner).await;
    }
    if needs_close {
        WebSocketPool::close_connection_transport(&state.socket).await;
    }
    state.pool.emit(
        &state.owner.session,
        WebSocketEventType::Fallback,
        &[("reason", "message-too-large")],
    );
    state.permit.take();
    let Some(fb_factory) = state.fallback.take() else {
        state.done = true;
        return (None, state);
    };
    match fb_factory().await {
        Ok(mut fb_stream) => {
            let first = fb_stream.next().await;
            if first.is_none() {
                state.done = true;
            } else {
                state.fallback_stream = Some(fb_stream);
            }
            (first, state)
        }
        Err(fb_err) => {
            state.done = true;
            (Some(Err(fb_err)), state)
        }
    }
}

async fn pooled_next_step(
    mut state: PooledExchangeState,
) -> (Option<Result<String>>, PooledExchangeState) {
    if let Some(fb) = state.fallback_stream.as_mut() {
        let next = fb.next().await;
        if next.is_none() {
            state.done = true;
        }
        return (next, state);
    }

    let raw_result = receive_one_frame(&mut state).await;
    let raw_frame = match raw_result {
        Ok(frame) => {
            state.fallback = None;
            frame
        }
        Err(err) => {
            let is_1009_rejected = matches!(
                err.reason(),
                AiErrorReason::Network {
                    delivery: Some(NetworkDelivery::Rejected),
                    ..
                }
            ) && err.code() == Some("1009");
            if is_1009_rejected
                && state.pool.settings.fallback != WebSocketFallback::Never
                && state.fallback.is_some()
            {
                return handle_1009_fallback(state).await;
            }
            state.settle_async().await;
            state.done = true;
            return (
                Some(Err(attach_http_if_missing(err, state.socket.http.as_ref()))),
                state,
            );
        }
    };

    let frame = if let Some(hook) = &state.pool.settings.on_receive {
        let ctx = WebSocketHookContext {
            session: state.owner.session.clone(),
            request: state.request.clone(),
        };
        match hook(ctx, raw_frame).await {
            Ok(f) => f,
            Err(err) => {
                state.settle_async().await;
                state.done = true;
                return (
                    Some(Err(attach_http_if_missing(err, state.socket.http.as_ref()))),
                    state,
                );
            }
        }
    } else {
        raw_frame
    };

    match state.driver.observe(&state.create, &frame) {
        Ok(ChannelObservation::Frame { frame }) => (Some(Ok(frame)), state),
        Ok(ChannelObservation::Completed { frame, checkpoint }) => {
            state.terminal = Some(TerminalKind::Completed);
            state
                .socket
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stage_terminal(checkpoint.map(|cp| (state.token, cp)));
            state.settle_async().await;
            state.done = true;
            (Some(Ok(frame)), state)
        }
        Ok(ChannelObservation::Incomplete { frame }) => {
            state.terminal = Some(TerminalKind::Incomplete);
            state
                .socket
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stage_terminal(None);
            state.settle_async().await;
            state.done = true;
            (Some(Ok(frame)), state)
        }
        Ok(ChannelObservation::ProviderFailure { error }) => {
            state.terminal = Some(TerminalKind::ProviderFailure);
            state
                .socket
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stage_terminal(None);
            state.settle_async().await;
            state.done = true;
            let err = attach_body_if_missing(error, &frame);
            (
                Some(Err(attach_http_if_missing(err, state.socket.http.as_ref()))),
                state,
            )
        }
        Ok(ChannelObservation::Rejected { error, recovery }) => {
            state.terminal = Some(TerminalKind::Rejected(recovery));
            state
                .socket
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stage_terminal(None);
            state.settle_async().await;
            state.done = true;
            let err = attach_body_if_missing(error, &frame);
            (
                Some(Err(attach_http_if_missing(err, state.socket.http.as_ref()))),
                state,
            )
        }
        Err(err) => {
            state.settle_async().await;
            state.done = true;
            let err = attach_body_if_missing(err, &frame);
            (
                Some(Err(attach_http_if_missing(err, state.socket.http.as_ref()))),
                state,
            )
        }
    }
}

async fn receive_one_frame(state: &mut PooledExchangeState) -> Result<String> {
    if state.socket.is_duplex() {
        let fut = state.rx.recv();
        let recv_opt = match state.idle_timeout {
            Some(dur) => match tokio::time::timeout(dur, fut).await {
                Ok(v) => v,
                Err(_) => {
                    let delivery = match state
                        .socket
                        .lifecycle
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .active_delivery()
                    {
                        Some(ActiveDelivery::ProviderObserved) => NetworkDelivery::Accepted,
                        _ => NetworkDelivery::Ambiguous,
                    };
                    return Err(ws_read_error(
                        "Timed out waiting for WebSocket data",
                        "idle-timeout",
                        &state.url,
                        Some(delivery),
                    ));
                }
            },
            None => fut.await,
        };
        match recv_opt {
            Some(Ok(frame)) => {
                state.received += 1;
                state.credits.add_permits(1);
                Ok(frame)
            }
            Some(Err(err)) => Err(err),
            None => Err(ws_transport_error(
                "Session WebSocket closed",
                TransportOperation::Read,
                Some(&state.url),
                Some("close"),
                Some(NetworkPhase::Close),
                Some(NetworkDelivery::Ambiguous),
                None,
            )),
        }
    } else {
        let ConnectionTransport::HalfDuplex { channel } = &state.socket.transport else {
            unreachable!()
        };
        let channel = channel.clone();
        let read_fut = async {
            let mut close_rx = state.close_rx.clone();
            let closed_read_err = || {
                ws_transport_error(
                    "Session WebSocket closed",
                    TransportOperation::Read,
                    Some(&state.url),
                    Some("close"),
                    Some(NetworkPhase::Close),
                    Some(NetworkDelivery::Ambiguous),
                    None,
                )
            };
            if *close_rx.borrow() {
                return Err((closed_read_err(), false));
            }
            let Some(mut checkout) = TransportCheckout::checkout(&channel) else {
                return Err((closed_read_err(), false));
            };
            let outcome = if let Some(ch) = checkout.as_mut() {
                tokio::select! {
                    _ = close_rx.changed() => Err((closed_read_err(), false)),
                    res = ch.recv() => match res {
                        Ok(Some(frame)) => {
                            let _ = state.socket.lifecycle.lock().unwrap_or_else(PoisonError::into_inner).on_provider_frame();
                            decode_ws_frame(frame, &state.url).map_err(|err| (err, true))
                        }
                        Ok(None) => {
                            let delivery = match state.socket.lifecycle.lock().unwrap_or_else(PoisonError::into_inner).active_delivery() {
                                Some(d) if d != ActiveDelivery::SendAttempted => NetworkDelivery::Accepted,
                                _ => NetworkDelivery::Ambiguous,
                            };
                            Err((
                                ws_transport_error(
                                    "WebSocket closed",
                                    TransportOperation::Read,
                                    Some(&state.url),
                                    Some("close"),
                                    Some(NetworkPhase::Close),
                                    Some(delivery),
                                    None,
                                ),
                                true,
                            ))
                        }
                        Err(err) => {
                            let (phase, code) = match err.reason() {
                                AiErrorReason::Network { phase, .. } => {
                                    (*phase, err.code().map(str::to_owned))
                                }
                                _ => (None, None),
                            };
                            let delivery = match state.socket.lifecycle.lock().unwrap_or_else(PoisonError::into_inner).active_delivery() {
                                Some(d) if d != ActiveDelivery::SendAttempted => NetworkDelivery::Accepted,
                                _ if code.as_deref() == Some("1009") => NetworkDelivery::Rejected,
                                _ => NetworkDelivery::Ambiguous,
                            };
                            let final_phase = if phase == Some(NetworkPhase::Close) {
                                NetworkPhase::Close
                            } else {
                                NetworkPhase::Receive
                            };
                            Err((annotate_ws_error(err, final_phase, delivery), true))
                        }
                    }
                }
            } else {
                Err((closed_read_err(), false))
            };
            checkout.checkin().await;
            outcome
        };

        let read_res = match state.idle_timeout {
            Some(dur) => match tokio::time::timeout(dur, read_fut).await {
                Ok(res) => res,
                Err(_) => {
                    let delivery = match state
                        .socket
                        .lifecycle
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .active_delivery()
                    {
                        Some(ActiveDelivery::ProviderObserved) => NetworkDelivery::Accepted,
                        _ => NetworkDelivery::Ambiguous,
                    };
                    return Err(ws_read_error(
                        "Timed out waiting for WebSocket data",
                        "idle-timeout",
                        &state.url,
                        Some(delivery),
                    ));
                }
            },
            None => read_fut.await,
        };
        match read_res {
            Ok(frame) => Ok(frame),
            Err((err, true)) => {
                // Match the duplex reader: poison-retire while the exchange is still `Active`
                // so `retire_sync_mark` counts this socket loss toward `stream_failures`.
                let poison = ws_transport_error(
                    err.message().to_owned(),
                    TransportOperation::Read,
                    Some(&state.url),
                    err.code(),
                    Some(NetworkPhase::Receive),
                    None,
                    None,
                );
                state
                    .pool
                    .retire(&state.owner, &state.socket, Some(poison), false)
                    .await;
                Err(err)
            }
            Err((err, false)) => Err(err),
        }
    }
}
pub(crate) fn decode_ws_frame(frame: WebSocketFrame, url: &str) -> Result<String> {
    match frame {
        WebSocketFrame::Text(text) => {
            if text.len() > MAX_FRAME_BYTES {
                let prefix: String = text.chars().take(OVERSIZED_BODY_PREFIX).collect();
                return Err(ws_transport_error(
                    "WebSocket message exceeds the 16 MiB limit",
                    TransportOperation::Read,
                    Some(url),
                    Some("message-too-large"),
                    Some(NetworkPhase::Receive),
                    None,
                    Some(prefix),
                ));
            }
            Ok(text)
        }
        WebSocketFrame::Binary(_) => Err(ws_read_error(
            "Unsupported binary WebSocket frame",
            "message",
            url,
            None,
        )),
    }
}

fn recovery_str(r: NetworkRecovery) -> &'static str {
    match r {
        NetworkRecovery::RetryConnect => "retry-connect",
        NetworkRecovery::RetryFull => "retry-full",
        NetworkRecovery::RotateAndRetryFull => "rotate-and-retry-full",
        NetworkRecovery::FallbackHttp => "fallback-http",
        NetworkRecovery::Fail => "fail",
    }
}

pub(crate) fn ws_transport_error(
    message: impl Into<String>,
    operation: TransportOperation,
    url: Option<&str>,
    code: Option<&str>,
    phase: Option<NetworkPhase>,
    delivery: Option<NetworkDelivery>,
    body: Option<String>,
) -> AiError {
    AiError::new(
        AiErrorReason::Network {
            transport: TransportType::Websocket,
            operation,
            url: url.map(str::to_owned),
            phase,
            delivery,
            recovery: None,
        },
        message.into(),
    )
    .with_body(body)
    .with_code(code.map(str::to_owned))
}

fn ws_read_error(
    message: &str,
    code: &str,
    url: &str,
    delivery: Option<NetworkDelivery>,
) -> AiError {
    ws_transport_error(
        message,
        TransportOperation::Read,
        Some(url),
        Some(code),
        Some(NetworkPhase::Receive),
        delivery,
        None,
    )
}

fn owner_closed_error(message: &str, phase: NetworkPhase) -> AiError {
    ws_transport_error(
        message,
        TransportOperation::Request,
        None,
        Some("owner-closed"),
        Some(phase),
        Some(NetworkDelivery::NotSent),
        None,
    )
}

fn annotate_ws_error(
    error: AiError,
    new_phase: NetworkPhase,
    new_delivery: NetworkDelivery,
) -> AiError {
    let message = error.message().to_owned();
    let body = error.body().map(str::to_owned);
    let http = error.http().cloned();
    let code = error.code().map(str::to_owned);
    let partial = error.partial().cloned();
    match error.into_reason() {
        AiErrorReason::Network {
            transport,
            operation,
            url,
            recovery,
            ..
        } => AiError::new(
            AiErrorReason::Network {
                transport,
                operation,
                url,
                phase: Some(new_phase),
                delivery: Some(new_delivery),
                recovery,
            },
            message,
        )
        .with_body(body)
        .with_http(http)
        .with_code(code)
        .with_partial(partial),
        other => AiError::new(other, message)
            .with_body(body)
            .with_http(http)
            .with_code(code)
            .with_partial(partial),
    }
}

fn attach_http_if_missing(error: AiError, http: Option<&HttpContext>) -> AiError {
    let Some(ctx) = http else {
        return error;
    };
    error.with_http_context(ctx.clone())
}

fn attach_body_if_missing(error: AiError, frame: &str) -> AiError {
    if error.body().is_some()
        || !matches!(
            error.reason(),
            AiErrorReason::InvalidOutput { .. } | AiErrorReason::Network { .. }
        )
    {
        return error;
    }
    error.with_body(Some(frame.to_owned()))
}

// =============================================================================
// Live tokio-tungstenite connector (feature = "websocket")
// =============================================================================

#[cfg(feature = "websocket")]
mod live {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use bytes::Bytes;
    use futures_util::stream::{SplitSink, SplitStream};
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpStream;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
    use tokio_tungstenite::tungstenite::{Error as WsError, Message as WsMessage};
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream as TungsteniteStream};

    use super::{MAX_FRAME_BYTES, OVERSIZED_BODY_PREFIX, ws_transport_error};
    use crate::error::{
        AiError, AiErrorReason, HttpContext, NetworkDelivery, NetworkPhase, Result,
        TransportOperation, TransportType,
    };
    use crate::transport::ws_trait::{
        SplitWebSocketChannel, WebSocketChannel, WebSocketConnector, WebSocketFrame,
        WebSocketHandshake, WebSocketSink, WebSocketStream, WsBoxFuture,
    };

    /// Live WebSocket connector backed by `tokio-tungstenite` + `rustls` (`ring`).
    #[derive(Debug, Clone, Default)]
    #[allow(clippy::exhaustive_structs, reason = "deliberately closed unit struct")]
    pub struct TungsteniteConnector;

    impl WebSocketConnector for TungsteniteConnector {
        fn connect(
            &self,
            _session: &str,
            handshake: WebSocketHandshake,
        ) -> WsBoxFuture<'_, Result<Box<dyn WebSocketChannel>>> {
            Box::pin(async move {
                let mut req = handshake
                    .url
                    .as_str()
                    .into_client_request()
                    .map_err(|err| {
                        ws_transport_error(
                            format!("Invalid WebSocket request URL: {err}"),
                            TransportOperation::Request,
                            Some(&handshake.url),
                            Some("invalid-url"),
                            Some(NetworkPhase::Prepare),
                            Some(NetworkDelivery::NotSent),
                            None,
                        )
                    })?;

                for (name, value) in &handshake.headers {
                    if let (Ok(hn), Ok(hv)) = (
                        HeaderName::from_bytes(name.as_bytes()),
                        HeaderValue::from_str(value),
                    ) {
                        req.headers_mut().insert(hn, hv);
                    }
                }
                if !handshake.protocols.is_empty()
                    && let Ok(hv) = HeaderValue::from_str(&handshake.protocols.join(", "))
                {
                    req.headers_mut().insert("sec-websocket-protocol", hv);
                }

                let mut config = WebSocketConfig::default();
                config.max_message_size = Some(MAX_FRAME_BYTES + 1);
                config.max_frame_size = Some(MAX_FRAME_BYTES + 1);

                let connector =
                    tokio_tungstenite::Connector::Rustls(crate::transport::tls_config());
                let (ws_stream, response) = tokio_tungstenite::connect_async_tls_with_config(
                    req,
                    Some(config),
                    false,
                    Some(connector),
                )
                .await
                .map_err(|err| map_connect_error(err, &handshake.url))?;
                let mut headers = BTreeMap::new();
                for (k, v) in response.headers() {
                    if let Ok(val) = v.to_str() {
                        headers.insert(k.as_str().to_ascii_lowercase(), val.to_owned());
                    }
                }
                let http = Some(HttpContext {
                    url: handshake.url.clone(),
                    status: response.status().as_u16(),
                    headers,
                });

                Ok(Box::new(TungsteniteChannel {
                    url: handshake.url,
                    http,
                    stream: Some(ws_stream),
                }) as Box<dyn WebSocketChannel>)
            })
        }
    }

    type InnerStream = TungsteniteStream<MaybeTlsStream<TcpStream>>;

    struct TungsteniteChannel {
        url: String,
        http: Option<HttpContext>,
        stream: Option<InnerStream>,
    }

    impl WebSocketChannel for TungsteniteChannel {
        fn send(&mut self, frame: WebSocketFrame) -> WsBoxFuture<'_, Result<()>> {
            Box::pin(async move {
                let Some(stream) = self.stream.as_mut() else {
                    return Err(ws_transport_error(
                        "WebSocket is closed",
                        TransportOperation::Write,
                        Some(&self.url),
                        Some("closed"),
                        Some(NetworkPhase::Send),
                        Some(NetworkDelivery::NotSent),
                        None,
                    ));
                };
                send_ws_message(stream, frame, &self.url).await
            })
        }

        fn recv(&mut self) -> WsBoxFuture<'_, Result<Option<WebSocketFrame>>> {
            Box::pin(async move {
                let Some(stream) = self.stream.as_mut() else {
                    return Ok(None);
                };
                let res = recv_ws_message(stream, &self.url).await;
                if let Err(err) = &res
                    && err.code() == Some("message-too-large")
                {
                    let _ = stream
                        .close(Some(CloseFrame {
                            code: CloseCode::Size,
                            reason: "Message too large".into(),
                        }))
                        .await;
                }
                res
            })
        }

        fn close(&mut self) -> WsBoxFuture<'_, Result<()>> {
            Box::pin(async move {
                if let Some(mut stream) = self.stream.take() {
                    let _ = stream.close(None).await;
                }
                Ok(())
            })
        }

        fn http(&self) -> Option<&HttpContext> {
            self.http.as_ref()
        }

        fn take_split(&mut self) -> Option<SplitWebSocketChannel> {
            let stream = self.stream.take()?;
            let (sink, reader) = stream.split();
            let oversized = Arc::new(AtomicBool::new(false));
            Some(SplitWebSocketChannel {
                sink: Box::new(TungsteniteSink {
                    url: self.url.clone(),
                    sink,
                    oversized: Arc::clone(&oversized),
                }),
                stream: Box::new(TungsteniteReader {
                    url: self.url.clone(),
                    reader,
                    oversized,
                }),
                http: self.http.clone(),
            })
        }
    }

    struct TungsteniteSink {
        url: String,
        sink: SplitSink<InnerStream, WsMessage>,
        oversized: Arc<AtomicBool>,
    }

    impl WebSocketSink for TungsteniteSink {
        fn send(&mut self, frame: WebSocketFrame) -> WsBoxFuture<'_, Result<()>> {
            Box::pin(async move { send_ws_message(&mut self.sink, frame, &self.url).await })
        }

        fn close(&mut self) -> WsBoxFuture<'_, Result<()>> {
            Box::pin(async move {
                if self.oversized.load(Ordering::Acquire) {
                    let _ = self
                        .sink
                        .send(WsMessage::Close(Some(CloseFrame {
                            code: CloseCode::Size,
                            reason: "Message too large".into(),
                        })))
                        .await;
                }
                let _ = self.sink.close().await;
                Ok(())
            })
        }
    }

    struct TungsteniteReader {
        url: String,
        reader: SplitStream<InnerStream>,
        oversized: Arc<AtomicBool>,
    }

    impl WebSocketStream for TungsteniteReader {
        fn recv(&mut self) -> WsBoxFuture<'_, Result<Option<WebSocketFrame>>> {
            Box::pin(async move {
                let res = recv_ws_message(&mut self.reader, &self.url).await;
                if let Err(err) = &res
                    && err.code() == Some("message-too-large")
                {
                    self.oversized.store(true, Ordering::Release);
                }
                res
            })
        }
    }

    async fn send_ws_message<S>(sink: &mut S, frame: WebSocketFrame, url: &str) -> Result<()>
    where
        S: futures_util::Sink<WsMessage, Error = WsError> + Unpin,
    {
        let msg = match frame {
            WebSocketFrame::Text(text) => WsMessage::Text(text.into()),
            WebSocketFrame::Binary(bytes) => WsMessage::Binary(bytes),
        };
        sink.send(msg).await.map_err(|err| {
            ws_transport_error(
                format!("Failed to send WebSocket message: {err}"),
                TransportOperation::Write,
                Some(url),
                None,
                Some(NetworkPhase::Send),
                Some(NetworkDelivery::NotSent),
                None,
            )
        })
    }

    async fn recv_ws_message<S>(stream: &mut S, url: &str) -> Result<Option<WebSocketFrame>>
    where
        S: futures_util::Stream<Item = std::result::Result<WsMessage, WsError>> + Unpin,
    {
        while let Some(item) = stream.next().await {
            match item {
                Ok(WsMessage::Text(text)) => {
                    let s = text.to_string();
                    if s.len() > MAX_FRAME_BYTES {
                        let prefix: String = s.chars().take(OVERSIZED_BODY_PREFIX).collect();
                        return Err(ws_transport_error(
                            "WebSocket message exceeds the 16 MiB limit",
                            TransportOperation::Read,
                            Some(url),
                            Some("message-too-large"),
                            Some(NetworkPhase::Receive),
                            None,
                            Some(prefix),
                        ));
                    }
                    return Ok(Some(WebSocketFrame::Text(s)));
                }
                Ok(WsMessage::Binary(bytes)) => {
                    if bytes.len() > MAX_FRAME_BYTES {
                        let end = bytes.len().min(OVERSIZED_BODY_PREFIX);
                        let prefix = String::from_utf8_lossy(&bytes[..end]).into_owned();
                        return Err(ws_transport_error(
                            "WebSocket message exceeds the 16 MiB limit",
                            TransportOperation::Read,
                            Some(url),
                            Some("message-too-large"),
                            Some(NetworkPhase::Receive),
                            None,
                            Some(prefix),
                        ));
                    }
                    return Ok(Some(WebSocketFrame::Binary(Bytes::from(bytes.to_vec()))));
                }
                Ok(WsMessage::Ping(_) | WsMessage::Pong(_) | WsMessage::Frame(_)) => continue,
                Ok(WsMessage::Close(frame)) => {
                    let (code_num, reason) = match frame {
                        Some(cf) => (u16::from(cf.code), cf.reason.to_string()),
                        None => (1005, String::new()),
                    };
                    return Err(ws_transport_error(
                        format!("WebSocket closed with code {code_num}"),
                        TransportOperation::Read,
                        Some(url),
                        Some(&code_num.to_string()),
                        Some(NetworkPhase::Close),
                        None,
                        if reason.is_empty() {
                            None
                        } else {
                            Some(reason)
                        },
                    ));
                }
                Err(WsError::Capacity(_)) => {
                    return Err(ws_transport_error(
                        "WebSocket message exceeds the 16 MiB limit",
                        TransportOperation::Read,
                        Some(url),
                        Some("message-too-large"),
                        Some(NetworkPhase::Receive),
                        None,
                        None,
                    ));
                }
                Err(err) => {
                    return Err(ws_transport_error(
                        format!("WebSocket error: {err}"),
                        TransportOperation::Read,
                        Some(url),
                        Some("message"),
                        Some(NetworkPhase::Receive),
                        None,
                        None,
                    ));
                }
            }
        }
        Ok(None)
    }

    fn map_connect_error(err: WsError, url: &str) -> AiError {
        if let WsError::Http(resp) = err {
            let status = resp.status().as_u16();
            let mut headers = BTreeMap::new();
            for (k, v) in resp.headers() {
                if let Ok(val) = v.to_str() {
                    headers.insert(k.as_str().to_ascii_lowercase(), val.to_owned());
                }
            }
            let body = resp
                .body()
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned());
            return AiError::new(
                AiErrorReason::Network {
                    transport: TransportType::Websocket,
                    operation: TransportOperation::Request,
                    url: Some(url.to_owned()),
                    phase: Some(NetworkPhase::Connect),
                    delivery: Some(NetworkDelivery::NotSent),
                    recovery: None,
                },
                format!("Failed to open WebSocket: HTTP {status}"),
            )
            .with_body(body)
            .with_http(Some(HttpContext {
                url: url.to_owned(),
                status,
                headers,
            }))
            .with_code(Some(status.to_string()));
        }
        ws_transport_error(
            format!("Failed to open WebSocket: {err}"),
            TransportOperation::Request,
            Some(url),
            None,
            Some(NetworkPhase::Connect),
            Some(NetworkDelivery::NotSent),
            None,
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use tokio::net::TcpListener;

        #[tokio::test]
        async fn recv_ws_message_rejects_oversized_binary_frame() {
            let oversized = WsMessage::Binary(vec![b'x'; MAX_FRAME_BYTES + 1].into());
            let mut stream = futures_util::stream::iter(vec![Ok(oversized)]);
            let Err(err) = recv_ws_message(&mut stream, "wss://example.invalid").await else {
                panic!("oversized binary frame must fail");
            };
            assert_eq!(err.code(), Some("message-too-large"));
            assert_eq!(err.body().map(str::len), Some(OVERSIZED_BODY_PREFIX));

            let exact = WsMessage::Binary(vec![b'x'; MAX_FRAME_BYTES].into());
            let mut ok_stream = futures_util::stream::iter(vec![Ok(exact)]);
            let frame = recv_ws_message(&mut ok_stream, "wss://example.invalid")
                .await
                .expect("exact limit binary frame must succeed");
            assert!(matches!(
                frame,
                Some(WebSocketFrame::Binary(b)) if b.len() == MAX_FRAME_BYTES
            ));
        }

        #[tokio::test]
        async fn tungstenite_channel_sends_1009_on_oversized_frame() {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut cfg = WebSocketConfig::default();
                cfg.max_message_size = Some(MAX_FRAME_BYTES + 16);
                cfg.max_frame_size = Some(MAX_FRAME_BYTES + 16);
                let mut ws = tokio_tungstenite::accept_async_with_config(tcp, Some(cfg))
                    .await
                    .unwrap();
                ws.send(WsMessage::Binary(vec![b'a'; MAX_FRAME_BYTES + 1].into()))
                    .await
                    .unwrap();
                ws.next().await
            });

            let connector = TungsteniteConnector;
            let mut channel = connector
                .connect(
                    "test",
                    WebSocketHandshake {
                        url: format!("ws://{addr}"),
                        headers: BTreeMap::new(),
                        protocols: Vec::new(),
                    },
                )
                .await
                .unwrap();
            let Err(err) = channel.recv().await else {
                panic!("oversized binary frame must fail");
            };
            assert_eq!(err.code(), Some("message-too-large"));

            let reply = server.await.unwrap();
            assert!(
                matches!(
                    reply,
                    Some(Ok(WsMessage::Close(Some(ref cf)))) if cf.code == CloseCode::Size
                ),
                "expected 1009 close frame, got {reply:?}"
            );
        }

        #[tokio::test]
        async fn tungstenite_split_channel_sends_1009_on_oversized_frame() {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut cfg = WebSocketConfig::default();
                cfg.max_message_size = Some(MAX_FRAME_BYTES + 16);
                cfg.max_frame_size = Some(MAX_FRAME_BYTES + 16);
                let mut ws = tokio_tungstenite::accept_async_with_config(tcp, Some(cfg))
                    .await
                    .unwrap();
                ws.send(WsMessage::Binary(vec![b'a'; MAX_FRAME_BYTES + 1].into()))
                    .await
                    .unwrap();
                ws.next().await
            });

            let connector = TungsteniteConnector;
            let mut channel = connector
                .connect(
                    "test",
                    WebSocketHandshake {
                        url: format!("ws://{addr}"),
                        headers: BTreeMap::new(),
                        protocols: Vec::new(),
                    },
                )
                .await
                .unwrap();
            let mut split = channel.take_split().expect("split channel");
            let Err(err) = split.stream.recv().await else {
                panic!("oversized binary frame must fail");
            };
            assert_eq!(err.code(), Some("message-too-large"));
            split.sink.close().await.unwrap();

            let reply = server.await.unwrap();
            assert!(
                matches!(
                    reply,
                    Some(Ok(WsMessage::Close(Some(ref cf))))
                        if cf.code == CloseCode::Size && cf.reason == "Message too large"
                ),
                "expected 1009 close frame, got {reply:?}"
            );
        }
    }
}

#[cfg(feature = "websocket")]
pub use live::TungsteniteConnector;
