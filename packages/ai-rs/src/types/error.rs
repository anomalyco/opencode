use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use super::TextResponse;

/// A failed model call: why it failed, and the output that arrived before it did.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[error("{}", .reason.message())]
pub struct AiError {
    pub reason: ErrorReason,
    /// The response that arrived before the failure; an unfinished one reports `FinishReason::Error`.
    pub partial: Option<Box<TextResponse>>,
}

impl From<ErrorReason> for AiError {
    fn from(reason: ErrorReason) -> Self {
        Self { reason, partial: None }
    }
}

/// Why a call failed, tagged by `_tag`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag", rename_all_fields = "camelCase")]
pub enum ErrorReason {
    InvalidRequest {
        #[serde(flatten)]
        info: ErrorInfo,
        #[serde(skip_serializing_if = "Option::is_none")]
        parameter: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        classification: Option<FailureClassification>,
    },
    /// An operation the selected API doesn't implement, detected before any network IO.
    UnsupportedOperation {
        #[serde(flatten)]
        info: ErrorInfo,
        operation: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        route: Option<String>,
    },
    Authentication {
        #[serde(flatten)]
        info: ErrorInfo,
    },
    RateLimit {
        #[serde(flatten)]
        info: ErrorInfo,
        #[serde(skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        rate_limit: Option<RateLimitDetails>,
    },
    QuotaExceeded {
        #[serde(flatten)]
        info: ErrorInfo,
        #[serde(skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<u64>,
    },
    ContentPolicy {
        #[serde(flatten)]
        info: ErrorInfo,
    },
    ProviderInternal {
        #[serde(flatten)]
        info: ErrorInfo,
        #[serde(skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<u64>,
    },
    Transport {
        #[serde(flatten)]
        info: ErrorInfo,
        transport: TransportKind,
        operation: TransportOperation,
        /// The system error code, such as `ECONNRESET`.
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        phase: Option<TransportPhase>,
        #[serde(skip_serializing_if = "Option::is_none")]
        delivery: Option<TransportDelivery>,
        #[serde(skip_serializing_if = "Option::is_none")]
        recovery: Option<TransportRecovery>,
    },
    InvalidProviderOutput {
        #[serde(flatten)]
        info: ErrorInfo,
        #[serde(skip_serializing_if = "Option::is_none")]
        classification: Option<OutputClassification>,
        #[serde(skip_serializing_if = "Option::is_none")]
        route: Option<String>,
    },
    UnknownProvider {
        #[serde(flatten)]
        info: ErrorInfo,
    },
    /// A caller-supplied deadline elapsed.
    Timeout {
        #[serde(flatten)]
        info: ErrorInfo,
        #[serde(skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
}

impl ErrorReason {
    /// The fields every reason has.
    pub fn info(&self) -> &ErrorInfo {
        match self {
            Self::InvalidRequest { info, .. }
            | Self::UnsupportedOperation { info, .. }
            | Self::Authentication { info }
            | Self::RateLimit { info, .. }
            | Self::QuotaExceeded { info, .. }
            | Self::ContentPolicy { info }
            | Self::ProviderInternal { info, .. }
            | Self::Transport { info, .. }
            | Self::InvalidProviderOutput { info, .. }
            | Self::UnknownProvider { info }
            | Self::Timeout { info, .. } => info,
        }
    }

    pub fn message(&self) -> &str {
        &self.info().message
    }
}

/// The fields every [`ErrorReason`] has.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ErrorInfo {
    pub message: String,
    /// The complete original response body or triggering event, before decoding narrowed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpContext>,
}

impl ErrorInfo {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), body: None, http: None }
    }
}

/// The HTTP response a failure came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpContext {
    pub url: String,
    pub status: u16,
    pub headers: IndexMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset: Option<IndexMap<String, String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureClassification {
    ContextOverflow,
    PayloadTooLarge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputClassification {
    /// The stream ended without its terminal event.
    IncompleteStream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportKind {
    Http,
    Websocket,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportOperation {
    Request,
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportPhase {
    Prepare,
    Queue,
    Connect,
    Send,
    Receive,
    Decode,
    Complete,
    Fallback,
    Close,
}

/// Whether the provider got the request when the transport failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportDelivery {
    NotSent,
    Rejected,
    Ambiguous,
    Accepted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportRecovery {
    RetryConnect,
    RetryFull,
    RotateAndRetryFull,
    FallbackHttp,
    Fail,
}
