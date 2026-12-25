//! Experimental live voice and camera-vision session endpoints
//! (`packages/protocol/src/groups/voice.ts`):
//! `GET /api/experimental/voice/models` and `POST /api/experimental/voice/session`.
//!
//! WebRTC SDP offers passed through [`VoiceTransportInput::WebRtc`] may include both audio and
//! video (`m=video` H.264/VP8 RTP) tracks; gateways such as `live-inference.opencode.ai` also
//! accept JPEG/PNG/WebP frames over the `oai-events` DataChannel via [`voice_video_frame_event`].

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::{Server, encode_component};
use crate::wire_error::WireError;

const VOICE_SESSION_TIMEOUT: Duration = Duration::from_secs(30);

/// Transport supported by a live voice model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceTransportType {
    WebRtc,
    WebSocket,
}

impl VoiceTransportType {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "webrtc" => Some(Self::WebRtc),
            "websocket" => Some(Self::WebSocket),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::WebRtc => "webrtc",
            Self::WebSocket => "websocket",
        }
    }
}

/// One voice model advertised by `GET /api/experimental/voice/models`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceModelInfo {
    pub model: String,
    pub name: String,
    pub engine: String,
    pub provider: String,
    pub transports: Vec<VoiceTransportType>,
    pub available: bool,
}

/// Response from `GET /api/experimental/voice/models`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoiceModels {
    pub models: Vec<VoiceModelInfo>,
    pub default: Option<String>,
}

/// Client transport input sent to `POST /api/experimental/voice/session`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceTransportInput {
    /// WebRTC SDP offer (may negotiate `m=audio`, `m=application` `oai-events`, and `m=video`
    /// H.264/VP8 RTP tracks for live camera or screen vision).
    WebRtc { sdp: String, dcid: Option<u16> },
    WebSocket,
}

/// Request payload for `POST /api/experimental/voice/session`.
#[derive(Clone, Debug)]
pub struct VoiceSessionRequest {
    pub model: String,
    pub transport: VoiceTransportInput,
    pub session: Option<Value>,
}

/// Negotiated live voice transport returned by `POST /api/experimental/voice/session`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceTransport {
    WebRtc { sdp: String, interaction: Option<String> },
    /// `interaction` is the provider session a Gemini Live Interactions socket attaches to with its first
    /// `interaction.connect` event (and reconnects to).
    WebSocket { url: String, token: String, expires_at: i64, interaction: Option<String> },
}

/// Builds a JSON `session.input_video.frame` event for the `oai-events` WebRTC DataChannel
/// (`format` is `"jpeg"`, `"png"`, or `"webp"`).
pub fn voice_video_frame_event(format: &str, frame_bytes: &[u8]) -> Value {
    json!({
        "type": "session.input_video.frame",
        "format": format,
        "data": STANDARD.encode(frame_bytes),
    })
}

pub fn parse_voice_models(v: &Value) -> VoiceModels {
    let data = v.get("data").filter(|d| d.is_object()).unwrap_or(v);
    let models = data["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let model = item["model"].as_str()?.trim();
            if model.is_empty() {
                return None;
            }
            let name = item["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(model);
            let engine = item["engine"].as_str().unwrap_or("");
            let provider = item["provider"].as_str().unwrap_or("");
            let transports = item["transports"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(VoiceTransportType::parse)
                .collect();
            let available = item["available"].as_bool().unwrap_or(false);
            Some(VoiceModelInfo {
                model: model.to_owned(),
                name: name.to_owned(),
                engine: engine.to_owned(),
                provider: provider.to_owned(),
                transports,
                available,
            })
        })
        .collect();
    let default = data["default"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    VoiceModels { models, default }
}

pub fn parse_voice_transport(v: &Value) -> Option<VoiceTransport> {
    let transport = v.get("data").and_then(|d| d.get("transport")).unwrap_or(v);
    let interaction = transport["interaction"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    match transport["type"].as_str()? {
        "webrtc" => Some(VoiceTransport::WebRtc { sdp: transport["sdp"].as_str()?.to_owned(), interaction }),
        "websocket" => Some(VoiceTransport::WebSocket {
            url: transport["url"].as_str()?.to_owned(),
            token: transport["token"].as_str()?.to_owned(),
            expires_at: transport["expiresAt"].as_i64().unwrap_or(0),
            interaction,
        }),
        _ => None,
    }
}

fn with_directory(base: &str, directory: Option<&str>) -> String {
    match directory.filter(|d| !d.is_empty()) {
        Some(dir) => format!("{base}?location[directory]={}", encode_component(dir)),
        None => base.to_owned(),
    }
}

impl Server {
    /// Lists live voice models (`GET /api/experimental/voice/models`), optionally scoped to
    /// `directory` so project `.opencode/opencode.jsonc` realtime configs are included.
    pub async fn voice_models(&self, directory: Option<&str>) -> Result<VoiceModels, WireError> {
        let path = with_directory("/api/experimental/voice/models", directory);
        self.get(&path).await.map(|v| parse_voice_models(&v))
    }

    /// Starts a live voice/vision session (`POST /api/experimental/voice/session`).
    pub async fn create_voice_session(
        &self,
        req: &VoiceSessionRequest,
        directory: Option<&str>,
    ) -> Result<Option<VoiceTransport>, WireError> {
        let transport = match &req.transport {
            VoiceTransportInput::WebRtc { sdp, dcid } => {
                let mut obj = json!({ "type": "webrtc", "sdp": sdp });
                if let Some(id) = dcid {
                    obj["dcid"] = json!(id);
                }
                obj
            }
            VoiceTransportInput::WebSocket => json!({ "type": "websocket" }),
        };
        let mut body = json!({
            "model": req.model,
            "transport": transport,
        });
        if let Some(session) = &req.session {
            body["session"] = session.clone();
        }
        let path = with_directory("/api/experimental/voice/session", directory);
        let v = self.write_within("POST", &path, Some(body), VOICE_SESSION_TIMEOUT).await?;
        Ok(parse_voice_transport(&v))
    }
}
