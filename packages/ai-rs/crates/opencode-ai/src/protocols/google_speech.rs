//! Google Gemini TTS (`generateContent` / `streamGenerateContent`) protocol mirroring
//! `packages/ai/src/protocols/google-speech.ts`.

use std::collections::VecDeque;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::media::speech::{SpeechEvent, SpeechEventStream, SpeechProtocol, SpeechRequest};
use crate::media::{MediaBody, MediaMode, SentBodyMeta, read_document};
use crate::protocols::google_media::{self, GeminiChunk, GeminiMetadata};
use crate::protocols::speech_common::{
    PcmEncoding, container, finish_audio, parse_sample_rate, pcm,
};
use crate::schema::options::{NativeMap, deep_merge_json};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

const DEFAULT_SAMPLE_RATE: u32 = 24000;

/// Typed provider-native `generationConfig` options for Google Speech. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleSpeechOptions {
    /// Sampling temperature controlling randomness.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Best-effort deterministic sampling seed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Speech config.
    #[serde(rename = "speechConfig", skip_serializing_if = "Option::is_none")]
    pub speech_config: Option<Value>,
}

impl GoogleSpeechOptions {
    /// Create a new `GoogleSpeechOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set temperature.
    pub fn temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Set seed.
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Set speech config.
    pub fn speech_config(mut self, speech_config: Value) -> Self {
        self.speech_config = Some(speech_config);
        self
    }
}

impl From<GoogleSpeechOptions> for NativeMap {
    fn from(options: GoogleSpeechOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct GoogleSpeechProtocol;

#[derive(Debug, Deserialize)]
struct WireInlineAudio {
    #[serde(rename = "mimeType")]
    mime_type: String,
    data: String,
}

#[derive(Debug, Deserialize)]
struct WireSpeechPart {
    #[serde(rename = "inlineData")]
    inline_data: Option<WireInlineAudio>,
}

/// Explicit state machine for Google Speech responses.
enum GoogleSpeechState {
    Streaming {
        chunks: Vec<Bytes>,
        meta: GeminiMetadata,
        mime_type: Option<String>,
    },
    Finished {
        chunks: Vec<Bytes>,
        meta: GeminiMetadata,
        mime_type: Option<String>,
        finish_reason: String,
    },
}

fn is_gemini_38_tts(model_id: &str) -> bool {
    model_id
        .strip_prefix("gemini-3.8-")
        .is_some_and(|rest| rest.ends_with("-tts") || rest.contains("-tts-"))
}

impl SpeechProtocol for GoogleSpeechProtocol {
    fn id(&self) -> &'static str {
        "google-speech"
    }

    fn name(&self) -> &'static str {
        "Google Speech"
    }

    fn path(&self, request: &SpeechRequest, mode: MediaMode) -> String {
        google_media::path(request.model.id(), mode)
    }

    fn encode_request(&self, request: &SpeechRequest, mode: MediaMode) -> Result<MediaBody> {
        let provider = request.model.provider();
        let route = request.model.api().name();

        let unsupported: Vec<&str> = [
            request.instructions.as_ref().map(|_| "instructions"),
            request.speed.map(|_| "speed"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if let Some(first) = unsupported.first() {
            return Err(AiError::unsupported_for(
                format!("media.{first}"),
                provider,
                route,
                format!(
                    "{provider}/{route} does not support {}",
                    unsupported.join(", ")
                ),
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
        if request.format.as_ref().map(|f| f.as_str()) == Some("pcm")
            && mode == MediaMode::Generate
            && is_gemini_38_tts(request.model.id())
        {
            return Err(AiError::unsupported_for(
                "media.format",
                provider,
                route,
                format!(
                    "{} returns WAV by default for Gemini 3.8 TTS unary requests; omit the format to accept it",
                    self.name()
                ),
            ));
        }
        if let Some(format) = request.format.as_ref().map(|f| f.as_str())
            && format != "pcm"
        {
            return Err(AiError::unsupported_for(
                "media.format",
                provider,
                route,
                format!(
                    "{} only accepts raw PCM as an explicit format; omit it to accept the provider's default output",
                    self.name()
                ),
            ));
        }

        let speech_config: Map<String, Value> = [
            request.voice.as_ref().map(|v| {
                (
                    "voiceConfig".to_owned(),
                    json!({ "prebuiltVoiceConfig": { "voiceName": v.as_str() } }),
                )
            }),
            request
                .language
                .as_ref()
                .map(|l| ("languageCode".to_owned(), Value::String(l.clone()))),
        ]
        .into_iter()
        .flatten()
        .collect();

        let mut gen_config = Map::from_iter([
            ("responseModalities".to_owned(), json!(["AUDIO"])),
            ("speechConfig".to_owned(), Value::Object(speech_config)),
        ]);
        if !request.native_raw.is_empty() {
            deep_merge_json(&mut gen_config, request.native_raw.clone());
        }

        let mut body = Map::from_iter([
            (
                "contents".to_owned(),
                json!([{ "role": "user", "parts": [{ "text": request.text }] }]),
            ),
            ("generationConfig".to_owned(), Value::Object(gen_config)),
        ]);
        request.http.merge_body_into(&mut body)?;

        Ok(MediaBody::json(body))
    }

    fn decode_stream(
        &self,
        request: &SpeechRequest,
        mode: MediaMode,
        _meta: &SentBodyMeta,
        response: ExecutedResponse,
    ) -> SpeechEventStream {
        let route_id = request.model.api().name().to_owned();
        let route_name = self.name();
        let requested_format = request.format.as_ref().map(|f| f.as_str().to_owned());

        enum InputPhase {
            Sse(SseStream<crate::transport::TimedBodyStream>),
            Document(Option<crate::transport::TimedBodyStream>),
            Finish,
            Done,
        }

        struct Driver {
            route_id: String,
            route_name: &'static str,
            requested_format: Option<String>,
            state: Option<GoogleSpeechState>,
            pending: VecDeque<SpeechEvent>,
            phase: InputPhase,
        }

        let phase = if mode == MediaMode::Stream {
            InputPhase::Sse(SseStream::new(response.body, SseOptions::default()))
        } else {
            InputPhase::Document(Some(response.body))
        };

        let driver = Driver {
            route_id,
            route_name,
            requested_format,
            state: Some(GoogleSpeechState::Streaming {
                chunks: Vec::new(),
                meta: GeminiMetadata::default(),
                mime_type: None,
            }),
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
                        let final_event = match drv.state.take() {
                            Some(GoogleSpeechState::Finished {
                                chunks,
                                meta,
                                mime_type,
                                finish_reason,
                            }) => {
                                let sample_rate = parse_sample_rate(mime_type.as_deref())
                                    .unwrap_or(DEFAULT_SAMPLE_RATE);
                                let is_wav = mime_type
                                    .as_deref()
                                    .and_then(|m| m.split(';').next())
                                    .is_some_and(|m| m.trim().eq_ignore_ascii_case("audio/wav"));
                                let output = if is_wav {
                                    container("wav", Some(sample_rate))
                                } else {
                                    pcm(
                                        PcmEncoding::PcmS16le,
                                        Some(sample_rate),
                                        Some(mime_type.unwrap_or_else(|| {
                                            format!("audio/L16;codec=pcm;rate={sample_rate}")
                                        })),
                                    )
                                };

                                if drv.requested_format.as_deref() == Some("pcm")
                                    && output.info.format.as_deref() != Some("pcm")
                                {
                                    let got = output.info.format.as_deref().unwrap_or("unknown");
                                    Err(AiError::invalid_output(
                                        &drv.route_id,
                                        format!(
                                            "Google Speech returned {got} instead of the requested raw PCM"
                                        ),
                                        None,
                                    ))
                                } else {
                                    let usage = meta.to_usage("google");
                                    let native = Some(meta.native_metadata("google"));
                                    let detail = format!("finish reason: {finish_reason}");
                                    finish_audio(
                                        &drv.route_id,
                                        chunks,
                                        output,
                                        usage,
                                        native,
                                        Some(&detail),
                                    )
                                }
                            }
                            _ => Err(AiError::incomplete_stream(
                                "The provider response ended unexpectedly.",
                            )),
                        };
                        return Some((final_event, drv));
                    }
                    InputPhase::Sse(sse) => match sse.next().await {
                        Some(Ok(ev)) => {
                            let cur = drv.state.take()?;
                            match step_google_speech(cur, &drv.route_id, drv.route_name, &ev.data) {
                                Ok((next, deltas)) => {
                                    drv.state = Some(next);
                                    drv.pending.extend(
                                        deltas
                                            .into_iter()
                                            .map(|chunk| SpeechEvent::AudioDelta { chunk }),
                                    );
                                }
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
                                let cur = drv.state.take()?;
                                match step_google_speech(cur, &drv.route_id, drv.route_name, &doc) {
                                    Ok((next, deltas)) => {
                                        drv.state = Some(next);
                                        drv.pending.extend(
                                            deltas
                                                .into_iter()
                                                .map(|chunk| SpeechEvent::AudioDelta { chunk }),
                                        );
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

fn step_google_speech(
    state: GoogleSpeechState,
    route_id: &str,
    route_name: &str,
    frame: &str,
) -> Result<(GoogleSpeechState, Vec<Bytes>)> {
    let chunk: GeminiChunk<WireSpeechPart> = serde_json::from_str(frame).map_err(|err| {
        AiError::invalid_output(
            route_id,
            format!("{route_name} sent an invalid stream event: {err}"),
            Some(frame.to_owned()),
        )
    })?;
    if let Some(err) = google_media::check_blocked(route_name, &chunk, frame) {
        return Err(err);
    }

    let (mut chunks, meta, mime_type, prev_finish) = match state {
        GoogleSpeechState::Streaming {
            chunks,
            meta,
            mime_type,
        } => (chunks, meta, mime_type, None),
        GoogleSpeechState::Finished {
            chunks,
            meta,
            mime_type,
            finish_reason,
        } => (chunks, meta, mime_type, Some(finish_reason)),
    };

    let mut next_mime = mime_type;
    let decoded_parts: Vec<Bytes> = chunk
        .first_parts()
        .iter()
        .filter_map(|part| part.inline_data.as_ref())
        .map(|inline| {
            if next_mime.is_none() {
                next_mime = Some(inline.mime_type.clone());
            }
            STANDARD
                .decode(&inline.data)
                .map(Bytes::from)
                .map_err(|err| {
                    AiError::invalid_output(
                        route_id,
                        format!("{route_name} sent invalid audio base64: {err}"),
                        Some(frame.to_owned()),
                    )
                })
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .filter(|b| !b.is_empty())
        .collect();

    if let Some(err) = google_media::check_stopped(route_name, &chunk, frame, "") {
        return Err(err);
    }

    chunks.extend(decoded_parts.iter().cloned());
    let next_meta = meta.with_chunk(&chunk);
    let next_finish = next_meta.finish_reason.clone().or(prev_finish);
    let next_state = match next_finish {
        Some(finish_reason) => GoogleSpeechState::Finished {
            chunks,
            meta: next_meta,
            mime_type: next_mime,
            finish_reason,
        },
        None => GoogleSpeechState::Streaming {
            chunks,
            meta: next_meta,
            mime_type: next_mime,
        },
    };
    Ok((next_state, decoded_parts))
}

/// Construct the reusable Google Speech [`Api`].
pub fn api() -> Api {
    Api::speech("google-speech", Arc::new(GoogleSpeechProtocol))
}
