//! The updates of `session/update`, serialized straight to the connection's buffer, each field in its wire order.

use std::borrow::Cow;
use std::sync::Arc;

use indexmap::IndexMap;
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::child;
use crate::compaction::{CompactionUpdate, Marker};
use crate::translate::Retry;

/// A tool call's input or metadata: open data, in the order it arrived.
pub type Input = IndexMap<String, Value>;

#[derive(Debug, Clone, Serialize)]
pub struct Update<'a> {
    #[serde(flatten)]
    pub kind: Kind<'a>,
    #[serde(rename = "_meta", skip_serializing_if = "Meta::is_empty")]
    pub meta: Meta<'a>,
}

impl<'a> From<Kind<'a>> for Update<'a> {
    fn from(kind: Kind<'a>) -> Self {
        Self { kind, meta: Meta::default() }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
pub enum Kind<'a> {
    AgentMessageChunk(Chunk<'a>),
    AgentThoughtChunk(Chunk<'a>),
    ToolCall(ToolCall<'a>),
    ToolCallUpdate(ToolCallUpdate<'a>),
    SessionInfoUpdate {},
    CompactionUpdate(CompactionUpdate<'a>),
    CompactionSummaryChunk {
        #[serde(rename = "compactionId")]
        compaction_id: String,
        content: Content<'a>,
    },
    SubagentUpdate(SubagentUpdate),
    /// A replayed update built as JSON, with its own `sessionUpdate`.
    #[serde(untagged)]
    Json(Value),
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Meta<'a> {
    /// `Some(None)` clears the retry.
    #[serde(rename = "opencode/retry", skip_serializing_if = "Option::is_none")]
    pub retry: Option<Option<Retry>>,
    #[serde(rename = "opencode/compaction", skip_serializing_if = "Option::is_none")]
    pub compaction: Option<Marker<'a>>,
    #[serde(rename = "opencode/child-session", skip_serializing_if = "Option::is_none", serialize_with = "shared")]
    pub child: Option<Arc<child::Session>>,
    /// Zed renders a subagent card for any tool call carrying this (`acp_thread::SubagentSessionInfo`,
    /// snake_case wire keys), so the `subagent` delegation tool call carries it once its metadata names the child.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_session_info: Option<SubagentSessionInfo>,
    /// Zed renders a live terminal card for a tool call carrying these: `terminal_info` on the call creates
    /// the display terminal, `terminal_output` appends to it, `terminal_exit` finishes it with the exit code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_info: Option<TerminalInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_output: Option<TerminalOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_exit: Option<TerminalExit>,
}

impl Meta<'_> {
    pub fn is_empty(&self) -> bool {
        self.retry.is_none()
            && self.compaction.is_none()
            && self.child.is_none()
            && self.subagent_session_info.is_none()
            && self.terminal_info.is_none()
            && self.terminal_output.is_none()
            && self.terminal_exit.is_none()
    }
}

/// The terminal a tool call's `_meta` names, keyed by the tool call id.
#[derive(Debug, Clone, Serialize)]
pub struct TerminalInfo {
    pub terminal_id: String,
}

/// Output appended to a call's terminal; `data` is the raw text.
#[derive(Debug, Clone, Serialize)]
pub struct TerminalOutput {
    pub terminal_id: String,
    pub data: String,
}

/// The end of a call's terminal: the exit code the shell result or notice reports, if it names one.
#[derive(Debug, Clone, Serialize)]
pub struct TerminalExit {
    pub terminal_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
}

/// The child a `subagent` tool call spawned, in Zed's `_meta.subagent_session_info` shape.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SubagentSessionInfo {
    pub session_id: String,
    pub message_start_index: u64,
}

fn shared<S: Serializer, T: Serialize>(value: &Option<Arc<T>>, serializer: S) -> Result<S::Ok, S::Error> {
    value.as_deref().serialize(serializer)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Chunk<'a> {
    pub message_id: Id<'a>,
    pub content: Content<'a>,
}

/// A chunk's message ID.
#[derive(Debug, Clone)]
pub enum Id<'a> {
    Message(&'a str),
    /// A reasoning part's chunks: `{message}:reasoning:{ordinal}`.
    Reasoning(&'a str, i64),
}

impl Serialize for Id<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Message(id) => serializer.serialize_str(id),
            Self::Reasoning(message, ordinal) => serializer.collect_str(&format_args!("{message}:reasoning:{ordinal}")),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content<'a> {
    Text {
        text: Cow<'a, str>,
    },
    Image {
        #[serde(rename = "mimeType")]
        mime_type: &'a str,
        data: &'a str,
    },
}

/// A `tool_call`, or the tool call of a permission request.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall<'a> {
    pub tool_call_id: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<&'a str>,
    pub title: String,
    pub kind: &'static str,
    pub status: &'static str,
    pub locations: Vec<Location>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "shared")]
    pub raw_input: Option<Arc<Input>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<ToolCallContent<'a>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallUpdate<'a> {
    pub tool_call_id: Cow<'a, str>,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub locations: Vec<Location>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "shared")]
    pub raw_input: Option<Arc<Input>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<ToolCallContent<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<RawOutput<'a>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Location {
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RawOutput<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Cow<'a, Input>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolCallContent<'a> {
    Content {
        content: Content<'a>,
    },
    Diff(Diff),
    Terminal {
        #[serde(rename = "terminalId")]
        terminal_id: Cow<'a, str>,
    },
}

impl<'a> ToolCallContent<'a> {
    pub fn text(text: Cow<'a, str>) -> Self {
        Self::Content { content: Content::Text { text } }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diff {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: String,
}

/// A `subagent_update` (the "Subagent Sessions" RFD): a child session announced on its immediate parent's stream.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentUpdate {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub state: SubagentState,
}

/// The child's state snapshot: `running`, or `idle` with the stop reason of its ended work.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentState {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}
