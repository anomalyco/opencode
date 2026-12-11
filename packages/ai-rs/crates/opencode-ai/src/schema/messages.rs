use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::schema::ids::ProviderId;
use crate::schema::media::MediaAsset;
use crate::schema::options::{CacheHint, NativeMetadata, ReasoningEffort};
use crate::schema::tools::{ToolChanges, ToolResultValue};

/// Intentionally strict assistant message phase in OpenAI Responses and compaction.
///
/// Unknown phase strings are rejected rather than passed through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessagePhase {
    /// Commentary variant.
    Commentary,
    /// Final answer variant.
    FinalAnswer,
}

impl MessagePhase {
    /// Return the canonical string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Commentary => "commentary",
            Self::FinalAnswer => "final_answer",
        }
    }
}

/// Text part inside a system prompt or system message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemPart {
    /// Text content.
    pub text: String,
    /// Prompt caching policy for this request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    /// Metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

impl SystemPart {
    /// Create a new `SystemPart`.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            cache: None,
            metadata: None,
        }
    }

    /// Set cache.
    pub fn cache(mut self, hint: CacheHint) -> Self {
        self.cache = Some(hint);
        self
    }
}

impl From<&str> for SystemPart {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

impl From<String> for SystemPart {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

/// Message content part representing text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextPart {
    /// Text content.
    pub text: String,
    /// Prompt caching policy for this request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    /// Provider-native options or metadata (unknown keys pass through unchanged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl TextPart {
    /// Create a new `TextPart`.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            cache: None,
            native: None,
        }
    }

    /// Set cache.
    pub fn cache(mut self, hint: CacheHint) -> Self {
        self.cache = Some(hint);
        self
    }

    /// Set native.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }

    /// Return a copy with updated native.
    pub fn with_native(self, native: NativeMetadata) -> Self {
        self.native(native)
    }
}

/// Message content part representing reasoning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningPart {
    /// Text content.
    pub text: String,
    /// Opaque provider-encrypted payload preserved for stateless replay.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<String>,
    /// Prompt caching policy for this request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    /// Provider-native options or metadata (unknown keys pass through unchanged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl ReasoningPart {
    /// Create a new `ReasoningPart`.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            encrypted: None,
            cache: None,
            native: None,
        }
    }

    /// Set encrypted.
    pub fn encrypted(mut self, encrypted: impl Into<String>) -> Self {
        self.encrypted = Some(encrypted.into());
        self
    }

    /// Set native.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }

    /// Return a copy with updated native.
    pub fn with_native(self, native: NativeMetadata) -> Self {
        self.native(native)
    }
}

/// Message content part representing media.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaPart {
    /// Attached media asset.
    pub media: MediaAsset,
    /// Filename.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// Prompt caching policy for this request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    /// Provider-native options or metadata (unknown keys pass through unchanged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl MediaPart {
    /// Create a new `MediaPart`.
    pub fn new(media: MediaAsset) -> Self {
        Self {
            media,
            filename: None,
            cache: None,
            native: None,
        }
    }

    /// Set filename.
    pub fn filename(mut self, filename: impl Into<String>) -> Self {
        self.filename = Some(filename.into());
        self
    }

    /// Set cache.
    pub fn cache(mut self, hint: CacheHint) -> Self {
        self.cache = Some(hint);
        self
    }

    /// Set native.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }

    /// Return a copy with updated native.
    pub fn with_native(self, native: NativeMetadata) -> Self {
        self.native(native)
    }
}

/// Message content part representing tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallPart {
    /// Unique identifier.
    pub id: String,
    /// Item or tool name.
    pub name: String,
    /// Optional tool namespace prefix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Input payload or arguments.
    pub input: Value,
    /// Whether the provider executed this hosted tool server-side.
    #[serde(rename = "providerExecuted", skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    /// Prompt caching policy for this request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    /// Provider-native options or metadata (unknown keys pass through unchanged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl ToolCallPart {
    /// Create a new `ToolCallPart`.
    pub fn new(id: impl Into<String>, name: impl Into<String>, input: Value) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            namespace: None,
            input,
            provider_executed: None,
            cache: None,
            native: None,
        }
    }

    /// Set provider executed.
    pub fn provider_executed(mut self, executed: bool) -> Self {
        self.provider_executed = Some(executed);
        self
    }

    /// Set native.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }

    /// Set namespace.
    pub fn namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = Some(namespace.into());
        self
    }

    /// Return a copy with updated namespace.
    pub fn with_namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = Some(namespace.into());
        self
    }

    /// Return a copy with updated native.
    pub fn with_native(self, native: NativeMetadata) -> Self {
        self.native(native)
    }
}

/// Message content part representing tool result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResultPart {
    /// Unique identifier.
    pub id: String,
    /// Item or tool name.
    pub name: String,
    /// Optional tool namespace prefix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Result value.
    pub result: ToolResultValue,
    /// When `true`, this is an interim "still running" placeholder for an async tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
    /// Whether the provider executed this hosted tool server-side.
    #[serde(rename = "providerExecuted", skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    /// Prompt caching policy for this request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    /// Provider-native options or metadata (unknown keys pass through unchanged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl ToolResultPart {
    /// Create a new `ToolResultPart`.
    pub fn new(id: impl Into<String>, name: impl Into<String>, result: ToolResultValue) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            namespace: None,
            result,
            running: None,
            provider_executed: None,
            cache: None,
            native: None,
        }
    }

    /// Set cache.
    pub fn cache(mut self, hint: CacheHint) -> Self {
        self.cache = Some(hint);
        self
    }

    /// Return a copy with updated running.
    pub fn with_running(mut self, running: bool) -> Self {
        self.running = if running { Some(true) } else { None };
        self
    }

    /// Set provider executed.
    pub fn provider_executed(mut self, executed: bool) -> Self {
        self.provider_executed = Some(executed);
        self
    }

    /// Return a copy with updated provider executed.
    pub fn with_provider_executed(self, executed: bool) -> Self {
        self.provider_executed(executed)
    }

    /// Set native.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }

    /// Set namespace.
    pub fn namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = Some(namespace.into());
        self
    }

    /// Set running.
    pub fn running(mut self, running: bool) -> Self {
        self.running = if running { Some(true) } else { None };
        self
    }

    /// Return a copy with updated native.
    pub fn with_native(self, native: NativeMetadata) -> Self {
        self.native(native)
    }
}

fn deserialize_nullable_string<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// Message content part representing compaction.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompactionPart {
    /// Canonical provider identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
    /// Unique identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Anthropic compaction text: `Some(Some(summary))` on success, `Some(None)` on failed compaction (`null`).
    #[serde(
        default,
        deserialize_with = "deserialize_nullable_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub text: Option<Option<String>>,
    /// Summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Opaque provider-encrypted payload preserved for stateless replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<String>,
    /// Provider-native options or metadata (unknown keys pass through unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl CompactionPart {
    /// Construct an encrypted compaction checkpoint (e.g. OpenAI Responses `/compact` or trigger).
    pub fn encrypted(
        provider: impl Into<ProviderId>,
        id: Option<String>,
        encrypted: impl Into<String>,
    ) -> Self {
        Self {
            provider: Some(provider.into()),
            id,
            text: None,
            summary: None,
            encrypted: Some(encrypted.into()),
            native: None,
        }
    }

    /// Construct a summary-text compaction checkpoint.
    pub fn summary(
        provider: impl Into<ProviderId>,
        id: Option<String>,
        summary: Option<String>,
    ) -> Self {
        Self {
            provider: Some(provider.into()),
            id,
            text: Some(summary.clone()),
            summary,
            encrypted: None,
            native: None,
        }
    }

    /// Verify this checkpoint carries a valid, non-ambiguous representation
    /// (cannot carry both `encrypted` and `summary`/`text`).
    pub fn has_valid_representation(&self) -> bool {
        !(self.encrypted.is_some() && (self.summary.is_some() || self.text.is_some()))
    }
}

/// Message content part representing effort.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EffortPart {
    /// Requested reasoning effort level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    /// Previous reasoning effort level before this change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<ReasoningEffort>,
}

impl EffortPart {
    /// Create a new `EffortPart`.
    pub fn new(effort: Option<ReasoningEffort>, previous: Option<ReasoningEffort>) -> Self {
        Self { effort, previous }
    }
}

/// Content parts permitted inside a user message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum UserContentPart {
    /// Text variant.
    Text(TextPart),
    /// Media variant.
    Media(MediaPart),
}

impl From<&str> for UserContentPart {
    fn from(text: &str) -> Self {
        Self::Text(TextPart::new(text))
    }
}

impl From<String> for UserContentPart {
    fn from(text: String) -> Self {
        Self::Text(TextPart::new(text))
    }
}

impl From<TextPart> for UserContentPart {
    fn from(part: TextPart) -> Self {
        Self::Text(part)
    }
}

impl From<MediaPart> for UserContentPart {
    fn from(part: MediaPart) -> Self {
        Self::Media(part)
    }
}

/// Content parts permitted inside an assistant message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum AssistantContentPart {
    /// Text variant.
    Text(TextPart),
    /// Reasoning variant.
    Reasoning(ReasoningPart),
    /// Media variant.
    Media(MediaPart),
    /// Tool call variant.
    ToolCall(ToolCallPart),
    /// Tool result variant.
    ToolResult(ToolResultPart),
    /// Compaction variant.
    Compaction(CompactionPart),
    /// Effort variant.
    Effort(EffortPart),
}

/// Message with the system role.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemMessage {
    /// Content.
    #[serde(default)]
    pub content: Vec<SystemPart>,
    /// Requested reasoning effort level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortPart>,
    /// Tool declarations available to the model, sent in the given order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolChanges>,
}

/// Message with the user role.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserMessage {
    /// Content.
    pub content: Vec<UserContentPart>,
    /// Provider-native options or metadata (unknown keys pass through unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl UserMessage {
    /// Create a new `UserMessage`.
    pub fn new(content: Vec<UserContentPart>) -> Self {
        Self {
            content,
            native: None,
        }
    }

    /// Return a copy with updated native.
    pub fn with_native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }
}

/// Message with the assistant role.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessage {
    /// Content.
    pub content: Vec<AssistantContentPart>,
    /// Provider-native options or metadata (unknown keys pass through unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl AssistantMessage {
    /// Create a new `AssistantMessage`.
    pub fn new(content: Vec<AssistantContentPart>) -> Self {
        Self {
            content,
            native: None,
        }
    }

    /// Return a copy with updated native.
    pub fn with_native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }

    /// Concatenate all visible text parts of this assistant message.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for part in &self.content {
            if let AssistantContentPart::Text(t) = part {
                out.push_str(&t.text);
            }
        }
        out
    }

    /// Concatenate all reasoning parts of this assistant message.
    pub fn reasoning(&self) -> String {
        let mut out = String::new();
        for part in &self.content {
            if let AssistantContentPart::Reasoning(r) = part {
                out.push_str(&r.text);
            }
        }
        out
    }

    /// Borrow every tool-call part in this assistant message.
    pub fn tool_calls(&self) -> Vec<&ToolCallPart> {
        self.content
            .iter()
            .filter_map(|p| match p {
                AssistantContentPart::ToolCall(call) => Some(call),
                _ => None,
            })
            .collect()
    }
}

/// Message with the tool role.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolMessage {
    /// Content.
    pub content: Vec<ToolResultPart>,
}

/// Plain conversation message tagged by `role`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "kebab-case")]
pub enum Message {
    /// System variant.
    System(SystemMessage),
    /// User variant.
    User(UserMessage),
    /// Assistant variant.
    Assistant(AssistantMessage),
    /// Tool variant.
    Tool(ToolMessage),
}

impl Message {
    /// System.
    pub fn system(text: impl Into<String>) -> Self {
        Self::System(SystemMessage {
            content: vec![SystemPart::new(text)],
            effort: None,
            tools: None,
        })
    }

    /// System parts.
    pub fn system_parts(parts: impl IntoIterator<Item = SystemPart>) -> Self {
        Self::System(SystemMessage {
            content: parts.into_iter().collect(),
            effort: None,
            tools: None,
        })
    }

    /// Mid-conversation reasoning effort update marker.
    pub fn effort(effort: Option<ReasoningEffort>, previous: Option<ReasoningEffort>) -> Self {
        Self::System(SystemMessage {
            content: Vec::new(),
            effort: Some(EffortPart { effort, previous }),
            tools: None,
        })
    }

    /// Mid-conversation tool declaration update marker.
    pub fn tools(changes: ToolChanges) -> Self {
        Self::System(SystemMessage {
            content: Vec::new(),
            effort: None,
            tools: Some(changes),
        })
    }

    /// Mid-conversation tool declaration update accompanied by system text parts.
    pub fn system_with_tools(
        parts: impl IntoIterator<Item = SystemPart>,
        changes: ToolChanges,
    ) -> Self {
        Self::System(SystemMessage {
            content: parts.into_iter().collect(),
            effort: None,
            tools: Some(changes),
        })
    }

    /// User.
    pub fn user(text: impl Into<String>) -> Self {
        Self::User(UserMessage {
            content: vec![UserContentPart::Text(TextPart::new(text))],
            native: None,
        })
    }

    /// User parts.
    pub fn user_parts(parts: impl IntoIterator<Item = UserContentPart>) -> Self {
        Self::User(UserMessage {
            content: parts.into_iter().collect(),
            native: None,
        })
    }

    /// Assistant.
    pub fn assistant(message: AssistantMessage) -> Self {
        Self::Assistant(message)
    }

    /// Assistant parts.
    pub fn assistant_parts(parts: impl IntoIterator<Item = AssistantContentPart>) -> Self {
        Self::Assistant(AssistantMessage::new(parts.into_iter().collect()))
    }

    /// Assistant text.
    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self::Assistant(AssistantMessage::new(vec![AssistantContentPart::Text(
            TextPart::new(text),
        )]))
    }

    /// Tool.
    pub fn tool(part: ToolResultPart) -> Self {
        Self::Tool(ToolMessage {
            content: vec![part],
        })
    }

    /// Tool results.
    pub fn tool_results(parts: impl IntoIterator<Item = ToolResultPart>) -> Self {
        Self::Tool(ToolMessage {
            content: parts.into_iter().collect(),
        })
    }

    /// Extract visible text from any message role.
    pub fn text(&self) -> String {
        match self {
            Self::System(m) => m
                .content
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n"),
            Self::User(m) => m
                .content
                .iter()
                .filter_map(|p| match p {
                    UserContentPart::Text(t) => Some(t.text.as_str()),
                    UserContentPart::Media(_) => None,
                })
                .collect(),
            Self::Assistant(m) => m.text(),
            Self::Tool(_) => String::new(),
        }
    }
}

impl From<AssistantMessage> for Message {
    fn from(message: AssistantMessage) -> Self {
        Self::Assistant(message)
    }
}
