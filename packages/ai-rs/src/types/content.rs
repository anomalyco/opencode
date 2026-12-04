use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ProviderMetadata;

/// A prompt-cache breakpoint after this part.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheHint {
    #[serde(rename = "type")]
    pub kind: CacheKind,
    /// Lifetime in models.dev's duration format, such as `5m` or `1h`. Unset keeps the provider default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

impl CacheHint {
    pub fn ephemeral() -> Self {
        Self { kind: CacheKind::Ephemeral, ttl: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheKind {
    Ephemeral,
    Persistent,
}

/// A reasoning effort level. Providers define their own, so any string is accepted; the constants are the common ones.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReasoningEffort(Cow<'static, str>);

impl ReasoningEffort {
    pub const NONE: Self = Self(Cow::Borrowed("none"));
    pub const MINIMAL: Self = Self(Cow::Borrowed("minimal"));
    pub const LOW: Self = Self(Cow::Borrowed("low"));
    pub const MEDIUM: Self = Self(Cow::Borrowed("medium"));
    pub const HIGH: Self = Self(Cow::Borrowed("high"));
    pub const XHIGH: Self = Self(Cow::Borrowed("xhigh"));
    pub const MAX: Self = Self(Cow::Borrowed("max"));

    pub fn new(value: impl Into<Cow<'static, str>>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Any part of a message. Each role's message takes a subset: [`SystemContent`](super::SystemContent),
/// [`UserContent`](super::UserContent) and [`AssistantContent`](super::AssistantContent).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ContentPart {
    Text(TextPart),
    Media(MediaPart),
    ToolCall(ToolCallPart),
    ToolResult(ToolResultPart),
    Reasoning(ReasoningPart),
    Compaction(CompactionPart),
    Effort(EffortPart),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextPart {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

impl TextPart {
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into(), cache: None, provider_metadata: None }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaPart {
    pub media: MediaAsset,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

impl MediaPart {
    pub fn new(media: MediaAsset) -> Self {
        Self { media, filename: None, cache: None, provider_metadata: None }
    }
}

/// The JSON form of a TS `Media.Asset`: its source plus caller-supplied metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaAsset {
    pub source: MediaSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info: Option<MediaInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

impl MediaAsset {
    pub fn new(source: MediaSource) -> Self {
        Self { source, info: None, provider_metadata: None }
    }

    /// Inline base64 data of a known media type, such as `image/png`.
    pub fn base64(data: impl Into<String>, media_type: impl Into<String>) -> Self {
        Self::new(MediaSource::Base64 { data: data.into(), media_type: media_type.into() })
    }

    pub fn url(url: impl Into<String>) -> Self {
        Self::new(MediaSource::Url { url: url.into(), media_type: None, expires_at: None })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum MediaSource {
    /// Raw bytes, which JSON carries as base64 like the `base64` source.
    Bytes {
        data: String,
        media_type: String,
    },
    Base64 {
        data: String,
        media_type: String,
    },
    Url {
        url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        media_type: Option<String>,
        /// Epoch milliseconds after which the provider no longer serves the URL.
        #[serde(skip_serializing_if = "Option::is_none")]
        expires_at: Option<u64>,
    },
    /// A provider-side handle: an OpenAI `file_id`, a Gemini file URI, `gs://` or a prior generation's ID.
    Ref {
        provider: String,
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        media_type: Option<String>,
    },
}

/// Facts about the payload that don't depend on its container.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "crate::json::optional_js_number")]
    pub duration_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallPart {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default)]
    pub input: Value,
    /// Run by the provider (a hosted tool), so its result comes from the provider too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

impl ToolCallPart {
    pub fn new(id: impl Into<String>, name: impl Into<String>, input: Value) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            namespace: None,
            input,
            provider_executed: None,
            cache: None,
            provider_metadata: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultPart {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub result: ToolResultValue,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

impl ToolResultPart {
    pub fn new(id: impl Into<String>, name: impl Into<String>, result: ToolResultValue) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            namespace: None,
            result,
            provider_executed: None,
            cache: None,
            provider_metadata: None,
        }
    }
}

/// A tool's result as the model sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum ToolResultValue {
    Json(Value),
    Text(Value),
    /// The tool failed; the model may correct itself and call it again.
    Error(Value),
    Content(Vec<ToolContent>),
}

/// Rich tool output: text, or a file by URI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ToolContent {
    Text {
        text: String,
    },
    File {
        uri: String,
        mime: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

/// What a local tool returned: its structured value and any rich content.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    #[serde(default)]
    pub structured: Value,
    pub content: Vec<ToolContent>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningPart {
    pub text: String,
    /// Opaque reasoning the provider returns encrypted, sent back as is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

impl ReasoningPart {
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into(), encrypted: None, cache: None, provider_metadata: None }
    }
}

/// A provider-generated context checkpoint, distinct from visible assistant text. It holds either `encrypted` content
/// or a `text` summary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompactionPart {
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<String>,
    /// `Some(None)` (JSON `null`): the provider failed to produce a summary, so prior history must be kept.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::json::present")]
    pub text: Option<Option<String>>,
}

/// Reasoning effort changed here, from `previous` to `effort`; unset is the model default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffortPart {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<ReasoningEffort>,
}
