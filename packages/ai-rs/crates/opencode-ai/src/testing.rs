//! Test doubles and request compilation helpers mirroring `@opencode/ai/testing`.
//!
//! - [`TestLlm`]: scripted language and compaction test double with request capture, FIFO queue,
//!   constant or request-dependent fallbacks, arrival waits, and scoped concurrency gates.
//! - [`TestClient`]: partial `Client` stub that serves only the operations a test provides and fails
//!   every other operation with [`AiErrorReason::Unsupported`](crate::AiErrorReason::Unsupported).
//! - [`compile_request`]: compile a language [`TextRequest`] through its route into the exact wire
//!   [`CompiledRequest`] without sending it.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use futures_core::Stream;
use serde_json::Value;
use tokio::sync::{Notify, Semaphore};

use crate::api::CompiledRequest;
use crate::client::Client;
use crate::error::{AiError, Result};
#[cfg(feature = "decision")]
use crate::media::decision::{DecisionRequest, DecisionResponse};
#[cfg(feature = "embedding")]
use crate::media::embedding::{EmbeddingRequest, EmbeddingResponse};
#[cfg(feature = "image")]
use crate::media::image::{ImageEventStream, ImageRequest, ImageResponse};
#[cfg(any(feature = "image", feature = "video", feature = "transcription"))]
use crate::media::job::{Job, JobStatus};
#[cfg(feature = "speech")]
use crate::media::speech::{SpeechEventStream, SpeechRequest, SpeechResponse};
#[cfg(feature = "transcription")]
use crate::media::transcription::{
    TranscriptionEventStream, TranscriptionRequest, TranscriptionResponse,
};
#[cfg(feature = "video")]
use crate::media::video::{VideoEventStream, VideoRequest, VideoResponse};
#[cfg(any(feature = "image", feature = "video", feature = "transcription"))]
use crate::provider::Model;
use crate::schema::events::{
    CompactionCheckpointResponse, CompactionResponse, EventStream, FinishEvent, StreamEvent,
    TextDeltaEvent, TextEndEvent, TextResponse, TextStartEvent, ToolCallEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::options::NativeMetadata;
use crate::schema::request::TextRequest;
use crate::transport::BoxFuture;

/// Compile a language [`TextRequest`] into its exact wire [`CompiledRequest`] without sending it.
///
/// Mirrors `compileRequest` from `@opencode/ai/testing`.
pub fn compile_request(request: &TextRequest) -> Result<CompiledRequest> {
    crate::client::compile_request_standalone(request)
}

// =============================================================================
// TestClient — partial Client stub
// =============================================================================

type StreamFn = Arc<dyn Fn(TextRequest) -> BoxFuture<'static, Result<EventStream>> + Send + Sync>;
type GenerateFn =
    Arc<dyn Fn(TextRequest) -> BoxFuture<'static, Result<TextResponse>> + Send + Sync>;
type CompactFn =
    Arc<dyn Fn(TextRequest) -> BoxFuture<'static, Result<CompactionResponse>> + Send + Sync>;
type CompactCheckpointFn = Arc<
    dyn Fn(TextRequest) -> BoxFuture<'static, Result<CompactionCheckpointResponse>> + Send + Sync,
>;

#[cfg(feature = "image")]
type ImageGenerateFn =
    Arc<dyn Fn(ImageRequest) -> BoxFuture<'static, Result<ImageResponse>> + Send + Sync>;
#[cfg(feature = "image")]
type ImageStreamFn =
    Arc<dyn Fn(ImageRequest) -> BoxFuture<'static, Result<ImageEventStream>> + Send + Sync>;
#[cfg(feature = "image")]
type ImageStartFn = Arc<dyn Fn(ImageRequest) -> BoxFuture<'static, Result<Job>> + Send + Sync>;
#[cfg(feature = "image")]
type ImageStatusFn =
    Arc<dyn Fn(Model, String) -> BoxFuture<'static, Result<JobStatus>> + Send + Sync>;
#[cfg(feature = "image")]
type ImageResultFn =
    Arc<dyn Fn(Model, String) -> BoxFuture<'static, Result<ImageResponse>> + Send + Sync>;
#[cfg(feature = "image")]
type ImageCancelFn = Arc<dyn Fn(Model, String) -> BoxFuture<'static, Result<()>> + Send + Sync>;

#[cfg(feature = "video")]
type VideoGenerateFn =
    Arc<dyn Fn(VideoRequest) -> BoxFuture<'static, Result<VideoResponse>> + Send + Sync>;
#[cfg(feature = "video")]
type VideoStreamFn =
    Arc<dyn Fn(VideoRequest) -> BoxFuture<'static, Result<VideoEventStream>> + Send + Sync>;
#[cfg(feature = "video")]
type VideoStartFn = Arc<dyn Fn(VideoRequest) -> BoxFuture<'static, Result<Job>> + Send + Sync>;
#[cfg(feature = "video")]
type VideoStatusFn =
    Arc<dyn Fn(Model, String) -> BoxFuture<'static, Result<JobStatus>> + Send + Sync>;
#[cfg(feature = "video")]
type VideoResultFn =
    Arc<dyn Fn(Model, String) -> BoxFuture<'static, Result<VideoResponse>> + Send + Sync>;
#[cfg(feature = "video")]
type VideoCancelFn = Arc<dyn Fn(Model, String) -> BoxFuture<'static, Result<()>> + Send + Sync>;

#[cfg(feature = "speech")]
type SpeechGenerateFn =
    Arc<dyn Fn(SpeechRequest) -> BoxFuture<'static, Result<SpeechResponse>> + Send + Sync>;
#[cfg(feature = "speech")]
type SpeechStreamFn =
    Arc<dyn Fn(SpeechRequest) -> BoxFuture<'static, Result<SpeechEventStream>> + Send + Sync>;

#[cfg(feature = "transcription")]
type TranscriptionGenerateFn = Arc<
    dyn Fn(TranscriptionRequest) -> BoxFuture<'static, Result<TranscriptionResponse>> + Send + Sync,
>;
#[cfg(feature = "transcription")]
type TranscriptionStreamFn = Arc<
    dyn Fn(TranscriptionRequest) -> BoxFuture<'static, Result<TranscriptionEventStream>>
        + Send
        + Sync,
>;
#[cfg(feature = "transcription")]
type TranscriptionStartFn =
    Arc<dyn Fn(TranscriptionRequest) -> BoxFuture<'static, Result<Job>> + Send + Sync>;
#[cfg(feature = "transcription")]
type TranscriptionStatusFn =
    Arc<dyn Fn(Model, String) -> BoxFuture<'static, Result<JobStatus>> + Send + Sync>;
#[cfg(feature = "transcription")]
type TranscriptionResultFn =
    Arc<dyn Fn(Model, String) -> BoxFuture<'static, Result<TranscriptionResponse>> + Send + Sync>;
#[cfg(feature = "transcription")]
type TranscriptionCancelFn =
    Arc<dyn Fn(Model, String) -> BoxFuture<'static, Result<()>> + Send + Sync>;

#[cfg(feature = "embedding")]
type EmbeddingGenerateFn =
    Arc<dyn Fn(EmbeddingRequest) -> BoxFuture<'static, Result<EmbeddingResponse>> + Send + Sync>;
#[cfg(feature = "decision")]
type DecisionGenerateFn =
    Arc<dyn Fn(DecisionRequest) -> BoxFuture<'static, Result<DecisionResponse>> + Send + Sync>;

/// Stub handlers for image operations in [`TestClient`].
#[cfg(feature = "image")]
#[derive(Clone, Default)]
pub struct TestImageOps {
    pub(crate) generate: Option<ImageGenerateFn>,
    pub(crate) stream: Option<ImageStreamFn>,
    pub(crate) start: Option<ImageStartFn>,
    pub(crate) status: Option<ImageStatusFn>,
    pub(crate) result: Option<ImageResultFn>,
    pub(crate) cancel: Option<ImageCancelFn>,
}

#[cfg(feature = "image")]
impl TestImageOps {
    /// Create an empty image stub group (all operations fail as not implemented).
    pub fn new() -> Self {
        Self::default()
    }

    /// Stub `image.generate`.
    pub fn generate<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(ImageRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ImageResponse>> + Send + 'static,
    {
        self.generate = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `image.stream`.
    pub fn stream<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(ImageRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ImageEventStream>> + Send + 'static,
    {
        self.stream = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `image.start`.
    pub fn start<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(ImageRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Job>> + Send + 'static,
    {
        self.start = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `image.status`.
    pub fn status<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Model, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<JobStatus>> + Send + 'static,
    {
        self.status = Some(Arc::new(move |model, id| Box::pin(f(model, id))));
        self
    }

    /// Stub `image.result`.
    pub fn result<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Model, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ImageResponse>> + Send + 'static,
    {
        self.result = Some(Arc::new(move |model, id| Box::pin(f(model, id))));
        self
    }

    /// Stub `image.cancel`.
    pub fn cancel<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Model, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.cancel = Some(Arc::new(move |model, id| Box::pin(f(model, id))));
        self
    }
}

/// Stub handlers for video operations in [`TestClient`].
#[cfg(feature = "video")]
#[derive(Clone, Default)]
pub struct TestVideoOps {
    pub(crate) generate: Option<VideoGenerateFn>,
    pub(crate) stream: Option<VideoStreamFn>,
    pub(crate) start: Option<VideoStartFn>,
    pub(crate) status: Option<VideoStatusFn>,
    pub(crate) result: Option<VideoResultFn>,
    pub(crate) cancel: Option<VideoCancelFn>,
}

#[cfg(feature = "video")]
impl TestVideoOps {
    /// Create an empty video stub group (all operations fail as not implemented).
    pub fn new() -> Self {
        Self::default()
    }

    /// Stub `video.generate`.
    pub fn generate<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(VideoRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<VideoResponse>> + Send + 'static,
    {
        self.generate = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `video.stream`.
    pub fn stream<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(VideoRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<VideoEventStream>> + Send + 'static,
    {
        self.stream = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `video.start`.
    pub fn start<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(VideoRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Job>> + Send + 'static,
    {
        self.start = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `video.status`.
    pub fn status<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Model, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<JobStatus>> + Send + 'static,
    {
        self.status = Some(Arc::new(move |model, id| Box::pin(f(model, id))));
        self
    }

    /// Stub `video.result`.
    pub fn result<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Model, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<VideoResponse>> + Send + 'static,
    {
        self.result = Some(Arc::new(move |model, id| Box::pin(f(model, id))));
        self
    }

    /// Stub `video.cancel`.
    pub fn cancel<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Model, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.cancel = Some(Arc::new(move |model, id| Box::pin(f(model, id))));
        self
    }
}

/// Stub handlers for speech operations in [`TestClient`].
#[cfg(feature = "speech")]
#[derive(Clone, Default)]
pub struct TestSpeechOps {
    pub(crate) generate: Option<SpeechGenerateFn>,
    pub(crate) stream: Option<SpeechStreamFn>,
}

#[cfg(feature = "speech")]
impl TestSpeechOps {
    /// Create an empty speech stub group (all operations fail as not implemented).
    pub fn new() -> Self {
        Self::default()
    }

    /// Stub `speech.generate`.
    pub fn generate<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(SpeechRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<SpeechResponse>> + Send + 'static,
    {
        self.generate = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `speech.stream`.
    pub fn stream<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(SpeechRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<SpeechEventStream>> + Send + 'static,
    {
        self.stream = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }
}

/// Stub handlers for transcription operations in [`TestClient`].
#[cfg(feature = "transcription")]
#[derive(Clone, Default)]
pub struct TestTranscriptionOps {
    pub(crate) generate: Option<TranscriptionGenerateFn>,
    pub(crate) stream: Option<TranscriptionStreamFn>,
    pub(crate) start: Option<TranscriptionStartFn>,
    pub(crate) status: Option<TranscriptionStatusFn>,
    pub(crate) result: Option<TranscriptionResultFn>,
    pub(crate) cancel: Option<TranscriptionCancelFn>,
}

#[cfg(feature = "transcription")]
impl TestTranscriptionOps {
    /// Create an empty transcription stub group (all operations fail as not implemented).
    pub fn new() -> Self {
        Self::default()
    }

    /// Stub `transcription.generate`.
    pub fn generate<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(TranscriptionRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<TranscriptionResponse>> + Send + 'static,
    {
        self.generate = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `transcription.stream`.
    pub fn stream<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(TranscriptionRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<TranscriptionEventStream>> + Send + 'static,
    {
        self.stream = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `transcription.start`.
    pub fn start<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(TranscriptionRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Job>> + Send + 'static,
    {
        self.start = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `transcription.status`.
    pub fn status<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Model, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<JobStatus>> + Send + 'static,
    {
        self.status = Some(Arc::new(move |model, id| Box::pin(f(model, id))));
        self
    }

    /// Stub `transcription.result`.
    pub fn result<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Model, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<TranscriptionResponse>> + Send + 'static,
    {
        self.result = Some(Arc::new(move |model, id| Box::pin(f(model, id))));
        self
    }

    /// Stub `transcription.cancel`.
    pub fn cancel<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Model, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.cancel = Some(Arc::new(move |model, id| Box::pin(f(model, id))));
        self
    }
}

#[derive(Default)]
pub(crate) struct TestBackend {
    pub(crate) stream: Option<StreamFn>,
    pub(crate) generate: Option<GenerateFn>,
    pub(crate) compact: Option<CompactFn>,
    pub(crate) compact_checkpoint: Option<CompactCheckpointFn>,
    #[cfg(feature = "image")]
    pub(crate) image: TestImageOps,
    #[cfg(feature = "video")]
    pub(crate) video: TestVideoOps,
    #[cfg(feature = "speech")]
    pub(crate) speech: TestSpeechOps,
    #[cfg(feature = "transcription")]
    pub(crate) transcription: TestTranscriptionOps,
    #[cfg(feature = "embedding")]
    pub(crate) embedding: Option<EmbeddingGenerateFn>,
    #[cfg(feature = "decision")]
    pub(crate) decision: Option<DecisionGenerateFn>,
}

impl TestBackend {
    pub(crate) fn not_implemented(operation: &str) -> AiError {
        AiError::unsupported(
            operation,
            format!("AI.{operation} is not implemented in this test"),
        )
    }
}

/// Entrypoint for building a partial test [`Client`] stub, mirroring `TestClient` in `@opencode/ai/testing`.
pub struct TestClient;

impl TestClient {
    /// Start configuring a partial [`Client`] stub.
    ///
    /// Stubbing [`TestClientBuilder::stream`] automatically backs [`Client::generate`],
    /// [`Client::text`], and [`Client::agent_loop`] too. Any unstubbed operation fails with
    /// [`AiErrorReason::Unsupported`](crate::AiErrorReason::Unsupported).
    pub fn builder() -> TestClientBuilder {
        TestClientBuilder::default()
    }
}

/// Hand-written builder for a [`TestClient`]-backed [`Client`].
#[derive(Default)]
pub struct TestClientBuilder {
    backend: TestBackend,
}

impl TestClientBuilder {
    /// Stub `stream` (automatically backs `generate`, `text`, and `agent_loop` unless `generate` is also set).
    pub fn stream<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(TextRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<EventStream>> + Send + 'static,
    {
        self.backend.stream = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `generate` explicitly (overrides the default fold over `stream`).
    pub fn generate<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(TextRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<TextResponse>> + Send + 'static,
    {
        self.backend.generate = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub explicit endpoint compaction (`Client::compact`).
    pub fn compact<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(TextRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<CompactionResponse>> + Send + 'static,
    {
        self.backend.compact = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub trigger checkpoint compaction (`Client::compact_checkpoint`).
    pub fn compact_checkpoint<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(TextRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<CompactionCheckpointResponse>> + Send + 'static,
    {
        self.backend.compact_checkpoint = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Attach image operation stubs.
    #[cfg(feature = "image")]
    pub fn image(mut self, ops: TestImageOps) -> Self {
        self.backend.image = ops;
        self
    }

    /// Attach video operation stubs.
    #[cfg(feature = "video")]
    pub fn video(mut self, ops: TestVideoOps) -> Self {
        self.backend.video = ops;
        self
    }

    /// Attach speech operation stubs.
    #[cfg(feature = "speech")]
    pub fn speech(mut self, ops: TestSpeechOps) -> Self {
        self.backend.speech = ops;
        self
    }

    /// Attach transcription operation stubs.
    #[cfg(feature = "transcription")]
    pub fn transcription(mut self, ops: TestTranscriptionOps) -> Self {
        self.backend.transcription = ops;
        self
    }

    /// Stub `embed` (`embedding.generate`).
    #[cfg(feature = "embedding")]
    pub fn embedding<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(EmbeddingRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<EmbeddingResponse>> + Send + 'static,
    {
        self.backend.embedding = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Stub `decide` (`decision.generate`).
    #[cfg(feature = "decision")]
    pub fn decision<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(DecisionRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<DecisionResponse>> + Send + 'static,
    {
        self.backend.decision = Some(Arc::new(move |req| Box::pin(f(req))));
        self
    }

    /// Build a [`Client`] backed by the configured stubs.
    pub fn build(self) -> Client {
        Client::from_test_backend(Arc::new(self.backend))
    }
}

// =============================================================================
// TestLlm — scripted language & compaction test double
// =============================================================================

/// Scripted reply queued on or served by a [`TestLlm`].
pub enum TestResponse {
    /// A fixed list of [`StreamEvent`]s (reusable across repeated fallback calls).
    Events(Vec<StreamEvent>),
    /// Emit `events`, then fail the stream with `error`.
    FailAfter {
        /// Events emitted before failing.
        events: Vec<StreamEvent>,
        /// Terminal stream failure.
        error: AiError,
    },
    /// Emit `events`, then pend forever (for testing timeouts and cancellation).
    HangAfter(Vec<StreamEvent>),
    /// A one-shot custom [`EventStream`].
    Stream(Arc<Mutex<Option<EventStream>>>),
    /// A repeatable factory producing an [`EventStream`] per call.
    StreamFn(Arc<dyn Fn() -> EventStream + Send + Sync>),
    /// An explicit compaction replacement response.
    Compaction(CompactionResponse),
    /// A trigger compaction checkpoint response.
    CompactionCheckpoint(CompactionCheckpointResponse),
}

impl TestResponse {
    /// Wrap a one-shot [`EventStream`] as a scripted response.
    pub fn from_stream(stream: EventStream) -> Self {
        Self::Stream(Arc::new(Mutex::new(Some(stream))))
    }

    /// Wrap a repeatable stream factory as a scripted response (usable in [`TestLlm::always`]).
    pub fn stream_fn(f: impl Fn() -> EventStream + Send + Sync + 'static) -> Self {
        Self::StreamFn(Arc::new(f))
    }

    fn clone_repeatable(&self) -> Self {
        match self {
            Self::Events(events) => Self::Events(events.clone()),
            Self::FailAfter { events, error } => Self::FailAfter {
                events: events.clone(),
                error: clone_ai_error(error),
            },
            Self::HangAfter(events) => Self::HangAfter(events.clone()),
            Self::Stream(slot) => Self::Stream(slot.clone()),
            Self::StreamFn(f) => Self::StreamFn(f.clone()),
            Self::Compaction(resp) => Self::Compaction(resp.clone()),
            Self::CompactionCheckpoint(resp) => Self::CompactionCheckpoint(resp.clone()),
        }
    }

    fn into_event_stream(self) -> Result<EventStream> {
        match self {
            Self::Events(events) => Ok(EventStream::new(Box::pin(futures_util::stream::iter(
                events.into_iter().map(Ok),
            )))),
            Self::FailAfter { events, error } => {
                let mut items: Vec<Result<StreamEvent>> = events.into_iter().map(Ok).collect();
                items.push(Err(error));
                Ok(EventStream::new(Box::pin(futures_util::stream::iter(items))))
            }
            Self::HangAfter(events) => Ok(EventStream::new(Box::pin(HangAfterStream {
                events: VecDeque::from(events),
            }))),
            Self::Stream(slot) => slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .ok_or_else(|| {
                    AiError::invalid_request(
                        "TestLlm one-shot EventStream response was already consumed; use TestResponse::stream_fn for repeatable fallbacks",
                    )
                }),
            Self::StreamFn(f) => Ok(f()),
            Self::Compaction(_) | Self::CompactionCheckpoint(_) => Err(AiError::invalid_request(
                "TestLlm generation requires an event response",
            )),
        }
    }

    fn into_compaction(self) -> Result<CompactionResponse> {
        match self {
            Self::Compaction(resp) => Ok(resp),
            _ => Err(AiError::invalid_request(
                "TestLlm compaction requires a CompactionResponse",
            )),
        }
    }

    fn into_compaction_checkpoint(self) -> Result<CompactionCheckpointResponse> {
        match self {
            Self::CompactionCheckpoint(resp) => Ok(resp),
            _ => Err(AiError::invalid_request(
                "TestLlm trigger compaction requires a CompactionCheckpointResponse",
            )),
        }
    }
}

impl From<Vec<StreamEvent>> for TestResponse {
    fn from(events: Vec<StreamEvent>) -> Self {
        Self::Events(events)
    }
}

impl From<EventStream> for TestResponse {
    fn from(stream: EventStream) -> Self {
        Self::from_stream(stream)
    }
}

impl From<CompactionResponse> for TestResponse {
    fn from(response: CompactionResponse) -> Self {
        Self::Compaction(response)
    }
}

impl From<CompactionCheckpointResponse> for TestResponse {
    fn from(response: CompactionCheckpointResponse) -> Self {
        Self::CompactionCheckpoint(response)
    }
}

struct HangAfterStream {
    events: VecDeque<StreamEvent>,
}

impl Stream for HangAfterStream {
    type Item = Result<StreamEvent>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.events.pop_front() {
            Some(ev) => Poll::Ready(Some(Ok(ev))),
            None => Poll::Pending,
        }
    }
}

fn clone_ai_error(err: &AiError) -> AiError {
    AiError::new(err.reason().clone(), err.message())
        .with_body(err.body().map(str::to_owned))
        .with_http(err.http().cloned())
        .with_code(err.code().map(str::to_owned))
        .with_partial(err.partial().cloned())
}
type TransformRequestFn = Arc<dyn Fn(TextRequest) -> TextRequest + Send + Sync>;
type ResponderFn = Arc<dyn Fn(&TextRequest) -> TestResponse + Send + Sync>;

/// Fluent builder returned by [`TestLlm::builder`].
#[derive(Default)]
pub struct TestLlmBuilder {
    options: TestLlmOptions,
}

impl TestLlmBuilder {
    /// Set a fallback response returned whenever the response queue is empty.
    pub fn fallback(mut self, response: TestResponse) -> Self {
        self.options = self.options.fallback(response);
        self
    }

    /// Register a request transform invoked before recording or serving each request.
    pub fn transform_request(
        mut self,
        transform: impl Fn(TextRequest) -> TextRequest + Send + Sync + 'static,
    ) -> Self {
        self.options = self.options.transform_request(transform);
        self
    }

    /// Build the configured [`TestLlm`].
    pub fn build(self) -> TestLlm {
        TestLlm::with_options(self.options)
    }
}

/// Options for configuring a [`TestLlm`].
#[derive(Default)]
pub struct TestLlmOptions {
    transform_request: Option<TransformRequestFn>,
    fallback: Option<TestResponse>,
}

impl TestLlmOptions {
    /// Create default options (no request transform and no fallback).
    pub fn new() -> Self {
        Self::default()
    }

    /// Transform requests recorded by [`TestLlm::requests`] without altering the request passed to
    /// a [`TestLlm::serve`] responder.
    pub fn transform_request(
        mut self,
        f: impl Fn(TextRequest) -> TextRequest + Send + Sync + 'static,
    ) -> Self {
        self.transform_request = Some(Arc::new(f));
        self
    }

    /// Response served after the one-shot queue is exhausted.
    pub fn fallback(mut self, response: impl Into<TestResponse>) -> Self {
        self.fallback = Some(response.into());
        self
    }
}

struct GateInner {
    started: Semaphore,
    released: AtomicBool,
    release_notify: Notify,
}

impl GateInner {
    fn new() -> Self {
        Self {
            started: Semaphore::new(0),
            released: AtomicBool::new(false),
            release_notify: Notify::new(),
        }
    }

    fn signal_started(&self) {
        self.started.add_permits(1);
    }

    fn open(&self) {
        if !self.released.swap(true, Ordering::SeqCst) {
            self.release_notify.notify_waiters();
        }
    }

    async fn wait_released(&self) {
        loop {
            let notified = self.release_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.released.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }
}

/// Scoped concurrency gate obtained from [`TestLlm::gate`].
///
/// Requests arriving while this gate is active signal [`TestGate::started`] and park until
/// [`TestGate::release`] is called or the gate is dropped.
pub struct TestGate {
    llm: Arc<TestLlmInner>,
    gate: Arc<GateInner>,
}

impl TestGate {
    /// Wait until one request arrives at this gate.
    pub async fn started(&self) {
        if let Ok(permit) = self.gate.started.acquire().await {
            permit.forget();
        }
    }

    /// Release all requests parked on this gate and deactivate it if it is still the active gate.
    pub fn release(&self) {
        {
            let mut state = self
                .llm
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if state
                .active_gate
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &self.gate))
            {
                state.active_gate = None;
            }
        }
        self.gate.open();
    }
}

impl Drop for TestGate {
    fn drop(&mut self) {
        self.release();
    }
}

struct TestLlmState {
    requests: Vec<TextRequest>,
    responses: VecDeque<TestResponse>,
    fallback: Option<ResponderFn>,
    active_gate: Option<Arc<GateInner>>,
}

struct TestLlmInner {
    transform_request: Option<TransformRequestFn>,
    state: Mutex<TestLlmState>,
    arrived: Notify,
}

impl TestLlmInner {
    async fn take(&self, request: TextRequest) -> Result<TestResponse> {
        let (count, queued, fallback, gate) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let observed = match &self.transform_request {
                Some(transform) => transform(request.clone()),
                None => request.clone(),
            };
            state.requests.push(observed);
            let count = state.requests.len();
            let queued = state.responses.pop_front();
            let fallback = if queued.is_none() {
                state.fallback.clone()
            } else {
                None
            };
            let gate = state.active_gate.clone();
            (count, queued, fallback, gate)
        };

        let response = match (queued, fallback) {
            (Some(resp), _) => Ok(resp),
            (None, Some(responder)) => Ok(responder(&request)),
            (None, None) => Err(AiError::invalid_request(format!(
                "TestLlm has no response for request {count}"
            ))),
        };

        // Notify arrival waiters after assigning the reply so waiters observe deterministic order.
        self.arrived.notify_waiters();

        let response = response?;
        if let Some(gate) = gate {
            gate.signal_started();
            gate.wait_released().await;
        }
        Ok(response)
    }
}

/// Scripted language and compaction test double mirroring `TestLlm` in `@opencode/ai/testing`.
///
/// Obtain a [`Client`] backed by this double via [`TestLlm::client`] and pass it to code under
/// test; queue responses with [`TestLlm::push`], [`TestLlm::always`], or [`TestLlm::serve`],
/// and inspect observed calls with [`TestLlm::requests`] and [`TestLlm::wait`].
#[derive(Clone)]
pub struct TestLlm {
    inner: Arc<TestLlmInner>,
}

impl Default for TestLlm {
    fn default() -> Self {
        Self::new()
    }
}

impl TestLlm {
    /// Create a new [`TestLlm`] with an empty queue and no fallback.
    pub fn new() -> Self {
        Self::with_options(TestLlmOptions::default())
    }

    /// Start building a [`TestLlm`] with optional fallback responder or request transform.
    pub fn builder() -> TestLlmBuilder {
        TestLlmBuilder::default()
    }

    /// Create a new [`TestLlm`] with custom [`TestLlmOptions`].
    pub fn with_options(options: TestLlmOptions) -> Self {
        let fallback: Option<ResponderFn> = options.fallback.map(|resp| {
            let shared = Arc::new(resp);
            Arc::new(move |_: &TextRequest| shared.clone_repeatable()) as ResponderFn
        });
        Self {
            inner: Arc::new(TestLlmInner {
                transform_request: options.transform_request,
                state: Mutex::new(TestLlmState {
                    requests: Vec::new(),
                    responses: VecDeque::new(),
                    fallback,
                    active_gate: None,
                }),
                arrived: Notify::new(),
            }),
        }
    }

    /// Build a [`Client`] wired to this [`TestLlm`] (text and compaction operations; media
    /// groups fail as not implemented).
    pub fn client(&self) -> Client {
        let inner_stream = self.inner.clone();
        let inner_compact = self.inner.clone();
        let inner_checkpoint = self.inner.clone();
        TestClient::builder()
            .stream(move |request| {
                let inner = inner_stream.clone();
                async move { inner.take(request).await?.into_event_stream() }
            })
            .compact(move |request| {
                let inner = inner_compact.clone();
                async move { inner.take(request).await?.into_compaction() }
            })
            .compact_checkpoint(move |request| {
                let inner = inner_checkpoint.clone();
                async move { inner.take(request).await?.into_compaction_checkpoint() }
            })
            .build()
    }

    /// Return a snapshot of all requests observed so far.
    pub fn requests(&self) -> Vec<TextRequest> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .requests
            .clone()
    }

    /// Queue one one-shot response at the back of the FIFO queue.
    pub fn push(&self, response: impl Into<TestResponse>) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .responses
            .push_back(response.into());
    }

    /// Queue multiple one-shot responses in order.
    pub fn push_many(&self, responses: impl IntoIterator<Item = TestResponse>) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .responses
            .extend(responses);
    }

    /// Replace the fallback response without modifying queued one-shot responses.
    pub fn always(&self, response: impl Into<TestResponse>) {
        let shared = Arc::new(response.into());
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fallback = Some(Arc::new(move |_: &TextRequest| shared.clone_repeatable()));
    }

    /// Replace the fallback with a request-dependent responder invoked after the queue empties.
    pub fn serve(&self, responder: impl Fn(&TextRequest) -> TestResponse + Send + Sync + 'static) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fallback = Some(Arc::new(responder));
    }

    /// Wait until at least `count` requests have arrived (waits for arrivals, not completion).
    pub async fn wait(&self, count: usize) {
        loop {
            let notified = self.inner.arrived.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let current = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .requests
                .len();
            if current >= count {
                return;
            }
            notified.await;
        }
    }

    /// Install a scoped concurrency gate; dropping the returned [`TestGate`] releases parked requests.
    pub fn gate(&self) -> TestGate {
        let gate = Arc::new(GateInner::new());
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active_gate = Some(gate.clone());
        TestGate {
            llm: self.inner.clone(),
            gate,
        }
    }

    /// Stream events directly through this [`TestLlm`].
    pub async fn stream(&self, request: TextRequest) -> Result<EventStream> {
        self.client().stream(request).await
    }

    /// Generate a folded [`TextResponse`] directly through this [`TestLlm`].
    pub async fn generate(&self, request: TextRequest) -> Result<TextResponse> {
        self.client().generate(request).await
    }

    /// Run explicit endpoint compaction directly through this [`TestLlm`].
    pub async fn compact(&self, request: TextRequest) -> Result<CompactionResponse> {
        self.client().compact(request).await
    }

    /// Run trigger checkpoint compaction directly through this [`TestLlm`].
    pub async fn compact_checkpoint(
        &self,
        request: TextRequest,
    ) -> Result<CompactionCheckpointResponse> {
        self.client().compact_checkpoint(request).await
    }

    // -------------------------------------------------------------------------
    // Fixture constructors (mirroring TestLlm.* in packages/ai/src/testing.ts)
    // -------------------------------------------------------------------------

    /// Build a scripted event list ending with a terminal [`StreamEvent::Finish`].
    pub fn complete(
        finish: FinishDetails,
        usage: Option<Usage>,
        native: Option<NativeMetadata>,
        events: impl IntoIterator<Item = StreamEvent>,
    ) -> TestResponse {
        let mut out: Vec<StreamEvent> = events.into_iter().collect();
        out.push(StreamEvent::Finish(FinishEvent {
            finish,
            usage,
            message: None,
            native,
        }));
        TestResponse::Events(out)
    }

    /// Build a scripted event list finishing with [`FinishReason::Stop`].
    pub fn stop(events: impl IntoIterator<Item = StreamEvent>) -> TestResponse {
        Self::complete(FinishDetails::new(FinishReason::Stop), None, None, events)
    }

    /// Build a scripted event list finishing with [`FinishReason::ToolCalls`].
    pub fn tool_calls(events: impl IntoIterator<Item = StreamEvent>) -> TestResponse {
        Self::complete(
            FinishDetails::new(FinishReason::ToolCalls),
            None,
            None,
            events,
        )
    }

    /// Build a scripted text reply (`text-start`, `text-delta`, `text-end`, `finish: stop`)
    /// with default block ID `"t1"`.
    pub fn text(value: impl Into<String>) -> TestResponse {
        Self::text_with_id(value, "t1")
    }

    /// Build a scripted text reply with an explicit text block ID.
    pub fn text_with_id(value: impl Into<String>, id: impl Into<String>) -> TestResponse {
        Self::stop(text_events(value.into(), id.into()))
    }

    /// Build a scripted text reply carrying `input_tokens` (and `non_cached_input_tokens`) usage.
    pub fn text_with_usage(
        value: impl Into<String>,
        id: impl Into<String>,
        input_tokens: u64,
    ) -> TestResponse {
        let usage = Usage {
            input_tokens: Some(input_tokens),
            non_cached_input_tokens: Some(input_tokens),
            ..Usage::default()
        };
        Self::complete(
            FinishDetails::new(FinishReason::Stop),
            Some(usage),
            None,
            text_events(value.into(), id.into()),
        )
    }

    /// Build a scripted single tool call reply finishing with [`FinishReason::ToolCalls`].
    pub fn tool_call(id: impl Into<String>, name: impl Into<String>, input: Value) -> TestResponse {
        Self::tool_calls([StreamEvent::ToolCall(ToolCallEvent {
            id: id.into(),
            name: name.into(),
            namespace: None,
            input,
            provider_executed: None,
            native: None,
        })])
    }

    /// Build a scripted response that emits `events` and then fails with `error`.
    pub fn fail_after(
        error: AiError,
        events: impl IntoIterator<Item = StreamEvent>,
    ) -> TestResponse {
        TestResponse::FailAfter {
            events: events.into_iter().collect(),
            error,
        }
    }

    /// Build a scripted response that emits `events` and then pends indefinitely.
    pub fn hang_after(events: impl IntoIterator<Item = StreamEvent>) -> TestResponse {
        TestResponse::HangAfter(events.into_iter().collect())
    }
}

fn text_events(value: String, id: String) -> [StreamEvent; 3] {
    [
        StreamEvent::TextStart(TextStartEvent {
            id: id.clone(),
            native: None,
        }),
        StreamEvent::TextDelta(TextDeltaEvent {
            id: id.clone(),
            text: value,
            native: None,
        }),
        StreamEvent::TextEnd(TextEndEvent {
            id,
            text: None,
            native: None,
        }),
    ]
}
