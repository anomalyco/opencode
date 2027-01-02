//! OpenAI Transcription (`/audio/transcriptions`) protocol mirroring
//! `packages/ai/src/protocols/openai-transcription.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::classify::{ProviderFailureInput, classify_provider_failure};
use crate::error::{AiError, Result};
use crate::media::multipart::{MultipartForm, RepeatArrays};
use crate::media::transcription::{
    TranscriptionEvent, TranscriptionEventStream, TranscriptionFinishEvent, TranscriptionKind,
    TranscriptionProtocol, TranscriptionRequest, TranscriptionSegment, TranscriptionTimestamps,
    TranscriptionWord,
};
use crate::media::{MediaBody, MediaMode, SentBodyMeta, read_document};
use crate::schema::events::{AudioMeter, Usage, UsageFlow};
use crate::schema::media::media_type_extension;
use crate::schema::options::NativeMap;
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

pub const PATH: &str = "/audio/transcriptions";

const RESERVED_FORM_FIELDS: &[&str] = &[
    "file",
    "model",
    "prompt",
    "language",
    "response_format",
    "timestamp_granularities",
    "stream",
];

/// Typed provider-native options for OpenAI Transcription. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OpenAiTranscriptionOptions {
    /// Chunking strategy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunking_strategy: Option<Value>,
    /// Include.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    /// Keywords.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<Vec<String>>,
    /// Known speaker names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_speaker_names: Option<Vec<String>>,
    /// Known speaker references.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_speaker_references: Option<Vec<String>>,
    /// Sampling temperature controlling randomness.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
}

impl OpenAiTranscriptionOptions {
    /// Create a new `OpenAiTranscriptionOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set chunking strategy.
    pub fn chunking_strategy(mut self, chunking_strategy: Value) -> Self {
        self.chunking_strategy = Some(chunking_strategy);
        self
    }

    /// Set include.
    pub fn include(mut self, include: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.include = Some(include.into_iter().map(Into::into).collect());
        self
    }

    /// Set keywords.
    pub fn keywords(mut self, keywords: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.keywords = Some(keywords.into_iter().map(Into::into).collect());
        self
    }

    /// Set known speaker names.
    pub fn known_speaker_names(
        mut self,
        known_speaker_names: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.known_speaker_names = Some(known_speaker_names.into_iter().map(Into::into).collect());
        self
    }

    /// Set known speaker references.
    pub fn known_speaker_references(
        mut self,
        known_speaker_references: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.known_speaker_references = Some(
            known_speaker_references
                .into_iter()
                .map(Into::into)
                .collect(),
        );
        self
    }

    /// Set temperature.
    pub fn temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }
}

impl From<OpenAiTranscriptionOptions> for NativeMap {
    fn from(options: OpenAiTranscriptionOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct OpenAiTranscriptionProtocol;

#[derive(Debug, Clone, Copy)]
enum LanguageField {
    Language,
    Languages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimestampSupport {
    None,
    SegmentOnly,
    SegmentAndWord,
}

impl TimestampSupport {
    fn supports(self, requested: TranscriptionTimestamps) -> bool {
        matches!(
            (self, requested),
            (_, TranscriptionTimestamps::None)
                | (
                    Self::SegmentOnly | Self::SegmentAndWord,
                    TranscriptionTimestamps::Segment,
                )
                | (Self::SegmentAndWord, TranscriptionTimestamps::Word)
        )
    }
}

#[derive(Debug, Clone, Copy)]
struct ModelCaps {
    stream: bool,
    timestamps: TimestampSupport,
    diarize: bool,
    language_field: LanguageField,
}

fn capabilities(model_id: &str) -> ModelCaps {
    if model_id.starts_with("whisper") {
        return ModelCaps {
            stream: false,
            timestamps: TimestampSupport::SegmentAndWord,
            diarize: false,
            language_field: LanguageField::Language,
        };
    }
    // OpenCode's jeff-asr answers verbose_json with word and segment times.
    if model_id == "jeff-asr" {
        return ModelCaps {
            stream: true,
            timestamps: TimestampSupport::SegmentAndWord,
            diarize: false,
            language_field: LanguageField::Language,
        };
    }
    if model_id.contains("diarize") {
        return ModelCaps {
            stream: true,
            timestamps: TimestampSupport::SegmentOnly,
            diarize: true,
            language_field: LanguageField::Language,
        };
    }
    if model_id.starts_with("gpt-transcribe") {
        return ModelCaps {
            stream: true,
            timestamps: TimestampSupport::None,
            diarize: false,
            language_field: LanguageField::Languages,
        };
    }
    ModelCaps {
        stream: true,
        timestamps: TimestampSupport::None,
        diarize: false,
        language_field: LanguageField::Language,
    }
}

fn streams_events(request: &TranscriptionRequest, mode: MediaMode) -> bool {
    mode == MediaMode::Stream && capabilities(request.model.id()).stream
}

#[derive(Debug, Deserialize)]
struct WireSegment {
    text: String,
    start: f64,
    end: f64,
    speaker: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireWord {
    word: String,
    start: f64,
    end: f64,
}

#[derive(Debug, Deserialize)]
struct WireLangCode {
    code: String,
}

#[derive(Debug, Deserialize)]
struct WireTranscript {
    text: String,
    language: Option<String>,
    languages: Option<Vec<WireLangCode>>,
    duration: Option<f64>,
    segments: Option<Vec<WireSegment>>,
    words: Option<Vec<WireWord>>,
    usage: Option<Value>,
}

/// Typed OpenAI Transcription SSE frame decoded once at the stream boundary.
enum OpenAiTxFrame {
    Delta(String),
    Segment(TranscriptionSegment),
    Done(Box<WireTranscript>),
    Error(AiError),
    Unknown,
}

/// Explicit state machine for OpenAI Transcription streaming.
enum OpenAiTxState {
    Streaming {
        segments: Vec<TranscriptionSegment>,
    },
    Completed {
        segments: Vec<TranscriptionSegment>,
        transcript: Box<WireTranscript>,
    },
}

fn map_segment(seg: WireSegment) -> TranscriptionSegment {
    TranscriptionSegment {
        text: seg.text.trim().to_owned(),
        start_seconds: seg.start,
        end_seconds: seg.end,
        speaker: seg.speaker,
    }
}

fn parse_sse_frame(route_id: &str, frame: &str) -> Result<OpenAiTxFrame> {
    let parsed: Value = serde_json::from_str(frame).map_err(|err| {
        AiError::invalid_output(
            route_id,
            format!("OpenAI Transcription sent an invalid stream event: {err}"),
            Some(frame.to_owned()),
        )
    })?;
    let ev_type = parsed.get("type").and_then(Value::as_str).ok_or_else(|| {
        AiError::invalid_output(
            route_id,
            "OpenAI Transcription event missing `type`",
            Some(frame.to_owned()),
        )
    })?;
    match ev_type {
        "transcript.text.delta" => {
            let delta = parsed.get("delta").and_then(Value::as_str).ok_or_else(|| {
                AiError::invalid_output(
                    route_id,
                    "OpenAI Transcription delta missing `delta` string",
                    Some(frame.to_owned()),
                )
            })?;
            Ok(OpenAiTxFrame::Delta(delta.to_owned()))
        }
        "transcript.text.segment" => {
            let wire: WireSegment = serde_json::from_value(parsed).map_err(|err| {
                AiError::invalid_output(
                    route_id,
                    format!("OpenAI Transcription sent invalid segment event: {err}"),
                    Some(frame.to_owned()),
                )
            })?;
            Ok(OpenAiTxFrame::Segment(map_segment(wire)))
        }
        "transcript.text.done" => {
            let done: WireTranscript = serde_json::from_value(parsed).map_err(|err| {
                AiError::invalid_output(
                    route_id,
                    format!("OpenAI Transcription sent invalid done event: {err}"),
                    Some(frame.to_owned()),
                )
            })?;
            Ok(OpenAiTxFrame::Done(Box::new(done)))
        }
        "error" => {
            let msg = parsed
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| {
                    parsed
                        .get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("unknown error");
            let reason = classify_provider_failure(ProviderFailureInput {
                message: format!("OpenAI Transcription stream failed: {msg}"),
                status: None,
                raw_body: Some(frame.to_owned()),
                data: Some(parsed),
                http: None,
                retry_after_ms: None,
                rate_limit: None,
            });
            Ok(OpenAiTxFrame::Error(reason))
        }
        _ => Ok(OpenAiTxFrame::Unknown),
    }
}

fn map_usage(raw: Option<&Value>, metadata_key: &str) -> Option<Usage> {
    let obj = raw?.as_object()?;
    let usage_type = obj.get("type").and_then(Value::as_str)?;
    let native = BTreeMap::from([(metadata_key.to_owned(), obj.clone())]);

    match usage_type {
        "duration" => {
            let seconds = obj.get("seconds").and_then(Value::as_f64)?;
            Some(Usage {
                audio: Some(UsageFlow {
                    input: Some(AudioMeter {
                        tokens: None,
                        seconds: Some(seconds),
                    }),
                    output: None,
                }),
                native: Some(native),
                ..Usage::default()
            })
        }
        "tokens" => {
            let audio = obj
                .get("input_token_details")
                .and_then(|d| d.get("audio_tokens"))
                .and_then(Value::as_u64)
                .filter(|t| *t > 0)
                .map(|t| UsageFlow {
                    input: Some(AudioMeter {
                        tokens: Some(t),
                        seconds: None,
                    }),
                    output: None,
                });
            Some(Usage {
                input_tokens: obj.get("input_tokens").and_then(Value::as_u64),
                output_tokens: obj.get("output_tokens").and_then(Value::as_u64),
                total_tokens: obj.get("total_tokens").and_then(Value::as_u64),
                audio,
                native: Some(native),
                ..Usage::default()
            })
        }
        _ => None,
    }
}

fn transcript_to_finish(
    transcript: WireTranscript,
    accumulated_segments: Vec<TranscriptionSegment>,
    metadata_key: &str,
) -> TranscriptionEvent {
    let segments: Vec<TranscriptionSegment> = match transcript.segments {
        Some(segs) => segs.into_iter().map(map_segment).collect(),
        None => accumulated_segments,
    };
    let words = transcript.words.map(|ws| {
        ws.into_iter()
            .map(|w| TranscriptionWord {
                text: w.word,
                start_seconds: w.start,
                end_seconds: w.end,
                speaker: None,
                confidence: None,
            })
            .collect()
    });
    let language = transcript
        .language
        .or_else(|| {
            transcript
                .languages
                .and_then(|l| l.into_iter().next())
                .map(|l| l.code)
        })
        .map(|l| l.to_ascii_lowercase());
    let usage = map_usage(transcript.usage.as_ref(), metadata_key);

    TranscriptionEvent::Finish(Box::new(TranscriptionFinishEvent {
        text: transcript.text,
        segments: (!segments.is_empty()).then_some(segments),
        words,
        language,
        duration_seconds: transcript.duration,
        usage,
        native: None,
    }))
}

impl TranscriptionProtocol for OpenAiTranscriptionProtocol {
    fn id(&self) -> &'static str {
        "openai-transcription"
    }

    fn name(&self) -> &'static str {
        "OpenAI Transcription"
    }

    fn kind(&self) -> TranscriptionKind {
        TranscriptionKind::Stream
    }

    fn path(&self, _request: &TranscriptionRequest, _mode: MediaMode) -> String {
        PATH.to_owned()
    }

    fn validate(&self, request: &TranscriptionRequest, _mode: MediaMode) -> Result<()> {
        let provider = request.model.provider();
        let route = request.model.api().name();
        let id = request.model.id();

        if request.speakers.is_some() {
            return Err(AiError::unsupported_for(
                "media.speakers",
                provider,
                route,
                format!("{provider}/{route} does not support speakers"),
            ));
        }

        let caps = capabilities(id);
        if request.diarize == Some(true) && !caps.diarize {
            return Err(AiError::unsupported_for(
                "media.diarize",
                provider,
                route,
                format!("{id} does not diarize; use gpt-4o-transcribe-diarize"),
            ));
        }
        if request.prompt.is_some() && caps.diarize {
            return Err(AiError::unsupported_for(
                "media.prompt",
                provider,
                route,
                format!("{id} does not accept a prompt"),
            ));
        }
        if let Some(ts) = request.timestamps
            && !caps.timestamps.supports(ts)
        {
            return Err(AiError::unsupported_for(
                "media.timestamps",
                provider,
                route,
                format!("{id} does not return {} timestamps", ts.as_str()),
            ));
        }
        Ok(())
    }

    fn encode_request(&self, request: &TranscriptionRequest, mode: MediaMode) -> Result<MediaBody> {
        let caps = capabilities(request.model.id());
        let Some(extension) = media_type_extension(&request.audio.media_type) else {
            return Err(AiError::invalid_request(format!(
                "{} cannot name a {} upload; send mp3, mp4, m4a, wav, webm, ogg, or flac audio",
                self.name(),
                request.audio.media_type
            )));
        };
        let audio = request.audio.inline_bytes(self.id())?;

        let response_format = if caps.diarize {
            Some("diarized_json")
        } else if matches!(
            request.timestamps,
            Some(TranscriptionTimestamps::Segment | TranscriptionTimestamps::Word)
        ) {
            Some("verbose_json")
        } else {
            None
        };

        let mut form = MultipartForm::new();
        form.add_file(
            "file",
            format!("audio.{extension}"),
            request.audio.media_type.clone(),
            audio,
        );

        let mut fields = Map::new();
        fields.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        if let Some(lang) = &request.language {
            match caps.language_field {
                LanguageField::Language => {
                    fields.insert("language".into(), Value::String(lang.clone()));
                }
                LanguageField::Languages => {
                    fields.insert("languages".into(), json!([lang]));
                }
            }
        }
        if let Some(prompt) = &request.prompt {
            fields.insert("prompt".into(), Value::String(prompt.clone()));
        }
        if let Some(rf) = response_format {
            fields.insert("response_format".into(), Value::String(rf.to_owned()));
            if rf == "verbose_json"
                && let Some(ts) = request.timestamps
            {
                fields.insert("timestamp_granularities".into(), json!([ts.as_str()]));
            }
        }
        if caps.diarize {
            fields.insert("chunking_strategy".into(), Value::String("auto".into()));
        }
        if streams_events(request, mode) {
            fields.insert("stream".into(), Value::Bool(true));
        }

        let mut overlay = request.native_raw.clone();
        request.http.merge_body_into(&mut overlay)?;
        form.append_fields(
            fields,
            (!overlay.is_empty()).then_some(&overlay),
            RESERVED_FORM_FIELDS,
            Some(RepeatArrays::KeyBrackets),
        );

        Ok(MediaBody::multipart(form))
    }

    fn decode_stream(
        &self,
        request: &TranscriptionRequest,
        mode: MediaMode,
        _meta: &SentBodyMeta,
        response: ExecutedResponse,
    ) -> TranscriptionEventStream {
        let sse_mode = streams_events(request, mode);
        let route_id = request.model.api().name().to_owned();
        let metadata_key = request.model.metadata_key().to_owned();

        enum InputPhase {
            Sse(SseStream<crate::transport::TimedBodyStream>),
            Document(Option<crate::transport::TimedBodyStream>),
            Finish,
            Done,
        }

        struct Driver {
            route_id: String,
            metadata_key: String,
            state: Option<OpenAiTxState>,
            phase: InputPhase,
        }

        let phase = if sse_mode {
            InputPhase::Sse(SseStream::new(response.body, SseOptions::default()))
        } else {
            InputPhase::Document(Some(response.body))
        };

        let driver = Driver {
            route_id,
            metadata_key,
            state: Some(OpenAiTxState::Streaming {
                segments: Vec::new(),
            }),
            phase,
        };

        TranscriptionEventStream::new(futures_util::stream::unfold(driver, |mut drv| async move {
            loop {
                match &mut drv.phase {
                    InputPhase::Done => return None,
                    InputPhase::Finish => {
                        drv.phase = InputPhase::Done;
                        let final_event = match drv.state.take() {
                            Some(OpenAiTxState::Completed {
                                segments,
                                transcript,
                            }) => Ok(transcript_to_finish(
                                *transcript,
                                segments,
                                &drv.metadata_key,
                            )),
                            _ => Err(AiError::incomplete_stream(
                                "The provider response ended unexpectedly.",
                            )),
                        };
                        return Some((final_event, drv));
                    }
                    InputPhase::Sse(sse) => match sse.next().await {
                        Some(Ok(ev)) => match parse_sse_frame(&drv.route_id, &ev.data) {
                            Ok(OpenAiTxFrame::Delta(text)) if !text.is_empty() => {
                                return Some((Ok(TranscriptionEvent::TextDelta { text }), drv));
                            }
                            Ok(OpenAiTxFrame::Delta(_) | OpenAiTxFrame::Unknown) => {}
                            Ok(OpenAiTxFrame::Segment(segment)) => {
                                if let Some(
                                    OpenAiTxState::Streaming { segments }
                                    | OpenAiTxState::Completed { segments, .. },
                                ) = drv.state.as_mut()
                                {
                                    segments.push(segment.clone());
                                }
                                return Some((Ok(TranscriptionEvent::Segment { segment }), drv));
                            }
                            Ok(OpenAiTxFrame::Done(transcript)) => {
                                let segments = match drv.state.take() {
                                    Some(
                                        OpenAiTxState::Streaming { segments }
                                        | OpenAiTxState::Completed { segments, .. },
                                    ) => segments,
                                    None => Vec::new(),
                                };
                                drv.state = Some(OpenAiTxState::Completed {
                                    segments,
                                    transcript,
                                });
                            }
                            Ok(OpenAiTxFrame::Error(err)) | Err(err) => {
                                drv.phase = InputPhase::Done;
                                return Some((Err(err), drv));
                            }
                        },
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
                            Ok(doc) => match serde_json::from_str::<WireTranscript>(&doc) {
                                Ok(transcript) => {
                                    drv.state = Some(OpenAiTxState::Completed {
                                        segments: Vec::new(),
                                        transcript: Box::new(transcript),
                                    });
                                    drv.phase = InputPhase::Finish;
                                }
                                Err(err) => {
                                    drv.phase = InputPhase::Done;
                                    return Some((
                                        Err(AiError::invalid_output(
                                            &drv.route_id,
                                            format!(
                                                "OpenAI Transcription returned an invalid response: {err}"
                                            ),
                                            Some(doc),
                                        )),
                                        drv,
                                    ));
                                }
                            },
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

/// Construct the reusable OpenAI Transcription [`Api`].
pub fn api() -> Api {
    Api::transcription(
        "openai-transcription",
        Arc::new(OpenAiTranscriptionProtocol),
    )
}
