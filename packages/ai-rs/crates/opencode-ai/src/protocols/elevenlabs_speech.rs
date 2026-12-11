//! ElevenLabs Speech (`/v1/text-to-speech/{voice}`) protocol mirroring
//! `packages/ai/src/protocols/elevenlabs-speech.ts`.

use std::collections::{BTreeMap, VecDeque};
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
    pull_raw_audio_stream, timestamps_event,
};
use crate::schema::options::{NativeOptions, deep_merge_json};
use crate::transport::ExecutedResponse;

pub const DEFAULT_BASE_URL: &str = "https://api.elevenlabs.io";
pub const PATH: &str = "/v1/text-to-speech";

/// Typed provider-native options for ElevenLabs Speech; unknown keys pass through unchanged.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ElevenLabsSpeechOptions {
    /// Output format.
    #[serde(rename = "outputFormat", skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    /// Voice settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_settings: Option<Value>,
    /// Best-effort deterministic sampling seed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Apply text normalization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apply_text_normalization: Option<String>,
    /// Extra.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ElevenLabsSpeechOptions {
    /// Set output format.
    pub fn output_format(mut self, format: impl Into<String>) -> Self {
        self.output_format = Some(format.into());
        self
    }

    /// Set extra.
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
            Value::String(request.model.id().as_str().to_owned()),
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

        let native = request_id.map(|rid| {
            BTreeMap::from([(
                metadata_key,
                Map::from_iter([("requestId".to_owned(), Value::String(rid))]),
            )])
        });
        let desc = describe_output(&output_format);

        if !with_timestamps {
            return pull_raw_audio_stream(response.body, route_id, desc, usage, native);
        }

        enum InputPhase {
            Lines(LinesStream<crate::transport::TimedBodyStream>),
            Document(Option<crate::transport::TimedBodyStream>),
            Finish,
            Done,
        }

        struct Driver {
            route_id: String,
            desc: AudioOutputDesc,
            usage: Option<crate::schema::events::Usage>,
            native: Option<crate::schema::options::NativeMetadata>,
            chunks: Vec<Bytes>,
            pending: VecDeque<SpeechEvent>,
            phase: InputPhase,
        }

        let phase = if mode == MediaMode::Stream {
            InputPhase::Lines(LinesStream::new(response.body))
        } else {
            InputPhase::Document(Some(response.body))
        };

        let driver = Driver {
            route_id,
            desc,
            usage,
            native,
            chunks: Vec::new(),
            pending: VecDeque::new(),
            phase,
        };

        SpeechEventStream::new(futures_util::stream::unfold(driver, |mut drv| async move {
            loop {
                if let Some(ev) = drv.pending.pop_front() {
                    return Some((Ok(ev), drv));
                }
                match &mut drv.phase {
                    InputPhase::Done => return None,
                    InputPhase::Finish => {
                        drv.phase = InputPhase::Done;
                        let chunks = std::mem::take(&mut drv.chunks);
                        let desc = drv.desc.clone();
                        let res = finish_audio(
                            &drv.route_id,
                            chunks,
                            desc,
                            drv.usage.take(),
                            drv.native.take(),
                            None,
                        );
                        return Some((res, drv));
                    }
                    InputPhase::Lines(lines) => match lines.next().await {
                        Some(Ok(line)) => {
                            match decode_timestamped_record(&drv.route_id, line, &mut drv.chunks) {
                                Ok(events) => drv.pending.extend(events),
                                Err(err) => {
                                    drv.phase = InputPhase::Done;
                                    return Some((Err(err), drv));
                                }
                            }
                        }
                        Some(Err(err)) => {
                            drv.phase = InputPhase::Done;
                            return Some((Err(err), drv));
                        }
                        None => drv.phase = InputPhase::Finish,
                    },
                    InputPhase::Document(body_slot) => {
                        let Some(body) = body_slot.take() else {
                            drv.phase = InputPhase::Finish;
                            continue;
                        };
                        match read_document(body).await {
                            Ok(doc) => {
                                match decode_timestamped_record(&drv.route_id, doc, &mut drv.chunks)
                                {
                                    Ok(events) => {
                                        drv.pending.extend(events);
                                        drv.phase = InputPhase::Finish;
                                    }
                                    Err(err) => {
                                        drv.phase = InputPhase::Done;
                                        return Some((Err(err), drv));
                                    }
                                }
                            }
                            Err(err) => {
                                drv.phase = InputPhase::Done;
                                return Some((Err(err), drv));
                            }
                        }
                    }
                }
            }
        }))
    }
}

fn decode_timestamped_record(
    route_id: &str,
    frame: String,
    chunks: &mut Vec<Bytes>,
) -> Result<Vec<SpeechEvent>> {
    let record: TimestampedRecord = serde_json::from_str(&frame).map_err(|err| {
        AiError::invalid_output(
            route_id,
            format!("ElevenLabs sent an invalid stream event: {err}"),
            Some(frame.clone()),
        )
    })?;
    let decoded = STANDARD
        .decode(&record.audio_base64)
        .map(Bytes::from)
        .map_err(|err| {
            AiError::invalid_output(
                route_id,
                format!("ElevenLabs sent invalid audio_base64: {err}"),
                Some(frame),
            )
        })?;
    let mut events = Vec::with_capacity(2);
    if !decoded.is_empty() {
        chunks.push(decoded.clone());
        events.push(SpeechEvent::AudioDelta { chunk: decoded });
    }
    if let Some(alignment) = record.alignment
        && let Some(ev) = timestamps_event(
            &alignment.characters,
            &alignment.character_start_times_seconds,
            &alignment.character_end_times_seconds,
        )
    {
        events.push(ev);
    }
    Ok(events)
}

/// Construct the reusable ElevenLabs Speech [`Api`].
pub fn api() -> Api {
    Api::speech("elevenlabs-speech", Arc::new(ElevenLabsSpeechProtocol))
}
