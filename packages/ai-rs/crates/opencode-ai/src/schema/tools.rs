use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::schema::options::{CacheHint, FreeformFormat};

/// Freeform (non-JSON) wire input format for a tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Freeform {
    Text,
    Regex { pattern: String },
    Lark { grammar: String },
}

impl Freeform {
    pub fn format(&self) -> FreeformFormat {
        match self {
            Self::Text => FreeformFormat::Text,
            Self::Regex { .. } => FreeformFormat::Regex,
            Self::Lark { .. } => FreeformFormat::Lark,
        }
    }
}

/// Rich content block inside a `ToolResultValue::Content`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ToolResultContentPart {
    Text {
        text: String,
    },
    File {
        #[serde(skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<String>,
        mime: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
    },
}

/// Value returned by a tool invocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ToolResultValue {
    Json { value: Value },
    Text { value: Value },
    Error { value: Value },
    Content { value: Vec<ToolResultContentPart> },
}

impl ToolResultValue {
    pub fn json(value: Value) -> Self {
        Self::Json { value }
    }

    pub fn text(value: impl Into<String>) -> Self {
        Self::Text {
            value: Value::String(value.into()),
        }
    }

    pub fn error(value: impl Into<String>) -> Self {
        Self::Error {
            value: Value::String(value.into()),
        }
    }
}

/// Wire definition of a single callable tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Map<String, Value>,
    #[serde(rename = "outputSchema", skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<Map<String, Value>>,
    #[serde(rename = "async", skip_serializing_if = "Option::is_none")]
    pub is_async: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freeform: Option<Freeform>,
}

impl ToolDefinition {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Map<String, Value>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
            output_schema: None,
            cache: None,
            native: None,
            is_async: None,
            freeform: None,
        }
    }

    pub fn cache(mut self, hint: CacheHint) -> Self {
        self.cache = Some(hint);
        self
    }

    pub fn with_freeform(mut self, freeform: Freeform) -> Self {
        self.freeform = Some(freeform);
        self
    }

    /// Return the single required string parameter name that a freeform tool fills, if valid.
    pub(crate) fn freeform_field(&self) -> Option<String> {
        self.freeform.as_ref()?;
        let props = self.input_schema.get("properties")?.as_object()?;
        let required = self
            .input_schema
            .get("required")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        let mut string_fields = required.iter().filter(|name| {
            props
                .get(**name)
                .and_then(Value::as_object)
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str)
                == Some("string")
        });
        let first = string_fields.next()?;
        if string_fields.next().is_some() {
            return None;
        }
        Some((*first).to_owned())
    }
}

/// Mid-conversation tool declaration additions and removals carried by a system message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolChanges {
    #[serde(default)]
    pub add: Vec<ToolEntry>,
    #[serde(default)]
    pub remove: Vec<String>,
}

/// Grouped namespace of tools.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolNamespace {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub tools: Vec<ToolEntry>,
}

/// Entry in a request's `tools` list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ToolEntry {
    Tool(Box<ToolDefinition>),
    Namespace(ToolNamespace),
}

impl From<ToolDefinition> for ToolEntry {
    fn from(def: ToolDefinition) -> Self {
        Self::Tool(Box::new(def))
    }
}

impl From<ToolNamespace> for ToolEntry {
    fn from(ns: ToolNamespace) -> Self {
        Self::Namespace(ns)
    }
}

/// How the model should choose tools for a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ToolChoice {
    Auto {
        #[serde(
            rename = "disableParallelToolUse",
            skip_serializing_if = "Option::is_none"
        )]
        disable_parallel_tool_use: Option<bool>,
    },
    None,
    Required {
        #[serde(
            rename = "disableParallelToolUse",
            skip_serializing_if = "Option::is_none"
        )]
        disable_parallel_tool_use: Option<bool>,
    },
    Tool {
        name: String,
        #[serde(
            rename = "disableParallelToolUse",
            skip_serializing_if = "Option::is_none"
        )]
        disable_parallel_tool_use: Option<bool>,
    },
}

impl ToolChoice {
    pub fn auto() -> Self {
        Self::Auto {
            disable_parallel_tool_use: None,
        }
    }

    pub fn none() -> Self {
        Self::None
    }

    pub fn required() -> Self {
        Self::Required {
            disable_parallel_tool_use: None,
        }
    }

    pub fn tool(name: impl Into<String>) -> Self {
        Self::Tool {
            name: name.into(),
            disable_parallel_tool_use: None,
        }
    }

    pub fn disable_parallel_tool_use(&self) -> Option<bool> {
        match self {
            Self::Auto {
                disable_parallel_tool_use,
            }
            | Self::Required {
                disable_parallel_tool_use,
            }
            | Self::Tool {
                disable_parallel_tool_use,
                ..
            } => *disable_parallel_tool_use,
            Self::None => None,
        }
    }
}
