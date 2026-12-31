//! Google Gemini Transcription (`generateContent` / `streamGenerateContent`) protocol mirroring
//! `packages/ai/src/protocols/google-transcription.ts`.

use std::collections::VecDeque;
use std::sync::Arc;

use futures_util::StreamExt;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::media::transcription::{
    TranscriptionEvent, TranscriptionEventStream, TranscriptionFinishEvent, TranscriptionKind,
    TranscriptionProtocol, TranscriptionRequest, TranscriptionSegment, TranscriptionTimestamps,
    TranscriptionWord,
};
use crate::media::{MediaBody, MediaMode, SentBodyMeta, read_document};
use crate::protocols::google_media::{self, GeminiChunk, GeminiMetadata};
use crate::schema::options::{NativeMap, deep_merge_json};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

/// Typed provider-native `generationConfig` options for Google Transcription. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleTranscriptionOptions {
    #[serde(
        rename = "audioTranscriptionConfig",
        skip_serializing_if = "Option::is_none"
    )]
    /// Audio transcription config.
    pub audio_transcription_config: Option<Value>,
}

impl GoogleTranscriptionOptions {
    /// Create a new `GoogleTranscriptionOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set audio transcription config.
    pub fn audio_transcription_config(mut self, audio_transcription_config: Value) -> Self {
        self.audio_transcription_config = Some(audio_transcription_config);
        self
    }
}

impl From<GoogleTranscriptionOptions> for NativeMap {
    fn from(options: GoogleTranscriptionOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct GoogleTranscriptionProtocol;

/// Strictly parsed Gemini protobuf duration offset (`^\d+(\.\d+)?s$`).
#[derive(Debug, Clone, Copy)]
struct Seconds(f64);

impl<'de> Deserialize<'de> for Seconds {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        parse_seconds(&raw)
            .map(Seconds)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid seconds offset: {raw:?}")))
    }
}

#[derive(Debug, Deserialize)]
struct WireGoogleWord {
    word: String,
    #[serde(rename = "startOffset")]
    start_offset: Seconds,
    #[serde(rename = "endOffset")]
    end_offset: Seconds,
    #[serde(rename = "speakerLabel")]
    speaker_label: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireAudioTranscription {
    text: String,
    #[serde(rename = "speakerLabel")]
    speaker_label: Option<String>,
    #[serde(default)]
    words: Vec<WireGoogleWord>,
}

#[derive(Debug, Deserialize)]
struct WireTxPart {
    #[serde(rename = "audioTranscription")]
    audio_transcription: Option<WireAudioTranscription>,
}

/// Explicit state machine for Google Transcription streaming.
enum GoogleTxState {
    Streaming(TxAcc),
    Finished(TxAcc),
}

#[derive(Default)]
struct TxAcc {
    text: String,
    segments: Vec<TranscriptionSegment>,
    words: Vec<TranscriptionWord>,
    meta: GeminiMetadata,
}

fn parse_seconds(raw: &str) -> Option<f64> {
    let digits = raw.strip_suffix('s')?;
    let (whole, frac) = match digits.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (digits, None),
    };
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some(f) = frac
        && (f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    digits.parse::<f64>().ok().filter(|v| v.is_finite())
}

impl TranscriptionProtocol for GoogleTranscriptionProtocol {
    fn id(&self) -> &'static str {
        "google-transcription"
    }

    fn name(&self) -> &'static str {
        "Google Transcription"
    }

    fn kind(&self) -> TranscriptionKind {
        TranscriptionKind::Stream
    }

    fn path(&self, request: &TranscriptionRequest, mode: MediaMode) -> String {
        google_media::path(request.model.id(), mode)
    }

    fn validate(&self, request: &TranscriptionRequest, _mode: MediaMode) -> Result<()> {
        let provider = request.model.provider();
        let route = request.model.api().name();
        let unsupported: Vec<&str> = [
            request.prompt.as_ref().map(|_| "prompt"),
            request.speakers.map(|_| "speakers"),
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
        if !request.model.id().contains("transcribe") {
            return Err(AiError::unsupported_for(
                "transcription.model",
                provider,
                route,
                format!(
                    "{} is not a transcription model; use a transcribe model such as gemini-3.5-transcribe",
                    request.model.id()
                ),
            ));
        }
        Ok(())
    }

    fn encode_request(
        &self,
        request: &TranscriptionRequest,
        _mode: MediaMode,
    ) -> Result<MediaBody> {
        let part = google_media::media_part(self.id(), &request.audio)?;

        let word_ts = request.diarize == Some(true)
            || matches!(
                request.timestamps,
                Some(TranscriptionTimestamps::Word | TranscriptionTimestamps::Segment)
            );
        let tx_config: Map<String, Value> = [
            request
                .language
                .as_ref()
                .map(|lang| ("languageCodes".to_owned(), json!([lang]))),
            word_ts.then(|| ("wordTimestamp".to_owned(), Value::Bool(true))),
            (request.diarize == Some(true)).then(|| ("diarization".to_owned(), Value::Bool(true))),
        ]
        .into_iter()
        .flatten()
        .collect();

        let mut gen_config = Map::from_iter([(
            "audioTranscriptionConfig".to_owned(),
            Value::Object(tx_config),
        )]);
        if !request.native_raw.is_empty() {
            deep_merge_json(&mut gen_config, request.native_raw.clone());
        }

        let mut body = Map::from_iter([
            (
                "contents".to_owned(),
                json!([{ "role": "user", "parts": [part] }]),
            ),
            ("generationConfig".to_owned(), Value::Object(gen_config)),
        ]);
        request.http.merge_body_into(&mut body)?;

        Ok(MediaBody::json(body))
    }

    fn decode_stream(
        &self,
        request: &TranscriptionRequest,
        mode: MediaMode,
        _meta: &SentBodyMeta,
        response: ExecutedResponse,
    ) -> TranscriptionEventStream {
        let route_id = request.model.api().name().to_owned();
        let route_name = self.name();

        enum InputPhase {
            Sse(SseStream<crate::transport::TimedBodyStream>),
            Document(Option<crate::transport::TimedBodyStream>),
            Finish,
            Done,
        }

        struct Driver {
            route_id: String,
            route_name: &'static str,
            state: Option<GoogleTxState>,
            pending: VecDeque<TranscriptionEvent>,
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
            state: Some(GoogleTxState::Streaming(TxAcc::default())),
            pending: VecDeque::new(),
            phase,
        };

        TranscriptionEventStream::new(futures_util::stream::unfold(driver, |mut drv| async move {
            loop {
                if let Some(ev) = drv.pending.pop_front() {
                    return Some((Ok(ev), drv));
                }
                match &mut drv.phase {
                    InputPhase::Done => return None,
                    InputPhase::Finish => {
                        drv.phase = InputPhase::Done;
                        let final_event = match drv.state.take() {
                            Some(GoogleTxState::Finished(acc)) => {
                                let usage = acc.meta.to_usage("google");
                                let native = Some(acc.meta.native_metadata("google"));
                                Ok(TranscriptionEvent::Finish(Box::new(
                                    TranscriptionFinishEvent {
                                        text: acc.text,
                                        segments: (!acc.segments.is_empty())
                                            .then_some(acc.segments),
                                        words: (!acc.words.is_empty()).then_some(acc.words),
                                        language: None,
                                        duration_seconds: None,
                                        usage,
                                        native,
                                    },
                                )))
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
                            match step_google_tx(cur, &drv.route_id, drv.route_name, &ev.data) {
                                Ok((next, events)) => {
                                    drv.state = Some(next);
                                    drv.pending.extend(events);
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
                                match step_google_tx(cur, &drv.route_id, drv.route_name, &doc) {
                                    Ok((next, events)) => {
                                        drv.state = Some(next);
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

fn step_google_tx(
    state: GoogleTxState,
    route_id: &str,
    route_name: &str,
    frame: &str,
) -> Result<(GoogleTxState, Vec<TranscriptionEvent>)> {
    let chunk: GeminiChunk<WireTxPart> = serde_json::from_str(frame).map_err(|err| {
        AiError::invalid_output(
            route_id,
            format!("{route_name} sent an invalid stream event: {err}"),
            Some(frame.to_owned()),
        )
    })?;
    if let Some(err) = google_media::check_blocked(route_name, &chunk, frame) {
        return Err(err);
    }

    let mut acc = match state {
        GoogleTxState::Streaming(acc) | GoogleTxState::Finished(acc) => acc,
    };

    let turns: Vec<(String, Vec<TranscriptionWord>, Option<TranscriptionSegment>)> = chunk
        .first_parts()
        .iter()
        .filter_map(|part| part.audio_transcription.as_ref())
        .map(|wire| {
            let words: Vec<TranscriptionWord> = wire
                .words
                .iter()
                .map(|w| TranscriptionWord {
                    text: w.word.clone(),
                    start_seconds: w.start_offset.0,
                    end_seconds: w.end_offset.0,
                    speaker: w
                        .speaker_label
                        .clone()
                        .or_else(|| wire.speaker_label.clone()),
                    confidence: None,
                })
                .collect();
            let segment = match (words.first(), words.last()) {
                (Some(first), Some(last)) => Some(TranscriptionSegment {
                    text: wire.text.clone(),
                    start_seconds: first.start_seconds,
                    end_seconds: last.end_seconds,
                    speaker: wire.speaker_label.clone(),
                }),
                _ => None,
            };
            (wire.text.clone(), words, segment)
        })
        .collect();

    let joined = turns
        .iter()
        .map(|(t, _, _)| t.as_str())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let delta = if joined.is_empty() || acc.text.is_empty() {
        joined
    } else {
        format!(" {joined}")
    };

    let candidate_text = format!("{}{delta}", acc.text);
    if let Some(err) = google_media::check_stopped(route_name, &chunk, frame, &candidate_text) {
        return Err(err);
    }

    let new_segments: Vec<TranscriptionSegment> =
        turns.iter().filter_map(|(_, _, seg)| seg.clone()).collect();
    acc.words
        .extend(turns.into_iter().flat_map(|(_, ws, _)| ws));
    acc.segments.extend(new_segments.iter().cloned());
    acc.text = candidate_text;
    acc.meta = acc.meta.with_chunk(&chunk);

    let events: Vec<TranscriptionEvent> = (!delta.is_empty())
        .then_some(TranscriptionEvent::TextDelta { text: delta })
        .into_iter()
        .chain(
            new_segments
                .into_iter()
                .map(|segment| TranscriptionEvent::Segment { segment }),
        )
        .collect();

    let next_state = if acc.meta.finish_reason.is_some() {
        GoogleTxState::Finished(acc)
    } else {
        GoogleTxState::Streaming(acc)
    };
    Ok((next_state, events))
}

/// Construct the reusable Google Transcription [`Api`].
pub fn api() -> Api {
    Api::transcription(
        "google-transcription",
        Arc::new(GoogleTranscriptionProtocol),
    )
}
