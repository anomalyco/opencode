//! HTTP transport abstraction, middleware chain, per-phase timeouts, and SSE/WebSocket seams.

#[cfg(feature = "amazon-bedrock")]
pub(crate) mod aws_eventstream;
pub(crate) mod continuation;
#[cfg(feature = "reqwest-transport")]
pub(crate) mod reqwest_transport;
pub(crate) mod sse;
pub(crate) mod websocket;
pub(crate) mod ws_trait;

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use futures_util::StreamExt;
use tokio::time::Instant;

use crate::classify::{
    ProviderFailureInput, classify_provider_failure, parse_rate_limit_details,
    parse_retry_after_ms, provider_error_message,
};
use crate::error::{
    AiError, AiErrorReason, HttpContext, Result, TimeoutScope, TransportOperation, TransportType,
};
use crate::schema::options::TimeoutConfig;

#[cfg(any(test, proto_anthropic_messages, feature = "openai-responses"))]
pub(crate) use continuation::ChannelCheckpoint;
pub(crate) use continuation::Continuation;
#[cfg(any(test, proto_anthropic_messages))]
pub(crate) use continuation::ContinuationAttempt;
#[cfg(all(test, feature = "anthropic"))]
pub(crate) use continuation::MemoryContinuation;
#[cfg(feature = "reqwest-transport")]
pub use reqwest_transport::ReqwestTransport;
#[cfg(any(feature = "rustls-ring", feature = "websocket"))]
pub(crate) use tls::tls_config;
#[cfg(feature = "websocket")]
pub use websocket::TungsteniteConnector;

#[cfg(any(feature = "rustls-ring", feature = "websocket"))]
mod tls {
    use std::sync::{Arc, LazyLock, OnceLock};

    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};

    pub(crate) fn tls_config() -> Arc<rustls::ClientConfig> {
        static CONFIG: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
            // Match packages/cli-rs: ring avoids CMake/NASM build requirements of aws-lc-sys.
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .expect("ring supports default TLS versions")
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(PlatformVerifier {
                    provider,
                    verifier: OnceLock::new(),
                }))
                .with_no_client_auth();
            Arc::new(config)
        });
        CONFIG.clone()
    }

    #[derive(Debug)]
    struct PlatformVerifier {
        provider: Arc<rustls::crypto::CryptoProvider>,
        verifier: OnceLock<Result<rustls_platform_verifier::Verifier, rustls::Error>>,
    }

    impl PlatformVerifier {
        fn get(&self) -> Result<&rustls_platform_verifier::Verifier, rustls::Error> {
            self.verifier
                .get_or_init(|| rustls_platform_verifier::Verifier::new(self.provider.clone()))
                .as_ref()
                .map_err(Clone::clone)
        }
    }

    impl ServerCertVerifier for PlatformVerifier {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            intermediates: &[CertificateDer<'_>],
            server_name: &ServerName<'_>,
            ocsp_response: &[u8],
            now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            self.get()?.verify_server_cert(
                end_entity,
                intermediates,
                server_name,
                ocsp_response,
                now,
            )
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            self.get()?.verify_tls12_signature(message, cert, dss)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            self.get()?.verify_tls13_signature(message, cert, dss)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.provider
                .signature_verification_algorithms
                .supported_schemes()
        }
    }
}
pub(crate) use websocket::{WebSocketChannelDriver, WebSocketChannelExecution};
pub use websocket::{
    WebSocketEvent, WebSocketEventType, WebSocketFallback, WebSocketHookContext, WebSocketPool,
    WebSocketPoolSettings, WebSocketSource,
};
pub use ws_trait::{
    SplitWebSocketChannel, WebSocketChannel, WebSocketConnector, WebSocketFrame,
    WebSocketHandshake, WebSocketOptions, WebSocketSink, WebSocketStream, WsBoxFuture,
};

/// Boxed `Send` future returned across async trait boundaries.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
/// Boxed asynchronous byte stream for HTTP response bodies.
pub type BodyStream =
    Pin<Box<dyn Stream<Item = std::result::Result<Bytes, TransportError>> + Send>>;

/// Low-level transport failure before or during an HTTP exchange.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct TransportError {
    /// Human-readable message.
    pub message: String,
    /// Provider or transport error code, when reported.
    pub code: Option<String>,
    /// Is timeout.
    pub is_timeout: bool,
}

impl TransportError {
    /// Create a new `TransportError`.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
            is_timeout: false,
        }
    }

    /// Return a copy with updated code.
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }

    /// Timeout.
    pub fn timeout(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
            is_timeout: true,
        }
    }
}

/// How a [`Transport`] treats `3xx` responses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RedirectMode {
    /// Follow redirects inside the transport.
    #[default]
    Follow,
    /// Return `3xx` responses as they are, so the caller decides which headers reach the next hop. Custom
    /// [`Transport`]s must honor it: one that follows redirects anyway sends the request's credentials to every hop.
    Manual,
}

/// Prepared outbound HTTP request.
#[derive(Clone)]
pub struct HttpRequest {
    /// Method.
    pub method: String,
    /// Target URL of the request or resource.
    pub url: String,
    /// Lowercase header names.
    pub headers: BTreeMap<String, String>,
    /// Raw response or request body payload, when available.
    pub body: Option<Bytes>,
    /// Whether the transport follows redirects or returns them to the caller.
    pub redirect: RedirectMode,
}

impl HttpRequest {
    /// Create a new `HttpRequest`.
    pub fn new(method: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            url: url.into(),
            headers: BTreeMap::new(),
            body: None,
            redirect: RedirectMode::Follow,
        }
    }

    /// Set set header.
    pub fn set_header(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
    }
}

impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &crate::secret::RedactedUrl(&self.url))
            .field("headers", &crate::secret::RedactedHeaders(&self.headers))
            .field("body", &self.body)
            .field("redirect", &self.redirect)
            .finish()
    }
}

/// Streaming HTTP response returned by a [`Transport`].
pub struct HttpResponse {
    /// HTTP status code or job state.
    pub status: u16,
    /// Lowercase header names.
    pub headers: BTreeMap<String, String>,
    /// Raw response or request body payload, when available.
    pub body: BodyStream,
}

impl HttpResponse {
    /// Return header.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// Read the entire response body into memory.
    pub async fn bytes(mut self) -> std::result::Result<Bytes, TransportError> {
        let mut buf = Vec::new();
        while let Some(chunk) = self.body.next().await {
            buf.extend_from_slice(&chunk?);
        }
        Ok(Bytes::from(buf))
    }

    /// Read the entire response body as UTF-8 text.
    pub async fn text(self) -> std::result::Result<String, TransportError> {
        let bytes = self.bytes().await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

impl std::fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &crate::secret::RedactedHeaders(&self.headers))
            .finish_non_exhaustive()
    }
}

/// Pluggable HTTP transport seam. Production uses `ReqwestTransport`; tests use `opencode-ai-replay`.
pub trait Transport: Send + Sync {
    /// Return send.
    fn send(
        &self,
        request: HttpRequest,
    ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>>;
}

/// Composable HTTP middleware applied around every provider request.
pub trait HttpMiddleware: Send + Sync + 'static {
    /// Return handle.
    fn handle(
        &self,
        request: HttpRequest,
        next: Next,
    ) -> BoxFuture<'static, std::result::Result<HttpResponse, TransportError>>;
}

/// Owned continuation handle passed to [`HttpMiddleware::handle`].
#[derive(Clone)]
pub struct Next {
    transport: Arc<dyn Transport>,
    middlewares: Arc<[Arc<dyn HttpMiddleware>]>,
    index: usize,
}

impl Next {
    /// Run.
    pub fn run(
        self,
        request: HttpRequest,
    ) -> BoxFuture<'static, std::result::Result<HttpResponse, TransportError>> {
        if let Some(current) = self.middlewares.get(self.index).cloned() {
            let next = Next {
                transport: self.transport,
                middlewares: self.middlewares,
                index: self.index + 1,
            };
            current.handle(request, next)
        } else {
            let transport = self.transport;
            Box::pin(async move { transport.send(request).await })
        }
    }
}

/// Wrap an async closure as an [`HttpMiddleware`].
pub fn middleware_fn<F, Fut>(f: F) -> Arc<dyn HttpMiddleware>
where
    F: Fn(HttpRequest, Next) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = std::result::Result<HttpResponse, TransportError>> + Send + 'static,
{
    struct FnMiddleware<F>(F);
    impl<F, Fut> HttpMiddleware for FnMiddleware<F>
    where
        F: Fn(HttpRequest, Next) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<HttpResponse, TransportError>> + Send + 'static,
    {
        fn handle(
            &self,
            request: HttpRequest,
            next: Next,
        ) -> BoxFuture<'static, std::result::Result<HttpResponse, TransportError>> {
            Box::pin((self.0)(request, next))
        }
    }
    Arc::new(FnMiddleware(f))
}

/// Response body stream with per-chunk and total timeouts enforced as [`AiError`].
pub type TimedBodyStream = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send>>;

/// Checked HTTP response whose status is `< 400` and whose body enforces chunk/total timeouts.
pub(crate) struct ExecutedResponse {
    pub url: String,
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: TimedBodyStream,
}

impl ExecutedResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn http_context(&self) -> HttpContext {
        HttpContext {
            url: self.url.clone(),
            status: self.status,
            headers: self.headers.clone(),
        }
    }

    /// Consume the response body into owned bytes, enforcing chunk/total timeouts.
    pub async fn bytes(mut self) -> Result<Bytes> {
        let mut buf = Vec::new();
        while let Some(chunk) = self.body.next().await {
            buf.extend_from_slice(&chunk?);
        }
        Ok(Bytes::from(buf))
    }

    /// Consume the response body into a UTF-8 string, enforcing chunk/total timeouts.
    #[cfg(any(test, any_queued_media))]
    pub async fn text(self) -> Result<String> {
        let bytes = self.bytes().await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

impl std::fmt::Debug for ExecutedResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecutedResponse")
            .field("url", &crate::secret::RedactedUrl(&self.url))
            .field("status", &self.status)
            .field("headers", &crate::secret::RedactedHeaders(&self.headers))
            .finish_non_exhaustive()
    }
}

/// Executes every HTTP request through one unified middleware + timeout + error-classification pipeline.
#[derive(Clone)]
pub(crate) struct RequestExecutor {
    transport: Arc<dyn Transport>,
    middlewares: Vec<Arc<dyn HttpMiddleware>>,
}

impl RequestExecutor {
    pub fn new(transport: Arc<dyn Transport>, middlewares: Vec<Arc<dyn HttpMiddleware>>) -> Self {
        Self {
            transport,
            middlewares,
        }
    }

    pub async fn execute(
        &self,
        request: HttpRequest,
        timeouts: TimeoutConfig,
        call_middlewares: &[Arc<dyn HttpMiddleware>],
    ) -> Result<ExecutedResponse> {
        timeouts.validate()?;
        let method = request.method.clone();
        let url = request.url.clone();

        let mut chain = Vec::with_capacity(self.middlewares.len() + call_middlewares.len());
        chain.extend(self.middlewares.iter().cloned());
        chain.extend(call_middlewares.iter().cloned());

        let total_deadline = timeouts
            .effective_total()
            .and_then(|d| Instant::now().checked_add(d));
        let headers_timeout = timeouts.effective_headers();

        let send_fut = Next {
            transport: self.transport.clone(),
            middlewares: Arc::from(chain),
            index: 0,
        }
        .run(request);
        let response = await_with_phase_timeout(
            send_fut,
            headers_timeout,
            total_deadline,
            TimeoutScope::Headers,
            TransportOperation::Request,
            &url,
        )
        .await?;

        if response.status >= 400 {
            return Err(failed_response(
                response,
                &method,
                &url,
                total_deadline,
                timeouts.effective_chunk(),
            )
            .await);
        }

        let timed_body = wrap_timed_body(
            response.body,
            timeouts.effective_chunk(),
            total_deadline,
            url.clone(),
        );
        Ok(ExecutedResponse {
            url,
            status: response.status,
            headers: response.headers,
            body: timed_body,
        })
    }
}

async fn await_with_phase_timeout<T>(
    fut: impl Future<Output = std::result::Result<T, TransportError>>,
    phase_limit: Option<Duration>,
    total_deadline: Option<Instant>,
    phase_scope: TimeoutScope,
    operation: TransportOperation,
    url: &str,
) -> Result<T> {
    let total_remaining = total_deadline.map(|d| d.saturating_duration_since(Instant::now()));
    let (limit, scope) = match (phase_limit, total_remaining) {
        (Some(p), Some(t)) if t <= p => (Some(t), TimeoutScope::Total),
        (Some(p), _) => (Some(p), phase_scope),
        (None, Some(t)) => (Some(t), TimeoutScope::Total),
        (None, None) => (None, phase_scope),
    };

    let result = match limit.filter(|dur| Instant::now().checked_add(*dur).is_some()) {
        Some(dur) => match tokio::time::timeout(dur, fut).await {
            Ok(inner) => inner,
            Err(_) => {
                let timeout_ms = dur.as_millis().min(u128::from(u64::MAX)) as u64;
                let label = match scope {
                    TimeoutScope::Headers => "Response headers timed out",
                    TimeoutScope::Chunk => "Response chunk timed out",
                    TimeoutScope::Total => "Request timed out",
                    TimeoutScope::Poll => "Poll timed out",
                };
                return Err(AiError::new(
                    AiErrorReason::Timeout {
                        scope: Some(scope),
                        timeout: Some(std::time::Duration::from_millis(timeout_ms)),
                        operation: Some(operation),
                        url: Some(url.to_owned()),
                    },
                    format!("{label} after {timeout_ms}ms"),
                ));
            }
        },
        None => fut.await,
    };

    result.map_err(|err| map_transport_error(err, operation, url))
}

fn map_transport_error(err: TransportError, operation: TransportOperation, url: &str) -> AiError {
    if err.is_timeout {
        return AiError::new(
            AiErrorReason::Timeout {
                scope: None,
                timeout: None,
                operation: Some(operation),
                url: Some(url.to_owned()),
            },
            err.message,
        );
    }
    AiError::new(
        AiErrorReason::Network {
            transport: TransportType::Http,
            operation,
            url: Some(url.to_owned()),
            phase: None,
            delivery: None,
            recovery: None,
        },
        err.message,
    )
    .with_code(err.code)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimedBodyState {
    Active,
    Done,
}

#[derive(Debug, Clone, Copy)]
struct ArmedDeadline {
    scope: TimeoutScope,
    timeout_ms: u64,
}

/// Streaming adapter that enforces per-chunk and total deadlines with a single lazily-armed
/// reusable `tokio::time::Sleep`, avoiding per-chunk timer allocations when data is ready.
struct TimedBody {
    inner: BodyStream,
    chunk_timeout: Option<Duration>,
    total_deadline: Option<Instant>,
    url: String,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    armed: Option<ArmedDeadline>,
    state: TimedBodyState,
}

impl TimedBody {
    fn timeout_error(&self, scope: TimeoutScope, timeout_ms: u64) -> AiError {
        AiError::new(
            AiErrorReason::Timeout {
                scope: Some(scope),
                timeout: Some(std::time::Duration::from_millis(timeout_ms)),
                operation: Some(TransportOperation::Read),
                url: Some(self.url.clone()),
            },
            format!("Stream timed out after {timeout_ms}ms"),
        )
    }

    fn next_deadline(&self) -> Option<(Instant, TimeoutScope, u64)> {
        let now = Instant::now();
        let total = self
            .total_deadline
            .map(|d| (d, d.saturating_duration_since(now)));
        let chunk = self
            .chunk_timeout
            .and_then(|c| now.checked_add(c).map(|deadline| (deadline, c)));
        match (chunk, total) {
            (Some((_, cd)), Some((td, tr))) if tr <= cd => Some((
                td,
                TimeoutScope::Total,
                tr.as_millis().min(u128::from(u64::MAX)) as u64,
            )),
            (Some((cd_inst, cd)), _) => Some((
                cd_inst,
                TimeoutScope::Chunk,
                cd.as_millis().min(u128::from(u64::MAX)) as u64,
            )),
            (None, Some((td, tr))) => Some((
                td,
                TimeoutScope::Total,
                tr.as_millis().min(u128::from(u64::MAX)) as u64,
            )),
            (None, None) => None,
        }
    }
}

impl Stream for TimedBody {
    type Item = Result<Bytes>;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        if this.state == TimedBodyState::Done {
            return std::task::Poll::Ready(None);
        }

        match this.inner.as_mut().poll_next(cx) {
            std::task::Poll::Ready(Some(Ok(bytes))) => {
                this.armed = None;
                std::task::Poll::Ready(Some(Ok(bytes)))
            }
            std::task::Poll::Ready(Some(Err(err))) => {
                this.state = TimedBodyState::Done;
                this.armed = None;
                let mapped = map_transport_error(err, TransportOperation::Read, &this.url);
                std::task::Poll::Ready(Some(Err(mapped)))
            }
            std::task::Poll::Ready(None) => {
                this.state = TimedBodyState::Done;
                this.armed = None;
                std::task::Poll::Ready(None)
            }
            std::task::Poll::Pending => {
                if this.armed.is_none() {
                    let Some((deadline, scope, timeout_ms)) = this.next_deadline() else {
                        return std::task::Poll::Pending;
                    };
                    match &mut this.sleep {
                        Some(sleep) => sleep.as_mut().reset(deadline),
                        None => this.sleep = Some(Box::pin(tokio::time::sleep_until(deadline))),
                    }
                    this.armed = Some(ArmedDeadline { scope, timeout_ms });
                }

                if let (Some(sleep), Some(armed)) = (this.sleep.as_mut(), this.armed)
                    && sleep.as_mut().poll(cx).is_ready()
                {
                    this.state = TimedBodyState::Done;
                    this.armed = None;
                    return std::task::Poll::Ready(Some(Err(
                        this.timeout_error(armed.scope, armed.timeout_ms)
                    )));
                }

                std::task::Poll::Pending
            }
        }
    }
}

fn wrap_timed_body(
    body: BodyStream,
    chunk_timeout: Option<Duration>,
    total_deadline: Option<Instant>,
    url: String,
) -> TimedBodyStream {
    Box::pin(TimedBody {
        inner: body,
        chunk_timeout,
        total_deadline,
        url,
        sleep: None,
        armed: None,
        state: TimedBodyState::Active,
    })
}

const MAX_ERROR_BODY_CHARS: usize = 2000;

async fn failed_response(
    response: HttpResponse,
    method: &str,
    url: &str,
    total_deadline: Option<Instant>,
    chunk_timeout: Option<Duration>,
) -> AiError {
    let status = response.status;
    let headers = response.headers.clone();
    let raw_body = await_with_phase_timeout(
        response.text(),
        chunk_timeout,
        total_deadline,
        TimeoutScope::Chunk,
        TransportOperation::Read,
        url,
    )
    .await
    .ok();

    let message = format_provider_message(method, url, status, raw_body.as_deref());
    let retry_after_ms = parse_retry_after_ms(&headers);
    let rate_limit = parse_rate_limit_details(&headers);
    let http = Some(HttpContext {
        url: url.to_owned(),
        status,
        headers,
    });

    classify_provider_failure(ProviderFailureInput {
        message,
        status: Some(status),
        raw_body,
        data: None,
        http,
        retry_after_ms,
        rate_limit,
    })
}

fn format_provider_message(method: &str, url: &str, status: u16, body: Option<&str>) -> String {
    let fallback = format!("Provider request failed with HTTP {status}");
    let text = body.map(str::trim).unwrap_or("");
    if let Some(extracted) = provider_error_message(text) {
        return extracted;
    }
    let lower_prefix = text.get(..16).unwrap_or(text).to_ascii_lowercase();
    if text.is_empty() || lower_prefix.starts_with("<!doctype") || lower_prefix.starts_with("<html")
    {
        let target = url::Url::parse(url)
            .map(|u| format!("{}{}", u.origin().ascii_serialization(), u.path()))
            .unwrap_or_else(|_| url.split(['?', '#']).next().unwrap_or(url).to_owned());
        return format!("{fallback} ({method} {target})");
    }
    match text.char_indices().nth(MAX_ERROR_BODY_CHARS) {
        Some((idx, _)) => format!("{fallback}: {}…", &text[..idx]),
        None => format!("{fallback}: {text}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct SlowTransport {
        delay: Duration,
    }

    impl Transport for SlowTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            let delay = self.delay;
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: Box::pin(futures_util::stream::empty()),
                })
            })
        }
    }

    #[tokio::test]
    async fn enforces_headers_timeout_and_middleware_order() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_mw = hits.clone();
        let mw = middleware_fn(move |mut req, next| {
            let hits_mw = hits_mw.clone();
            async move {
                hits_mw.fetch_add(1, Ordering::SeqCst);
                req.set_header("x-test", "1");
                next.run(req).await
            }
        });
        let exec = RequestExecutor::new(
            Arc::new(SlowTransport {
                delay: Duration::from_millis(200),
            }),
            vec![mw],
        );
        let timeouts = TimeoutConfig {
            headers: Some(crate::schema::options::Timeout::Duration(
                Duration::from_millis(20),
            )),
            ..TimeoutConfig::default()
        };
        let err = exec
            .execute(
                HttpRequest::new("POST", "https://example.test/v1"),
                timeouts,
                &[],
            )
            .await
            .unwrap_err();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(matches!(
            err.reason(),
            AiErrorReason::Timeout {
                scope: Some(TimeoutScope::Headers),
                ..
            }
        ));
        assert!(err.is_retryable());
    }

    #[tokio::test]
    async fn audit_duration_max_total_timeout_does_not_panic() {
        let exec = RequestExecutor::new(
            Arc::new(SlowTransport {
                delay: Duration::from_millis(1),
            }),
            vec![],
        );
        let timeouts = TimeoutConfig {
            total: Some(crate::schema::options::Timeout::Duration(Duration::MAX)),
            ..TimeoutConfig::default()
        };
        let resp = exec
            .execute(
                HttpRequest::new("GET", "https://example.test/v1"),
                timeouts,
                &[],
            )
            .await;
        assert!(resp.is_ok());
    }

    #[tokio::test]
    async fn duration_max_chunk_and_headers_timeout_do_not_panic() {
        struct PendingOnceTransport;
        impl Transport for PendingOnceTransport {
            fn send(
                &self,
                _request: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                Box::pin(async {
                    let body = futures_util::stream::unfold(0u8, |state| async move {
                        match state {
                            0 => {
                                tokio::task::yield_now().await;
                                Some((Ok(Bytes::from_static(b"ok")), 1))
                            }
                            _ => None,
                        }
                    });
                    Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: Box::pin(body),
                    })
                })
            }
        }

        let exec = RequestExecutor::new(Arc::new(PendingOnceTransport), vec![]);
        let timeouts = TimeoutConfig {
            headers: Some(crate::schema::options::Timeout::Duration(Duration::MAX)),
            chunk: Some(crate::schema::options::Timeout::Duration(Duration::MAX)),
            total: Some(crate::schema::options::Timeout::Duration(Duration::MAX)),
        };
        let resp = exec
            .execute(
                HttpRequest::new("GET", "https://example.test/v1"),
                timeouts,
                &[],
            )
            .await
            .unwrap();
        let body = resp.text().await.unwrap();
        assert_eq!(body, "ok");
    }

    #[tokio::test]
    async fn rejects_zero_timeouts_as_invalid_request() {
        use crate::schema::options::Timeout;

        let exec = RequestExecutor::new(
            Arc::new(SlowTransport {
                delay: Duration::from_secs(60),
            }),
            vec![],
        );
        let cases = [
            TimeoutConfig::total(Duration::ZERO),
            TimeoutConfig {
                headers: Some(Timeout::Duration(Duration::ZERO)),
                ..TimeoutConfig::default()
            },
            TimeoutConfig {
                chunk: Some(Timeout::Duration(Duration::ZERO)),
                ..TimeoutConfig::default()
            },
        ];
        for timeouts in cases {
            let err = exec
                .execute(
                    HttpRequest::new("POST", "https://example.test/v1"),
                    timeouts,
                    &[],
                )
                .await
                .unwrap_err();
            assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
        }
        assert!(TimeoutConfig::disabled().validate().is_ok());
    }
}
