//! xAI Speech (`/tts`) protocol mirroring `packages/ai/src/protocols/xai-speech.ts`.

use std::collections::VecDeque;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::media::speech::{SpeechEvent, SpeechEventStream, SpeechProtocol, SpeechRequest};
use crate::media::{MediaBody, MediaMode, SentBodyMeta, read_document};
use crate::protocols::shared::json_number_f64;
use crate::protocols::speech_common::{
    AudioOutputDesc, PcmEncoding, container, finish_audio, pcm, pull_raw_audio_stream,
    timestamps_event,
};
use crate::schema::options::{NativeMap, deep_merge_json};
use crate::transport::ExecutedResponse;

/// xAI's text-to-speech path under its API base URL.
pub const PATH: &str = "/tts";
/// xAI's default sample rate, which its PCM and WAV use unless `native.sampleRate` names another.
const DEFAULT_SAMPLE_RATE: u32 = 24000;

/// Typed provider-native options for xAI Speech.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct XaiSpeechOptions {
    /// Output sample rate in Hz; 24000 when unset.
    #[serde(rename = "sampleRate", skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// MP3 only.
    #[serde(rename = "bitRate", skip_serializing_if = "Option::is_none")]
    pub bit_rate: Option<u32>,
    /// Speak written forms (numbers, abbreviations) as words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_normalization: Option<bool>,
    /// Smaller first chunks for lower time to first audio: 0, 1 or 2.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub optimize_streaming_latency: Option<u8>,
    /// Phrases to speak as written: respellings or IPA.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replace: Option<Map<String, Value>>,
}

impl XaiSpeechOptions {
    /// Create a new `XaiSpeechOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the output sample rate in Hz.
    pub fn sample_rate(mut self, rate: u32) -> Self {
        self.sample_rate = Some(rate);
        self
    }

    /// Set the MP3 bit rate in bits per second.
    pub fn bit_rate(mut self, rate: u32) -> Self {
        self.bit_rate = Some(rate);
        self
    }

    /// Set text normalization.
    pub fn text_normalization(mut self, text_normalization: bool) -> Self {
        self.text_normalization = Some(text_normalization);
        self
    }

    /// Set optimize streaming latency.
    pub fn optimize_streaming_latency(mut self, optimize_streaming_latency: u8) -> Self {
        self.optimize_streaming_latency = Some(optimize_streaming_latency);
        self
    }

    /// Set replace.
    pub fn replace(mut self, replace: Map<String, Value>) -> Self {
        self.replace = Some(replace);
        self
    }
}

impl From<XaiSpeechOptions> for NativeMap {
    fn from(options: XaiSpeechOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// The xAI Speech protocol.
#[derive(Debug, Default)]
pub struct XaiSpeechProtocol;

/// The codecs xAI makes, decoded once from the request's format.
#[derive(Debug, Clone, Copy)]
enum Codec {
    Mp3,
    Wav,
    Pcm,
    Mulaw,
    Alaw,
}

impl Codec {
    fn as_str(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Wav => "wav",
            Self::Pcm => "pcm",
            Self::Mulaw => "mulaw",
            Self::Alaw => "alaw",
        }
    }

    fn describe(self, sample_rate: u32) -> AudioOutputDesc {
        match self {
            Self::Mp3 | Self::Wav => container(self.as_str(), Some(sample_rate)),
            Self::Pcm => pcm(PcmEncoding::PcmS16le, Some(sample_rate), None),
            Self::Mulaw => pcm(PcmEncoding::PcmMulaw, Some(sample_rate), None),
            Self::Alaw => pcm(PcmEncoding::PcmAlaw, Some(sample_rate), None),
        }
    }
}

fn codec(request: &SpeechRequest) -> Result<Codec> {
    match request
        .format
        .as_ref()
        .map_or("mp3", |format| format.as_str())
    {
        "mp3" => Ok(Codec::Mp3),
        "wav" => Ok(Codec::Wav),
        "pcm" => Ok(Codec::Pcm),
        "mulaw" => Ok(Codec::Mulaw),
        "alaw" => Ok(Codec::Alaw),
        other => Err(AiError::unsupported_for(
            "media.format",
            request.model.provider(),
            request.model.api().name(),
            format!(
                "xAI Speech supports the mp3, wav, pcm, mulaw, and alaw formats, not \"{other}\""
            ),
        )),
    }
}

fn sample_rate(request: &SpeechRequest) -> u32 {
    request
        .native_raw
        .get("sampleRate")
        .and_then(Value::as_u64)
        .and_then(|rate| u32::try_from(rate).ok())
        .unwrap_or(DEFAULT_SAMPLE_RATE)
}

#[derive(Debug, Deserialize)]
struct AudioTimestamps {
    graph_chars: Vec<String>,
    graph_times: Vec<Vec<f64>>,
}

/// With `with_timestamps`, the audio comes back inside a JSON document with each character's start and end.
#[derive(Debug, Deserialize)]
struct TimestampedAudio {
    audio: String,
    audio_timestamps: Option<AudioTimestamps>,
}

fn decode_document(route_id: &str, frame: String) -> Result<(Bytes, Vec<SpeechEvent>)> {
    let document: TimestampedAudio = serde_json::from_str(&frame).map_err(|err| {
        AiError::invalid_output(
            route_id,
            format!("xAI Speech sent an invalid document: {err}"),
            Some(frame.clone()),
        )
    })?;
    let audio = STANDARD
        .decode(&document.audio)
        .map(Bytes::from)
        .map_err(|err| {
            AiError::invalid_output(
                route_id,
                format!("xAI Speech sent invalid audio base64: {err}"),
                Some(frame),
            )
        })?;
    let timestamps = document.audio_timestamps.and_then(|times| {
        let starts: Vec<f64> = times
            .graph_times
            .iter()
            .map(|time| time.first().copied().unwrap_or(0.0))
            .collect();
        let ends: Vec<f64> = times
            .graph_times
            .iter()
            .map(|time| time.get(1).copied().unwrap_or(0.0))
            .collect();
        timestamps_event(&times.graph_chars, &starts, &ends)
    });
    let events = (!audio.is_empty())
        .then(|| SpeechEvent::AudioDelta {
            chunk: audio.clone(),
        })
        .into_iter()
        .chain(timestamps)
        .collect();
    Ok((audio, events))
}

impl SpeechProtocol for XaiSpeechProtocol {
    fn id(&self) -> &'static str {
        "xai-speech"
    }

    fn name(&self) -> &'static str {
        "xAI Speech"
    }

    fn path(&self, _request: &SpeechRequest, _mode: MediaMode) -> String {
        PATH.to_owned()
    }

    fn encode_request(&self, request: &SpeechRequest, _mode: MediaMode) -> Result<MediaBody> {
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
        let codec = codec(request)?;
        let mut output_format = Map::new();
        output_format.insert("codec".into(), Value::String(codec.as_str().to_owned()));
        output_format.insert("sample_rate".into(), json!(sample_rate(request)));
        if let (Codec::Mp3, Some(bit_rate)) = (codec, request.native_raw.get("bitRate")) {
            output_format.insert("bit_rate".into(), bit_rate.clone());
        }

        let mut body = Map::new();
        body.insert("text".into(), Value::String(request.text.clone()));
        body.insert(
            "voice_id".into(),
            Value::String(
                request
                    .voice
                    .as_ref()
                    .map_or_else(|| "eve".to_owned(), |voice| voice.as_str().to_owned()),
            ),
        );
        body.insert(
            "language".into(),
            Value::String(
                request
                    .language
                    .clone()
                    .unwrap_or_else(|| "auto".to_owned()),
            ),
        );
        body.insert("output_format".into(), Value::Object(output_format));
        if let Some(speed) = request.speed
            && let Some(num) = json_number_f64(speed.get())
        {
            body.insert("speed".into(), num);
        }
        if request.timestamps == Some(true) {
            body.insert("with_timestamps".into(), Value::Bool(true));
        }

        let native: Map<String, Value> = request
            .native_raw
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "sampleRate" | "bitRate"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if !native.is_empty() {
            deep_merge_json(&mut body, native);
        }
        request.http.merge_body_into(&mut body)?;
        Ok(MediaBody::json(body))
    }

    fn decode_stream(
        &self,
        request: &SpeechRequest,
        _mode: MediaMode,
        _meta: &SentBodyMeta,
        response: ExecutedResponse,
    ) -> SpeechEventStream {
        let route_id = request.model.api().name().to_owned();
        let desc = match codec(request) {
            Ok(codec) => codec.describe(sample_rate(request)),
            Err(err) => {
                return SpeechEventStream::new(futures_util::stream::once(async move { Err(err) }));
            }
        };
        if request.timestamps != Some(true) {
            return pull_raw_audio_stream(response.body, route_id, desc, None, None);
        }

        enum Phase {
            Document(crate::transport::TimedBodyStream),
            Pending(VecDeque<SpeechEvent>, Result<SpeechEvent>),
            Done,
        }

        SpeechEventStream::new(futures_util::stream::unfold(
            Phase::Document(response.body),
            move |phase| {
                let route_id = route_id.clone();
                let desc = desc.clone();
                async move {
                    match phase {
                        Phase::Done => None,
                        Phase::Document(body) => {
                            let decoded = match read_document(body).await {
                                Ok(document) => decode_document(&route_id, document),
                                Err(err) => Err(err),
                            };
                            match decoded {
                                Ok((audio, events)) => {
                                    let chunks = if audio.is_empty() {
                                        Vec::new()
                                    } else {
                                        vec![audio]
                                    };
                                    let finish =
                                        finish_audio(&route_id, chunks, desc, None, None, None);
                                    let mut pending: VecDeque<SpeechEvent> = events.into();
                                    match pending.pop_front() {
                                        Some(first) => {
                                            Some((Ok(first), Phase::Pending(pending, finish)))
                                        }
                                        None => Some((finish, Phase::Done)),
                                    }
                                }
                                Err(err) => Some((Err(err), Phase::Done)),
                            }
                        }
                        Phase::Pending(mut pending, finish) => match pending.pop_front() {
                            Some(event) => Some((Ok(event), Phase::Pending(pending, finish))),
                            None => Some((finish, Phase::Done)),
                        },
                    }
                }
            },
        ))
    }
}

/// Construct the reusable xAI Speech [`Api`].
pub fn api() -> Api {
    Api::speech("xai-speech", Arc::new(XaiSpeechProtocol))
}
