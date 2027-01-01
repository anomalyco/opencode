use serde::{Deserialize, Serialize};

/// Normalized reason why a model call stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum FinishReason {
    /// Stop variant.
    Stop,
    /// Length variant.
    Length,
    /// Tool calls variant.
    ToolCalls,
    /// Content filter variant.
    ContentFilter,
    /// Error variant.
    Error,
    /// Unknown variant.
    Unknown,
}

/// Why a model call stopped: normalized `reason`, optional human-readable `detail`,
/// and the provider's untouched `raw` finish reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FinishDetails {
    /// Normalized reason code.
    pub reason: FinishReason,
    /// Optional human-readable detail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Raw provider string or payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

impl FinishDetails {
    /// Create a new `FinishDetails`.
    pub fn new(reason: FinishReason) -> Self {
        Self {
            reason,
            detail: None,
            raw: None,
        }
    }

    /// Return a copy with updated raw.
    pub fn with_raw(mut self, raw: impl Into<String>) -> Self {
        self.raw = Some(raw.into());
        self
    }

    /// Return a copy with updated detail.
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

/// What arrived before a call failed, attached to [`crate::AiError::partial`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PartialResponse {
    /// Text content.
    pub text: String,
}

impl PartialResponse {
    /// Create a new `PartialResponse`.
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into() }
    }
}
