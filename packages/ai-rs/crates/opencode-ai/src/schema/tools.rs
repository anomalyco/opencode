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
    pub fn text() -> Self {
        Self::Text
    }

    pub fn regex(pattern: impl Into<String>) -> Self {
        Self::Regex {
            pattern: pattern.into(),
        }
    }

    pub fn lark(grammar: impl Into<String>) -> Self {
        Self::Lark {
            grammar: grammar.into(),
        }
    }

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

    pub fn content(parts: impl IntoIterator<Item = ToolResultContentPart>) -> Self {
        Self::Content {
            value: parts.into_iter().collect(),
        }
    }

    /// Default wire representation for a raw tool result value: a string is text, anything else is JSON.
    pub fn default_for(value: Value) -> Self {
        match value {
            Value::String(s) => Self::Text {
                value: Value::String(s),
            },
            other => Self::Json { value: other },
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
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

    pub fn with_output_schema(mut self, output_schema: Map<String, Value>) -> Self {
        self.output_schema = Some(output_schema);
        self
    }

    pub fn with_freeform(mut self, freeform: Freeform) -> Self {
        self.freeform = Some(freeform);
        self
    }

    pub fn with_native(self, native: Map<String, Value>) -> Self {
        self.native(native)
    }

    pub fn with_async(mut self, is_async: bool) -> Self {
        self.is_async = Some(is_async);
        self
    }

    pub fn native(mut self, native: Map<String, Value>) -> Self {
        self.native = Some(native);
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

impl ToolChanges {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_add<I, T>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<ToolEntry>,
    {
        self.add.extend(tools.into_iter().map(Into::into));
        self
    }

    pub fn with_remove<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.remove.extend(names.into_iter().map(Into::into));
        self
    }
}

/// Grouped namespace of tools.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolNamespace {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub tools: Vec<ToolEntry>,
}

impl ToolNamespace {
    pub fn new(
        name: impl Into<String>,
        tools: impl IntoIterator<Item = impl Into<ToolEntry>>,
    ) -> Self {
        Self {
            name: name.into(),
            description: None,
            tools: tools.into_iter().map(Into::into).collect(),
        }
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// Entry in a request's `tools` list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ToolEntry {
    Tool(Box<ToolDefinition>),
    Namespace(ToolNamespace),
}

impl ToolEntry {
    pub fn name(&self) -> &str {
        match self {
            Self::Tool(def) => &def.name,
            Self::Namespace(ns) => &ns.name,
        }
    }

    pub fn kind_tag(&self) -> &'static str {
        match self {
            Self::Tool(_) => "tool",
            Self::Namespace(_) => "namespace",
        }
    }
}

/// Return the first duplicate tool or namespace name at the same sibling level (recursively
/// qualified as `namespace.name`), or `None` when every sibling `(type, name)` pair is unique.
///
/// A top-level tool and a namespace may share a name.
pub(crate) fn duplicate_tool_name(entries: &[ToolEntry]) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    for entry in entries {
        if !seen.insert((entry.kind_tag(), entry.name())) {
            return Some(entry.name().to_owned());
        }
        if let ToolEntry::Namespace(ns) = entry
            && let Some(nested) = duplicate_tool_name(&ns.tools)
        {
            return Some(format!("{}.{nested}", ns.name));
        }
    }
    None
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

    pub fn with_disable_parallel_tool_use(mut self, disable: bool) -> Self {
        match &mut self {
            Self::Auto {
                disable_parallel_tool_use,
            }
            | Self::Required {
                disable_parallel_tool_use,
            }
            | Self::Tool {
                disable_parallel_tool_use,
                ..
            } => *disable_parallel_tool_use = Some(disable),
            Self::None => {}
        }
        self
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
