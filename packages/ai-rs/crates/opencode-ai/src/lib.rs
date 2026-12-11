//! `opencode-ai` — Schema-first multi-provider AI SDK for Rust (Rust port of `@opencode/ai`).
//!
//! # Core guarantees
//! - **Plain data:** `Message`, content parts, `StreamEvent`, `Usage`, `FinishDetails`, and `Model`
//!   are plain serializable values.
//! - **Models come only from providers:** build models via typed provider handles
//!   (`OpenAi::from_env().model(id)`, `Anthropic::from_env().model(id)`) or fallible
//!   `Provider::try_model(id)` on custom providers.
//! - **One error type:** every failure is an [`AiError`] with a typed [`AiErrorReason`],
//!   [`AiError::is_retryable`], [`AiError::retry_after`], and optional [`AiError::partial`].
//! - **Typed provider options:** per-provider options validate against the target wire protocol,
//!   with raw JSON wire overrides routed through [`HttpOptions::body`].

#![deny(missing_docs)]

pub mod api;
pub(crate) mod async_tools;
pub mod auth;
pub(crate) mod catalog;
pub(crate) mod classify;
pub mod client;
/// Unified error type (`AiError`), tagged failure reasons (`AiErrorReason`), and HTTP/transport diagnostics.
pub mod error;
#[cfg(feature = "experimental")]
pub mod experimental;
pub(crate) mod generation;
pub mod loop_runner;
pub mod media;
pub(crate) mod partial_json;
pub(crate) mod protocols;
pub mod provider;
pub mod providers;
pub(crate) mod response;
/// Canonical plain-data schema types for messages, content parts, tools, requests, events, usage, media, and options.
pub mod schema;
/// Redacted credential wrapper (`Secret`) that masks values in `Debug`, `Display`, and `Serialize`.
pub mod secret;
pub mod testing;
pub mod tool;
pub mod transport;

#[cfg(all(test, feature = "anthropic"))]
mod anthropic_threads_unit_tests;
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzz_support;
#[cfg(all(
    test,
    feature = "image",
    feature = "video",
    feature = "openai",
    feature = "google",
    feature = "xai"
))]
mod media_unit_tests;

#[cfg(test)]
mod property_tests;
#[cfg(test)]
mod tools_unit_tests;
#[cfg(test)]
mod websocket_pool_unit_tests;

/// Reusable public wire API constructors matching `@opencode/ai/apis`.
pub mod apis {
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
    #[cfg(feature = "amazon-bedrock")]
    pub use crate::protocols::bedrock_converse::api as converse;
    #[cfg(feature = "cohere")]
    pub use crate::protocols::cohere_chat::api as cohere_chat;
    #[cfg(feature = "google")]
    pub use crate::protocols::gemini::api as gemini;
    #[cfg(feature = "google")]
    pub use crate::protocols::google_interactions::api as google_interactions;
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
    #[cfg(feature = "decision")]
    pub use crate::protocols::system_one::api as system_one;
}

/// Top-level convenience verbs backed by a lazy default HTTP [`Client`].
#[cfg(feature = "reqwest-transport")]
pub mod ai {
    use std::path::Path;
    use std::sync::LazyLock;

    use bytes::Bytes;

    #[cfg(feature = "decision")]
    use crate::client::DecideCall;
    #[cfg(feature = "embedding")]
    use crate::client::EmbedCall;
    #[cfg(feature = "experimental")]
    use crate::client::ExtractCall;
    use crate::client::{
        Client, CompactCall, CompactCheckpointCall, GenerateCall, LoopCall, StreamCall, TextCall,
    };
    use crate::error::Result;
    use crate::schema::events::CompactionMechanism;
    use crate::schema::media::MediaAsset;
    use crate::schema::request::Request;
    use crate::transport::TimedBodyStream;

    static DEFAULT_CLIENT: LazyLock<Client> = LazyLock::new(Client::default_http);

    /// Return the shared default HTTP client.
    pub fn client() -> &'static Client {
        &DEFAULT_CLIENT
    }

    /// Run one model call and return its answer text; fails with `Incomplete` unless finish is `stop`.
    pub fn text(request: Request) -> TextCall<'static> {
        DEFAULT_CLIENT.text(request)
    }

    /// Run one model call and fold its events into a [`crate::TextResponse`].
    pub fn generate(request: Request) -> GenerateCall<'static> {
        DEFAULT_CLIENT.generate(request)
    }

    /// Stream provider-neutral [`StreamEvent`](crate::StreamEvent)s for one model call.
    pub fn stream(request: Request) -> StreamCall<'static> {
        DEFAULT_CLIENT.stream(request)
    }

    /// Run a multi-step agent tool loop returning a fluent [`LoopCall`].
    pub fn agent_loop(request: Request) -> LoopCall<'static> {
        DEFAULT_CLIENT.agent_loop(request)
    }

    /// Read a local media file into a [`MediaAsset`].
    pub fn file(path: impl AsRef<Path>) -> Result<MediaAsset> {
        MediaAsset::from_file(path)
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

    /// Access speech generation verbs on the default client.
    #[cfg(feature = "speech")]
    pub fn speech() -> crate::media::speech::SpeechClient<'static> {
        DEFAULT_CLIENT.speech()
    }

    /// Access transcription verbs on the default client.
    #[cfg(feature = "transcription")]
    pub fn transcription() -> crate::media::transcription::TranscriptionClient<'static> {
        DEFAULT_CLIENT.transcription()
    }

    /// Embed one or more values with an embedding model.
    #[cfg(feature = "embedding")]
    pub fn embed(request: crate::media::embedding::EmbeddingRequest) -> EmbedCall<'static> {
        DEFAULT_CLIENT.embed(request)
    }

    /// Answer typed predicate, choice, and score questions with a decision model.
    #[cfg(feature = "decision")]
    pub fn decide(request: crate::media::decision::DecisionRequest) -> DecideCall<'static> {
        DEFAULT_CLIENT.decide(request)
    }

    /// Experimental: extract typed fields from text with an extraction model.
    #[cfg(feature = "experimental")]
    pub fn extract(request: crate::media::extraction::ExtractionRequest) -> ExtractCall<'static> {
        DEFAULT_CLIENT.extract(request)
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
    pub fn compact(request: Request) -> CompactCall<'static> {
        DEFAULT_CLIENT.compact(request)
    }

    /// Run trigger compaction (`compaction_trigger`), returning one encrypted checkpoint.
    pub fn compact_checkpoint(request: Request) -> CompactCheckpointCall<'static> {
        DEFAULT_CLIENT.compact_checkpoint(request)
    }
}

pub use api::{Api, ApiKind, ApiOverrides, CompiledRequest};
#[cfg(feature = "decision")]
pub use client::DecideCall;
#[cfg(feature = "embedding")]
pub use client::EmbedCall;
#[cfg(feature = "experimental")]
pub use client::ExtractCall;
pub use client::{
    Client, ClientBuilder, CompactCall, CompactCheckpointCall, GenerateCall, LoopCall, RunOptions,
    StreamCall, TextCall,
};
pub use error::{
    AiError, AiErrorReason, HttpContext, HttpRateLimitDetails, JobIncompleteState, NetworkDelivery,
    NetworkPhase, NetworkRecovery, ProviderProblem, Result, TimeoutScope, TransportOperation,
    TransportType,
};
pub use futures_core::Stream;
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
};
pub use media::job::{
    AwaitOptions, Clock, DEFAULT_POLL_INTERVAL, DEFAULT_POLL_TIMEOUT, Job, JobOptions, JobStatus,
    PollConfig, ProgressEvent, SystemClock,
};
#[cfg(feature = "speech")]
pub use media::speech::{
    SpeechClient, SpeechEvent, SpeechEventStream, SpeechFinishEvent, SpeechRequest, SpeechResponse,
    SpeechSpeed, SpeechTimestamp, SpeechVoice,
};
#[cfg(feature = "transcription")]
pub use media::transcription::{
    SpeakerCount, TranscriptionClient, TranscriptionEvent, TranscriptionEventStream,
    TranscriptionFinishEvent, TranscriptionKind, TranscriptionRequest, TranscriptionResponse,
    TranscriptionSegment, TranscriptionTimestamps, TranscriptionWord,
};
#[cfg(feature = "video")]
pub use media::video::{
    VideoClient, VideoEvent, VideoEventStream, VideoFinishEvent, VideoRequest, VideoResponse,
};
pub use provider::{AuthResolver, AuthSource, Model, ModelDefinition, Provider, ProviderBuilder};
pub use schema::events::{
    AudioMeter, CompactionCheckpointResponse, CompactionMechanism, CompactionResponse, EventStream,
    ExperimentalUsage, FinishEvent, ImageMeter, MediaEvent, RawEvent, ReasoningDeltaEvent,
    ReasoningEndEvent, ReasoningStartEvent, StepFinishEvent, StepStartEvent, StreamEvent,
    TextDeltaEvent, TextEndEvent, TextResponse, TextStartEvent, ToolCallEvent, ToolInputDeltaEvent,
    ToolInputEndEvent, ToolInputErrorEvent, ToolInputStartEvent, ToolResultEvent, Usage, UsageCost,
    UsageCostSource, UsageFlow, VideoMeter,
};
pub use schema::finish::{FinishDetails, FinishReason, PartialResponse};
pub use schema::ids::{ModelId, ProviderId};
pub use schema::media::{
    InlineMedia, MediaAsset, MediaAssetInput, MediaInfo, MediaKind, MediaSource, detect_media_type,
    kind_of,
};
pub use schema::messages::{
    AssistantContentPart, AssistantMessage, CompactionContent, CompactionPart, EffortPart,
    MediaPart, Message, MessagePhase, ReasoningPart, SystemMessage, SystemPart, TextPart,
    ToolCallPart, ToolMessage, ToolResultPart, UserContentPart, UserMessage,
};
pub use schema::options::{
    AnthropicSpeed, AspectRatio, CacheCapabilities, CacheHint, CacheHintKind, CacheMessagesPolicy,
    CachePolicy, CachePolicyObject, CachePrice, CacheTarget, CacheTierConfig, CacheWritePrice,
    Capabilities, ClientTls, Compatibility, DEFAULT_CHUNK_TIMEOUT, DEFAULT_HEADERS_TIMEOUT,
    ExplicitCacheCapability, FreeformFormat, HttpOptions, MaxTokensField, MediaInput, ModelCost,
    ModelLimits, ModelModalities, NativeMetadata, ReasoningBudget, ReasoningCapabilities,
    ReasoningDefault, ReasoningEffort, RequestEncoding, Resolution, ServiceTier, SpeechFormat,
    TextCost, Timeout, TimeoutConfig, TokenPrice, ToolCapabilities, ToolChoiceCapability,
    ToolSchemaSanitizer, ToolUpdateKind, UnitCost,
};
#[cfg(feature = "decision")]
pub use schema::provider_options::DecisionProviderOptions;
#[cfg(feature = "embedding")]
pub use schema::provider_options::EmbeddingProviderOptions;
#[cfg(feature = "image")]
pub use schema::provider_options::ImageProviderOptions;
pub use schema::provider_options::ProviderOptions;
#[cfg(feature = "speech")]
pub use schema::provider_options::SpeechProviderOptions;
#[cfg(feature = "transcription")]
pub use schema::provider_options::TranscriptionProviderOptions;
#[cfg(feature = "video")]
pub use schema::provider_options::VideoProviderOptions;
pub use schema::request::Request;
pub use schema::tools::{
    Freeform, ToolChanges, ToolChoice, ToolDefinition, ToolEntry, ToolNamespace,
    ToolResultContentPart, ToolResultValue,
};
pub use schemars::JsonSchema;
pub use secret::Secret;
pub use tool::{
    IntoRequestTool, Tool, ToolExecuteContext, ToolFailure, ToolHandler, ToolModelOutputInput,
    TypedToolBuilder, TypedToolExecutor,
};
#[cfg(feature = "reqwest-transport")]
pub use transport::ReqwestTransport;
#[cfg(feature = "websocket")]
pub use transport::TungsteniteConnector;
pub use transport::{
    HttpMiddleware, HttpRequest, HttpResponse, Next, RedirectMode, TimedBodyStream, Transport,
    TransportError, WebSocketChannel, WebSocketConnector, WebSocketEvent, WebSocketEventType,
    WebSocketFallback, WebSocketFrame, WebSocketHandshake, WebSocketHookContext, WebSocketOptions,
    WebSocketPool, WebSocketPoolSettings, WebSocketSource, middleware_fn,
};
