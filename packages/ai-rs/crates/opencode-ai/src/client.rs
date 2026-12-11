//! High-level `Client`, `ClientBuilder`, `RunOptions`, and request compilation / execution.

use std::collections::HashSet;
use std::sync::Arc;

use bytes::Bytes;

use crate::api::{ApiImpl, CompiledRequest, LanguageProtocol};
use crate::async_tools::apply_async_tools;
use crate::error::{AiError, AiErrorReason, Result};
use crate::loop_runner::{
    Collected, LoopOptions, collect_stream, drive_loop, incomplete_answer_error, single_step_stream,
};
use crate::protocols::prepare::{
    apply_cache_policy, apply_effort_updates, normalize_tool_history, plan_tool_updates,
    tools_update,
};
use crate::protocols::shared::{join_url, project_tool_schemas, with_native};
use crate::schema::events::{EventStream, TextResponse};
use crate::schema::media::MediaSource;
use crate::schema::messages::{AssistantContentPart, Message, UserContentPart};
use crate::schema::options::{HttpOptions, deep_merge_json};
use crate::schema::request::Request;
use crate::schema::tools::{ToolChoice, ToolEntry, ToolResultContentPart, ToolResultValue};
use crate::transport::{
    Continuation, HttpMiddleware, HttpRequest, RequestExecutor, Transport, WebSocketConnector,
    WebSocketOptions,
};

/// Per-call execution options (`middleware`, `websocket`, `continuation`).
#[derive(Clone, Default)]
pub struct RunOptions {
    pub middlewares: Vec<Arc<dyn HttpMiddleware>>,
    pub websocket: Option<WebSocketOptions>,
    pub continuation: Option<Arc<dyn Continuation>>,
}

impl RunOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn middleware(mut self, middleware: Arc<dyn HttpMiddleware>) -> Self {
        self.middlewares.push(middleware);
        self
    }

    pub fn websocket(mut self, options: WebSocketOptions) -> Self {
        self.websocket = Some(options);
        self
    }

    pub fn continuation(mut self, continuation: Arc<dyn Continuation>) -> Self {
        self.continuation = Some(continuation);
        self
    }
}

/// Configured inference client holding an HTTP executor, middleware chain, and optional WS connector.
#[derive(Clone)]
pub struct Client {
    executor: RequestExecutor,
    websocket: Option<Arc<dyn WebSocketConnector>>,
}

impl Client {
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

    pub fn websocket_connector(&self) -> Option<&Arc<dyn WebSocketConnector>> {
        self.websocket.as_ref()
    }

    /// Compile a language [`Request`] into its exact wire [`HttpRequest`] and JSON body without sending it.
    pub fn compile_request(&self, request: &Request) -> Result<CompiledRequest> {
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
                feature = "speech",
                feature = "transcription"
            ))]
            _ => {
                return Err(AiError::unsupported(
                    "compile_request",
                    "Non-language APIs do not expose a language CompiledRequest",
                ));
            }
        };
        let (_, compiled) = compile_language_request(request, protocol, true)?;
        Ok(compiled)
    }

    /// Execute one raw model call without wrapping `finish.message` (used internally by `stream` and `loop_stream`).
    pub(crate) async fn raw_stream_with(
        &self,
        request: Request,
        options: RunOptions,
    ) -> Result<EventStream> {
        match request.model.api().implementation.clone() {
            ApiImpl::CustomLanguage(custom) => {
                validate_request(&request)?;
                custom(request)
            }
            ApiImpl::Language(protocol) => {
                let (resolved, mut compiled) =
                    compile_language_request(&request, protocol.as_ref(), false)?;
                let merged_http = resolved.model.http().merge(&resolved.http);
                apply_request_auth(&resolved, &merged_http, &mut compiled.http_request).await?;
                let timeouts = merged_http.timeout.unwrap_or_default();
                protocol
                    .execute_stream(&resolved, compiled, &self.executor, timeouts, &options)
                    .await
            }
            #[cfg(any(
                feature = "embedding",
                feature = "decision",
                feature = "experimental",
                feature = "speech",
                feature = "transcription"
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
    pub async fn stream(&self, request: Request) -> Result<EventStream> {
        self.stream_with(request, RunOptions::default()).await
    }

    /// Stream provider-neutral [`StreamEvent`]s with per-call [`RunOptions`].
    pub async fn stream_with(&self, request: Request, options: RunOptions) -> Result<EventStream> {
        let raw = self.raw_stream_with(request, options).await?;
        Ok(single_step_stream(raw))
    }

    /// Run one model call and fold its stream into a [`TextResponse`].
    pub async fn generate(&self, request: Request) -> Result<TextResponse> {
        self.generate_with(request, RunOptions::default()).await
    }

    /// Run one model call with per-call [`RunOptions`] and fold into a [`TextResponse`].
    pub async fn generate_with(
        &self,
        request: Request,
        options: RunOptions,
    ) -> Result<TextResponse> {
        self.raw_stream_with(request, options)
            .await?
            .collect_response()
            .await
    }

    /// Run one model call and return its answer text.
    ///
    /// Fails with [`AiErrorReason::Incomplete`] (with [`AiError::partial`] populated) if the model
    /// finishes with any reason other than [`crate::FinishReason::Stop`].
    pub async fn text(&self, request: Request) -> Result<String> {
        self.text_with(request, RunOptions::default()).await
    }

    /// Run [`Client::text`] with per-call [`RunOptions`].
    pub async fn text_with(&self, request: Request, options: RunOptions) -> Result<String> {
        let response = self.generate_with(request, options).await?;
        if let Some(err) = incomplete_answer_error(&response) {
            return Err(err);
        }
        Ok(response.message.text())
    }

    /// Run an agent tool loop: stream model calls, execute client tool calls concurrently between
    /// steps, and end when no client calls remain, `FinishReason::Length` is hit, or `until` returns `true`.
    pub async fn loop_stream(&self, request: Request, options: LoopOptions) -> Result<EventStream> {
        validate_request(&request)?;
        Ok(drive_loop(self.clone(), request, options))
    }

    /// Fold an [`EventStream`] from `stream` or `loop_stream` into a [`Collected`] summary of
    /// every step, message, tool result, and total usage.
    pub async fn collect(&self, stream: EventStream) -> Result<Collected> {
        collect_stream(stream).await
    }

    /// Embed one or more values with an embedding model, splitting automatically when needed.
    #[cfg(feature = "embedding")]
    pub async fn embed(
        &self,
        request: crate::media::embedding::EmbeddingRequest,
    ) -> Result<crate::media::embedding::EmbeddingResponse> {
        self.embed_with(request, RunOptions::default()).await
    }

    /// Run [`Client::embed`] with per-call [`RunOptions`].
    #[cfg(feature = "embedding")]
    pub async fn embed_with(
        &self,
        request: crate::media::embedding::EmbeddingRequest,
        options: RunOptions,
    ) -> Result<crate::media::embedding::EmbeddingResponse> {
        crate::media::embedding::execute_embedding(&self.executor, request, options).await
    }

    /// Answer typed predicate, choice, and score questions with a decision model.
    #[cfg(feature = "decision")]
    pub async fn decide(
        &self,
        request: crate::media::decision::DecisionRequest,
    ) -> Result<crate::media::decision::DecisionResponse> {
        self.decide_with(request, RunOptions::default()).await
    }

    /// Run [`Client::decide`] with per-call [`RunOptions`].
    #[cfg(feature = "decision")]
    pub async fn decide_with(
        &self,
        request: crate::media::decision::DecisionRequest,
        options: RunOptions,
    ) -> Result<crate::media::decision::DecisionResponse> {
        crate::media::decision::execute_decision(&self.executor, request, options).await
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

    /// Read a local media file into a [`MediaAsset`](crate::schema::media::MediaAsset), sniffing its
    /// media type from magic bytes then its path extension.
    pub async fn file(
        &self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<crate::schema::media::MediaAsset> {
        let path = path.as_ref().to_path_buf();
        tokio::task::spawn_blocking(move || crate::schema::media::MediaAsset::from_file(path))
            .await
            .map_err(|err| AiError::invalid_request(format!("Failed to read media file: {err}")))?
    }

    /// Materialize a [`MediaAsset`](crate::schema::media::MediaAsset) into owned bytes, downloading
    /// `url` sources through this client's HTTP executor.
    pub async fn bytes(&self, asset: &crate::schema::media::MediaAsset) -> Result<Bytes> {
        match &asset.source {
            crate::schema::media::MediaSource::Bytes { data } => Ok(data.clone()),
            crate::schema::media::MediaSource::Base64 { .. } => asset.inline_bytes("media"),
            crate::schema::media::MediaSource::Url { url } => {
                let req = HttpRequest::new("GET", url.clone());
                let res = self
                    .executor
                    .execute(req, crate::schema::options::TimeoutConfig::default(), &[])
                    .await?;
                res.bytes().await
            }
            crate::schema::media::MediaSource::Ref { provider, id } => {
                Err(AiError::invalid_request(format!(
                    "Cannot materialize provider ref {provider}:{id}"
                )))
            }
        }
    }

    /// Write a [`MediaAsset`](crate::schema::media::MediaAsset) atomically to `path` via a sibling
    /// temporary file so a failed download leaves an existing file intact. `Url` assets stream
    /// chunk-by-chunk to disk without buffering the whole download in memory.
    pub async fn write(
        &self,
        asset: &crate::schema::media::MediaAsset,
        path: impl AsRef<std::path::Path>,
    ) -> Result<()> {
        use futures_util::StreamExt;
        use std::io::Write;

        let path = path.as_ref().to_path_buf();
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let temp_name = format!(
            "{}.{pid}.{nanos}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("opencode-media")
        );
        let temp_path = path.with_file_name(temp_name);

        match &asset.source {
            crate::schema::media::MediaSource::Url { url } => {
                let req = HttpRequest::new("GET", url.clone());
                let mut res = self
                    .executor
                    .execute(req, crate::schema::options::TimeoutConfig::default(), &[])
                    .await?;
                let temp_for_create = temp_path.clone();
                let path_display = path.display().to_string();
                let mut file = tokio::task::spawn_blocking(move || {
                    std::fs::File::create(&temp_for_create).map_err(|err| {
                        AiError::invalid_request(format!(
                            "Failed to write media file {path_display}: {err}"
                        ))
                    })
                })
                .await
                .map_err(|err| {
                    AiError::invalid_request(format!("Failed to write media file: {err}"))
                })??;

                while let Some(item) = res.body.next().await {
                    let chunk = match item {
                        Ok(c) => c,
                        Err(err) => {
                            drop(file);
                            let _ = std::fs::remove_file(&temp_path);
                            return Err(err);
                        }
                    };
                    let path_display = path.display().to_string();
                    let write_res = tokio::task::spawn_blocking(move || {
                        let res = file.write_all(&chunk).map_err(|err| {
                            AiError::invalid_request(format!(
                                "Failed to write media file {path_display}: {err}"
                            ))
                        });
                        (file, res)
                    })
                    .await;
                    match write_res {
                        Ok((returned_file, Ok(()))) => file = returned_file,
                        Ok((returned_file, Err(err))) => {
                            drop(returned_file);
                            let _ = std::fs::remove_file(&temp_path);
                            return Err(err);
                        }
                        Err(err) => {
                            let _ = std::fs::remove_file(&temp_path);
                            return Err(AiError::invalid_request(format!(
                                "Failed to write media file: {err}"
                            )));
                        }
                    }
                }
                drop(file);
                tokio::task::spawn_blocking(move || {
                    if let Err(err) = std::fs::rename(&temp_path, &path) {
                        let _ = std::fs::remove_file(&temp_path);
                        return Err(AiError::invalid_request(format!(
                            "Failed to write media file {}: {err}",
                            path.display()
                        )));
                    }
                    Ok(())
                })
                .await
                .map_err(|err| {
                    AiError::invalid_request(format!("Failed to write media file: {err}"))
                })?
            }
            _ => {
                let data = self.bytes(asset).await?;
                tokio::task::spawn_blocking(move || {
                    std::fs::write(&temp_path, &data).map_err(|err| {
                        AiError::invalid_request(format!(
                            "Failed to write media file {}: {err}",
                            path.display()
                        ))
                    })?;
                    if let Err(err) = std::fs::rename(&temp_path, &path) {
                        let _ = std::fs::remove_file(&temp_path);
                        return Err(AiError::invalid_request(format!(
                            "Failed to write media file {}: {err}",
                            path.display()
                        )));
                    }
                    Ok(())
                })
                .await
                .map_err(|err| {
                    AiError::invalid_request(format!("Failed to write media file: {err}"))
                })?
            }
        }
    }

    #[cfg(any(
        feature = "experimental",
        feature = "speech",
        feature = "transcription"
    ))]
    pub(crate) fn executor(&self) -> &RequestExecutor {
        &self.executor
    }
}

/// Hand-written builder for [`Client`].
#[derive(Default)]
pub struct ClientBuilder {
    transport: Option<Arc<dyn Transport>>,
    middlewares: Vec<Arc<dyn HttpMiddleware>>,
    websocket: Option<Arc<dyn WebSocketConnector>>,
}

impl ClientBuilder {
    pub fn transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    pub fn middleware(mut self, middleware: Arc<dyn HttpMiddleware>) -> Self {
        self.middlewares.push(middleware);
        self
    }

    pub fn websocket_connector(mut self, connector: Arc<dyn WebSocketConnector>) -> Self {
        self.websocket = Some(connector);
        self
    }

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
        Ok(Client {
            executor: RequestExecutor::new(transport, self.middlewares),
            websocket: self.websocket,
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
    if let Some(ToolChoice::Tool { name, .. }) = &request.tool_choice {
        let forceable = forceable_names(request);
        if !forceable.contains(name.as_str()) {
            return Err(AiError::invalid_request(format!(
                "Tool choice names \"{name}\", which is not one of the request's tools"
            )));
        }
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
fn forceable_names(request: &Request) -> HashSet<String> {
    fn collect(entries: &[ToolEntry], path: &mut Vec<String>, out: &mut HashSet<String>) {
        for entry in entries {
            match entry {
                ToolEntry::Tool(def) => {
                    if path.is_empty() {
                        out.insert(def.name.clone());
                    } else {
                        let mut parts = path.clone();
                        parts.push(def.name.clone());
                        out.insert(parts.join("."));
                        out.insert(parts.join("_"));
                    }
                }
                ToolEntry::Namespace(ns) => {
                    path.push(ns.name.clone());
                    collect(&ns.tools, path, out);
                    path.pop();
                }
            }
        }
    }
    let mut out = HashSet::new();
    let mut path = Vec::new();
    collect(&request.tools, &mut path, &mut out);
    for msg in &request.messages {
        if let Some(changes) = tools_update(msg) {
            for r in &changes.remove {
                out.remove(r);
            }
            collect(&changes.add, &mut path, &mut out);
        }
    }
    out
}

fn prepare_request(request: &Request, protocol: &dyn LanguageProtocol) -> Request {
    let mut resolved = apply_async_tools(request, protocol.supports_async_tools());
    if resolved.top_p.is_none() {
        resolved.top_p = request.model.default_top_p();
    }
    if !request.model.native_defaults().is_empty() {
        let mut effective_native = request.model.native_defaults().clone();
        deep_merge_json(&mut effective_native, resolved.native);
        resolved.native = effective_native;
    }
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
    project_tool_schemas(&mut resolved, protocol.sanitizer());
    resolved = apply_effort_updates(resolved, protocol);
    apply_cache_policy(resolved)
}

fn compile_language_request(
    request: &Request,
    protocol: &dyn LanguageProtocol,
    include_sync_auth: bool,
) -> Result<(Request, CompiledRequest)> {
    let base_url = request.model.base_url().ok_or_else(|| {
        AiError::new(AiErrorReason::ProviderConfiguration {
            message: format!(
                "Provider `{}` needs a base_url for API `{}`",
                request.model.provider(),
                request.model.api().name()
            ),
            provider: request.model.provider().to_owned(),
        })
    })?;

    validate_request(request)?;
    let resolved = prepare_request(request, protocol);
    validate_request(&resolved)?;

    let mut query = resolved.model.query().clone();
    let merged_http = resolved.model.http().merge(&resolved.http);
    query.extend(
        merged_http
            .query
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );

    let encoded = protocol.encode_request(&resolved)?;
    let mut body = with_native(
        encoded,
        &resolved.native,
        protocol.native_keys(),
        protocol.native_field(),
    );

    if let Some(overlay) = merged_http.body {
        deep_merge_json(&mut body, overlay);
    }

    let path = request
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
    if include_sync_auth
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
    request
        .model
        .auth()
        .apply_custom(&mut http_request, request.api_key.as_ref())?;

    let compiled = CompiledRequest {
        api: resolved.model.api().name().to_owned(),
        protocol: protocol.id().to_owned(),
        http_request,
        body,
    };
    Ok((resolved, compiled))
}
