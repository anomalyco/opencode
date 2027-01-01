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
#![warn(
    clippy::exhaustive_enums,
    clippy::exhaustive_structs,
    clippy::expect_used,
    clippy::unwrap_used
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod agent_loop;
pub mod api;
pub(crate) mod async_tools;
pub mod auth;
pub(crate) mod catalog;
pub(crate) mod classify;
pub mod client;
pub(crate) mod cost;
/// Unified error type (`AiError`), tagged failure reasons (`AiErrorReason`), and HTTP/transport diagnostics.
pub mod error;
#[cfg(feature = "experimental")]
#[cfg_attr(docsrs, doc(cfg(feature = "experimental")))]
pub mod experimental;
#[cfg(any(feature = "image", feature = "video"))]
pub(crate) mod generation;
pub mod media;
pub(crate) mod protocols;
pub mod provider;
pub mod providers;
pub(crate) mod reasoning;
pub(crate) mod response;
pub mod retry;
/// Canonical plain-data schema types for messages, content parts, tools, requests, events, usage, media, and options.
pub mod schema;
/// Redacted credential wrapper (`Secret`) that masks values in `Debug`, `Display`, and `Serialize`.
pub mod secret;
pub mod tool;
pub mod transport;

#[cfg(test)]
#[cfg(feature = "anthropic")]
mod anthropic_threads_unit_tests;
#[cfg(all(fuzzing, feature = "all-providers"))]
#[doc(hidden)]
pub mod fuzz_support;
#[cfg(test)]
#[cfg(all(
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
    #[cfg(proto_anthropic_messages)]
    pub use crate::protocols::anthropic_messages::api as messages;
    #[cfg(feature = "amazon-bedrock")]
    pub use crate::protocols::bedrock_converse::api as converse;
    #[cfg(feature = "cohere")]
    pub use crate::protocols::cohere_chat::api as cohere_chat;
    #[cfg(feature = "google")]
    pub use crate::protocols::gemini::api as gemini;
    #[cfg(feature = "google")]
    pub use crate::protocols::google_interactions::api as interactions;
    #[cfg(any(feature = "mistral", feature = "google-vertex"))]
    pub use crate::protocols::mistral_chat::api as mistral_chat;
    #[cfg(proto_open_responses)]
    pub use crate::protocols::open_responses::api as responses;
    #[cfg(proto_openai_chat)]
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
    use std::sync::LazyLock;

    #[cfg(feature = "decision")]
    use crate::client::DecideCall;
    #[cfg(feature = "embedding")]
    use crate::client::EmbedCall;
    #[cfg(feature = "experimental")]
    use crate::client::ExtractCall;
    use crate::client::{
        Client, CompactCall, CompactCheckpointCall, GenerateCall, LoopCall, StreamCall, TextCall,
    };
    use crate::schema::events::CompactionMechanism;
    use crate::schema::request::TextRequest;

    static DEFAULT_CLIENT: LazyLock<Client> = LazyLock::new(Client::default_http);

    /// Return the shared default HTTP client.
    pub fn client() -> &'static Client {
        &DEFAULT_CLIENT
    }

    /// Run one model call and return its answer text; fails with `Incomplete` unless finish is `stop`.
    pub fn text(request: TextRequest) -> TextCall<'static> {
        DEFAULT_CLIENT.text(request)
    }

    /// Run one model call and fold its events into a [`crate::TextResponse`].
    pub fn generate(request: TextRequest) -> GenerateCall<'static> {
        DEFAULT_CLIENT.generate(request)
    }

    /// Stream provider-neutral [`StreamEvent`](crate::StreamEvent)s for one model call.
    pub fn stream(request: TextRequest) -> StreamCall<'static> {
        DEFAULT_CLIENT.stream(request)
    }

    /// Run a multi-step agent tool loop returning a fluent [`LoopCall`].
    pub fn agent_loop(request: TextRequest) -> LoopCall<'static> {
        DEFAULT_CLIENT.agent_loop(request)
    }

    /// Access media asset I/O verbs (`bytes`, `base64`, `data_url`, `chunks`, `materialize`, `file`, `write`) on the default client.
    pub fn media() -> crate::client::MediaClient<'static> {
        DEFAULT_CLIENT.media()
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

    /// Experimental: negotiate a realtime voice session (WebRTC SDP answer or WebSocket URL and token).
    #[cfg(feature = "experimental")]
    pub fn realtime_connect(
        input: crate::media::realtime::RealtimeConnectInput,
    ) -> crate::media::realtime::RealtimeConnectCall<'static> {
        DEFAULT_CLIENT.realtime_connect(input)
    }

    /// Whether `request`'s model API supports compaction through `mechanism`.
    pub fn can_compact(request: &TextRequest, mechanism: CompactionMechanism) -> bool {
        DEFAULT_CLIENT.can_compact(request, mechanism)
    }

    /// Run explicit endpoint compaction (`POST /responses/compact`).
    pub fn compact(request: TextRequest) -> CompactCall<'static> {
        DEFAULT_CLIENT.compact(request)
    }

    /// Run trigger compaction (`compaction_trigger`), returning one encrypted checkpoint.
    pub fn compact_checkpoint(request: TextRequest) -> CompactCheckpointCall<'static> {
        DEFAULT_CLIENT.compact_checkpoint(request)
    }
}

pub use agent_loop::{LoopOptions, LoopResponse};
pub use api::{Api, ApiKind};
pub use client::{Client, ClientBuilder, MediaClient, RunOptions};
pub use error::{AiError, AiErrorReason, HttpContext, ProviderProblem, Result};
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
    AwaitOptions, Job, JobOptions, JobProgress, JobStatus, PollOptions, ProgressEvent,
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
pub use provider::{AuthSource, Model, Provider, ProviderBuilder};
pub use retry::{RetryEvent, RetryOptions, RetryPolicy};
pub use schema::events::{
    CompactionCheckpointResponse, CompactionMechanism, CompactionResponse, EventStream,
    FinishEvent, MediaEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent, ReasoningStartEvent,
    StepFinishEvent, StepStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextResponse,
    TextStartEvent, ToolCallEvent, ToolInputDeltaEvent, ToolInputEndEvent, ToolInputErrorEvent,
    ToolInputStartEvent, ToolResultEvent, Usage,
};
pub use schema::finish::{FinishDetails, FinishReason, PartialResponse};
pub use schema::ids::{ModelId, ProviderId};
pub use schema::media::{MediaAsset, MediaKind, MediaSource, MediaSupport, MediaSupportRule};
pub use schema::messages::{
    AssistantContentPart, AssistantMessage, CompactionContent, CompactionPart, EffortPart,
    MediaPart, Message, MessagePhase, ReasoningPart, SystemMessage, SystemPart, TextPart,
    ToolCallPart, ToolMessage, ToolResultPart, UserContentPart, UserMessage,
};
#[cfg(feature = "decision")]
pub use schema::native_options::DecisionNativeOptions;
#[cfg(feature = "embedding")]
pub use schema::native_options::EmbeddingNativeOptions;
#[cfg(feature = "image")]
pub use schema::native_options::ImageNativeOptions;
pub use schema::native_options::NativeOptions;
#[cfg(feature = "speech")]
pub use schema::native_options::SpeechNativeOptions;
#[cfg(feature = "transcription")]
pub use schema::native_options::TranscriptionNativeOptions;
#[cfg(feature = "video")]
pub use schema::native_options::VideoNativeOptions;
pub use schema::options::{
    AspectRatio, CacheHint, CacheOptions, CachePolicy, Capabilities, Compatibility,
    GenerationOptions, HttpOptions, NativeMetadata, ReasoningEffort, RequestEncoding, Resolution,
    ServiceTier, SpeechFormat, Timeout, TimeoutOptions,
};
pub use schema::request::TextRequest;
pub use schema::tools::{
    Freeform, ToolChanges, ToolChoice, ToolDefinition, ToolEntry, ToolNamespace,
    ToolResultContentPart, ToolResultValue,
};
pub use secret::Secret;
pub use tool::{Tool, ToolExecuteContext, ToolFailure};
#[cfg(feature = "reqwest-transport")]
pub use transport::ReqwestTransport;
pub use transport::{HttpMiddleware, Transport, WebSocketOptions, middleware_fn};
