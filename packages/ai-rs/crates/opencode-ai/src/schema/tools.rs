use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::schema::options::{CacheHint, FreeformFormat};

/// Freeform (non-JSON) wire input format for a tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Freeform {
    /// Text variant.
    Text {
        /// Optional required string parameter name filled by the raw text when the tool has other
        /// parameters.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        field: Option<String>,
    },
    /// Regex variant.
    Regex {
        /// Regular expression pattern constraining tool output.
        pattern: String,
        /// Optional required string parameter name filled by the raw text when the tool has other
        /// parameters.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        field: Option<String>,
    },
    /// Lark variant.
    Lark {
        /// Lark grammar constraining tool output.
        grammar: String,
        /// Optional required string parameter name filled by the raw text when the tool has other
        /// parameters.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        field: Option<String>,
    },
}

impl Freeform {
    /// Text.
    pub fn text() -> Self {
        Self::Text { field: None }
    }

    /// Regex.
    pub fn regex(pattern: impl Into<String>) -> Self {
        Self::Regex {
            pattern: pattern.into(),
            field: None,
        }
    }

    /// Lark.
    pub fn lark(grammar: impl Into<String>) -> Self {
        Self::Lark {
            grammar: grammar.into(),
            field: None,
        }
    }

    /// Name the required string parameter that the raw freeform text fills, allowing the tool to
    /// declare additional parameters.
    pub fn field(mut self, name: impl Into<String>) -> Self {
        let slot = match &mut self {
            Self::Text { field } | Self::Regex { field, .. } | Self::Lark { field, .. } => field,
        };
        *slot = Some(name.into());
        self
    }

    /// Return the explicitly configured parameter name, if any.
    pub fn field_name(&self) -> Option<&str> {
        match self {
            Self::Text { field } | Self::Regex { field, .. } | Self::Lark { field, .. } => {
                field.as_deref()
            }
        }
    }

    /// Return format.
    pub fn format(&self) -> FreeformFormat {
        match self {
            Self::Text { .. } => FreeformFormat::Text,
            Self::Regex { .. } => FreeformFormat::Regex,
            Self::Lark { .. } => FreeformFormat::Lark,
        }
    }
}

/// Rich content block inside a `ToolResultValue::Content`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum ToolResultContentPart {
    /// Text variant.
    Text {
        /// Text content.
        text: String,
    },
    /// File variant.
    File {
        /// Uri.
        #[serde(skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
        /// Data.
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<String>,
        /// MIME.
        mime: String,
        /// Filename (serialized and deserialized as `"name"` to match `Tool.FileContent`).
        #[serde(rename = "name", default, skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
    },
}

/// Value returned by a tool invocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[allow(clippy::exhaustive_enums, reason = "deliberately closed enum")]
pub enum ToolResultValue {
    /// Arbitrary JSON value result.
    Json {
        /// Encoded JSON payload.
        value: Value,
    },
    /// Plain text result.
    Text {
        /// Text payload.
        value: String,
    },
    /// Recoverable error message returned to the model.
    Error {
        /// Error message text.
        value: String,
    },
    /// Rich multimodal content parts.
    Content {
        /// Ordered content parts.
        value: Vec<ToolResultContentPart>,
    },
}

impl ToolResultValue {
    /// JSON.
    pub fn json(value: Value) -> Self {
        Self::Json { value }
    }

    /// Text.
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text {
            value: value.into(),
        }
    }

    /// Error.
    pub fn error(value: impl Into<String>) -> Self {
        Self::Error {
            value: value.into(),
        }
    }

    /// Convert a raw JSON error payload from a provider-executed tool into a `ToolResultValue::Error`.
    #[cfg(any(
        test,
        proto_anthropic_messages,
        proto_open_responses,
        feature = "openai-responses",
        feature = "meta"
    ))]
    pub(crate) fn error_from_value(value: Value) -> Self {
        let text = match value {
            Value::String(s) => s,
            other => serde_json::to_string(&other).unwrap_or_default(),
        };
        Self::Error { value: text }
    }

    /// Content.
    pub fn content(parts: impl IntoIterator<Item = ToolResultContentPart>) -> Self {
        Self::Content {
            value: parts.into_iter().collect(),
        }
    }

    /// Default wire representation for a raw tool result value: a string is text, anything else is JSON.
    pub fn default_for(value: Value) -> Self {
        match value {
            Value::String(s) => Self::Text { value: s },
            other => Self::Json { value: other },
        }
    }
}

/// Wire definition of a single callable tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Item or tool name.
    pub name: String,
    /// Human-readable description.
    pub description: String,
    /// Input schema.
    /// JSON Schema object describing the tool's input parameters.
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    /// Optional JSON Schema describing the tool's output.
    #[serde(rename = "outputSchema", skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    /// Prompt caching policy for this request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) native: Option<Map<String, Value>>,
    /// Is async.
    #[serde(rename = "async", skip_serializing_if = "Option::is_none")]
    pub is_async: Option<bool>,
    /// Freeform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeform: Option<Freeform>,
}

impl ToolDefinition {
    /// Create a new `ToolDefinition`.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: impl Into<Value>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema: input_schema.into(),
            output_schema: None,
            cache: None,
            native: None,
            is_async: None,
            freeform: None,
        }
    }

    /// Set cache.
    pub fn cache(mut self, hint: CacheHint) -> Self {
        self.cache = Some(hint);
        self
    }

    /// Attach an output JSON Schema to this tool definition.
    pub fn output_schema(mut self, output_schema: impl Into<Value>) -> Self {
        self.output_schema = Some(output_schema.into());
        self
    }

    /// Configure freeform wire input encoding on this tool definition.
    pub fn freeform(mut self, freeform: Freeform) -> Self {
        self.freeform = Some(freeform);
        self
    }

    /// Mark whether this tool executes asynchronously.
    pub fn is_async(mut self, is_async: bool) -> Self {
        self.is_async = Some(is_async);
        self
    }

    /// Construct a provider-hosted tool declaration (e.g. `web_search`, `google_search`).
    pub fn hosted(
        name: impl Into<String>,
        description: impl Into<String>,
        provider: impl Into<String>,
        config: Value,
    ) -> Self {
        let mut native = Map::new();
        native.insert(provider.into(), config);
        Self::new(
            name,
            description,
            serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        )
        .with_hosted_native(native)
    }

    pub(crate) fn with_hosted_native(mut self, native: Map<String, Value>) -> Self {
        self.native = Some(native);
        self
    }

    /// Return the required string parameter name that a freeform tool fills, if valid: the one
    /// named by `freeform`'s `field`, or otherwise the input schema's sole property.
    pub(crate) fn freeform_field(&self) -> Option<String> {
        let freeform = self.freeform.as_ref()?;
        let schema_obj = self.input_schema.as_object()?;
        let props = schema_obj.get("properties")?.as_object()?;
        let (name, prop) = match freeform.field_name() {
            Some(name) => (name, props.get(name)?),
            None => {
                if props.len() != 1 {
                    return None;
                }
                let (name, prop) = props.iter().next()?;
                (name.as_str(), prop)
            }
        };
        if prop
            .as_object()
            .and_then(|s| s.get("type"))
            .and_then(Value::as_str)
            != Some("string")
        {
            return None;
        }
        let is_required = schema_obj
            .get("required")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(name)));
        is_required.then(|| name.to_owned())
    }
}

/// Mid-conversation tool declaration additions and removals carried by a system message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[allow(
    clippy::exhaustive_structs,
    reason = "deliberately closed value struct"
)]
pub struct ToolChanges {
    /// Add.
    #[serde(default)]
    pub add: Vec<ToolEntry>,
    /// Remove.
    #[serde(default)]
    pub remove: Vec<String>,
}

impl ToolChanges {
    /// Create a new `ToolChanges`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append tools to add mid-conversation.
    #[allow(clippy::should_implement_trait)]
    pub fn add<I, T>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<ToolEntry>,
    {
        self.add.extend(tools.into_iter().map(Into::into));
        self
    }

    /// Append tool names to remove mid-conversation.
    pub fn remove<I, S>(mut self, names: I) -> Self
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
#[non_exhaustive]
pub struct ToolNamespace {
    /// Item or tool name.
    pub name: String,
    /// Human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Tool declarations available to the model, sent in the given order.
    pub tools: Vec<ToolEntry>,
}

impl ToolNamespace {
    /// Create a new `ToolNamespace`.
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

    /// Set description.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// Entry in a request's `tools` list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[allow(clippy::exhaustive_enums, reason = "deliberately closed enum")]
pub enum ToolEntry {
    /// Tool variant.
    Tool(Box<ToolDefinition>),
    /// Namespace variant.
    Namespace(ToolNamespace),
}

impl ToolEntry {
    /// Return name.
    pub fn name(&self) -> &str {
        match self {
            Self::Tool(def) => &def.name,
            Self::Namespace(ns) => &ns.name,
        }
    }

    /// Return kind tag.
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
#[non_exhaustive]
pub enum ToolChoice {
    /// Auto variant.
    Auto {
        #[serde(
            rename = "disableParallelToolUse",
            skip_serializing_if = "Option::is_none"
        )]
        /// Disable parallel tool use.
        disable_parallel_tool_use: Option<bool>,
    },
    /// None variant.
    None,
    /// Required variant.
    Required {
        #[serde(
            rename = "disableParallelToolUse",
            skip_serializing_if = "Option::is_none"
        )]
        /// Disable parallel tool use.
        disable_parallel_tool_use: Option<bool>,
    },
    /// Tool variant.
    Tool {
        /// Item or tool name.
        name: String,
        #[serde(
            rename = "disableParallelToolUse",
            skip_serializing_if = "Option::is_none"
        )]
        /// Disable parallel tool use.
        disable_parallel_tool_use: Option<bool>,
    },
}

impl ToolChoice {
    /// Auto.
    pub fn auto() -> Self {
        Self::Auto {
            disable_parallel_tool_use: None,
        }
    }

    /// None.
    pub fn none() -> Self {
        Self::None
    }

    /// Required.
    pub fn required() -> Self {
        Self::Required {
            disable_parallel_tool_use: None,
        }
    }

    /// Tool.
    pub fn tool(name: impl Into<String>) -> Self {
        Self::Tool {
            name: name.into(),
            disable_parallel_tool_use: None,
        }
    }

    /// Control whether parallel tool calls are disabled for this choice.
    pub fn disable_parallel_tool_use(mut self, disable: bool) -> Self {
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

    /// Whether parallel tool calls are explicitly disabled on this choice.
    pub fn parallel_tool_use_disabled(&self) -> Option<bool> {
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
