use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::schema::finish::{FinishDetails, PartialResponse};
use crate::schema::ids::ProviderId;

/// HTTP diagnostics captured for a provider response.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HttpContext {
    /// Target URL of the request or resource.
    pub url: String,
    /// HTTP status code or job state.
    pub status: u16,
    /// Lowercase response header names.
    pub headers: BTreeMap<String, String>,
}

impl HttpContext {
    /// Create a new `HttpContext`.
    pub fn new(url: impl Into<String>, status: u16, headers: BTreeMap<String, String>) -> Self {
        Self {
            url: url.into(),
            status,
            headers,
        }
    }
}

impl fmt::Debug for HttpContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpContext")
            .field("url", &crate::secret::RedactedUrl(&self.url))
            .field("status", &self.status)
            .field("headers", &crate::secret::RedactedHeaders(&self.headers))
            .finish()
    }
}

/// Parsed provider rate-limit headers (`x-ratelimit-*`, `anthropic-ratelimit-*`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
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
#[non_exhaustive]
pub enum TransportType {
    /// HTTP variant.
    Http,
    /// WebSocket variant.
    Websocket,
}

/// Transport operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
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
#[non_exhaustive]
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
#[non_exhaustive]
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
#[non_exhaustive]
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
#[non_exhaustive]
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
#[non_exhaustive]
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
#[non_exhaustive]
pub enum JobIncompleteState {
    /// Running variant.
    Running,
    /// Cancelled variant.
    Cancelled,
    /// Expired variant.
    Expired,
}

/// Minimal tagged failure reason for [`AiError`].
///
/// Shared diagnostics (`message`, `http`, `body`, `code`, `partial`) live once on [`AiError`]
/// rather than being repeated on every variant.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum AiErrorReason {
    /// Throttled; send again later, after `retry_after` when supplied.
    RateLimit {
        /// Suggested retry delay parsed from provider headers.
        retry_after: Option<Duration>,
        /// Parsed rate-limit window details.
        rate_limit: Option<HttpRateLimitDetails>,
    },
    /// Out of credits or plan limits; waiting rarely helps.
    QuotaExceeded {
        /// Suggested retry delay, when supplied.
        retry_after: Option<Duration>,
    },
    /// The request exceeds the model's context window.
    ContextOverflow,
    /// The request body exceeds the provider's byte size limit.
    PayloadTooLarge,
    /// The request carries more images, PDFs, audio, or video attachments than allowed.
    MediaLimit,
    /// The provider rejected replayed reasoning state such as a thinking signature.
    InvalidReasoning,
    /// The request was rejected as sent (unknown model, bad parameter, or pre-send validation).
    InvalidRequest {
        /// Offending parameter name, when reported.
        parameter: Option<String>,
    },
    /// Missing, invalid, or unauthorized credentials.
    Authentication,
    /// Blocked by the provider's content policy.
    ContentFilter,
    /// Provider-side failure (`internal`, `incomplete-stream`, or unrecognized `unknown`).
    Provider {
        /// Specific provider failure category.
        problem: ProviderProblem,
        /// Suggested retry delay, when supplied.
        retry_after: Option<Duration>,
    },
    /// The provider returned output that could not be decoded.
    InvalidOutput {
        /// Protocol route identifier where decoding failed.
        route: Option<String>,
    },
    /// A request, chunk, header, or job poll deadline elapsed.
    Timeout {
        /// Timeout phase that elapsed.
        scope: Option<TimeoutScope>,
        /// Configured deadline that elapsed.
        timeout: Option<Duration>,
        /// Operation or transport action being performed.
        operation: Option<TransportOperation>,
        /// Target URL of the request or resource.
        url: Option<String>,
    },
    /// A transport connection failed.
    Network {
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
    Unsupported {
        /// Operation or transport action being performed.
        operation: String,
        /// Canonical provider identifier.
        provider: Option<ProviderId>,
        /// Route or protocol identifier where the failure occurred.
        route: Option<String>,
    },
    /// Missing, conflicting, or unsupported provider configuration.
    ProviderConfiguration {
        /// Provider identifier that failed configuration.
        provider: ProviderId,
    },
    /// A single-value call (`ai::text`, `EventStream::collect_text`) finished with a reason other
    /// than `stop`.
    Incomplete {
        /// Terminal finish details reported by the model.
        finish: FinishDetails,
    },
    /// A queued media job was still running, cancelled, or expired when `result()` was called.
    JobIncomplete {
        /// Current non-completed job state.
        state: JobIncompleteState,
        /// Provider-assigned asynchronous job identifier.
        job_id: String,
    },
}

// A certificate failure is permanent until the trust store changes, so another attempt cannot fix it.
static CERTIFICATE_FAILURE: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(
    || {
        regex::Regex::new(
            r"(?i)(?:ERR_CERT_|ERR_TLS_CERT_|DEPTH_ZERO_SELF_SIGNED_CERT|SELF_SIGNED_CERT_IN_CHAIN|UNABLE_TO_VERIFY_LEAF_SIGNATURE|UNABLE_TO_GET_ISSUER_CERT|CERT_HAS_EXPIRED|CERT_NOT_YET_VALID|CERT_SIGNATURE_FAILURE|CERT_REVOKED|HOSTNAME_MISMATCH|UNKNOWN_CA|certificate verify failed|self[ -]signed certificate)",
        )
        .ok()
    },
);

fn is_certificate_failure(code: Option<&str>, message: &str) -> bool {
    let Some(re) = CERTIFICATE_FAILURE.as_ref() else {
        return false;
    };
    code.is_some_and(|c| re.is_match(c)) || re.is_match(message)
}

pub(crate) fn retry_hint(http: Option<&HttpContext>) -> Option<bool> {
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
    /// Delay the provider requested before retrying, when present on this variant.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::RateLimit { retry_after, .. }
            | Self::QuotaExceeded { retry_after }
            | Self::Provider { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

struct AiErrorInner {
    reason: AiErrorReason,
    message: String,
    body: Option<String>,
    http: Option<HttpContext>,
    code: Option<String>,
    partial: Option<PartialResponse>,
    source: Option<Box<dyn StdError + Send + Sync + 'static>>,
}

/// The single error type returned by every operation in `opencode-ai`.
///
/// Boxed internally so `Result<T, AiError>` stays pointer-sized on the stack.
pub struct AiError(Box<AiErrorInner>);

impl AiError {
    /// Construct a new [`AiError`] from a reason and message.
    pub fn new(reason: AiErrorReason, message: impl Into<String>) -> Self {
        Self(Box::new(AiErrorInner {
            reason,
            message: message.into(),
            body: None,
            http: None,
            code: None,
            partial: None,
            source: None,
        }))
    }

    /// Attach HTTP response diagnostics.
    pub fn with_http(mut self, http: Option<HttpContext>) -> Self {
        if http.is_some() {
            self.0.http = http;
        }
        self
    }

    /// Attach the raw provider response body.
    pub fn with_body(mut self, body: Option<String>) -> Self {
        if body.is_some() {
            self.0.body = body;
        }
        self
    }

    /// Attach the provider or transport error code.
    pub fn with_code(mut self, code: Option<String>) -> Self {
        if code.is_some() {
            self.0.code = code;
        }
        self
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

    /// Attach HTTP response context to this error if it does not already carry one,
    /// and backfill a missing provider-reported `code` from `body` or `http`.
    pub(crate) fn with_http_context(mut self, context: HttpContext) -> Self {
        if self.0.http.is_none()
            && !matches!(self.0.reason, AiErrorReason::ProviderConfiguration { .. })
        {
            self.0.http = Some(context);
        }
        if self.0.code.is_none()
            && !matches!(
                self.0.reason,
                AiErrorReason::Timeout { .. }
                    | AiErrorReason::Network { .. }
                    | AiErrorReason::Unsupported { .. }
                    | AiErrorReason::ProviderConfiguration { .. }
                    | AiErrorReason::Incomplete { .. }
                    | AiErrorReason::JobIncomplete { .. }
            )
        {
            self.0.code =
                crate::classify::reported_code(self.0.body.as_deref(), self.0.http.as_ref());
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

    /// Human-readable error message.
    pub fn message(&self) -> &str {
        &self.0.message
    }

    /// HTTP diagnostics for the failed response, when the failure came from an HTTP response.
    pub fn http(&self) -> Option<&HttpContext> {
        self.0.http.as_ref()
    }

    /// Raw provider error response body, when captured.
    pub fn body(&self) -> Option<&str> {
        self.0.body.as_deref()
    }

    /// HTTP status of the failed response, when the failure came from one.
    pub fn status(&self) -> Option<u16> {
        self.0.http.as_ref().map(|h| h.status)
    }

    /// The provider's error code or the transport's error code.
    pub fn code(&self) -> Option<&str> {
        self.0.code.as_deref()
    }

    /// Answer text that arrived before the call failed, when any.
    pub fn partial(&self) -> Option<&PartialResponse> {
        self.0.partial.as_ref()
    }

    /// Delay the provider requested before retrying, when supplied.
    pub fn retry_after(&self) -> Option<Duration> {
        self.0.reason.retry_after()
    }

    /// Whether retrying this call may succeed.
    pub fn is_retryable(&self) -> bool {
        let http = self.0.http.as_ref();
        match &self.0.reason {
            AiErrorReason::QuotaExceeded { .. } => {
                if self
                    .0
                    .body
                    .as_deref()
                    .is_some_and(|b| b.contains("FreeLimitGoActiveError"))
                {
                    return false;
                }
                retry_hint(http).unwrap_or(false)
            }
            AiErrorReason::RateLimit { .. } | AiErrorReason::Provider { .. } => {
                retry_hint(http).unwrap_or(true)
            }
            AiErrorReason::Timeout { scope, .. } => {
                retry_hint(http).unwrap_or(*scope != Some(TimeoutScope::Poll))
            }
            AiErrorReason::Network {
                delivery,
                operation,
                ..
            } => {
                if is_certificate_failure(self.0.code.as_deref(), &self.0.message) {
                    return false;
                }
                retry_hint(http).unwrap_or_else(|| {
                    *delivery != Some(NetworkDelivery::Rejected)
                        && (*delivery != Some(NetworkDelivery::Accepted)
                            || *operation == TransportOperation::Read)
                })
            }
            AiErrorReason::ProviderConfiguration { .. } => false,
            _ => retry_hint(http).unwrap_or(false),
        }
    }

    /// Whether the failure is a context-window overflow.
    pub fn is_context_overflow(&self) -> bool {
        matches!(self.0.reason, AiErrorReason::ContextOverflow)
    }

    /// Whether the failure is a rate-limit throttle.
    pub fn is_rate_limit(&self) -> bool {
        matches!(self.0.reason, AiErrorReason::RateLimit { .. })
    }

    /// Whether the failure is an authentication / authorization failure.
    pub fn is_auth(&self) -> bool {
        matches!(self.0.reason, AiErrorReason::Authentication)
    }

    /// Whether the failure is a request, chunk, header, or poll timeout.
    pub fn is_timeout(&self) -> bool {
        matches!(self.0.reason, AiErrorReason::Timeout { .. })
    }

    /// Invalid request.
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(AiErrorReason::InvalidRequest { parameter: None }, message)
    }

    /// Invalid output.
    pub fn invalid_output(
        route: impl Into<String>,
        message: impl Into<String>,
        body: Option<String>,
    ) -> Self {
        let code = crate::classify::reported_code(body.as_deref(), None);
        Self::new(
            AiErrorReason::InvalidOutput {
                route: Some(route.into()),
            },
            message,
        )
        .with_body(body)
        .with_code(code)
    }

    /// Unsupported.
    pub fn unsupported(operation: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(
            AiErrorReason::Unsupported {
                operation: operation.into(),
                provider: None,
                route: None,
            },
            message,
        )
    }

    #[cfg(any(feature = "speech", feature = "transcription"))]
    pub(crate) fn unsupported_for(
        operation: impl Into<String>,
        provider: impl Into<ProviderId>,
        route: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::new(
            AiErrorReason::Unsupported {
                operation: operation.into(),
                provider: Some(provider.into()),
                route: Some(route.into()),
            },
            message,
        )
    }

    pub(crate) fn incomplete_stream(message: impl Into<String>) -> Self {
        Self::new(
            AiErrorReason::Provider {
                problem: ProviderProblem::IncompleteStream,
                retry_after: None,
            },
            message,
        )
    }
}

impl fmt::Debug for AiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiError")
            .field("reason", &self.0.reason)
            .field("message", &self.0.message)
            .field("http", &self.0.http)
            .field("code", &self.0.code)
            .field("body", &self.0.body)
            .field("partial", &self.0.partial)
            .field("source", &self.0.source)
            .finish()
    }
}

impl fmt::Display for AiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.message)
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

/// Convenience result alias for `opencode-ai`.
pub type Result<T> = std::result::Result<T, AiError>;

#[cfg(test)]
mod tests {
    use super::*;

    fn http_with_aws_code(code: &str) -> HttpContext {
        let mut headers = BTreeMap::new();
        headers.insert("x-amzn-errortype".to_owned(), code.to_owned());
        HttpContext {
            url: "https://example.invalid".to_owned(),
            status: 400,
            headers,
        }
    }

    #[test]
    fn with_http_context_backfills_provider_code_and_attaches_to_unsupported() {
        let ctx = http_with_aws_code("ValidationException");

        let provider_err = AiError::new(
            AiErrorReason::Provider {
                problem: ProviderProblem::Internal,
                retry_after: None,
            },
            "boom",
        )
        .with_http_context(ctx.clone());
        assert_eq!(provider_err.code(), Some("ValidationException"));
        assert_eq!(provider_err.status(), Some(400));

        let body_err = AiError::invalid_request("bad")
            .with_body(Some(r#"{"error":{"code":"model_not_found"}}"#.to_owned()))
            .with_http_context(ctx.clone());
        assert_eq!(body_err.code(), Some("model_not_found"));

        let preserved = AiError::invalid_request("bad")
            .with_code(Some("existing".to_owned()))
            .with_http_context(ctx.clone());
        assert_eq!(preserved.code(), Some("existing"));

        let net_err = AiError::new(
            AiErrorReason::Network {
                transport: TransportType::Http,
                operation: TransportOperation::Read,
                url: None,
                phase: None,
                delivery: None,
                recovery: None,
            },
            "reset",
        )
        .with_http_context(ctx.clone());
        assert_eq!(net_err.status(), Some(400));
        assert_eq!(net_err.code(), None);

        let timeout_err = AiError::new(
            AiErrorReason::Timeout {
                scope: None,
                timeout: None,
                operation: None,
                url: None,
            },
            "slow",
        )
        .with_http_context(ctx.clone());
        assert_eq!(timeout_err.status(), Some(400));
        assert_eq!(timeout_err.code(), None);

        let unsupported = AiError::new(
            AiErrorReason::Unsupported {
                operation: "compact".to_owned(),
                provider: None,
                route: None,
            },
            "nope",
        )
        .with_http_context(ctx.clone());
        assert_eq!(unsupported.status(), Some(400));
        assert_eq!(unsupported.code(), None);

        let cfg_err = AiError::new(
            AiErrorReason::ProviderConfiguration {
                provider: "azure".into(),
            },
            "missing",
        )
        .with_http_context(ctx);
        assert_eq!(cfg_err.http(), None);
        assert_eq!(cfg_err.code(), None);
    }
}
