use serde::{Deserialize, Serialize};

use super::{
    CompactionPart, EffortPart, MediaPart, ProviderMetadata, ReasoningPart, TextPart, ToolCallPart, ToolChanges,
    ToolResultPart,
};

/// One message of a conversation, tagged by `role`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Message {
    System(SystemMessage),
    User(UserMessage),
    Assistant(AssistantMessage),
    Tool(ToolMessage),
}

impl Message {
    /// An operator instruction at this point in the conversation, distinct from a request's leading system prompt.
    pub fn system(text: impl Into<String>) -> Self {
        Self::System(SystemMessage { id: None, content: vec![SystemContent::Text(TextPart::new(text))], tools: None })
    }

    pub fn user(text: impl Into<String>) -> Self {
        Self::User(UserMessage {
            id: None,
            content: vec![UserContent::Text(TextPart::new(text))],
            provider_metadata: None,
        })
    }

    pub fn assistant(content: Vec<AssistantContent>) -> Self {
        Self::Assistant(AssistantMessage::new(content))
    }

    pub fn tool(result: ToolResultPart) -> Self {
        Self::Tool(ToolMessage { id: None, content: vec![result] })
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Self::System(message) => message.id.as_deref(),
            Self::User(message) => message.id.as_deref(),
            Self::Assistant(message) => message.id.as_deref(),
            Self::Tool(message) => message.id.as_deref(),
        }
    }

    /// The concatenated text of the message's text parts.
    pub fn text(&self) -> String {
        match self {
            Self::System(message) => texts(message.content.iter().map(|part| match part {
                SystemContent::Text(part) => Some(part),
                SystemContent::Effort(_) => None,
            })),
            Self::User(message) => texts(message.content.iter().map(|part| match part {
                UserContent::Text(part) => Some(part),
                UserContent::Media(_) => None,
            })),
            Self::Assistant(message) => message.text(),
            Self::Tool(_) => String::new(),
        }
    }
}

impl From<AssistantMessage> for Message {
    fn from(message: AssistantMessage) -> Self {
        Self::Assistant(message)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: Vec<SystemContent>,
    /// Tools added or removed at this point in the conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolChanges>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum SystemContent {
    Text(TextPart),
    Effort(EffortPart),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: Vec<UserContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum UserContent {
    Text(TextPart),
    Media(MediaPart),
}

/// A model's reply. Where one appears on its own, as in [`StreamEvent::Finish`](super::StreamEvent::Finish), its JSON
/// carries its `role` too.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: Vec<AssistantContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

impl AssistantMessage {
    pub fn new(content: Vec<AssistantContent>) -> Self {
        Self { id: None, content, provider_metadata: None }
    }

    /// The concatenated text of the text parts.
    pub fn text(&self) -> String {
        texts(self.content.iter().map(|part| match part {
            AssistantContent::Text(part) => Some(part),
            _ => None,
        }))
    }

    /// The concatenated text of the reasoning parts.
    pub fn reasoning(&self) -> String {
        self.content
            .iter()
            .filter_map(|part| match part {
                AssistantContent::Reasoning(part) => Some(part.text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The tool calls, provider-executed ones included.
    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCallPart> {
        self.content.iter().filter_map(|part| match part {
            AssistantContent::ToolCall(part) => Some(part),
            _ => None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum AssistantContent {
    Text(TextPart),
    Reasoning(ReasoningPart),
    ToolCall(ToolCallPart),
    ToolResult(ToolResultPart),
    Media(MediaPart),
    Compaction(CompactionPart),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(
        serialize_with = "tagged_tool_result::serialize_vec",
        deserialize_with = "tagged_tool_result::deserialize_vec"
    )]
    pub content: Vec<ToolResultPart>,
}

fn texts<'a>(parts: impl Iterator<Item = Option<&'a TextPart>>) -> String {
    parts.flatten().map(|part| part.text.as_str()).collect()
}

/// (De)serializes a type that is normally a variant of a tagged enum on its own, with its tag. One-variant enums let
/// serde write and check the tag, so the struct itself carries none and nests in its enum without a duplicate key.
macro_rules! tagged {
    ($module:ident, $ty:ty, $tag:literal = $value:literal) => {
        #[allow(dead_code)]
        pub(crate) mod $module {
            use serde::{Deserialize, Deserializer, Serialize, Serializer};

            #[derive(Serialize)]
            #[serde(tag = $tag)]
            enum Borrowed<'a> {
                #[serde(rename = $value)]
                Value(&'a $ty),
            }

            #[derive(Deserialize)]
            #[serde(tag = $tag)]
            enum Owned {
                #[serde(rename = $value)]
                Value($ty),
            }

            pub fn serialize<S: Serializer>(value: &$ty, serializer: S) -> Result<S::Ok, S::Error> {
                Borrowed::Value(value).serialize(serializer)
            }

            pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<$ty, D::Error> {
                let Owned::Value(value) = Owned::deserialize(deserializer)?;
                Ok(value)
            }

            pub mod option {
                use super::*;

                pub fn serialize<S: Serializer>(value: &Option<$ty>, serializer: S) -> Result<S::Ok, S::Error> {
                    value.as_ref().map(Borrowed::Value).serialize(serializer)
                }

                pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<$ty>, D::Error> {
                    Ok(Option::<Owned>::deserialize(deserializer)?.map(|Owned::Value(value)| value))
                }
            }

            pub fn serialize_vec<S: Serializer>(values: &[$ty], serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_seq(values.iter().map(Borrowed::Value))
            }

            pub fn deserialize_vec<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<$ty>, D::Error> {
                Ok(Vec::<Owned>::deserialize(deserializer)?.into_iter().map(|Owned::Value(value)| value).collect())
            }
        }
    };
}

tagged!(tagged_assistant, crate::types::AssistantMessage, "role" = "assistant");
tagged!(tagged_tool_result, crate::types::ToolResultPart, "type" = "tool-result");
