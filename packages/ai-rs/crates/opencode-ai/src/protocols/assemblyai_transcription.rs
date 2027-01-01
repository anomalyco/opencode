//! AssemblyAI Transcription (`/v2/upload`, `/v2/transcript`) queued protocol mirroring
//! `packages/ai/src/protocols/assemblyai-transcription.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::classify::reported_code;
use crate::error::{
    AiError, AiErrorReason, HttpContext, JobIncompleteState, ProviderProblem, Result,
};
use crate::media::job::{JobStatus, StartedJob};
use crate::media::transcription::{
    TranscriptionKind, TranscriptionProtocol, TranscriptionRequest, TranscriptionResponse,
    TranscriptionSegment, TranscriptionTimestamps, TranscriptionWord,
};
use crate::media::{MediaBody, MediaMode, MediaSender};
use crate::protocols::shared::encode_uri_component;
use crate::schema::events::{AudioMeter, Usage, UsageFlow};
use crate::schema::media::{MediaAsset, MediaSource};
use crate::schema::options::{NativeMap, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const DEFAULT_BASE_URL: &str = "https://api.assemblyai.com";
pub const PATH: &str = "/v2/transcript";
pub const UPLOAD_PATH: &str = "/v2/upload";

/// Typed provider-native options for AssemblyAI Transcription. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AssemblyAiTranscriptionOptions {
    /// Keyterms prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyterms_prompt: Option<Vec<String>>,
    /// Punctuate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub punctuate: Option<bool>,
    /// Format text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format_text: Option<bool>,
    /// Disfluencies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disfluencies: Option<bool>,
    /// Filter profanity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter_profanity: Option<bool>,
    /// Sampling temperature controlling randomness.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Speaker options.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaker_options: Option<Value>,
    /// Language detection options.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language_detection_options: Option<Value>,
    /// Speech models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speech_models: Option<Vec<String>>,
}

impl AssemblyAiTranscriptionOptions {
    /// Create a new `AssemblyAiTranscriptionOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set keyterms prompt.
    pub fn keyterms_prompt(
        mut self,
        keyterms_prompt: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.keyterms_prompt = Some(keyterms_prompt.into_iter().map(Into::into).collect());
        self
    }

    /// Set punctuate.
    pub fn punctuate(mut self, punctuate: bool) -> Self {
        self.punctuate = Some(punctuate);
        self
    }

    /// Set format text.
    pub fn format_text(mut self, format_text: bool) -> Self {
        self.format_text = Some(format_text);
        self
    }

    /// Set disfluencies.
    pub fn disfluencies(mut self, disfluencies: bool) -> Self {
        self.disfluencies = Some(disfluencies);
        self
    }

    /// Set filter profanity.
    pub fn filter_profanity(mut self, filter_profanity: bool) -> Self {
        self.filter_profanity = Some(filter_profanity);
        self
    }

    /// Set temperature.
    pub fn temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Set speaker options.
    pub fn speaker_options(mut self, speaker_options: Value) -> Self {
        self.speaker_options = Some(speaker_options);
        self
    }

    /// Set language detection options.
    pub fn language_detection_options(mut self, language_detection_options: Value) -> Self {
        self.language_detection_options = Some(language_detection_options);
        self
    }

    /// Set speech models.
    pub fn speech_models(
        mut self,
        speech_models: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.speech_models = Some(speech_models.into_iter().map(Into::into).collect());
        self
    }
}

impl From<AssemblyAiTranscriptionOptions> for NativeMap {
    fn from(options: AssemblyAiTranscriptionOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct AssemblyAiTranscriptionProtocol;

#[derive(Debug, Deserialize)]
struct UploadResponse {
    upload_url: String,
}

#[derive(Debug, Deserialize)]
struct WireWord {
    text: String,
    start: f64,
    end: f64,
    confidence: Option<f64>,
    speaker: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireUtterance {
    text: String,
    start: f64,
    end: f64,
    speaker: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireTranscript {
    id: String,
    status: String,
    text: Option<String>,
    words: Option<Vec<WireWord>>,
    utterances: Option<Vec<WireUtterance>>,
    language_code: Option<String>,
    audio_duration: Option<f64>,
    speech_model_used: Option<String>,
    error: Option<String>,
}

fn parse_status(
    route_id: &str,
    transcript: &WireTranscript,
    raw: &str,
    http: &HttpContext,
) -> Result<JobStatus> {
    match transcript.status.as_str() {
        "queued" | "processing" => Ok(JobStatus::running()),
        "completed" => Ok(JobStatus::Completed),
        "error" => {
            let suffix = transcript
                .error
                .as_deref()
                .map_or_else(String::new, |e| format!(": {e}"));
            let err = AiError::new(
                AiErrorReason::Provider {
                    problem: ProviderProblem::Internal,
                    retry_after: None,
                },
                format!("AssemblyAI transcription failed{suffix}"),
            )
            .with_body(Some(raw.to_owned()))
            .with_http(Some(http.clone()))
            .with_code(reported_code(Some(raw), Some(http)));
            Ok(JobStatus::Failed { error: err })
        }
        other => Err(AiError::invalid_output(
            route_id,
            format!("AssemblyAI reported an unknown job status: {other:?}"),
            Some(raw.to_owned()),
        )
        .with_http_context(http.clone())),
    }
}

fn resolve_audio_reference(asset: &MediaAsset) -> Result<String> {
    if let Some(url) = asset.remote_url() {
        return Ok(url.to_owned());
    }
    if let Some(id) = asset.provider_ref_id("assemblyai") {
        return Ok(id.to_owned());
    }
    if let Some(data_url) = asset.wire_url() {
        return Ok(data_url);
    }
    let got = match &asset.source {
        MediaSource::Ref { provider, id } => format!("; got {provider}:{id}"),
        _ => String::new(),
    };
    Err(AiError::invalid_request(format!(
        "AssemblyAI accepts inline bytes, data URLs, http(s) URLs, and assemblyai references{got}"
    )))
}

impl TranscriptionProtocol for AssemblyAiTranscriptionProtocol {
    fn id(&self) -> &'static str {
        "assemblyai-transcription"
    }

    fn name(&self) -> &'static str {
        "AssemblyAI"
    }

    fn kind(&self) -> TranscriptionKind {
        TranscriptionKind::Queued
    }

    fn path(&self, _request: &TranscriptionRequest, _mode: MediaMode) -> String {
        PATH.to_owned()
    }

    fn prepare(
        &self,
        mut request: TranscriptionRequest,
        sender: &MediaSender,
    ) -> BoxFuture<'_, Result<TranscriptionRequest>> {
        let sender = sender.clone();
        Box::pin(async move {
            let is_inline = matches!(
                request.audio.source,
                MediaSource::Bytes { .. } | MediaSource::Base64 { .. }
            );
            if !is_inline {
                return Ok(request);
            }
            let audio = request.audio.inline_bytes(self.id())?;
            let response = sender
                .post(
                    UPLOAD_PATH,
                    MediaBody::binary(audio, "application/octet-stream", Vec::new()),
                )
                .await?;
            let http = response.http_context();
            let raw = response.text().await?;
            let uploaded: UploadResponse = serde_json::from_str(&raw).map_err(|err| {
                AiError::invalid_output(
                    self.id(),
                    format!("AssemblyAI returned an invalid upload response: {err}"),
                    Some(raw),
                )
                .with_http_context(http)
            })?;
            request.audio = MediaAsset::from_url(uploaded.upload_url)
                .media_type(request.audio.media_type.clone());
            Ok(request)
        })
    }

    fn encode_request(
        &self,
        request: &TranscriptionRequest,
        _mode: MediaMode,
    ) -> Result<MediaBody> {
        let audio_url = resolve_audio_reference(&request.audio)?;

        let mut body = Map::new();
        body.insert("audio_url".into(), Value::String(audio_url));
        body.insert("speech_models".into(), json!([request.model.id()]));
        if let Some(lang) = &request.language {
            body.insert("language_code".into(), Value::String(lang.clone()));
        } else {
            body.insert("language_detection".into(), Value::Bool(true));
        }
        if let Some(prompt) = &request.prompt {
            body.insert("prompt".into(), Value::String(prompt.clone()));
        }
        if request.diarize == Some(true)
            || request.timestamps == Some(TranscriptionTimestamps::Segment)
            || request.speakers.is_some()
        {
            body.insert("speaker_labels".into(), Value::Bool(true));
        }
        if let Some(speakers) = request.speakers {
            body.insert("speakers_expected".into(), Value::from(speakers.get()));
        }

        if !request.native_raw.is_empty() {
            deep_merge_json(&mut body, request.native_raw.clone());
        }
        request.http.merge_body_into(&mut body)?;

        Ok(MediaBody::json(body))
    }

    fn decode_start(
        &self,
        request: &TranscriptionRequest,
        response: ExecutedResponse,
    ) -> BoxFuture<'_, Result<StartedJob>> {
        let route_id = request.model.api().name().to_owned();
        Box::pin(async move {
            let http = response.http_context();
            let raw = response.text().await?;
            let transcript: WireTranscript = serde_json::from_str(&raw).map_err(|err| {
                AiError::invalid_output(
                    &route_id,
                    format!("AssemblyAI returned an invalid response: {err}"),
                    Some(raw.clone()),
                )
                .with_http_context(http.clone())
            })?;
            let status = match transcript.status.as_str() {
                "queued" | "processing" | "completed" | "error" => {
                    parse_status(&route_id, &transcript, &raw, &http)?
                }
                _ => JobStatus::running(),
            };
            Ok(StartedJob {
                id: transcript.id,
                status,
            })
        })
    }

    fn status_path(&self, id: &str) -> Result<String> {
        Ok(format!("{PATH}/{}", encode_uri_component(id)))
    }

    fn decode_status(
        &self,
        _id: &str,
        response: ExecutedResponse,
    ) -> BoxFuture<'_, Result<JobStatus>> {
        let route_id = self.id().to_owned();
        Box::pin(async move {
            let http = response.http_context();
            let raw = response.text().await?;
            let transcript: WireTranscript = serde_json::from_str(&raw).map_err(|err| {
                AiError::invalid_output(
                    &route_id,
                    format!("AssemblyAI returned an invalid response: {err}"),
                    Some(raw.clone()),
                )
                .with_http_context(http.clone())
            })?;
            parse_status(&route_id, &transcript, &raw, &http)
        })
    }

    fn result_path(&self, id: &str) -> Result<String> {
        Ok(format!("{PATH}/{}", encode_uri_component(id)))
    }

    fn decode_result(
        &self,
        id: &str,
        response: ExecutedResponse,
    ) -> BoxFuture<'_, Result<TranscriptionResponse>> {
        let route_id = self.id().to_owned();
        let job_id = id.to_owned();
        Box::pin(async move {
            let http = response.http_context();
            let raw = response.text().await?;
            let transcript: WireTranscript = serde_json::from_str(&raw).map_err(|err| {
                AiError::invalid_output(
                    &route_id,
                    format!("AssemblyAI returned an invalid response: {err}"),
                    Some(raw.clone()),
                )
                .with_http_context(http.clone())
            })?;
            let status = parse_status(&route_id, &transcript, &raw, &http)?;
            match status {
                JobStatus::Completed => {}
                JobStatus::Failed { error } => return Err(error),
                JobStatus::Running(_) => {
                    let msg = format!(
                        "AssemblyAI generation {job_id} has not finished; await it before reading the result"
                    );
                    return Err(AiError::new(
                        AiErrorReason::JobIncomplete {
                            state: JobIncompleteState::Running,
                            job_id,
                        },
                        msg,
                    )
                    .with_body(Some(raw))
                    .with_http(Some(http)));
                }
                JobStatus::Cancelled => {
                    let msg = format!("AssemblyAI generation {job_id} was cancelled");
                    return Err(AiError::new(
                        AiErrorReason::JobIncomplete {
                            state: JobIncompleteState::Cancelled,
                            job_id,
                        },
                        msg,
                    )
                    .with_body(Some(raw))
                    .with_http(Some(http)));
                }
                JobStatus::Expired => {
                    let msg = format!("AssemblyAI generation {job_id} expired");
                    return Err(AiError::new(
                        AiErrorReason::JobIncomplete {
                            state: JobIncompleteState::Expired,
                            job_id,
                        },
                        msg,
                    )
                    .with_body(Some(raw))
                    .with_http(Some(http)));
                }
            }

            let segments = transcript.utterances.map(|utts| {
                utts.into_iter()
                    .map(|u| TranscriptionSegment {
                        text: u.text,
                        start_seconds: u.start / 1000.0,
                        end_seconds: u.end / 1000.0,
                        speaker: u.speaker,
                    })
                    .collect()
            });
            let words = transcript.words.map(|ws| {
                ws.into_iter()
                    .map(|w| TranscriptionWord {
                        text: w.text,
                        start_seconds: w.start / 1000.0,
                        end_seconds: w.end / 1000.0,
                        speaker: w.speaker,
                        confidence: w.confidence,
                    })
                    .collect()
            });
            let duration = transcript.audio_duration;
            let usage = duration.map(|secs| Usage {
                audio: Some(UsageFlow {
                    input: Some(AudioMeter {
                        tokens: None,
                        seconds: Some(secs),
                    }),
                    output: None,
                }),
                ..Usage::default()
            });

            let mut inner = Map::new();
            inner.insert("transcriptId".into(), Value::String(transcript.id));
            if let Some(model) = transcript.speech_model_used {
                inner.insert("speechModel".into(), Value::String(model));
            }
            let mut native = BTreeMap::new();
            native.insert("assemblyai".into(), inner);

            Ok(TranscriptionResponse {
                text: transcript.text.unwrap_or_default(),
                segments,
                words,
                language: transcript.language_code.map(|l| l.to_ascii_lowercase()),
                duration_seconds: duration,
                usage,
                native: Some(native),
            })
        })
    }
}

/// Construct the reusable AssemblyAI Transcription [`Api`].
pub fn api() -> Api {
    Api::transcription(
        "assemblyai-transcription",
        Arc::new(AssemblyAiTranscriptionProtocol),
    )
}
