//! Cartesia Speech (`/tts/bytes`, `/tts/sse`) protocol mirroring
//! `packages/ai/src/protocols/cartesia-speech.ts`.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::classify::{ProviderFailureInput, classify_provider_failure};
use crate::error::{AiError, Result};
use crate::media::speech::{
    SpeechEvent, SpeechEventStream, SpeechProtocol, SpeechRequest, SpeechTimestamp,
};
use crate::media::{MediaBody, MediaMode, SentBodyMeta};
use crate::protocols::shared::json_number_f64;
use crate::protocols::speech_common::{
    PcmEncoding, container, finish_audio, pcm, timestamps_event,
};
use crate::schema::options::{NativeOptions, deep_merge_json};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

pub const DEFAULT_BASE_URL: &str = "https://api.cartesia.ai";
pub const API_VERSION: &str = "2026-08-14";
pub const BYTES_PATH: &str = "/tts/bytes";
pub const SSE_PATH: &str = "/tts/sse";
const DEFAULT_SAMPLE_RATE: u32 = 44100;
const DEFAULT_BIT_RATE: u32 = 128000;

/// Typed provider-native options for Cartesia Speech; unknown keys pass through unchanged.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CartesiaSpeechOptions {
    #[serde(rename = "sampleRate", skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(rename = "bitRate", skip_serializing_if = "Option::is_none")]
    pub bit_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_config: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pronunciation_dict_id: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CartesiaSpeechOptions {
    pub fn sample_rate(mut self, rate: u32) -> Self {
        self.sample_rate = Some(rate);
        self
    }

    pub fn bit_rate(mut self, rate: u32) -> Self {
        self.bit_rate = Some(rate);
        self
    }

    pub fn encoding(mut self, encoding: impl Into<String>) -> Self {
        self.encoding = Some(encoding.into());
        self
    }

    pub fn extra(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.extra.insert(key.into(), value.into());
        self
    }
}

impl From<CartesiaSpeechOptions> for NativeOptions {
    fn from(options: CartesiaSpeechOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct CartesiaSpeechProtocol;

fn uses_sse(request: &SpeechRequest, mode: MediaMode) -> bool {
    mode == MediaMode::Stream || request.timestamps == Some(true)
}

#[derive(Debug, Clone)]
enum CartesiaOutput {
    Mp3 {
        sample_rate: u32,
        bit_rate: u32,
    },
    Raw {
        encoding: PcmEncoding,
        sample_rate: u32,
    },
    Wav {
        encoding: PcmEncoding,
        sample_rate: u32,
    },
}

impl CartesiaOutput {
    fn to_json(&self) -> Value {
        match self {
            Self::Mp3 {
                sample_rate,
                bit_rate,
            } => json!({
                "container": "mp3",
                "sample_rate": sample_rate,
                "bit_rate": bit_rate,
            }),
            Self::Raw {
                encoding,
                sample_rate,
            } => json!({
                "container": "raw",
                "encoding": encoding.as_str(),
                "sample_rate": sample_rate,
            }),
            Self::Wav {
                encoding,
                sample_rate,
            } => json!({
                "container": "wav",
                "encoding": encoding.as_str(),
                "sample_rate": sample_rate,
            }),
        }
    }
}

fn resolve_output_format(request: &SpeechRequest, mode: MediaMode) -> Result<CartesiaOutput> {
    let provider = request.model.provider();
    let route = request.model.api().name();
    let sse = uses_sse(request, mode);
    let format = request
        .format
        .as_deref()
        .unwrap_or(if sse { "pcm" } else { "mp3" });

    let container_name = match format {
        "pcm" => "raw",
        "wav" => "wav",
        "mp3" => "mp3",
        other => {
            return Err(AiError::unsupported_for(
                "media.format",
                provider,
                route,
                format!("Cartesia supports the pcm, wav, and mp3 formats, not \"{other}\""),
            ));
        }
    };
    if sse && container_name != "raw" {
        return Err(AiError::unsupported_for(
            "media.format",
            provider,
            route,
            format!(
                "Cartesia streams and timestamps only raw PCM; request format \"pcm\" instead of \"{format}\""
            ),
        ));
    }

    let sample_rate = request
        .native
        .get("sampleRate")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(DEFAULT_SAMPLE_RATE);

    if container_name == "mp3" {
        let bit_rate = request
            .native
            .get("bitRate")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(DEFAULT_BIT_RATE);
        return Ok(CartesiaOutput::Mp3 {
            sample_rate,
            bit_rate,
        });
    }

    let encoding = request
        .native
        .get("encoding")
        .and_then(Value::as_str)
        .and_then(PcmEncoding::from_str_opt)
        .unwrap_or(PcmEncoding::PcmS16le);

    if container_name == "raw" {
        Ok(CartesiaOutput::Raw {
            encoding,
            sample_rate,
        })
    } else {
        Ok(CartesiaOutput::Wav {
            encoding,
            sample_rate,
        })
    }
}

#[derive(Debug, Deserialize)]
struct WordTimestamps {
    words: Vec<String>,
    start: Vec<f64>,
    end: Vec<f64>,
}

#[derive(Debug, Deserialize)]
struct RawCartesiaEvent {
    #[serde(rename = "type")]
    event_type: String,
    data: Option<String>,
    word_timestamps: Option<WordTimestamps>,
    status_code: Option<u16>,
    title: Option<String>,
    message: Option<String>,
}

/// Typed Cartesia SSE frame decoded once at the stream boundary.
enum CartesiaFrame {
    Chunk(Bytes),
    Timestamps(Vec<SpeechTimestamp>),
    Done,
    Error(AiError),
    Unknown,
}

/// Explicit state machine for Cartesia SSE streaming.
enum CartesiaStreamState {
    Streaming { chunks: Vec<Bytes> },
    Done { chunks: Vec<Bytes> },
}

fn parse_cartesia_frame(route_id: &str, frame: &str) -> Result<CartesiaFrame> {
    let ev: RawCartesiaEvent = serde_json::from_str(frame).map_err(|err| {
        AiError::invalid_output(
            route_id,
            format!("Cartesia sent an invalid stream event: {err}"),
            Some(frame.to_owned()),
        )
    })?;
    match ev.event_type.as_str() {
        "chunk" => match ev.data {
            Some(b64) => STANDARD
                .decode(&b64)
                .map(|b| CartesiaFrame::Chunk(Bytes::from(b)))
                .map_err(|err| {
                    AiError::invalid_output(
                        route_id,
                        format!("Cartesia sent invalid chunk base64: {err}"),
                        Some(frame.to_owned()),
                    )
                }),
            None => Ok(CartesiaFrame::Unknown),
        },
        "timestamps" => match ev.word_timestamps {
            Some(wt) => match timestamps_event(&wt.words, &wt.start, &wt.end) {
                Some(SpeechEvent::Timestamps { items }) => Ok(CartesiaFrame::Timestamps(items)),
                _ => Ok(CartesiaFrame::Unknown),
            },
            None => Ok(CartesiaFrame::Unknown),
        },
        "done" => Ok(CartesiaFrame::Done),
        "error" => {
            let title_part = ev
                .title
                .as_deref()
                .map_or_else(String::new, |t| format!(" ({t})"));
            let msg = ev.message.as_deref().unwrap_or("unknown error");
            let reason = classify_provider_failure(ProviderFailureInput {
                message: format!("Cartesia stream failed{title_part}: {msg}"),
                status: ev.status_code,
                raw_body: Some(frame.to_owned()),
                data: None,
                http: None,
                retry_after_ms: None,
                rate_limit: None,
            });
            Ok(CartesiaFrame::Error(AiError::new(reason)))
        }
        _ => Ok(CartesiaFrame::Unknown),
    }
}

impl SpeechProtocol for CartesiaSpeechProtocol {
    fn id(&self) -> &'static str {
        "cartesia-speech"
    }

    fn name(&self) -> &'static str {
        "Cartesia"
    }

    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        &[("cartesia-version", API_VERSION)]
    }

    fn path(&self, request: &SpeechRequest, mode: MediaMode) -> String {
        if uses_sse(request, mode) {
            SSE_PATH.to_owned()
        } else {
            BYTES_PATH.to_owned()
        }
    }

    fn encode_request(&self, request: &SpeechRequest, mode: MediaMode) -> Result<MediaBody> {
        let provider = request.model.provider();
        let route = request.model.api().name();

        if request.instructions.is_some() {
            return Err(AiError::unsupported_for(
                "media.instructions",
                provider,
                route,
                format!("{provider}/{route} does not support instructions"),
            ));
        }
        let Some(voice) = request.voice.as_ref().map(|v| v.as_str().to_owned()) else {
            return Err(AiError::invalid_request(format!(
                "{} requires a voice id; pass it as `voice`",
                self.name()
            )));
        };

        let out_fmt = resolve_output_format(request, mode)?;

        let mut body = Map::new();
        body.insert(
            "model_id".into(),
            Value::String(request.model.id().to_owned()),
        );
        body.insert("transcript".into(), Value::String(request.text.clone()));
        body.insert("voice".into(), Value::String(voice));
        body.insert("output_format".into(), out_fmt.to_json());
        if let Some(language) = &request.language {
            body.insert("language".into(), Value::String(language.clone()));
        }
        if let Some(speed) = request.speed
            && let Some(num) = json_number_f64(speed.get())
        {
            body.insert("generation_config".into(), json!({ "speed": num }));
        }
        if request.timestamps == Some(true) {
            body.insert("add_timestamps".into(), Value::Bool(true));
        }

        let native: Map<String, Value> = request
            .native
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "sampleRate" | "bitRate" | "encoding"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !native.is_empty() {
            deep_merge_json(&mut body, native);
        }
        if let Some(overlay) = &request.http.body {
            deep_merge_json(&mut body, overlay.clone());
        }

        Ok(MediaBody::json(body))
    }

    fn decode_stream(
        &self,
        request: &SpeechRequest,
        mode: MediaMode,
        _meta: &SentBodyMeta,
        response: ExecutedResponse,
    ) -> SpeechEventStream {
        let sse_mode = uses_sse(request, mode);
        let out_fmt = resolve_output_format(request, mode);
        let route_id = request.model.api().name().to_owned();

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<SpeechEvent>>(32);
        tokio::spawn(async move {
            let desc = match out_fmt {
                Ok(CartesiaOutput::Raw {
                    encoding,
                    sample_rate,
                }) => pcm(encoding, Some(sample_rate), None),
                Ok(CartesiaOutput::Mp3 { sample_rate, .. }) => container("mp3", Some(sample_rate)),
                Ok(CartesiaOutput::Wav { sample_rate, .. }) => container("wav", Some(sample_rate)),
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };

            if sse_mode {
                let mut state = CartesiaStreamState::Streaming { chunks: Vec::new() };
                let mut sse = SseStream::new(response.body, SseOptions::default());
                while let Some(item) = sse.next().await {
                    let frame = match item {
                        Ok(ev) => ev.data,
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    };
                    let decoded = match parse_cartesia_frame(&route_id, &frame) {
                        Ok(f) => f,
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    };
                    match decoded {
                        CartesiaFrame::Chunk(chunk) if !chunk.is_empty() => {
                            match &mut state {
                                CartesiaStreamState::Streaming { chunks }
                                | CartesiaStreamState::Done { chunks } => {
                                    chunks.push(chunk.clone())
                                }
                            }
                            if tx
                                .send(Ok(SpeechEvent::AudioDelta { chunk }))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        CartesiaFrame::Chunk(_) | CartesiaFrame::Unknown => {}
                        CartesiaFrame::Timestamps(items) => {
                            if tx
                                .send(Ok(SpeechEvent::Timestamps { items }))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        CartesiaFrame::Done => {
                            let chunks = match state {
                                CartesiaStreamState::Streaming { chunks }
                                | CartesiaStreamState::Done { chunks } => chunks,
                            };
                            state = CartesiaStreamState::Done { chunks };
                        }
                        CartesiaFrame::Error(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    }
                }
                let final_event = match state {
                    CartesiaStreamState::Streaming { .. } => Err(AiError::incomplete_stream(
                        "The provider response ended unexpectedly.",
                    )),
                    CartesiaStreamState::Done { chunks } => {
                        finish_audio(&route_id, chunks, desc, None, None, None)
                    }
                };
                let _ = tx.send(final_event).await;
            } else {
                let mut chunks = Vec::new();
                let mut body_stream = response.body;
                while let Some(item) = body_stream.next().await {
                    let chunk = match item {
                        Ok(b) => b,
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    };
                    if !chunk.is_empty() {
                        chunks.push(chunk.clone());
                        if tx
                            .send(Ok(SpeechEvent::AudioDelta { chunk }))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                let _ = tx
                    .send(finish_audio(&route_id, chunks, desc, None, None, None))
                    .await;
            }
        });

        SpeechEventStream::new(futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        }))
    }
}

/// Construct the reusable Cartesia Speech [`Api`].
pub fn api() -> Api {
    Api::speech("cartesia-speech", Arc::new(CartesiaSpeechProtocol))
}
