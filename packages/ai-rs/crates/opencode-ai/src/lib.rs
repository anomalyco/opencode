//! `opencode-ai` — Schema-first multi-provider AI SDK for Rust (Rust port of `@opencode/ai`).
//!
//! # Core guarantees
//! - **Plain data:** `Message`, content parts, `StreamEvent`, `Usage`, `FinishDetails`, and `Model`
//!   are plain serializable values.
//! - **Models come only from providers:** build models via `provider.model(id)` or
//!   `provider.model_with(id, definition)`.
//! - **One error type:** every failure is an [`AiError`] with a typed [`AiErrorReason`],
//!   [`AiError::is_retryable`], [`AiError::retry_after_ms`], and optional [`AiError::partial`].
//! - **Open by default:** unknown `native` keys pass through unchanged on every API.

pub mod api;
pub(crate) mod async_tools;
pub mod auth;
pub(crate) mod catalog;
pub mod classify;
pub mod client;
pub mod error;
#[cfg(feature = "experimental")]
pub mod experimental;
pub mod generation;
pub mod loop_runner;
pub mod media;
pub(crate) mod partial_json;
pub mod protocols;
pub mod provider;
pub mod providers;
pub mod response;
pub mod schema;
pub mod secret;
pub mod tool;
pub mod transport;

#[cfg(test)]
mod tools_unit_tests;

/// Public API constructors (`apis::chat_completions()`, `apis::messages()`, `apis::responses()`, `apis::converse()`, `apis::gemini()`, `apis::openai_images()`, ...).
pub mod apis {
    #[cfg(feature = "image")]
    pub use crate::protocols::alibaba_images::api as alibaba_images;
    #[cfg(any(
        feature = "alibaba",
        feature = "amazon-bedrock",
        feature = "anthropic",
        feature = "anthropic-compatible",
        feature = "azure",
        feature = "cloudflare-ai-gateway",
        feature = "google-vertex",
        feature = "meta",
        feature = "minimax",
        feature = "moonshot",
        feature = "opencode",
        feature = "vercel-ai-gateway",
        feature = "zai-coding-plan"
    ))]
    pub use crate::protocols::anthropic_messages::api as messages;
    #[cfg(feature = "transcription")]
    pub use crate::protocols::assemblyai_transcription::api as assemblyai_transcription;
    #[cfg(feature = "amazon-bedrock")]
    pub use crate::protocols::bedrock_converse::api as converse;
    #[cfg(feature = "speech")]
    pub use crate::protocols::cartesia_speech::api as cartesia_speech;
    #[cfg(feature = "image")]
    pub use crate::protocols::cloudflare_workers_ai_images::api as cloudflare_workers_ai_images;
    #[cfg(feature = "cohere")]
    pub use crate::protocols::cohere_chat::api as cohere_chat;
    #[cfg(feature = "speech")]
    pub use crate::protocols::deepgram_speech::api as deepgram_speech;
    #[cfg(feature = "transcription")]
    pub use crate::protocols::deepgram_transcription::api as deepgram_transcription;
    #[cfg(feature = "speech")]
    pub use crate::protocols::elevenlabs_speech::api as elevenlabs_speech;
    #[cfg(feature = "transcription")]
    pub use crate::protocols::elevenlabs_transcription::api as elevenlabs_transcription;
    #[cfg(feature = "google")]
    pub use crate::protocols::gemini::api as gemini;
    #[cfg(feature = "image")]
    pub use crate::protocols::google_images::api as google_images;
    #[cfg(feature = "google")]
    pub use crate::protocols::google_interactions::api as google_interactions;
    #[cfg(feature = "image")]
    pub use crate::protocols::google_interactions_images::api as google_interactions_images;
    #[cfg(feature = "video")]
    pub use crate::protocols::google_interactions_video::api as google_interactions_video;
    #[cfg(feature = "speech")]
    pub use crate::protocols::google_speech::api as google_speech;
    #[cfg(feature = "transcription")]
    pub use crate::protocols::google_transcription::api as google_transcription;
    #[cfg(feature = "image")]
    pub use crate::protocols::meta_images::api as meta_images;
    #[cfg(feature = "image")]
    pub use crate::protocols::minimax_images::api as minimax_images;
    #[cfg(feature = "video")]
    pub use crate::protocols::minimax_video::api as minimax_video;
    #[cfg(feature = "mistral")]
    pub use crate::protocols::mistral_chat::api as mistral_chat;
    #[cfg(any(
        feature = "alibaba",
        feature = "amazon-bedrock",
        feature = "cloudflare-ai-gateway",
        feature = "digitalocean",
        feature = "meta",
        feature = "minimax",
        feature = "moonshot",
        feature = "openai-compatible",
        feature = "openrouter",
        feature = "venice",
        feature = "vercel-ai-gateway",
        feature = "xai",
        feature = "zai-coding-plan"
    ))]
    pub use crate::protocols::open_responses::api as responses;
    #[cfg(any(
        feature = "alibaba",
        feature = "amazon-bedrock",
        feature = "azure",
        feature = "baseten",
        feature = "cerebras",
        feature = "cloudflare-ai-gateway",
        feature = "cloudflare-workers-ai",
        feature = "cohere",
        feature = "deepinfra",
        feature = "deepseek",
        feature = "digitalocean",
        feature = "fireworks",
        feature = "google-vertex",
        feature = "groq",
        feature = "meta",
        feature = "minimax",
        feature = "moonshot",
        feature = "openai",
        feature = "openai-compatible",
        feature = "opencode",
        feature = "openrouter",
        feature = "togetherai",
        feature = "venice",
        feature = "vercel-ai-gateway",
        feature = "xai",
        feature = "zai",
        feature = "zai-coding-plan"
    ))]
    pub use crate::protocols::openai_chat::api as chat_completions;
    #[cfg(feature = "embedding")]
    pub use crate::protocols::openai_embeddings::api as openai_embeddings;
    #[cfg(feature = "image")]
    pub use crate::protocols::openai_images::api as openai_images;
    #[cfg(feature = "speech")]
    pub use crate::protocols::openai_speech::api as openai_speech;
    #[cfg(feature = "transcription")]
    pub use crate::protocols::openai_transcription::api as openai_transcription;
    #[cfg(feature = "video")]
    pub use crate::protocols::openrouter_video::api as openrouter_video;
    #[cfg(feature = "video")]
    pub use crate::protocols::seedance_video::api as seedance_video;

    #[cfg(feature = "decision")]
    pub use crate::protocols::system_one::api as system_one;
    #[cfg(feature = "image")]
    pub use crate::protocols::xai_images::api as xai_images;
    #[cfg(feature = "video")]
    pub use crate::protocols::xai_video::api as xai_video;
    #[cfg(feature = "image")]
    pub use crate::protocols::zai_images::api as zai_images;
}

/// Top-level convenience verbs backed by a lazy default HTTP [`Client`].
#[cfg(feature = "reqwest-transport")]
pub mod ai {
    use std::path::Path;
    use std::sync::LazyLock;

    use bytes::Bytes;

    use crate::client::{Client, RunOptions};
    use crate::error::Result;
    use crate::loop_runner::{Collected, LoopOptions};
    use crate::schema::events::{
        CompactionCheckpointResponse, CompactionMechanism, CompactionResponse, EventStream,
        TextResponse,
    };
    use crate::schema::media::MediaAsset;
    use crate::schema::request::Request;
    use crate::transport::TimedBodyStream;

    static DEFAULT_CLIENT: LazyLock<Client> = LazyLock::new(Client::default_http);

    /// Return the shared default HTTP client.
    pub fn client() -> &'static Client {
        &DEFAULT_CLIENT
    }

    /// Run one model call and return its answer text; fails with `Incomplete` unless finish is `stop`.
    pub async fn text(request: Request) -> Result<String> {
        DEFAULT_CLIENT.text(request).await
    }

    /// Run [`text`] with per-call [`RunOptions`].
    pub async fn text_with(request: Request, options: RunOptions) -> Result<String> {
        DEFAULT_CLIENT.text_with(request, options).await
    }

    /// Run one model call and fold its events into a [`TextResponse`].
    pub async fn generate(request: Request) -> Result<TextResponse> {
        DEFAULT_CLIENT.generate(request).await
    }

    /// Run [`generate`] with per-call [`RunOptions`].
    pub async fn generate_with(request: Request, options: RunOptions) -> Result<TextResponse> {
        DEFAULT_CLIENT.generate_with(request, options).await
    }

    /// Stream provider-neutral [`StreamEvent`]s for one model call.
    pub async fn stream(request: Request) -> Result<EventStream> {
        DEFAULT_CLIENT.stream(request).await
    }

    /// Run [`stream`] with per-call [`RunOptions`].
    pub async fn stream_with(request: Request, options: RunOptions) -> Result<EventStream> {
        DEFAULT_CLIENT.stream_with(request, options).await
    }

    /// Run a multi-step agent tool loop returning a single provider-neutral [`EventStream`].
    pub async fn loop_stream(request: Request, options: LoopOptions) -> Result<EventStream> {
        DEFAULT_CLIENT.loop_stream(request, options).await
    }

    /// Fold an [`EventStream`] from `stream` or `loop_stream` into a [`Collected`] result.
    pub async fn collect(stream: EventStream) -> Result<Collected> {
        DEFAULT_CLIENT.collect(stream).await
    }

    /// Read a local media file into a [`MediaAsset`](crate::MediaAsset).
    pub fn file(path: impl AsRef<Path>) -> Result<MediaAsset> {
        MediaAsset::from_file(path)
    }

    /// Speech generation verbs backed by the default client.
    #[cfg(feature = "speech")]
    pub mod speech {
        use super::DEFAULT_CLIENT;
        use crate::client::RunOptions;
        use crate::error::Result;
        use crate::media::speech::{SpeechEventStream, SpeechRequest, SpeechResponse};

        pub async fn generate(request: SpeechRequest) -> Result<SpeechResponse> {
            DEFAULT_CLIENT.speech().generate(request).await
        }

        pub async fn generate_with(
            request: SpeechRequest,
            options: RunOptions,
        ) -> Result<SpeechResponse> {
            DEFAULT_CLIENT
                .speech()
                .generate_with(request, options)
                .await
        }

        pub async fn stream(request: SpeechRequest) -> Result<SpeechEventStream> {
            DEFAULT_CLIENT.speech().stream(request).await
        }

        pub async fn stream_with(
            request: SpeechRequest,
            options: RunOptions,
        ) -> Result<SpeechEventStream> {
            DEFAULT_CLIENT.speech().stream_with(request, options).await
        }
    }

    /// Transcription verbs backed by the default client.
    #[cfg(feature = "transcription")]
    pub mod transcription {
        use super::DEFAULT_CLIENT;
        use crate::client::RunOptions;
        use crate::error::Result;
        use crate::media::job::{AwaitOptions, Job, JobOptions, JobStatus};
        use crate::media::transcription::{
            TranscriptionEventStream, TranscriptionRequest, TranscriptionResponse,
        };
        use crate::provider::Model;

        pub async fn generate(request: TranscriptionRequest) -> Result<TranscriptionResponse> {
            DEFAULT_CLIENT.transcription().generate(request).await
        }

        pub async fn generate_with(
            request: TranscriptionRequest,
            options: AwaitOptions,
        ) -> Result<TranscriptionResponse> {
            DEFAULT_CLIENT
                .transcription()
                .generate_with(request, options)
                .await
        }

        pub async fn stream(request: TranscriptionRequest) -> Result<TranscriptionEventStream> {
            DEFAULT_CLIENT.transcription().stream(request).await
        }

        pub async fn stream_with(
            request: TranscriptionRequest,
            options: AwaitOptions,
        ) -> Result<TranscriptionEventStream> {
            DEFAULT_CLIENT
                .transcription()
                .stream_with(request, options)
                .await
        }

        pub async fn start(request: TranscriptionRequest) -> Result<Job> {
            DEFAULT_CLIENT.transcription().start(request).await
        }

        pub async fn start_with(request: TranscriptionRequest, options: RunOptions) -> Result<Job> {
            DEFAULT_CLIENT
                .transcription()
                .start_with(request, options)
                .await
        }

        pub async fn status(model: &Model, id: &str) -> Result<JobStatus> {
            DEFAULT_CLIENT.transcription().status(model, id).await
        }

        pub async fn status_with(
            model: &Model,
            id: &str,
            options: JobOptions,
        ) -> Result<JobStatus> {
            DEFAULT_CLIENT
                .transcription()
                .status_with(model, id, options)
                .await
        }

        pub async fn result(model: &Model, id: &str) -> Result<TranscriptionResponse> {
            DEFAULT_CLIENT.transcription().result(model, id).await
        }

        pub async fn result_with(
            model: &Model,
            id: &str,
            options: JobOptions,
        ) -> Result<TranscriptionResponse> {
            DEFAULT_CLIENT
                .transcription()
                .result_with(model, id, options)
                .await
        }

        pub async fn cancel(model: &Model, id: &str) -> Result<()> {
            DEFAULT_CLIENT.transcription().cancel(model, id).await
        }

        pub async fn cancel_with(model: &Model, id: &str, options: JobOptions) -> Result<()> {
            DEFAULT_CLIENT
                .transcription()
                .cancel_with(model, id, options)
                .await
        }
    }

    /// Embed one or more values with an embedding model.
    #[cfg(feature = "embedding")]
    pub async fn embed(
        request: crate::media::embedding::EmbeddingRequest,
    ) -> Result<crate::media::embedding::EmbeddingResponse> {
        DEFAULT_CLIENT.embed(request).await
    }

    /// Run [`embed`] with per-call [`RunOptions`].
    #[cfg(feature = "embedding")]
    pub async fn embed_with(
        request: crate::media::embedding::EmbeddingRequest,
        options: RunOptions,
    ) -> Result<crate::media::embedding::EmbeddingResponse> {
        DEFAULT_CLIENT.embed_with(request, options).await
    }

    /// Answer typed predicate, choice, and score questions with a decision model.
    #[cfg(feature = "decision")]
    pub async fn decide(
        request: crate::media::decision::DecisionRequest,
    ) -> Result<crate::media::decision::DecisionResponse> {
        DEFAULT_CLIENT.decide(request).await
    }

    /// Run [`decide`] with per-call [`RunOptions`].
    #[cfg(feature = "decision")]
    pub async fn decide_with(
        request: crate::media::decision::DecisionRequest,
        options: RunOptions,
    ) -> Result<crate::media::decision::DecisionResponse> {
        DEFAULT_CLIENT.decide_with(request, options).await
    }

    /// Access image generation and editing verbs on the default client.
    #[cfg(feature = "image")]
    pub fn image() -> crate::media::image::ImageClient<'static> {
        DEFAULT_CLIENT.image()
    }

    /// Access video generation verbs on the default client.
    #[cfg(feature = "video")]
    pub fn video() -> crate::media::video::VideoClient<'static> {
        DEFAULT_CLIENT.video()
    }

    /// Read an asset's decoded bytes (downloads `Url` sources once and caches them).
    pub async fn bytes(asset: &MediaAsset) -> Result<Bytes> {
        DEFAULT_CLIENT.bytes(asset).await
    }

    /// Read an asset's base64 payload.
    pub async fn base64(asset: &MediaAsset) -> Result<String> {
        DEFAULT_CLIENT.base64(asset).await
    }

    /// Read an asset as a `data:<mediaType>;base64,...` URL.
    pub async fn data_url(asset: &MediaAsset) -> Result<String> {
        DEFAULT_CLIENT.data_url(asset).await
    }

    /// Stream an asset's bytes without buffering uncached `Url` downloads.
    pub async fn chunks(asset: &MediaAsset) -> Result<TimedBodyStream> {
        DEFAULT_CLIENT.chunks(asset).await
    }

    /// Materialize a `Url` asset into owned bytes before it expires; inline assets return as-is.
    pub async fn materialize(asset: &MediaAsset) -> Result<MediaAsset> {
        DEFAULT_CLIENT.materialize(asset).await
    }

    /// Stream an asset's bytes into a file atomically via a temporary sibling file.
    pub async fn write(asset: &MediaAsset, path: impl AsRef<Path>) -> Result<()> {
        DEFAULT_CLIENT.write(asset, path).await
    }

    /// Whether `request`'s model API supports compaction through `mechanism`.
    pub fn can_compact(request: &Request, mechanism: CompactionMechanism) -> bool {
        DEFAULT_CLIENT.can_compact(request, mechanism)
    }

    /// Run explicit endpoint compaction (`POST /responses/compact`).
    pub async fn compact(request: Request) -> Result<CompactionResponse> {
        DEFAULT_CLIENT.compact(request).await
    }

    /// Run explicit endpoint compaction with per-call [`RunOptions`].
    pub async fn compact_with(request: Request, options: RunOptions) -> Result<CompactionResponse> {
        DEFAULT_CLIENT.compact_with(request, options).await
    }

    /// Run trigger compaction (`compaction_trigger`), returning one encrypted checkpoint.
    pub async fn compact_checkpoint(request: Request) -> Result<CompactionCheckpointResponse> {
        DEFAULT_CLIENT.compact_checkpoint(request).await
    }

    /// Run trigger compaction with per-call [`RunOptions`].
    pub async fn compact_checkpoint_with(
        request: Request,
        options: RunOptions,
    ) -> Result<CompactionCheckpointResponse> {
        DEFAULT_CLIENT
            .compact_checkpoint_with(request, options)
            .await
    }
}

pub use api::{
    Api, ApiKind, ApiOverrides, CompactionProtocol, CompiledRequest, LanguageProtocol,
    WebSocketProtocolSupport,
};
pub use client::{Client, ClientBuilder, RunOptions};
pub use error::{
    AiError, AiErrorReason, HttpContext, HttpRateLimitDetails, JobIncompleteState, NetworkDelivery,
    NetworkPhase, NetworkRecovery, ProviderProblem, Result, TimeoutScope, TransportOperation,
    TransportType,
};
pub use generation::{
    Clock, GenerationJob, GenerationRoute, GenerationStatus, StartedGeneration, SystemClock,
};
pub use loop_runner::{Collected, LoopOptions, LoopState};
#[cfg(feature = "decision")]
pub use media::decision::{
    ChoiceOption, ChoiceProbability, ChoiceValue, DecisionAnswer, DecisionErrorReason,
    DecisionPart, DecisionQuestion, DecisionRequest, DecisionResponse, PredicateCriteria,
    ScoreLevel, ScoreProbability,
};
#[cfg(feature = "embedding")]
pub use media::embedding::{
    EmbeddingInputType, EmbeddingRequest, EmbeddingResponse, EmbeddingValue,
};
#[cfg(feature = "image")]
pub use media::image::{
    ImageClient, ImageEvent, ImageEventStream, ImageFinishEvent, ImageRequest, ImageResponse,
    collect_image_response,
};
pub use media::job::{
    AwaitOptions, DEFAULT_POLL_INTERVAL, DEFAULT_POLL_TIMEOUT, Job, JobOptions, JobStatus,
    PollConfig, ProgressEvent,
};
#[cfg(feature = "speech")]
pub use media::speech::{
    SpeechClient, SpeechEvent, SpeechEventStream, SpeechFinishEvent, SpeechProtocol, SpeechRequest,
    SpeechResponse, SpeechSpeed, SpeechTimestamp, SpeechVoice,
};
#[cfg(feature = "transcription")]
pub use media::transcription::{
    SpeakerCount, TranscriptionClient, TranscriptionEvent, TranscriptionEventStream,
    TranscriptionFinishEvent, TranscriptionKind, TranscriptionProtocol, TranscriptionRequest,
    TranscriptionResponse, TranscriptionSegment, TranscriptionTimestamps, TranscriptionWord,
};
#[cfg(feature = "video")]
pub use media::video::{
    VideoClient, VideoEvent, VideoEventStream, VideoFinishEvent, VideoRequest, VideoResponse,
    collect_video_response,
};
pub use provider::{AuthResolver, AuthSource, Model, ModelDefinition, Provider, ProviderBuilder};
pub use schema::events::{
    AudioMeter, CompactionCheckpointResponse, CompactionMechanism, CompactionResponse, EventStream,
    ExperimentalUsage, FinishEvent, ImageMeter, StreamEvent, TextResponse, Usage, UsageCost,
    UsageCostSource, UsageFlow, VideoMeter,
};
pub use schema::finish::{FinishDetails, FinishReason, PartialResponse};
pub use schema::ids::{ModelId, ProviderId};
pub use schema::media::{
    InlineMedia, MediaAsset, MediaAssetInput, MediaInfo, MediaKind, MediaSource, detect_media_type,
    file_media_type, kind_of, media_type_extension,
};
pub use schema::messages::{
    AssistantContentPart, AssistantMessage, CompactionPart, EffortPart, MediaPart, Message,
    MessagePhase, ReasoningPart, SystemMessage, SystemPart, TextPart, ToolCallPart, ToolMessage,
    ToolResultPart, UserContentPart, UserMessage,
};
pub use schema::options::{
    CacheCapabilities, CacheHint, CacheHintKind, CacheMessagesPolicy, CachePolicy,
    CachePolicyObject, CacheTarget, CacheTierConfig, Capabilities, ClientTls, Compatibility,
    DEFAULT_CHUNK_TIMEOUT, DEFAULT_HEADERS_TIMEOUT, ExplicitCacheCapability, FreeformFormat,
    HttpOptions, MaxTokensField, MediaInput, ModelLimits, ModelModalities, NativeMetadata,
    NativeOptions, ReasoningBudget, ReasoningCapabilities, ReasoningDefault, ReasoningEffort,
    RequestEncoding, Timeout, TimeoutConfig, ToolCapabilities, ToolSchemaSanitizer, ToolUpdateKind,
};
pub use schema::request::Request;
pub use schema::tools::{
    Freeform, ToolChanges, ToolChoice, ToolDefinition, ToolEntry, ToolNamespace,
    ToolResultContentPart, ToolResultValue,
};
pub use schemars::JsonSchema;
pub use secret::Secret;
pub use tool::{
    IntoRequestTool, Tool, ToolExecuteContext, ToolFailure, ToolModelOutputInput, TypedToolBuilder,
};
#[cfg(feature = "websocket")]
pub use transport::TungsteniteConnector;
pub use transport::{
    ChannelCheckpoint, Continuation, ContinuationAttempt, HttpMiddleware, HttpRequest,
    HttpResponse, MemoryContinuation, Next, Transport, TransportError, WebSocketChannel,
    WebSocketConnector, WebSocketEvent, WebSocketEventType, WebSocketFallback, WebSocketFrame,
    WebSocketHandshake, WebSocketHookContext, WebSocketOptions, WebSocketPool,
    WebSocketPoolSettings, WebSocketSource, middleware_fn,
};
