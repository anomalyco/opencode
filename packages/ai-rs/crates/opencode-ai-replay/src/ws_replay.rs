//! WebSocket cassette replayer implementing `opencode_ai::transport::WebSocketConnector`
//! with exact `packages/http-recorder/src/websocket/recorder.ts` semantics.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use opencode_ai::error::{AiError, Result};
use opencode_ai::transport::ws_trait::{
    WebSocketChannel, WebSocketConnector, WebSocketFrame, WebSocketHandshake, WsBoxFuture,
};
use serde_json::Value;

use crate::matcher::canonicalize_json;
use crate::model::{
    BodyEncoding, Cassette, Interaction, WebSocketConnection, WebSocketEvent, WsDirection,
};
use crate::redactor::{RedactOptions, Redactor};

/// A recorded WebSocket interaction whose `connection` metadata has been validated once at load time.
#[derive(Debug, Clone)]
struct RecordedWsConnection {
    connection: WebSocketConnection,
    events: Vec<WebSocketEvent>,
}

/// Replay-only WebSocket connector backed by a recorded `@opencode/http-recorder` cassette.
#[derive(Clone)]
pub struct CassetteWebSocketConnector {
    name: String,
    source: Option<(PathBuf, [u8; 32])>,
    interactions: Arc<Vec<RecordedWsConnection>>,
    next_index: Arc<AtomicUsize>,
    redactor: Redactor,
}

impl CassetteWebSocketConnector {
    /// Load a WebSocket cassette by relative name (without `.json`) strictly from
    /// `packages/ai/test/fixtures/recordings/`.
    pub fn load(
        name: impl Into<String>,
        redact: RedactOptions,
    ) -> std::result::Result<Self, String> {
        let name = name.into();
        let loaded = crate::load_cassette(&name)?;
        let mut connector = Self::from_cassette(name, loaded.cassette, redact);
        connector.source = Some((loaded.path, loaded.sha256));
        Ok(connector)
    }

    pub fn from_cassette(
        name: impl Into<String>,
        cassette: Cassette,
        redact: RedactOptions,
    ) -> Self {
        let mut interactions: Vec<RecordedWsConnection> = cassette
            .interactions
            .into_iter()
            .filter_map(|ix| match ix {
                Interaction::Websocket(ws) => {
                    ws.connection.map(|connection| RecordedWsConnection {
                        connection,
                        events: ws.events,
                    })
                }
                Interaction::Http(_) => None,
            })
            .collect();
        interactions.sort_by_key(|ws| ws.connection.sequence);
        Self {
            name: name.into(),
            source: None,
            interactions: Arc::new(interactions),
            next_index: Arc::new(AtomicUsize::new(0)),
            redactor: Redactor::new(redact),
        }
    }

    /// Assert that every recorded WebSocket connection was consumed and the source recording
    /// file on disk is bit-for-bit unchanged.
    pub fn assert_exhausted(&self) {
        if let Some((path, expected_sha256)) = &self.source
            && let Err(err) = crate::verify_cassette_unchanged(path, expected_sha256)
        {
            panic!("{err}");
        }
        let used = self.next_index.load(Ordering::SeqCst);
        assert_eq!(
            used,
            self.interactions.len(),
            "Unused recorded WebSocket connections in {}: used {} of {}",
            self.name,
            used,
            self.interactions.len()
        );
    }

    pub fn connection_count(&self) -> usize {
        self.interactions.len()
    }
}

impl WebSocketConnector for CassetteWebSocketConnector {
    fn connect(
        &self,
        _session: &str,
        handshake: WebSocketHandshake,
    ) -> WsBoxFuture<'_, Result<Box<dyn WebSocketChannel>>> {
        Box::pin(async move {
            let index = self.next_index.fetch_add(1, Ordering::SeqCst);
            let Some(recorded) = self.interactions.get(index).cloned() else {
                self.next_index.fetch_sub(1, Ordering::SeqCst);
                return Err(AiError::invalid_request(format!(
                    "Missing recorded WebSocket connection {} in {}",
                    index + 1,
                    self.name
                )));
            };

            let normalized_url = self.redactor.redact_url(&handshake.url);
            if recorded.connection.url != normalized_url {
                return Err(AiError::invalid_request(format!(
                    "WebSocket connection {}: expected URL {}, received {}",
                    index + 1,
                    recorded.connection.url,
                    normalized_url
                )));
            }
            if recorded.connection.protocols != handshake.protocols {
                return Err(AiError::invalid_request(format!(
                    "WebSocket connection {}: expected protocols {:?}, received {:?}",
                    index + 1,
                    recorded.connection.protocols,
                    handshake.protocols
                )));
            }

            Ok(Box::new(ReplayWebSocketChannel {
                events: recorded.events,
                state: ChannelState::Open { position: 0 },
                redactor: self.redactor.clone(),
            }) as Box<dyn WebSocketChannel>)
        })
    }
}

enum ChannelState {
    Open { position: usize },
    Closed { position: usize },
}

struct ReplayWebSocketChannel {
    events: Vec<WebSocketEvent>,
    state: ChannelState,
    redactor: Redactor,
}

impl WebSocketChannel for ReplayWebSocketChannel {
    fn send(&mut self, frame: WebSocketFrame) -> WsBoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let ChannelState::Open { position } = &mut self.state else {
                return Err(AiError::invalid_request("WebSocket is closed"));
            };
            let actual = match frame {
                WebSocketFrame::Text(body) => WebSocketEvent::Text {
                    direction: WsDirection::Client,
                    body: self.redactor.redact_body(&body),
                },
                WebSocketFrame::Binary(bytes) => WebSocketEvent::Binary {
                    direction: WsDirection::Client,
                    body: STANDARD.encode(&bytes),
                    body_encoding: BodyEncoding::Base64,
                },
            };
            let expected = self.events.get(*position);
            if !expected.is_some_and(|exp| ws_events_match(&actual, exp)) {
                return Err(AiError::invalid_request(format!(
                    "WebSocket event {}: expected {:?}, received {:?}",
                    *position + 1,
                    expected,
                    actual
                )));
            }
            *position += 1;
            Ok(())
        })
    }

    fn recv(&mut self) -> WsBoxFuture<'_, Result<Option<WebSocketFrame>>> {
        Box::pin(async move {
            let ChannelState::Open { position } = &mut self.state else {
                return Ok(None);
            };
            let Some(event) = self.events.get(*position) else {
                let pos = *position;
                self.state = ChannelState::Closed { position: pos };
                return Ok(None);
            };
            if event.direction() != WsDirection::Server {
                return Err(AiError::invalid_request(format!(
                    "WebSocket event {}: caller waited for server frame while cassette expects a client send",
                    *position + 1
                )));
            }
            *position += 1;
            let frame = match event {
                WebSocketEvent::Text { body, .. } => WebSocketFrame::Text(body.clone()),
                WebSocketEvent::Binary { body, .. } => {
                    let decoded = STANDARD.decode(body).map_err(|err| {
                        AiError::invalid_output(
                            "websocket",
                            format!("Invalid base64 WS frame: {err}"),
                            None,
                        )
                    })?;
                    WebSocketFrame::Binary(Bytes::from(decoded))
                }
            };
            Ok(Some(frame))
        })
    }

    fn close(&mut self) -> WsBoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let position = match self.state {
                ChannelState::Open { position } | ChannelState::Closed { position } => position,
            };
            self.state = ChannelState::Closed { position };
            if position != self.events.len() {
                return Err(AiError::invalid_request(format!(
                    "WebSocket closed with unconsumed events: used {} of {}",
                    position,
                    self.events.len()
                )));
            }
            Ok(())
        })
    }
}

fn ws_events_match(actual: &WebSocketEvent, expected: &WebSocketEvent) -> bool {
    match (actual, expected) {
        (
            WebSocketEvent::Text {
                direction: da,
                body: ba,
            },
            WebSocketEvent::Text {
                direction: de,
                body: be,
            },
        ) if da == de => match (
            serde_json::from_str::<Value>(ba),
            serde_json::from_str::<Value>(be),
        ) {
            (Ok(ja), Ok(je)) => canonicalize_json(&ja) == canonicalize_json(&je),
            _ => ba == be,
        },
        (
            WebSocketEvent::Binary {
                direction: da,
                body: ba,
                ..
            },
            WebSocketEvent::Binary {
                direction: de,
                body: be,
                ..
            },
        ) => da == de && ba == be,
        _ => false,
    }
}
