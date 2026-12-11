//! WebSocket transport traits shared between live connectors (behind the `websocket` feature)
//! and `opencode-ai-replay`'s in-place WebSocket cassette replayer.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use bytes::Bytes;

use crate::error::{HttpContext, Result};
use crate::schema::options::Timeout;

pub type WsBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where a WebSocket connects: URL, requested subprotocols, and handshake headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSocketHandshake {
    pub url: String,
    pub protocols: Vec<String>,
    pub headers: BTreeMap<String, String>,
}

impl WebSocketHandshake {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            protocols: Vec::new(),
            headers: BTreeMap::new(),
        }
    }

    pub fn set_header(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
    }
}

/// One WebSocket message frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebSocketFrame {
    Text(String),
    Binary(Bytes),
}

/// Per-call WebSocket session options (e.g. OpenAI Responses WS session pooling).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSocketOptions {
    pub session: String,
    /// Per-frame receive timeout while awaiting response frames.
    /// Defaults to the request's chunk timeout, else 30 minutes.
    pub idle_timeout: Option<Timeout>,
}

impl WebSocketOptions {
    pub fn session(session: impl Into<String>) -> Self {
        Self {
            session: session.into(),
            idle_timeout: None,
        }
    }

    pub fn idle_timeout(mut self, timeout: impl Into<Timeout>) -> Self {
        self.idle_timeout = Some(timeout.into());
        self
    }

    pub fn no_idle_timeout(mut self) -> Self {
        self.idle_timeout = Some(Timeout::Disabled);
        self
    }
}

/// Write half of a full-duplex WebSocket channel.
pub trait WebSocketSink: Send {
    fn send(&mut self, frame: WebSocketFrame) -> WsBoxFuture<'_, Result<()>>;
    fn close(&mut self) -> WsBoxFuture<'_, Result<()>>;
}

/// Read half of a full-duplex WebSocket channel.
pub trait WebSocketStream: Send {
    /// Receive the next frame, or `Ok(None)` on normal close.
    fn recv(&mut self) -> WsBoxFuture<'_, Result<Option<WebSocketFrame>>>;
}

/// Split full-duplex WebSocket channel enabling concurrent background reads and writes.
pub struct SplitWebSocketChannel {
    pub sink: Box<dyn WebSocketSink>,
    pub stream: Box<dyn WebSocketStream>,
    pub http: Option<HttpContext>,
}

/// One open WebSocket channel.
pub trait WebSocketChannel: Send {
    fn send(&mut self, frame: WebSocketFrame) -> WsBoxFuture<'_, Result<()>>;
    /// Receive the next frame, or `Ok(None)` on normal close.
    fn recv(&mut self) -> WsBoxFuture<'_, Result<Option<WebSocketFrame>>>;
    fn close(&mut self) -> WsBoxFuture<'_, Result<()>>;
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
    fn connect(
        &self,
        session: &str,
        handshake: WebSocketHandshake,
    ) -> WsBoxFuture<'_, Result<Box<dyn WebSocketChannel>>>;
}
