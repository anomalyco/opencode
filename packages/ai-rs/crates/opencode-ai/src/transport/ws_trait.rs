//! WebSocket transport traits shared between live connectors (behind the `websocket` feature)
//! and `opencode-ai-replay`'s in-place WebSocket cassette replayer.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use bytes::Bytes;

use crate::error::{HttpContext, Result};
use crate::schema::options::Timeout;

/// Boxed `Send` future returned across async trait boundaries.
pub type WsBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where a WebSocket connects: URL, requested subprotocols, and handshake headers.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebSocketHandshake {
    /// Target URL of the request or resource.
    pub url: String,
    /// Protocols.
    pub protocols: Vec<String>,
    /// HTTP headers associated with the request or response.
    pub headers: BTreeMap<String, String>,
}

impl WebSocketHandshake {
    /// Create a new `WebSocketHandshake`.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            protocols: Vec::new(),
            headers: BTreeMap::new(),
        }
    }

    /// Set set header.
    pub fn set_header(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
    }

    /// Build a handshake from compiled HTTP POST headers, omitting `content-length` and the
    /// default `content-type: application/json` unless explicitly set in model or request headers.
    pub(crate) fn from_http_headers(
        url: impl Into<String>,
        http_headers: &BTreeMap<String, String>,
        model_headers: &BTreeMap<String, String>,
        request_headers: &BTreeMap<String, String>,
    ) -> Self {
        let is_explicit = |name: &str| {
            request_headers
                .keys()
                .chain(model_headers.keys())
                .any(|k| k.eq_ignore_ascii_case(name))
        };
        let explicit_content_type = is_explicit("content-type");
        let explicit_content_encoding = is_explicit("content-encoding");
        let mut handshake = Self::new(url);
        for (k, v) in http_headers {
            if k == "content-length"
                || (k == "content-type" && !explicit_content_type)
                || (k == "content-encoding" && !explicit_content_encoding)
            {
                continue;
            }
            handshake.set_header(k.clone(), v.clone());
        }
        handshake
    }
}

impl std::fmt::Debug for WebSocketHandshake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSocketHandshake")
            .field("url", &crate::secret::RedactedUrl(&self.url))
            .field("protocols", &self.protocols)
            .field("headers", &crate::secret::RedactedHeaders(&self.headers))
            .finish()
    }
}

/// One WebSocket message frame.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::exhaustive_enums, reason = "deliberately closed enum")]
pub enum WebSocketFrame {
    /// Text variant.
    Text(String),
    /// Binary variant.
    Binary(Bytes),
}

/// Per-call WebSocket session options (e.g. OpenAI Responses WS session pooling).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebSocketOptions {
    /// Session.
    pub session: String,
    /// Per-frame receive timeout while awaiting response frames.
    /// Defaults to the request's chunk timeout, else 30 minutes.
    pub idle_timeout: Option<Timeout>,
}

impl WebSocketOptions {
    /// Session.
    pub fn session(session: impl Into<String>) -> Self {
        Self {
            session: session.into(),
            idle_timeout: None,
        }
    }

    /// Set idle timeout.
    pub fn idle_timeout(mut self, timeout: impl Into<Timeout>) -> Self {
        self.idle_timeout = Some(timeout.into());
        self
    }

    /// Set no idle timeout.
    pub fn no_idle_timeout(mut self) -> Self {
        self.idle_timeout = Some(Timeout::Disabled);
        self
    }
}

/// Write half of a full-duplex WebSocket channel.
pub trait WebSocketSink: Send {
    /// Set send.
    fn send(&mut self, frame: WebSocketFrame) -> WsBoxFuture<'_, Result<()>>;
    /// Set close.
    fn close(&mut self) -> WsBoxFuture<'_, Result<()>>;
}

/// Read half of a full-duplex WebSocket channel.
pub trait WebSocketStream: Send {
    /// Receive the next frame, or `Ok(None)` on normal close.
    fn recv(&mut self) -> WsBoxFuture<'_, Result<Option<WebSocketFrame>>>;
}

/// Split full-duplex WebSocket channel enabling concurrent background reads and writes.
#[non_exhaustive]
pub struct SplitWebSocketChannel {
    /// Sink.
    pub sink: Box<dyn WebSocketSink>,
    /// Stream.
    pub stream: Box<dyn WebSocketStream>,
    /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
    pub http: Option<HttpContext>,
}

impl SplitWebSocketChannel {
    /// Create a new `SplitWebSocketChannel`.
    pub fn new(sink: Box<dyn WebSocketSink>, stream: Box<dyn WebSocketStream>) -> Self {
        Self {
            sink,
            stream,
            http: None,
        }
    }

    /// Attach HTTP handshake diagnostics.
    pub fn http(mut self, http: HttpContext) -> Self {
        self.http = Some(http);
        self
    }
}

/// One open WebSocket channel.
pub trait WebSocketChannel: Send {
    /// Set send.
    fn send(&mut self, frame: WebSocketFrame) -> WsBoxFuture<'_, Result<()>>;
    /// Receive the next frame, or `Ok(None)` on normal close.
    fn recv(&mut self) -> WsBoxFuture<'_, Result<Option<WebSocketFrame>>>;
    /// Set close.
    fn close(&mut self) -> WsBoxFuture<'_, Result<()>>;
    /// Return HTTP.
    fn http(&self) -> Option<&HttpContext> {
        None
    }

    /// Optional extraction of independent read and write halves for full-duplex background reading.
    ///
    /// Half-duplex channels (such as sequential cassette replayers) keep the default `None`.
    fn take_split(&mut self) -> Option<SplitWebSocketChannel> {
        None
    }
}

/// Opens WebSocket channels for a session.
pub trait WebSocketConnector: Send + Sync {
    /// Return connect.
    fn connect(
        &self,
        session: &str,
        handshake: WebSocketHandshake,
    ) -> WsBoxFuture<'_, Result<Box<dyn WebSocketChannel>>>;
}
