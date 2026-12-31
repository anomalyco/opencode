//! Speech-to-text transcription types, streaming events, queued jobs, protocol trait, and client.

use std::num::NonZeroU32;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_core::Stream;
use futures_util::StreamExt;
use serde::{Deserialize, Deserializer, Serialize};

use crate::api::ApiImpl;
use crate::client::{Client, RunOptions};
use crate::error::{AiError, Result};
use crate::media::job::{
    AwaitOptions, BoxCancelFn, Clock, Job, JobOptions, JobStatus, ProgressEvent, StartedJob,
    poll_stream_with_clock, poll_wait_with_clock, retry_read,
};
use crate::media::{
    MediaBody, MediaMode, MediaSender, SentBodyMeta, execute_media_http, merge_native_defaults,
};
use crate::provider::Model;
use crate::schema::events::Usage;
use crate::schema::media::MediaAsset;
use crate::schema::native_options::TranscriptionNativeOptions;
use crate::schema::options::{HttpOptions, NativeMap, NativeMetadata, deep_merge_json};
use crate::secret::Secret;
use crate::transport::{BoxFuture, ExecutedResponse};

/// Requested timestamp granularity for transcription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum TranscriptionTimestamps {
    /// None variant.
    None,
    /// Segment variant.
    Segment,
    /// Word variant.
    Word,
}

impl TranscriptionTimestamps {
    /// Return the canonical string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Segment => "segment",
            Self::Word => "word",
        }
    }
}

/// Speaker-labelled or time-bounded transcript segment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TranscriptionSegment {
    /// Text content.
    pub text: String,
    /// Start offset in seconds.
    #[serde(rename = "startSeconds")]
    pub start_seconds: f64,
    /// End offset in seconds.
    #[serde(rename = "endSeconds")]
    pub end_seconds: f64,
    /// Provider-assigned speaker label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

/// Word-level transcript timing and optional diarization/confidence metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TranscriptionWord {
    /// Text content.
    pub text: String,
    /// Start offset in seconds.
    #[serde(rename = "startSeconds")]
    pub start_seconds: f64,
    /// End offset in seconds.
    #[serde(rename = "endSeconds")]
    pub end_seconds: f64,
    /// Provider-assigned speaker label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    /// Model confidence score, when reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
}

impl TranscriptionSegment {
    /// Create a new `TranscriptionSegment`.
    pub fn new(text: impl Into<String>, start_seconds: f64, end_seconds: f64) -> Self {
        Self {
            text: text.into(),
            start_seconds,
            end_seconds,
            speaker: None,
        }
    }

    /// Set the speaker label.
    pub fn speaker(mut self, speaker: impl Into<String>) -> Self {
        self.speaker = Some(speaker.into());
        self
    }
}

impl TranscriptionWord {
    /// Create a new `TranscriptionWord`.
    pub fn new(text: impl Into<String>, start_seconds: f64, end_seconds: f64) -> Self {
        Self {
            text: text.into(),
            start_seconds,
            end_seconds,
            speaker: None,
            confidence: None,
        }
    }

    /// Set the speaker label.
    pub fn speaker(mut self, speaker: impl Into<String>) -> Self {
        self.speaker = Some(speaker.into());
        self
    }

    /// Set the confidence score.
    pub fn confidence(mut self, confidence: f64) -> Self {
        self.confidence = Some(confidence);
        self
    }
}

/// Strictly positive speaker count (`>= 1`), mirroring `Schema.Int.check(Schema.isGreaterThan(0))`
/// in `packages/ai/src/transcription.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct SpeakerCount(NonZeroU32);

impl SpeakerCount {
    /// Parse a speaker count, rejecting `0` with `InvalidRequest`.
    pub fn new(value: u32) -> Result<Self> {
        NonZeroU32::new(value).map(Self).ok_or_else(|| {
            AiError::invalid_request(
                "transcription speakers must be an integer greater than 0, got 0",
            )
        })
    }

    /// Get.
    pub fn get(self) -> u32 {
        self.0.get()
    }

    /// As non zero.
    pub fn as_non_zero(self) -> NonZeroU32 {
        self.0
    }
}

impl From<NonZeroU32> for SpeakerCount {
    fn from(value: NonZeroU32) -> Self {
        Self(value)
    }
}

impl TryFrom<u32> for SpeakerCount {
    type Error = AiError;

    fn try_from(value: u32) -> Result<Self> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for SpeakerCount {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let value = u32::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// Normalized transcription request constructed with [`TranscriptionRequest::new`].
#[derive(Debug, Clone)]
pub struct TranscriptionRequest {
    /// Target model selected from a configured provider.
    pub model: Model,
    /// Audio asset payload.
    pub audio: MediaAsset,
    /// BCP-47 or provider language identifier.
    pub language: Option<String>,
    /// Text prompt describing the requested generation.
    pub prompt: Option<String>,
    /// Timestamp granularity requested from the provider.
    pub timestamps: Option<TranscriptionTimestamps>,
    /// Whether to enable speaker diarization.
    pub diarize: Option<bool>,
    /// Expected or maximum speaker count for diarization.
    pub speakers: Option<SpeakerCount>,
    /// Typed, protocol-validated per-provider transcription options.
    pub native: Option<TranscriptionNativeOptions>,
    /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
    pub http: HttpOptions,
    /// Per-request credential override taking precedence over provider auth.
    pub api_key: Option<Secret>,
    pub(crate) native_raw: NativeMap,
}

impl TranscriptionRequest {
    /// Create a new `TranscriptionRequest`.
    pub fn new(model: Model, audio: MediaAsset) -> Self {
        Self {
            model,
            audio,
            language: None,
            prompt: None,
            timestamps: None,
            diarize: None,
            speakers: None,
            native: None,
            http: HttpOptions::default(),
            api_key: None,
            native_raw: NativeMap::new(),
        }
    }

    /// Set language.
    pub fn language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    /// Set prompt.
    pub fn prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = Some(prompt.into());
        self
    }

    /// Set timestamps.
    pub fn timestamps(mut self, timestamps: TranscriptionTimestamps) -> Self {
        self.timestamps = Some(timestamps);
        self
    }

    /// Set diarize.
    pub fn diarize(mut self, diarize: bool) -> Self {
        self.diarize = Some(diarize);
        self
    }

    /// Set speakers.
    pub fn speakers(mut self, speakers: impl Into<SpeakerCount>) -> Self {
        self.speakers = Some(speakers.into());
        self
    }

    /// Attach typed, protocol-checked per-provider transcription options.
    pub fn native(mut self, options: impl Into<TranscriptionNativeOptions>) -> Self {
        self.native = Some(options.into());
        self
    }

    /// Set HTTP.
    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    /// Set API key.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }
}

/// Completed transcription response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TranscriptionResponse {
    /// Text content.
    pub text: String,
    /// Timestamped or speaker-diarized transcript segments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segments: Option<Vec<TranscriptionSegment>>,
    /// Word-level timestamps, when returned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<TranscriptionWord>>,
    /// BCP-47 or provider language identifier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Duration seconds.
    #[serde(rename = "durationSeconds", skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Terminal transcription stream event carrying the complete transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TranscriptionFinishEvent {
    /// Text content.
    pub text: String,
    /// Timestamped or speaker-diarized transcript segments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segments: Option<Vec<TranscriptionSegment>>,
    /// Word-level timestamps, when returned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<TranscriptionWord>>,
    /// BCP-47 or provider language identifier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Duration seconds.
    #[serde(rename = "durationSeconds", skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl TranscriptionResponse {
    /// Create a new `TranscriptionResponse`.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            segments: None,
            words: None,
            language: None,
            duration_seconds: None,
            usage: None,
            native: None,
        }
    }

    /// Set transcript segments.
    pub fn segments(mut self, segments: impl IntoIterator<Item = TranscriptionSegment>) -> Self {
        self.segments = Some(segments.into_iter().collect());
        self
    }

    /// Set word-level timestamps.
    pub fn words(mut self, words: impl IntoIterator<Item = TranscriptionWord>) -> Self {
        self.words = Some(words.into_iter().collect());
        self
    }

    /// Set the detected or requested language identifier.
    pub fn language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    /// Set the audio duration in seconds.
    pub fn duration_seconds(mut self, duration_seconds: f64) -> Self {
        self.duration_seconds = Some(duration_seconds);
        self
    }

    /// Attach usage reported for the response.
    pub fn usage(mut self, usage: Usage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Attach provider-native metadata.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }
}

impl TranscriptionFinishEvent {
    /// Create a new `TranscriptionFinishEvent`.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            segments: None,
            words: None,
            language: None,
            duration_seconds: None,
            usage: None,
            native: None,
        }
    }

    /// Set transcript segments.
    pub fn segments(mut self, segments: impl IntoIterator<Item = TranscriptionSegment>) -> Self {
        self.segments = Some(segments.into_iter().collect());
        self
    }

    /// Set word-level timestamps.
    pub fn words(mut self, words: impl IntoIterator<Item = TranscriptionWord>) -> Self {
        self.words = Some(words.into_iter().collect());
        self
    }

    /// Set the detected or requested language identifier.
    pub fn language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    /// Set the audio duration in seconds.
    pub fn duration_seconds(mut self, duration_seconds: f64) -> Self {
        self.duration_seconds = Some(duration_seconds);
        self
    }

    /// Attach usage reported for the response.
    pub fn usage(mut self, usage: Usage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Attach provider-native metadata.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }
}

/// Provider-neutral transcription streaming event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum TranscriptionEvent {
    /// Generation progress variant.
    GenerationProgress(ProgressEvent),
    /// Text delta variant.
    TextDelta {
        /// Incremental transcript text fragment.
        text: String,
    },
    /// Segment variant.
    Segment {
        /// Completed transcript segment.
        segment: TranscriptionSegment,
    },
    /// Finish variant.
    Finish(Box<TranscriptionFinishEvent>),
}

impl From<ProgressEvent> for TranscriptionEvent {
    fn from(event: ProgressEvent) -> Self {
        Self::GenerationProgress(event)
    }
}

impl TranscriptionEvent {
    /// From response.
    pub fn from_response(response: TranscriptionResponse) -> Self {
        Self::Finish(Box::new(TranscriptionFinishEvent {
            text: response.text,
            segments: response.segments,
            words: response.words,
            language: response.language,
            duration_seconds: response.duration_seconds,
            usage: response.usage,
            native: response.native,
        }))
    }
}

/// Fold a finished transcription event list into a [`TranscriptionResponse`].
pub(crate) fn collect_transcription_events(
    events: Vec<TranscriptionEvent>,
) -> Result<TranscriptionResponse> {
    let finish = events.into_iter().find_map(|event| match event {
        TranscriptionEvent::Finish(done) => Some(TranscriptionResponse {
            text: done.text,
            segments: done.segments,
            words: done.words,
            language: done.language,
            duration_seconds: done.duration_seconds,
            usage: done.usage,
            native: done.native,
        }),
        _ => None,
    });
    finish.ok_or_else(|| {
        AiError::incomplete_stream("The transcription stream completed without a finish event")
    })
}

/// Stream of [`TranscriptionEvent`] items with convenience `.collect_response()` folding.
pub struct TranscriptionEventStream {
    inner: Pin<Box<dyn Stream<Item = Result<TranscriptionEvent>> + Send>>,
}

impl TranscriptionEventStream {
    /// Create a new `TranscriptionEventStream`.
    pub fn new(stream: impl Stream<Item = Result<TranscriptionEvent>> + Send + 'static) -> Self {
        Self {
            inner: Box::pin(stream),
        }
    }

    /// Pull the next [`TranscriptionEvent`] from this stream without requiring `futures_util::StreamExt`.
    pub async fn next(&mut self) -> Option<Result<TranscriptionEvent>> {
        self.inner.next().await
    }

    /// Set collect response.
    pub async fn collect_response(mut self) -> Result<TranscriptionResponse> {
        let mut events = Vec::new();
        while let Some(item) = self.inner.next().await {
            events.push(item?);
        }
        collect_transcription_events(events)
    }
}

impl Stream for TranscriptionEventStream {
    type Item = Result<TranscriptionEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

/// Execution kind of a transcription protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TranscriptionKind {
    /// Inline variant.
    Inline,
    /// Stream variant.
    Stream,
    /// Queued variant.
    Queued,
}

/// Pure wire protocol implemented by every built-in transcription API (inline, streamed, or queued).
pub(crate) trait TranscriptionProtocol: Send + Sync {
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    fn kind(&self) -> TranscriptionKind;

    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    fn path(&self, request: &TranscriptionRequest, mode: MediaMode) -> String;

    /// Validate common/unsupported fields before any preparation (e.g. upload) or HTTP call.
    fn validate(&self, _request: &TranscriptionRequest, _mode: MediaMode) -> Result<()> {
        Ok(())
    }

    /// Optional pre-submission step for queued routes that must upload inline audio first.
    fn prepare(
        &self,
        request: TranscriptionRequest,
        _sender: &MediaSender,
    ) -> BoxFuture<'_, Result<TranscriptionRequest>> {
        Box::pin(async move { Ok(request) })
    }

    fn encode_request(&self, request: &TranscriptionRequest, mode: MediaMode) -> Result<MediaBody>;

    fn decode_inline(
        &self,
        _request: &TranscriptionRequest,
        _response: ExecutedResponse,
    ) -> BoxFuture<'_, Result<TranscriptionResponse>> {
        Box::pin(async move {
            Err(AiError::unsupported(
                "transcription.generate",
                "Protocol does not implement inline decoding",
            ))
        })
    }

    fn decode_stream(
        &self,
        _request: &TranscriptionRequest,
        _mode: MediaMode,
        _meta: &SentBodyMeta,
        _response: ExecutedResponse,
    ) -> TranscriptionEventStream {
        TranscriptionEventStream::new(futures_util::stream::once(async {
            Err(AiError::unsupported(
                "transcription.stream",
                "Protocol does not implement stream decoding",
            ))
        }))
    }

    fn decode_start(
        &self,
        _request: &TranscriptionRequest,
        _response: ExecutedResponse,
    ) -> BoxFuture<'_, Result<StartedJob>> {
        Box::pin(async move {
            Err(AiError::unsupported(
                "transcription.start",
                "Protocol does not implement queued start",
            ))
        })
    }

    fn status_path(&self, _id: &str) -> Result<String> {
        Err(AiError::unsupported(
            "transcription.status",
            "Protocol is not a queued route",
        ))
    }

    fn decode_status(
        &self,
        _id: &str,
        _response: ExecutedResponse,
    ) -> BoxFuture<'_, Result<JobStatus>> {
        Box::pin(async move {
            Err(AiError::unsupported(
                "transcription.status",
                "Protocol is not a queued route",
            ))
        })
    }

    fn result_path(&self, _id: &str) -> Result<String> {
        Err(AiError::unsupported(
            "transcription.result",
            "Protocol is not a queued route",
        ))
    }

    fn decode_result(
        &self,
        _id: &str,
        _response: ExecutedResponse,
    ) -> BoxFuture<'_, Result<TranscriptionResponse>> {
        Box::pin(async move {
            Err(AiError::unsupported(
                "transcription.result",
                "Protocol is not a queued route",
            ))
        })
    }

    fn cancel_endpoint(&self, _id: &str) -> Option<(&'static str, String)> {
        None
    }
}

/// Transcription client handle obtained via [`Client::transcription`].
#[derive(Clone, Copy)]
pub struct TranscriptionClient<'a> {
    client: &'a Client,
}

define_media_await_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`TranscriptionClient::generate`].
    pub struct TranscriptionGenerateCall<'a>(TranscriptionClient, TranscriptionRequest) -> TranscriptionResponse {
        run = run_generate;
    }
}

define_media_await_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`TranscriptionClient::stream`].
    pub struct TranscriptionStreamCall<'a>(TranscriptionClient, TranscriptionRequest) -> TranscriptionEventStream {
        run = run_stream;
    }
}

define_media_run_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`TranscriptionClient::start`].
    pub struct TranscriptionStartCall<'a>(TranscriptionClient, TranscriptionRequest) -> Job {
        run = run_start;
    }
}

define_media_job_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`TranscriptionClient::status`].
    pub struct TranscriptionStatusCall<'a>(TranscriptionClient) -> JobStatus {
        run = run_status;
    }
}

define_media_job_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`TranscriptionClient::result`].
    pub struct TranscriptionResultCall<'a>(TranscriptionClient) -> TranscriptionResponse {
        run = run_result;
    }
}

define_media_job_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`TranscriptionClient::cancel`].
    pub struct TranscriptionCancelCall<'a>(TranscriptionClient) -> () {
        run = run_cancel;
    }
}

impl<'a> TranscriptionClient<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Transcribe audio and return the completed [`TranscriptionResponse`].
    pub fn generate(&self, request: TranscriptionRequest) -> TranscriptionGenerateCall<'a> {
        TranscriptionGenerateCall {
            client: *self,
            request,
            options: AwaitOptions::default(),
        }
    }

    async fn run_generate(
        &self,
        request: TranscriptionRequest,
        options: AwaitOptions,
    ) -> Result<TranscriptionResponse> {
        self.client.ensure_not_disposed()?;
        let protocol = extract_protocol(&request.model)?;
        match protocol.kind() {
            TranscriptionKind::Inline => {
                let resolved = prepare_request(request, protocol.id())?;
                protocol.validate(&resolved, MediaMode::Generate)?;
                let body = protocol.encode_request(&resolved, MediaMode::Generate)?;
                let path = resolve_path(&resolved, protocol.as_ref(), MediaMode::Generate);
                let executor = self.client.executor()?;
                crate::retry::retry_future(
                    self.client.retry_for(&options.run),
                    crate::retry::RetryKind::Unexecuted,
                    self.client.clock().as_ref(),
                    || async {
                        let response = execute_media_http(
                            executor,
                            &resolved.model,
                            "POST",
                            &path,
                            Some(body.clone()),
                            protocol.fixed_headers(),
                            &resolved.http,
                            resolved.api_key.as_ref(),
                            &options.run,
                        )
                        .await?;
                        protocol.decode_inline(&resolved, response).await
                    },
                )
                .await
            }
            TranscriptionKind::Stream => {
                crate::retry::retry_future(
                    self.client.retry_for(&options.run),
                    crate::retry::RetryKind::Unexecuted,
                    self.client.clock().as_ref(),
                    || async {
                        self.run_stream_protocol(
                            protocol.clone(),
                            request.clone(),
                            MediaMode::Generate,
                            options.run.clone(),
                        )
                        .await?
                        .collect_response()
                        .await
                    },
                )
                .await
            }
            TranscriptionKind::Queued => {
                let model = request.model.clone();
                let http = request.model.http().merge(&request.http);
                let api_key = request.api_key.clone();
                let run = options.run.clone();
                let started = self
                    .submit_queued(protocol.clone(), request, &options.run)
                    .await?;
                let id = started.id.clone();
                let exec = self.client.executor()?.clone();
                let p_status = protocol.clone();
                let m_status = model.clone();
                let h_status = http.clone();
                let k_status = api_key.clone();
                let r_status = run.clone();
                let id_status = id.clone();

                let cancel = queued_cancel_fn(&exec, &protocol, &model, &id, &http, &api_key, &run);

                let p_result = protocol;
                let m_result = model;
                let h_result = http;
                let k_result = api_key;
                let r_result = run;
                let id_result = id;
                let exec_result = exec.clone();
                let clock = self.client.clock().clone();
                let c_status = clock.clone();
                let c_result = clock.clone();

                poll_wait_with_clock(
                    started,
                    options.poll,
                    &clock,
                    move || {
                        let exec = exec.clone();
                        let clock = c_status.clone();
                        let protocol = p_status.clone();
                        let model = m_status.clone();
                        let http = h_status.clone();
                        let api_key = k_status.clone();
                        let run = r_status.clone();
                        let id = id_status.clone();
                        async move {
                            read_queued_status(
                                &exec,
                                &clock,
                                protocol.as_ref(),
                                &model,
                                &id,
                                &http,
                                api_key.as_ref(),
                                &run,
                            )
                            .await
                        }
                    },
                    move || async move {
                        read_queued_result(
                            &exec_result,
                            &c_result,
                            p_result.as_ref(),
                            &m_result,
                            &id_result,
                            &h_result,
                            k_result.as_ref(),
                            &r_result,
                        )
                        .await
                    },
                    cancel,
                )
                .await
            }
        }
    }

    /// Stream transcription text deltas, progress events, and terminal metadata.
    pub fn stream(&self, request: TranscriptionRequest) -> TranscriptionStreamCall<'a> {
        TranscriptionStreamCall {
            client: *self,
            request,
            options: AwaitOptions::default(),
        }
    }

    async fn run_stream(
        &self,
        request: TranscriptionRequest,
        options: AwaitOptions,
    ) -> Result<TranscriptionEventStream> {
        self.client.ensure_not_disposed()?;
        let protocol = extract_protocol(&request.model)?;
        match protocol.kind() {
            TranscriptionKind::Inline => {
                let response = self.run_generate(request, options).await?;
                let event = TranscriptionEvent::from_response(response);
                Ok(TranscriptionEventStream::new(futures_util::stream::iter([
                    Ok(event),
                ])))
            }
            TranscriptionKind::Stream => {
                let client = self.client.clone();
                let run = options.run;
                let retry = self.client.retry_for(&run).clone();
                let stream = crate::retry::retry_stream(
                    &retry,
                    crate::retry::RetryKind::Unexecuted,
                    self.client.clock().clone(),
                    move || {
                        let client = client.clone();
                        let protocol = protocol.clone();
                        let request = request.clone();
                        let run = run.clone();
                        async move {
                            TranscriptionClient::new(&client)
                                .run_stream_protocol(protocol, request, MediaMode::Stream, run)
                                .await
                        }
                    },
                )
                .await?;
                Ok(TranscriptionEventStream::new(stream))
            }
            TranscriptionKind::Queued => {
                let model = request.model.clone();
                let http = request.model.http().merge(&request.http);
                let api_key = request.api_key.clone();
                let run = options.run.clone();
                let started = self
                    .submit_queued(protocol.clone(), request, &options.run)
                    .await?;
                let id = started.id.clone();
                let exec = self.client.executor()?.clone();
                let p_status = protocol.clone();
                let m_status = model.clone();
                let h_status = http.clone();
                let k_status = api_key.clone();
                let r_status = run.clone();
                let id_status = id.clone();

                let cancel = queued_cancel_fn(&exec, &protocol, &model, &id, &http, &api_key, &run);

                let p_result = protocol;
                let m_result = model;
                let h_result = http;
                let k_result = api_key;
                let r_result = run;
                let id_result = id;
                let exec_result = exec.clone();
                let clock = self.client.clock().clone();
                let c_status = clock.clone();
                let c_result = clock.clone();

                let stream = poll_stream_with_clock(
                    started,
                    options.poll,
                    clock,
                    TranscriptionEvent::from,
                    |response| vec![TranscriptionEvent::from_response(response)],
                    move || {
                        let exec = exec.clone();
                        let clock = c_status.clone();
                        let protocol = p_status.clone();
                        let model = m_status.clone();
                        let http = h_status.clone();
                        let api_key = k_status.clone();
                        let run = r_status.clone();
                        let id = id_status.clone();
                        Box::pin(async move {
                            read_queued_status(
                                &exec,
                                &clock,
                                protocol.as_ref(),
                                &model,
                                &id,
                                &http,
                                api_key.as_ref(),
                                &run,
                            )
                            .await
                        })
                    },
                    move || {
                        Box::pin(async move {
                            read_queued_result(
                                &exec_result,
                                &c_result,
                                p_result.as_ref(),
                                &m_result,
                                &id_result,
                                &h_result,
                                k_result.as_ref(),
                                &r_result,
                            )
                            .await
                        })
                    },
                    cancel,
                );
                Ok(TranscriptionEventStream::new(stream))
            }
        }
    }

    /// Submit a queued transcription job and return its [`Job`] handle without polling.
    pub fn start(&self, request: TranscriptionRequest) -> TranscriptionStartCall<'a> {
        TranscriptionStartCall {
            client: *self,
            request,
            options: RunOptions::default(),
        }
    }

    async fn run_start(&self, request: TranscriptionRequest, options: RunOptions) -> Result<Job> {
        self.client.ensure_not_disposed()?;
        let protocol = extract_protocol(&request.model)?;
        if protocol.kind() != TranscriptionKind::Queued {
            return Err(not_queued(&request.model, "start"));
        }
        let started = self.submit_queued(protocol, request, &options).await?;
        Ok(Job { id: started.id })
    }

    /// Read one status snapshot for a queued transcription job ID.
    pub fn status(&self, model: &Model, id: impl Into<String>) -> TranscriptionStatusCall<'a> {
        TranscriptionStatusCall {
            client: *self,
            model: model.clone(),
            id: id.into(),
            options: JobOptions::default(),
        }
    }

    async fn run_status(&self, model: &Model, id: &str, options: JobOptions) -> Result<JobStatus> {
        self.client.ensure_not_disposed()?;
        let protocol = extract_protocol(model)?;
        if protocol.kind() != TranscriptionKind::Queued {
            return Err(not_queued(model, "status"));
        }
        read_queued_status(
            self.client.executor()?,
            self.client.clock(),
            protocol.as_ref(),
            model,
            id,
            model.http(),
            options.api_key.as_ref(),
            &options.run,
        )
        .await
    }

    /// Read the finished result for a queued transcription job ID.
    pub fn result(&self, model: &Model, id: impl Into<String>) -> TranscriptionResultCall<'a> {
        TranscriptionResultCall {
            client: *self,
            model: model.clone(),
            id: id.into(),
            options: JobOptions::default(),
        }
    }

    async fn run_result(
        &self,
        model: &Model,
        id: &str,
        options: JobOptions,
    ) -> Result<TranscriptionResponse> {
        self.client.ensure_not_disposed()?;
        let protocol = extract_protocol(model)?;
        if protocol.kind() != TranscriptionKind::Queued {
            return Err(not_queued(model, "result"));
        }
        read_queued_result(
            self.client.executor()?,
            self.client.clock(),
            protocol.as_ref(),
            model,
            id,
            model.http(),
            options.api_key.as_ref(),
            &options.run,
        )
        .await
    }

    /// Ask the provider to cancel a queued transcription job.
    pub fn cancel(&self, model: &Model, id: impl Into<String>) -> TranscriptionCancelCall<'a> {
        TranscriptionCancelCall {
            client: *self,
            model: model.clone(),
            id: id.into(),
            options: JobOptions::default(),
        }
    }

    async fn run_cancel(&self, model: &Model, id: &str, options: JobOptions) -> Result<()> {
        self.client.ensure_not_disposed()?;
        let protocol = extract_protocol(model)?;
        if protocol.kind() != TranscriptionKind::Queued {
            return Err(not_queued(model, "cancel"));
        }
        let Some((method, path)) = protocol.cancel_endpoint(id) else {
            return Err(AiError::unsupported_for(
                "transcription.cancel",
                model.provider(),
                model.api().name(),
                format!(
                    "{}/{} has no way to cancel a transcription generation",
                    model.provider(),
                    model.api().name()
                ),
            ));
        };
        send_queued_cancel(
            self.client.executor()?,
            protocol.as_ref(),
            model,
            method,
            &path,
            model.http(),
            options.api_key.as_ref(),
            &options.run,
        )
        .await
    }

    async fn run_stream_protocol(
        &self,
        protocol: std::sync::Arc<dyn TranscriptionProtocol>,
        request: TranscriptionRequest,
        mode: MediaMode,
        options: RunOptions,
    ) -> Result<TranscriptionEventStream> {
        let resolved = prepare_request(request, protocol.id())?;
        protocol.validate(&resolved, mode)?;
        let body = protocol.encode_request(&resolved, mode)?;
        let meta = SentBodyMeta::from_body(&body);
        let path = resolve_path(&resolved, protocol.as_ref(), mode);
        let response = execute_media_http(
            self.client.executor()?,
            &resolved.model,
            "POST",
            &path,
            Some(body),
            protocol.fixed_headers(),
            &resolved.http,
            resolved.api_key.as_ref(),
            &options,
        )
        .await?;
        let http_ctx = response.http_context();
        let raw_stream = protocol.decode_stream(&resolved, mode, &meta, response);
        let mapped =
            raw_stream.map(move |item| item.map_err(|err| err.with_http_context(http_ctx.clone())));
        Ok(TranscriptionEventStream::new(mapped))
    }

    async fn submit_queued(
        &self,
        protocol: std::sync::Arc<dyn TranscriptionProtocol>,
        request: TranscriptionRequest,
        options: &RunOptions,
    ) -> Result<StartedJob> {
        let resolved = prepare_request(request, protocol.id())?;
        protocol.validate(&resolved, MediaMode::Generate)?;
        let sender = MediaSender {
            executor: self.client.executor()?.clone(),
            model: resolved.model.clone(),
            http: resolved.http.clone(),
            api_key: resolved.api_key.clone(),
            fixed_headers: protocol
                .fixed_headers()
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            run: options.clone(),
        };
        let prepared = protocol.prepare(resolved, &sender).await?;
        let body = protocol.encode_request(&prepared, MediaMode::Generate)?;
        let path = resolve_path(&prepared, protocol.as_ref(), MediaMode::Generate);
        let executor = self.client.executor()?;
        crate::retry::retry_future(
            self.client.retry_for(options),
            crate::retry::RetryKind::Unexecuted,
            self.client.clock().as_ref(),
            || async {
                let response = execute_media_http(
                    executor,
                    &prepared.model,
                    "POST",
                    &path,
                    Some(body.clone()),
                    protocol.fixed_headers(),
                    &prepared.http,
                    prepared.api_key.as_ref(),
                    options,
                )
                .await?;
                protocol.decode_start(&prepared, response).await
            },
        )
        .await
    }
}

fn extract_protocol(model: &Model) -> Result<std::sync::Arc<dyn TranscriptionProtocol>> {
    match &model.api().implementation {
        ApiImpl::Transcription(protocol) => Ok(protocol.clone()),
        _ => Err(AiError::invalid_request(format!(
            "Model `{}` uses `{:?}` API `{}`, not a transcription API",
            model.id(),
            model.kind(),
            model.api().name()
        ))),
    }
}

fn not_queued(model: &Model, operation: &str) -> AiError {
    AiError::unsupported_for(
        format!("transcription.{operation}"),
        model.provider(),
        model.api().name(),
        format!(
            "{}/{} is not a queued route; use generate or stream",
            model.provider(),
            model.api().name()
        ),
    )
}

fn prepare_request(
    mut request: TranscriptionRequest,
    protocol_id: &str,
) -> Result<TranscriptionRequest> {
    if let Some(opts) = &request.native {
        opts.validate_for(protocol_id)?;
        deep_merge_json(&mut request.native_raw, opts.to_wire_map());
    }
    request.native_raw = merge_native_defaults(&request.model, &request.native_raw);
    request.http = request.model.http().merge(&request.http);
    Ok(request)
}

fn resolve_path(
    request: &TranscriptionRequest,
    protocol: &dyn TranscriptionProtocol,
    mode: MediaMode,
) -> String {
    request
        .model
        .api()
        .overrides
        .path
        .clone()
        .unwrap_or_else(|| protocol.path(request, mode))
}

#[allow(clippy::too_many_arguments)]
async fn send_queued_cancel(
    exec: &crate::transport::RequestExecutor,
    protocol: &dyn TranscriptionProtocol,
    model: &Model,
    method: &str,
    path: &str,
    http: &HttpOptions,
    api_key: Option<&Secret>,
    run: &RunOptions,
) -> Result<()> {
    execute_media_http(
        exec,
        model,
        method,
        path,
        None,
        protocol.fixed_headers(),
        http,
        api_key,
        run,
    )
    .await?;
    Ok(())
}

fn queued_cancel_fn(
    exec: &crate::transport::RequestExecutor,
    protocol: &std::sync::Arc<dyn TranscriptionProtocol>,
    model: &Model,
    id: &str,
    http: &HttpOptions,
    api_key: &Option<Secret>,
    run: &RunOptions,
) -> Option<BoxCancelFn> {
    let (method, path) = protocol.cancel_endpoint(id)?;
    let exec = exec.clone();
    let protocol = protocol.clone();
    let model = model.clone();
    let http = http.clone();
    let api_key = api_key.clone();
    let run = run.clone();
    Some(Box::new(move || {
        Box::pin(async move {
            send_queued_cancel(
                &exec,
                protocol.as_ref(),
                &model,
                method,
                &path,
                &http,
                api_key.as_ref(),
                &run,
            )
            .await
        })
    }))
}

#[allow(clippy::too_many_arguments)]
async fn read_queued_status(
    executor: &crate::transport::RequestExecutor,
    clock: &std::sync::Arc<dyn Clock>,
    protocol: &dyn TranscriptionProtocol,
    model: &Model,
    id: &str,
    http: &HttpOptions,
    api_key: Option<&Secret>,
    run: &RunOptions,
) -> Result<JobStatus> {
    let path = protocol.status_path(id)?;
    let response = retry_read(clock, || {
        execute_media_http(
            executor,
            model,
            "GET",
            &path,
            None,
            protocol.fixed_headers(),
            http,
            api_key,
            run,
        )
    })
    .await?;
    protocol.decode_status(id, response).await
}

#[allow(clippy::too_many_arguments)]
async fn read_queued_result(
    executor: &crate::transport::RequestExecutor,
    clock: &std::sync::Arc<dyn Clock>,
    protocol: &dyn TranscriptionProtocol,
    model: &Model,
    id: &str,
    http: &HttpOptions,
    api_key: Option<&Secret>,
    run: &RunOptions,
) -> Result<TranscriptionResponse> {
    let path = protocol.result_path(id)?;
    let response = retry_read(clock, || {
        execute_media_http(
            executor,
            model,
            "GET",
            &path,
            None,
            protocol.fixed_headers(),
            http,
            api_key,
            run,
        )
    })
    .await?;
    protocol.decode_result(id, response).await
}
