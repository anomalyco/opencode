use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::schema::finish::{FinishDetails, PartialResponse};
use crate::schema::ids::ProviderId;

/// HTTP diagnostics captured for a provider response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpContext {
    /// Target URL of the request or resource.
    pub url: String,
    /// HTTP status code or job state.
    pub status: u16,
    /// Lowercase response header names.
    pub headers: BTreeMap<String, String>,
}

/// Parsed provider rate-limit headers (`x-ratelimit-*`, `anthropic-ratelimit-*`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpRateLimitDetails {
    /// Limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<BTreeMap<String, String>>,
    /// Remaining.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<BTreeMap<String, String>>,
    /// Reset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset: Option<BTreeMap<String, String>>,
}

/// Transport type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportType {
    /// HTTP variant.
    Http,
    /// WebSocket variant.
    Websocket,
}

/// Transport operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportOperation {
    /// Request variant.
    Request,
    /// Read variant.
    Read,
    /// Write variant.
    Write,
}

/// Timeout scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TimeoutScope {
    /// Headers variant.
    Headers,
    /// Chunk variant.
    Chunk,
    /// Total variant.
    Total,
    /// Poll variant.
    Poll,
}

/// Network phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkPhase {
    /// Prepare variant.
    Prepare,
    /// Queue variant.
    Queue,
    /// Connect variant.
    Connect,
    /// Send variant.
    Send,
    /// Receive variant.
    Receive,
    /// Decode variant.
    Decode,
    /// Complete variant.
    Complete,
    /// Fallback variant.
    Fallback,
    /// Close variant.
    Close,
}

/// Network delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkDelivery {
    /// Not sent variant.
    NotSent,
    /// Rejected variant.
    Rejected,
    /// Ambiguous variant.
    Ambiguous,
    /// Accepted variant.
    Accepted,
}

/// Network recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkRecovery {
    /// Retry connect variant.
    RetryConnect,
    /// Retry full variant.
    RetryFull,
    /// Rotate and retry full variant.
    RotateAndRetryFull,
    /// Fallback HTTP variant.
    FallbackHttp,
    /// Fail variant.
    Fail,
}

/// Provider problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderProblem {
    /// Internal variant.
    Internal,
    /// Incomplete stream variant.
    IncompleteStream,
    /// Unknown variant.
    Unknown,
}

/// Job incomplete state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobIncompleteState {
    /// Running variant.
    Running,
    /// Cancelled variant.
    Cancelled,
    /// Expired variant.
    Expired,
}

/// Tagged failure reason for [`AiError`].
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum AiErrorReason {
    /// Throttled; send again later, after `retry_after_ms` when supplied.
    #[error("{message}")]
    RateLimit {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
        /// Suggested retry delay in milliseconds, when supplied by the provider.
        retry_after_ms: Option<u64>,
        /// Parsed rate-limit headers from the HTTP response, when available.
        rate_limit: Option<HttpRateLimitDetails>,
    },
    /// Out of credits or plan limits; waiting rarely helps.
    #[error("{message}")]
    QuotaExceeded {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
        /// Suggested retry delay in milliseconds, when supplied by the provider.
        retry_after_ms: Option<u64>,
    },
    /// The request exceeds the model's context window.
    #[error("{message}")]
    ContextOverflow {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
    },
    /// The request body exceeds the provider's byte size limit.
    #[error("{message}")]
    PayloadTooLarge {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
    },
    /// The request carries more images, PDFs, audio, or video attachments than allowed.
    #[error("{message}")]
    MediaLimit {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
    },
    /// The provider rejected replayed reasoning state such as a thinking signature.
    #[error("{message}")]
    InvalidReasoning {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
    },
    /// The request was rejected as sent (unknown model, bad parameter, or pre-send validation).
    #[error("{message}")]
    InvalidRequest {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
        /// Offending request parameter name, when reported by the provider.
        parameter: Option<String>,
    },
    /// Missing, invalid, or unauthorized credentials.
    #[error("{message}")]
    Authentication {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
    },
    /// Blocked by the provider's content policy.
    #[error("{message}")]
    ContentFilter {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
    },
    /// Provider-side failure (`internal`, `incomplete-stream`, or unrecognized `unknown`).
    #[error("{message}")]
    Provider {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
        /// Sub-classification of the provider-side failure.
        problem: ProviderProblem,
        /// Suggested retry delay in milliseconds, when supplied by the provider.
        retry_after_ms: Option<u64>,
    },
    /// The provider returned output that could not be decoded.
    #[error("{message}")]
    InvalidOutput {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
        /// Route or protocol identifier where the failure occurred.
        route: Option<String>,
    },
    /// A request, chunk, header, or job poll deadline elapsed.
    #[error("{message}")]
    Timeout {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Timeout phase that elapsed (`headers`, `chunk`, `total`, or `poll`).
        scope: Option<TimeoutScope>,
        /// Configured timeout duration in milliseconds, when known.
        timeout_ms: Option<u64>,
        /// Operation or transport action being performed.
        operation: Option<TransportOperation>,
        /// Target URL of the request or resource.
        url: Option<String>,
    },
    /// A transport connection failed.
    #[error("{message}")]
    Network {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Provider or transport error code, when reported.
        code: Option<String>,
        /// Underlying network transport kind.
        transport: TransportType,
        /// Operation or transport action being performed.
        operation: TransportOperation,
        /// Target URL of the request or resource.
        url: Option<String>,
        /// Network lifecycle phase where the failure occurred.
        phase: Option<NetworkPhase>,
        /// Whether the request payload may have been delivered to the server.
        delivery: Option<NetworkDelivery>,
        /// Whether retrying the operation is considered safe.
        recovery: Option<NetworkRecovery>,
    },
    /// Caller requested an operation the selected route does not support.
    #[error("{message}")]
    Unsupported {
        /// Human-readable message.
        message: String,
        /// Operation or transport action being performed.
        operation: String,
        /// Canonical provider identifier.
        provider: Option<ProviderId>,
        /// Route or protocol identifier where the failure occurred.
        route: Option<String>,
    },
    /// Missing, conflicting, or unsupported provider configuration.
    #[error("{message}")]
    ProviderConfiguration {
        /// Human-readable message.
        message: String,
        /// Canonical provider identifier.
        provider: ProviderId,
    },
    /// A single-value call (`ai::text`, `ai::object`) finished with a reason other than `stop`.
    #[error("{message}")]
    Incomplete {
        /// Human-readable message.
        message: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
        /// Finish reason and provider-reported stop details.
        finish: FinishDetails,
    },
    /// A queued media job was still running, cancelled, or expired when `result()` was called.
    #[error("{message}")]
    JobIncomplete {
        /// Human-readable message.
        message: String,
        /// Current non-completed job state.
        state: JobIncompleteState,
        /// Provider-assigned asynchronous job identifier.
        job_id: String,
        /// Raw response or request body payload, when available.
        body: Option<String>,
        /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
        http: Option<HttpContext>,
    },
}

fn retry_hint(http: Option<&HttpContext>) -> Option<bool> {
    let http = http?;
    if http.status < 400 {
        return None;
    }
    match http.headers.get("x-should-retry").map(String::as_str) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

impl AiErrorReason {
    /// Return message.
    pub fn message(&self) -> &str {
        match self {
            Self::RateLimit { message, .. }
            | Self::QuotaExceeded { message, .. }
            | Self::ContextOverflow { message, .. }
            | Self::PayloadTooLarge { message, .. }
            | Self::MediaLimit { message, .. }
            | Self::InvalidReasoning { message, .. }
            | Self::InvalidRequest { message, .. }
            | Self::Authentication { message, .. }
            | Self::ContentFilter { message, .. }
            | Self::Provider { message, .. }
            | Self::InvalidOutput { message, .. }
            | Self::Timeout { message, .. }
            | Self::Network { message, .. }
            | Self::Unsupported { message, .. }
            | Self::ProviderConfiguration { message, .. }
            | Self::Incomplete { message, .. }
            | Self::JobIncomplete { message, .. } => message,
        }
    }

    /// Return HTTP.
    pub fn http(&self) -> Option<&HttpContext> {
        match self {
            Self::RateLimit { http, .. }
            | Self::QuotaExceeded { http, .. }
            | Self::ContextOverflow { http, .. }
            | Self::PayloadTooLarge { http, .. }
            | Self::MediaLimit { http, .. }
            | Self::InvalidReasoning { http, .. }
            | Self::InvalidRequest { http, .. }
            | Self::Authentication { http, .. }
            | Self::ContentFilter { http, .. }
            | Self::Provider { http, .. }
            | Self::InvalidOutput { http, .. }
            | Self::Timeout { http, .. }
            | Self::Network { http, .. }
            | Self::Incomplete { http, .. }
            | Self::JobIncomplete { http, .. } => http.as_ref(),
            Self::Unsupported { .. } | Self::ProviderConfiguration { .. } => None,
        }
    }

    /// Return body.
    pub fn body(&self) -> Option<&str> {
        match self {
            Self::RateLimit { body, .. }
            | Self::QuotaExceeded { body, .. }
            | Self::ContextOverflow { body, .. }
            | Self::PayloadTooLarge { body, .. }
            | Self::MediaLimit { body, .. }
            | Self::InvalidReasoning { body, .. }
            | Self::InvalidRequest { body, .. }
            | Self::Authentication { body, .. }
            | Self::ContentFilter { body, .. }
            | Self::Provider { body, .. }
            | Self::InvalidOutput { body, .. }
            | Self::Timeout { body, .. }
            | Self::Network { body, .. }
            | Self::Incomplete { body, .. }
            | Self::JobIncomplete { body, .. } => body.as_deref(),
            Self::Unsupported { .. } | Self::ProviderConfiguration { .. } => None,
        }
    }

    /// Return code.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::RateLimit { code, .. }
            | Self::QuotaExceeded { code, .. }
            | Self::ContextOverflow { code, .. }
            | Self::PayloadTooLarge { code, .. }
            | Self::MediaLimit { code, .. }
            | Self::InvalidReasoning { code, .. }
            | Self::InvalidRequest { code, .. }
            | Self::Authentication { code, .. }
            | Self::ContentFilter { code, .. }
            | Self::Provider { code, .. }
            | Self::InvalidOutput { code, .. }
            | Self::Network { code, .. } => code.as_deref(),
            Self::Timeout { .. }
            | Self::Unsupported { .. }
            | Self::ProviderConfiguration { .. }
            | Self::Incomplete { .. }
            | Self::JobIncomplete { .. } => None,
        }
    }

    /// Return retry after milliseconds.
    pub fn retry_after_ms(&self) -> Option<u64> {
        match self {
            Self::RateLimit { retry_after_ms, .. }
            | Self::QuotaExceeded { retry_after_ms, .. }
            | Self::Provider { retry_after_ms, .. } => *retry_after_ms,
            _ => None,
        }
    }

    /// Whether a failed call may succeed when retried.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::QuotaExceeded { body, http, .. } => {
                if body
                    .as_deref()
                    .is_some_and(|b| b.contains("FreeLimitGoActiveError"))
                {
                    return false;
                }
                retry_hint(http.as_ref()).unwrap_or(false)
            }
            Self::RateLimit { http, .. } | Self::Provider { http, .. } => {
                retry_hint(http.as_ref()).unwrap_or(true)
            }
            Self::Timeout { http, scope, .. } => {
                retry_hint(http.as_ref()).unwrap_or(*scope != Some(TimeoutScope::Poll))
            }
            Self::Network {
                http,
                delivery,
                operation,
                ..
            } => retry_hint(http.as_ref()).unwrap_or_else(|| {
                *delivery != Some(NetworkDelivery::Rejected)
                    && (*delivery != Some(NetworkDelivery::Accepted)
                        || *operation == TransportOperation::Read)
            }),
            Self::ProviderConfiguration { .. } => false,
            _ => retry_hint(self.http()).unwrap_or(false),
        }
    }
}

struct AiErrorInner {
    reason: AiErrorReason,
    partial: Option<PartialResponse>,
    source: Option<Box<dyn StdError + Send + Sync + 'static>>,
}

/// The single error type returned by every operation in `opencode-ai`.
///
/// Boxed internally so `Result<T, AiError>` stays pointer-sized on the stack.
pub struct AiError(Box<AiErrorInner>);

impl AiError {
    /// Create a new `AiError`.
    pub fn new(reason: AiErrorReason) -> Self {
        Self(Box::new(AiErrorInner {
            reason,
            partial: None,
            source: None,
        }))
    }

    /// Return a copy with updated partial.
    pub fn with_partial(mut self, partial: Option<PartialResponse>) -> Self {
        if partial.is_some() {
            self.0.partial = partial;
        }
        self
    }

    /// Return a copy with updated source.
    pub fn with_source(mut self, source: impl StdError + Send + Sync + 'static) -> Self {
        self.0.source = Some(Box::new(source));
        self
    }

    /// Attach HTTP response context to this error if it does not already carry one.
    #[cfg_attr(not(feature = "image"), allow(dead_code))]
    pub(crate) fn with_http_context(mut self, context: HttpContext) -> Self {
        match &mut self.0.reason {
            AiErrorReason::RateLimit { http, .. }
            | AiErrorReason::QuotaExceeded { http, .. }
            | AiErrorReason::ContextOverflow { http, .. }
            | AiErrorReason::PayloadTooLarge { http, .. }
            | AiErrorReason::MediaLimit { http, .. }
            | AiErrorReason::InvalidReasoning { http, .. }
            | AiErrorReason::InvalidRequest { http, .. }
            | AiErrorReason::Authentication { http, .. }
            | AiErrorReason::ContentFilter { http, .. }
            | AiErrorReason::Provider { http, .. }
            | AiErrorReason::InvalidOutput { http, .. }
            | AiErrorReason::Timeout { http, .. }
            | AiErrorReason::Network { http, .. }
            | AiErrorReason::JobIncomplete { http, .. } => {
                if http.is_none() {
                    *http = Some(context);
                }
            }
            AiErrorReason::Unsupported { .. }
            | AiErrorReason::ProviderConfiguration { .. }
            | AiErrorReason::Incomplete { .. } => {}
        }
        self
    }

    /// Structured failure reason.
    pub fn reason(&self) -> &AiErrorReason {
        &self.0.reason
    }

    /// Consume this error and return its structured [`AiErrorReason`].
    pub fn into_reason(self) -> AiErrorReason {
        self.0.reason
    }

    /// Answer text that arrived before the call failed, when any.
    pub fn partial(&self) -> Option<&PartialResponse> {
        self.0.partial.as_ref()
    }

    /// Invalid request.
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(AiErrorReason::InvalidRequest {
            message: message.into(),
            body: None,
            http: None,
            code: None,
            parameter: None,
        })
    }

    /// Invalid output.
    pub fn invalid_output(
        route: impl Into<String>,
        message: impl Into<String>,
        body: Option<String>,
    ) -> Self {
        let code = crate::classify::reported_code(body.as_deref(), None);
        Self::new(AiErrorReason::InvalidOutput {
            message: message.into(),
            body,
            http: None,
            code,
            route: Some(route.into()),
        })
    }

    /// Unsupported.
    pub fn unsupported(operation: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(AiErrorReason::Unsupported {
            message: message.into(),
            operation: operation.into(),
            provider: None,
            route: None,
        })
    }

    #[cfg(any(feature = "speech", feature = "transcription"))]
    pub(crate) fn unsupported_for(
        operation: impl Into<String>,
        provider: impl Into<ProviderId>,
        route: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::new(AiErrorReason::Unsupported {
            message: message.into(),
            operation: operation.into(),
            provider: Some(provider.into()),
            route: Some(route.into()),
        })
    }

    #[cfg(any(feature = "speech", feature = "transcription"))]
    pub(crate) fn incomplete_stream(message: impl Into<String>) -> Self {
        Self::new(AiErrorReason::Provider {
            message: message.into(),
            body: None,
            http: None,
            code: None,
            problem: ProviderProblem::IncompleteStream,
            retry_after_ms: None,
        })
    }

    /// Attach an [`HttpContext`] to this error's reason if it has an `http` slot that is currently `None`.
    #[cfg(any(feature = "speech", feature = "transcription"))]
    pub(crate) fn with_http_if_missing(mut self, context: HttpContext) -> Self {
        let slot = match &mut self.0.reason {
            AiErrorReason::RateLimit { http, .. }
            | AiErrorReason::QuotaExceeded { http, .. }
            | AiErrorReason::ContextOverflow { http, .. }
            | AiErrorReason::PayloadTooLarge { http, .. }
            | AiErrorReason::MediaLimit { http, .. }
            | AiErrorReason::InvalidReasoning { http, .. }
            | AiErrorReason::InvalidRequest { http, .. }
            | AiErrorReason::Authentication { http, .. }
            | AiErrorReason::ContentFilter { http, .. }
            | AiErrorReason::Provider { http, .. }
            | AiErrorReason::InvalidOutput { http, .. }
            | AiErrorReason::Timeout { http, .. }
            | AiErrorReason::Network { http, .. }
            | AiErrorReason::Incomplete { http, .. }
            | AiErrorReason::JobIncomplete { http, .. } => Some(http),
            AiErrorReason::Unsupported { .. } | AiErrorReason::ProviderConfiguration { .. } => None,
        };
        if let Some(http) = slot
            && http.is_none()
        {
            *http = Some(context);
        }
        self
    }

    /// Return message.
    pub fn message(&self) -> &str {
        self.0.reason.message()
    }

    /// HTTP status of the failed response, when the failure came from one.
    pub fn status(&self) -> Option<u16> {
        self.0.reason.http().map(|h| h.status)
    }

    /// The provider's error code or the transport's error code.
    pub fn code(&self) -> Option<&str> {
        self.0.reason.code()
    }

    /// Delay the provider requested before retrying, in milliseconds.
    pub fn retry_after_ms(&self) -> Option<u64> {
        self.0.reason.retry_after_ms()
    }

    /// Whether retrying this call may succeed.
    pub fn is_retryable(&self) -> bool {
        self.0.reason.is_retryable()
    }

    /// Whether the failure is a context-window overflow.
    pub fn is_context_overflow(&self) -> bool {
        matches!(self.0.reason, AiErrorReason::ContextOverflow { .. })
    }
}

impl fmt::Debug for AiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiError")
            .field("reason", &self.0.reason)
            .field("partial", &self.0.partial)
            .field("source", &self.0.source)
            .finish()
    }
}

impl fmt::Display for AiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.reason)
    }
}

impl StdError for AiError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.0
            .source
            .as_deref()
            .map(|err| err as &(dyn StdError + 'static))
    }
}

impl From<AiErrorReason> for AiError {
    fn from(reason: AiErrorReason) -> Self {
        Self::new(reason)
    }
}

/// Convenience result alias for `opencode-ai`.
pub type Result<T> = std::result::Result<T, AiError>;
