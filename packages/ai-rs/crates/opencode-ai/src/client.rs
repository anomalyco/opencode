//! High-level `Client`, `ClientBuilder`, `RunOptions`, and request compilation / execution.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use bytes::Bytes;
use futures_util::StreamExt;

use crate::api::{ApiImpl, CompiledRequest, LanguageProtocol};
use crate::async_tools::apply_async_tools;
use crate::cost::{body_service_tier, cost_facts_for_tier, estimate_cost};
use crate::error::{AiError, AiErrorReason, Result};
use crate::loop_runner::{
    Collected, LoopOptions, drive_loop, incomplete_answer_error, single_step_stream,
};
use crate::media::job::Clock;
#[cfg(any_queued_media)]
use crate::media::job::SystemClock;
use crate::protocols::prepare::{
    apply_cache_policy, apply_effort_updates, dedupe_request_tools, normalize_tool_history,
    plan_tool_updates, tools_update,
};
use crate::protocols::shared::{flatten_request, join_url, project_tool_schemas};
use crate::provider::AuthSource;
use crate::schema::events::{
    CompactionCheckpointResponse, CompactionMechanism, CompactionResponse, EventStream,
    StreamEvent, TextResponse, UsageCost, UsageCostSource,
};
use crate::schema::media::{MediaAsset, MediaSource};
use crate::schema::messages::{AssistantContentPart, Message, UserContentPart};
use crate::schema::options::{
    CachePolicy, HttpOptions, RequestEncoding, ToolSchemaSanitizer, deep_merge_json,
    format_cache_ttl,
};
use crate::schema::request::Request;
use crate::schema::tools::{ToolChoice, ToolEntry, ToolResultContentPart, ToolResultValue};
use crate::transport::TimedBodyStream;
use crate::transport::sse::{SseOptions, SseStream};
use crate::transport::websocket::{
    FrameStream, WebSocketChannelExchange, WebSocketPool, WebSocketPoolSettings, WebSocketSource,
};

use crate::transport::{
    Continuation, HttpMiddleware, HttpRequest, RequestExecutor, Transport, WebSocketConnector,
    WebSocketOptions,
};

/// Per-call execution options (`middlewares`, `websocket`).
#[derive(Clone, Default)]
pub struct RunOptions {
    /// Per-call HTTP middlewares applied inside any client-wide middlewares.
    pub middlewares: Vec<Arc<dyn HttpMiddleware>>,
    /// Optional WebSocket session routing options.
    pub websocket: Option<WebSocketOptions>,
    pub(crate) continuation: Option<Arc<dyn Continuation>>,
}

impl RunOptions {
    /// Create empty per-call run options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a per-call HTTP middleware.
    pub fn middleware(mut self, middleware: Arc<dyn HttpMiddleware>) -> Self {
        self.middlewares.push(middleware);
        self
    }

    /// Route this call over a WebSocket session.
    pub fn websocket(mut self, options: WebSocketOptions) -> Self {
        self.websocket = Some(options);
        self
    }

    #[cfg(all(test, feature = "anthropic"))]
    pub(crate) fn continuation(mut self, continuation: Arc<dyn Continuation>) -> Self {
        self.continuation = Some(continuation);
        self
    }

    pub(crate) fn merge(mut self, other: RunOptions) -> Self {
        self.middlewares.extend(other.middlewares);
        if other.websocket.is_some() {
            self.websocket = other.websocket;
        }
        if other.continuation.is_some() {
            self.continuation = other.continuation;
        }
        self
    }
}

enum ClientBackend {
    Live {
        executor: RequestExecutor,
        websocket: Option<WebSocketSource>,
        owned_websocket_pool: Option<Arc<WebSocketPool>>,
    },
    #[cfg(feature = "testing")]
    Test(Arc<crate::testing::TestBackend>),
}

struct ClientInner {
    backend: ClientBackend,
    #[cfg(any_queued_media)]
    clock: Arc<dyn Clock>,
    disposed: AtomicBool,
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        if !self.disposed.swap(true, Ordering::SeqCst)
            && let ClientBackend::Live {
                owned_websocket_pool: Some(pool),
                ..
            } = &self.backend
        {
            pool.close_all_sync();
        }
    }
}

/// Configured inference client holding an HTTP executor, middleware chain, injectable clock, and
/// optional WebSocket source.
///
/// Close an owned WebSocket pool explicitly with [`Client::close`]; dropping the last clone of
/// a client also closes any owned pool automatically.
#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

#[cfg(feature = "reqwest-transport")]
impl Default for Client {
    fn default() -> Self {
        Self::default_http()
    }
}

impl Client {
    /// Start configuring a [`Client`].
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    /// Build a client over the default `reqwest` + `rustls` transport.
    #[cfg(feature = "reqwest-transport")]
    pub fn default_http() -> Self {
        Self::builder()
            .transport(Arc::new(
                crate::transport::reqwest_transport::ReqwestTransport::default(),
            ))
            .build()
            .expect("default HTTP client builds")
    }

    #[cfg(feature = "testing")]
    pub(crate) fn from_test_backend(backend: Arc<crate::testing::TestBackend>) -> Self {
        Self {
            inner: Arc::new(ClientInner {
                backend: ClientBackend::Test(backend),
                #[cfg(any_queued_media)]
                clock: Arc::new(SystemClock),
                disposed: AtomicBool::new(false),
            }),
        }
    }

    /// Close this client and any WebSocket pool it owns.
    ///
    /// Consumes this handle so it cannot be reused; any remaining clones observe the closed state
    /// and fail with [`AiErrorReason::InvalidRequest`] (`"client is closed"`). Calling `close`
    /// on another clone is idempotent. Shared pools passed via
    /// [`ClientBuilder::websocket_pool_arc`] are left open for their owner.
    pub async fn close(self) {
        self.inner.disposed.store(true, Ordering::SeqCst);
        if let ClientBackend::Live {
            owned_websocket_pool: Some(pool),
            ..
        } = &self.inner.backend
        {
            pool.close_all().await;
        }
    }

    pub(crate) fn ensure_not_disposed(&self) -> Result<()> {
        if self.inner.disposed.load(Ordering::SeqCst) {
            return Err(AiError::invalid_request("client is closed"));
        }
        Ok(())
    }

    #[cfg(feature = "testing")]
    pub(crate) fn test_backend(&self) -> Option<&Arc<crate::testing::TestBackend>> {
        match &self.inner.backend {
            ClientBackend::Test(backend) => Some(backend),
            ClientBackend::Live { .. } => None,
        }
    }

    #[cfg(any_queued_media)]
    pub(crate) fn clock(&self) -> &Arc<dyn Clock> {
        &self.inner.clock
    }

    /// Access image generation and editing verbs on this client.
    #[cfg(feature = "image")]
    pub fn image(&self) -> crate::media::image::ImageClient<'_> {
        crate::media::image::ImageClient::new(self)
    }

    /// Access video generation verbs on this client.
    #[cfg(feature = "video")]
    pub fn video(&self) -> crate::media::video::VideoClient<'_> {
        crate::media::video::VideoClient::new(self)
    }

    /// Access media asset I/O verbs (`bytes`, `base64`, `data_url`, `chunks`, `materialize`, `file`, `write`).
    pub fn media(&self) -> MediaClient<'_> {
        MediaClient { client: self }
    }

    /// Compile a language [`Request`] into its exact wire [`HttpRequest`] and JSON body without sending it.
    pub fn compile_request(&self, request: &Request) -> Result<CompiledRequest> {
        compile_request_standalone(request)
    }

    /// Execute one raw model call without wrapping `finish.message` (used internally by `stream` and `agent_loop`).
    pub(crate) async fn raw_stream_with(
        &self,
        request: &Request,
        options: RunOptions,
    ) -> Result<EventStream> {
        self.ensure_not_disposed()?;
        #[cfg(feature = "testing")]
        if let ClientBackend::Test(test) = &self.inner.backend {
            let Some(handler) = &test.stream else {
                return Err(crate::testing::TestBackend::not_implemented("stream"));
            };
            let route = format!(
                "{}/{}",
                request.model.provider(),
                request.model.api().name()
            );
            return Ok(require_terminal_event(
                handler(request.clone()).await?,
                route,
            ));
        }
        #[allow(irrefutable_let_patterns)]
        let ClientBackend::Live {
            executor,
            websocket,
            ..
        } = &self.inner.backend
        else {
            unreachable!("handled Test backend above");
        };
        match request.model.api().implementation.clone() {
            ApiImpl::CustomLanguage(custom) => {
                validate_request(request)?;
                let mut resolved = prepare_request(request, None);
                let mut merged_http = resolved.model.http().merge(&resolved.http);
                for (k, v) in resolved.model.headers() {
                    if !merged_http
                        .headers
                        .keys()
                        .any(|hk| hk.eq_ignore_ascii_case(k))
                    {
                        merged_http.headers.insert(k.clone(), v.clone());
                    }
                }
                for (k, v) in resolved.model.query() {
                    merged_http
                        .query
                        .entry(k.clone())
                        .or_insert_with(|| v.clone());
                }
                resolved.http = merged_http;
                validate_request(&resolved)?;
                let pricing = PricingContext::from_request(&resolved, None);
                let route = format!(
                    "{}/{}",
                    resolved.model.provider(),
                    resolved.model.api().name()
                );
                let flat = match flatten_request(&resolved) {
                    std::borrow::Cow::Borrowed(_) => resolved,
                    std::borrow::Cow::Owned(flat) => flat,
                };
                let stream = require_terminal_event(custom(flat)?, route);
                Ok(price_stream(stream, pricing))
            }
            ApiImpl::Language(protocol) => {
                let encoding_mode = if options.websocket.is_some() {
                    BodyEncoding::Deferred
                } else {
                    BodyEncoding::Eager
                };
                let (resolved, mut compiled, pending_encoding) = compile_language_request(
                    request,
                    protocol.as_ref(),
                    AuthResolution::Deferred,
                    encoding_mode,
                )?;
                let merged_http = resolved.model.http().merge(&resolved.http);
                apply_request_auth(&resolved, &merged_http, &mut compiled.http_request).await?;
                let timeouts = merged_http.timeout.unwrap_or_default();
                timeouts.validate()?;
                let pricing = PricingContext::from_request(&resolved, Some(&compiled.body));
                let route = format!(
                    "{}/{}",
                    resolved.model.provider(),
                    resolved.model.api().name()
                );

                if let Some(ws_options) = options.websocket.as_ref() {
                    let Some(ws_source) = websocket.as_ref() else {
                        return Err(AiError::invalid_request(
                            "webSocket: { session } needs a WebSocket pool: Client::builder().websocket_pool() or .websocket_pool_with(...)",
                        ));
                    };
                    if let Some(ws_support) = protocol.websocket_support()
                        && let Some(handshake) = ws_support.prepare_handshake(
                            &compiled.http_request.url,
                            &compiled.http_request.headers,
                            resolved.model.headers(),
                            &merged_http.headers,
                        )?
                    {
                        let driver = (ws_support.make_driver)(compiled.body)?;
                        let executor = executor.clone();
                        let mut http_request = compiled.http_request;
                        let middlewares = options.middlewares.clone();
                        let fallback = Box::new(move || {
                            Box::pin(async move {
                                http_request.apply_encoding(pending_encoding)?;
                                let resp = executor
                                    .execute(http_request, timeouts, &middlewares)
                                    .await?;
                                let sse = SseStream::new(resp.body, SseOptions::default());
                                let frames: FrameStream =
                                    Box::pin(sse.map(|item| item.map(|ev| ev.data)));
                                Ok(frames)
                            })
                                as crate::transport::ws_trait::WsBoxFuture<
                                    'static,
                                    Result<FrameStream>,
                                >
                        });
                        let exchange = WebSocketChannelExchange {
                            handshake,
                            rotate_after: ws_support.rotate_after,
                            fallback,
                            driver,
                            request: Some(resolved.clone()),
                        };
                        let execution = ws_source.execute(ws_options, exchange).await?;
                        let ws_http = execution.http_context();
                        let stream = (ws_support.decode_ws_stream)(&resolved, execution);
                        let guarded = match ws_http {
                            Some(http_ctx) => {
                                crate::api::guard_http_stream(&resolved, stream, http_ctx)
                            }
                            None => require_terminal_event(stream, route),
                        };
                        return Ok(price_stream(guarded, pricing));
                    }
                }

                compiled.http_request.apply_encoding(pending_encoding)?;
                let stream = protocol
                    .execute_stream(&resolved, compiled, executor, timeouts, &options)
                    .await?;
                Ok(price_stream(require_terminal_event(stream, route), pricing))
            }
            #[cfg(any(
                feature = "embedding",
                feature = "decision",
                feature = "experimental",
                feature = "image",
                feature = "speech",
                feature = "transcription",
                feature = "video"
            ))]
            _ => Err(AiError::unsupported(
                "stream",
                format!(
                    "Model `{}` uses `{:?}` API `{}`, not a language API",
                    request.model.id(),
                    request.model.kind(),
                    request.model.api().name()
                ),
            )),
        }
    }

    /// Stream provider-neutral [`StreamEvent`]s for a single model call.
    ///
    /// Await directly (`client.stream(req).await?`) or chain `.middleware(...)` /
    /// `.websocket(...)` before awaiting.
    pub fn stream(&self, request: Request) -> StreamCall<'_> {
        StreamCall {
            client: self,
            request,
            options: RunOptions::default(),
        }
    }

    pub(crate) async fn run_stream(
        &self,
        request: Request,
        options: RunOptions,
    ) -> Result<EventStream> {
        let raw = self.raw_stream_with(&request, options).await?;
        Ok(single_step_stream(raw))
    }

    /// Run one model call and fold its stream into a [`TextResponse`].
    ///
    /// Await directly (`client.generate(req).await?`) or chain `.middleware(...)` /
    /// `.websocket(...)` before awaiting.
    pub fn generate(&self, request: Request) -> GenerateCall<'_> {
        GenerateCall {
            client: self,
            request,
            options: RunOptions::default(),
        }
    }

    pub(crate) async fn run_generate(
        &self,
        request: Request,
        options: RunOptions,
    ) -> Result<TextResponse> {
        self.ensure_not_disposed()?;
        #[cfg(feature = "testing")]
        if let ClientBackend::Test(test) = &self.inner.backend {
            if let Some(handler) = &test.generate {
                return handler(request).await;
            }
            if let Some(stream_handler) = &test.stream {
                let route = format!(
                    "{}/{}",
                    request.model.provider(),
                    request.model.api().name()
                );
                return require_terminal_event(stream_handler(request).await?, route)
                    .collect_response()
                    .await;
            }
            return Err(crate::testing::TestBackend::not_implemented("generate"));
        }
        self.raw_stream_with(&request, options)
            .await?
            .collect_response()
            .await
    }

    /// Run one model call and return its answer text.
    ///
    /// Fails with [`AiErrorReason::Incomplete`] (with [`AiError::partial`] populated) if the model
    /// finishes with any reason other than [`crate::FinishReason::Stop`].
    pub fn text(&self, request: Request) -> TextCall<'_> {
        TextCall {
            client: self,
            request,
            options: RunOptions::default(),
        }
    }

    pub(crate) async fn run_text(&self, request: Request, options: RunOptions) -> Result<String> {
        validate_plain_text_request(&request)?;
        let response = self.run_generate(request, options).await?;
        if let Some(err) = incomplete_answer_error(&response) {
            return Err(err);
        }
        Ok(response.message.text())
    }

    /// Run an agent tool loop: stream model calls, execute client tool calls concurrently between
    /// steps, and end when no client calls remain, `FinishReason::Length` is hit, or `until`
    /// returns `true`.
    ///
    /// Await directly for the [`EventStream`], or call [`.collect().await`](LoopCall::collect) to
    /// fold all steps into a [`Collected`] result in one `.await`.
    pub fn agent_loop(&self, request: Request) -> LoopCall<'_> {
        LoopCall {
            client: self,
            request,
            options: LoopOptions::default(),
        }
    }

    pub(crate) async fn run_agent_loop(
        &self,
        request: Request,
        options: LoopOptions,
    ) -> Result<EventStream> {
        self.ensure_not_disposed()?;
        validate_request(&request)?;
        Ok(drive_loop(self.clone(), request, options))
    }

    /// Whether `request`'s model API supports compaction through `mechanism`.
    pub fn can_compact(&self, request: &Request, mechanism: CompactionMechanism) -> bool {
        request.model.can_compact(mechanism)
    }

    /// Run explicit endpoint compaction (e.g. `POST /responses/compact`), returning a replacement
    /// message window.
    pub fn compact(&self, request: Request) -> CompactCall<'_> {
        CompactCall {
            client: self,
            request,
            options: RunOptions::default(),
        }
    }

    pub(crate) async fn run_compact(
        &self,
        request: Request,
        options: RunOptions,
    ) -> Result<CompactionResponse> {
        self.ensure_not_disposed()?;
        #[cfg(feature = "testing")]
        if let ClientBackend::Test(test) = &self.inner.backend {
            let Some(handler) = &test.compact else {
                return Err(crate::testing::TestBackend::not_implemented("compact"));
            };
            return handler(request).await;
        }
        let executor = self.executor()?;
        let protocol = match request.model.api().implementation.clone() {
            ApiImpl::Language(p) => p,
            _ => {
                return Err(unsupported_compaction(
                    &request,
                    CompactionMechanism::Endpoint,
                ));
            }
        };
        let Some(compaction) = protocol.compaction().filter(|c| c.supports_endpoint()) else {
            return Err(unsupported_compaction(
                &request,
                CompactionMechanism::Endpoint,
            ));
        };
        if let Some(opts) = &request.provider_options {
            opts.validate_for(protocol.id(), request.model.provider().as_str())?;
        }
        let prepared = prepare_request(&request, Some(protocol.as_ref()));
        compaction
            .compact_endpoint(&prepared, executor, &options.middlewares)
            .await
    }

    /// Run trigger compaction (`compaction_trigger`), returning one encrypted checkpoint.
    pub fn compact_checkpoint(&self, request: Request) -> CompactCheckpointCall<'_> {
        CompactCheckpointCall {
            client: self,
            request,
            options: RunOptions::default(),
        }
    }

    pub(crate) async fn run_compact_checkpoint(
        &self,
        request: Request,
        options: RunOptions,
    ) -> Result<CompactionCheckpointResponse> {
        self.ensure_not_disposed()?;
        #[cfg(feature = "testing")]
        if let ClientBackend::Test(test) = &self.inner.backend {
            let Some(handler) = &test.compact_checkpoint else {
                return Err(crate::testing::TestBackend::not_implemented("compact"));
            };
            return handler(request).await;
        }
        #[allow(irrefutable_let_patterns)]
        let ClientBackend::Live {
            executor,
            websocket,
            ..
        } = &self.inner.backend
        else {
            unreachable!("handled Test backend above");
        };
        let protocol = match request.model.api().implementation.clone() {
            ApiImpl::Language(p) => p,
            _ => {
                return Err(unsupported_compaction(
                    &request,
                    CompactionMechanism::Trigger,
                ));
            }
        };
        let Some(compaction) = protocol.compaction().filter(|c| c.supports_trigger()) else {
            return Err(unsupported_compaction(
                &request,
                CompactionMechanism::Trigger,
            ));
        };
        let ws = match options.websocket.as_ref() {
            Some(ws_opts) => {
                let Some(ws_source) = websocket.as_ref() else {
                    return Err(AiError::invalid_request(
                        "webSocket: { session } needs a WebSocket pool: Client::builder().websocket_pool() or .websocket_pool_with(...)",
                    ));
                };
                Some((ws_source, ws_opts))
            }
            None => None,
        };
        if let Some(opts) = &request.provider_options {
            opts.validate_for(protocol.id(), request.model.provider().as_str())?;
        }
        let prepared = prepare_request(&request, Some(protocol.as_ref()));
        compaction
            .compact_trigger(&prepared, executor, &options.middlewares, ws)
            .await
    }

    /// Embed one or more values with an embedding model, splitting automatically when needed.
    #[cfg(feature = "embedding")]
    pub fn embed(&self, request: crate::media::embedding::EmbeddingRequest) -> EmbedCall<'_> {
        EmbedCall {
            client: self,
            request,
            options: RunOptions::default(),
        }
    }

    #[cfg(feature = "embedding")]
    pub(crate) async fn run_embed(
        &self,
        request: crate::media::embedding::EmbeddingRequest,
        options: RunOptions,
    ) -> Result<crate::media::embedding::EmbeddingResponse> {
        self.ensure_not_disposed()?;
        #[cfg(feature = "testing")]
        if let ClientBackend::Test(test) = &self.inner.backend {
            let Some(handler) = &test.embedding else {
                return Err(crate::testing::TestBackend::not_implemented(
                    "embedding.generate",
                ));
            };
            return handler(request).await;
        }
        crate::media::embedding::execute_embedding(self.executor()?, request, options).await
    }

    /// Answer typed predicate, choice, and score questions with a decision model.
    #[cfg(feature = "decision")]
    pub fn decide(&self, request: crate::media::decision::DecisionRequest) -> DecideCall<'_> {
        DecideCall {
            client: self,
            request,
            options: RunOptions::default(),
        }
    }

    #[cfg(feature = "decision")]
    pub(crate) async fn run_decide(
        &self,
        request: crate::media::decision::DecisionRequest,
        options: RunOptions,
    ) -> Result<crate::media::decision::DecisionResponse> {
        self.ensure_not_disposed()?;
        #[cfg(feature = "testing")]
        if let ClientBackend::Test(test) = &self.inner.backend {
            let Some(handler) = &test.decision else {
                return Err(crate::testing::TestBackend::not_implemented(
                    "decision.generate",
                ));
            };
            return handler(request).await;
        }
        crate::media::decision::execute_decision(self.executor()?, request, options).await
    }

    /// Experimental: extract typed fields from text using an extraction model.
    #[cfg(feature = "experimental")]
    pub fn extract(&self, request: crate::media::extraction::ExtractionRequest) -> ExtractCall<'_> {
        ExtractCall {
            client: self,
            request,
            options: RunOptions::default(),
        }
    }

    #[cfg(feature = "experimental")]
    pub(crate) async fn run_extract(
        &self,
        request: crate::media::extraction::ExtractionRequest,
        options: RunOptions,
    ) -> Result<crate::media::extraction::ExtractionResponse> {
        self.ensure_not_disposed()?;
        crate::media::extraction::execute_extraction(self.executor()?, request, options).await
    }

    /// Speech generation operations (`generate`, `stream`).
    #[cfg(feature = "speech")]
    pub fn speech(&self) -> crate::media::speech::SpeechClient<'_> {
        crate::media::speech::SpeechClient::new(self)
    }

    /// Transcription operations (`generate`, `stream`, `start`, `status`, `result`, `cancel`).
    #[cfg(feature = "transcription")]
    pub fn transcription(&self) -> crate::media::transcription::TranscriptionClient<'_> {
        crate::media::transcription::TranscriptionClient::new(self)
    }

    pub(crate) fn executor(&self) -> Result<&RequestExecutor> {
        self.ensure_not_disposed()?;
        match &self.inner.backend {
            ClientBackend::Live { executor, .. } => Ok(executor),
            #[cfg(feature = "testing")]
            ClientBackend::Test(_) => Err(AiError::unsupported(
                "http",
                "TestAI client does not have an HTTP transport",
            )),
        }
    }
}

macro_rules! define_request_call {
    (
        $(#[$meta:meta])*
        pub struct $Name:ident<'a>($Req:ty) -> $Out:ty {
            run = $run_method:ident;
            websocket = true;
        }
    ) => {
        $(#[$meta])*
        #[must_use = "call builders do nothing unless you `.await` them"]
        pub struct $Name<'a> {
            client: &'a Client,
            request: $Req,
            options: RunOptions,
        }

        impl<'a> $Name<'a> {
            /// Attach a per-call HTTP middleware (applied inside client-wide middlewares).
            pub fn middleware(mut self, middleware: Arc<dyn HttpMiddleware>) -> Self {
                self.options = self.options.middleware(middleware);
                self
            }

            /// Route this call over a WebSocket session.
            pub fn websocket(mut self, options: WebSocketOptions) -> Self {
                self.options = self.options.websocket(options);
                self
            }

            /// Merge an existing [`RunOptions`] value into this call.
            pub fn run_options(mut self, options: RunOptions) -> Self {
                self.options = self.options.merge(options);
                self
            }
        }

        impl<'a> std::future::IntoFuture for $Name<'a> {
            type Output = Result<$Out>;
            type IntoFuture = crate::transport::BoxFuture<'a, Self::Output>;

            fn into_future(self) -> Self::IntoFuture {
                Box::pin(self.client.$run_method(self.request, self.options))
            }
        }
    };
    (
        $(#[$meta:meta])*
        pub struct $Name:ident<'a>($Req:ty) -> $Out:ty {
            run = $run_method:ident;
            websocket = false;
        }
    ) => {
        $(#[$meta])*
        #[must_use = "call builders do nothing unless you `.await` them"]
        pub struct $Name<'a> {
            client: &'a Client,
            request: $Req,
            options: RunOptions,
        }

        impl<'a> $Name<'a> {
            /// Attach a per-call HTTP middleware (applied inside client-wide middlewares).
            pub fn middleware(mut self, middleware: Arc<dyn HttpMiddleware>) -> Self {
                self.options = self.options.middleware(middleware);
                self
            }

            /// Merge an existing [`RunOptions`] value into this call.
            pub fn run_options(mut self, options: RunOptions) -> Self {
                self.options = self.options.merge(options);
                self
            }
        }

        impl<'a> std::future::IntoFuture for $Name<'a> {
            type Output = Result<$Out>;
            type IntoFuture = crate::transport::BoxFuture<'a, Self::Output>;

            fn into_future(self) -> Self::IntoFuture {
                Box::pin(self.client.$run_method(self.request, self.options))
            }
        }
    };
}

define_request_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`Client::stream`] and `ai::stream`.
    pub struct StreamCall<'a>(Request) -> EventStream {
        run = run_stream;
        websocket = true;
    }
}

define_request_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`Client::generate`] and `ai::generate`.
    pub struct GenerateCall<'a>(Request) -> TextResponse {
        run = run_generate;
        websocket = true;
    }
}

define_request_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`Client::text`] and `ai::text`.
    pub struct TextCall<'a>(Request) -> String {
        run = run_text;
        websocket = true;
    }
}

define_request_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`Client::compact`] and `ai::compact`.
    pub struct CompactCall<'a>(Request) -> CompactionResponse {
        run = run_compact;
        websocket = false;
    }
}

define_request_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`Client::compact_checkpoint`] and
    /// `ai::compact_checkpoint`.
    pub struct CompactCheckpointCall<'a>(Request) -> CompactionCheckpointResponse {
        run = run_compact_checkpoint;
        websocket = true;
    }
}

#[cfg(feature = "embedding")]
define_request_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`Client::embed`] and [`crate::ai::embed`].
    pub struct EmbedCall<'a>(crate::media::embedding::EmbeddingRequest) -> crate::media::embedding::EmbeddingResponse {
        run = run_embed;
        websocket = false;
    }
}

#[cfg(feature = "decision")]
define_request_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`Client::decide`] and [`crate::ai::decide`].
    pub struct DecideCall<'a>(crate::media::decision::DecisionRequest) -> crate::media::decision::DecisionResponse {
        run = run_decide;
        websocket = false;
    }
}

#[cfg(feature = "experimental")]
define_request_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`Client::extract`] and [`crate::ai::extract`].
    pub struct ExtractCall<'a>(crate::media::extraction::ExtractionRequest) -> crate::media::extraction::ExtractionResponse {
        run = run_extract;
        websocket = false;
    }
}

/// Sub-client for [`MediaAsset`] I/O operations returned by [`Client::media`].
#[derive(Clone, Copy)]
pub struct MediaClient<'a> {
    client: &'a Client,
}

impl<'a> MediaClient<'a> {
    /// Read an asset's decoded bytes (downloads `Url` sources once and caches them).
    pub async fn bytes(&self, asset: &MediaAsset) -> Result<Bytes> {
        asset.bytes(self.client).await
    }

    /// Read an asset's base64 payload.
    pub async fn base64(&self, asset: &MediaAsset) -> Result<String> {
        asset.base64(self.client).await
    }

    /// Read an asset as a `data:<mediaType>;base64,...` URL.
    pub async fn data_url(&self, asset: &MediaAsset) -> Result<String> {
        asset.data_url(self.client).await
    }

    /// Stream an asset's bytes without buffering uncached `Url` downloads.
    pub async fn chunks(&self, asset: &MediaAsset) -> Result<TimedBodyStream> {
        asset.chunks(self.client).await
    }

    /// Materialize a `Url` asset into owned bytes before it expires; inline assets return as-is.
    pub async fn materialize(&self, asset: &MediaAsset) -> Result<MediaAsset> {
        asset.materialize(self.client).await
    }

    /// Asynchronously read a local file into an owned `Bytes` [`MediaAsset`].
    pub async fn file(&self, path: impl AsRef<Path>) -> Result<MediaAsset> {
        self.client.ensure_not_disposed()?;
        MediaAsset::from_file(path).await
    }

    /// Stream an asset's bytes into a file atomically via a temporary sibling file.
    pub async fn write(&self, asset: &MediaAsset, path: impl AsRef<Path>) -> Result<()> {
        asset.write(self.client, path).await
    }
}

/// Fluent [`IntoFuture`] call builder returned by [`Client::agent_loop`].
///
/// Awaiting the builder directly streams [`crate::StreamEvent`]s (`Result<EventStream>`).
/// Call [`.collect().await`](Self::collect) to fold all steps and tool results into a
/// [`Collected`] summary in one `.await`.
#[must_use = "call builders do nothing unless you `.await` them or call `.collect().await`"]
pub struct LoopCall<'a> {
    client: &'a Client,
    request: Request,
    options: LoopOptions,
}

impl<'a> LoopCall<'a> {
    /// Predicate checked after each step that has tool calls; returning `true` ends the loop
    /// without executing those tool calls.
    pub fn until(
        mut self,
        predicate: impl Fn(&crate::loop_runner::LoopState<'_>) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.options = self.options.until(predicate);
        self
    }

    /// Register an additional executable [`crate::Tool`] (e.g. a tool added mid-conversation).
    pub fn tool(mut self, tool: crate::tool::Tool) -> Self {
        self.options = self.options.tool(tool);
        self
    }

    /// Register additional executable [`crate::Tool`]s.
    pub fn tools(mut self, tools: impl IntoIterator<Item = crate::tool::Tool>) -> Self {
        self.options = self.options.tools(tools);
        self
    }

    /// Attach a per-call HTTP middleware to each step in the loop.
    pub fn middleware(mut self, middleware: Arc<dyn HttpMiddleware>) -> Self {
        self.options = self.options.middleware(middleware);
        self
    }

    /// Route each step of the loop over a WebSocket session.
    pub fn websocket(mut self, options: WebSocketOptions) -> Self {
        self.options.run_options = self.options.run_options.websocket(options);
        self
    }

    /// Merge per-call [`RunOptions`] into every step of the loop.
    pub fn run_options(mut self, options: RunOptions) -> Self {
        self.options.run_options = self.options.run_options.merge(options);
        self
    }

    /// Merge a pre-built [`LoopOptions`] configuration into this call.
    pub fn options(mut self, options: LoopOptions) -> Self {
        if options.until.is_some() {
            self.options.until = options.until;
        }
        self.options.extra_tools.extend(options.extra_tools);
        self.options.run_options = self.options.run_options.merge(options.run_options);
        self
    }

    /// Run the agent loop to completion and fold every step, message, tool result, and total usage
    /// into a single [`Collected`] value.
    pub async fn collect(self) -> Result<Collected> {
        let stream = self
            .client
            .run_agent_loop(self.request, self.options)
            .await?;
        stream.collect_loop().await
    }
}

impl<'a> std::future::IntoFuture for LoopCall<'a> {
    type Output = Result<EventStream>;
    type IntoFuture = crate::transport::BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.client.run_agent_loop(self.request, self.options))
    }
}
pub(crate) fn compile_request_standalone(request: &Request) -> Result<CompiledRequest> {
    let protocol = match &request.model.api().implementation {
        ApiImpl::Language(protocol) => protocol.as_ref(),
        ApiImpl::CustomLanguage(_) => {
            return Err(AiError::unsupported(
                "compile_request",
                "Custom language APIs do not expose a compiled HTTP request",
            ));
        }
        #[cfg(any(
            feature = "embedding",
            feature = "decision",
            feature = "experimental",
            feature = "image",
            feature = "speech",
            feature = "transcription",
            feature = "video"
        ))]
        _ => {
            return Err(AiError::unsupported(
                "compile_request",
                "Non-language APIs do not expose a language CompiledRequest",
            ));
        }
    };
    let (_, compiled, _) =
        compile_language_request(request, protocol, AuthResolution::Sync, BodyEncoding::Eager)?;
    Ok(compiled)
}

fn unsupported_compaction(request: &Request, mechanism: CompactionMechanism) -> AiError {
    let (op, label) = match mechanism {
        CompactionMechanism::Endpoint => ("compact", "explicit"),
        CompactionMechanism::Trigger => ("compact.trigger", "trigger"),
    };
    AiError::new(
        AiErrorReason::Unsupported {
            operation: op.into(),
            provider: Some(request.model.provider().to_owned()),
            route: Some(request.model.api().name().to_owned()),
        },
        format!(
            "{}/{} does not support {label} compaction",
            request.model.provider(),
            request.model.api().name()
        ),
    )
}

/// Hand-written builder for [`Client`].
#[derive(Default)]
pub struct ClientBuilder {
    transport: Option<Arc<dyn Transport>>,
    middlewares: Vec<Arc<dyn HttpMiddleware>>,
    websocket: Option<WebSocketSource>,
    websocket_pool_settings: Option<WebSocketPoolSettings>,
    #[cfg(any_queued_media)]
    clock: Option<Arc<dyn Clock>>,
}

impl ClientBuilder {
    /// Set transport.
    pub fn transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Set middleware.
    pub fn middleware(mut self, middleware: Arc<dyn HttpMiddleware>) -> Self {
        self.middlewares.push(middleware);
        self
    }

    /// Set WebSocket connector.
    pub fn websocket_connector(mut self, connector: Arc<dyn WebSocketConnector>) -> Self {
        self.websocket = Some(WebSocketSource::Connector(connector));
        self.websocket_pool_settings = None;
        self
    }

    /// Enable an owned session [`WebSocketPool`] with default settings.
    pub fn websocket_pool(mut self) -> Self {
        self.websocket = None;
        self.websocket_pool_settings = Some(WebSocketPoolSettings::default());
        self
    }

    /// Enable an owned session [`WebSocketPool`] with custom [`WebSocketPoolSettings`].
    pub fn websocket_pool_with(mut self, settings: WebSocketPoolSettings) -> Self {
        self.websocket = None;
        self.websocket_pool_settings = Some(settings);
        self
    }

    /// Attach an externally managed [`WebSocketPool`] shared across clients.
    pub fn websocket_pool_arc(mut self, pool: Arc<WebSocketPool>) -> Self {
        self.websocket = Some(WebSocketSource::Pool(pool));
        self.websocket_pool_settings = None;
        self
    }

    /// Attach an explicit [`WebSocketSource`] (pool or direct connector).
    pub fn websocket_source(mut self, source: WebSocketSource) -> Self {
        self.websocket = Some(source);
        self.websocket_pool_settings = None;
        self
    }

    /// Inject a custom [`Clock`] for deterministic polling, retry backoff, and URL expiry.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        #[cfg(any_queued_media)]
        {
            self.clock = Some(clock);
        }
        #[cfg(not(any_queued_media))]
        {
            let _ = (&mut self, clock);
        }
        self
    }

    /// Build.
    pub fn build(self) -> Result<Client> {
        let transport = match self.transport {
            Some(t) => t,
            None => {
                #[cfg(feature = "reqwest-transport")]
                {
                    Arc::new(crate::transport::reqwest_transport::ReqwestTransport::default())
                }
                #[cfg(not(feature = "reqwest-transport"))]
                {
                    return Err(AiError::invalid_request(
                        "No HTTP transport configured (enable `reqwest-transport` or supply `.transport(...)`)",
                    ));
                }
            }
        };
        let (websocket, owned_websocket_pool) = match (self.websocket, self.websocket_pool_settings)
        {
            (Some(src), _) => (Some(src), None),
            (None, Some(settings)) => {
                let pool = WebSocketPool::new(settings)?;
                (Some(WebSocketSource::Pool(pool.clone())), Some(pool))
            }
            (None, None) => (None, None),
        };
        Ok(Client {
            inner: Arc::new(ClientInner {
                backend: ClientBackend::Live {
                    executor: RequestExecutor::new(transport, self.middlewares),
                    websocket,
                    owned_websocket_pool,
                },
                #[cfg(any_queued_media)]
                clock: self.clock.unwrap_or_else(|| Arc::new(SystemClock)),
                disposed: AtomicBool::new(false),
            }),
        })
    }
}

/// Resolve and apply async auth headers onto `http_request`, letting explicit `http.headers` win.
pub(crate) async fn apply_request_auth(
    request: &Request,
    merged_http: &HttpOptions,
    http_request: &mut HttpRequest,
) -> Result<()> {
    let auth_headers = request
        .model
        .auth()
        .resolve_async(request.model.provider(), request.api_key.as_ref())
        .await?;
    for (k, v) in auth_headers {
        if !merged_http
            .headers
            .keys()
            .any(|hk| hk.eq_ignore_ascii_case(&k))
        {
            http_request.set_header(k, v);
        }
    }
    Ok(())
}

fn validate_request(request: &Request) -> Result<()> {
    for msg in &request.messages {
        match msg {
            Message::User(u) => {
                for part in &u.content {
                    if let UserContentPart::Media(m) = part {
                        check_not_file_uri(&m.media.source)?;
                    }
                }
            }
            Message::Assistant(a) => {
                for part in &a.content {
                    match part {
                        AssistantContentPart::Media(m) => check_not_file_uri(&m.media.source)?,
                        AssistantContentPart::ToolResult(tr) => check_tool_result_uris(&tr.result)?,

                        _ => {}
                    }
                }
            }
            Message::Tool(t) => {
                for tr in &t.content {
                    check_tool_result_uris(&tr.result)?;
                }
            }
            Message::System(_) => {}
        }
    }

    request.validate()?;
    if let Some(ToolChoice::Tool { name, .. }) = &request.tool_choice
        && !is_forceable_name(request, name)
    {
        return Err(AiError::invalid_request(format!(
            "Tool choice names \"{name}\", which is not one of the request's tools"
        )));
    }
    Ok(())
}

fn check_not_file_uri(source: &MediaSource) -> Result<()> {
    let uri = match source {
        MediaSource::Url { url } => Some(url.as_str()),
        MediaSource::Ref { id, .. } => Some(id.as_str()),
        _ => None,
    };
    if let Some(u) = uri
        && u.trim_start().to_ascii_lowercase().starts_with("file:")
    {
        return Err(AiError::invalid_request(
            "Local file references must be read into bytes or base64 before sending",
        ));
    }
    Ok(())
}

fn check_tool_result_uris(result: &ToolResultValue) -> Result<()> {
    if let ToolResultValue::Content { value } = result {
        for item in value {
            if let ToolResultContentPart::File { uri: Some(u), .. } = item
                && u.trim_start().to_ascii_lowercase().starts_with("file:")
            {
                return Err(AiError::invalid_request(
                    "Local file references must be read into bytes or base64 before sending",
                ));
            }
        }
    }
    Ok(())
}
fn is_forceable_name(request: &Request, target: &str) -> bool {
    fn matches_joined(path: &[&str], leaf: &str, sep: u8, target: &str) -> bool {
        let mut rest = target.as_bytes();
        for seg in path {
            let Some(after) = rest.strip_prefix(seg.as_bytes()) else {
                return false;
            };
            let Some(after_sep) = after.strip_prefix(&[sep]) else {
                return false;
            };
            rest = after_sep;
        }
        rest == leaf.as_bytes()
    }

    fn contains_name<'a>(entries: &'a [ToolEntry], path: &mut Vec<&'a str>, target: &str) -> bool {
        for entry in entries {
            match entry {
                ToolEntry::Tool(def) => {
                    if path.is_empty() {
                        if def.name == target {
                            return true;
                        }
                    } else if matches_joined(path, &def.name, b'.', target)
                        || matches_joined(path, &def.name, b'_', target)
                    {
                        return true;
                    }
                }
                ToolEntry::Namespace(ns) => {
                    path.push(&ns.name);
                    let found = contains_name(&ns.tools, path, target);
                    path.pop();
                    if found {
                        return true;
                    }
                }
            }
        }
        false
    }

    let mut path = Vec::new();
    let mut present = contains_name(&request.tools, &mut path, target);
    for msg in &request.messages {
        if let Some(changes) = tools_update(msg) {
            if changes.remove.iter().any(|r| r == target) {
                present = false;
            }
            if contains_name(&changes.add, &mut path, target) {
                present = true;
            }
        }
    }
    present
}

fn inject_reasoning_effort(
    native: &mut serde_json::Map<String, serde_json::Value>,
    effort: &crate::schema::options::ReasoningEffort,
    protocol_id: &str,
) {
    let value = serde_json::Value::String(effort.as_str().to_owned());
    match protocol_id {
        "anthropic-messages" | "alibaba-messages" | "meta-messages" | "zai-messages"
        | "bedrock-converse" => {
            native.insert("effort".to_owned(), value);
        }
        "google-interactions" => {
            native.insert("thinkingLevel".to_owned(), value);
        }
        "gemini" => {
            let entry = native
                .entry("thinkingConfig".to_owned())
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            if let Some(obj) = entry.as_object_mut() {
                obj.insert("thinkingLevel".to_owned(), value);
            }
        }
        _ => {
            native.insert("reasoningEffort".to_owned(), value);
        }
    }
}

fn prepare_request(request: &Request, protocol: Option<&dyn LanguageProtocol>) -> Request {
    let mut resolved = apply_async_tools(
        request,
        protocol.is_some_and(LanguageProtocol::supports_async_tools),
    );
    let defaults = request.model.generation();
    resolved.max_tokens = resolved.max_tokens.or(defaults.max_tokens);
    resolved.temperature = resolved.temperature.or(defaults.temperature);
    resolved.top_p = resolved.top_p.or(defaults.top_p);
    resolved.top_k = resolved.top_k.or(defaults.top_k);
    resolved.frequency_penalty = resolved.frequency_penalty.or(defaults.frequency_penalty);
    resolved.presence_penalty = resolved.presence_penalty.or(defaults.presence_penalty);
    resolved.seed = resolved.seed.or(defaults.seed);
    if resolved.stop.is_none() {
        resolved.stop = defaults.stop.clone();
    }
    let mut effective_native = request.model.native_defaults().clone();
    if let Some(effort) = &request.reasoning_effort {
        inject_reasoning_effort(
            &mut effective_native,
            effort,
            protocol.map_or("", LanguageProtocol::id),
        );
    }
    if let Some(opts) = &request.provider_options {
        deep_merge_json(&mut effective_native, opts.to_wire_map());
    }
    if !resolved.native.is_empty() {
        deep_merge_json(&mut effective_native, resolved.native);
    }
    resolved.native = effective_native;
    if resolved.model.capabilities().temperature == Some(false) {
        resolved.temperature = None;
    }
    if resolved.model.capabilities().top_p == Some(false) {
        resolved.top_p = None;
    }
    if resolved.model.capabilities().top_k == Some(false) {
        resolved.top_k = None;
    }
    resolved.messages = normalize_tool_history(resolved.messages);
    resolved = plan_tool_updates(resolved, protocol);
    dedupe_request_tools(&mut resolved);
    // Custom language APIs convert tool schemas themselves unless the model sets an explicit
    // sanitizer; `Some(None)` skips the model-name fallback while still applying `object_root`.
    let sanitizer = match protocol {
        Some(protocol) => protocol.sanitizer(),
        None => Some(ToolSchemaSanitizer::None),
    };
    project_tool_schemas(&mut resolved, sanitizer);
    resolved = apply_effort_updates(resolved, protocol);
    apply_cache_policy(resolved)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthResolution {
    Sync,
    Deferred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyEncoding {
    Eager,
    Deferred,
}

fn compile_language_request(
    request: &Request,
    protocol: &dyn LanguageProtocol,
    auth_mode: AuthResolution,
    encoding_mode: BodyEncoding,
) -> Result<(Request, CompiledRequest, Option<RequestEncoding>)> {
    let base_url = request.model.require_base_url()?;

    validate_request(request)?;
    if let Some(opts) = &request.provider_options {
        opts.validate_for(protocol.id(), request.model.provider().as_str())?;
    }
    let resolved = prepare_request(request, Some(protocol));

    validate_request(&resolved)?;

    let mut query = resolved.model.query().clone();
    let merged_http = resolved.model.http().merge(&resolved.http);
    query.extend(
        merged_http
            .query
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );

    let mut body = if protocol.supports_namespaces() {
        protocol.encode_request(&resolved)?
    } else {
        protocol.encode_request(&flatten_request(&resolved))?
    };

    merged_http.merge_body_into(&mut body)?;

    let path = resolved
        .model
        .api()
        .overrides
        .path
        .clone()
        .unwrap_or_else(|| protocol.request_path(&resolved, &body));
    let url = join_url(base_url, &path, &query)?;

    let bytes = serde_json::to_vec(&body).map_err(|err| {
        AiError::invalid_request(format!("Failed to serialize request body: {err}"))
    })?;

    let mut http_request = HttpRequest::new("POST", url);
    http_request.set_header("content-type", "application/json");
    for (k, v) in protocol.fixed_headers() {
        http_request.set_header(*k, *v);
    }
    if let Some(resolve_headers) = &resolved.model.api().overrides.request_headers {
        for (k, v) in resolve_headers(&resolved) {
            http_request.set_header(k, v);
        }
    }
    for (k, v) in resolved.model.headers() {
        http_request.set_header(k.clone(), v.clone());
    }
    if auth_mode == AuthResolution::Sync
        && let Some((auth_header, auth_value)) = resolved
            .model
            .auth()
            .resolve(resolved.model.provider(), resolved.api_key.as_ref())?
    {
        http_request.set_header(auth_header, auth_value);
    }
    for (k, v) in &merged_http.headers {
        http_request.set_header(k.clone(), v.clone());
    }
    for (k, v) in protocol.extra_headers(&resolved, &body, &http_request.headers) {
        http_request.set_header(k, v);
    }
    http_request.body = Some(Bytes::from(bytes));
    // Defer compression on WebSocket calls until HTTP fallback unless custom auth (e.g. SigV4)
    // must inspect/sign the finalized compressed body and `content-encoding` header.
    let pending_encoding = if encoding_mode == BodyEncoding::Deferred
        && !matches!(resolved.model.auth(), AuthSource::Custom(_))
    {
        http_request.validate_encoding(merged_http.encoding)?;
        merged_http.encoding
    } else {
        http_request.apply_encoding(merged_http.encoding)?;
        None
    };
    resolved
        .model
        .auth()
        .apply_custom(&mut http_request, resolved.api_key.as_ref())?;

    let compiled = CompiledRequest {
        api: resolved.model.api().name().to_owned(),
        protocol: protocol.id().to_owned(),
        http_request,
        body,
    };
    Ok((resolved, compiled, pending_encoding))
}

enum TerminalGuardPhase {
    Streaming(EventStream),
    AfterFinish(EventStream),
    Done,
}

fn validate_plain_text_request(request: &Request) -> Result<()> {
    let detail = if !request.tools.is_empty() {
        Some("takes plain input without `tools`")
    } else if request.tool_choice.is_some() {
        Some("takes plain input without `tool_choice`")
    } else if request
        .messages
        .iter()
        .any(|m| tools_update(m).is_some_and(|u| !u.add.is_empty()))
    {
        Some("cannot declare tools in `messages` (`Message::tools`)")
    } else {
        None
    };
    match detail {
        Some(detail) => Err(AiError::invalid_request(format!(
            "Client::text {detail}; use `generate`, `stream`, or `agent_loop` instead"
        ))),
        None => Ok(()),
    }
}

// Mirror `@opencode/ai`'s `requireTerminalEvent`: fail with `IncompleteStream` if a stream ends
// before `Finish`, and reject any non-`Raw` event emitted after `Finish`.
pub(crate) fn require_terminal_event(stream: EventStream, route: String) -> EventStream {
    let initial = (TerminalGuardPhase::Streaming(stream), route);
    EventStream::new(futures_util::stream::unfold(
        initial,
        |(phase, route)| async move {
            match phase {
                TerminalGuardPhase::Done => None,
                TerminalGuardPhase::Streaming(mut inner) => match inner.next().await {
                    Some(Ok(event @ StreamEvent::Finish(_))) => {
                        Some((Ok(event), (TerminalGuardPhase::AfterFinish(inner), route)))
                    }
                    Some(Ok(event)) => {
                        Some((Ok(event), (TerminalGuardPhase::Streaming(inner), route)))
                    }
                    Some(Err(err)) => Some((Err(err), (TerminalGuardPhase::Done, route))),
                    None => Some((
                        Err(AiError::incomplete_stream(
                            "The provider response ended unexpectedly.",
                        )),
                        (TerminalGuardPhase::Done, route),
                    )),
                },
                TerminalGuardPhase::AfterFinish(mut inner) => match inner.next().await {
                    Some(Ok(event @ StreamEvent::Raw(_))) => {
                        Some((Ok(event), (TerminalGuardPhase::AfterFinish(inner), route)))
                    }
                    Some(Ok(_)) => Some((
                        Err(AiError::invalid_output(
                            route.clone(),
                            "Provider emitted event after the terminal finish event",
                            None,
                        )),
                        (TerminalGuardPhase::Done, route),
                    )),
                    Some(Err(err)) => Some((Err(err), (TerminalGuardPhase::Done, route))),
                    None => None,
                },
            }
        },
    ))
}

struct PricingContext {
    model: crate::provider::Model,
    service_tier: Option<String>,
    cache_ttl: Option<String>,
}

impl PricingContext {
    fn from_request(
        request: &Request,
        body: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Option<Self> {
        request.model.cost()?;
        Some(Self {
            model: request.model.clone(),
            service_tier: body.and_then(body_service_tier).map(str::to_owned),
            cache_ttl: request
                .cache
                .as_ref()
                .and_then(CachePolicy::ttl)
                .map(format_cache_ttl),
        })
    }
}

// A host's reported charge wins (including 0); without one, a model with prices gets its estimate
// when its usage arrives.
fn price_stream(stream: EventStream, pricing: Option<PricingContext>) -> EventStream {
    let Some(pricing) = pricing else {
        return stream;
    };
    EventStream::new(stream.map(move |item| {
        item.map(|mut event| {
            let usage = match &mut event {
                StreamEvent::StepFinish(step) => step.usage.as_mut(),
                StreamEvent::Finish(finish) => finish.usage.as_mut(),
                _ => None,
            };
            if let Some(usage) = usage
                && usage.cost.is_none()
                && let Some(cost) = pricing.model.cost()
            {
                let facts = cost_facts_for_tier(
                    usage,
                    pricing.service_tier.as_deref(),
                    SystemTime::now(),
                    pricing.cache_ttl.as_deref(),
                );
                usage.cost = Some(UsageCost {
                    usd: estimate_cost(cost, usage, &facts),
                    source: UsageCostSource::Estimate,
                });
            }
            event
        })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Api;
    use crate::provider::Provider;
    use crate::schema::events::{
        FinishEvent, RawEvent, StreamEvent, TextDeltaEvent, TextStartEvent,
    };
    use crate::schema::finish::{FinishDetails, FinishReason};

    fn custom_model(events: Vec<StreamEvent>) -> crate::provider::Model {
        let api = Api::custom_language("stub", move |_| {
            Ok(EventStream::new(futures_util::stream::iter(
                events.clone().into_iter().map(Ok),
            )))
        });
        Provider::builder("stub")
            .api(api)
            .build()
            .unwrap()
            .try_model("m")
            .unwrap()
    }

    fn finish_event() -> StreamEvent {
        StreamEvent::Finish(FinishEvent {
            finish: FinishDetails::new(FinishReason::Stop),
            usage: None,
            message: None,
            native: None,
        })
    }

    #[tokio::test]
    async fn generate_rejects_non_raw_event_after_finish_and_allows_raw() {
        let client = Client::default();

        let bad_model = custom_model(vec![
            StreamEvent::TextStart(TextStartEvent {
                id: "t1".into(),
                native: None,
            }),
            StreamEvent::TextDelta(TextDeltaEvent {
                id: "t1".into(),
                text: "hi".into(),
                native: None,
            }),
            finish_event(),
            StreamEvent::TextDelta(TextDeltaEvent {
                id: "t1".into(),
                text: "late".into(),
                native: None,
            }),
        ]);
        let err = client
            .generate(Request::prompt(bad_model, "hello"))
            .await
            .expect_err("expected post-finish event to fail");
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

        let raw_model = custom_model(vec![
            StreamEvent::TextStart(TextStartEvent {
                id: "t1".into(),
                native: None,
            }),
            StreamEvent::TextDelta(TextDeltaEvent {
                id: "t1".into(),
                text: "hi".into(),
                native: None,
            }),
            finish_event(),
            StreamEvent::Raw(RawEvent {
                data: serde_json::json!("[DONE]"),
            }),
        ]);
        let resp = client
            .generate(Request::prompt(raw_model, "hello"))
            .await
            .expect("trailing raw event should succeed");
        assert_eq!(resp.message.text(), "hi");
        assert_eq!(resp.finish.reason, FinishReason::Stop);
    }

    #[test]
    fn prepare_request_dedupes_sibling_tools_last_wins() {
        use crate::provider::ModelDefinition;
        use crate::schema::messages::SystemMessage;
        use crate::schema::options::{Capabilities, ToolUpdateKind};
        use crate::schema::tools::{ToolChanges, ToolDefinition, ToolEntry, ToolNamespace};

        struct StubProto(&'static [ToolUpdateKind]);
        impl LanguageProtocol for StubProto {
            fn id(&self) -> &'static str {
                "stub"
            }
            fn path(&self) -> &'static str {
                "/stub"
            }
            fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
                self.0
            }
            fn encode_request(
                &self,
                _: &Request,
            ) -> Result<serde_json::Map<String, serde_json::Value>> {
                Ok(serde_json::Map::new())
            }
            fn decode_stream(
                &self,
                _: &Request,
                _: crate::transport::ExecutedResponse,
            ) -> EventStream {
                unreachable!()
            }
        }

        let tool = |name: &str, desc: &str| -> ToolEntry {
            ToolDefinition::new(name, desc, serde_json::json!({"type": "object"})).into()
        };
        fn desc(entry: &ToolEntry) -> &str {
            match entry {
                ToolEntry::Tool(d) => d.description.as_str(),
                ToolEntry::Namespace(n) => n.description.as_deref().unwrap_or(""),
            }
        }

        let api = Api::language("stub", Arc::new(StubProto(&[ToolUpdateKind::Add])));
        let provider = Provider::builder("stub")
            .base_url("https://example.invalid")
            .api(api)
            .build()
            .unwrap();
        let model = provider
            .try_model_with(
                "m",
                ModelDefinition::default().capabilities(Capabilities {
                    tool_updates: Some(vec![ToolUpdateKind::Add]),
                    ..Capabilities::default()
                }),
            )
            .unwrap();

        let ns_v1 = ToolEntry::Namespace(
            ToolNamespace::new("a", [tool("old", "old")]).description("ns-v1"),
        );
        let ns_v2 = ToolEntry::Namespace(
            ToolNamespace::new("a", [tool("x", "x1"), tool("y", "y1"), tool("x", "x2")])
                .description("ns-v2"),
        );
        let mut req = Request::messages(
            model,
            vec![
                Message::user("hi"),
                Message::System(SystemMessage {
                    content: Vec::new(),
                    effort: None,
                    tools: Some(ToolChanges {
                        add: vec![tool("u", "u1"), tool("v", "v1"), tool("u", "u2")],
                        remove: Vec::new(),
                    }),
                }),
            ],
        );
        req.tools = vec![
            tool("a", "a1"),
            tool("b", "b1"),
            ns_v1,
            tool("a", "a2"),
            ns_v2,
        ];

        let prepared = prepare_request(&req, Some(&StubProto(&[ToolUpdateKind::Add])));
        let summary: Vec<(&str, &str, &str)> = prepared
            .tools
            .iter()
            .map(|e| (e.kind_tag(), e.name(), desc(e)))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("tool", "a", "a2"),
                ("tool", "b", "b1"),
                ("namespace", "a", "ns-v2"),
            ]
        );
        let ToolEntry::Namespace(ns) = &prepared.tools[2] else {
            panic!("expected namespace");
        };
        let nested: Vec<(&str, &str)> = ns.tools.iter().map(|e| (e.name(), desc(e))).collect();
        assert_eq!(nested, vec![("x", "x2"), ("y", "y1")]);

        let add = prepared
            .messages
            .iter()
            .find_map(|m| match m {
                Message::System(s) => s.tools.as_ref().map(|t| &t.add),
                _ => None,
            })
            .expect("system tool update kept");
        let add_summary: Vec<(&str, &str)> = add.iter().map(|e| (e.name(), desc(e))).collect();
        assert_eq!(add_summary, vec![("u", "u2"), ("v", "v1")]);
    }

    #[cfg(feature = "all-providers")]
    #[tokio::test]
    async fn include_raw_does_not_yield_raw_after_step_error() {
        use crate::protocols::{
            anthropic_messages::AnthropicMessagesProtocol,
            bedrock_converse::BedrockConverseProtocol, cohere_chat::CohereChatProtocol,
            gemini::GeminiProtocol, google_interactions::GoogleInteractionsProtocol,
            mistral_chat::MistralChatProtocol, venice_chat::VeniceChatProtocol,
        };
        use crate::transport::ExecutedResponse;
        use crate::transport::aws_eventstream::encode_frame;
        use bytes::Bytes;

        let make_resp = |payload: Vec<u8>| ExecutedResponse {
            url: "https://example.invalid/v1/stream".to_owned(),
            status: 200,
            headers: std::collections::BTreeMap::new(),
            body: Box::pin(futures_util::stream::iter(vec![Ok(Bytes::from(payload))])),
        };

        let bedrock_err = encode_frame(
            &[
                (":message-type", "exception"),
                (":exception-type", "validationException"),
                (":content-type", "application/json"),
            ],
            br#"{"message":"boom"}"#,
        );

        let cases: Vec<(&str, Box<dyn LanguageProtocol>, Vec<u8>)> = vec![
            (
                "anthropic",
                Box::new(AnthropicMessagesProtocol),
                b"data: []\n\n".to_vec(),
            ),
            ("bedrock", Box::new(BedrockConverseProtocol), bedrock_err),
            (
                "cohere",
                Box::new(CohereChatProtocol),
                b"data: []\n\n".to_vec(),
            ),
            ("gemini", Box::new(GeminiProtocol), b"data: []\n\n".to_vec()),
            (
                "google_interactions",
                Box::new(GoogleInteractionsProtocol),
                b"data: []\n\n".to_vec(),
            ),
            (
                "mistral",
                Box::new(MistralChatProtocol),
                b"data: []\n\n".to_vec(),
            ),
            (
                "venice",
                Box::new(VeniceChatProtocol),
                b"data: {\"error\":\"boom\"}\n\n".to_vec(),
            ),
        ];

        for (name, proto, payload) in cases {
            let model = custom_model(Vec::new());
            let mut req = Request::prompt(model, "hi");
            req.include_raw = true;
            let mut stream = proto.decode_stream(&req, make_resp(payload));
            let first = stream.next().await;
            assert!(
                matches!(first, Some(Err(_))),
                "{name}: expected first item to be Err, got {first:?}"
            );
            let second = stream.next().await;
            assert!(
                second.is_none(),
                "{name}: expected stream to end after Err, got {second:?}"
            );
        }
    }

    #[cfg(feature = "openai")]
    #[tokio::test]
    async fn websocket_handshake_omits_default_content_type() {
        use crate::transport::ws_trait::{
            WebSocketChannel, WebSocketConnector, WebSocketHandshake, WebSocketOptions, WsBoxFuture,
        };
        use std::sync::Mutex;

        struct CaptureConnector(Mutex<Vec<WebSocketHandshake>>);
        impl WebSocketConnector for CaptureConnector {
            fn connect(
                &self,
                _session: &str,
                handshake: WebSocketHandshake,
            ) -> WsBoxFuture<'_, Result<Box<dyn WebSocketChannel>>> {
                self.0.lock().unwrap().push(handshake);
                Box::pin(async { Err(AiError::invalid_request("stop")) })
            }
        }

        let connector = Arc::new(CaptureConnector(Mutex::new(Vec::new())));
        let client = Client::builder()
            .websocket_source(WebSocketSource::Connector(connector.clone()))
            .build()
            .unwrap();
        let model = crate::providers::openai::OpenAi::from_env()
            .api_key("test")
            .base_url("http://127.0.0.1:1/v1")
            .model("gpt-5.4");

        let _ = client
            .stream(Request::prompt(model.clone(), "hi"))
            .websocket(WebSocketOptions::session("s1"))
            .await;

        let mut explicit = Request::prompt(model.clone(), "hi");
        explicit
            .http
            .headers
            .insert("Content-Type".into(), "application/custom+json".into());
        let _ = client
            .stream(explicit.clone())
            .websocket(WebSocketOptions::session("s2"))
            .await;

        let _ = client
            .compact_checkpoint(Request::prompt(model, "hi"))
            .websocket(WebSocketOptions::session("s3"))
            .await;
        let _ = client
            .compact_checkpoint(explicit)
            .websocket(WebSocketOptions::session("s4"))
            .await;

        let captured = connector.0.lock().unwrap();
        assert_eq!(captured.len(), 4);
        assert!(
            !captured[0].headers.contains_key("content-type"),
            "unexpected content-type on WS handshake: {:?}",
            captured[0].headers
        );
        assert_eq!(
            captured[1].headers.get("content-type").map(String::as_str),
            Some("application/custom+json")
        );
        assert_eq!(captured[2], captured[0]);
        assert_eq!(captured[3], captured[1]);
    }

    #[cfg(feature = "openai")]
    #[tokio::test]
    async fn websocket_protocol_support_hooks_gate_url_and_headers() {
        use std::collections::BTreeMap;
        use std::sync::Mutex;

        use serde_json::Value;

        use crate::api::{Api, CompactionProtocol, LanguageProtocol, WebSocketProtocolSupport};
        use crate::protocols::openai_responses::{
            OpenAiResponsesProtocol, WEBSOCKET_PROTOCOL_HEADER,
        };
        use crate::provider::Provider;
        use crate::transport::ws_trait::{
            WebSocketChannel, WebSocketConnector, WebSocketHandshake, WebSocketOptions, WsBoxFuture,
        };
        use crate::transport::{BoxFuture, ExecutedResponse, HttpResponse, TransportError};

        struct HookedProtocol {
            allow_ws: bool,
        }
        impl LanguageProtocol for HookedProtocol {
            fn id(&self) -> &'static str {
                OpenAiResponsesProtocol.id()
            }
            fn path(&self) -> &'static str {
                OpenAiResponsesProtocol.path()
            }
            fn websocket_support(&self) -> Option<WebSocketProtocolSupport> {
                let allow_ws = self.allow_ws;
                let mut support = OpenAiResponsesProtocol.websocket_support()?;
                support.enabled =
                    Some(Box::new(move |url| allow_ws && url.starts_with("https://")));
                support.url = Some(Box::new(|url| format!("{url}?ws=1")));
                support.headers = Some(Box::new(|headers| {
                    headers.remove("x-drop");
                    headers.insert("x-keep".into(), "overridden".into());
                    headers.insert("X-Added".into(), "yes".into());
                    headers.insert("Content-Length".into(), "999".into());
                }));
                Some(support)
            }
            fn compaction(&self) -> Option<Arc<dyn CompactionProtocol>> {
                OpenAiResponsesProtocol.compaction()
            }
            fn encode_request(&self, request: &Request) -> Result<serde_json::Map<String, Value>> {
                OpenAiResponsesProtocol.encode_request(request)
            }
            fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
                OpenAiResponsesProtocol.decode_stream(request, response)
            }
        }

        #[derive(Default)]
        struct CaptureWs(Mutex<Vec<WebSocketHandshake>>);
        impl WebSocketConnector for CaptureWs {
            fn connect(
                &self,
                _session: &str,
                handshake: WebSocketHandshake,
            ) -> WsBoxFuture<'_, Result<Box<dyn WebSocketChannel>>> {
                self.0.lock().unwrap().push(handshake);
                Box::pin(async { Err(AiError::invalid_request("stop")) })
            }
        }

        #[derive(Default)]
        struct CaptureHttp(Mutex<Vec<String>>);
        impl Transport for CaptureHttp {
            fn send(
                &self,
                req: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                self.0.lock().unwrap().push(req.url);
                Box::pin(async {
                    Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: Box::pin(futures_util::stream::empty()),
                    })
                })
            }
        }

        let make_model = |allow_ws: bool| {
            let api = Api::language("responses", Arc::new(HookedProtocol { allow_ws })).with(|o| {
                o.base_url = Some("https://example.test/v1".into());
            });
            Provider::builder("hooked")
                .api(api)
                .header("x-drop", "gone")
                .header("x-keep", "orig")
                .build()
                .unwrap()
                .try_model("gpt-5.4")
                .unwrap()
        };

        let ws = Arc::new(CaptureWs::default());
        let http = Arc::new(CaptureHttp::default());
        let client = Client::builder()
            .transport(http.clone())
            .websocket_connector(ws.clone())
            .build()
            .unwrap();

        let enabled_model = make_model(true);
        let _ = client
            .stream(Request::prompt(enabled_model.clone(), "hi"))
            .websocket(WebSocketOptions::session("s1"))
            .await;
        let _ = client
            .compact_checkpoint(Request::prompt(enabled_model, "hi"))
            .websocket(WebSocketOptions::session("s2"))
            .await;

        let disabled_model = make_model(false);
        let _ = client
            .stream(Request::prompt(disabled_model.clone(), "hi"))
            .websocket(WebSocketOptions::session("s3"))
            .await;
        let _ = client
            .compact_checkpoint(Request::prompt(disabled_model, "hi"))
            .websocket(WebSocketOptions::session("s4"))
            .await;

        let handshakes = ws.0.lock().unwrap();
        assert_eq!(handshakes.len(), 2);
        for hs in handshakes.iter() {
            assert_eq!(hs.url, "wss://example.test/v1/responses?ws=1");
            assert!(!hs.headers.contains_key("x-drop"));
            assert!(!hs.headers.contains_key("content-length"));
            assert!(!hs.headers.contains_key("content-type"));
            assert_eq!(
                hs.headers.get("x-keep").map(String::as_str),
                Some("overridden")
            );
            assert_eq!(hs.headers.get("x-added").map(String::as_str), Some("yes"));
        }
        assert_eq!(
            *http.0.lock().unwrap(),
            vec![
                "https://example.test/v1/responses".to_owned(),
                "https://example.test/v1/responses".to_owned(),
            ]
        );

        // OpenAI Responses sets `openai-beta` by default and preserves a caller-supplied value.
        let oai = OpenAiResponsesProtocol.websocket_support().unwrap();
        let empty = BTreeMap::new();
        let default_hs = oai
            .prepare_handshake(
                "https://api.openai.com/v1/responses",
                &empty,
                &empty,
                &empty,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            default_hs.headers.get("openai-beta").map(String::as_str),
            Some(WEBSOCKET_PROTOCOL_HEADER)
        );
        let mut custom = BTreeMap::new();
        custom.insert("OpenAI-Beta".into(), "custom=2".into());
        let custom_hs = oai
            .prepare_handshake(
                "https://api.openai.com/v1/responses",
                &custom,
                &empty,
                &empty,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            custom_hs.headers.get("openai-beta").map(String::as_str),
            Some("custom=2")
        );
    }

    #[cfg(feature = "openai")]
    #[tokio::test]
    async fn websocket_defers_body_encoding_until_http_fallback() {
        use std::collections::BTreeMap;
        use std::io::Read;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::protocols::openai_responses::OpenAiResponsesProtocol;
        use crate::transport::ws_trait::{
            WebSocketChannel, WebSocketConnector, WebSocketHandshake, WebSocketOptions, WsBoxFuture,
        };
        use crate::transport::{BoxFuture, HttpResponse, TransportError};

        fn gunzip(bytes: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(bytes)
                .read_to_end(&mut out)
                .unwrap();
            out
        }

        #[derive(Default)]
        struct FailingWs(AtomicUsize);
        impl WebSocketConnector for FailingWs {
            fn connect(
                &self,
                _session: &str,
                _handshake: WebSocketHandshake,
            ) -> WsBoxFuture<'_, Result<Box<dyn WebSocketChannel>>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Err(AiError::invalid_request("ws unavailable")) })
            }
        }

        #[derive(Default)]
        struct CaptureHttp(Mutex<Vec<HttpRequest>>);
        impl Transport for CaptureHttp {
            fn send(
                &self,
                req: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                self.0.lock().unwrap().push(req);
                Box::pin(async {
                    Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: Box::pin(futures_util::stream::empty()),
                    })
                })
            }
        }

        let provider = crate::providers::openai::OpenAi::from_env()
            .api_key("test")
            .base_url("https://example.test/v1");
        let mut req = Request::prompt(provider.model("gpt-5.4"), "hello websocket");
        req.http = HttpOptions::default().encoding(RequestEncoding::Gzip);

        // Deferred compilation leaves the HTTP body uncompressed for non-custom auth.
        let (_, compiled, pending) = compile_language_request(
            &req,
            &OpenAiResponsesProtocol,
            AuthResolution::Deferred,
            BodyEncoding::Deferred,
        )
        .unwrap();
        assert_eq!(pending, Some(RequestEncoding::Gzip));
        assert!(
            !compiled
                .http_request
                .headers
                .contains_key("content-encoding")
        );
        assert_eq!(
            compiled.http_request.body.as_deref(),
            Some(serde_json::to_vec(&compiled.body).unwrap().as_slice())
        );

        // Standalone compile_request still compresses eagerly.
        let eager = compile_request_standalone(&req).unwrap();
        assert_eq!(
            eager
                .http_request
                .headers
                .get("content-encoding")
                .map(String::as_str),
            Some("gzip")
        );

        // HTTP fallback and non-WS-capable protocols both compress the body before sending.
        let ws = Arc::new(FailingWs::default());
        let http = Arc::new(CaptureHttp::default());
        let client = Client::builder()
            .transport(http.clone())
            .websocket_pool_with(WebSocketPoolSettings::new().connector(ws.clone()))
            .build()
            .unwrap();

        let _ = client
            .stream(req.clone())
            .websocket(WebSocketOptions::session("fallback"))
            .await
            .unwrap();

        let mut chat_req = Request::prompt(provider.chat("gpt-4.1-mini"), "hello chat");
        chat_req.http = HttpOptions::default().encoding(RequestEncoding::Gzip);
        let _ = client
            .stream(chat_req)
            .websocket(WebSocketOptions::session("no-ws-protocol"))
            .await
            .unwrap();

        let sent = http.0.lock().unwrap().clone();
        assert_eq!(sent.len(), 2);
        for sent_req in &sent {
            assert_eq!(
                sent_req.headers.get("content-encoding").map(String::as_str),
                Some("gzip")
            );
            let decoded: serde_json::Value =
                serde_json::from_slice(&gunzip(sent_req.body.as_deref().unwrap())).unwrap();
            assert!(decoded.get("model").is_some());
        }

        // Custom auth (e.g. SigV4) still sees the compressed body and content-encoding header.
        let seen = Arc::new(Mutex::new(None));
        let seen_clone = Arc::clone(&seen);
        let signed_provider = crate::providers::openai::OpenAi::from_env()
            .base_url("https://example.test/v1")
            .auth(AuthSource::custom(move |r, _| {
                *seen_clone.lock().unwrap() =
                    Some((r.headers.get("content-encoding").cloned(), r.body.clone()));
                Ok(())
            }));
        let mut signed_req = Request::prompt(signed_provider.model("gpt-5.4"), "hello signed");
        signed_req.http = HttpOptions::default().encoding(RequestEncoding::Gzip);
        let _ = client
            .stream(signed_req)
            .websocket(WebSocketOptions::session("signed"))
            .await
            .unwrap();
        let (seen_enc, seen_body) = seen.lock().unwrap().clone().expect("custom auth ran");
        assert_eq!(seen_enc.as_deref(), Some("gzip"));
        let last_sent = http.0.lock().unwrap().last().unwrap().clone();
        assert_eq!(seen_body, last_sent.body);
        assert_eq!(
            last_sent
                .headers
                .get("content-encoding")
                .map(String::as_str),
            Some("gzip")
        );

        // Without the `zstd` feature, Zstd is still rejected up front before opening a socket.
        #[cfg(not(feature = "zstd"))]
        {
            let connects_before = ws.0.load(Ordering::SeqCst);
            let mut zstd_req = Request::prompt(provider.model("gpt-5.4"), "hello zstd");
            zstd_req.http = HttpOptions::default().encoding(RequestEncoding::Zstd);
            let err = client
                .stream(zstd_req)
                .websocket(WebSocketOptions::session("zstd"))
                .await
                .err()
                .expect("expected InvalidRequest for disabled zstd");
            assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
            assert_eq!(ws.0.load(Ordering::SeqCst), connects_before);
        }
    }

    fn sample_model_cost() -> crate::schema::options::ModelCost {
        serde_json::from_value(serde_json::json!({
            "text": {
                "input": { "price": 3, "cache": { "read": 0.3, "write": { "5m": 3.75, "1h": 6 } } },
                "output": { "price": 15 }
            },
            "multipliers": [
                { "when": { "serviceTier": { "equals": "priority" } }, "factor": { "text": 2 } }
            ]
        }))
        .unwrap()
    }

    fn custom_model_with_cost(
        events: Vec<StreamEvent>,
        cost: Option<crate::schema::options::ModelCost>,
    ) -> crate::provider::Model {
        let api = Api::custom_language("stub", move |_| {
            Ok(EventStream::new(futures_util::stream::iter(
                events.clone().into_iter().map(Ok),
            )))
        });
        Provider::builder("stub")
            .api(api)
            .build()
            .unwrap()
            .try_model_with(
                "m",
                crate::provider::ModelDefinition {
                    cost,
                    ..crate::provider::ModelDefinition::default()
                },
            )
            .unwrap()
    }

    #[tokio::test]
    async fn estimates_usage_cost_on_step_finish_and_finish_with_cache_ttl() {
        use std::time::Duration;

        use crate::schema::events::{StepFinishEvent, Usage};
        use crate::schema::options::CachePolicyObject;

        let usage = Usage {
            input_tokens: Some(1_000_000),
            cache_write_input_tokens: Some(1_000_000),
            ..Usage::default()
        };
        let model = custom_model_with_cost(
            vec![
                StreamEvent::StepFinish(StepFinishEvent {
                    index: 0,
                    finish: FinishDetails::new(FinishReason::Stop),
                    usage: Some(usage.clone()),
                    native: None,
                }),
                StreamEvent::Finish(FinishEvent {
                    finish: FinishDetails::new(FinishReason::Stop),
                    usage: Some(usage),
                    message: None,
                    native: None,
                }),
            ],
            Some(sample_model_cost()),
        );
        let req = Request::prompt(model, "hi").cache(CachePolicy::Custom(CachePolicyObject {
            ttl: Some(Duration::from_secs(3600)),
            ..CachePolicyObject::default()
        }));
        let mut stream = Client::default().stream(req).await.unwrap();
        let mut seen = Vec::new();
        while let Some(event) = stream.next().await {
            match event.unwrap() {
                StreamEvent::StepFinish(step) => seen.push(step.usage.unwrap().cost.unwrap()),
                StreamEvent::Finish(finish) => seen.push(finish.usage.unwrap().cost.unwrap()),
                _ => {}
            }
        }
        assert_eq!(seen.len(), 2);
        for cost in seen {
            assert_eq!(cost.source, UsageCostSource::Estimate);
            assert!((cost.usd - 6.0).abs() < 1e-9, "got {}", cost.usd);
        }
    }

    #[tokio::test]
    async fn preserves_provider_reported_zero_cost_and_skips_when_model_has_no_cost() {
        use crate::schema::events::Usage;

        let client = Client::default();

        let zero_model = custom_model_with_cost(
            vec![StreamEvent::Finish(FinishEvent {
                finish: FinishDetails::new(FinishReason::Stop),
                usage: Some(Usage {
                    input_tokens: Some(1_000_000),
                    cost: Some(UsageCost {
                        usd: 0.0,
                        source: UsageCostSource::Provider,
                    }),
                    ..Usage::default()
                }),
                message: None,
                native: None,
            })],
            Some(sample_model_cost()),
        );
        let zero_resp = client
            .generate(Request::prompt(zero_model, "hi"))
            .await
            .unwrap();
        assert_eq!(
            zero_resp.usage.unwrap().cost,
            Some(UsageCost {
                usd: 0.0,
                source: UsageCostSource::Provider,
            })
        );

        let unpriced_model = custom_model_with_cost(
            vec![StreamEvent::Finish(FinishEvent {
                finish: FinishDetails::new(FinishReason::Stop),
                usage: Some(Usage {
                    input_tokens: Some(1_000_000),
                    ..Usage::default()
                }),
                message: None,
                native: None,
            })],
            None,
        );
        let unpriced_resp = client
            .generate(Request::prompt(unpriced_model, "hi"))
            .await
            .unwrap();
        assert_eq!(unpriced_resp.usage.unwrap().cost, None);
    }

    #[tokio::test]
    async fn estimates_usage_cost_using_compiled_body_service_tier() {
        use std::collections::BTreeMap;

        use futures_util::future::BoxFuture;

        use crate::schema::events::Usage;
        use crate::transport::{HttpResponse, TransportError};

        struct PriorityProto;
        impl LanguageProtocol for PriorityProto {
            fn id(&self) -> &'static str {
                "priority-stub"
            }
            fn path(&self) -> &'static str {
                "/stub"
            }
            fn encode_request(
                &self,
                _: &Request,
            ) -> Result<serde_json::Map<String, serde_json::Value>> {
                let mut body = serde_json::Map::new();
                body.insert("service_tier".into(), "priority".into());
                Ok(body)
            }
            fn decode_stream(
                &self,
                _: &Request,
                _: crate::transport::ExecutedResponse,
            ) -> EventStream {
                EventStream::new(futures_util::stream::iter([Ok(StreamEvent::Finish(
                    FinishEvent {
                        finish: FinishDetails::new(FinishReason::Stop),
                        usage: Some(Usage {
                            input_tokens: Some(1_000_000),
                            ..Usage::default()
                        }),
                        message: None,
                        native: None,
                    },
                ))]))
            }
        }

        struct OkTransport;
        impl Transport for OkTransport {
            fn send(
                &self,
                _: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                Box::pin(async {
                    Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: Box::pin(futures_util::stream::empty()),
                    })
                })
            }
        }

        let model = Provider::builder("stub")
            .base_url("https://example.invalid")
            .api(Api::language("priority-stub", Arc::new(PriorityProto)))
            .build()
            .unwrap()
            .try_model_with(
                "m",
                crate::provider::ModelDefinition {
                    cost: Some(sample_model_cost()),
                    ..crate::provider::ModelDefinition::default()
                },
            )
            .unwrap();
        let client = Client::builder()
            .transport(Arc::new(OkTransport))
            .build()
            .unwrap();
        let resp = client.generate(Request::prompt(model, "hi")).await.unwrap();
        let cost = resp.usage.unwrap().cost.unwrap();
        assert_eq!(cost.source, UsageCostSource::Estimate);
        assert!((cost.usd - 6.0).abs() < 1e-9, "got {}", cost.usd);
    }

    #[test]
    fn prepare_request_merges_model_generation_defaults_with_precedence() {
        use crate::provider::ModelDefinition;
        use crate::schema::options::{Capabilities, GenerationOptions};

        struct NoopProto;
        impl LanguageProtocol for NoopProto {
            fn id(&self) -> &'static str {
                "noop"
            }
            fn path(&self) -> &'static str {
                "/v1/chat"
            }
            fn encode_request(
                &self,
                _request: &Request,
            ) -> Result<serde_json::Map<String, serde_json::Value>> {
                Ok(serde_json::Map::new())
            }
            fn decode_stream(
                &self,
                _request: &Request,
                _response: crate::transport::ExecutedResponse,
            ) -> EventStream {
                unreachable!()
            }
        }

        let api = Api::language("noop", Arc::new(NoopProto)).with(|o| {
            o.default_top_p = Some(0.95);
        });
        let provider = Provider::builder("stub")
            .base_url("https://example.invalid")
            .api(api)
            .catalog_model(
                "noop",
                "m",
                ModelDefinition::default().generation(
                    GenerationOptions::new()
                        .max_tokens(100)
                        .temperature(0.8)
                        .top_k(40)
                        .frequency_penalty(0.1)
                        .presence_penalty(0.2)
                        .seed(7)
                        .stop(["catalog"]),
                ),
            )
            .build()
            .unwrap();

        // API default_top_p < catalog_model < explicit ModelDefinition.
        let model = provider
            .try_model_with(
                "m",
                ModelDefinition::default().generation(
                    GenerationOptions::new()
                        .max_tokens(200)
                        .temperature(0.5)
                        .stop(["model"]),
                ),
            )
            .unwrap();
        assert_eq!(model.default_top_p(), Some(0.95));

        let from_defaults =
            prepare_request(&Request::prompt(model.clone(), "hi"), Some(&NoopProto));
        assert_eq!(from_defaults.max_tokens, Some(200));
        assert_eq!(from_defaults.temperature, Some(0.5));
        assert_eq!(from_defaults.top_p, Some(0.95));
        assert_eq!(from_defaults.top_k, Some(40));
        assert_eq!(from_defaults.frequency_penalty, Some(0.1));
        assert_eq!(from_defaults.presence_penalty, Some(0.2));
        assert_eq!(from_defaults.seed, Some(7));
        assert_eq!(from_defaults.stop, Some(vec!["model".to_owned()]));

        // ModelDefinition top_p overrides API default_top_p, and request wins per field (including empty stop).
        let model_top_p = provider
            .try_model_with(
                "m",
                ModelDefinition::default().generation(GenerationOptions::new().top_p(0.7)),
            )
            .unwrap();
        assert_eq!(model_top_p.default_top_p(), Some(0.7));

        let req = Request::prompt(model_top_p, "hi")
            .max_tokens(300)
            .temperature(0.2)
            .top_p(0.6)
            .top_k(10)
            .frequency_penalty(0.3)
            .presence_penalty(0.4)
            .seed(42)
            .stop(Vec::<String>::new());
        let overridden = prepare_request(&req, Some(&NoopProto));
        assert_eq!(overridden.max_tokens, Some(300));
        assert_eq!(overridden.temperature, Some(0.2));
        assert_eq!(overridden.top_p, Some(0.6));
        assert_eq!(overridden.top_k, Some(10));
        assert_eq!(overridden.frequency_penalty, Some(0.3));
        assert_eq!(overridden.presence_penalty, Some(0.4));
        assert_eq!(overridden.seed, Some(42));
        assert_eq!(overridden.stop, Some(Vec::new()));

        // Unsupported sampling capabilities strip merged model defaults while keeping other defaults.
        let restricted = provider
            .try_model_with(
                "m",
                ModelDefinition::default()
                    .capabilities(Capabilities {
                        temperature: Some(false),
                        top_p: Some(false),
                        top_k: Some(false),
                        ..Capabilities::default()
                    })
                    .generation(
                        GenerationOptions::new()
                            .max_tokens(50)
                            .temperature(0.5)
                            .top_p(0.8)
                            .top_k(20),
                    ),
            )
            .unwrap();
        let stripped = prepare_request(&Request::prompt(restricted, "hi"), Some(&NoopProto));
        assert_eq!(stripped.temperature, None);
        assert_eq!(stripped.top_p, None);
        assert_eq!(stripped.top_k, None);
        assert_eq!(stripped.max_tokens, Some(50));
        assert_eq!(stripped.seed, Some(7));
    }

    #[test]
    fn join_url_replaces_existing_query_param_without_duplicates() {
        let mut query = std::collections::BTreeMap::new();
        query.insert("deployment".to_owned(), "private".to_owned());
        let url = join_url(
            "https://gateway.example/v1",
            "/chat/completions?deployment=old&keep=1",
            &query,
        )
        .unwrap();
        assert_eq!(
            url,
            "https://gateway.example/v1/chat/completions?keep=1&deployment=private"
        );
    }

    #[tokio::test]
    async fn custom_language_runs_prepare_request() {
        use std::sync::Mutex;

        use crate::provider::ModelDefinition;
        use crate::schema::options::{Capabilities, GenerationOptions};
        use crate::schema::tools::ToolDefinition;

        let seen: Arc<Mutex<Option<Request>>> = Arc::new(Mutex::new(None));
        let seen_clone = seen.clone();
        let api = Api::custom_language("capture", move |req| {
            *seen_clone.lock().unwrap() = Some(req);
            Ok(EventStream::new(futures_util::stream::iter([Ok(
                finish_event(),
            )])))
        });
        let provider = Provider::builder("custom")
            .header("x-provider", "p")
            .header("x-model", "provider")
            .header("x-case", "provider")
            .query_param("p", "1")
            .query_param("q", "provider")
            .api(api)
            .build()
            .unwrap();

        let mut model_http = HttpOptions::default();
        model_http.headers.insert("x-model".into(), "1".into());
        model_http.headers.insert("X-Case".into(), "model".into());
        model_http.headers.insert("x-shared".into(), "model".into());
        model_http.query.insert("q".into(), "model".into());

        // Name contains "kimi" to verify custom APIs skip the model-name schema sanitizer fallback
        // while still applying `object_root`.
        let model = provider
            .try_model_with(
                "kimi-custom",
                ModelDefinition::default()
                    .generation(GenerationOptions::new().max_tokens(128).temperature(0.7))
                    .capabilities(Capabilities {
                        temperature: Some(false),
                        ..Capabilities::default()
                    })
                    .http(model_http),
            )
            .unwrap();

        let raw_enum_schema = serde_json::json!({
            "type": "object",
            "properties": { "mode": { "enum": ["a", "b"] } },
        });
        let mut req_http = HttpOptions::default();
        req_http.headers.insert("x-req".into(), "2".into());
        req_http.headers.insert("x-shared".into(), "req".into());
        req_http.query.insert("r".into(), "2".into());

        let req = Request::prompt(model, "hi")
            .tools([
                ToolDefinition::new("plain", "empty root", serde_json::json!({})),
                ToolDefinition::new("rich", "unsanitized", raw_enum_schema.clone()),
            ])
            .temperature(0.3)
            .http(req_http);

        Client::default().generate(req).await.unwrap();

        let prepared = seen.lock().unwrap().take().expect("custom API called");
        assert_eq!(prepared.max_tokens, Some(128));
        assert_eq!(prepared.temperature, None);

        // Provider/API headers and query merge under model HTTP options, then request HTTP options.
        let hdr = |k: &str| prepared.http.headers.get(k).map(String::as_str);
        assert_eq!(hdr("x-provider"), Some("p"));
        assert_eq!(hdr("x-model"), Some("1"));
        assert_eq!(hdr("X-Case"), Some("model"));
        assert_eq!(hdr("x-case"), None);
        assert_eq!(hdr("x-req"), Some("2"));
        assert_eq!(hdr("x-shared"), Some("req"));
        let qp = |k: &str| prepared.http.query.get(k).map(String::as_str);
        assert_eq!(
            (qp("p"), qp("q"), qp("r")),
            (Some("1"), Some("model"), Some("2"))
        );

        // `object_root` runs, while the `kimi` model-name sanitizer fallback is skipped.
        let ToolEntry::Tool(plain) = &prepared.tools[0] else {
            panic!("expected plain tool");
        };
        assert_eq!(plain.input_schema, serde_json::json!({"type": "object"}));
        let ToolEntry::Tool(rich) = &prepared.tools[1] else {
            panic!("expected rich tool");
        };
        assert_eq!(rich.input_schema, raw_enum_schema);
    }

    #[tokio::test]
    async fn custom_language_enforces_terminal_event() {
        use crate::error::ProviderProblem;

        let client = Client::default();

        // Missing Finish fails directly on `raw_stream_with` (not only in `single_step_stream`).
        let unfinished = custom_model(vec![StreamEvent::TextDelta(TextDeltaEvent {
            id: "t1".into(),
            text: "hi".into(),
            native: None,
        })]);
        let mut raw = client
            .raw_stream_with(
                &Request::prompt(unfinished.clone(), "hello"),
                RunOptions::default(),
            )
            .await
            .unwrap();
        assert!(matches!(
            raw.next().await,
            Some(Ok(StreamEvent::TextDelta(_)))
        ));
        let err = raw
            .next()
            .await
            .expect("expected terminal error")
            .expect_err("expected IncompleteStream");
        assert!(matches!(
            err.reason(),
            AiErrorReason::Provider {
                problem: ProviderProblem::IncompleteStream,
                ..
            }
        ));
        assert!(raw.next().await.is_none());

        // `client.stream` also surfaces `IncompleteStream`.
        let mut stream = client
            .stream(Request::prompt(unfinished, "hello"))
            .await
            .unwrap();
        assert!(matches!(
            stream.next().await,
            Some(Ok(StreamEvent::TextDelta(_)))
        ));
        let err = stream
            .next()
            .await
            .expect("expected terminal error")
            .expect_err("expected IncompleteStream");
        assert!(matches!(
            err.reason(),
            AiErrorReason::Provider {
                problem: ProviderProblem::IncompleteStream,
                ..
            }
        ));

        // Non-raw event after Finish fails even in `agent_loop` (which consumes `raw_stream_with`).
        let trailing = custom_model(vec![
            StreamEvent::TextDelta(TextDeltaEvent {
                id: "t1".into(),
                text: "hi".into(),
                native: None,
            }),
            finish_event(),
            StreamEvent::TextDelta(TextDeltaEvent {
                id: "t1".into(),
                text: "late".into(),
                native: None,
            }),
        ]);
        let err = client
            .agent_loop(Request::prompt(trailing, "hello"))
            .collect()
            .await
            .expect_err("expected post-finish event to fail in agent_loop");
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

        // Trailing Raw events after Finish remain allowed.
        let trailing_raw = custom_model(vec![
            StreamEvent::TextDelta(TextDeltaEvent {
                id: "t1".into(),
                text: "hi".into(),
                native: None,
            }),
            finish_event(),
            StreamEvent::Raw(RawEvent {
                data: serde_json::json!("[DONE]"),
            }),
        ]);
        let mut raw = client
            .raw_stream_with(
                &Request::prompt(trailing_raw, "hello"),
                RunOptions::default(),
            )
            .await
            .unwrap();
        let mut count = 0;
        while let Some(item) = raw.next().await {
            item.expect("trailing raw event should succeed");
            count += 1;
        }
        assert_eq!(count, 3);
    }

    #[tokio::test]
    async fn language_api_enforces_terminal_guard_and_attaches_http_context() {
        use std::collections::BTreeMap;

        use serde_json::{Map, Value};

        use crate::error::{HttpContext, ProviderProblem};
        use crate::transport::{BoxFuture, ExecutedResponse, HttpResponse, TransportError};

        enum Mode {
            Truncated,
            TrailingNonRaw,
            TrailingRaw,
            MidStreamErrorNoHttp,
            MidStreamErrorWithHttp,
        }

        struct StubProtocol(Mode);
        impl LanguageProtocol for StubProtocol {
            fn id(&self) -> &'static str {
                "stub-lang"
            }
            fn path(&self) -> &'static str {
                "/messages"
            }
            fn encode_request(&self, _request: &Request) -> Result<Map<String, Value>> {
                Ok(Map::new())
            }
            fn decode_stream(
                &self,
                _request: &Request,
                _response: ExecutedResponse,
            ) -> EventStream {
                let items: Vec<Result<StreamEvent>> = match self.0 {
                    Mode::Truncated => vec![Ok(StreamEvent::TextDelta(TextDeltaEvent {
                        id: "t1".into(),
                        text: "hi".into(),
                        native: None,
                    }))],
                    Mode::TrailingNonRaw => vec![
                        Ok(finish_event()),
                        Ok(StreamEvent::TextDelta(TextDeltaEvent {
                            id: "t1".into(),
                            text: "late".into(),
                            native: None,
                        })),
                    ],
                    Mode::TrailingRaw => vec![
                        Ok(finish_event()),
                        Ok(StreamEvent::Raw(RawEvent {
                            data: serde_json::json!("[DONE]"),
                        })),
                    ],
                    Mode::MidStreamErrorNoHttp => vec![Err(AiError::new(
                        AiErrorReason::Provider {
                            problem: ProviderProblem::Internal,
                            retry_after: None,
                        },
                        "boom",
                    ))],
                    Mode::MidStreamErrorWithHttp => vec![Err(AiError::new(
                        AiErrorReason::Provider {
                            problem: ProviderProblem::Internal,
                            retry_after: None,
                        },
                        "hop boom",
                    )
                    .with_http(Some(HttpContext {
                        status: 503,
                        url: "https://hop2.example/messages".into(),
                        headers: BTreeMap::new(),
                    })))],
                };
                EventStream::new(futures_util::stream::iter(items))
            }
        }

        struct OkTransport;
        impl Transport for OkTransport {
            fn send(
                &self,
                _req: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                Box::pin(async {
                    let mut headers = BTreeMap::new();
                    headers.insert("x-request-id".into(), "req-42".into());
                    Ok(HttpResponse {
                        status: 200,
                        headers,
                        body: Box::pin(futures_util::stream::empty()),
                    })
                })
            }
        }

        let make_model = |mode: Mode| {
            let api = Api::language("messages", Arc::new(StubProtocol(mode))).with(|o| {
                o.base_url = Some("https://example.test/v1".into());
            });
            Provider::builder("stub")
                .api(api)
                .build()
                .unwrap()
                .try_model("m")
                .unwrap()
        };

        let client = Client::builder()
            .transport(Arc::new(OkTransport))
            .build()
            .unwrap();

        // Truncated raw stream fails with IncompleteStream and carries HttpContext.
        let mut raw = client
            .raw_stream_with(
                &Request::prompt(make_model(Mode::Truncated), "hi"),
                RunOptions::default(),
            )
            .await
            .unwrap();
        assert!(raw.next().await.unwrap().is_ok());
        let err = raw
            .next()
            .await
            .expect("expected terminal error")
            .expect_err("expected IncompleteStream");
        assert!(matches!(
            err.reason(),
            AiErrorReason::Provider {
                problem: ProviderProblem::IncompleteStream,
                ..
            }
        ));
        assert_eq!(err.status(), Some(200));
        assert_eq!(
            err.http()
                .and_then(|h| h.headers.get("x-request-id"))
                .map(String::as_str),
            Some("req-42")
        );

        // Trailing non-Raw event fails with InvalidOutput in generate and agent_loop.
        let err = client
            .generate(Request::prompt(make_model(Mode::TrailingNonRaw), "hi"))
            .await
            .expect_err("expected InvalidOutput in generate");
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
        assert_eq!(err.status(), Some(200));

        let err = client
            .agent_loop(Request::prompt(make_model(Mode::TrailingNonRaw), "hi"))
            .collect()
            .await
            .expect_err("expected InvalidOutput in agent_loop");
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

        // Trailing Raw event remains allowed.
        client
            .generate(Request::prompt(make_model(Mode::TrailingRaw), "hi"))
            .await
            .expect("trailing raw event should succeed");

        // Mid-stream error without HttpContext gets response HttpContext attached.
        let err = client
            .generate(Request::prompt(
                make_model(Mode::MidStreamErrorNoHttp),
                "hi",
            ))
            .await
            .expect_err("expected mid-stream error");
        assert_eq!(err.status(), Some(200));

        // Mid-stream error that already carries HttpContext keeps its own.
        let err = client
            .generate(Request::prompt(
                make_model(Mode::MidStreamErrorWithHttp),
                "hi",
            ))
            .await
            .expect_err("expected mid-stream error");
        assert_eq!(err.status(), Some(503));
    }

    #[tokio::test]
    async fn text_rejects_tools_before_sending() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::schema::tools::{ToolChanges, ToolDefinition};

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let api = Api::custom_language("stub", move |_| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            Ok(EventStream::new(futures_util::stream::iter([Ok(
                finish_event(),
            )])))
        });
        let model = Provider::builder("stub")
            .api(api)
            .build()
            .unwrap()
            .try_model("m")
            .unwrap();
        let client = Client::default();
        let def = ToolDefinition::new("ping", "ping", serde_json::json!({"type": "object"}));

        let err = client
            .text(Request::prompt(model.clone(), "hi").tool(def.clone()))
            .await
            .expect_err("tools must be rejected");
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));

        let err = client
            .text(Request::prompt(model.clone(), "hi").tool_choice(ToolChoice::auto()))
            .await
            .expect_err("tool_choice must be rejected");
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));

        let err = client
            .text(Request::messages(
                model.clone(),
                vec![
                    Message::tools(ToolChanges::new().add([def])),
                    Message::user("hi"),
                ],
            ))
            .await
            .expect_err("Message::tools with add must be rejected");
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));

        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Remove-only Message::tools does not declare new tools and is allowed.
        let out = client
            .text(Request::messages(
                model,
                vec![
                    Message::tools(ToolChanges::new().remove(["ping"])),
                    Message::user("hi"),
                ],
            ))
            .await
            .expect("remove-only Message::tools should succeed");
        assert_eq!(out, "");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn flattens_namespaced_tools_history_and_choice_on_flat_protocols() {
        use crate::schema::messages::{AssistantMessage, ToolCallPart, ToolResultPart};
        use crate::schema::tools::{ToolDefinition, ToolNamespace};

        let mut apis: Vec<(&str, Api)> = Vec::new();
        #[cfg(proto_anthropic_messages)]
        apis.push(("anthropic", crate::protocols::anthropic_messages::api()));
        #[cfg(feature = "amazon-bedrock")]
        apis.push(("bedrock", crate::protocols::bedrock_converse::api()));
        #[cfg(feature = "cohere")]
        apis.push(("cohere", crate::protocols::cohere_chat::api()));
        #[cfg(feature = "google")]
        {
            apis.push(("gemini", crate::protocols::gemini::api()));
            apis.push((
                "google-interactions",
                crate::protocols::google_interactions::api(),
            ));
        }
        #[cfg(any(feature = "mistral", feature = "google-vertex"))]
        apis.push(("mistral", crate::protocols::mistral_chat::api()));
        #[cfg(proto_openai_chat)]
        apis.push(("openai-chat", crate::protocols::openai_chat::api()));
        #[cfg(proto_open_responses)]
        apis.push(("open-responses", crate::protocols::open_responses::api()));

        let make_req = |model: crate::provider::Model| {
            Request::messages(
                model,
                vec![
                    Message::user("Look up a customer"),
                    Message::assistant(AssistantMessage::new(vec![
                        AssistantContentPart::ToolCall(
                            ToolCallPart::new("call_1", "lookup", serde_json::json!({}))
                                .namespace("crm"),
                        ),
                    ])),
                    Message::tool(
                        ToolResultPart::new("call_1", "lookup", ToolResultValue::text("Ada"))
                            .namespace("crm"),
                    ),
                    Message::user("Again"),
                ],
            )
            .tools([ToolNamespace::new(
                "crm",
                [ToolDefinition::new(
                    "lookup",
                    "Look up",
                    serde_json::json!({}),
                )],
            )
            .description("CRM tools")])
            .tool_choice(ToolChoice::tool("crm.lookup"))
        };

        for (label, api) in apis {
            let model = Provider::builder("custom")
                .base_url("https://example.invalid/v1")
                .auth(crate::provider::AuthSource::None)
                .api(api)
                .build()
                .unwrap()
                .try_model("test-model")
                .unwrap();
            let compiled = compile_request_standalone(&make_req(model))
                .unwrap_or_else(|err| panic!("{label} failed to compile: {err}"));
            let json = serde_json::to_string(&compiled.body).unwrap();
            assert!(json.contains("crm_lookup"), "{label}: {json}");
            assert!(!json.contains("crm.lookup"), "{label}: {json}");
            assert!(!json.contains("\"name\":\"lookup\""), "{label}: {json}");
            assert!(!json.contains("\"namespace\":\"crm\""), "{label}: {json}");
        }

        // OpenAI Responses (and Azure wrapping it) keep native namespaces.
        #[cfg(feature = "openai-responses")]
        {
            let model = Provider::builder("openai")
                .base_url("https://example.invalid/v1")
                .auth(crate::provider::AuthSource::None)
                .api(crate::protocols::openai_responses::api())
                .build()
                .unwrap()
                .try_model("gpt-5")
                .unwrap();
            let compiled = compile_request_standalone(&make_req(model)).unwrap();
            assert_eq!(compiled.body["tools"][0]["type"], "namespace");
            let json = serde_json::to_string(&compiled.body).unwrap();
            assert!(json.contains("\"namespace\":\"crm\""), "{json}");
        }
        #[cfg(feature = "azure")]
        {
            let model = crate::providers::Azure::resource("demo")
                .api_key("unused")
                .build()
                .unwrap()
                .responses("gpt-5");
            let compiled = compile_request_standalone(&make_req(model)).unwrap();
            assert_eq!(compiled.body["tools"][0]["type"], "namespace");
            let json = serde_json::to_string(&compiled.body).unwrap();
            assert!(json.contains("\"namespace\":\"crm\""), "{json}");
        }
    }

    #[cfg(proto_openai_chat)]
    #[test]
    fn flattens_forced_choice_only_when_it_names_a_namespaced_tool() {
        use crate::schema::tools::{ToolDefinition, ToolNamespace};

        let model = Provider::builder("openai")
            .base_url("https://example.invalid/v1")
            .auth(crate::provider::AuthSource::None)
            .api(crate::protocols::openai_chat::api())
            .build()
            .unwrap()
            .try_model("gpt-4o-mini")
            .unwrap();
        let choose = |name: &str| {
            compile_request_standalone(
                &Request::prompt(model.clone(), "Hi")
                    .tools([
                        ToolEntry::from(ToolDefinition::new(
                            "foo_bar",
                            "Top level",
                            serde_json::json!({}),
                        )),
                        ToolEntry::from(
                            ToolNamespace::new(
                                "crm",
                                [ToolDefinition::new(
                                    "customer.lookup",
                                    "Look up",
                                    serde_json::json!({}),
                                )],
                            )
                            .description("CRM tools"),
                        ),
                    ])
                    .tool_choice(ToolChoice::tool(name)),
            )
        };

        let compiled = choose("crm.customer.lookup").unwrap();
        assert_eq!(
            compiled.body["tool_choice"],
            serde_json::json!({
                "type": "function",
                "function": { "name": "crm_customer.lookup" },
            })
        );

        let err = choose("foo.bar").expect_err("unknown dotted name must fail");
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
        assert_eq!(
            err.message(),
            "Tool choice names \"foo.bar\", which is not one of the request's tools"
        );
    }

    #[cfg(proto_anthropic_messages)]
    #[test]
    fn flattens_forced_choice_and_removals_for_tool_update_namespace() {
        use crate::provider::ModelDefinition;
        use crate::schema::options::{Capabilities, ToolUpdateKind};
        use crate::schema::tools::{ToolChanges, ToolDefinition, ToolNamespace};

        let model = Provider::builder("anthropic")
            .base_url("https://api.anthropic.test/v1")
            .auth(crate::provider::AuthSource::None)
            .api(crate::protocols::anthropic_messages::api())
            .build()
            .unwrap()
            .try_model_with(
                "claude-opus-5",
                ModelDefinition::default().capabilities(Capabilities {
                    tool_updates: Some(vec![
                        ToolUpdateKind::Add,
                        ToolUpdateKind::Remove,
                        ToolUpdateKind::Replace,
                    ]),
                    ..Capabilities::default()
                }),
            )
            .unwrap();
        let def = |name: &str| ToolDefinition::new(name, name, serde_json::json!({}));
        let compiled = compile_request_standalone(
            &Request::messages(
                model,
                vec![
                    Message::user("Hi"),
                    Message::tools(
                        ToolChanges::new()
                            .add([ToolNamespace::new("crm", [def("lookup"), def("delete")])]),
                    ),
                    Message::user("Drop delete"),
                    Message::tools(
                        ToolChanges::new().add([ToolNamespace::new("crm", [def("lookup")])]),
                    ),
                    Message::user("Look up a customer"),
                ],
            )
            .tool_choice(ToolChoice::tool("crm.lookup")),
        )
        .unwrap();
        assert_eq!(
            compiled.body["tool_choice"],
            serde_json::json!({ "type": "tool", "name": "crm_lookup" })
        );
        let json = serde_json::to_string(&compiled.body).unwrap();
        assert!(json.contains("\"type\":\"tool_removal\""), "{json}");
        assert!(json.contains("\"name\":\"crm_delete\""), "{json}");
    }

    #[tokio::test]
    async fn custom_language_flattens_namespaced_tools() {
        use std::sync::Mutex;

        use crate::schema::messages::{AssistantMessage, ToolCallPart, ToolResultPart};
        use crate::schema::tools::{ToolDefinition, ToolNamespace};

        let seen: Arc<Mutex<Option<Request>>> = Arc::new(Mutex::new(None));
        let seen_clone = seen.clone();
        let model = Provider::builder("custom")
            .api(Api::custom_language("capture", move |req| {
                *seen_clone.lock().unwrap() = Some(req);
                Ok(EventStream::new(futures_util::stream::iter([Ok(
                    finish_event(),
                )])))
            }))
            .build()
            .unwrap()
            .try_model("m")
            .unwrap();

        let req = Request::messages(
            model,
            vec![
                Message::user("hi"),
                Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
                    ToolCallPart::new("c1", "lookup", serde_json::json!({})).namespace("crm"),
                )])),
                Message::tool(
                    ToolResultPart::new("c1", "lookup", ToolResultValue::text("ok"))
                        .namespace("crm"),
                ),
            ],
        )
        .tools([ToolNamespace::new(
            "crm",
            [ToolDefinition::new(
                "lookup",
                "Look up",
                serde_json::json!({}),
            )],
        )])
        .tool_choice(ToolChoice::tool("crm.lookup"));

        Client::default().generate(req).await.unwrap();
        let got = seen.lock().unwrap().take().expect("custom API called");
        assert_eq!(got.tools.len(), 1);
        assert_eq!(got.tools[0].name(), "crm_lookup");
        assert_eq!(got.tool_choice, Some(ToolChoice::tool("crm_lookup")));
        let Message::Assistant(a) = &got.messages[1] else {
            panic!("expected assistant message");
        };
        let AssistantContentPart::ToolCall(call) = &a.content[0] else {
            panic!("expected tool call");
        };
        assert_eq!(call.name, "crm_lookup");
        assert_eq!(call.namespace, None);
    }
}
