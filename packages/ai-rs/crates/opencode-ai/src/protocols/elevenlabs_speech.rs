//! ElevenLabs Speech (`/v1/text-to-speech/{voice}`) protocol mirroring
//! `packages/ai/src/protocols/elevenlabs-speech.ts`.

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
use crate::media::{LinesStream, MediaBody, MediaMode, SentBodyMeta, read_document};
use crate::protocols::shared::json_number_f64;
use crate::protocols::speech_common::{
    AudioOutputDesc, PcmEncoding, container, finish_audio, header_plan_credits, pcm,
    timestamps_event,
};
use crate::schema::options::{NativeOptions, deep_merge_json};
use crate::transport::ExecutedResponse;

pub const DEFAULT_BASE_URL: &str = "https://api.elevenlabs.io";
pub const PATH: &str = "/v1/text-to-speech";

/// Typed provider-native options for ElevenLabs Speech; unknown keys pass through unchanged.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ElevenLabsSpeechOptions {
    #[serde(rename = "outputFormat", skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_settings: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apply_text_normalization: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ElevenLabsSpeechOptions {
    pub fn output_format(mut self, format: impl Into<String>) -> Self {
        self.output_format = Some(format.into());
        self
    }

    pub fn extra(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.extra.insert(key.into(), value.into());
        self
    }
}

impl From<ElevenLabsSpeechOptions> for NativeOptions {
    fn from(options: ElevenLabsSpeechOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct ElevenLabsSpeechProtocol;

fn default_output_format(format: &str) -> Option<&'static str> {
    match format {
        "mp3" => Some("mp3_44100_128"),
        "pcm" => Some("pcm_24000"),
        "wav" => Some("wav_24000"),
        "opus" => Some("opus_48000_64"),
        _ => None,
    }
}

fn resolve_output_format(request: &SpeechRequest, mode: MediaMode) -> Result<String> {
    let provider = request.model.provider();
    let route = request.model.api().name();
    let native_fmt = request
        .native
        .get("outputFormat")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let format = match native_fmt {
        Some(f) => f,
        None => {
            let requested = request.format.as_deref().unwrap_or("mp3");
            default_output_format(requested)
                .ok_or_else(|| {
                    AiError::unsupported_for(
                        "media.format",
                        provider,
                        route,
                        format!(
                            "ElevenLabs has no default output format for \"{requested}\"; pass native.outputFormat"
                        ),
                    )
                })?
                .to_owned()
        }
    };
    if mode == MediaMode::Stream && format.starts_with("wav_") {
        return Err(AiError::unsupported_for(
            "media.format",
            provider,
            route,
            format!(
                "ElevenLabs streams mp3, pcm, opus, ulaw, and alaw but not \"{format}\"; use generate for WAV"
            ),
        ));
    }
    Ok(format)
}

fn describe_output(format: &str) -> AudioOutputDesc {
    let mut parts = format.split('_');
    let codec = parts.next().unwrap_or(format);
    let sample_rate = parts.next().and_then(|r| r.parse::<u32>().ok());
    let pcm_encoding = match codec {
        "pcm" => Some(PcmEncoding::PcmS16le),
        "ulaw" => Some(PcmEncoding::PcmMulaw),
        "alaw" => Some(PcmEncoding::PcmAlaw),
        _ => None,
    };
    match pcm_encoding {
        Some(enc) => pcm(enc, sample_rate, None),
        None => container(codec, sample_rate),
    }
}

#[derive(Debug, Deserialize)]
struct Alignment {
    characters: Vec<String>,
    character_start_times_seconds: Vec<f64>,
    character_end_times_seconds: Vec<f64>,
}

#[derive(Debug, Deserialize)]
struct TimestampedRecord {
    audio_base64: String,
    alignment: Option<Alignment>,
}

fn percent_encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

impl SpeechProtocol for ElevenLabsSpeechProtocol {
    fn id(&self) -> &'static str {
        "elevenlabs-speech"
    }

    fn name(&self) -> &'static str {
        "ElevenLabs"
    }

    fn path(&self, request: &SpeechRequest, mode: MediaMode) -> String {
        let voice = request
            .voice
            .as_ref()
            .map(|v| percent_encode_segment(v.as_str()))
            .unwrap_or_default();
        let stream_suffix = if mode == MediaMode::Stream {
            "/stream"
        } else {
            ""
        };
        let ts_suffix = if request.timestamps == Some(true) {
            "/with-timestamps"
        } else {
            ""
        };
        format!("{PATH}/{voice}{stream_suffix}{ts_suffix}")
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
        if request.voice.is_none() {
            return Err(AiError::invalid_request(format!(
                "{} requires a voice id; pass it as `voice`",
                self.name()
            )));
        }
        let output_format = resolve_output_format(request, mode)?;

        let mut body = Map::new();
        body.insert("text".into(), Value::String(request.text.clone()));
        body.insert(
            "model_id".into(),
            Value::String(request.model.id().to_owned()),
        );
        if let Some(language) = &request.language {
            body.insert("language_code".into(), Value::String(language.clone()));
        }
        if let Some(speed) = request.speed
            && let Some(num) = json_number_f64(speed.get())
        {
            let mut vs = Map::new();
            vs.insert("speed".into(), num);
            body.insert("voice_settings".into(), Value::Object(vs));
        }

        let mut native = request.native.clone();
        native.remove("outputFormat");
        if !native.is_empty() {
            deep_merge_json(&mut body, native);
        }
        if let Some(overlay) = &request.http.body {
            deep_merge_json(&mut body, overlay.clone());
        }

        Ok(MediaBody::json_with_query(
            body,
            vec![("output_format".into(), output_format)],
        ))
    }

    fn decode_stream(
        &self,
        request: &SpeechRequest,
        mode: MediaMode,
        _meta: &SentBodyMeta,
        response: ExecutedResponse,
    ) -> SpeechEventStream {
        let with_timestamps = request.timestamps == Some(true);
        let output_format =
            resolve_output_format(request, mode).unwrap_or_else(|_| "mp3_44100_128".into());
        let route_id = request.model.api().name().to_owned();
        let metadata_key = request.model.metadata_key().to_owned();
        let request_id = response.header("request-id").map(str::to_owned);
        let usage = header_plan_credits(response.header("character-cost"));

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<SpeechEvent>>(32);
        tokio::spawn(async move {
            let mut chunks: Vec<Bytes> = Vec::new();

            if with_timestamps {
                if mode == MediaMode::Stream {
                    let mut lines = LinesStream::new(response.body);
                    while let Some(item) = lines.next().await {
                        let line = match item {
                            Ok(l) => l,
                            Err(err) => {
                                let _ = tx.send(Err(err)).await;
                                return;
                            }
                        };
                        if !handle_timestamped_record(&route_id, line, &mut chunks, &tx).await {
                            return;
                        }
                    }
                } else {
                    let doc = match read_document(response.body).await {
                        Ok(d) => d,
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    };
                    if !handle_timestamped_record(&route_id, doc, &mut chunks, &tx).await {
                        return;
                    }
                }
            } else {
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
            }

            let native = request_id.map(|rid| {
                BTreeMap::from([(
                    metadata_key,
                    Map::from_iter([("requestId".to_owned(), Value::String(rid))]),
                )])
            });
            let desc = describe_output(&output_format);
            let _ = tx
                .send(finish_audio(&route_id, chunks, desc, usage, native, None))
                .await;
        });

        SpeechEventStream::new(futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        }))
    }
}

async fn handle_timestamped_record(
    route_id: &str,
    frame: String,
    chunks: &mut Vec<Bytes>,
    tx: &tokio::sync::mpsc::Sender<Result<SpeechEvent>>,
) -> bool {
    let record: TimestampedRecord = match serde_json::from_str(&frame) {
        Ok(r) => r,
        Err(err) => {
            let _ = tx
                .send(Err(AiError::invalid_output(
                    route_id,
                    format!("ElevenLabs sent an invalid stream event: {err}"),
                    Some(frame),
                )))
                .await;
            return false;
        }
    };
    let decoded = match STANDARD.decode(&record.audio_base64) {
        Ok(b) => Bytes::from(b),
        Err(err) => {
            let _ = tx
                .send(Err(AiError::invalid_output(
                    route_id,
                    format!("ElevenLabs sent invalid audio_base64: {err}"),
                    Some(frame),
                )))
                .await;
            return false;
        }
    };
    if !decoded.is_empty() {
        chunks.push(decoded.clone());
        if tx
            .send(Ok(SpeechEvent::AudioDelta { chunk: decoded }))
            .await
            .is_err()
        {
            return false;
        }
    }
    if let Some(alignment) = record.alignment
        && let Some(ev) = timestamps_event(
            &alignment.characters,
            &alignment.character_start_times_seconds,
            &alignment.character_end_times_seconds,
        )
        && tx.send(Ok(ev)).await.is_err()
    {
        return false;
    }
    true
}

/// Construct the reusable ElevenLabs Speech [`Api`].
pub fn api() -> Api {
    Api::speech("elevenlabs-speech", Arc::new(ElevenLabsSpeechProtocol))
}
