use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::CacheHint;

/// A tool the model may call. `input_schema` is a JSON Schema object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freeform: Option<Freeform>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    /// Provider-native fields passed through as is, such as a hosted tool's settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<Map<String, Value>>,
}

impl ToolDefinition {
    pub fn new(name: impl Into<String>, description: impl Into<String>, input_schema: Value) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
            output_schema: None,
            freeform: None,
            cache: None,
            native: None,
        }
    }
}

/// Raw-text wire encoding for a tool's one required string parameter (`field` names it when the tool has others).
/// Calls still decode to the normal object input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Freeform {
    Text {
        #[serde(skip_serializing_if = "Option::is_none")]
        field: Option<String>,
    },
    Regex {
        pattern: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        field: Option<String>,
    },
    Lark {
        grammar: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        field: Option<String>,
    },
}

/// A named group of tools.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolNamespace {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub tools: Vec<ToolEntry>,
}

/// One entry of a request's tool list: a tool, or a namespace of tools.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ToolEntry {
    Tool(ToolDefinition),
    Namespace(ToolNamespace),
}

impl From<ToolDefinition> for ToolEntry {
    fn from(tool: ToolDefinition) -> Self {
        Self::Tool(tool)
    }
}

/// Tools changed at a point in the conversation: `add` appends or redefines tools by name, `remove` drops them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolChanges {
    pub add: Vec<ToolEntry>,
    pub remove: Vec<String>,
}
