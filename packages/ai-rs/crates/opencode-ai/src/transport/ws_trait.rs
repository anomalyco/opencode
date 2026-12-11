//! WebSocket transport traits shared between live connectors (behind the `websocket` feature)
//! and `opencode-ai-replay`'s in-place WebSocket cassette replayer.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use bytes::Bytes;

use crate::error::{HttpContext, Result};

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
}

impl WebSocketOptions {
    pub fn session(session: impl Into<String>) -> Self {
        Self {
            session: session.into(),
        }
    }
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
}

/// Opens WebSocket channels for a session.
pub trait WebSocketConnector: Send + Sync {
    fn connect(
        &self,
        session: &str,
        handshake: WebSocketHandshake,
    ) -> WsBoxFuture<'_, Result<Box<dyn WebSocketChannel>>>;
}
