//! Experimental realtime voice session negotiation (WebRTC SDP and WebSocket credentials).
//!
//! Port of `packages/ai/src/experimental/realtime.ts`. Guarded behind the `experimental` feature.

use std::collections::BTreeMap;
use std::fmt;
use std::future::IntoFuture;
use std::sync::Arc;

use bytes::Bytes;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::client::{Client, RunOptions};
use crate::error::{AiError, HttpContext, Result};
use crate::media::job::Clock;
use crate::media::multipart::MultipartForm;
use crate::media::read_executed_body;
use crate::protocols::shared::encode_uri_component;
use crate::schema::options::TimeoutOptions;
use crate::secret::{REDACTED, RedactedHeaders, RedactedUrl, Secret};
use crate::transport::{BoxFuture, HttpMiddleware, HttpRequest, RequestExecutor};

const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const XAI_BASE_URL: &str = "https://api.x.ai/v1";
const GOOGLE_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
const DIRECT_WEBSOCKET_TTL_MS: u64 = 3_600_000;
const EPHEMERAL_SESSION_TTL_MS: u64 = 60_000;
const GEMINI_TOKEN_TTL_MS: u64 = 30 * 60_000;

/// Transport kind supported by a [`RealtimeEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum RealtimeTransportType {
    /// WebRTC SDP offer/answer transport (`"webrtc"`).
    #[serde(rename = "webrtc")]
    WebRtc,
    /// WebSocket transport (`"websocket"`).
    #[serde(rename = "websocket")]
    WebSocket,
}

impl RealtimeTransportType {
    /// Canonical lowercase wire identifier (`"webrtc"` or `"websocket"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebRtc => "webrtc",
            Self::WebSocket => "websocket",
        }
    }
}

impl fmt::Display for RealtimeTransportType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Requested transport for [`RealtimeConnectInput`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
#[non_exhaustive]
pub enum RealtimeTransportInput {
    /// Negotiate a WebRTC session from an SDP offer and optional data-channel ID.
    #[serde(rename = "webrtc")]
    WebRtc {
        /// SDP offer payload.
        sdp: String,
        /// Optional WebRTC data-channel identifier.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dcid: Option<u64>,
    },
    /// Negotiate a WebSocket session URL and credential.
    #[serde(rename = "websocket")]
    WebSocket,
}

impl RealtimeTransportInput {
    /// Build a WebRTC transport request without a data-channel ID.
    pub fn webrtc(sdp: impl Into<String>) -> Self {
        Self::WebRtc {
            sdp: sdp.into(),
            dcid: None,
        }
    }

    /// Build a WebRTC transport request with an explicit data-channel ID.
    pub fn webrtc_with_dcid(sdp: impl Into<String>, dcid: u64) -> Self {
        Self::WebRtc {
            sdp: sdp.into(),
            dcid: Some(dcid),
        }
    }

    /// Build a WebSocket transport request.
    pub const fn websocket() -> Self {
        Self::WebSocket
    }

    /// Return the [`RealtimeTransportType`] for this input.
    pub const fn kind(&self) -> RealtimeTransportType {
        match self {
            Self::WebRtc { .. } => RealtimeTransportType::WebRtc,
            Self::WebSocket => RealtimeTransportType::WebSocket,
        }
    }
}

/// Negotiated realtime transport returned by [`Client::realtime_connect`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
#[non_exhaustive]
pub enum RealtimeTransport {
    /// Negotiated WebRTC SDP answer.
    #[serde(rename = "webrtc")]
    WebRtc {
        /// SDP answer payload returned by the provider.
        sdp: String,
    },
    /// Negotiated WebSocket endpoint and credential.
    #[serde(rename = "websocket")]
    WebSocket {
        /// WebSocket URL to connect to.
        url: String,
        /// Ephemeral token, direct API key, or empty string when using [`RealtimeAuth::None`].
        ///
        /// Redacted in [`fmt::Debug`] output.
        token: String,
        /// Expiration timestamp in Unix epoch seconds.
        #[serde(rename = "expiresAt")]
        expires_at: u64,
    },
}

impl fmt::Debug for RealtimeTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WebRtc { sdp } => f.debug_struct("WebRtc").field("sdp", sdp).finish(),
            Self::WebSocket {
                url,
                token: _,
                expires_at,
            } => f
                .debug_struct("WebSocket")
                .field("url", &RedactedUrl(url))
                .field("token", &REDACTED)
                .field("expires_at", expires_at)
                .finish(),
        }
    }
}

/// WebSocket authentication mode for realtime session negotiation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum RealtimeAuth {
    /// Mint a short-lived ephemeral token from the provider (default).
    #[default]
    Ephemeral,
    /// Send no key (for keyless local endpoints).
    None,
    /// Pass `api_key` directly as the WebSocket token without minting an ephemeral token.
    Direct,
}

/// Realtime voice API engine supported by this crate, keyed by provider and models.dev API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum RealtimeEngine {
    /// OpenAI GPT-Live (`openai`, `live`, WebRTC only).
    #[serde(rename = "openai-live")]
    OpenAiLive,
    /// OpenAI Realtime (`openai`, `realtime`, WebRTC and WebSocket).
    #[serde(rename = "openai-realtime")]
    OpenAiRealtime,
    /// xAI Realtime (`xai`, `realtime`, WebSocket only).
    #[serde(rename = "xai-realtime")]
    XaiRealtime,
    /// Google Gemini Live (`google`, `bidi-generate-content`, WebSocket only).
    #[serde(rename = "gemini-live")]
    GeminiLive,
}

/// All realtime voice engines supported by this crate, in `@opencode/ai` order.
pub const REALTIME_ENGINES: &[RealtimeEngine] = &[
    RealtimeEngine::OpenAiLive,
    RealtimeEngine::OpenAiRealtime,
    RealtimeEngine::XaiRealtime,
    RealtimeEngine::GeminiLive,
];

impl RealtimeEngine {
    /// All supported realtime engines.
    pub const ALL: &'static [Self] = REALTIME_ENGINES;

    /// Canonical engine identifier (for example `"openai-realtime"`).
    pub const fn id(self) -> &'static str {
        match self {
            Self::OpenAiLive => "openai-live",
            Self::OpenAiRealtime => "openai-realtime",
            Self::XaiRealtime => "xai-realtime",
            Self::GeminiLive => "gemini-live",
        }
    }

    /// Provider identifier associated with this engine.
    pub const fn provider(self) -> &'static str {
        match self {
            Self::OpenAiLive | Self::OpenAiRealtime => "openai",
            Self::XaiRealtime => "xai",
            Self::GeminiLive => "google",
        }
    }

    /// models.dev API identifier spoken by this engine.
    pub const fn api(self) -> &'static str {
        match self {
            Self::OpenAiLive => "live",
            Self::OpenAiRealtime | Self::XaiRealtime => "realtime",
            Self::GeminiLive => "bidi-generate-content",
        }
    }

    /// Transports supported by this engine.
    pub const fn transports(self) -> &'static [RealtimeTransportType] {
        match self {
            Self::OpenAiLive => &[RealtimeTransportType::WebRtc],
            Self::OpenAiRealtime => &[
                RealtimeTransportType::WebRtc,
                RealtimeTransportType::WebSocket,
            ],
            Self::XaiRealtime | Self::GeminiLive => &[RealtimeTransportType::WebSocket],
        }
    }

    /// Look up an engine by its canonical [`id`](Self::id).
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "openai-live" => Some(Self::OpenAiLive),
            "openai-realtime" => Some(Self::OpenAiRealtime),
            "xai-realtime" => Some(Self::XaiRealtime),
            "gemini-live" => Some(Self::GeminiLive),
            _ => None,
        }
    }
}

impl fmt::Display for RealtimeEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// Input parameters for negotiating a realtime voice session via [`Client::realtime_connect`].
#[derive(Clone)]
#[non_exhaustive]
pub struct RealtimeConnectInput {
    /// Realtime engine to negotiate with.
    pub engine: RealtimeEngine,
    /// Model identifier to start.
    pub model: String,
    /// Provider API key. Optional for keyless local endpoints ([`RealtimeAuth::None`] or
    /// unauthenticated WebRTC/HTTP servers).
    pub api_key: Option<Secret>,
    /// Base URL for the realtime API, overriding the engine's default upstream host.
    pub base_url: Option<String>,
    /// Extra HTTP headers sent on session negotiation requests.
    pub headers: BTreeMap<String, String>,
    /// WebSocket auth mode: mint an ephemeral token ([`RealtimeAuth::Ephemeral`], default),
    /// send no key ([`RealtimeAuth::None`]), or pass `api_key` directly ([`RealtimeAuth::Direct`]).
    pub auth: RealtimeAuth,
    /// Optional per-phase HTTP timeouts for session negotiation requests.
    pub timeout: Option<TimeoutOptions>,
    /// Optional provider-specific session configuration JSON object.
    ///
    /// Merged with `model` (with [`Self::model`] taking precedence). Must be a JSON object when
    /// set; otherwise negotiation fails with [`crate::AiErrorReason::InvalidRequest`].
    pub session: Option<Value>,
    /// Requested transport (`webrtc` offer or `websocket`).
    pub transport: RealtimeTransportInput,
}

impl RealtimeConnectInput {
    /// Create a new realtime session negotiation request.
    pub fn new(
        engine: RealtimeEngine,
        model: impl Into<String>,
        transport: RealtimeTransportInput,
    ) -> Self {
        Self {
            engine,
            model: model.into(),
            api_key: None,
            base_url: None,
            headers: BTreeMap::new(),
            auth: RealtimeAuth::Ephemeral,
            timeout: None,
            session: None,
            transport,
        }
    }

    /// Set the provider API key.
    pub fn api_key(mut self, api_key: impl Into<Secret>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    /// Override the engine's default upstream base URL.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Insert an extra HTTP header sent on session negotiation requests.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Extend extra HTTP headers sent on session negotiation requests.
    pub fn headers(
        mut self,
        headers: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>,
    ) -> Self {
        self.headers
            .extend(headers.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    /// Set the WebSocket authentication mode.
    pub fn auth(mut self, auth: RealtimeAuth) -> Self {
        self.auth = auth;
        self
    }

    /// Set per-phase HTTP timeouts for session negotiation requests.
    pub fn timeout(mut self, timeout: TimeoutOptions) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Set the provider-specific session configuration JSON object.
    pub fn session(mut self, session: impl Into<Value>) -> Self {
        self.session = Some(session.into());
        self
    }
}

impl fmt::Debug for RealtimeConnectInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RealtimeConnectInput")
            .field("engine", &self.engine)
            .field("model", &self.model)
            .field("api_key", &self.api_key)
            .field("base_url", &self.base_url.as_deref().map(RedactedUrl))
            .field("headers", &RedactedHeaders(&self.headers))
            .field("auth", &self.auth)
            .field("timeout", &self.timeout)
            .field("session", &self.session)
            .field("transport", &self.transport)
            .finish()
    }
}

/// Fluent `IntoFuture` call builder returned by [`Client::realtime_connect`].
#[must_use = "call builders do nothing unless you `.await` them"]
pub struct RealtimeConnectCall<'a> {
    client: &'a Client,
    input: RealtimeConnectInput,
    options: RunOptions,
}

impl<'a> RealtimeConnectCall<'a> {
    /// Attach a per-call HTTP middleware to the negotiation request.
    pub fn middleware(mut self, middleware: Arc<dyn HttpMiddleware>) -> Self {
        self.options = self.options.middleware(middleware);
        self
    }

    /// Merge per-call [`RunOptions`] into this call.
    pub fn run_options(mut self, options: RunOptions) -> Self {
        self.options = self.options.merge(options);
        self
    }
}

impl<'a> IntoFuture for RealtimeConnectCall<'a> {
    type Output = Result<RealtimeTransport>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move { execute_connect(self.client, self.input, self.options).await })
    }
}

impl Client {
    /// Experimental: negotiate a realtime voice session (WebRTC SDP answer or WebSocket URL and
    /// token) matching `Realtime.connect` in `@opencode/ai/experimental`.
    #[cfg_attr(docsrs, doc(cfg(feature = "experimental")))]
    pub fn realtime_connect(&self, input: RealtimeConnectInput) -> RealtimeConnectCall<'_> {
        RealtimeConnectCall {
            client: self,
            input,
            options: RunOptions::default(),
        }
    }
}

async fn execute_connect(
    client: &Client,
    input: RealtimeConnectInput,
    options: RunOptions,
) -> Result<RealtimeTransport> {
    client.ensure_not_disposed()?;

    let engine = input.engine;
    let route = engine.id();
    let requested = input.transport.kind();
    if !engine.transports().contains(&requested) {
        let supported = engine
            .transports()
            .iter()
            .map(|t| t.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(AiError::invalid_request(format!(
            "{} only supports {supported} transport",
            input.model
        )));
    }

    let base_session = match input.session {
        None => Map::new(),
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(AiError::invalid_request(
                "realtime session must be a JSON object",
            ));
        }
    };

    let post_opts = PostOptions {
        auth_header: None,
        headers: &input.headers,
        timeout: input.timeout,
        middlewares: &options.middlewares,
    };

    match engine {
        RealtimeEngine::OpenAiLive => {
            let base_url = normalize_base_url(input.base_url.as_deref().unwrap_or(OPENAI_BASE_URL));
            let mut session = base_session;
            session.insert("model".to_owned(), Value::String(input.model));
            let body = json!({
                "session": Value::Object(session),
                "transport": input.transport,
            });
            let data: LiveSessionResponse = post_json(
                client.executor()?,
                route,
                format!("{base_url}/live/sessions"),
                input.api_key.as_ref(),
                &body,
                post_opts,
            )
            .await?;
            Ok(RealtimeTransport::WebRtc {
                sdp: data.transport.sdp,
            })
        }
        RealtimeEngine::OpenAiRealtime => {
            let base_url = normalize_base_url(input.base_url.as_deref().unwrap_or(OPENAI_BASE_URL));
            match input.transport {
                RealtimeTransportInput::WebSocket => {
                    if input.auth != RealtimeAuth::Ephemeral {
                        return direct_websocket(
                            route,
                            realtime_websocket_url(base_url, &input.model),
                            input.auth,
                            input.api_key.as_ref(),
                            client_clock(client),
                        );
                    }
                    let mut session = base_session;
                    session.insert("model".to_owned(), Value::String(input.model.clone()));
                    let body = json!({
                        "expires_after": { "anchor": "created_at", "seconds": 60 },
                        "session": Value::Object(session),
                    });
                    client_secret(
                        client.executor()?,
                        route,
                        base_url,
                        &input.model,
                        input.api_key.as_ref(),
                        &body,
                        post_opts,
                    )
                    .await
                }
                RealtimeTransportInput::WebRtc { sdp, dcid } => {
                    let mut session = base_session;
                    session.insert("model".to_owned(), Value::String(input.model));
                    let encoded_session = serde_json::to_string(&session).map_err(|err| {
                        AiError::invalid_request(format!(
                            "Failed to serialize realtime session: {err}"
                        ))
                    })?;
                    let mut form = MultipartForm::new();
                    form.add_text("sdp", normalize_crlf(&sdp));
                    form.add_text("session", encoded_session);
                    let query = match dcid {
                        Some(id) => format!("?dcid={id}"),
                        None => String::new(),
                    };
                    let (content_type, bytes) = form.encode();
                    let (answer_sdp, _) = post_raw(
                        client.executor()?,
                        format!("{base_url}/realtime/calls{query}"),
                        input.api_key.as_ref(),
                        PostContentType::Multipart(content_type),
                        bytes,
                        post_opts,
                    )
                    .await?;
                    Ok(RealtimeTransport::WebRtc { sdp: answer_sdp })
                }
            }
        }
        RealtimeEngine::XaiRealtime => {
            let base_url = normalize_base_url(input.base_url.as_deref().unwrap_or(XAI_BASE_URL));
            if input.auth != RealtimeAuth::Ephemeral {
                return direct_websocket(
                    route,
                    realtime_websocket_url(base_url, &input.model),
                    input.auth,
                    input.api_key.as_ref(),
                    client_clock(client),
                );
            }
            let body = json!({
                "expires_after": { "seconds": 60 },
            });
            client_secret(
                client.executor()?,
                route,
                base_url,
                &input.model,
                input.api_key.as_ref(),
                &body,
                post_opts,
            )
            .await
        }
        RealtimeEngine::GeminiLive => {
            let base_url = normalize_base_url(input.base_url.as_deref().unwrap_or(GOOGLE_BASE_URL));
            let ws_url = to_websocket_url(base_url);
            let ws_base = ws_url
                .strip_suffix("/v1beta")
                .or_else(|| ws_url.strip_suffix("/v1alpha"))
                .unwrap_or(&ws_url);
            if input.auth != RealtimeAuth::Ephemeral {
                return direct_websocket(
                    route,
                    format!(
                        "{ws_base}/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent"
                    ),
                    input.auth,
                    input.api_key.as_ref(),
                    client_clock(client),
                );
            }
            let now = client_clock(client).now_ms();
            let expires_at_ms = now.saturating_add(EPHEMERAL_SESSION_TTL_MS);
            let expire_time_ms = now.saturating_add(GEMINI_TOKEN_TTL_MS);
            let mut setup = base_session;
            setup.insert(
                "model".to_owned(),
                Value::String(format!("models/{}", input.model)),
            );
            let body = json!({
                "uses": 1,
                "expireTime": format_iso8601_millis(expire_time_ms),
                "newSessionExpireTime": format_iso8601_millis(expires_at_ms),
                "bidiGenerateContentSetup": Value::Object(setup),
            });
            let data: AuthTokenResponse = post_json(
                client.executor()?,
                route,
                format!("{base_url}/auth_tokens"),
                input.api_key.as_ref(),
                &body,
                PostOptions {
                    auth_header: Some("x-goog-api-key"),
                    ..post_opts
                },
            )
            .await?;
            Ok(RealtimeTransport::WebSocket {
                url: format!(
                    "{ws_base}/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained"
                ),
                token: data.name,
                expires_at: expires_at_ms / 1000,
            })
        }
    }
}

#[derive(Deserialize)]
struct LiveSessionResponse {
    transport: LiveSessionTransport,
}

#[derive(Deserialize)]
struct LiveSessionTransport {
    sdp: String,
}

// xAI's ephemeral-token docs document the request body (`{ expires_after: { seconds } }`, no
// `anchor` or `session`) but not the response payload; like `@opencode/ai`, we assume it mirrors
// OpenAI's `{ value, expires_at }` response shape.
#[derive(Deserialize)]
struct ClientSecretResponse {
    value: String,
    #[serde(deserialize_with = "deserialize_expires_at")]
    expires_at: u64,
}

fn deserialize_expires_at<'de, D>(deserializer: D) -> std::result::Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let number = serde_json::Number::deserialize(deserializer)?;
    if let Some(secs) = number.as_u64() {
        return Ok(secs);
    }
    if let Some(secs) = number.as_f64()
        && secs.is_finite()
        && (0.0..18_446_744_073_709_551_616.0).contains(&secs)
    {
        return Ok(secs.floor() as u64);
    }
    Err(serde::de::Error::custom(
        "expires_at must be a non-negative Unix timestamp in u64 range",
    ))
}

#[derive(Deserialize)]
struct AuthTokenResponse {
    name: String,
}

struct PostOptions<'a> {
    auth_header: Option<&'a str>,
    headers: &'a BTreeMap<String, String>,
    timeout: Option<TimeoutOptions>,
    middlewares: &'a [Arc<dyn HttpMiddleware>],
}

fn client_clock(client: &Client) -> &dyn Clock {
    #[cfg(any_queued_media)]
    {
        client.clock().as_ref()
    }
    #[cfg(not(any_queued_media))]
    {
        let _ = client;
        &crate::media::job::SystemClock
    }
}

fn direct_websocket(
    route: &str,
    url: String,
    auth: RealtimeAuth,
    api_key: Option<&Secret>,
    clock: &dyn Clock,
) -> Result<RealtimeTransport> {
    let token = match auth {
        RealtimeAuth::None => String::new(),
        RealtimeAuth::Direct => api_key.map_or("", Secret::expose).to_owned(),
        RealtimeAuth::Ephemeral => String::new(),
    };
    if auth == RealtimeAuth::Direct && token.is_empty() {
        return Err(AiError::invalid_request(format!(
            "{route} direct auth requires an API key"
        )));
    }
    let now = clock.now_ms();
    Ok(RealtimeTransport::WebSocket {
        url,
        token,
        expires_at: now.saturating_add(DIRECT_WEBSOCKET_TTL_MS) / 1000,
    })
}

async fn client_secret(
    executor: &RequestExecutor,
    route: &str,
    base_url: &str,
    model: &str,
    api_key: Option<&Secret>,
    body: &Value,
    options: PostOptions<'_>,
) -> Result<RealtimeTransport> {
    let data: ClientSecretResponse = post_json(
        executor,
        route,
        format!("{base_url}/realtime/client_secrets"),
        api_key,
        body,
        options,
    )
    .await?;
    Ok(RealtimeTransport::WebSocket {
        url: realtime_websocket_url(base_url, model),
        token: data.value,
        expires_at: data.expires_at,
    })
}

async fn post_json<T: DeserializeOwned>(
    executor: &RequestExecutor,
    route: &str,
    url: String,
    api_key: Option<&Secret>,
    body: &Value,
    options: PostOptions<'_>,
) -> Result<T> {
    let bytes = serde_json::to_vec(body).map_err(|err| {
        AiError::invalid_request(format!("Failed to serialize request body: {err}"))
    })?;
    let (text, http) = post_raw(
        executor,
        url,
        api_key,
        PostContentType::Default("application/json"),
        Bytes::from(bytes),
        options,
    )
    .await?;
    serde_json::from_str(&text).map_err(|err| {
        AiError::invalid_output(
            route,
            format!("{route} returned an invalid response"),
            Some(text),
        )
        .with_http_context(http)
        .with_source(err)
    })
}

enum PostContentType {
    Default(&'static str),
    Multipart(String),
}

async fn post_raw(
    executor: &RequestExecutor,
    url: String,
    api_key: Option<&Secret>,
    content_type: PostContentType,
    body: Bytes,
    options: PostOptions<'_>,
) -> Result<(String, HttpContext)> {
    let mut request = HttpRequest::new("POST", url);
    if let PostContentType::Default(default_ct) = &content_type {
        request.set_header("content-type", *default_ct);
    }
    if let Some(auth_value) = api_key.map(Secret::expose).filter(|v| !v.is_empty()) {
        match options.auth_header {
            Some(header) => request.set_header(header, auth_value),
            None => request.set_header("authorization", format!("Bearer {auth_value}")),
        }
    }
    for (name, value) in options.headers {
        request.set_header(name.clone(), value.clone());
    }
    if let PostContentType::Multipart(multipart_ct) = content_type {
        // Multipart owns content-type with its generated boundary.
        request.set_header("content-type", multipart_ct);
    }
    request.body = Some(body);

    let executed = executor
        .execute(
            request,
            options.timeout.unwrap_or_default(),
            options.middlewares,
        )
        .await?;
    let http = HttpContext {
        url: executed.url,
        status: executed.status,
        headers: executed.headers,
    };
    let bytes = read_executed_body(executed.body).await?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), http))
}

/// Normalize bare `\r` and `\n` to `\r\n` to match `FormData` multipart text serialization.
fn normalize_crlf(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\r\n");
            }
            '\n' => out.push_str("\r\n"),
            other => out.push(other),
        }
    }
    out
}

fn normalize_base_url(url: &str) -> &str {
    url.trim_end_matches('/')
}

fn to_websocket_url(url: &str) -> String {
    let normalized = normalize_base_url(url);
    let bytes = normalized.as_bytes();
    if bytes.len() >= 5 && bytes[..5].eq_ignore_ascii_case(b"https") {
        format!("wss{}", &normalized[5..])
    } else if bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"http") {
        format!("ws{}", &normalized[4..])
    } else {
        normalized.to_owned()
    }
}

fn realtime_websocket_url(base_url: &str, model: &str) -> String {
    format!(
        "{}/realtime?model={}",
        to_websocket_url(base_url),
        encode_uri_component(model)
    )
}

/// Format Unix epoch milliseconds as `YYYY-MM-DDTHH:mm:ss.sssZ` (matching JS `Date::toISOString`)
/// using Howard Hinnant's civil-from-days algorithm.
fn format_iso8601_millis(epoch_ms: u64) -> String {
    let epoch_secs = epoch_ms / 1_000;
    let millis = epoch_ms % 1_000;
    let days = (epoch_secs / 86_400) as i64;
    let rem = epoch_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

#[cfg(test)]
mod tests {
    #[cfg(any_queued_media)]
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use futures_util::stream;

    use super::*;
    use crate::error::AiErrorReason;
    #[cfg(any_queued_media)]
    use crate::transport::middleware_fn;
    use crate::transport::{HttpResponse, Transport, TransportError};

    const FIXED_NOW_MS: u64 = 1_760_000_000_000;

    struct FixedClock(u64);

    impl Clock for FixedClock {
        fn now_ms(&self) -> u64 {
            self.0
        }

        fn sleep(&self, _duration: Duration) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
    }

    struct FnTransport<F>(F);

    impl<F> Transport for FnTransport<F>
    where
        F: Fn(HttpRequest) -> HttpResponse + Send + Sync,
    {
        fn send(
            &self,
            request: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            let response = (self.0)(request);
            Box::pin(async move { Ok(response) })
        }
    }

    fn respond(status: u16, body: impl Into<String>, headers: &[(&str, &str)]) -> HttpResponse {
        let mut map = BTreeMap::new();
        for (k, v) in headers {
            map.insert(k.to_ascii_lowercase(), (*v).to_owned());
        }
        let bytes = Bytes::from(body.into());
        HttpResponse {
            status,
            headers: map,
            body: Box::pin(stream::once(async move { Ok(bytes) })),
        }
    }

    fn test_client<F>(handler: F) -> Client
    where
        F: Fn(HttpRequest) -> HttpResponse + Send + Sync + 'static,
    {
        Client::builder()
            .transport(Arc::new(FnTransport(handler)))
            .clock(Arc::new(FixedClock(FIXED_NOW_MS)))
            .build()
            .unwrap()
    }

    fn parse_multipart_text_fields(content_type: &str, body: &str) -> BTreeMap<String, String> {
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .expect("multipart content-type");
        let delimiter = format!("--{boundary}");
        let mut fields = BTreeMap::new();
        for part in body.split(&delimiter).skip(1) {
            if part.starts_with("--") {
                break;
            }
            let part = part.strip_prefix("\r\n").expect("leading CRLF");
            let (header, rest) = part.split_once("\r\n\r\n").expect("header/body split");
            let value = rest.strip_suffix("\r\n").expect("trailing CRLF");
            let name = header
                .strip_prefix("Content-Disposition: form-data; name=\"")
                .and_then(|s| s.strip_suffix('"'))
                .expect("field name");
            fields.insert(name.to_owned(), value.to_owned());
        }
        fields
    }

    #[test]
    fn engine_metadata_matches_catalog() {
        assert_eq!(REALTIME_ENGINES.len(), 4);
        assert_eq!(RealtimeEngine::ALL, REALTIME_ENGINES);

        let expected = [
            (
                RealtimeEngine::OpenAiLive,
                "openai-live",
                "openai",
                "live",
                &[RealtimeTransportType::WebRtc][..],
            ),
            (
                RealtimeEngine::OpenAiRealtime,
                "openai-realtime",
                "openai",
                "realtime",
                &[
                    RealtimeTransportType::WebRtc,
                    RealtimeTransportType::WebSocket,
                ][..],
            ),
            (
                RealtimeEngine::XaiRealtime,
                "xai-realtime",
                "xai",
                "realtime",
                &[RealtimeTransportType::WebSocket][..],
            ),
            (
                RealtimeEngine::GeminiLive,
                "gemini-live",
                "google",
                "bidi-generate-content",
                &[RealtimeTransportType::WebSocket][..],
            ),
        ];

        for (engine, id, provider, api, transports) in expected {
            assert_eq!(engine.id(), id);
            assert_eq!(engine.to_string(), id);
            assert_eq!(engine.provider(), provider);
            assert_eq!(engine.api(), api);
            assert_eq!(engine.transports(), transports);
            assert_eq!(RealtimeEngine::from_id(id), Some(engine));
        }
        assert_eq!(RealtimeEngine::from_id("unknown"), None);
    }

    #[cfg(any_queued_media)]
    #[tokio::test]
    async fn connects_all_four_engines() {
        let client = test_client(|req| {
            assert_eq!(req.method, "POST");
            let text = String::from_utf8(req.body.unwrap().to_vec()).unwrap();
            match req.url.as_str() {
                "https://api.openai.com/v1/live/sessions" => {
                    assert_eq!(
                        req.headers.get("authorization").map(String::as_str),
                        Some("Bearer sk-openai")
                    );
                    assert_eq!(
                        req.headers.get("content-type").map(String::as_str),
                        Some("application/json")
                    );
                    let body: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(
                        body,
                        json!({
                            "session": { "instructions": "Be concise.", "voice": "marin", "model": "gpt-live-1" },
                            "transport": { "type": "webrtc", "sdp": "v=0\r\no=offer\r\n", "dcid": 4 },
                        })
                    );
                    respond(
                        200,
                        json!({ "session": { "id": "s1" }, "transport": { "sdp": "v=0\r\no=live-answer\r\n" } }).to_string(),
                        &[("content-type", "application/json")],
                    )
                }
                "https://api.openai.com/v1/realtime/calls?dcid=4" => {
                    assert_eq!(
                        req.headers.get("authorization").map(String::as_str),
                        Some("Bearer sk-openai")
                    );
                    let ct = req.headers.get("content-type").unwrap();
                    let fields = parse_multipart_text_fields(ct, &text);
                    assert_eq!(fields.get("sdp").unwrap(), "v=0\r\no=offer\r\n");
                    let session: Value =
                        serde_json::from_str(fields.get("session").unwrap()).unwrap();
                    assert_eq!(
                        session,
                        json!({ "type": "realtime", "instructions": "Brief.", "model": "gpt-realtime-2.1" })
                    );
                    respond(
                        200,
                        "v=0\r\no=rtc-answer\r\n",
                        &[("content-type", "application/sdp")],
                    )
                }
                "https://api.openai.com/v1/realtime/client_secrets" => {
                    assert_eq!(
                        req.headers.get("authorization").map(String::as_str),
                        Some("Bearer sk-openai")
                    );
                    let body: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(
                        body,
                        json!({
                            "expires_after": { "anchor": "created_at", "seconds": 60 },
                            "session": { "type": "realtime", "instructions": "Brief.", "model": "gpt-realtime-2.1" },
                        })
                    );
                    respond(
                        200,
                        json!({ "value": "ek_1", "expires_at": 1_760_000_060 }).to_string(),
                        &[],
                    )
                }
                "https://api.x.ai/v1/realtime/client_secrets" => {
                    assert_eq!(
                        req.headers.get("authorization").map(String::as_str),
                        Some("Bearer xai-key")
                    );
                    let body: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(body, json!({ "expires_after": { "seconds": 60 } }));
                    respond(
                        200,
                        json!({ "value": "ek_2", "expires_at": 1_760_000_120 }).to_string(),
                        &[],
                    )
                }
                "https://generativelanguage.googleapis.com/v1beta/auth_tokens" => {
                    assert_eq!(
                        req.headers.get("x-goog-api-key").map(String::as_str),
                        Some("gemini-key")
                    );
                    assert!(!req.headers.contains_key("authorization"));
                    let body: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(
                        body,
                        json!({
                            "uses": 1,
                            "expireTime": "2025-10-09T09:23:20.000Z",
                            "newSessionExpireTime": "2025-10-09T08:54:20.000Z",
                            "bidiGenerateContentSetup": {
                                "generationConfig": { "responseModalities": ["AUDIO"] },
                                "systemInstruction": { "parts": [{ "text": "Brief." }] },
                                "model": "models/gemini-3.8-live",
                            },
                        })
                    );
                    respond(200, json!({ "name": "auth_tokens/ek_3" }).to_string(), &[])
                }
                other => panic!("unexpected URL: {other}"),
            }
        });

        let live = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    REALTIME_ENGINES[0],
                    "gpt-live-1",
                    RealtimeTransportInput::webrtc_with_dcid("v=0\r\no=offer\r\n", 4),
                )
                .api_key(Secret::new("sk-openai"))
                .session(
                    json!({ "instructions": "Be concise.", "voice": "marin", "model": "ignored" }),
                ),
            )
            .await
            .unwrap();
        assert_eq!(
            live,
            RealtimeTransport::WebRtc {
                sdp: "v=0\r\no=live-answer\r\n".into()
            }
        );

        let rtc = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    REALTIME_ENGINES[1],
                    "gpt-realtime-2.1",
                    RealtimeTransportInput::webrtc_with_dcid("v=0\r\no=offer\r\n", 4),
                )
                .api_key("sk-openai")
                .session(json!({ "type": "realtime", "instructions": "Brief." })),
            )
            .await
            .unwrap();
        assert_eq!(
            rtc,
            RealtimeTransport::WebRtc {
                sdp: "v=0\r\no=rtc-answer\r\n".into()
            }
        );

        let oai_ws = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    REALTIME_ENGINES[1],
                    "gpt-realtime-2.1",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("sk-openai")
                .session(json!({ "type": "realtime", "instructions": "Brief." })),
            )
            .await
            .unwrap();
        assert_eq!(
            oai_ws,
            RealtimeTransport::WebSocket {
                url: "wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1".into(),
                token: "ek_1".into(),
                expires_at: 1_760_000_060,
            }
        );

        let xai_ws = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    REALTIME_ENGINES[2],
                    "grok-voice-3.0",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("xai-key")
                .session(json!({ "voice": "ara" })),
            )
            .await
            .unwrap();
        assert_eq!(
            xai_ws,
            RealtimeTransport::WebSocket {
                url: "wss://api.x.ai/v1/realtime?model=grok-voice-3.0".into(),
                token: "ek_2".into(),
                expires_at: 1_760_000_120,
            }
        );

        let gemini_ws = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    REALTIME_ENGINES[3],
                    "gemini-3.8-live",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("gemini-key")
                .session(json!({
                    "generationConfig": { "responseModalities": ["AUDIO"] },
                    "systemInstruction": { "parts": [{ "text": "Brief." }] },
                })),
            )
            .await
            .unwrap();
        assert_eq!(
            gemini_ws,
            RealtimeTransport::WebSocket {
                url: "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained".into(),
                token: "auth_tokens/ek_3".into(),
                expires_at: 1_760_000_060,
            }
        );
    }

    #[tokio::test]
    async fn rejects_unsupported_transports_and_non_object_session_before_network() {
        let client = test_client(|_| panic!("invalid request reached the network"));

        let cases = [
            (
                RealtimeEngine::OpenAiLive,
                "gpt-live-1",
                RealtimeTransportInput::websocket(),
                "gpt-live-1 only supports webrtc transport",
            ),
            (
                RealtimeEngine::XaiRealtime,
                "grok-voice-3.0",
                RealtimeTransportInput::webrtc("v=0"),
                "grok-voice-3.0 only supports websocket transport",
            ),
            (
                RealtimeEngine::GeminiLive,
                "gemini-3.8-live",
                RealtimeTransportInput::webrtc("v=0"),
                "gemini-3.8-live only supports websocket transport",
            ),
        ];

        for (engine, model, transport, expected_msg) in cases {
            let err = client
                .realtime_connect(RealtimeConnectInput::new(engine, model, transport).api_key("k"))
                .await
                .unwrap_err();
            assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
            assert_eq!(err.message(), expected_msg);
        }

        let bad_session = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::OpenAiRealtime,
                    "gpt-realtime-2.1",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("k")
                .session(json!(["not", "an", "object"])),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            bad_session.reason(),
            AiErrorReason::InvalidRequest { .. }
        ));
    }

    #[cfg(any_queued_media)]
    #[tokio::test]
    async fn honors_custom_base_url_headers_and_middleware() {
        let middleware_hits = Arc::new(AtomicUsize::new(0));
        let hits = middleware_hits.clone();

        let client = test_client(|req| match req.url.as_str() {
            "https://litellm.example.com/v1/realtime/client_secrets" => {
                assert_eq!(
                    req.headers.get("authorization").map(String::as_str),
                    Some("Bearer overridden")
                );
                assert_eq!(
                    req.headers.get("x-tenant").map(String::as_str),
                    Some("acme")
                );
                assert_eq!(req.headers.get("x-mw").map(String::as_str), Some("1"));
                respond(
                    200,
                    json!({ "value": "ek_litellm", "expires_at": 1_760_000_060 }).to_string(),
                    &[],
                )
            }
            "http://127.0.0.1:8000/v1/realtime/calls" => {
                assert!(!req.headers.contains_key("authorization"));
                assert_eq!(req.headers.get("x-local").map(String::as_str), Some("1"));
                respond(
                    200,
                    "v=0\r\no=local-answer\r\n",
                    &[("content-type", "application/sdp")],
                )
            }
            "https://proxy.example.com/xai/v1/realtime/client_secrets" => {
                assert_eq!(
                    req.headers.get("authorization").map(String::as_str),
                    Some("Bearer xai-proxy-key")
                );
                assert_eq!(req.headers.get("x-route").map(String::as_str), Some("xai"));
                respond(
                    200,
                    json!({ "value": "ek_xai_proxy", "expires_at": 1_760_000_120 }).to_string(),
                    &[],
                )
            }
            "https://proxy.example.com/gemini/v1beta/auth_tokens" => {
                assert_eq!(
                    req.headers.get("x-goog-api-key").map(String::as_str),
                    Some("gemini-proxy-key")
                );
                assert_eq!(
                    req.headers.get("x-route").map(String::as_str),
                    Some("gemini")
                );
                respond(
                    200,
                    json!({ "name": "auth_tokens/ek_gemini_proxy" }).to_string(),
                    &[],
                )
            }
            other => panic!("unexpected URL: {other}"),
        });

        let mw = middleware_fn(move |mut req, next| {
            hits.fetch_add(1, Ordering::SeqCst);
            req.set_header("x-mw", "1");
            next.run(req)
        });

        let litellm = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::OpenAiRealtime,
                    "vertex-gemini-live",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("sk-litellm")
                .base_url("https://litellm.example.com/v1/")
                .header("x-tenant", "acme")
                .header("authorization", "Bearer overridden")
                .session(json!({ "type": "realtime", "instructions": "Brief." })),
            )
            .middleware(mw)
            .await
            .unwrap();
        assert_eq!(middleware_hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            litellm,
            RealtimeTransport::WebSocket {
                url: "wss://litellm.example.com/v1/realtime?model=vertex-gemini-live".into(),
                token: "ek_litellm".into(),
                expires_at: 1_760_000_060,
            }
        );

        let local_rtc = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::OpenAiRealtime,
                    "local-rtc",
                    RealtimeTransportInput::webrtc("v=0\r\no=offer\r\n"),
                )
                .base_url("http://127.0.0.1:8000/v1/")
                .headers([("x-local", "1")]),
            )
            .await
            .unwrap();
        assert_eq!(
            local_rtc,
            RealtimeTransport::WebRtc {
                sdp: "v=0\r\no=local-answer\r\n".into()
            }
        );

        let xai_proxy = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::XaiRealtime,
                    "grok-proxy",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("xai-proxy-key")
                .base_url("https://proxy.example.com/xai/v1")
                .header("x-route", "xai"),
            )
            .await
            .unwrap();
        assert_eq!(
            xai_proxy,
            RealtimeTransport::WebSocket {
                url: "wss://proxy.example.com/xai/v1/realtime?model=grok-proxy".into(),
                token: "ek_xai_proxy".into(),
                expires_at: 1_760_000_120,
            }
        );

        let gemini_proxy = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::GeminiLive,
                    "gemini-3.8-live",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("gemini-proxy-key")
                .base_url("https://proxy.example.com/gemini/v1beta/")
                .header("x-route", "gemini"),
            )
            .await
            .unwrap();
        assert_eq!(
            gemini_proxy,
            RealtimeTransport::WebSocket {
                url: "wss://proxy.example.com/gemini/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained".into(),
                token: "auth_tokens/ek_gemini_proxy".into(),
                expires_at: 1_760_000_060,
            }
        );
    }

    #[cfg(any_queued_media)]
    #[tokio::test]
    async fn supports_none_and_direct_websocket_auth_without_http() {
        let client = test_client(|_| panic!("direct or keyless auth should not hit HTTP"));

        let keyless_oai = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::OpenAiRealtime,
                    "mistralai/Voxtral-Mini-4B-Realtime-2602",
                    RealtimeTransportInput::websocket(),
                )
                .base_url("http://127.0.0.1:8000/v1/")
                .auth(RealtimeAuth::None),
            )
            .await
            .unwrap();
        assert_eq!(
            keyless_oai,
            RealtimeTransport::WebSocket {
                url: "ws://127.0.0.1:8000/v1/realtime?model=mistralai%2FVoxtral-Mini-4B-Realtime-2602".into(),
                token: String::new(),
                expires_at: 1_760_003_600,
            }
        );

        let direct_oai = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::OpenAiRealtime,
                    "vertex-gemini-live",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("sk-scoped-virtual")
                .base_url("https://litellm.example.com/v1")
                .auth(RealtimeAuth::Direct),
            )
            .await
            .unwrap();
        assert_eq!(
            direct_oai,
            RealtimeTransport::WebSocket {
                url: "wss://litellm.example.com/v1/realtime?model=vertex-gemini-live".into(),
                token: "sk-scoped-virtual".into(),
                expires_at: 1_760_003_600,
            }
        );

        let direct_xai = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::XaiRealtime,
                    "grok-voice-3.0",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("xai-direct")
                .auth(RealtimeAuth::Direct),
            )
            .await
            .unwrap();
        assert_eq!(
            direct_xai,
            RealtimeTransport::WebSocket {
                url: "wss://api.x.ai/v1/realtime?model=grok-voice-3.0".into(),
                token: "xai-direct".into(),
                expires_at: 1_760_003_600,
            }
        );

        for base in [
            "http://127.0.0.1:9000/v1beta",
            "http://127.0.0.1:9000/v1alpha",
        ] {
            let keyless_gemini = client
                .realtime_connect(
                    RealtimeConnectInput::new(
                        RealtimeEngine::GeminiLive,
                        "gemini-3.8-live",
                        RealtimeTransportInput::websocket(),
                    )
                    .base_url(base)
                    .auth(RealtimeAuth::None),
                )
                .await
                .unwrap();
            assert_eq!(
                keyless_gemini,
                RealtimeTransport::WebSocket {
                    url: "ws://127.0.0.1:9000/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent".into(),
                    token: String::new(),
                    expires_at: 1_760_003_600,
                }
            );
        }

        for empty_key in [None, Some("")] {
            let mut input = RealtimeConnectInput::new(
                RealtimeEngine::OpenAiRealtime,
                "vertex-gemini-live",
                RealtimeTransportInput::websocket(),
            )
            .base_url("https://litellm.example.com/v1")
            .auth(RealtimeAuth::Direct);
            if let Some(key) = empty_key {
                input = input.api_key(key);
            }
            let err = client.realtime_connect(input).await.unwrap_err();
            assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
            assert_eq!(
                err.message(),
                "openai-realtime direct auth requires an API key"
            );
        }
    }

    #[tokio::test]
    async fn classifies_malformed_responses_and_http_errors() {
        let client = test_client(|req| match req.url.as_str() {
            "https://api.openai.com/v1/realtime/client_secrets" => respond(
                200,
                r#"{"error":{"code":"bad_payload"}}"#,
                &[("content-type", "application/json")],
            ),
            "https://api.x.ai/v1/realtime/client_secrets" => respond(
                200,
                "not-json",
                &[("x-amzn-errortype", "SerializationException")],
            ),
            "https://generativelanguage.googleapis.com/v1beta/auth_tokens" => respond(
                401,
                r#"{"error":{"message":"API key not valid","status":"UNAUTHENTICATED"}}"#,
                &[("content-type", "application/json")],
            ),
            other => panic!("unexpected URL: {other}"),
        });

        let missing_fields = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::OpenAiRealtime,
                    "gpt-realtime-2.1",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("sk"),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            missing_fields.reason(),
            AiErrorReason::InvalidOutput { route: Some(r) } if r == "openai-realtime"
        ));
        assert_eq!(
            missing_fields.message(),
            "openai-realtime returned an invalid response"
        );
        assert_eq!(missing_fields.status(), Some(200));
        assert_eq!(missing_fields.code(), Some("bad_payload"));
        assert_eq!(
            missing_fields.body(),
            Some(r#"{"error":{"code":"bad_payload"}}"#)
        );

        let bad_json = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::XaiRealtime,
                    "grok-voice-3.0",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("xai"),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            bad_json.reason(),
            AiErrorReason::InvalidOutput { route: Some(r) } if r == "xai-realtime"
        ));
        assert_eq!(bad_json.code(), Some("SerializationException"));

        let http_err = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::GeminiLive,
                    "gemini-3.8-live",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("bad-key"),
            )
            .await
            .unwrap_err();
        assert!(http_err.is_auth());
        assert_eq!(http_err.status(), Some(401));
    }

    #[tokio::test]
    async fn decodes_float_expires_at_and_normalizes_multipart_sdp_crlf() {
        let client = test_client(|req| match req.url.as_str() {
            "https://whole.example.com/v1/realtime/client_secrets" => respond(
                200,
                r#"{"value":"ek_whole","expires_at":1760000060.0}"#,
                &[],
            ),
            "https://frac.example.com/v1/realtime/client_secrets" => {
                respond(200, r#"{"value":"ek_frac","expires_at":1760000060.5}"#, &[])
            }
            "https://neg.example.com/v1/realtime/client_secrets" => {
                respond(200, r#"{"value":"ek_neg","expires_at":-1.0}"#, &[])
            }
            "https://big.example.com/v1/realtime/client_secrets" => respond(
                200,
                r#"{"value":"ek_big","expires_at":18446744073709551616.0}"#,
                &[],
            ),
            "https://api.openai.com/v1/realtime/calls" => {
                let ct = req.headers.get("content-type").unwrap();
                let text = String::from_utf8(req.body.unwrap().to_vec()).unwrap();
                let fields = parse_multipart_text_fields(ct, &text);
                assert_eq!(
                    fields.get("sdp").unwrap(),
                    "v=0\r\no=offer\r\ns=-\r\nt=0 0\r\n"
                );
                respond(
                    200,
                    "v=0\r\no=answer\r\n",
                    &[("content-type", "application/sdp")],
                )
            }
            other => panic!("unexpected URL: {other}"),
        });

        for (base, expected_token) in [
            ("https://whole.example.com/v1", "ek_whole"),
            ("https://frac.example.com/v1", "ek_frac"),
        ] {
            let res = client
                .realtime_connect(
                    RealtimeConnectInput::new(
                        RealtimeEngine::OpenAiRealtime,
                        "gpt-realtime-2.1",
                        RealtimeTransportInput::websocket(),
                    )
                    .api_key("sk")
                    .base_url(base),
                )
                .await
                .unwrap();
            assert!(matches!(
                res,
                RealtimeTransport::WebSocket { token, expires_at: 1_760_000_060, .. }
                    if token == expected_token
            ));
        }

        for base in ["https://neg.example.com/v1", "https://big.example.com/v1"] {
            let err = client
                .realtime_connect(
                    RealtimeConnectInput::new(
                        RealtimeEngine::OpenAiRealtime,
                        "gpt-realtime-2.1",
                        RealtimeTransportInput::websocket(),
                    )
                    .api_key("sk")
                    .base_url(base),
                )
                .await
                .unwrap_err();
            assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
        }

        let rtc = client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::OpenAiRealtime,
                    "gpt-realtime-2.1",
                    RealtimeTransportInput::webrtc("v=0\no=offer\rs=-\r\nt=0 0\n"),
                )
                .api_key("sk"),
            )
            .await
            .unwrap();
        assert_eq!(
            rtc,
            RealtimeTransport::WebRtc {
                sdp: "v=0\r\no=answer\r\n".into()
            }
        );
    }

    #[test]
    fn debug_redacts_api_keys_tokens_headers_and_urls() {
        let input = RealtimeConnectInput::new(
            RealtimeEngine::OpenAiRealtime,
            "gpt-realtime-2.1",
            RealtimeTransportInput::websocket(),
        )
        .api_key("sk-super-secret-key")
        .base_url("https://user:pass@proxy.example.com/v1?api_key=url-secret")
        .header("authorization", "Bearer header-secret")
        .header("x-goog-api-key", "goog-secret")
        .header("x-tenant", "acme");

        let input_dbg = format!("{input:?}");
        assert!(!input_dbg.contains("sk-super-secret-key"));
        assert!(!input_dbg.contains("user:pass"));
        assert!(!input_dbg.contains("url-secret"));
        assert!(!input_dbg.contains("header-secret"));
        assert!(!input_dbg.contains("goog-secret"));
        assert!(input_dbg.contains("acme"));
        assert!(input_dbg.contains(REDACTED));

        let transport = RealtimeTransport::WebSocket {
            url: "wss://example.com/realtime?model=gpt-realtime&token=qs-secret".into(),
            token: "ek_ephemeral_secret_token".into(),
            expires_at: 1_760_000_060,
        };
        let transport_dbg = format!("{transport:?}");
        assert!(!transport_dbg.contains("ek_ephemeral_secret_token"));
        assert!(!transport_dbg.contains("qs-secret"));
        assert!(transport_dbg.contains("gpt-realtime"));
        assert!(transport_dbg.contains(REDACTED));
    }

    #[cfg(any_queued_media)]
    #[tokio::test]
    async fn caller_headers_override_auth_and_json_content_type_but_keep_multipart_boundary() {
        let client = test_client(|req| {
            if req.url.ends_with("/realtime/client_secrets") {
                assert_eq!(
                    req.headers.get("authorization").map(String::as_str),
                    Some("Bearer caller-rt")
                );
                assert_eq!(
                    req.headers.get("content-type").map(String::as_str),
                    Some("application/json; charset=utf-8")
                );
                respond(
                    200,
                    json!({ "value": "ek_1", "expires_at": 1_760_000_060 }).to_string(),
                    &[],
                )
            } else if req.url.ends_with("/auth_tokens") {
                assert_eq!(
                    req.headers.get("x-goog-api-key").map(String::as_str),
                    Some("caller-gemini")
                );
                respond(200, json!({ "name": "auth_tokens/ek_2" }).to_string(), &[])
            } else if req.url.ends_with("/realtime/calls") {
                assert_eq!(
                    req.headers.get("authorization").map(String::as_str),
                    Some("Bearer caller-rtc")
                );
                let ct = req.headers.get("content-type").expect("content-type");
                assert!(
                    ct.starts_with("multipart/form-data; boundary="),
                    "expected multipart boundary, got {ct}"
                );
                respond(
                    200,
                    "v=0\r\no=answer\r\n",
                    &[("content-type", "application/sdp")],
                )
            } else {
                panic!("unexpected URL: {}", req.url);
            }
        });

        client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::OpenAiRealtime,
                    "gpt-realtime",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("sk-openai")
                .header("Authorization", "Bearer caller-rt")
                .header("Content-Type", "application/json; charset=utf-8"),
            )
            .await
            .unwrap();

        client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::GeminiLive,
                    "gemini-3.8-live",
                    RealtimeTransportInput::websocket(),
                )
                .api_key("gemini-key")
                .header("X-Goog-Api-Key", "caller-gemini"),
            )
            .await
            .unwrap();

        client
            .realtime_connect(
                RealtimeConnectInput::new(
                    RealtimeEngine::OpenAiRealtime,
                    "gpt-realtime",
                    RealtimeTransportInput::webrtc("v=0\r\no=offer\r\n"),
                )
                .api_key("sk-openai")
                .header("Authorization", "Bearer caller-rtc")
                .header("Content-Type", "application/json"),
            )
            .await
            .unwrap();
    }
}
