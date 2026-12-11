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
use crate::schema::options::{NativeOptions, deep_merge_json};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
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

/// Typed provider-native options for OpenAI Transcription; unknown keys pass through unchanged.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenAiTranscriptionOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunking_strategy: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_speaker_names: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_speaker_references: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl OpenAiTranscriptionOptions {
    pub fn extra(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.extra.insert(key.into(), value.into());
        self
    }
}

impl From<OpenAiTranscriptionOptions> for NativeOptions {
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

#[derive(Debug, Clone, Copy)]
struct ModelCaps {
    stream: bool,
    segment_timestamps: bool,
    word_timestamps: bool,
    diarize: bool,
    language_field: LanguageField,
}

fn capabilities(model_id: &str) -> ModelCaps {
    if model_id.starts_with("whisper") {
        return ModelCaps {
            stream: false,
            segment_timestamps: true,
            word_timestamps: true,
            diarize: false,
            language_field: LanguageField::Language,
        };
    }
    if model_id.contains("diarize") {
        return ModelCaps {
            stream: true,
            segment_timestamps: true,
            word_timestamps: false,
            diarize: true,
            language_field: LanguageField::Language,
        };
    }
    if model_id.starts_with("gpt-transcribe") {
        return ModelCaps {
            stream: true,
            segment_timestamps: false,
            word_timestamps: false,
            diarize: false,
            language_field: LanguageField::Languages,
        };
    }
    ModelCaps {
        stream: true,
        segment_timestamps: false,
        word_timestamps: false,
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
            Ok(OpenAiTxFrame::Error(AiError::new(reason)))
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
        match request.timestamps {
            None | Some(TranscriptionTimestamps::None) => {}
            Some(TranscriptionTimestamps::Segment) if caps.segment_timestamps => {}
            Some(TranscriptionTimestamps::Word) if caps.word_timestamps => {}
            Some(ts) => {
                return Err(AiError::unsupported_for(
                    "media.timestamps",
                    provider,
                    route,
                    format!("{id} does not return {} timestamps", ts.as_str()),
                ));
            }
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
        fields.insert("model".into(), Value::String(request.model.id().to_owned()));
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

        let mut overlay = request.native.clone();
        if let Some(http_body) = &request.http.body {
            deep_merge_json(&mut overlay, http_body.clone());
        }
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

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<TranscriptionEvent>>(32);
        tokio::spawn(async move {
            let mut state = OpenAiTxState::Streaming {
                segments: Vec::new(),
            };

            if sse_mode {
                let mut sse = SseStream::new(response.body, SseOptions::default());
                while let Some(item) = sse.next().await {
                    let frame = match item {
                        Ok(ev) => ev.data,
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    };
                    let decoded = match parse_sse_frame(&route_id, &frame) {
                        Ok(f) => f,
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    };
                    match decoded {
                        OpenAiTxFrame::Delta(text) if !text.is_empty() => {
                            if tx
                                .send(Ok(TranscriptionEvent::TextDelta { text }))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        OpenAiTxFrame::Delta(_) | OpenAiTxFrame::Unknown => {}
                        OpenAiTxFrame::Segment(segment) => {
                            match &mut state {
                                OpenAiTxState::Streaming { segments }
                                | OpenAiTxState::Completed { segments, .. } => {
                                    segments.push(segment.clone());
                                }
                            }
                            if tx
                                .send(Ok(TranscriptionEvent::Segment { segment }))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        OpenAiTxFrame::Done(transcript) => {
                            let segments = match state {
                                OpenAiTxState::Streaming { segments }
                                | OpenAiTxState::Completed { segments, .. } => segments,
                            };
                            state = OpenAiTxState::Completed {
                                segments,
                                transcript,
                            };
                        }
                        OpenAiTxFrame::Error(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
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
                match serde_json::from_str::<WireTranscript>(&doc) {
                    Ok(transcript) => {
                        state = OpenAiTxState::Completed {
                            segments: Vec::new(),
                            transcript: Box::new(transcript),
                        };
                    }
                    Err(err) => {
                        let _ = tx
                            .send(Err(AiError::invalid_output(
                                &route_id,
                                format!("OpenAI Transcription returned an invalid response: {err}"),
                                Some(doc),
                            )))
                            .await;
                        return;
                    }
                }
            }

            let final_event = match state {
                OpenAiTxState::Streaming { .. } => Err(AiError::incomplete_stream(
                    "The provider response ended unexpectedly.",
                )),
                OpenAiTxState::Completed {
                    segments,
                    transcript,
                } => Ok(transcript_to_finish(*transcript, segments, &metadata_key)),
            };
            let _ = tx.send(final_event).await;
        });

        TranscriptionEventStream::new(futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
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
