//! High-level `Client`, `ClientBuilder`, `RunOptions`, and request compilation / execution.

use std::sync::Arc;

use bytes::Bytes;
use serde_json::Value;

use crate::api::{ApiImpl, CompiledRequest, LanguageProtocol};
use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::shared::{join_url, with_native};
use crate::schema::events::{EventStream, TextResponse};
use crate::schema::finish::FinishReason;
use crate::schema::options::deep_merge_json;
use crate::schema::request::Request;
use crate::schema::tools::ToolChoice;
use crate::transport::{
    HttpMiddleware, HttpRequest, RequestExecutor, Transport, WebSocketConnector, WebSocketOptions,
};

/// Per-call execution options (`middleware`, `websocket`).
#[derive(Clone, Default)]
pub struct RunOptions {
    pub middlewares: Vec<Arc<dyn HttpMiddleware>>,
    pub websocket: Option<WebSocketOptions>,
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
        validate_request(request)?;
        let protocol = match &request.model.api().implementation {
            ApiImpl::Language(protocol) => protocol.as_ref(),
            ApiImpl::CustomLanguage(_) => {
                return Err(AiError::unsupported(
                    "compile_request",
                    "Custom language APIs do not expose a compiled HTTP request",
                ));
            }
        };
        compile_language_request(request, protocol)
    }

    /// Stream provider-neutral [`StreamEvent`]s for a single model call.
    pub async fn stream(&self, request: Request) -> Result<EventStream> {
        self.stream_with(request, RunOptions::default()).await
    }

    /// Stream provider-neutral [`StreamEvent`]s with per-call [`RunOptions`].
    pub async fn stream_with(&self, request: Request, options: RunOptions) -> Result<EventStream> {
        validate_request(&request)?;
        match request.model.api().implementation.clone() {
            ApiImpl::CustomLanguage(custom) => custom(request),
            ApiImpl::Language(protocol) => {
                let compiled = compile_language_request(&request, protocol.as_ref())?;
                let merged_http = request.model.http().merge(&request.http);
                let timeouts = merged_http.timeout.unwrap_or_default();
                let response = self
                    .executor
                    .execute(compiled.http_request, timeouts, &options.middlewares)
                    .await?;
                Ok(protocol.decode_stream(&request, response))
            }
        }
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
        self.stream_with(request, options)
            .await?
            .collect_response()
            .await
    }

    /// Run one model call and return its answer text.
    ///
    /// Fails with [`AiErrorReason::Incomplete`] (with [`AiError::partial`] populated) if the model
    /// finishes with any reason other than [`FinishReason::Stop`].
    pub async fn text(&self, request: Request) -> Result<String> {
        self.text_with(request, RunOptions::default()).await
    }

    /// Run [`Client::text`] with per-call [`RunOptions`].
    pub async fn text_with(&self, request: Request, options: RunOptions) -> Result<String> {
        let response = self.generate_with(request, options).await?;
        let text = response.message.text();
        if response.finish.reason != FinishReason::Stop {
            return Err(AiError::new(AiErrorReason::Incomplete {
                message: format!(
                    "Model stopped early with reason `{:?}`",
                    response.finish.reason
                ),
                finish: response.finish,
            })
            .with_partial(Some(crate::schema::finish::PartialResponse { text })));
        }
        Ok(text)
    }

    /// Fold an existing [`EventStream`] into a [`TextResponse`].
    pub async fn collect(&self, stream: EventStream) -> Result<TextResponse> {
        stream.collect_response().await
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

fn validate_request(request: &Request) -> Result<()> {
    let flat = crate::protocols::shared::flatten_tools(&request.tools);
    let mut seen = std::collections::HashSet::new();
    for tool in &flat {
        if !seen.insert(tool.name.as_str()) {
            return Err(AiError::invalid_request(format!(
                "Duplicate tool name `{}` in request",
                tool.name
            )));
        }
    }
    if let Some(ToolChoice::Tool { name, .. }) = &request.tool_choice
        && !seen.contains(name.as_str())
    {
        return Err(AiError::invalid_request(format!(
            "Tool choice names \"{name}\", which is not one of the request's tools"
        )));
    }
    Ok(())
}

fn compile_language_request(
    request: &Request,
    protocol: &dyn LanguageProtocol,
) -> Result<CompiledRequest> {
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

    let path = request
        .model
        .api()
        .overrides
        .path
        .as_deref()
        .unwrap_or_else(|| protocol.path());
    let mut query = request.model.query().clone();
    let merged_http = request.model.http().merge(&request.http);
    query.extend(
        merged_http
            .query
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );

    let url = join_url(base_url, path, &query)?;

    // Merge provider/model default native options under caller-supplied request native options
    // BEFORE encoding so every protocol sees both typed and unknown defaults (mirrors TS prepareRequest).
    let mut resolved = request.clone();
    if !request.model.native_defaults().is_empty() {
        let mut effective_native = request.model.native_defaults().clone();
        deep_merge_json(&mut effective_native, request.native.clone());
        resolved.native = effective_native;
    }

    let encoded = protocol.encode_request(&resolved)?;
    let mut body = with_native(
        encoded,
        &resolved.native,
        protocol.native_keys(),
        protocol.native_field(),
    );

    // Final raw overlay from `http.body` always has highest precedence.
    if let Some(overlay) = merged_http.body {
        deep_merge_json(&mut body, overlay);
    }

    let bytes = serde_json::to_vec(&Value::Object(body.clone())).map_err(|err| {
        AiError::invalid_request(format!("Failed to serialize request body: {err}"))
    })?;

    let mut http_request = HttpRequest::new("POST", url);
    http_request.set_header("content-type", "application/json");
    for (k, v) in protocol.fixed_headers() {
        http_request.set_header(*k, *v);
    }
    for (k, v) in request.model.headers() {
        http_request.set_header(k.clone(), v.clone());
    }
    if let Some((auth_header, auth_value)) = request
        .model
        .auth()
        .resolve(request.model.provider(), request.api_key.as_ref())?
    {
        http_request.set_header(auth_header, auth_value);
    }
    for (k, v) in &merged_http.headers {
        http_request.set_header(k.clone(), v.clone());
    }
    http_request.body = Some(Bytes::from(bytes));

    Ok(CompiledRequest {
        api: request.model.api().name().to_owned(),
        protocol: protocol.id().to_owned(),
        http_request,
        body,
    })
}
