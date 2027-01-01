//! Wire API definitions and the non-conflicting extension seam for protocols and custom formats.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::client::RunOptions;
use crate::error::Result;
use crate::provider::AuthSource;
use crate::schema::events::{
    CompactionCheckpointResponse, CompactionMechanism, CompactionResponse, EventStream,
};
use crate::schema::options::{
    Capabilities, Compatibility, HttpOptions, NativeMap, TimeoutOptions, ToolSchemaSanitizer,
    ToolUpdateKind,
};
use crate::schema::request::TextRequest;
use crate::schema::tools::ToolEntry;
use crate::transport::{
    BoxFuture, ExecutedResponse, HttpMiddleware, HttpRequest, RequestExecutor,
    WebSocketChannelDriver, WebSocketChannelExecution, WebSocketHandshake, WebSocketOptions,
    WebSocketSource,
};

/// Modality served by an [`Api`].
///
/// All kinds from `@opencode/ai` are declared up front so parallel modality PRs add routes
/// without altering `Api`, `Provider`, or `Model`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum ApiKind {
    /// Language API modality.
    Language,
    /// Image API modality.
    Image,
    /// Video API modality.
    Video,
    /// Speech API modality.
    Speech,
    /// Transcription API modality.
    Transcription,
    /// Embedding API modality.
    Embedding,
    /// Decision API modality.
    Decision,
    /// Extraction API modality.
    Extraction,
}

/// A compiled outbound language request before transport execution.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CompiledRequest {
    /// Selected API name override.
    pub api: String,
    /// Canonical wire protocol identifier.
    pub protocol: String,
    /// Compiled outbound HTTP request.
    pub http_request: HttpRequest,
    /// Raw response or request body payload, when available.
    pub body: Map<String, Value>,
}

/// Factory constructing a protocol-specific [`WebSocketChannelDriver`] from the compiled wire body.
pub(crate) type WebSocketDriverFactory =
    Box<dyn Fn(Map<String, Value>) -> Result<Box<dyn WebSocketChannelDriver>> + Send + Sync>;

/// Decoder turning a [`WebSocketChannelExecution`] into a provider-neutral [`EventStream`].
pub(crate) type WebSocketStreamDecoder =
    Box<dyn Fn(&TextRequest, WebSocketChannelExecution) -> EventStream + Send + Sync>;

/// Predicate deciding whether a compiled HTTP(S) endpoint URL may upgrade to WebSocket.
pub(crate) type WebSocketEnabledFn = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// Transform applied to a compiled HTTP(S) endpoint URL before converting it to `ws:`/`wss:`.
pub(crate) type WebSocketUrlFn = Box<dyn Fn(&str) -> String + Send + Sync>;

/// Transform applied to WebSocket handshake headers (lowercase keys) before connecting.
pub(crate) type WebSocketHeadersFn = Box<dyn Fn(&mut BTreeMap<String, String>) + Send + Sync>;

/// WebSocket channel configuration supplied by a [`LanguageProtocol`] that supports WebSocket mode.
pub(crate) struct WebSocketProtocolSupport {
    /// Connection age after which a pooled socket rotates between calls (e.g. 55 minutes).
    pub rotate_after: Option<Duration>,
    /// Optional predicate on the compiled HTTP(S) URL; returning `false` skips WebSocket and uses HTTP.
    pub enabled: Option<WebSocketEnabledFn>,
    /// Optional transform applied to the compiled HTTP(S) URL before converting to `ws:`/`wss:`.
    pub url: Option<WebSocketUrlFn>,
    /// Optional transform applied to handshake headers after [`WebSocketHandshake::from_http_headers`].
    /// Keys are normalized to ASCII lowercase and `content-length` is always removed afterward.
    pub headers: Option<WebSocketHeadersFn>,
    /// Build a [`WebSocketChannelDriver`] from the compiled JSON body.
    pub make_driver: WebSocketDriverFactory,
    /// Decode a WebSocket frame stream into provider-neutral [`EventStream`].
    pub decode_ws_stream: WebSocketStreamDecoder,
}

impl WebSocketProtocolSupport {
    /// Build the WebSocket handshake for a compiled HTTP request, returning `Ok(None)` when
    /// [`Self::enabled`] declines the endpoint so the caller falls back to HTTP.
    pub(crate) fn prepare_handshake(
        &self,
        http_url: &str,
        http_headers: &BTreeMap<String, String>,
        model_headers: &BTreeMap<String, String>,
        request_headers: &BTreeMap<String, String>,
    ) -> Result<Option<WebSocketHandshake>> {
        if let Some(enabled) = &self.enabled
            && !enabled(http_url)
        {
            return Ok(None);
        }
        let target_url = match &self.url {
            Some(transform) => Cow::Owned(transform(http_url)),
            None => Cow::Borrowed(http_url),
        };
        let ws_url = crate::transport::websocket::to_websocket_url(&target_url)?;
        let mut handshake = WebSocketHandshake::from_http_headers(
            ws_url,
            http_headers,
            model_headers,
            request_headers,
        );
        if let Some(transform) = &self.headers {
            let mut headers = std::mem::take(&mut handshake.headers);
            transform(&mut headers);
            for (k, v) in headers {
                if !k.eq_ignore_ascii_case("content-length") {
                    handshake.set_header(k, v);
                }
            }
        }
        Ok(Some(handshake))
    }
}

/// Compaction operations supported by a [`LanguageProtocol`] (endpoint and/or trigger).
pub(crate) trait CompactionProtocol: Send + Sync {
    fn supports_endpoint(&self) -> bool {
        false
    }

    fn supports_trigger(&self) -> bool {
        false
    }

    fn compact_endpoint<'a>(
        &'a self,
        _request: &'a TextRequest,
        _executor: &'a RequestExecutor,
        _middlewares: &'a [Arc<dyn HttpMiddleware>],
    ) -> BoxFuture<'a, Result<CompactionResponse>> {
        Box::pin(async {
            Err(crate::error::AiError::unsupported(
                "compact",
                "This API does not support explicit compaction",
            ))
        })
    }

    fn compact_trigger<'a>(
        &'a self,
        _request: &'a TextRequest,
        _executor: &'a RequestExecutor,
        _middlewares: &'a [Arc<dyn HttpMiddleware>],
        _websocket: Option<(&'a WebSocketSource, &'a WebSocketOptions)>,
    ) -> BoxFuture<'a, Result<CompactionCheckpointResponse>> {
        Box::pin(async {
            Err(crate::error::AiError::unsupported(
                "compact.trigger",
                "This API does not support trigger compaction",
            ))
        })
    }
}

/// Pure wire protocol implemented by every built-in language API (`openai_chat`, `openai_responses`,
/// `anthropic_messages`, `gemini`, `bedrock_converse`, etc.).
pub(crate) trait LanguageProtocol: Send + Sync + 'static {
    /// Optional underlying protocol that unoverridden header, sanitizer, and capability methods
    /// delegate to (matching `@opencode/ai`'s `Protocol.extend`).
    ///
    /// Path methods, `websocket_support`, `compaction`, and `execute_stream` stay on `self` so
    /// wrapper overrides of `path`/`path_for`/`decode_stream` are never bypassed and optional
    /// transports remain opt-in.
    fn base(&self) -> Option<&dyn LanguageProtocol> {
        None
    }

    /// Stable protocol identifier (e.g. `"openai-chat"`, `"openai-responses"`, `"anthropic-messages"`).
    fn id(&self) -> &'static str;

    /// Default endpoint path appended to `base_url` (e.g. `"/chat/completions"`).
    fn path(&self) -> &'static str;

    /// Dynamic endpoint path computed from the request (defaults to [`Self::path`]).
    fn path_for(&self, _request: &TextRequest) -> Cow<'static, str> {
        Cow::Borrowed(self.path())
    }

    /// Compute the endpoint path for a specific encoded request body.
    ///
    /// Protocols whose path embeds request fields (such as Bedrock Converse's
    /// `/model/{modelId}/converse-stream`) override this; all other protocols inherit [`Self::path_for`].
    fn request_path(&self, request: &TextRequest, _body: &Map<String, Value>) -> String {
        self.path_for(request).into_owned()
    }

    /// Fixed headers every host on this protocol requires (e.g. `anthropic-version`).
    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        self.base().map_or(&[], LanguageProtocol::fixed_headers)
    }

    /// Dynamic headers computed after body encoding (e.g. `anthropic-beta` merging or Vertex service tier).
    fn extra_headers(
        &self,
        request: &TextRequest,
        body: &Map<String, Value>,
        existing_headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        self.base().map_or_else(BTreeMap::new, |b| {
            b.extra_headers(request, body, existing_headers)
        })
    }

    /// Media input kinds this protocol encodes, or `None` when undeclared.
    fn media_support(&self) -> Option<crate::MediaSupport> {
        self.base().and_then(LanguageProtocol::media_support)
    }

    /// Default tool JSON Schema sanitizer for every model on this protocol unless overridden.
    fn sanitizer(&self) -> Option<ToolSchemaSanitizer> {
        self.base().and_then(LanguageProtocol::sanitizer)
    }

    /// Whether this protocol lowers mid-conversation `Message::effort(...)` markers natively.
    fn supports_effort_updates(&self, request: &TextRequest) -> bool {
        self.base()
            .is_some_and(|b| b.supports_effort_updates(request))
    }

    /// Whether this protocol lowers async tools (`async: true` and `running: true` results).
    fn supports_async_tools(&self) -> bool {
        self.base()
            .is_some_and(LanguageProtocol::supports_async_tools)
    }

    /// Whether this protocol sends tool namespaces natively; otherwise requests are flattened
    /// before [`Self::encode_request`].
    fn supports_namespaces(&self) -> bool {
        self.base()
            .is_some_and(LanguageProtocol::supports_namespaces)
    }

    /// Mid-conversation tool update kinds this protocol can emit in place.
    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        self.base().map_or(&[], LanguageProtocol::tool_update_kinds)
    }

    /// Whether a tool-update marker at `index` in `request.messages` can be emitted in place.
    fn tool_update_placeable(&self, request: &TextRequest, index: usize) -> bool {
        self.base()
            .is_none_or(|b| b.tool_update_placeable(request, index))
    }

    /// Whether a specific tool entry can be added or removed in place.
    fn tool_update_declarable(&self, tool: &ToolEntry) -> bool {
        self.base().is_none_or(|b| b.tool_update_declarable(tool))
    }

    /// Optional WebSocket channel support (e.g. OpenAI Responses WebSocket mode).
    fn websocket_support(&self) -> Option<WebSocketProtocolSupport> {
        None
    }

    /// Optional compaction support (`/responses/compact` and/or `compaction_trigger`).
    fn compaction(&self) -> Option<Arc<dyn CompactionProtocol>> {
        None
    }

    /// Encode the canonical [`TextRequest`] into the protocol's wire JSON object.
    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>>;

    /// Convert a checked HTTP response stream into provider-neutral [`StreamEvent`]s.
    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream;

    /// Execute a compiled request over HTTP (or a protocol-specific stateful transport such as
    /// Anthropic message threads or Gemini/Interactions continuation) and return its decoded [`EventStream`].
    fn execute_stream<'a>(
        &'a self,
        request: &'a TextRequest,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutOptions,
        options: &'a RunOptions,
    ) -> BoxFuture<'a, Result<EventStream>> {
        Box::pin(async move {
            let response = executor
                .execute(compiled.http_request, timeouts, &options.middlewares)
                .await?;
            let http_ctx = response.http_context();
            Ok(guard_http_stream(
                request,
                self.decode_stream(request, response),
                http_ctx,
            ))
        })
    }
}

/// Enforce the terminal-event guard on a decoded HTTP language stream and attach `http_ctx` to any
/// stream error that does not already carry one (matching `@opencode/ai`'s `route/client.ts`).
pub(crate) fn guard_http_stream(
    request: &TextRequest,
    stream: EventStream,
    http_ctx: crate::error::HttpContext,
) -> EventStream {
    use futures_util::StreamExt;
    let route = request.model.route_label();
    let guarded = crate::client::require_terminal_event(stream, route);
    EventStream::new(guarded.map(move |item| {
        item.map_err(|err| {
            if err.http().is_none() {
                err.with_http_context(http_ctx.clone())
            } else {
                err
            }
        })
    }))
}

/// Pure wire protocol implemented by every built-in embedding API.
#[cfg(feature = "embedding")]
pub(crate) trait EmbeddingProtocol: Send + Sync {
    /// Stable protocol identifier (e.g. `"openai-embeddings"`, `"google-embed-content"`).
    fn id(&self) -> &'static str;

    /// Default endpoint path for `model_id` appended to `base_url`.
    fn path(&self, model_id: &str) -> String;

    /// Maximum values accepted in one HTTP request; larger requests are split automatically.
    fn max_values(&self, _model_id: &str) -> Option<usize> {
        None
    }

    /// Fixed headers every host on this protocol requires.
    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    /// Encode an [`EmbeddingRequest`](crate::media::embedding::EmbeddingRequest) into a wire JSON object.
    fn encode_request(
        &self,
        request: &crate::media::embedding::EmbeddingRequest,
    ) -> Result<Map<String, Value>>;

    /// Decode a checked HTTP JSON response into an [`EmbeddingResponse`](crate::media::embedding::EmbeddingResponse).
    fn decode_response(
        &self,
        request: &crate::media::embedding::EmbeddingRequest,
        body: &str,
    ) -> Result<crate::media::embedding::EmbeddingResponse>;
}

/// Pure wire protocol implemented by every built-in decision API.
#[cfg(feature = "decision")]
pub(crate) trait DecisionProtocol: Send + Sync {
    /// Stable protocol identifier (e.g. `"system-one"`, `"openai-decisions"`, `"google-decisions"`).
    fn id(&self) -> &'static str;

    /// Default endpoint path for `model_id` appended to `base_url`.
    fn path(&self, model_id: &str) -> String;

    /// Whether remote URL media parts must be downloaded and inlined before encoding.
    fn inline_media(&self) -> bool {
        false
    }

    /// Fixed headers every host on this protocol requires.
    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    /// Encode a [`DecisionRequest`](crate::media::decision::DecisionRequest) into a wire JSON object.
    fn encode_request(
        &self,
        request: &crate::media::decision::DecisionRequest,
    ) -> Result<Map<String, Value>>;

    /// Decode a checked HTTP JSON response into a [`DecisionResponse`](crate::media::decision::DecisionResponse).
    fn decode_response(
        &self,
        request: &crate::media::decision::DecisionRequest,
        body: &str,
    ) -> Result<crate::media::decision::DecisionResponse>;
}

/// Pure wire protocol implemented by experimental extraction APIs.
#[cfg(feature = "experimental")]
pub(crate) trait ExtractionProtocol: Send + Sync {
    /// Default endpoint path for `model_id` appended to `base_url`.
    fn path(&self, model_id: &str) -> String;

    /// Fixed headers every host on this protocol requires.
    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    /// Encode an [`ExtractionRequest`](crate::media::extraction::ExtractionRequest) into a wire JSON object.
    fn encode_request(
        &self,
        request: &crate::media::extraction::ExtractionRequest,
    ) -> Result<Map<String, Value>>;

    /// Decode a checked HTTP JSON response into an [`ExtractionResponse`](crate::media::extraction::ExtractionResponse).
    fn decode_response(
        &self,
        request: &crate::media::extraction::ExtractionRequest,
        body: &str,
    ) -> Result<crate::media::extraction::ExtractionResponse>;
}

/// Custom user-defined streaming format (`Api::custom`).
pub type CustomStreamFn = Arc<dyn Fn(TextRequest) -> Result<EventStream> + Send + Sync>;

/// Model-dependent endpoint path resolver attached to [`ApiOverrides`].
#[cfg(any(feature = "embedding", feature = "decision", feature = "experimental"))]
pub(crate) type PathFn = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Model-dependent base URL resolver attached to [`ApiOverrides`].
pub(crate) type BaseUrlFn = Arc<dyn Fn(&str) -> Result<String> + Send + Sync>;

/// Model-dependent maximum batch size resolver attached to [`ApiOverrides`].
#[cfg(feature = "embedding")]
pub(crate) type MaxValuesFn = Arc<dyn Fn(&str) -> Option<usize> + Send + Sync>;

#[derive(Clone)]
pub(crate) enum ApiImpl {
    #[cfg_attr(not(any(test, any_language_protocol)), allow(dead_code))]
    Language(Arc<dyn LanguageProtocol>),
    CustomLanguage(CustomStreamFn),
    #[cfg(feature = "embedding")]
    Embedding(Arc<dyn EmbeddingProtocol>),
    #[cfg(feature = "decision")]
    Decision(Arc<dyn DecisionProtocol>),
    #[cfg(feature = "experimental")]
    Extraction(Arc<dyn ExtractionProtocol>),
    #[cfg(feature = "image")]
    Image(Arc<dyn crate::media::protocol::ImageRouteProtocol>),
    #[cfg(feature = "speech")]
    Speech(Arc<dyn crate::media::speech::SpeechProtocol>),
    #[cfg(feature = "transcription")]
    Transcription(Arc<dyn crate::media::transcription::TranscriptionProtocol>),
    #[cfg(feature = "video")]
    Video(Arc<dyn crate::media::protocol::VideoRouteProtocol>),
}

/// Dynamic per-model native defaults resolver attached to an [`Api`] (e.g. GPT-5 defaults on Azure/Mantle).
pub(crate) type NativeDefaultsResolver = Arc<dyn Fn(&str) -> NativeMap + Send + Sync>;

/// Per-model capability resolver attached to an [`Api`].
pub type ModelCapabilitiesFn = Arc<dyn Fn(&str) -> Capabilities + Send + Sync>;

/// Per-model compatibility resolver attached to an [`Api`].
pub type ModelCompatibilityFn = Arc<dyn Fn(&str) -> Compatibility + Send + Sync>;

/// Per-request header resolver attached to an [`Api`].
pub type RequestHeadersFn = Arc<dyn Fn(&TextRequest) -> BTreeMap<String, String> + Send + Sync>;

/// Host-bound overrides attached to an [`Api`] via [`Api::with`].
#[derive(Clone, Default)]
pub struct ApiOverrides {
    /// Base URL override for outbound requests.
    pub base_url: Option<String>,
    pub(crate) base_url_fn: Option<BaseUrlFn>,
    /// Endpoint path override.
    pub path: Option<String>,
    #[cfg(any(feature = "embedding", feature = "decision", feature = "experimental"))]
    pub(crate) path_fn: Option<PathFn>,
    /// Authentication source override.
    pub auth: Option<AuthSource>,
    #[cfg(feature = "embedding")]
    pub(crate) max_values: Option<MaxValuesFn>,
    /// Key under which provider-specific metadata is stored in `native`.
    pub metadata_key: Option<String>,
    pub(crate) config_error: Option<String>,
    /// HTTP headers associated with the request or response.
    pub headers: BTreeMap<String, String>,
    /// Additional URL query parameters.
    pub query: BTreeMap<String, String>,
    /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
    pub http: HttpOptions,
    /// Model or route capability flags.
    pub capabilities: Capabilities,
    /// Provider wire-compatibility adjustments.
    pub compatibility: Compatibility,
    /// Model capabilities.
    pub model_capabilities: Option<ModelCapabilitiesFn>,
    /// Model compatibility.
    pub model_compatibility: Option<ModelCompatibilityFn>,
    /// Request headers.
    pub request_headers: Option<RequestHeadersFn>,
    pub(crate) native_defaults: NativeMap,
    pub(crate) native_defaults_fn: Option<NativeDefaultsResolver>,
    /// Default top p.
    pub default_top_p: Option<f64>,
}

impl fmt::Debug for ApiOverrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiOverrides")
            .field(
                "base_url",
                &crate::secret::RedactedOptUrl(self.base_url.as_deref()),
            )
            .field("has_base_url_fn", &self.base_url_fn.is_some())
            .field("path", &self.path)
            .field("auth", &self.auth)
            .field("metadata_key", &self.metadata_key)
            .field("headers", &crate::secret::RedactedHeaders(&self.headers))
            .field("query", &crate::secret::RedactedQuery(&self.query))
            .field("capabilities", &self.capabilities)
            .field("compatibility", &self.compatibility)
            .field("native_defaults", &self.native_defaults)
            .field("has_native_defaults_fn", &self.native_defaults_fn.is_some())
            .field("default_top_p", &self.default_top_p)
            .finish()
    }
}

/// Opaque handle to a wire API (`ChatCompletions`, `Responses`, `Messages`, `Gemini`, ...).
///
/// Built-in protocols keep their encode/decode internals modular; users bind them into providers
/// with `Provider::builder(...)` or override per-host settings with [`Api::with`].
#[derive(Clone)]
pub struct Api {
    name: String,
    kind: ApiKind,
    pub(crate) overrides: ApiOverrides,
    pub(crate) implementation: ApiImpl,
}

impl Api {
    /// Construct a language API backed by a built-in or crate-internal [`LanguageProtocol`].
    #[cfg_attr(not(any(test, any_language_protocol)), allow(dead_code))]
    pub(crate) fn language(name: impl Into<String>, protocol: Arc<dyn LanguageProtocol>) -> Self {
        Self {
            name: name.into(),
            kind: ApiKind::Language,
            overrides: ApiOverrides::default(),
            implementation: ApiImpl::Language(protocol),
        }
    }

    /// Construct a custom language API from a single `TextRequest -> EventStream` function.
    pub fn custom_language(
        name: impl Into<String>,
        stream: impl Fn(TextRequest) -> Result<EventStream> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            kind: ApiKind::Language,
            overrides: ApiOverrides::default(),
            implementation: ApiImpl::CustomLanguage(Arc::new(stream)),
        }
    }

    /// Construct an embedding API backed by an [`EmbeddingProtocol`].
    #[cfg(feature = "embedding")]
    pub(crate) fn embedding(name: impl Into<String>, protocol: Arc<dyn EmbeddingProtocol>) -> Self {
        Self {
            name: name.into(),
            kind: ApiKind::Embedding,
            overrides: ApiOverrides::default(),
            implementation: ApiImpl::Embedding(protocol),
        }
    }

    /// Construct a decision API backed by a [`DecisionProtocol`].
    #[cfg(feature = "decision")]
    pub(crate) fn decision(name: impl Into<String>, protocol: Arc<dyn DecisionProtocol>) -> Self {
        Self {
            name: name.into(),
            kind: ApiKind::Decision,
            overrides: ApiOverrides::default(),
            implementation: ApiImpl::Decision(protocol),
        }
    }

    /// Construct an experimental extraction API backed by an [`ExtractionProtocol`].
    #[cfg(feature = "experimental")]
    pub(crate) fn extraction(
        name: impl Into<String>,
        protocol: Arc<dyn ExtractionProtocol>,
    ) -> Self {
        Self {
            name: name.into(),
            kind: ApiKind::Extraction,
            overrides: ApiOverrides::default(),
            implementation: ApiImpl::Extraction(protocol),
        }
    }

    /// Construct a speech API backed by a [`SpeechProtocol`](crate::media::speech::SpeechProtocol).
    #[cfg(feature = "speech")]
    pub(crate) fn speech(
        name: impl Into<String>,
        protocol: Arc<dyn crate::media::speech::SpeechProtocol>,
    ) -> Self {
        Self {
            name: name.into(),
            kind: ApiKind::Speech,
            overrides: ApiOverrides::default(),
            implementation: ApiImpl::Speech(protocol),
        }
    }

    /// Construct a transcription API backed by a [`TranscriptionProtocol`](crate::media::transcription::TranscriptionProtocol).
    #[cfg(feature = "transcription")]
    pub(crate) fn transcription(
        name: impl Into<String>,
        protocol: Arc<dyn crate::media::transcription::TranscriptionProtocol>,
    ) -> Self {
        Self {
            name: name.into(),
            kind: ApiKind::Transcription,
            overrides: ApiOverrides::default(),
            implementation: ApiImpl::Transcription(protocol),
        }
    }

    /// Construct an image API backed by an [`ImageRouteProtocol`].
    #[cfg(feature = "image")]
    pub(crate) fn image(
        name: impl Into<String>,
        protocol: Arc<dyn crate::media::protocol::ImageRouteProtocol>,
    ) -> Self {
        Self {
            name: name.into(),
            kind: ApiKind::Image,
            overrides: ApiOverrides::default(),
            implementation: ApiImpl::Image(protocol),
        }
    }

    /// Construct a video API backed by a [`VideoRouteProtocol`].
    #[cfg(feature = "video")]
    pub(crate) fn video(
        name: impl Into<String>,
        protocol: Arc<dyn crate::media::protocol::VideoRouteProtocol>,
    ) -> Self {
        Self {
            name: name.into(),
            kind: ApiKind::Video,
            overrides: ApiOverrides::default(),
            implementation: ApiImpl::Video(protocol),
        }
    }

    /// Return name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Return kind.
    pub fn kind(&self) -> ApiKind {
        self.kind
    }

    /// Return base URL.
    pub fn base_url(&self) -> Option<&str> {
        self.overrides.base_url.as_deref()
    }

    /// Return metadata key.
    pub fn metadata_key(&self) -> Option<&str> {
        self.overrides.metadata_key.as_deref()
    }

    /// Capability flags for this item.
    pub fn capabilities(&self) -> &Capabilities {
        &self.overrides.capabilities
    }

    /// Wire-compatibility flags for this item.
    pub fn compatibility(&self) -> &Compatibility {
        &self.overrides.compatibility
    }

    /// Media input support declared by this language API, or `None` when undeclared.
    pub fn media(&self) -> Option<crate::MediaSupport> {
        match &self.implementation {
            ApiImpl::Language(p) => p.media_support(),
            _ => None,
        }
    }

    /// Whether this API supports the given compaction mechanism.
    pub fn supports_compaction(&self, mechanism: CompactionMechanism) -> bool {
        match &self.implementation {
            ApiImpl::Language(p) => match p.compaction() {
                Some(c) => match mechanism {
                    CompactionMechanism::Endpoint => c.supports_endpoint(),
                    CompactionMechanism::Trigger => c.supports_trigger(),
                },
                None => false,
            },
            _ => false,
        }
    }

    /// Return a copy of this API with host-specific overrides applied.
    pub fn with(&self, configure: impl FnOnce(&mut ApiOverrides)) -> Self {
        let mut next = self.clone();
        configure(&mut next.overrides);
        next
    }
}

impl fmt::Debug for Api {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Api")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field(
                "base_url",
                &crate::secret::RedactedOptUrl(self.overrides.base_url.as_deref()),
            )
            .finish()
    }
}
