//! OpenAI Speech (`/audio/speech`) protocol mirroring `packages/ai/src/protocols/openai-speech.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::media::speech::{SpeechEvent, SpeechEventStream, SpeechProtocol, SpeechRequest};
use crate::media::{MediaBody, MediaMode, SentBodyMeta};
use crate::protocols::shared::json_number_f64;
use crate::protocols::speech_common::{PcmEncoding, container, finish_audio, pcm};
use crate::schema::events::{AudioMeter, Usage, UsageFlow};
use crate::schema::options::{NativeOptions, deep_merge_json};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
pub const PATH: &str = "/audio/speech";
const PCM_SAMPLE_RATE: u32 = 24000;
const FORMATS: &[&str] = &["mp3", "opus", "aac", "flac", "wav", "pcm"];

/// Typed provider-native options for OpenAI Speech; unknown keys pass through unchanged.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenAiSpeechOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_format: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl OpenAiSpeechOptions {
    pub fn stream_format(mut self, format: impl Into<String>) -> Self {
        self.stream_format = Some(format.into());
        self
    }

    pub fn extra(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.extra.insert(key.into(), value.into());
        self
    }
}

impl From<OpenAiSpeechOptions> for NativeOptions {
    fn from(options: OpenAiSpeechOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct OpenAiSpeechProtocol;

fn supports_sse(model_id: &str) -> bool {
    !matches!(model_id, "tts-1" | "tts-1-hd")
        && !model_id.starts_with("tts-1-")
        && !model_id.starts_with("tts-1-hd-")
}

#[derive(Debug, Deserialize)]
struct WireDoneUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

/// Typed OpenAI Speech SSE frame decoded once at the stream boundary.
enum OpenAiSpeechFrame {
    AudioDelta(Bytes),
    AudioDone(Option<Box<Usage>>),
    Unknown,
}

/// Explicit state machine for OpenAI Speech SSE streaming.
enum SseStreamState {
    Streaming {
        chunks: Vec<Bytes>,
    },
    Done {
        chunks: Vec<Bytes>,
        usage: Option<Box<Usage>>,
    },
}

fn parse_sse_frame(route_id: &str, metadata_key: &str, frame: &str) -> Result<OpenAiSpeechFrame> {
    let parsed: Value = serde_json::from_str(frame).map_err(|err| {
        AiError::invalid_output(
            route_id,
            format!("OpenAI Speech sent an invalid stream event: {err}"),
            Some(frame.to_owned()),
        )
    })?;
    let event_type = parsed.get("type").and_then(Value::as_str).ok_or_else(|| {
        AiError::invalid_output(
            route_id,
            "OpenAI Speech sent a stream event missing `type`",
            Some(frame.to_owned()),
        )
    })?;
    match event_type {
        "speech.audio.delta" => {
            let b64 = parsed.get("audio").and_then(Value::as_str).ok_or_else(|| {
                AiError::invalid_output(
                    route_id,
                    "OpenAI Speech delta missing `audio` string",
                    Some(frame.to_owned()),
                )
            })?;
            let bytes = STANDARD.decode(b64).map(Bytes::from).map_err(|err| {
                AiError::invalid_output(
                    route_id,
                    format!("OpenAI Speech sent an invalid stream event: {err}"),
                    Some(frame.to_owned()),
                )
            })?;
            Ok(OpenAiSpeechFrame::AudioDelta(bytes))
        }
        "speech.audio.done" => {
            let usage = match parsed.get("usage").filter(|v| !v.is_null()) {
                None => None,
                Some(raw_usage) => {
                    let u: WireDoneUsage =
                        serde_json::from_value(raw_usage.clone()).map_err(|err| {
                            AiError::invalid_output(
                                route_id,
                                format!("OpenAI Speech sent invalid usage: {err}"),
                                Some(frame.to_owned()),
                            )
                        })?;
                    let native = raw_usage
                        .as_object()
                        .cloned()
                        .map(|obj| BTreeMap::from([(metadata_key.to_owned(), obj)]));
                    let audio = u.output_tokens.filter(|t| *t > 0).map(|t| UsageFlow {
                        input: None,
                        output: Some(AudioMeter {
                            tokens: Some(t),
                            seconds: None,
                        }),
                    });
                    Some(Box::new(Usage {
                        input_tokens: u.input_tokens,
                        output_tokens: u.output_tokens,
                        total_tokens: u.total_tokens,
                        audio,
                        native,
                        ..Usage::default()
                    }))
                }
            };
            Ok(OpenAiSpeechFrame::AudioDone(usage))
        }
        _ => Ok(OpenAiSpeechFrame::Unknown),
    }
}

impl SpeechProtocol for OpenAiSpeechProtocol {
    fn id(&self) -> &'static str {
        "openai-speech"
    }

    fn name(&self) -> &'static str {
        "OpenAI Speech"
    }

    fn path(&self, _request: &SpeechRequest, _mode: MediaMode) -> String {
        PATH.to_owned()
    }

    fn encode_request(&self, request: &SpeechRequest, mode: MediaMode) -> Result<MediaBody> {
        let provider = request.model.provider();
        let route = request.model.api().name();

        if request.language.is_some() {
            return Err(AiError::unsupported_for(
                "media.language",
                provider,
                route,
                format!("{provider}/{route} does not support language"),
            ));
        }
        if request.timestamps == Some(true) {
            return Err(AiError::unsupported_for(
                "media.timestamps",
                provider,
                route,
                format!("{} does not return timestamps", self.name()),
            ));
        }
        if let Some(format) = request.format.as_deref()
            && !FORMATS.contains(&format)
        {
            return Err(AiError::unsupported_for(
                "media.format",
                provider,
                route,
                format!(
                    "{} supports the mp3, opus, aac, flac, wav, and pcm formats, not \"{format}\"",
                    self.name()
                ),
            ));
        }

        let mut body = Map::new();
        body.insert("model".into(), Value::String(request.model.id().to_owned()));
        body.insert("input".into(), Value::String(request.text.clone()));
        if let Some(voice) = &request.voice {
            body.insert(
                "voice".into(),
                serde_json::to_value(voice)
                    .unwrap_or_else(|_| Value::String(voice.as_str().to_owned())),
            );
        }
        if let Some(instructions) = &request.instructions {
            body.insert("instructions".into(), Value::String(instructions.clone()));
        }
        if let Some(format) = &request.format {
            body.insert("response_format".into(), Value::String(format.clone()));
        }
        if let Some(speed) = request.speed
            && let Some(num) = json_number_f64(speed.get())
        {
            body.insert("speed".into(), num);
        }
        if mode == MediaMode::Stream && supports_sse(request.model.id()) {
            body.insert("stream_format".into(), Value::String("sse".into()));
        }

        if !request.native.is_empty() {
            deep_merge_json(&mut body, request.native.clone());
        }
        if let Some(overlay) = &request.http.body {
            deep_merge_json(&mut body, overlay.clone());
        }

        Ok(MediaBody::json(body))
    }

    fn decode_stream(
        &self,
        request: &SpeechRequest,
        _mode: MediaMode,
        meta: &SentBodyMeta,
        response: ExecutedResponse,
    ) -> SpeechEventStream {
        let sse_mode = meta.stream_format.as_deref() == Some("sse");
        let format = meta
            .response_format
            .clone()
            .unwrap_or_else(|| "mp3".to_owned());
        let route_id = request.model.api().name().to_owned();
        let metadata_key = request.model.metadata_key().to_owned();

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<SpeechEvent>>(32);
        tokio::spawn(async move {
            let desc = if format == "pcm" {
                pcm(PcmEncoding::PcmS16le, Some(PCM_SAMPLE_RATE), None)
            } else {
                container(&format, None)
            };

            if sse_mode {
                let mut state = SseStreamState::Streaming { chunks: Vec::new() };
                let mut sse = SseStream::new(response.body, SseOptions::default());
                while let Some(item) = sse.next().await {
                    let frame = match item {
                        Ok(ev) => ev.data,
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    };
                    let decoded = match parse_sse_frame(&route_id, &metadata_key, &frame) {
                        Ok(f) => f,
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    };
                    match decoded {
                        OpenAiSpeechFrame::AudioDelta(chunk) if !chunk.is_empty() => {
                            match &mut state {
                                SseStreamState::Streaming { chunks }
                                | SseStreamState::Done { chunks, .. } => chunks.push(chunk.clone()),
                            }
                            if tx
                                .send(Ok(SpeechEvent::AudioDelta { chunk }))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        OpenAiSpeechFrame::AudioDelta(_) | OpenAiSpeechFrame::Unknown => {}
                        OpenAiSpeechFrame::AudioDone(usage) => {
                            let chunks = match state {
                                SseStreamState::Streaming { chunks }
                                | SseStreamState::Done { chunks, .. } => chunks,
                            };
                            state = SseStreamState::Done { chunks, usage };
                        }
                    }
                }
                let final_event = match state {
                    SseStreamState::Streaming { .. } => Err(AiError::incomplete_stream(
                        "The provider response ended unexpectedly.",
                    )),
                    SseStreamState::Done { chunks, usage } => {
                        finish_audio(&route_id, chunks, desc, usage.map(|u| *u), None, None)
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

/// Construct the reusable OpenAI Speech [`Api`].
pub fn api() -> Api {
    Api::speech("openai-speech", Arc::new(OpenAiSpeechProtocol))
}
