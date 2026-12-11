use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::schema::media::MediaAsset;
use crate::schema::options::{CacheHint, NativeMetadata, ReasoningEffort};
use crate::schema::tools::{ToolChanges, ToolResultValue};

/// Text part inside a system prompt or system message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemPart {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

impl SystemPart {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            cache: None,
            metadata: None,
        }
    }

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextPart {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl TextPart {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            cache: None,
            native: None,
        }
    }

    pub fn cache(mut self, hint: CacheHint) -> Self {
        self.cache = Some(hint);
        self
    }

    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningPart {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl ReasoningPart {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            encrypted: None,
            cache: None,
            native: None,
        }
    }

    pub fn encrypted(mut self, encrypted: impl Into<String>) -> Self {
        self.encrypted = Some(encrypted.into());
        self
    }

    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaPart {
    pub media: MediaAsset,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl MediaPart {
    pub fn new(media: MediaAsset) -> Self {
        Self {
            media,
            filename: None,
            cache: None,
            native: None,
        }
    }

    pub fn filename(mut self, filename: impl Into<String>) -> Self {
        self.filename = Some(filename.into());
        self
    }

    pub fn cache(mut self, hint: CacheHint) -> Self {
        self.cache = Some(hint);
        self
    }

    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallPart {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub input: Value,
    #[serde(rename = "providerExecuted", skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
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
            native: None,
        }
    }

    pub fn provider_executed(mut self, executed: bool) -> Self {
        self.provider_executed = Some(executed);
        self
    }

    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }

    pub fn namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = Some(namespace.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResultPart {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub result: ToolResultValue,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
    #[serde(rename = "providerExecuted", skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl ToolResultPart {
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

    pub fn cache(mut self, hint: CacheHint) -> Self {
        self.cache = Some(hint);
        self
    }

    pub fn provider_executed(mut self, executed: bool) -> Self {
        self.provider_executed = Some(executed);
        self
    }

    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }

    pub fn namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = Some(namespace.into());
        self
    }

    pub fn running(mut self, running: bool) -> Self {
        self.running = if running { Some(true) } else { None };
        self
    }
}

fn deserialize_nullable_string<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompactionPart {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Anthropic compaction text: `Some(Some(summary))` on success, `Some(None)` on failed compaction (`null`).
    #[serde(
        default,
        deserialize_with = "deserialize_nullable_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub text: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EffortPart {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<ReasoningEffort>,
}

/// Content parts permitted inside a user message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum UserContentPart {
    Text(TextPart),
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
    Text(TextPart),
    Reasoning(ReasoningPart),
    Media(MediaPart),
    ToolCall(ToolCallPart),
    ToolResult(ToolResultPart),
    Compaction(CompactionPart),
    Effort(EffortPart),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemMessage {
    #[serde(default)]
    pub content: Vec<SystemPart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolChanges>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserMessage {
    pub content: Vec<UserContentPart>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessage {
    pub content: Vec<AssistantContentPart>,
}

impl AssistantMessage {
    pub fn new(content: Vec<AssistantContentPart>) -> Self {
        Self { content }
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolMessage {
    pub content: Vec<ToolResultPart>,
}

/// Plain conversation message tagged by `role`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "kebab-case")]
pub enum Message {
    System(SystemMessage),
    User(UserMessage),
    Assistant(AssistantMessage),
    Tool(ToolMessage),
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self {
        Self::System(SystemMessage {
            content: vec![SystemPart::new(text)],
            effort: None,
            tools: None,
        })
    }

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

    pub fn user(text: impl Into<String>) -> Self {
        Self::User(UserMessage {
            content: vec![UserContentPart::Text(TextPart::new(text))],
        })
    }

    pub fn user_parts(parts: impl IntoIterator<Item = UserContentPart>) -> Self {
        Self::User(UserMessage {
            content: parts.into_iter().collect(),
        })
    }

    pub fn assistant(message: AssistantMessage) -> Self {
        Self::Assistant(message)
    }

    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self::Assistant(AssistantMessage::new(vec![AssistantContentPart::Text(
            TextPart::new(text),
        )]))
    }

    pub fn tool(part: ToolResultPart) -> Self {
        Self::Tool(ToolMessage {
            content: vec![part],
        })
    }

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
