//! Open Responses & OpenAI Responses wire protocol (`POST /responses`, HTTP SSE + WebSocket).
//!
//! Full port of:
//! - `packages/ai/src/protocols/open-responses.ts`
//! - `packages/ai/src/protocols/openai-responses.ts`
//! - `packages/ai/src/protocols/openai-freeform.ts`
//! - `packages/ai/src/protocols/utils/open-responses-options.ts`
//! - `packages/ai/src/protocols/utils/responses-hosted-tools.ts`
//! - `packages/ai/src/protocols/open-responses-channel.ts`
//! - `packages/ai/src/protocols/open-responses-continuation.ts`

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::api::{Api, CompactionProtocol, LanguageProtocol, WebSocketProtocolSupport};
use crate::classify::{ProviderFailureInput, classify_provider_failure, reported_code};
use crate::error::{
    AiError, AiErrorReason, NetworkDelivery, NetworkPhase, NetworkRecovery, ProviderProblem,
    Result, TransportOperation, TransportType,
};
use crate::protocols::compaction::OpenAiResponsesCompaction;
use crate::protocols::openai_freeform::{self, CustomToolSpec};
use crate::protocols::responses_reasoning::{Channel, ReasoningText};
use crate::protocols::shared::{
    adds_tools, apply_openai_request_ttl, can_finalize_tools, effort_update, flatten_tools,
    json_number_f64, mint_item_id, prompt_cache_key, reported_billing, resolve_effort_updates,
    subtract_tokens, sum_tokens, tool_call_from_json_text, tool_result_text, tools_update,
    total_tokens,
};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent, ToolCallEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, ToolResultEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::media::{MediaAsset, MediaSource};
use crate::schema::messages::{
    AssistantContentPart, CompactionPart, MediaPart, Message, MessagePhase, ReasoningPart,
    TextPart, ToolCallPart, ToolResultPart, UserContentPart,
};
use crate::schema::options::{NativeMetadata, NativeOptions, ReasoningEffort, ToolUpdateKind};
use crate::schema::request::Request;
use crate::schema::tools::{
    ToolChanges, ToolChoice, ToolDefinition, ToolEntry, ToolResultContentPart, ToolResultValue,
};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};
use crate::transport::websocket::{
    ChannelCheckpoint, ChannelCreate, ChannelMode, ChannelObservation, WebSocketChannelDriver,
    WebSocketChannelExecution,
};

pub const OPENAI_RESPONSES_ADAPTER: &str = "openai-responses";
pub const PATH: &str = "/responses";
pub const WEBSOCKET_PROTOCOL_HEADER: &str = "responses_websockets=2026-02-06";
pub const WEBSOCKET_ROTATE_AFTER: Duration = Duration::from_secs(55 * 60);
const DEFAULT_EFFORT: &str = "medium";
const WS_CHECKPOINT_PROTOCOL: &str = "open-responses.websocket.v1";
const WS_CHECKPOINT_VERSION: u64 = 1;

const OPENAI_TOOL_UPDATE_KINDS: &[ToolUpdateKind] = &[
    ToolUpdateKind::Add,
    ToolUpdateKind::Remove,
    ToolUpdateKind::Replace,
];

// =============================================================================
// Public Typed Options (open pass-through via `extra`)
// =============================================================================

/// Reasoning mode.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ReasoningMode {
    /// Standard variant.
    Standard,
    /// Pro variant.
    Pro,
    /// Other variant.
    Other(String),
}

impl ReasoningMode {
    /// Return the canonical string representation.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Standard => "standard",
            Self::Pro => "pro",
            Self::Other(s) => s,
        }
    }
}

impl From<&str> for ReasoningMode {
    fn from(s: &str) -> Self {
        match s {
            "standard" => Self::Standard,
            "pro" => Self::Pro,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl Serialize for ReasoningMode {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ReasoningMode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        String::deserialize(d).map(|s| Self::from(s.as_str()))
    }
}

/// Reasoning context.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ReasoningContext {
    /// Auto variant.
    Auto,
    /// Current turn variant.
    CurrentTurn,
    /// All turns variant.
    AllTurns,
    /// Other variant.
    Other(String),
}

impl ReasoningContext {
    /// Return the canonical string representation.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::CurrentTurn => "current_turn",
            Self::AllTurns => "all_turns",
            Self::Other(s) => s,
        }
    }
}

impl From<&str> for ReasoningContext {
    fn from(s: &str) -> Self {
        match s {
            "auto" => Self::Auto,
            "current_turn" => Self::CurrentTurn,
            "all_turns" => Self::AllTurns,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl Serialize for ReasoningContext {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ReasoningContext {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        String::deserialize(d).map(|s| Self::from(s.as_str()))
    }
}

/// Text verbosity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TextVerbosity {
    /// Low variant.
    Low,
    /// Medium variant.
    Medium,
    /// High variant.
    High,
    /// Other variant.
    Other(String),
}

impl TextVerbosity {
    /// Return the canonical string representation.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Other(s) => s,
        }
    }
}

impl From<&str> for TextVerbosity {
    fn from(s: &str) -> Self {
        match s {
            "low" => Self::Low,
            "medium" => Self::Medium,
            "high" => Self::High,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl Serialize for TextVerbosity {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for TextVerbosity {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        String::deserialize(d).map(|s| Self::from(s.as_str()))
    }
}

pub use crate::schema::options::ServiceTier;

/// Truncation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Truncation {
    /// Auto variant.
    Auto,
    /// Disabled variant.
    Disabled,
}

/// Allowed tools.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowedTools {
    /// Tool names.
    #[serde(rename = "toolNames")]
    pub tool_names: Vec<String>,
    /// Mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// Typed provider options for stream.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamOptions {
    #[serde(
        rename = "includeObfuscation",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Include obfuscation.
    pub include_obfuscation: Option<bool>,
}

/// In-band automatic compaction entry (`contextManagement` native option).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextManagementEntry {
    /// Discriminator identifying the item kind.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(
        rename = "compactThreshold",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Compact threshold.
    pub compact_threshold: Option<u64>,
}

impl ContextManagementEntry {
    /// Compaction.
    pub fn compaction(compact_threshold: Option<u64>) -> Self {
        Self {
            kind: "compaction".into(),
            compact_threshold,
        }
    }
}

/// Typed OpenAI Responses options. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OpenAiResponsesOptions {
    /// Store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    #[serde(
        rename = "safetyIdentifier",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Safety identifier.
    pub safety_identifier: Option<String>,
    #[serde(
        rename = "streamOptions",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Stream options.
    pub stream_options: Option<StreamOptions>,
    #[serde(
        rename = "topLogprobs",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Top logprobs.
    pub top_logprobs: Option<u64>,
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Reasoning effort.
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(
        rename = "reasoningSummary",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Reasoning summary.
    pub reasoning_summary: Option<String>,
    #[serde(
        rename = "reasoningMode",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Reasoning mode.
    pub reasoning_mode: Option<ReasoningMode>,
    #[serde(
        rename = "reasoningContext",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Reasoning context.
    pub reasoning_context: Option<ReasoningContext>,
    /// Include.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    #[serde(
        rename = "textVerbosity",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Text verbosity.
    pub text_verbosity: Option<TextVerbosity>,
    #[serde(
        rename = "serviceTier",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Service tier.
    pub service_tier: Option<ServiceTier>,
    /// Truncation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation: Option<Truncation>,
    #[serde(
        rename = "allowedTools",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Allowed tools.
    pub allowed_tools: Option<AllowedTools>,
    #[serde(
        rename = "maxToolCalls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Max tool calls.
    pub max_tool_calls: Option<u64>,
    #[serde(
        rename = "parallelToolCalls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Parallel tool calls.
    pub parallel_tool_calls: Option<bool>,
    #[serde(
        rename = "contextManagement",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Context management.
    pub context_management: Option<Vec<ContextManagementEntry>>,
    /// Experimental options. They may change without compatibility guarantees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental: Option<OpenAiResponsesExperimental>,
}

/// Experimental OpenAI Responses options (`experimental` native key). They may change without
/// compatibility guarantees.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OpenAiResponsesExperimental {
    /// OpenAI's persistent reasoning (beta).
    #[serde(
        rename = "persistentReasoning",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub persistent_reasoning: Option<PersistentReasoning>,
}

/// OpenAI's persistent reasoning (beta): the model manages its own time until `deadline`.
///
/// The request sends `reasoning.experimental.persistent` without an effort and adds the hosted
/// `clock` tool. Persistent reasoning rejects `truncation: "auto"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PersistentReasoning {
    /// How long the turn may run. `"24h"` is the only value OpenAI accepts today.
    pub deadline: String,
}

impl PersistentReasoning {
    /// Persistent reasoning with the given deadline, such as `"24h"`.
    pub fn new(deadline: impl Into<String>) -> Self {
        Self {
            deadline: deadline.into(),
        }
    }
}

impl OpenAiResponsesOptions {
    /// Set store.
    pub fn store(mut self, store: bool) -> Self {
        self.store = Some(store);
        self
    }

    /// Number of top token log-probabilities to return per position.
    pub fn top_logprobs(mut self, top_logprobs: u64) -> Self {
        self.top_logprobs = Some(top_logprobs);
        self
    }

    /// Set reasoning effort.
    pub fn reasoning_effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set reasoning summary.
    pub fn reasoning_summary(mut self, summary: impl Into<String>) -> Self {
        self.reasoning_summary = Some(summary.into());
        self
    }

    /// Set reasoning mode.
    pub fn reasoning_mode(mut self, mode: ReasoningMode) -> Self {
        self.reasoning_mode = Some(mode);
        self
    }

    /// Set reasoning context.
    pub fn reasoning_context(mut self, ctx: ReasoningContext) -> Self {
        self.reasoning_context = Some(ctx);
        self
    }

    /// Set include.
    pub fn include(mut self, items: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.include = Some(items.into_iter().map(Into::into).collect());
        self
    }

    /// Set text verbosity.
    pub fn text_verbosity(mut self, verbosity: TextVerbosity) -> Self {
        self.text_verbosity = Some(verbosity);
        self
    }

    /// Set OpenAI Responses service tier.
    pub fn service_tier(mut self, tier: impl Into<ServiceTier>) -> Self {
        self.service_tier = Some(tier.into());
        self
    }

    /// Set truncation.
    pub fn truncation(mut self, truncation: Truncation) -> Self {
        self.truncation = Some(truncation);
        self
    }

    /// Set allowed tools.
    pub fn allowed_tools(mut self, allowed: AllowedTools) -> Self {
        self.allowed_tools = Some(allowed);
        self
    }

    /// Set max tool calls.
    pub fn max_tool_calls(mut self, max: u64) -> Self {
        self.max_tool_calls = Some(max);
        self
    }

    /// Set parallel tool calls.
    pub fn parallel_tool_calls(mut self, parallel: bool) -> Self {
        self.parallel_tool_calls = Some(parallel);
        self
    }

    /// Set stream options.
    pub fn stream_options(mut self, stream_options: StreamOptions) -> Self {
        self.stream_options = Some(stream_options);
        self
    }

    /// Set context management.
    pub fn context_management(mut self, entries: Vec<ContextManagementEntry>) -> Self {
        self.context_management = Some(entries);
        self
    }

    /// Experimental: turn on OpenAI's persistent reasoning (beta). May change without
    /// compatibility guarantees.
    pub fn persistent_reasoning(mut self, persistent: PersistentReasoning) -> Self {
        self.experimental
            .get_or_insert_with(OpenAiResponsesExperimental::default)
            .persistent_reasoning = Some(persistent);
        self
    }
}

impl From<OpenAiResponsesOptions> for NativeOptions {
    fn from(opts: OpenAiResponsesOptions) -> Self {
        match serde_json::to_value(opts) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

// =============================================================================
// Public Protocol Constructors
// =============================================================================

/// OpenAI Responses protocol (`id = "openai-responses"`, HTTP SSE + WebSocket + compaction).
pub struct OpenAiResponsesProtocol;

/// Construct the OpenAI Responses [`Api`] handle (used by `providers::openai`, `providers::opencode`, and `providers::cloudflare_ai_gateway`).
#[cfg_attr(
    not(any(
        feature = "openai",
        feature = "opencode",
        feature = "cloudflare-ai-gateway"
    )),
    allow(dead_code)
)]
pub fn api() -> Api {
    Api::language("responses", Arc::new(OpenAiResponsesProtocol))
}

/// Build the base OpenAI Responses WebSocket channel configuration for a host (port of
/// `OpenAIResponses.channelTransport`), leaving `enabled`, `url`, and `headers` unset.
pub(crate) fn channel_support(
    id: &'static str,
    name: &'static str,
    rotate_after: Option<Duration>,
) -> WebSocketProtocolSupport {
    WebSocketProtocolSupport {
        rotate_after,
        enabled: None,
        url: None,
        headers: None,
        make_driver: Box::new(move |body| {
            let ws_body = to_ws_response_create(body)?;
            Ok(Box::new(OpenResponsesContinuationDriver::new(
                id, name, ws_body,
            )))
        }),
        decode_ws_stream: Box::new(|request, execution| {
            decode_ws_frame_stream(request, execution, true)
        }),
    }
}

impl LanguageProtocol for OpenAiResponsesProtocol {
    fn id(&self) -> &'static str {
        OPENAI_RESPONSES_ADAPTER
    }

    fn path(&self) -> &'static str {
        PATH
    }

    fn supports_effort_updates(&self, request: &Request) -> bool {
        openai_supports_effort_updates(request)
    }

    fn supports_async_tools(&self) -> bool {
        true
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        OPENAI_TOOL_UPDATE_KINDS
    }

    fn tool_update_declarable(&self, entry: &ToolEntry) -> bool {
        !is_hosted_tool(entry)
    }

    fn tool_update_placeable(&self, request: &Request, _index: usize) -> bool {
        openai_declares_in_place(request)
    }

    fn websocket_support(&self) -> Option<WebSocketProtocolSupport> {
        let mut support = channel_support(
            OPENAI_RESPONSES_ADAPTER,
            "OpenAI Responses",
            Some(WEBSOCKET_ROTATE_AFTER),
        );
        support.headers = Some(Box::new(|headers| {
            headers
                .entry("openai-beta".into())
                .or_insert_with(|| WEBSOCKET_PROTOCOL_HEADER.to_owned());
        }));
        Some(support)
    }

    fn compaction(&self) -> Option<Arc<dyn CompactionProtocol>> {
        Some(Arc::new(OpenAiResponsesCompaction))
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        encode_openai_responses_body(request)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        decode_sse_stream(request, response, true)
    }
}

// =============================================================================
// Lenient Option Resolution & Validation
// =============================================================================

#[derive(Debug, Clone, Default)]
pub(crate) struct ResolvedOptions {
    pub store: Option<bool>,
    pub metadata: Option<Map<String, Value>>,
    pub safety_identifier: Option<String>,
    pub include_obfuscation: Option<bool>,
    pub top_logprobs: Option<u64>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub reasoning_summary: Option<String>,
    pub reasoning_mode: Option<String>,
    pub reasoning_context: Option<String>,
    pub include: Option<Vec<String>>,
    pub text_verbosity: Option<String>,
    pub service_tier: Option<String>,
    pub truncation: Option<String>,
    pub allowed_tools: Option<(Vec<String>, String)>,
    pub max_tool_calls: Option<u64>,
    pub parallel_tool_calls: Option<bool>,
}

pub(crate) fn resolve_options(native: &NativeOptions) -> ResolvedOptions {
    let mut out = ResolvedOptions {
        store: native.get("store").and_then(Value::as_bool),
        ..ResolvedOptions::default()
    };

    if let Some(Value::Object(map)) = native.get("metadata")
        && map.values().all(Value::is_string)
    {
        out.metadata = Some(map.clone());
    }

    out.safety_identifier = native
        .get("safetyIdentifier")
        .and_then(Value::as_str)
        .map(str::to_owned);

    if let Some(Value::Object(so)) = native.get("streamOptions")
        && let Some(inc) = so.get("includeObfuscation").and_then(Value::as_bool)
    {
        out.include_obfuscation = Some(inc);
    }

    if let Some(n) = native.get("topLogprobs").and_then(Value::as_u64)
        && n <= 20
    {
        out.top_logprobs = Some(n);
    }

    out.reasoning_effort = native
        .get("reasoningEffort")
        .and_then(Value::as_str)
        .map(ReasoningEffort::from);

    if let Some(s) = native.get("reasoningSummary").and_then(Value::as_str)
        && matches!(s, "auto" | "concise" | "detailed")
    {
        out.reasoning_summary = Some(s.to_owned());
    }

    out.reasoning_mode = native
        .get("reasoningMode")
        .and_then(Value::as_str)
        .map(str::to_owned);

    out.reasoning_context = native
        .get("reasoningContext")
        .and_then(Value::as_str)
        .map(str::to_owned);

    if let Some(Value::Array(arr)) = native.get("include")
        && arr.iter().all(Value::is_string)
        && !arr.is_empty()
    {
        out.include = Some(
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
        );
    }

    out.text_verbosity = native
        .get("textVerbosity")
        .and_then(Value::as_str)
        .map(str::to_owned);

    out.service_tier = native
        .get("serviceTier")
        .and_then(Value::as_str)
        .map(str::to_owned);

    if let Some(t) = native.get("truncation").and_then(Value::as_str)
        && matches!(t, "auto" | "disabled")
    {
        out.truncation = Some(t.to_owned());
    }

    if let Some(Value::Object(at)) = native.get("allowedTools")
        && let Some(Value::Array(names)) = at.get("toolNames")
        && names.iter().all(Value::is_string)
        && !names.is_empty()
    {
        let mode_valid = match at.get("mode") {
            None => Some("auto".to_owned()),
            Some(Value::String(m)) if matches!(m.as_str(), "auto" | "none" | "required") => {
                Some(m.clone())
            }
            _ => None,
        };
        if let Some(mode) = mode_valid {
            let list = names
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            out.allowed_tools = Some((list, mode));
        }
    }

    out.max_tool_calls = native.get("maxToolCalls").and_then(Value::as_u64);
    out.parallel_tool_calls = native.get("parallelToolCalls").and_then(Value::as_bool);

    out
}

fn validate_context_management(native: &NativeOptions) -> Result<Option<Vec<Value>>> {
    let Some(raw) = native.get("contextManagement") else {
        return Ok(None);
    };
    let Value::Array(items) = raw else {
        return Err(AiError::invalid_request(
            "Invalid contextManagement option: expected an array of compaction edits",
        ));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            return Err(AiError::invalid_request(
                "Invalid contextManagement entry: expected an object",
            ));
        };
        if obj.get("type").and_then(Value::as_str) != Some("compaction") {
            return Err(AiError::invalid_request(
                "Invalid contextManagement entry: `type` must be \"compaction\"",
            ));
        }
        let mut wire = Map::new();
        wire.insert("type".into(), Value::String("compaction".into()));
        if let Some(thresh) = obj.get("compactThreshold") {
            let Some(n) = thresh.as_u64().filter(|&n| n > 0) else {
                return Err(AiError::invalid_request(
                    "Invalid contextManagement entry: `compactThreshold` must be a positive integer",
                ));
            };
            wire.insert("compact_threshold".into(), Value::Number(n.into()));
        }
        out.push(Value::Object(wire));
    }
    Ok(Some(out))
}

/// The persistent reasoning deadline from the `experimental.persistentReasoning` native option.
pub(crate) fn persistent_reasoning_deadline(native: &NativeOptions) -> Result<Option<String>> {
    let Some(experimental) = native.get("experimental") else {
        return Ok(None);
    };
    let invalid = || {
        AiError::invalid_request(
            "Invalid experimental.persistentReasoning option: expected { deadline: string }",
        )
    };
    let Some(experimental) = experimental.as_object() else {
        return Err(invalid());
    };
    let Some(persistent) = experimental.get("persistentReasoning") else {
        return Ok(None);
    };
    persistent
        .get("deadline")
        .and_then(Value::as_str)
        .map(|deadline| Some(deadline.to_owned()))
        .ok_or_else(invalid)
}

// Persistent reasoning's timing items. Replays must keep them whole, ids included, or OpenAI rejects the history.
pub(crate) const PERSISTENT_ITEMS: [&str; 4] = [
    "reasoning_deadline",
    "current_time_reminder",
    "clock_call",
    "clock_call_output",
];

fn openai_supports_effort_updates(request: &Request) -> bool {
    if request.native.contains_key("contextManagement") {
        return false;
    }
    // Persistent reasoning sends no effort at all.
    if request
        .native
        .get("experimental")
        .and_then(|e| e.get("persistentReasoning"))
        .is_some_and(|v| !v.is_null())
    {
        return false;
    }
    if request.native.get("reasoningMode").and_then(Value::as_str) == Some("pro") {
        return false;
    }
    if request
        .http
        .body
        .as_ref()
        .and_then(|b| b.get("reasoning"))
        .and_then(|r| r.get("mode"))
        .and_then(Value::as_str)
        == Some("pro")
    {
        return false;
    }
    if let Some(override_flag) = request.model.capabilities().reasoning_updates() {
        return override_flag;
    }
    // GPT-6 and later default to `configuration_update` support.
    let id = request.model.id();
    let tail = id.rsplit('/').next().unwrap_or(id);
    let lower = tail.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("gpt-") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(major) = digits.parse::<u32>() {
            return major >= 6;
        }
    }
    false
}

fn is_hosted_tool(entry: &ToolEntry) -> bool {
    matches!(entry, ToolEntry::Tool(def) if def.native.is_some())
}

fn openai_declares_in_place(request: &Request) -> bool {
    !request.native.contains_key("contextManagement")
        && request
            .model
            .capabilities()
            .tool_updates()
            .contains(&ToolUpdateKind::Add)
}

// =============================================================================
// OpenAI Freeform (Custom Tools) — delegates to `protocols::openai_freeform`
// =============================================================================

pub(crate) fn resolve_freeform_tools(request: &Request) -> HashMap<String, CustomToolSpec> {
    let formats = request.model.capabilities().effective_freeform_tools();
    if formats.is_empty() {
        return HashMap::new();
    }
    let mut all_entries = request.tools.clone();
    for msg in &request.messages {
        if let Some(ch) = tools_update(msg) {
            all_entries.extend(ch.add.clone());
        }
    }
    flatten_tools(&all_entries)
        .into_iter()
        .filter_map(|tool| openai_freeform::resolve(&tool, formats).map(|spec| (tool.name, spec)))
        .collect()
}

// =============================================================================
// Request Lowering
// =============================================================================

fn lower_function_tool(protocol_name: &str, tool: &ToolDefinition) -> Result<Value> {
    if tool.native.is_some() {
        return Err(AiError::invalid_request(format!(
            "{protocol_name} does not support provider-native tool {}",
            tool.name
        )));
    }
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String("function".into()));
    obj.insert("name".into(), Value::String(tool.name.clone()));
    obj.insert(
        "description".into(),
        Value::String(tool.description.clone()),
    );
    obj.insert("parameters".into(), tool.input_schema.clone());
    obj.insert("strict".into(), Value::Bool(false));
    if tool.is_async == Some(true) {
        obj.insert("async".into(), Value::Bool(true));
    }
    Ok(Value::Object(obj))
}

fn lower_custom_tool(tool: &ToolDefinition, custom: &CustomToolSpec) -> Value {
    let format = match openai_freeform::grammar(custom) {
        Some(g) => json!({
            "type": "grammar",
            "syntax": g.syntax,
            "definition": g.definition,
        }),
        None => json!({ "type": "text" }),
    };
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String("custom".into()));
    obj.insert("name".into(), Value::String(tool.name.clone()));
    obj.insert(
        "description".into(),
        Value::String(openai_freeform::description(tool, custom)),
    );
    obj.insert("format".into(), format);
    if tool.is_async == Some(true) {
        obj.insert("async".into(), Value::Bool(true));
    }
    Value::Object(obj)
}

fn validate_openai_image_tool(native: &Map<String, Value>) -> Result<Value> {
    if native.get("type").and_then(Value::as_str) != Some("image_generation") {
        return Err(AiError::invalid_request(
            "OpenAI Responses image generation tool options are invalid",
        ));
    }
    let mut out = Map::new();
    out.insert("type".into(), Value::String("image_generation".into()));

    if let Some(v) = native.get("action") {
        let Some(s) = v
            .as_str()
            .filter(|s| matches!(*s, "auto" | "generate" | "edit"))
        else {
            return Err(AiError::invalid_request(
                "OpenAI Responses image generation tool options are invalid",
            ));
        };
        out.insert("action".into(), Value::String(s.to_owned()));
    }
    if let Some(v) = native.get("background") {
        let Some(s) = v
            .as_str()
            .filter(|s| matches!(*s, "auto" | "opaque" | "transparent"))
        else {
            return Err(AiError::invalid_request(
                "OpenAI Responses image generation tool options are invalid",
            ));
        };
        out.insert("background".into(), Value::String(s.to_owned()));
    }
    if let Some(v) = native.get("input_fidelity") {
        let Some(s) = v.as_str().filter(|s| matches!(*s, "low" | "high")) else {
            return Err(AiError::invalid_request(
                "OpenAI Responses image generation tool options are invalid",
            ));
        };
        out.insert("input_fidelity".into(), Value::String(s.to_owned()));
    }
    if let Some(v) = native.get("output_compression") {
        let Some(n) = v.as_u64().filter(|&n| n <= 100) else {
            return Err(AiError::invalid_request(
                "OpenAI Responses image generation tool options are invalid",
            ));
        };
        out.insert("output_compression".into(), Value::Number(n.into()));
    }
    if let Some(v) = native.get("output_format") {
        let Some(s) = v.as_str().filter(|s| matches!(*s, "png" | "jpeg" | "webp")) else {
            return Err(AiError::invalid_request(
                "OpenAI Responses image generation tool options are invalid",
            ));
        };
        out.insert("output_format".into(), Value::String(s.to_owned()));
    }
    if let Some(v) = native.get("partial_images") {
        let Some(n) = v.as_u64() else {
            return Err(AiError::invalid_request(
                "OpenAI Responses image generation tool options are invalid",
            ));
        };
        out.insert("partial_images".into(), Value::Number(n.into()));
    }
    if let Some(v) = native.get("quality") {
        let Some(s) = v
            .as_str()
            .filter(|s| matches!(*s, "auto" | "low" | "medium" | "high"))
        else {
            return Err(AiError::invalid_request(
                "OpenAI Responses image generation tool options are invalid",
            ));
        };
        out.insert("quality".into(), Value::String(s.to_owned()));
    }
    if let Some(v) = native.get("size") {
        let valid = v.as_str().is_some_and(|s| {
            if s == "auto" {
                return true;
            }
            if let Some((w, h)) = s.split_once('x') {
                return w.parse::<u32>().is_ok_and(|n| n > 0)
                    && h.parse::<u32>().is_ok_and(|n| n > 0);
            }
            false
        });
        if !valid {
            return Err(AiError::invalid_request(
                "OpenAI Responses image generation tool options are invalid",
            ));
        }
        out.insert("size".into(), v.clone());
    }
    Ok(Value::Object(out))
}

fn native_video_read_tool_input(tool: &ToolDefinition) -> Option<&Map<String, Value>> {
    let openai = tool.native.as_ref()?.get("openai")?.as_object()?;
    (openai.get("type").and_then(Value::as_str) == Some("video_read")).then_some(openai)
}

fn validate_openai_video_read_tool(native: &Map<String, Value>) -> Result<Value> {
    if native.get("execution").and_then(Value::as_str) != Some("server") {
        return Err(AiError::invalid_request(
            "OpenAI Responses video_read tool supports only server execution",
        ));
    }
    Ok(json!({ "type": "video_read", "execution": "server" }))
}

fn native_image_tool_input(tool: &ToolDefinition) -> Option<&Map<String, Value>> {
    let openai = tool.native.as_ref()?.get("openai")?.as_object()?;
    if openai.get("type").and_then(Value::as_str) == Some("image_generation") {
        Some(openai)
    } else {
        None
    }
}

pub(crate) fn lower_openai_tool_entry(
    entry: &ToolEntry,
    custom: &HashMap<String, CustomToolSpec>,
) -> Result<Value> {
    match entry {
        ToolEntry::Tool(def) => {
            if let Some(video) = native_video_read_tool_input(def) {
                return validate_openai_video_read_tool(video);
            }
            if let Some(img) = native_image_tool_input(def) {
                return validate_openai_image_tool(img);
            }
            if let Some(spec) = custom.get(&def.name) {
                return Ok(lower_custom_tool(def, spec));
            }
            lower_function_tool("OpenAI Responses", def)
        }
        ToolEntry::Namespace(ns) => {
            let desc = ns
                .description
                .clone()
                .unwrap_or_else(|| format!("Tools in the {} namespace.", ns.name));
            let leaves = flatten_tools(&ns.tools);
            let mut lowered = Vec::with_capacity(leaves.len());
            for leaf in &leaves {
                lowered.push(lower_function_tool("OpenAI Responses", leaf)?);
            }
            Ok(json!({
                "type": "namespace",
                "name": ns.name,
                "description": desc,
                "tools": lowered,
            }))
        }
    }
}

fn named_tool(name: &str, custom: &HashMap<String, CustomToolSpec>) -> Value {
    let kind = if custom.contains_key(name) {
        "custom"
    } else {
        "function"
    };
    json!({ "type": kind, "name": name })
}

fn allowed_tool_choice(
    options: &ResolvedOptions,
    custom: &HashMap<String, CustomToolSpec>,
) -> Option<Value> {
    let (names, mode) = options.allowed_tools.as_ref()?;
    let tools: Vec<Value> = names.iter().map(|n| named_tool(n, custom)).collect();
    Some(json!({
        "type": "allowed_tools",
        "mode": mode,
        "tools": tools,
    }))
}

fn lower_tool_choice_openai(
    choice: &ToolChoice,
    tools: &[ToolEntry],
    custom: &HashMap<String, CustomToolSpec>,
) -> Value {
    match choice {
        ToolChoice::Auto { .. } => Value::String("auto".into()),
        ToolChoice::None => Value::String("none".into()),
        ToolChoice::Required { .. } => Value::String("required".into()),
        ToolChoice::Tool { name, .. } => {
            let is_image = tools.iter().any(|entry| {
                matches!(entry, ToolEntry::Tool(def) if def.name == *name && native_image_tool_input(def).is_some())
            });
            if is_image {
                json!({ "type": "image_generation" })
            } else {
                named_tool(name, custom)
            }
        }
    }
}

fn valid_item_id(native: Option<&NativeMetadata>, key: &str) -> Option<String> {
    let id = native?.get(key)?.get("itemId")?.as_str()?;
    let pos = id.find('_')?;
    if pos > 0 && pos < id.len() - 1 {
        Some(id.to_owned())
    } else {
        None
    }
}

/// Strictly decode `MessageMetadata` (`itemId`, `status`, strict `phase`: `null | commentary | final_answer`).
#[derive(Debug, Default)]
struct DecodedMessageMetadata {
    item_id: Option<String>,
    status: Option<String>,
    phase: Option<Option<MessagePhase>>,
}

fn decode_message_metadata(
    native: Option<&NativeMetadata>,
    key: &str,
) -> Result<DecodedMessageMetadata> {
    let Some(map) = native.and_then(|m| m.get(key)) else {
        return Ok(DecodedMessageMetadata::default());
    };
    let mut out = DecodedMessageMetadata::default();
    if let Some(v) = map.get("itemId") {
        let Some(s) = v.as_str() else {
            return Err(AiError::invalid_request(
                "Invalid message metadata: `itemId` must be a string",
            ));
        };
        out.item_id = Some(s.to_owned());
    }
    if let Some(v) = map.get("status") {
        let Some(s) = v.as_str() else {
            return Err(AiError::invalid_request(
                "Invalid message metadata: `status` must be a string",
            ));
        };
        out.status = Some(s.to_owned());
    }
    if let Some(v) = map.get("phase") {
        if v.is_null() {
            out.phase = Some(None);
        } else {
            let phase: MessagePhase = serde_json::from_value(v.clone()).map_err(|_| {                AiError::invalid_request(format!(
                    "Invalid assistant message phase `{v}`: expected \"commentary\", \"final_answer\", or null"
                ))
            })?;
            out.phase = Some(Some(phase));
        }
    }
    Ok(out)
}

fn part_phase(native: Option<&NativeMetadata>, key: &str) -> Option<Option<MessagePhase>> {
    let val = native?.get(key)?.get("phase")?;
    if val.is_null() {
        return Some(None);
    }
    serde_json::from_value::<MessagePhase>(val.clone())
        .ok()
        .map(Some)
}

fn lower_media(
    part: &MediaPart,
    key: &str,
    protocol_name: &str,
    video_ref_provider: Option<&str>,
) -> Result<Value> {
    // A video uploaded through the Files API goes as a reference the `video_read` tool reads.
    if part
        .media
        .media_type
        .to_ascii_lowercase()
        .starts_with("video/")
        && let Some(file_id) = video_ref_provider.and_then(|p| part.media.provider_ref_id(p))
    {
        return Ok(json!({
            "type": "input_video_reference",
            "execution": "server",
            "file_id": file_id,
        }));
    }
    let detail = if let Some(raw) = part
        .native
        .as_ref()
        .and_then(|m| m.get(key))
        .and_then(|o| o.get("detail"))
    {
        let Some(s) = raw.as_str() else {
            return Err(AiError::invalid_request(
                "Invalid image/file detail metadata: expected a string",
            ));
        };
        Some(s.to_owned())
    } else {
        None
    };

    let mime = part.media.media_type.to_ascii_lowercase();
    // Inline audio goes as an `input_audio` data URL; headerless PCM also needs its sample rate.
    if mime.starts_with("audio/")
        && let Some(data_url) = part.media.inline_data_url()
    {
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("input_audio".into()));
        obj.insert("audio_url".into(), Value::String(data_url));
        if mime == "audio/pcm" {
            let mut format = Map::new();
            format.insert("type".into(), Value::String("audio/pcm".into()));
            if let Some(rate) = part.media.info().and_then(|info| info.sample_rate) {
                format.insert("sample_rate".into(), json!(rate));
            }
            obj.insert("format".into(), Value::Object(format));
        }
        return Ok(Value::Object(obj));
    }

    let is_url = matches!(part.media.source, MediaSource::Url { .. });
    let location = part.media.wire_url().ok_or_else(|| {
        AiError::invalid_request(format!(
            "{protocol_name} requires inline media (bytes or base64) or a URL"
        ))
    })?;

    if mime.starts_with("image/") {
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("input_image".into()));
        obj.insert("image_url".into(), Value::String(location));
        obj.insert(
            "detail".into(),
            Value::String(detail.unwrap_or_else(|| "auto".into())),
        );
        return Ok(Value::Object(obj));
    }

    if mime.starts_with("video/") {
        return Ok(json!({
            "type": "input_video",
            "video_url": location,
        }));
    }

    let mut obj = Map::new();
    obj.insert("type".into(), Value::String("input_file".into()));
    if is_url {
        obj.insert("file_url".into(), Value::String(location));
        if let Some(d) = detail {
            obj.insert("detail".into(), Value::String(d));
        }
    } else {
        let filename = part.filename.clone().unwrap_or_else(|| {
            if mime == "application/pdf" {
                "document.pdf".into()
            } else {
                "file".into()
            }
        });
        obj.insert("filename".into(), Value::String(filename));
        if let Some(d) = detail {
            obj.insert("detail".into(), Value::String(d));
        }
        obj.insert("file_data".into(), Value::String(location));
    }
    Ok(Value::Object(obj))
}

fn tool_file_to_media_part(
    uri: Option<&str>,
    data: Option<&str>,
    mime: &str,
    filename: Option<&str>,
) -> MediaPart {
    let asset = if let Some(u) = uri {
        if let Some(parsed) = MediaAsset::parse_data_url(u) {
            parsed
        } else {
            MediaAsset::from_url(u).media_type(mime)
        }
    } else if let Some(d) = data {
        MediaAsset::from_base64(d, mime)
    } else {
        MediaAsset::from_base64("", mime)
    };
    let mut part = MediaPart::new(asset);
    if let Some(f) = filename {
        part.filename = Some(f.to_owned());
    }
    part
}

fn lower_tool_result_content_item(
    item: &ToolResultContentPart,
    key: &str,
    protocol_name: &str,
    video_ref_provider: Option<&str>,
) -> Result<Value> {
    match item {
        ToolResultContentPart::Text { text } => Ok(json!({
            "type": "input_text",
            "text": text,
        })),
        ToolResultContentPart::File {
            uri,
            data,
            mime,
            filename,
        } => {
            let media_part =
                tool_file_to_media_part(uri.as_deref(), data.as_deref(), mime, filename.as_deref());
            lower_media(&media_part, key, protocol_name, video_ref_provider)
        }
    }
}

fn lower_tool_result_output(
    part: &ToolResultPart,
    key: &str,
    protocol_name: &str,
    video_ref_provider: Option<&str>,
) -> Result<Value> {
    match &part.result {
        ToolResultValue::Content { value } => {
            let mut items = Vec::with_capacity(value.len());
            for item in value {
                items.push(lower_tool_result_content_item(
                    item,
                    key,
                    protocol_name,
                    video_ref_provider,
                )?);
            }
            Ok(Value::Array(items))
        }
        _ => Ok(Value::String(tool_result_text(part))),
    }
}

fn lower_reasoning_part(part: &ReasoningPart, key: &str) -> Option<Map<String, Value>> {
    let metadata = part.native.as_ref()?.get(key)?;
    let id = valid_item_id(part.native.as_ref(), key);
    let encrypted = match metadata.get("reasoningEncryptedContent") {
        Some(Value::String(s)) => Some(Value::String(s.clone())),
        Some(Value::Null) => Some(Value::Null),
        _ => None,
    };
    let has_encrypted = matches!(&encrypted, Some(Value::String(s)) if !s.is_empty());
    if part.text.is_empty() && !has_encrypted {
        return None;
    }
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String("reasoning".into()));
    if let Some(id) = id {
        obj.insert("id".into(), Value::String(id));
    }
    let summary = if !part.text.is_empty() {
        vec![json!({ "type": "summary_text", "text": part.text })]
    } else {
        Vec::new()
    };
    obj.insert("summary".into(), Value::Array(summary));
    if let Some(enc) = encrypted {
        obj.insert("encrypted_content".into(), enc);
    }
    Some(obj)
}

fn is_common_hosted_tool_item(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let Some(ty) = obj.get("type").and_then(Value::as_str) else {
        return false;
    };
    if obj.get("id").and_then(Value::as_str).is_none() {
        return false;
    }
    matches!(
        ty,
        "web_search_call" | "file_search_call" | "code_interpreter_call" | "mcp_call"
    )
}

fn is_openai_hosted_tool_item(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let Some(ty) = obj.get("type").and_then(Value::as_str) else {
        return false;
    };
    if obj.get("id").and_then(Value::as_str).is_none() {
        return false;
    }
    let has = |field: &str| obj.get(field).and_then(Value::as_str).is_some();
    match ty {
        "computer_call" | "web_search_preview_call" | "image_generation_call" => true,
        "reasoning_deadline" => has("deadline"),
        "current_time_reminder" => has("current_time"),
        "clock_call" | "clock_call_output" => has("call_id"),
        "video_metadata_call"
        | "video_metadata_call_output"
        | "video_read_call"
        | "video_read_call_output" => obj.get("call_id").and_then(Value::as_str).is_some(),
        _ => false,
    }
}

struct ToolChangeLoweringState<'a> {
    declared: bool,
    unavailable: Vec<String>,
    custom: &'a HashMap<String, CustomToolSpec>,
}

impl<'a> ToolChangeLoweringState<'a> {
    fn lower(&mut self, changes: &ToolChanges) -> Result<Vec<Value>> {
        let added_names: HashSet<&str> = changes.add.iter().map(ToolEntry::name).collect();
        self.unavailable
            .retain(|name| !added_names.contains(name.as_str()));

        let mut out = Vec::new();
        if self.declared && !changes.add.is_empty() {
            let mut lines = vec![
                "Tool update: the tools below are added to the ones you already have. Earlier tools stay available unless marked unavailable, and a tool declared again replaces its earlier definition.".to_owned(),
            ];
            if !self.unavailable.is_empty() {
                lines.push(format!(
                    "Still unavailable: {}.",
                    self.unavailable.join(", ")
                ));
            }
            out.push(json!({
                "type": "message",
                "role": "developer",
                "content": lines.join("\n"),
            }));
        }
        if !changes.add.is_empty() {
            let mut lowered = Vec::with_capacity(changes.add.len());
            for entry in &changes.add {
                lowered.push(lower_openai_tool_entry(entry, self.custom)?);
            }
            out.push(json!({
                "type": "additional_tools",
                "role": "developer",
                "tools": lowered,
            }));
            self.declared = true;
        }
        if !changes.remove.is_empty() {
            for name in &changes.remove {
                if !self.unavailable.contains(name) {
                    self.unavailable.push(name.clone());
                }
            }
            out.push(json!({
                "type": "message",
                "role": "developer",
                "content": format!(
                    "These tools are no longer available. Do not call them: {}.",
                    changes.remove.join(", ")
                ),
            }));
        }
        Ok(out)
    }
}

pub(crate) fn lower_conversation(
    request: &Request,
    is_openai: bool,
    declared_in_place: bool,
    custom: &HashMap<String, CustomToolSpec>,
) -> Result<Vec<Value>> {
    let mut input: Vec<Value> = Vec::new();
    let protocol_name = if is_openai {
        "OpenAI Responses"
    } else {
        "Open Responses"
    };

    // System prompt leads `input` as a developer message so GPT-6.2 caches it.
    if !request.system.is_empty() {
        let joined = request
            .system
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.is_empty() {
            input.push(json!({
                "type": "message",
                "role": "developer",
                "content": joined,
            }));
        }
    }

    let key = request.model.metadata_key();
    let video_ref_provider = is_openai.then(|| request.model.provider().as_ref());
    let pending_commentary_rejected = crate::protocols::shared::served_by_meta(request);
    let async_enabled = is_openai && request.model.capabilities().async_tools();
    let running_calls: HashSet<&str> = request
        .messages
        .iter()
        .filter_map(|m| match m {
            Message::Tool(tm) => Some(tm.content.as_slice()),
            _ => None,
        })
        .flatten()
        .filter(|p| p.running == Some(true))
        .map(|p| p.id.as_str())
        .collect();

    let mut tool_changes_state = ToolChangeLoweringState {
        declared: declared_in_place,
        unavailable: Vec::new(),
        custom,
    };

    for message in &request.messages {
        match message {
            Message::System(sys) => {
                if let Some(eff) = effort_update(message) {
                    if input
                        .last()
                        .and_then(|v| v.get("type"))
                        .and_then(Value::as_str)
                        == Some("configuration_update")
                    {
                        input.pop();
                    }
                    let effort_str = eff
                        .effort
                        .as_ref()
                        .map(ReasoningEffort::as_str)
                        .unwrap_or(DEFAULT_EFFORT);
                    input.push(json!({
                        "type": "configuration_update",
                        "reasoning": { "effort": effort_str },
                    }));
                    continue;
                }
                if let Some(changes) = &sys.tools
                    && is_openai
                {
                    input.extend(tool_changes_state.lower(changes)?);
                    if sys.content.is_empty() {
                        continue;
                    }
                }
                let joined = sys
                    .content
                    .iter()
                    .map(|p| p.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                input.push(json!({
                    "type": "message",
                    "role": "developer",
                    "content": joined,
                }));
            }
            Message::User(um) => {
                let meta = decode_message_metadata(um.native.as_ref(), key)?;
                let mut content = Vec::with_capacity(um.content.len());
                for part in &um.content {
                    match part {
                        UserContentPart::Text(t) => {
                            content.push(json!({ "type": "input_text", "text": t.text }));
                        }
                        UserContentPart::Media(m) => {
                            content.push(lower_media(m, key, protocol_name, video_ref_provider)?);
                        }
                    }
                }
                if !content.is_empty() {
                    let mut obj = Map::new();
                    obj.insert("type".into(), Value::String("message".into()));
                    obj.insert("role".into(), Value::String("user".into()));
                    obj.insert("content".into(), Value::Array(content));
                    if let Some(id) = meta.item_id {
                        obj.insert("id".into(), Value::String(id));
                    }
                    if let Some(status) = meta.status {
                        obj.insert("status".into(), Value::String(status));
                    }
                    input.push(Value::Object(obj));
                }
            }
            Message::Assistant(am) => {
                let meta = decode_message_metadata(am.native.as_ref(), key)?;
                let mut text_buf: Vec<&TextPart> = Vec::new();
                let mut reasoning_indices: HashMap<String, usize> = HashMap::new();
                let mut hosted_items_seen: HashSet<String> = HashSet::new();
                let mut called_tool = false;

                let flush_text =
                    |buf: &mut Vec<&TextPart>, input: &mut Vec<Value>, called_tool: bool| {
                        if buf.is_empty() {
                            return;
                        }
                        struct Group<'a> {
                            id: Option<String>,
                            phase: Option<Option<MessagePhase>>,
                            parts: Vec<&'a TextPart>,
                        }
                        let mut groups: Vec<Group<'_>> = Vec::new();
                        for part in buf.drain(..) {
                            let id = valid_item_id(part.native.as_ref(), key)
                                .or_else(|| meta.item_id.clone());
                            let declared = part_phase(part.native.as_ref(), key).or(meta.phase);
                            let phase = if called_tool
                                && declared == Some(Some(MessagePhase::Commentary))
                                && pending_commentary_rejected
                            {
                                None
                            } else {
                                declared
                            };
                            if let Some(last) = groups.last_mut()
                                && last.id == id
                                && last.phase == phase
                            {
                                last.parts.push(part);
                            } else {
                                groups.push(Group {
                                    id,
                                    phase,
                                    parts: vec![part],
                                });
                            }
                        }
                        for group in groups {
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String("message".into()));
                            if let Some(id) = group.id {
                                obj.insert("id".into(), Value::String(id));
                            }
                            obj.insert("role".into(), Value::String("assistant".into()));
                            obj.insert("status".into(), Value::String("completed".into()));
                            let content: Vec<Value> = group
                                .parts
                                .into_iter()
                                .map(|p| json!({ "type": "output_text", "text": p.text }))
                                .collect();
                            obj.insert("content".into(), Value::Array(content));
                            if let Some(phase_opt) = group.phase {
                                match phase_opt {
                                    Some(p) => {
                                        obj.insert(
                                            "phase".into(),
                                            Value::String(p.as_str().to_owned()),
                                        );
                                    }
                                    None => {
                                        obj.insert("phase".into(), Value::Null);
                                    }
                                }
                            }
                            input.push(Value::Object(obj));
                        }
                    };

                for part in &am.content {
                    match part {
                        AssistantContentPart::Compaction(cp) => {
                            flush_text(&mut text_buf, &mut input, called_tool);
                            let provider_matches = cp
                                .provider
                                .as_deref()
                                .is_some_and(|p| p == request.model.provider());
                            let Some(encrypted) = cp.encrypted_data().filter(|_| provider_matches)
                            else {
                                return Err(AiError::invalid_request(
                                    "Compaction state must be replayed to its originating provider and API",
                                ));
                            };
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String("compaction".into()));
                            if let Some(id) = &cp.id {
                                obj.insert("id".into(), Value::String(id.clone()));
                            }
                            obj.insert(
                                "encrypted_content".into(),
                                Value::String(encrypted.to_owned()),
                            );
                            input.push(Value::Object(obj));
                        }
                        AssistantContentPart::Text(t) => {
                            text_buf.push(t);
                        }
                        AssistantContentPart::Reasoning(r) => {
                            flush_text(&mut text_buf, &mut input, called_tool);
                            let Some(rs) = lower_reasoning_part(r, key) else {
                                continue;
                            };
                            if let Some(Value::String(id)) = rs.get("id")
                                && let Some(&existing_idx) = reasoning_indices.get(id)
                                && let Some(Value::Object(existing)) = input.get_mut(existing_idx)
                            {
                                if let (Some(Value::Array(dst_sum)), Some(Value::Array(src_sum))) =
                                    (existing.get_mut("summary"), rs.get("summary"))
                                {
                                    dst_sum.extend(src_sum.iter().cloned());
                                }
                                if let Some(Value::String(enc)) = rs.get("encrypted_content") {
                                    existing.insert(
                                        "encrypted_content".into(),
                                        Value::String(enc.clone()),
                                    );
                                }
                                continue;
                            }
                            if let Some(Value::String(id)) = rs.get("id") {
                                reasoning_indices.insert(id.clone(), input.len());
                            }
                            input.push(Value::Object(rs));
                        }
                        AssistantContentPart::ToolCall(call) => {
                            flush_text(&mut text_buf, &mut input, called_tool);
                            if call.provider_executed == Some(true) {
                                continue;
                            }
                            let spec = if call.namespace.is_none() {
                                custom.get(&call.name)
                            } else {
                                None
                            };
                            let is_async = async_enabled
                                && (call
                                    .native
                                    .as_ref()
                                    .and_then(|m| m.get(key))
                                    .and_then(|o| o.get("async"))
                                    .and_then(Value::as_bool)
                                    == Some(true)
                                    || running_calls.contains(call.id.as_str()));
                            input.push(lower_tool_call(call, key, spec, is_async));
                            called_tool = true;
                        }
                        AssistantContentPart::ToolResult(tr)
                            if tr.provider_executed == Some(true) =>
                        {
                            flush_text(&mut text_buf, &mut input, called_tool);
                            let id = valid_item_id(tr.native.as_ref(), key);
                            let restored = match &tr.result {
                                ToolResultValue::Json { value }
                                    if is_common_hosted_tool_item(value)
                                        || (is_openai && is_openai_hosted_tool_item(value)) =>
                                {
                                    Some(value)
                                }
                                _ => None,
                            };
                            if let (Some(item_id), Some(hosted)) = (id.as_deref(), restored)
                                && hosted.get("id").and_then(Value::as_str) == Some(item_id)
                            {
                                if hosted_items_seen.insert(item_id.to_owned()) {
                                    input.push(hosted.clone());
                                }
                                continue;
                            }
                            let content_items = match &tr.result {
                                ToolResultValue::Content { value } => {
                                    let mut items = Vec::with_capacity(value.len());
                                    for item in value {
                                        items.push(lower_tool_result_content_item(
                                            item,
                                            key,
                                            protocol_name,
                                            video_ref_provider,
                                        )?);
                                    }
                                    items
                                }
                                _ => vec![json!({
                                    "type": "input_text",
                                    "text": tool_result_text(tr),
                                })],
                            };
                            input.push(json!({
                                "type": "message",
                                "role": "user",
                                "content": content_items,
                            }));
                        }
                        AssistantContentPart::Media(m) => {
                            flush_text(&mut text_buf, &mut input, called_tool);
                            input.push(json!({
                                "type": "message",
                                "role": "user",
                                "content": [lower_media(m, key, protocol_name, video_ref_provider)?],
                            }));
                        }
                        AssistantContentPart::ToolResult(_) | AssistantContentPart::Effort(_) => {
                            return Err(AiError::invalid_request(format!(
                                "{protocol_name} does not support this assistant content part"
                            )));
                        }
                    }
                }
                flush_text(&mut text_buf, &mut input, called_tool);
            }
            Message::Tool(tm) => {
                for part in &tm.content {
                    if part.running == Some(true) {
                        continue;
                    }
                    let is_custom = part.namespace.is_none() && custom.contains_key(&part.name);
                    let output =
                        lower_tool_result_output(part, key, protocol_name, video_ref_provider)?;
                    input.push(json!({
                        "type": if is_custom { "custom_tool_call_output" } else { "function_call_output" },
                        "call_id": part.id,
                        "output": output,
                    }));
                }
            }
        }
    }

    Ok(input)
}

fn lower_tool_call(
    call: &ToolCallPart,
    key: &str,
    custom: Option<&CustomToolSpec>,
    is_async: bool,
) -> Value {
    let id = if openai_freeform::keeps_item_id(call.native.as_ref(), key, custom.is_some()) {
        valid_item_id(call.native.as_ref(), key)
    } else {
        None
    };
    let mut obj = Map::new();
    if let Some(spec) = custom {
        obj.insert("type".into(), Value::String("custom_tool_call".into()));
        if let Some(id) = id {
            obj.insert("id".into(), Value::String(id));
        }
        obj.insert("call_id".into(), Value::String(call.id.clone()));
        obj.insert("name".into(), Value::String(call.name.clone()));
        let saved_header = call
            .native
            .as_ref()
            .and_then(|m| m.get(key))
            .and_then(|o| o.get("header"))
            .and_then(Value::as_str);
        obj.insert(
            "input".into(),
            Value::String(openai_freeform::to_raw(spec, &call.input, saved_header)),
        );
        obj.insert("status".into(), Value::String("completed".into()));
    } else {
        obj.insert("type".into(), Value::String("function_call".into()));
        if let Some(id) = id {
            obj.insert("id".into(), Value::String(id));
        }
        obj.insert("call_id".into(), Value::String(call.id.clone()));
        obj.insert("name".into(), Value::String(call.name.clone()));
        if let Some(ns) = &call.namespace {
            obj.insert("namespace".into(), Value::String(ns.clone()));
        }
        let args = if call.input.is_null() {
            "{}".to_owned()
        } else {
            serde_json::to_string(&call.input).unwrap_or_else(|_| "{}".into())
        };
        obj.insert("arguments".into(), Value::String(args));
        obj.insert("status".into(), Value::String("completed".into()));
    }
    if is_async {
        obj.insert("async".into(), Value::Bool(true));
    }
    Value::Object(obj)
}

pub(crate) fn insert_generation_fields(
    body: &mut Map<String, Value>,
    request: &Request,
    options: &ResolvedOptions,
    include_stream: bool,
    include_openai_reasoning: bool,
) {
    if include_stream {
        body.insert("stream".into(), Value::Bool(true));
    }
    if let Some(max) = request.max_tokens {
        body.insert("max_output_tokens".into(), Value::Number(max.into()));
    }
    if let Some(temp) = request.temperature.and_then(json_number_f64) {
        body.insert("temperature".into(), temp);
    }
    if let Some(top_p) = request.top_p.and_then(json_number_f64) {
        body.insert("top_p".into(), top_p);
    }
    if let Some(pp) = request.presence_penalty.and_then(json_number_f64) {
        body.insert("presence_penalty".into(), pp);
    }
    if let Some(fp) = request.frequency_penalty.and_then(json_number_f64) {
        body.insert("frequency_penalty".into(), fp);
    }
    if let Some(store) = options.store {
        body.insert("store".into(), Value::Bool(store));
    }
    if let Some(meta) = &options.metadata {
        body.insert("metadata".into(), Value::Object(meta.clone()));
    }
    if let Some(safety) = &options.safety_identifier {
        body.insert("safety_identifier".into(), Value::String(safety.clone()));
    }
    if let Some(inc_obf) = options.include_obfuscation {
        body.insert(
            "stream_options".into(),
            json!({ "include_obfuscation": inc_obf }),
        );
    }
    if let Some(tl) = options.top_logprobs {
        body.insert("top_logprobs".into(), Value::Number(tl.into()));
    }
    if let Some(cache_key) = prompt_cache_key(request) {
        body.insert("prompt_cache_key".into(), Value::String(cache_key));
    }
    if let Some(include) = &options.include {
        body.insert(
            "include".into(),
            Value::Array(include.iter().map(|s| Value::String(s.clone())).collect()),
        );
    }

    let mut reasoning = Map::new();
    if let Some(effort) = &options.reasoning_effort {
        reasoning.insert("effort".into(), Value::String(effort.as_str().to_owned()));
    }
    if let Some(summary) = &options.reasoning_summary {
        reasoning.insert("summary".into(), Value::String(summary.clone()));
    }
    if include_openai_reasoning {
        if let Some(mode) = &options.reasoning_mode {
            reasoning.insert("mode".into(), Value::String(mode.clone()));
        }
        if let Some(ctx) = &options.reasoning_context {
            reasoning.insert("context".into(), Value::String(ctx.clone()));
        }
    }
    if !reasoning.is_empty() {
        body.insert("reasoning".into(), Value::Object(reasoning));
    }

    if let Some(verbosity) = &options.text_verbosity {
        body.insert("text".into(), json!({ "verbosity": verbosity }));
    }
    if let Some(tier) = &options.service_tier {
        body.insert("service_tier".into(), Value::String(tier.clone()));
    }
    if let Some(max_calls) = options.max_tool_calls {
        body.insert("max_tool_calls".into(), Value::Number(max_calls.into()));
    }
    let parallel = options.parallel_tool_calls.or_else(|| {
        request
            .tool_choice
            .as_ref()
            .and_then(ToolChoice::parallel_tool_use_disabled)
            .map(|disabled| !disabled)
    });
    if let Some(p) = parallel {
        body.insert("parallel_tool_calls".into(), Value::Bool(p));
    }
    if let Some(trunc) = &options.truncation {
        body.insert("truncation".into(), Value::String(trunc.clone()));
    }
}

pub(crate) fn encode_openai_responses_body(request: &Request) -> Result<Map<String, Value>> {
    let management = validate_context_management(&request.native)?;
    let persistent = persistent_reasoning_deadline(&request.native)?;
    let mut options = resolve_options(&request.native);
    if persistent.is_some() && options.truncation.as_deref() == Some("auto") {
        return Err(AiError::invalid_request(
            "OpenAI persistent reasoning requires truncation: \"disabled\"",
        ));
    }
    let (updated_req, resolved_effort) =
        resolve_effort_updates(request, options.reasoning_effort.clone());
    // Persistent reasoning replaces the effort: OpenAI rejects a request that sets both.
    options.reasoning_effort = resolved_effort.filter(|_| persistent.is_none());

    let custom = resolve_freeform_tools(&updated_req);

    // Leading tool layout: top-level `tools` or leading `additional_tools` item when model adds tools in place.
    let in_place = openai_declares_in_place(&updated_req);
    let mut head_items: Vec<Value> = Vec::new();
    let mut top_tools: Vec<Value> = Vec::new();
    if in_place {
        let mut declared_tools = Vec::new();
        for entry in &updated_req.tools {
            if is_hosted_tool(entry) {
                top_tools.push(lower_openai_tool_entry(entry, &custom)?);
            } else {
                declared_tools.push(lower_openai_tool_entry(entry, &custom)?);
            }
        }
        if !declared_tools.is_empty() {
            head_items.push(json!({
                "type": "additional_tools",
                "role": "developer",
                "tools": declared_tools,
            }));
        }
    } else {
        for entry in &updated_req.tools {
            top_tools.push(lower_openai_tool_entry(entry, &custom)?);
        }
    }

    let mut conversation = lower_conversation(&updated_req, true, !head_items.is_empty(), &custom)?;
    // OpenAI treats a history holding timing items as persistent, so they go only while it stays on.
    if persistent.is_none() {
        conversation.retain(|item| {
            !item
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|ty| PERSISTENT_ITEMS.contains(&ty))
        });
    }
    let mut input = head_items;
    if crate::protocols::shared::served_by_meta(request) {
        input.extend(crate::protocols::shared::attach_tool_media(conversation));
    } else {
        input.extend(conversation);
    }

    let mut body = Map::new();
    body.insert(
        "model".into(),
        Value::String(request.model.id().as_str().to_owned()),
    );
    body.insert("input".into(), Value::Array(input));
    insert_generation_fields(&mut body, &updated_req, &options, true, true);
    if let Some(deadline) = &persistent {
        if let Value::Object(reasoning) = body
            .entry("reasoning")
            .or_insert_with(|| Value::Object(Map::new()))
        {
            reasoning.insert(
                "experimental".into(),
                json!({ "persistent": { "deadline": deadline } }),
            );
        }
        // Persistent reasoning requires OpenAI's hosted clock.
        top_tools.push(json!({ "type": "clock" }));
    }
    let ttl = updated_req
        .cache
        .as_ref()
        .and_then(crate::schema::options::CachePolicy::ttl)
        .map(crate::schema::options::format_cache_ttl);
    apply_openai_request_ttl(ttl.as_deref(), &mut body);

    if let Some(edits) = management {
        body.insert("context_management".into(), Value::Array(edits));
    }
    if !top_tools.is_empty() {
        body.insert("tools".into(), Value::Array(top_tools));
    }
    if !updated_req.tools.is_empty() || adds_tools(&updated_req) {
        if let Some(tc) = allowed_tool_choice(&options, &custom) {
            body.insert("tool_choice".into(), tc);
        } else if let Some(choice) = &updated_req.tool_choice {
            body.insert(
                "tool_choice".into(),
                lower_tool_choice_openai(choice, &updated_req.tools, &custom),
            );
        }
    }

    Ok(body)
}

// =============================================================================
// Stream Parsing (SSE & WebSocket)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SummaryStatus {
    Active,
    CanConclude,
    Concluded,
}

struct ReasoningStreamItem {
    encrypted_content: Option<String>,
    summary_parts: BTreeMap<u64, SummaryStatus>,
    text: ReasoningText,
}

struct PendingTool {
    id: String,
    name: String,
    namespace: Option<String>,
    input: String,
    native: Option<NativeMetadata>,
    is_custom: bool,
}

pub(crate) struct ResponsesParser {
    provider: crate::schema::ids::ProviderId,
    adapter_id: &'static str,
    adapter_name: &'static str,
    metadata_key: String,
    is_openai: bool,
    custom: HashMap<String, CustomToolSpec>,
    started: bool,
    refused: bool,
    open_text: Vec<String>,
    open_reasoning: Vec<String>,
    output_items: HashMap<u64, String>,
    message: Option<(String, Option<Option<MessagePhase>>)>,
    reasoning_items: HashMap<String, ReasoningStreamItem>,
    tools: BTreeMap<String, PendingTool>,
    tool_order: Vec<String>,
    completed_compactions: HashSet<String>,
    has_function_call: bool,
    finished: bool,
}

impl ResponsesParser {
    pub(crate) fn new(request: &Request, is_openai: bool) -> Self {
        Self {
            provider: request.model.provider().to_owned(),
            adapter_id: if is_openai {
                OPENAI_RESPONSES_ADAPTER
            } else {
                "open-responses"
            },
            adapter_name: if is_openai {
                "OpenAI Responses"
            } else {
                "Open Responses"
            },
            metadata_key: request.model.metadata_key().to_owned(),
            is_openai,
            custom: resolve_freeform_tools(request),
            started: false,
            refused: false,
            open_text: Vec::new(),
            open_reasoning: Vec::new(),
            output_items: HashMap::new(),
            message: None,
            reasoning_items: HashMap::new(),
            tools: BTreeMap::new(),
            tool_order: Vec::new(),
            completed_compactions: HashSet::new(),
            has_function_call: false,
            finished: false,
        }
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.finished
    }

    fn native_meta(&self, fields: Map<String, Value>) -> NativeMetadata {
        let mut outer = BTreeMap::new();
        outer.insert(self.metadata_key.clone(), fields);
        outer
    }

    fn event_err(&self, message: impl Into<String>, body: Option<String>) -> AiError {
        AiError::invalid_output(self.adapter_id, message, body)
    }

    fn resolve_item_id(
        &self,
        item: &Map<String, Value>,
        output_index: Option<u64>,
    ) -> Result<String> {
        if let Some(idx) = output_index
            && let Some(existing) = self.output_items.get(&idx)
        {
            return Ok(existing.clone());
        }
        if let Some(raw_id) = item.get("id") {
            if let Some(s) = raw_id.as_str() {
                return Ok(s.to_owned());
            }
            if !raw_id.is_null() {
                return Err(self.event_err("Output item `id` must be a string", None));
            }
        }
        let ty = item.get("type").and_then(Value::as_str).unwrap_or("item");
        let prefix = match ty {
            "message" => "msg",
            "reasoning" => "rs",
            "function_call" => "fc",
            "custom_tool_call" => "ctc",
            "compaction" => "cmp",
            _ => "item",
        };
        Ok(mint_item_id(prefix))
    }

    fn resolve_event_item_id(&self, obj: &Map<String, Value>) -> Result<Option<String>> {
        let Some(raw) = obj.get("item_id") else {
            return Ok(None);
        };
        // Kept strict: item_id on item-scoped events must be a string, never null/non-string.
        let Some(s) = raw.as_str() else {
            return Err(self.event_err("Stream event `item_id` must be a string", None));
        };
        let output_index = obj.get("output_index").and_then(Value::as_u64);
        if let Some(idx) = output_index
            && let Some(registered) = self.output_items.get(&idx)
        {
            return Ok(Some(registered.clone()));
        }
        Ok(Some(s.to_owned()))
    }

    fn text_start(
        &mut self,
        events: &mut Vec<StreamEvent>,
        id: &str,
        native: Option<NativeMetadata>,
    ) {
        if self.open_text.iter().any(|x| x == id) {
            return;
        }
        self.started = true;
        events.push(StreamEvent::TextStart(TextStartEvent {
            id: id.to_owned(),
            native,
        }));
        self.open_text.push(id.to_owned());
    }

    fn text_delta(
        &mut self,
        events: &mut Vec<StreamEvent>,
        id: &str,
        text: &str,
        native: Option<NativeMetadata>,
    ) {
        self.text_start(events, id, native);
        events.push(StreamEvent::TextDelta(TextDeltaEvent {
            id: id.to_owned(),
            text: text.to_owned(),
            native: None,
        }));
    }

    fn text_end(
        &mut self,
        events: &mut Vec<StreamEvent>,
        id: &str,
        native: Option<NativeMetadata>,
        text: Option<String>,
    ) {
        let Some(pos) = self.open_text.iter().position(|x| x == id) else {
            return;
        };
        self.started = true;
        self.open_text.remove(pos);
        events.push(StreamEvent::TextEnd(TextEndEvent {
            id: id.to_owned(),
            text,
            native,
        }));
    }

    fn reasoning_start(
        &mut self,
        events: &mut Vec<StreamEvent>,
        id: &str,
        native: Option<NativeMetadata>,
    ) {
        if self.open_reasoning.iter().any(|x| x == id) {
            return;
        }
        self.started = true;
        events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
            id: id.to_owned(),
            native,
        }));
        self.open_reasoning.push(id.to_owned());
    }

    fn reasoning_delta(&mut self, events: &mut Vec<StreamEvent>, id: &str, text: &str) {
        self.reasoning_start(events, id, None);
        events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
            id: id.to_owned(),
            text: text.to_owned(),
            native: None,
        }));
    }

    fn reasoning_end(
        &mut self,
        events: &mut Vec<StreamEvent>,
        id: &str,
        native: Option<NativeMetadata>,
        text: Option<String>,
    ) {
        let Some(pos) = self.open_reasoning.iter().position(|x| x == id) else {
            return;
        };
        self.started = true;
        self.open_reasoning.remove(pos);
        events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
            id: id.to_owned(),
            text,
            native,
        }));
    }

    fn on_output_text_delta(&mut self, events: &mut Vec<StreamEvent>, id: &str, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let Some((msg_id, phase)) = &self.message else {
            return;
        };
        if msg_id != id {
            return;
        }
        let mut fields = Map::new();
        fields.insert("itemId".into(), Value::String(id.to_owned()));
        if let Some(p) = phase {
            match p {
                Some(mp) => {
                    fields.insert("phase".into(), Value::String(mp.as_str().to_owned()));
                }
                None => {
                    fields.insert("phase".into(), Value::Null);
                }
            }
        }
        let meta = self.native_meta(fields);
        self.text_delta(events, id, delta, Some(meta));
    }

    fn on_output_text_done(&mut self, events: &mut Vec<StreamEvent>, id: &str, text: Option<&str>) {
        if self.message.as_ref().is_some_and(|(mid, _)| mid == id) {
            if self.open_text.iter().any(|x| x == id) {
                return;
            }
            if let Some(t) = text {
                self.on_output_text_delta(events, id, t);
            }
            return;
        }
        self.text_end(events, id, None, None);
    }

    fn start_reasoning_summary_part(
        &mut self,
        events: &mut Vec<StreamEvent>,
        item_id: &str,
        index: u64,
    ) {
        if index == 0 {
            return;
        }
        let (encrypted, to_close, mut correction) = {
            let Some(item) = self.reasoning_items.get_mut(item_id) else {
                return;
            };
            if item.summary_parts.contains_key(&index) {
                return;
            }
            let open: Vec<u64> = item
                .summary_parts
                .iter()
                .filter(|(_, st)| **st != SummaryStatus::Concluded)
                .map(|(k, _)| *k)
                .collect();
            (item.encrypted_content.clone(), open, item.text.split())
        };
        for prev_idx in &to_close {
            let mut m = Map::new();
            m.insert("itemId".into(), Value::String(item_id.to_owned()));
            let meta = self.native_meta(m);
            self.reasoning_end(
                events,
                &format!("{item_id}:{prev_idx}"),
                Some(meta),
                correction.take(),
            );
        }
        let mut m = Map::new();
        m.insert("itemId".into(), Value::String(item_id.to_owned()));
        m.insert(
            "reasoningEncryptedContent".into(),
            encrypted.map(Value::String).unwrap_or(Value::Null),
        );
        let meta = self.native_meta(m);
        self.reasoning_start(events, &format!("{item_id}:{index}"), Some(meta));

        if let Some(item) = self.reasoning_items.get_mut(item_id) {
            for prev_idx in to_close {
                item.summary_parts
                    .insert(prev_idx, SummaryStatus::Concluded);
            }
            item.summary_parts.insert(index, SummaryStatus::Active);
        }
    }

    fn on_reasoning_text(
        &mut self,
        item_id: &str,
        channel: Channel,
        text: &str,
        done: bool,
        events: &mut Vec<StreamEvent>,
    ) {
        let index = channel.fragment();
        if text.is_empty() && !(done && matches!(channel, Channel::Raw(_))) {
            return;
        }
        self.start_reasoning_summary_part(events, item_id, index);
        let Some(item) = self.reasoning_items.get_mut(item_id) else {
            return;
        };
        if item.summary_parts.get(&index) == Some(&SummaryStatus::Concluded)
            || !item.text.push(channel, text, done)
            || text.is_empty()
        {
            return;
        }
        self.reasoning_delta(events, &format!("{item_id}:{index}"), text);
    }

    fn call_metadata(&self, item_id: &str, is_custom: bool, is_async: bool) -> NativeMetadata {
        let mut m = Map::new();
        m.insert("itemId".into(), Value::String(item_id.to_owned()));
        if is_custom {
            m.insert("custom".into(), Value::Bool(true));
        }
        if is_async {
            m.insert("async".into(), Value::Bool(true));
        }
        self.native_meta(m)
    }

    fn on_output_item_added(
        &mut self,
        events: &mut Vec<StreamEvent>,
        item: &Map<String, Value>,
        output_index: Option<u64>,
    ) -> Result<()> {
        let item_id = self.resolve_item_id(item, output_index)?;
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        if item_type == "reasoning"
            && !self.reasoning_items.contains_key(&item_id)
            && !self.open_reasoning.is_empty()
        {
            return Err(self.event_err(
                "response.output_item.added started reasoning before the previous item ended",
                None,
            ));
        }
        if let Some(idx) = output_index {
            self.output_items.insert(idx, item_id.clone());
        }

        match item_type {
            "message" => {
                let phase = parse_optional_phase(item.get("phase"));
                let to_close: Vec<String> = self
                    .open_text
                    .iter()
                    .filter(|id| *id != &item_id)
                    .cloned()
                    .collect();
                for prev_id in to_close {
                    let open_phase = self
                        .message
                        .as_ref()
                        .filter(|(mid, _)| mid == &prev_id)
                        .and_then(|(_, p)| *p);
                    let mut m = Map::new();
                    m.insert("itemId".into(), Value::String(prev_id.clone()));
                    if let Some(p) = open_phase {
                        match p {
                            Some(mp) => {
                                m.insert("phase".into(), Value::String(mp.as_str().to_owned()));
                            }
                            None => {
                                m.insert("phase".into(), Value::Null);
                            }
                        }
                    }
                    let meta = self.native_meta(m);
                    self.text_end(events, &prev_id, Some(meta), None);
                }
                let effective_phase = match phase {
                    Some(p) => Some(p),
                    None => self
                        .message
                        .as_ref()
                        .filter(|(mid, _)| mid == &item_id)
                        .and_then(|(_, p)| *p),
                };
                self.message = Some((item_id, effective_phase));
            }
            "reasoning" => {
                if self.reasoning_items.contains_key(&item_id) {
                    return Ok(());
                }
                let encrypted = item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let mut m = Map::new();
                m.insert("itemId".into(), Value::String(item_id.clone()));
                m.insert(
                    "reasoningEncryptedContent".into(),
                    encrypted.clone().map(Value::String).unwrap_or(Value::Null),
                );
                let meta = self.native_meta(m);
                self.reasoning_start(events, &format!("{item_id}:0"), Some(meta));
                let mut summary_parts = BTreeMap::new();
                summary_parts.insert(0, SummaryStatus::Active);
                self.reasoning_items.insert(
                    item_id,
                    ReasoningStreamItem {
                        encrypted_content: encrypted,
                        summary_parts,
                        text: ReasoningText::default(),
                    },
                );
            }
            "function_call" | "custom_tool_call" => {
                let Some(call_id) = item.get("call_id").and_then(Value::as_str) else {
                    return Ok(());
                };
                if self.tools.contains_key(&item_id) {
                    return Ok(());
                }
                let is_custom = item_type == "custom_tool_call";
                let is_async = item.get("async").and_then(Value::as_bool) == Some(true);
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let namespace = item
                    .get("namespace")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let meta = self.call_metadata(&item_id, is_custom, is_async);
                self.started = true;
                let initial_input = if is_custom {
                    let raw = item.get("input").and_then(Value::as_str).unwrap_or("");
                    openai_freeform::stream_start(self.custom.get(&name), raw)
                } else {
                    item.get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned()
                };
                events.push(StreamEvent::ToolInputStart(ToolInputStartEvent {
                    id: call_id.to_owned(),
                    name: name.clone(),
                    namespace: namespace.clone(),
                    provider_executed: None,
                    native: Some(meta.clone()),
                }));
                if is_custom && !initial_input.is_empty() {
                    events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                        id: call_id.to_owned(),
                        name: name.clone(),
                        namespace: namespace.clone(),
                        text: initial_input.clone(),
                    }));
                }
                self.tool_order.push(item_id.clone());
                self.tools.insert(
                    item_id,
                    PendingTool {
                        id: call_id.to_owned(),
                        name,
                        namespace,
                        input: initial_input,
                        native: Some(meta),
                        is_custom,
                    },
                );
            }
            _ => {}
        }
        Ok(())
    }

    fn on_function_call_args(
        &mut self,
        events: &mut Vec<StreamEvent>,
        item_id: &str,
        is_done: bool,
        delta: Option<&str>,
        final_args: Option<&str>,
    ) {
        let Some(tool) = self.tools.get_mut(item_id) else {
            return;
        };
        if is_done {
            let Some(final_str) = final_args else {
                return;
            };
            if !final_str.starts_with(&tool.input) {
                tool.input = final_str.to_owned();
                return;
            }
            let suffix = &final_str[tool.input.len()..];
            if suffix.is_empty() {
                return;
            }
            tool.input.push_str(suffix);
            self.started = true;
            events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                id: tool.id.clone(),
                name: tool.name.clone(),
                namespace: tool.namespace.clone(),
                text: suffix.to_owned(),
            }));
        } else if let Some(d) = delta
            && !d.is_empty()
        {
            tool.input.push_str(d);
            self.started = true;
            events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                id: tool.id.clone(),
                name: tool.name.clone(),
                namespace: tool.namespace.clone(),
                text: d.to_owned(),
            }));
        }
    }

    fn close_custom_tool(
        &mut self,
        events: &mut Vec<StreamEvent>,
        key: &str,
        final_raw: Option<&str>,
    ) {
        let Some(tool) = self.tools.get_mut(key) else {
            return;
        };
        let spec = self.custom.get(&tool.name);
        let field = spec.map(|s| s.field.as_str()).unwrap_or("input");
        let closed_json = format!("{}\"}}", tool.input);
        let streamed = serde_json::from_str::<Value>(&closed_json)
            .ok()
            .and_then(|v| v.get(field).and_then(Value::as_str).map(str::to_owned));

        if let Some(final_str) = final_raw
            && streamed.as_deref() != Some(final_str)
        {
            let (parsed_json, header) = openai_freeform::parse(spec, final_str);
            tool.input = parsed_json;
            if let Some(h) = header {
                attach_header_metadata(&mut tool.native, &self.metadata_key, h);
            }
            return;
        }

        let suffix = "\"}";
        tool.input.push_str(suffix);
        events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
            id: tool.id.clone(),
            name: tool.name.clone(),
            namespace: tool.namespace.clone(),
            text: suffix.to_owned(),
        }));
        if let Some(raw_text) = streamed {
            let (parsed_json, header) = openai_freeform::parse(spec, &raw_text);
            tool.input = parsed_json;
            if let Some(h) = header {
                attach_header_metadata(&mut tool.native, &self.metadata_key, h);
            }
        }
    }

    fn finish_tool(
        &mut self,
        events: &mut Vec<StreamEvent>,
        key: &str,
        args_override: Option<&str>,
    ) {
        let Some(tool) = self.tools.remove(key) else {
            return;
        };
        self.tool_order.retain(|k| k != key);
        let raw = args_override
            .map(str::to_owned)
            .unwrap_or_else(|| tool.input);
        events.push(StreamEvent::ToolInputEnd(ToolInputEndEvent {
            id: tool.id.clone(),
            name: tool.name.clone(),
            namespace: tool.namespace.clone(),
            native: tool.native.clone(),
        }));
        let ev =
            tool_call_from_json_text(tool.id, tool.name, tool.namespace, raw, None, tool.native);
        self.has_function_call = true;
        events.push(ev);
    }

    fn on_hosted_tool_done(
        &mut self,
        events: &mut Vec<StreamEvent>,
        item: &Map<String, Value>,
        item_id: &str,
    ) -> Result<bool> {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        let (tool_name, input_val): (&str, Value) = match item_type {
            "web_search_call" => (
                "web_search",
                item.get("action")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            ),
            "file_search_call" => (
                "file_search",
                json!({
                    "queries": item.get("queries").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!([]))
                }),
            ),
            "code_interpreter_call" => (
                "code_interpreter",
                json!({
                    "code": item.get("code").cloned().unwrap_or(Value::Null),
                    "container_id": item.get("container_id").cloned().unwrap_or(Value::Null),
                }),
            ),
            "mcp_call" => (
                "mcp",
                json!({
                    "server_label": item.get("server_label").cloned().unwrap_or(Value::Null),
                    "name": item.get("name").cloned().unwrap_or(Value::Null),
                    "arguments": item.get("arguments").cloned().unwrap_or(Value::Null),
                }),
            ),
            "web_search_preview_call" if self.is_openai => (
                "web_search_preview",
                item.get("action")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            ),
            "computer_call" if self.is_openai => (
                "computer_use",
                item.get("action")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            ),
            "image_generation_call" if self.is_openai => ("image_generation", json!({})),
            // Each `video_read` call and its output arrive as separate items. They're kept whole, frames and
            // audio included, because a stateless follow-up must replay them unchanged after the video reference.
            "video_metadata_call" | "video_read_call" if self.is_openai => (
                "video_read",
                Value::Object(
                    item.iter()
                        .filter(|(k, _)| *k != "id" && *k != "type")
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                ),
            ),
            "video_metadata_call_output" | "video_read_call_output" if self.is_openai => (
                "video_read",
                json!({ "call_id": item.get("call_id").cloned().unwrap_or(Value::Null) }),
            ),
            // Persistent reasoning's deadline, time reminders and hosted clock reads. Each item is kept whole for replay.
            "reasoning_deadline" if self.is_openai => {
                let mut input = Map::new();
                input.insert(
                    "deadline".into(),
                    item.get("deadline").cloned().unwrap_or(Value::Null),
                );
                if let Some(reason) = item.get("reason").filter(|v| !v.is_null()) {
                    input.insert("reason".into(), reason.clone());
                }
                ("reasoning_deadline", Value::Object(input))
            }
            "current_time_reminder" if self.is_openai => (
                "current_time_reminder",
                json!({ "current_time": item.get("current_time").cloned().unwrap_or(Value::Null) }),
            ),
            "clock_call" | "clock_call_output" if self.is_openai => (
                "clock",
                json!({ "call_id": item.get("call_id").cloned().unwrap_or(Value::Null) }),
            ),
            _ => return Ok(false),
        };

        if item_type == "image_generation_call" {
            if let Some(raw_res) = item.get("result")
                && !raw_res.is_null()
                && !raw_res.is_string()
            {
                return Err(self.event_err(
                    "OpenAI Responses returned a malformed image_generation_call item",
                    None,
                ));
            }
            if let Some(raw_fmt) = item.get("output_format")
                && !raw_fmt.is_null()
                && !raw_fmt.is_string()
            {
                return Err(self.event_err(
                    "OpenAI Responses returned a malformed image_generation_call item",
                    None,
                ));
            }
        }

        let result_value = if item_type == "image_generation_call"
            && let Some(b64) = item
                .get("result")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            STANDARD.decode(b64).map_err(|_| {
                self.event_err("OpenAI Responses returned invalid image base64", None)
            })?;
            let fmt = item
                .get("output_format")
                .and_then(Value::as_str)
                .unwrap_or("png");
            ToolResultValue::Content {
                value: vec![ToolResultContentPart::File {
                    uri: Some(format!("data:image/{fmt};base64,{b64}")),
                    data: None,
                    mime: format!("image/{fmt}"),
                    filename: None,
                }],
            }
        } else if let Some(err) = item.get("error").filter(|v| !v.is_null()) {
            ToolResultValue::error_from_value(err.clone())
        } else {
            let mut full = item.clone();
            full.insert("id".into(), Value::String(item_id.to_owned()));
            ToolResultValue::Json {
                value: Value::Object(full),
            }
        };

        let mut meta_fields = Map::new();
        meta_fields.insert("itemId".into(), Value::String(item_id.to_owned()));
        let native = self.native_meta(meta_fields);
        self.started = true;
        events.push(StreamEvent::ToolCall(ToolCallEvent {
            id: item_id.to_owned(),
            name: tool_name.to_owned(),
            namespace: None,
            input: input_val,
            provider_executed: Some(true),
            native: Some(native.clone()),
        }));
        events.push(StreamEvent::ToolResult(ToolResultEvent {
            id: item_id.to_owned(),
            name: tool_name.to_owned(),
            namespace: None,
            result: result_value,
            provider_executed: Some(true),
            native: Some(native),
        }));
        Ok(true)
    }

    fn on_output_item_done(
        &mut self,
        events: &mut Vec<StreamEvent>,
        item: &Map<String, Value>,
        output_index: Option<u64>,
    ) -> Result<()> {
        let item_id = self.resolve_item_id(item, output_index)?;
        if self.on_hosted_tool_done(events, item, &item_id)? {
            return Ok(());
        }
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        match item_type {
            "compaction" => {
                let Some(encrypted) = item.get("encrypted_content").and_then(Value::as_str) else {
                    return Err(
                        self.event_err("Compaction output is missing its encrypted content", None)
                    );
                };
                if !self.completed_compactions.insert(item_id.clone()) {
                    return Ok(());
                }
                self.started = true;
                events.push(StreamEvent::Compaction(CompactionPart::encrypted(
                    self.provider.clone(),
                    Some(item_id),
                    encrypted,
                )));
            }
            "message" => {
                let active = self
                    .message
                    .as_ref()
                    .is_some_and(|(mid, _)| mid == &item_id);
                let item_phase = parse_optional_phase(item.get("phase"));
                let phase = match item_phase {
                    Some(p) => Some(p),
                    None if active => self.message.as_ref().and_then(|(_, p)| *p),
                    None => None,
                };
                let mut texts = Vec::new();
                let mut refused = false;
                if let Some(Value::Array(parts)) = item.get("content") {
                    for p in parts {
                        let Some(pobj) = p.as_object() else {
                            continue;
                        };
                        match pobj.get("type").and_then(Value::as_str) {
                            Some("output_text") => {
                                if let Some(t) = pobj.get("text").and_then(Value::as_str) {
                                    texts.push(t);
                                }
                            }
                            Some("refusal") => {
                                if let Some(r) = pobj.get("refusal").and_then(Value::as_str) {
                                    if !r.is_empty() {
                                        refused = true;
                                    }
                                    texts.push(r);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let combined = if texts.is_empty() {
                    None
                } else {
                    Some(texts.concat())
                };
                let mut m = Map::new();
                m.insert("itemId".into(), Value::String(item_id.clone()));
                if let Some(p) = phase {
                    match p {
                        Some(mp) => {
                            m.insert("phase".into(), Value::String(mp.as_str().to_owned()));
                        }
                        None => {
                            m.insert("phase".into(), Value::Null);
                        }
                    }
                }
                let meta = self.native_meta(m);
                if refused {
                    self.started = true;
                    self.refused = true;
                }
                if combined.as_deref().is_some_and(|s| !s.is_empty()) {
                    self.text_start(events, &item_id, Some(meta.clone()));
                }
                self.text_end(events, &item_id, Some(meta), combined);
                if active {
                    self.message = None;
                }
            }
            "function_call" | "custom_tool_call" => {
                let (Some(call_id), Some(name)) = (
                    item.get("call_id").and_then(Value::as_str),
                    item.get("name").and_then(Value::as_str),
                ) else {
                    return Ok(());
                };
                let is_custom = item_type == "custom_tool_call";
                let is_async = item.get("async").and_then(Value::as_bool) == Some(true);
                let namespace = item
                    .get("namespace")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let meta = self.call_metadata(&item_id, is_custom, is_async);
                let registered = self.tools.contains_key(&item_id);
                if !registered {
                    self.tool_order.push(item_id.clone());
                    self.tools.insert(
                        item_id.clone(),
                        PendingTool {
                            id: call_id.to_owned(),
                            name: name.to_owned(),
                            namespace: namespace.clone(),
                            input: String::new(),
                            native: Some(meta.clone()),
                            is_custom,
                        },
                    );
                    self.started = true;
                    events.push(StreamEvent::ToolInputStart(ToolInputStartEvent {
                        id: call_id.to_owned(),
                        name: name.to_owned(),
                        namespace,
                        provider_executed: None,
                        native: Some(meta),
                    }));
                }
                if is_custom {
                    let final_raw = item.get("input").and_then(Value::as_str).unwrap_or("");
                    self.close_custom_tool(events, &item_id, Some(final_raw));
                    self.finish_tool(events, &item_id, None);
                } else {
                    let final_args = item.get("arguments").and_then(Value::as_str);
                    self.finish_tool(events, &item_id, final_args);
                }
            }
            "reasoning" => {
                let encrypted = item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let mut m = Map::new();
                m.insert("itemId".into(), Value::String(item_id.clone()));
                m.insert(
                    "reasoningEncryptedContent".into(),
                    encrypted.map(Value::String).unwrap_or(Value::Null),
                );
                let meta = self.native_meta(m);

                let summary_entries: Vec<Option<String>> = item
                    .get("summary")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|p| {
                                let obj = p.as_object()?;
                                if obj.get("type").and_then(Value::as_str) == Some("summary_text") {
                                    obj.get("text").and_then(Value::as_str).map(str::to_owned)
                                } else {
                                    None
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let content_entries: Vec<String> = item
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|p| {
                                let obj = p.as_object()?;
                                if obj.get("type").and_then(Value::as_str) == Some("reasoning_text")
                                {
                                    obj.get("text").and_then(Value::as_str).map(str::to_owned)
                                } else {
                                    None
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let summary_joined = join_nonempty_opt(&summary_entries);
                let content_joined = if content_entries.iter().any(|s| !s.is_empty()) {
                    Some(content_entries.join("\n\n"))
                } else {
                    None
                };
                let item_text =
                    summary_joined.or_else(|| match self.reasoning_items.get(&item_id) {
                        Some(item) => item.text.finish(content_joined),
                        None => content_joined,
                    });

                if let Some(rs_item) = self.reasoning_items.remove(&item_id) {
                    let count = rs_item.summary_parts.len();
                    for (idx, status) in rs_item.summary_parts {
                        if status == SummaryStatus::Concluded {
                            continue;
                        }
                        let final_text = if count == 1 {
                            item_text.clone()
                        } else {
                            summary_entries
                                .get(idx as usize)
                                .and_then(Clone::clone)
                                .filter(|s| !s.is_empty())
                                .or_else(|| rs_item.text.finish(None))
                        };
                        self.reasoning_end(
                            events,
                            &format!("{item_id}:{idx}"),
                            Some(meta.clone()),
                            final_text,
                        );
                    }
                } else {
                    self.started = true;
                    events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                        id: item_id.clone(),
                        native: Some(meta.clone()),
                    }));
                    events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                        id: item_id,
                        text: item_text,
                        native: Some(meta),
                    }));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn on_response_finish(
        &mut self,
        events: &mut Vec<StreamEvent>,
        event_obj: &Map<String, Value>,
        is_completed: bool,
    ) -> Result<()> {
        let response_obj = event_obj.get("response").and_then(Value::as_object);
        let incomplete_reason = response_obj
            .and_then(|r| r.get("incomplete_details"))
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str);
        if is_completed {
            let finalize_tools =
                can_finalize_tools(map_finish_reason(true, incomplete_reason, false));
            if let Some(Value::Array(output_items)) = response_obj.and_then(|r| r.get("output")) {
                for (index, raw_item) in output_items.iter().enumerate() {
                    let Some(item_obj) = raw_item.as_object() else {
                        continue;
                    };
                    let item_id = self.resolve_item_id(item_obj, Some(index as u64))?;
                    let ty = item_obj.get("type").and_then(Value::as_str).unwrap_or("");
                    if ty == "compaction"
                        && self.started
                        && !self.completed_compactions.contains(&item_id)
                    {
                        return Err(self.event_err(
                            "Cannot recover a compaction checkpoint after output has been emitted",
                            None,
                        ));
                    }
                    let recoverable = ty == "compaction"
                        || (finalize_tools
                            && (ty == "function_call" || ty == "custom_tool_call")
                            && self.tools.contains_key(&item_id));
                    if !recoverable {
                        continue;
                    }
                    self.on_output_item_done(events, item_obj, Some(index as u64))?;
                }
            }
            if finalize_tools {
                // Flush any remaining pending tool calls when provider omitted output_item.done.
                let remaining: Vec<String> = self.tool_order.clone();
                for key in remaining {
                    if self.tools.get(&key).is_some_and(|t| t.is_custom) {
                        self.close_custom_tool(events, &key, None);
                    }
                    self.finish_tool(events, &key, None);
                }
            }
        }

        // Close any still-open reasoning and text blocks.
        let open_rs = std::mem::take(&mut self.open_reasoning);
        for id in open_rs {
            let text = id
                .rsplit_once(':')
                .and_then(|(key, _)| self.reasoning_items.get(key))
                .and_then(|item| item.text.finish(None));
            events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                id,
                text,
                native: None,
            }));
        }
        let open_tx = std::mem::take(&mut self.open_text);
        for id in open_tx {
            events.push(StreamEvent::TextEnd(TextEndEvent {
                id,
                text: None,
                native: None,
            }));
        }

        let mut finish_reason =
            map_finish_reason(is_completed, incomplete_reason, self.has_function_call);

        let mut raw_reason = incomplete_reason.map(str::to_owned);
        if self.refused && finish_reason == FinishReason::Stop {
            finish_reason = FinishReason::ContentFilter;
            raw_reason = Some("refusal".into());
        }

        let mut details = FinishDetails::new(finish_reason);
        if let Some(raw) = raw_reason {
            details = details.with_raw(raw);
        }
        if finish_reason == FinishReason::ContentFilter
            && let Some(cat) =
                content_filter_category(response_obj.and_then(|r| r.get("content_filters")))
        {
            details = details.with_detail(cat);
        }

        let usage = map_usage(
            response_obj.and_then(|r| r.get("usage")),
            &self.metadata_key,
            &[
                Some(&Value::Object(event_obj.clone())),
                response_obj.map(|r| Value::Object(r.clone())).as_ref(),
            ],
        );

        let finish_native = {
            let rid = response_obj
                .and_then(|r| r.get("id"))
                .and_then(Value::as_str);
            let tier = response_obj
                .and_then(|r| r.get("service_tier"))
                .and_then(Value::as_str);
            if rid.is_some() || tier.is_some() {
                let mut m = Map::new();
                if let Some(id) = rid {
                    m.insert("responseId".into(), Value::String(id.to_owned()));
                }
                if let Some(t) = tier {
                    m.insert("serviceTier".into(), Value::String(t.to_owned()));
                }
                Some(self.native_meta(m))
            } else {
                None
            }
        };

        self.finished = true;
        self.started = false;
        self.refused = false;
        events.push(StreamEvent::Finish(FinishEvent {
            finish: details,
            usage,
            message: None,
            native: finish_native,
        }));
        Ok(())
    }

    /// Fast-path borrowed wire view for high-frequency token/argument delta events, avoiding
    /// serde_json::Value map materialization on every streamed delta when include_raw is false.
    fn try_step_delta_fast(&mut self, trimmed: &str) -> Option<Result<Vec<StreamEvent>>> {
        #[derive(Deserialize)]
        struct DeltaFrame<'a> {
            #[serde(rename = "type", borrow)]
            event_type: Option<Cow<'a, str>>,
            #[serde(default, borrow)]
            item_id: Option<Cow<'a, str>>,
            #[serde(default)]
            output_index: Option<u64>,
            #[serde(default)]
            summary_index: Option<u64>,
            #[serde(default)]
            content_index: Option<u64>,
            #[serde(default, borrow)]
            delta: Option<Cow<'a, str>>,
        }

        let frame: DeltaFrame<'_> = serde_json::from_str(trimmed).ok()?;
        let event_type = frame.event_type.as_deref()?;
        if !matches!(
            event_type,
            "response.output_text.delta"
                | "response.reasoning.delta"
                | "response.reasoning_summary_text.delta"
                | "response.reasoning_text.delta"
                | "response.function_call_arguments.delta"
                | "response.custom_tool_call_input.delta"
        ) {
            return None;
        }
        if self.finished {
            return Some(Err(self.event_err(
                format!("Provider emitted {event_type} after the terminal event"),
                Some(trimmed.to_owned()),
            )));
        }
        let Some(raw_item_id) = frame.item_id.as_deref() else {
            return Some(Err(self.event_err(
                format!("{event_type} is missing item_id"),
                Some(trimmed.to_owned()),
            )));
        };
        let item_id: Cow<'_, str> = match frame
            .output_index
            .and_then(|idx| self.output_items.get(&idx))
        {
            Some(mapped) if mapped != raw_item_id => Cow::Owned(mapped.clone()),
            _ => Cow::Borrowed(raw_item_id),
        };

        let mut events = Vec::with_capacity(2);
        match event_type {
            "response.output_text.delta" => {
                if let Some(delta) = frame.delta.as_deref() {
                    self.on_output_text_delta(&mut events, &item_id, delta);
                }
            }
            "response.reasoning.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta" => {
                if let Some(delta) = frame.delta.as_deref() {
                    let channel = if event_type == "response.reasoning_text.delta" {
                        Channel::Raw(frame.content_index.unwrap_or(0))
                    } else {
                        Channel::Summary(frame.summary_index.unwrap_or(0))
                    };
                    self.on_reasoning_text(&item_id, channel, delta, false, &mut events);
                }
            }
            "response.function_call_arguments.delta" => {
                self.on_function_call_args(
                    &mut events,
                    &item_id,
                    false,
                    frame.delta.as_deref(),
                    None,
                );
            }
            "response.custom_tool_call_input.delta" => {
                let raw_delta = frame.delta.as_deref().unwrap_or("");
                let escaped = openai_freeform::stream_delta(raw_delta);
                self.on_function_call_args(&mut events, &item_id, false, Some(&escaped), None);
            }
            _ => return None,
        }
        Some(Ok(events))
    }

    pub(crate) fn step_frame(
        &mut self,
        raw_frame: &str,
        include_raw: bool,
    ) -> Result<Vec<StreamEvent>> {
        let trimmed = raw_frame.trim();
        if trimmed == "[DONE]" {
            return Ok(Vec::new());
        }
        if !include_raw && let Some(fast) = self.try_step_delta_fast(trimmed) {
            return fast;
        }
        let parsed: Value = serde_json::from_str(trimmed).map_err(|err| {
            self.event_err(
                format!("Invalid {} stream event: {err}", self.adapter_name),
                Some(raw_frame.to_owned()),
            )
        })?;
        // Bare `null` frames between events are ignored.
        if parsed.is_null() {
            return Ok(Vec::new());
        }
        let Value::Object(mut obj) = parsed else {
            return Err(self.event_err(
                format!(
                    "Invalid {} stream event: expected object",
                    self.adapter_name
                ),
                Some(raw_frame.to_owned()),
            ));
        };

        // Untyped frames: if they carry a non-null `error`, treat as `error`; otherwise ignore.
        if !obj.contains_key("type") {
            if obj.get("error").is_some_and(|v| !v.is_null()) {
                obj.insert("type".into(), Value::String("error".into()));
            } else {
                return Ok(Vec::new());
            }
        }

        let event_type = obj
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                self.event_err(
                    format!(
                        "Invalid {} stream event: `type` must be a string",
                        self.adapter_name
                    ),
                    Some(raw_frame.to_owned()),
                )
            })?
            .to_owned();

        if self.finished {
            return Err(self.event_err(
                format!("Provider emitted {event_type} after the terminal event"),
                Some(raw_frame.to_owned()),
            ));
        }

        let mut events = Vec::new();
        if include_raw {
            events.push(StreamEvent::Raw(RawEvent {
                data: Value::Object(obj.clone()),
            }));
        }

        match event_type.as_str() {
            "response.output_text.delta" => {
                let item_id = self.resolve_event_item_id(&obj)?.ok_or_else(|| {
                    self.event_err(
                        "response.output_text.delta is missing item_id",
                        Some(raw_frame.to_owned()),
                    )
                })?;
                if let Some(delta) = obj.get("delta").and_then(Value::as_str) {
                    self.on_output_text_delta(&mut events, &item_id, delta);
                }
            }
            "response.output_text.done" => {
                let item_id = self.resolve_event_item_id(&obj)?.ok_or_else(|| {
                    self.event_err(
                        "response.output_text.done is missing item_id",
                        Some(raw_frame.to_owned()),
                    )
                })?;
                let text = obj.get("text").and_then(Value::as_str);
                self.on_output_text_done(&mut events, &item_id, text);
            }
            "response.refusal.delta" => {
                let item_id = self.resolve_event_item_id(&obj)?;
                let delta = obj.get("delta").and_then(Value::as_str);
                let (Some(item_id), Some(delta)) = (item_id, delta) else {
                    return Err(self.event_err(
                        "response.refusal.delta is malformed",
                        Some(raw_frame.to_owned()),
                    ));
                };
                if self
                    .message
                    .as_ref()
                    .is_some_and(|(mid, _)| mid == &item_id)
                    && !delta.is_empty()
                {
                    self.started = true;
                    self.refused = true;
                }
                self.on_output_text_delta(&mut events, &item_id, delta);
            }
            "response.refusal.done" => {
                let item_id = self.resolve_event_item_id(&obj)?;
                let refusal = obj.get("refusal").and_then(Value::as_str);
                let (Some(item_id), Some(refusal)) = (item_id, refusal) else {
                    return Err(self.event_err(
                        "response.refusal.done is malformed",
                        Some(raw_frame.to_owned()),
                    ));
                };
                if self
                    .message
                    .as_ref()
                    .is_some_and(|(mid, _)| mid == &item_id)
                    && !refusal.is_empty()
                {
                    self.started = true;
                    self.refused = true;
                }
                self.on_output_text_done(&mut events, &item_id, Some(refusal));
            }
            "response.reasoning.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning.done"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.done" => {
                let item_id = self.resolve_event_item_id(&obj)?.ok_or_else(|| {
                    self.event_err(
                        format!("{event_type} is missing item_id"),
                        Some(raw_frame.to_owned()),
                    )
                })?;
                let done = event_type.ends_with(".done");
                if let Some(text) = obj
                    .get(if done { "text" } else { "delta" })
                    .and_then(Value::as_str)
                {
                    let channel = Channel::from_event(&event_type, &obj);
                    self.on_reasoning_text(&item_id, channel, text, done, &mut events);
                }
            }
            "response.reasoning_summary_part.added" => {
                let item_id = self.resolve_event_item_id(&obj)?.ok_or_else(|| {
                    self.event_err(
                        "response.reasoning_summary_part.added is missing item_id",
                        Some(raw_frame.to_owned()),
                    )
                })?;
                if let Some(idx) = obj.get("summary_index").and_then(Value::as_u64) {
                    self.start_reasoning_summary_part(&mut events, &item_id, idx);
                }
            }
            "response.reasoning_summary_part.done" => {
                let item_id = self.resolve_event_item_id(&obj)?.ok_or_else(|| {
                    self.event_err(
                        "response.reasoning_summary_part.done is missing item_id",
                        Some(raw_frame.to_owned()),
                    )
                })?;
                if let Some(idx) = obj.get("summary_index").and_then(Value::as_u64)
                    && let Some(item) = self.reasoning_items.get_mut(&item_id)
                    && item.summary_parts.get(&idx) == Some(&SummaryStatus::Active)
                {
                    item.summary_parts.insert(idx, SummaryStatus::CanConclude);
                }
            }
            "response.output_item.added" => {
                if let Some(Value::Object(item)) = obj.get("item") {
                    let output_index = obj.get("output_index").and_then(Value::as_u64);
                    self.on_output_item_added(&mut events, item, output_index)?;
                }
            }
            "response.function_call_arguments.delta" => {
                let item_id = self.resolve_event_item_id(&obj)?.ok_or_else(|| {
                    self.event_err(
                        "response.function_call_arguments.delta is missing item_id",
                        Some(raw_frame.to_owned()),
                    )
                })?;
                let delta = obj.get("delta").and_then(Value::as_str);
                self.on_function_call_args(&mut events, &item_id, false, delta, None);
            }
            "response.function_call_arguments.done" => {
                let item_id = self.resolve_event_item_id(&obj)?.ok_or_else(|| {
                    self.event_err(
                        "response.function_call_arguments.done is missing item_id",
                        Some(raw_frame.to_owned()),
                    )
                })?;
                let args = obj.get("arguments").and_then(Value::as_str);
                self.on_function_call_args(&mut events, &item_id, true, None, args);
            }
            "response.custom_tool_call_input.delta" => {
                let item_id = self.resolve_event_item_id(&obj)?.ok_or_else(|| {
                    self.event_err(
                        "response.custom_tool_call_input.delta is missing item_id",
                        Some(raw_frame.to_owned()),
                    )
                })?;
                let raw_delta = obj.get("delta").and_then(Value::as_str).unwrap_or("");
                let escaped = openai_freeform::stream_delta(raw_delta);
                self.on_function_call_args(&mut events, &item_id, false, Some(&escaped), None);
            }
            "response.output_item.done" => {
                if let Some(Value::Object(item)) = obj.get("item") {
                    let output_index = obj.get("output_index").and_then(Value::as_u64);
                    self.on_output_item_done(&mut events, item, output_index)?;
                }
            }
            "response.completed" => {
                self.on_response_finish(&mut events, &obj, true)?;
            }
            "response.incomplete" => {
                self.on_response_finish(&mut events, &obj, false)?;
            }
            "response.failed" => {
                return Err(provider_failure(
                    &obj,
                    &format!("{} response failed", self.adapter_name),
                    raw_frame,
                ));
            }
            "error" => {
                return Err(provider_failure(
                    &obj,
                    &format!("{} stream error", self.adapter_name),
                    raw_frame,
                ));
            }
            _ => {}
        }

        Ok(events)
    }
}

fn attach_header_metadata(native: &mut Option<NativeMetadata>, key: &str, header: String) {
    let map = native.get_or_insert_with(BTreeMap::new);
    let entry = map.entry(key.to_owned()).or_default();
    entry.insert("header".into(), Value::String(header));
}

fn parse_optional_phase(val: Option<&Value>) -> Option<Option<MessagePhase>> {
    let v = val?;
    if v.is_null() {
        return Some(None);
    }
    serde_json::from_value::<MessagePhase>(v.clone())
        .ok()
        .map(Some)
}

fn join_nonempty_opt(parts: &[Option<String>]) -> Option<String> {
    if !parts
        .iter()
        .any(|p| p.as_deref().is_some_and(|s| !s.is_empty()))
    {
        return None;
    }
    let collected: Vec<&str> = parts.iter().filter_map(|p| p.as_deref()).collect();
    Some(collected.join("\n\n"))
}

pub(crate) fn map_usage(
    raw: Option<&Value>,
    metadata_key: &str,
    frames: &[Option<&Value>],
) -> Option<Usage> {
    let obj = raw?.as_object()?;
    let input_tokens = obj.get("input_tokens").and_then(Value::as_u64);
    let output_tokens = obj.get("output_tokens").and_then(Value::as_u64);
    let total_reported = obj.get("total_tokens").and_then(Value::as_u64);
    let cached = obj
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64);
    let cache_write = obj
        .get("input_tokens_details")
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(Value::as_u64);
    let reasoning = obj
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64);
    let non_cached = subtract_tokens(input_tokens, sum_tokens(cached, cache_write));
    let total = total_tokens(input_tokens, output_tokens, total_reported);
    let frame_refs: Vec<&Value> = frames.iter().flatten().copied().collect();
    let cost = reported_billing(obj, &frame_refs);

    let mut native = BTreeMap::new();
    native.insert(metadata_key.to_owned(), obj.clone());

    Some(Usage {
        input_tokens,
        output_tokens,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cached,
        cache_write_input_tokens: cache_write,
        reasoning_tokens: reasoning,
        total_tokens: total,
        cost,
        native: Some(native),
        ..Usage::default()
    })
}

fn map_finish_reason(
    is_completed: bool,
    incomplete_reason: Option<&str>,
    has_function_call: bool,
) -> FinishReason {
    match incomplete_reason {
        None => {
            if has_function_call {
                FinishReason::ToolCalls
            } else if !is_completed {
                FinishReason::Unknown
            } else {
                FinishReason::Stop
            }
        }
        Some("max_output_tokens") => FinishReason::Length,
        Some("content_filter") => FinishReason::ContentFilter,
        Some("reasoning_deadline_exceeded") => {
            if has_function_call {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
        Some(_) => {
            if has_function_call {
                FinishReason::ToolCalls
            } else {
                FinishReason::Unknown
            }
        }
    }
}

fn content_filter_category(raw: Option<&Value>) -> Option<String> {
    let arr = raw?.as_array()?;
    let blocked: Vec<&Map<String, Value>> = arr
        .iter()
        .filter_map(Value::as_object)
        .filter(|f| f.get("blocked").and_then(Value::as_bool) == Some(true))
        .collect();
    let chosen = blocked
        .iter()
        .find(|f| f.get("source_type").and_then(Value::as_str) == Some("completion"))
        .or_else(|| blocked.first())?;
    if let Some(rules) = chosen.get("content_filter_raw").and_then(Value::as_array) {
        for rule in rules {
            if let Some(ro) = rule.as_object()
                && ro.get("action").and_then(Value::as_str) == Some("BLOCK")
                && ro.get("result").and_then(Value::as_bool) == Some(true)
                && let Some(label) = ro.get("label").and_then(Value::as_str)
            {
                return Some(label.to_owned());
            }
        }
    }
    if let Some(results) = chosen
        .get("content_filter_results")
        .and_then(Value::as_object)
    {
        for (k, v) in results {
            let triggered = match v {
                Value::Object(o) if o.contains_key("filtered") => {
                    o.get("filtered").and_then(Value::as_bool) == Some(true)
                }
                Value::Bool(b) => *b,
                Value::Null => false,
                _ => true,
            };
            if triggered {
                return Some(k.clone());
            }
        }
    }
    None
}

fn as_text(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn error_detail(obj: &Map<String, Value>) -> (Option<String>, Option<String>) {
    let raw = obj
        .get("error")
        .or_else(|| obj.get("response").and_then(|r| r.get("error")));
    let nested_msg = match raw {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Object(o)) => as_text(o.get("message")),
        _ => None,
    };
    let nested_code = match raw {
        Some(Value::Object(o)) => as_text(o.get("code")),
        _ => None,
    };
    let message = as_text(obj.get("message")).or(nested_msg);
    let code = as_text(obj.get("code")).or(nested_code);
    (message, code)
}

pub(crate) fn provider_failure(obj: &Map<String, Value>, fallback: &str, body: &str) -> AiError {
    let (msg, code) = error_detail(obj);
    let summary = match (&code, &msg) {
        (Some(c), Some(m)) => Some(format!("{c}: {m}")),
        (None, Some(m)) => Some(m.clone()),
        (Some(c), None) => Some(c.clone()),
        (None, None) => None,
    };
    let message = summary.clone().unwrap_or_else(|| {
        if body.trim() == "{}" {
            fallback.to_owned()
        } else {
            body.to_owned()
        }
    });
    let status = obj
        .get("status")
        .and_then(Value::as_u64)
        .or_else(|| obj.get("status_code").and_then(Value::as_u64))
        .and_then(|n| u16::try_from(n).ok());

    let is_bare_error = obj.get("type").and_then(Value::as_str) == Some("error")
        && obj.get("error").is_none()
        && obj.get("response").is_none()
        && summary.is_none()
        && status.is_none();

    if is_bare_error {
        return AiError::new(
            AiErrorReason::Provider {
                problem: ProviderProblem::Internal,
                retry_after: None,
            },
            message,
        )
        .with_body(Some(body.to_owned()))
        .with_code(reported_code(Some(body), None));
    }

    classify_provider_failure(ProviderFailureInput {
        message,
        status,
        raw_body: Some(body.to_owned()),
        data: None,
        http: None,
        retry_after_ms: None,
        rate_limit: None,
    })
}

fn decode_sse_stream(
    request: &Request,
    response: ExecutedResponse,
    is_openai: bool,
) -> EventStream {
    let sse = SseStream::new(response.body, SseOptions::default());
    let parser = ResponsesParser::new(request, is_openai);
    let include_raw = request.include_raw;

    let stream = futures_util::stream::unfold(
        (sse, parser, VecDeque::<StreamEvent>::new(), false),
        move |(mut sse, mut parser, mut pending, mut ended)| async move {
            loop {
                if let Some(ev) = pending.pop_front() {
                    return Some((Ok(ev), (sse, parser, pending, ended)));
                }
                if ended {
                    return None;
                }
                match sse.next().await {
                    Some(Ok(frame)) => match parser.step_frame(&frame.data, include_raw) {
                        Ok(events) => {
                            let finished = parser.is_finished();
                            pending.extend(events);
                            if finished {
                                ended = true;
                            }
                        }
                        Err(err) => {
                            ended = true;
                            return Some((Err(err), (sse, parser, pending, ended)));
                        }
                    },
                    Some(Err(err)) => {
                        ended = true;
                        return Some((Err(err), (sse, parser, pending, ended)));
                    }
                    None => {
                        ended = true;
                        if !parser.is_finished() {
                            let err = AiError::new(
                                AiErrorReason::Provider {
                                    problem: ProviderProblem::IncompleteStream,
                                    retry_after: None,
                                },
                                "The provider response ended unexpectedly.",
                            );
                            return Some((Err(err), (sse, parser, pending, ended)));
                        }
                        return None;
                    }
                }
            }
        },
    );

    EventStream::new(stream)
}

pub(crate) fn decode_ws_frame_stream(
    request: &Request,
    execution: WebSocketChannelExecution,
    is_openai: bool,
) -> EventStream {
    let parser = ResponsesParser::new(request, is_openai);
    let include_raw = request.include_raw;
    let mut exec = execution;
    let commit = exec.take_commit();
    let frames = exec.frames;

    let stream = futures_util::stream::unfold(
        (
            frames,
            parser,
            VecDeque::<StreamEvent>::new(),
            commit,
            false,
        ),
        move |(mut frames, mut parser, mut pending, mut commit, mut ended)| async move {
            loop {
                if let Some(ev) = pending.pop_front() {
                    return Some((Ok(ev), (frames, parser, pending, commit, ended)));
                }
                if ended {
                    return None;
                }
                match frames.next().await {
                    Some(Ok(frame)) => match parser.step_frame(&frame, include_raw) {
                        Ok(events) => {
                            let finished = parser.is_finished();
                            pending.extend(events);
                            if finished {
                                ended = true;
                                // Commit checkpoint ONLY once protocol parsing succeeded and reached finish.
                                if let Some(c) = commit.take() {
                                    c();
                                }
                            }
                        }
                        Err(err) => {
                            ended = true;
                            // Drop commit without calling it so invalid frames never commit checkpoints.
                            commit.take();
                            return Some((Err(err), (frames, parser, pending, commit, ended)));
                        }
                    },
                    Some(Err(err)) => {
                        ended = true;
                        commit.take();
                        return Some((Err(err), (frames, parser, pending, commit, ended)));
                    }
                    None => {
                        ended = true;
                        if !parser.is_finished() {
                            commit.take();
                            let err = AiError::new(
                                AiErrorReason::Provider {
                                    problem: ProviderProblem::IncompleteStream,
                                    retry_after: None,
                                },
                                "The provider response ended unexpectedly.",
                            );
                            return Some((Err(err), (frames, parser, pending, commit, ended)));
                        }
                        if let Some(c) = commit.take() {
                            c();
                        }
                        return None;
                    }
                }
            }
        },
    );

    EventStream::new(stream)
}

// =============================================================================
// WebSocket Channel & Continuation Driver (`open-responses-channel.ts` & `continuation.ts`)
// =============================================================================

/// Convert an HTTP `/responses` JSON body into a WebSocket `response.create` payload,
/// stripping HTTP-only fields (`stream`, `stream_options`, `background`).
pub(crate) fn to_ws_response_create(body: Map<String, Value>) -> Result<Map<String, Value>> {
    let mut out = Map::with_capacity(body.len() + 1);
    out.insert("type".into(), Value::String("response.create".into()));
    for (k, v) in body {
        if matches!(k.as_str(), "stream" | "stream_options" | "background") {
            continue;
        }
        out.insert(k, v);
    }
    Ok(out)
}

/// WebSocket continuation driver for OpenAI Responses (`open-responses.websocket.v1`).
pub(crate) struct OpenResponsesContinuationDriver {
    id: &'static str,
    name: &'static str,
    request: Map<String, Value>,
    response_id: Option<String>,
    terminal: bool,
    output: Vec<Value>,
}

impl OpenResponsesContinuationDriver {
    pub(crate) fn new(
        id: &'static str,
        name: &'static str,
        mut request: Map<String, Value>,
    ) -> Self {
        request.remove("previous_response_id");
        Self {
            id,
            name,
            request,
            response_id: None,
            terminal: false,
            output: Vec::new(),
        }
    }

    fn observe_base(
        &mut self,
        frame: &str,
        obj: &Map<String, Value>,
    ) -> Result<ChannelObservation> {
        let event_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if self.terminal {
            return Err(AiError::invalid_output(
                self.id,
                format!("{} emitted {event_type} after a terminal event", self.name),
                Some(frame.to_owned()),
            ));
        }
        if event_type == "error" {
            self.terminal = true;
            return Ok(ChannelObservation::ProviderFailure {
                error: provider_failure(obj, &format!("{} stream error", self.name), frame),
            });
        }
        if event_type == "response.failed" {
            self.terminal = true;
            if let Some(ref current_id) = self.response_id
                && let Some(ev_id) = obj
                    .get("response")
                    .and_then(|r| r.get("id"))
                    .and_then(Value::as_str)
                && ev_id != current_id
            {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} response ID changed during execution", self.name),
                    Some(frame.to_owned()),
                ));
            }
            return Ok(ChannelObservation::ProviderFailure {
                error: provider_failure(obj, &format!("{} response failed", self.name), frame),
            });
        }
        if event_type == "response.created" {
            if self.response_id.is_some() {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} emitted duplicate response.created", self.name),
                    Some(frame.to_owned()),
                ));
            }
            let Some(created) = obj
                .get("response")
                .and_then(|r| r.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} response.created is missing response.id", self.name),
                    Some(frame.to_owned()),
                ));
            };
            self.response_id = Some(created.to_owned());
            return Ok(ChannelObservation::Frame {
                frame: frame.to_owned(),
            });
        }
        if !event_type.starts_with("response.") {
            return Ok(ChannelObservation::Frame {
                frame: frame.to_owned(),
            });
        }
        let Some(ref current_id) = self.response_id else {
            return Err(AiError::invalid_output(
                self.id,
                format!("{} emitted {event_type} before response.created", self.name),
                Some(frame.to_owned()),
            ));
        };
        if let Some(ev_id) = obj
            .get("response")
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            && ev_id != current_id
        {
            return Err(AiError::invalid_output(
                self.id,
                format!("{} response ID changed during execution", self.name),
                Some(frame.to_owned()),
            ));
        }
        if event_type == "response.completed" {
            self.terminal = true;
            return Ok(ChannelObservation::Completed {
                frame: frame.to_owned(),
                checkpoint: None,
            });
        }
        if event_type == "response.incomplete" {
            self.terminal = true;
            return Ok(ChannelObservation::Incomplete {
                frame: frame.to_owned(),
            });
        }
        Ok(ChannelObservation::Frame {
            frame: frame.to_owned(),
        })
    }
}

impl WebSocketChannelDriver for OpenResponsesContinuationDriver {
    fn create(&mut self, checkpoint: Option<&ChannelCheckpoint>) -> Result<ChannelCreate> {
        self.output.clear();
        self.response_id = None;
        self.terminal = false;

        if let Some(cp) = checkpoint
            && cp.protocol == WS_CHECKPOINT_PROTOCOL
            && let Some(prev) = decode_ws_checkpoint(&cp.value)
            && let Some(delta) = incremental_delta(&self.request, &prev)
        {
            let mut msg = Map::with_capacity(self.request.len() + 1);
            let mut delta = Some(delta);
            for (k, v) in &self.request {
                if k == "input" {
                    if let Some(items) = delta.take() {
                        msg.insert(k.clone(), Value::Array(items));
                    }
                } else {
                    msg.insert(k.clone(), v.clone());
                }
            }
            msg.insert(
                "previous_response_id".into(),
                Value::String(prev.response_id.to_owned()),
            );
            let text = serde_json::to_string(&msg).map_err(|e| {
                AiError::invalid_request(format!("Failed to serialize WS create: {e}"))
            })?;
            return Ok(ChannelCreate {
                message: text,
                mode: ChannelMode::Incremental,
            });
        }

        let text = serde_json::to_string(&self.request)
            .map_err(|e| AiError::invalid_request(format!("Failed to serialize WS create: {e}")))?;
        Ok(ChannelCreate {
            message: text,
            mode: ChannelMode::Full,
        })
    }

    fn observe(&mut self, create: &ChannelCreate, frame: &str) -> Result<ChannelObservation> {
        // Fast path for high-frequency non-terminal frames (e.g. output_text / reasoning / tool-args
        // deltas): peek only `type` and optional `response.id` via borrowed deserialization, avoiding
        // full `serde_json::Value` tree materialization on every WebSocket delta frame.
        #[derive(Deserialize)]
        struct WsResponseId<'a> {
            #[serde(default, borrow)]
            id: Option<Cow<'a, str>>,
        }
        #[derive(Deserialize)]
        struct WsFramePeek<'a> {
            #[serde(rename = "type", default, borrow)]
            event_type: Option<Cow<'a, str>>,
            #[serde(default)]
            response: Option<WsResponseId<'a>>,
        }
        if let Ok(peek) = serde_json::from_str::<WsFramePeek<'_>>(frame)
            && let Some(event_type) = peek.event_type.as_deref()
            && !matches!(
                event_type,
                "error"
                    | "response.created"
                    | "response.failed"
                    | "response.completed"
                    | "response.incomplete"
                    | "response.output_item.done"
            )
        {
            if self.terminal {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} emitted {event_type} after a terminal event", self.name),
                    Some(frame.to_owned()),
                ));
            }
            if !event_type.starts_with("response.") {
                return Ok(ChannelObservation::Frame {
                    frame: frame.to_owned(),
                });
            }
            let Some(ref current_id) = self.response_id else {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} emitted {event_type} before response.created", self.name),
                    Some(frame.to_owned()),
                ));
            };
            if let Some(ev_id) = peek.response.as_ref().and_then(|r| r.id.as_deref())
                && ev_id != current_id
            {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} response ID changed during execution", self.name),
                    Some(frame.to_owned()),
                ));
            }
            return Ok(ChannelObservation::Frame {
                frame: frame.to_owned(),
            });
        }

        let parsed: Value = serde_json::from_str(frame).map_err(|err| {
            AiError::invalid_output(
                self.id,
                format!("Invalid {} WebSocket event: {err}", self.name),
                Some(frame.to_owned()),
            )
        })?;
        let Value::Object(mut obj) = parsed else {
            return Err(AiError::invalid_output(
                self.id,
                format!("Invalid {} WebSocket event: expected object", self.name),
                Some(frame.to_owned()),
            ));
        };
        if !obj.contains_key("type") {
            if obj.get("error").is_some_and(|v| !v.is_null()) {
                obj.insert("type".into(), Value::String("error".into()));
            } else {
                obj.insert("type".into(), Value::String("ignored".into()));
            }
        }
        let obs = self.observe_base(frame, &obj)?;
        if obj.get("type").and_then(Value::as_str) == Some("response.output_item.done")
            && let Some(item) = obj.remove("item").filter(Value::is_object)
        {
            self.output.push(item);
        }

        match obs {
            ChannelObservation::ProviderFailure { error } => {
                let (_, rejection_code) = error_detail(&obj);
                if rejection_code.as_deref() == Some("previous_response_not_found") {
                    return Ok(rejected_observation(error, NetworkRecovery::RetryFull));
                }
                if rejection_code.as_deref() == Some("websocket_connection_limit_reached") {
                    return Ok(rejected_observation(
                        error,
                        NetworkRecovery::RotateAndRetryFull,
                    ));
                }
                if create.mode == ChannelMode::Incremental
                    && matches!(error.reason(), AiErrorReason::InvalidRequest { .. })
                {
                    return Ok(rejected_observation(error, NetworkRecovery::RetryFull));
                }
                Ok(ChannelObservation::ProviderFailure { error })
            }
            ChannelObservation::Completed { frame, .. } => {
                let has_trigger = self
                    .request
                    .get("input")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter().any(|item| {
                            item.get("type").and_then(Value::as_str) == Some("compaction_trigger")
                        })
                    });
                if has_trigger {
                    return Ok(ChannelObservation::Completed {
                        frame,
                        checkpoint: None,
                    });
                }
                let resp_id = obj
                    .get("response")
                    .and_then(|r| r.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned);
                let Some(resp_id) = resp_id else {
                    return Ok(ChannelObservation::Completed {
                        frame,
                        checkpoint: None,
                    });
                };
                let mut done_output = std::mem::take(&mut self.output);
                // Completion can re-encrypt reasoning. Callers replay the item already emitted by output_item.done.
                let completed_output = obj
                    .get_mut("response")
                    .and_then(Value::as_object_mut)
                    .and_then(|r| r.remove("output"))
                    .and_then(|v| match v {
                        Value::Array(arr) if !arr.is_empty() => Some(arr),
                        _ => None,
                    });
                let output = match completed_output {
                    Some(items) => items
                        .into_iter()
                        .map(|item| {
                            if item.get("type").and_then(Value::as_str) == Some("reasoning")
                                && let Some(id) = item.get("id").and_then(Value::as_str)
                                && let Some(pos) = done_output.iter().position(|done| {
                                    done.get("type").and_then(Value::as_str) == Some("reasoning")
                                        && done.get("id").and_then(Value::as_str) == Some(id)
                                })
                            {
                                done_output.swap_remove(pos)
                            } else {
                                item
                            }
                        })
                        .collect(),
                    None => done_output,
                };
                // Build the map directly: `json!` expands expressions to `to_value(&expr)` and would deep-copy.
                let mut value = Map::with_capacity(4);
                value.insert("version".into(), Value::from(WS_CHECKPOINT_VERSION));
                value.insert("responseID".into(), Value::String(resp_id));
                value.insert(
                    "request".into(),
                    Value::Object(std::mem::take(&mut self.request)),
                );
                value.insert("output".into(), Value::Array(output));
                let cp = ChannelCheckpoint {
                    protocol: WS_CHECKPOINT_PROTOCOL.to_owned(),
                    value: Value::Object(value),
                };
                Ok(ChannelObservation::Completed {
                    frame,
                    checkpoint: Some(cp),
                })
            }
            other => Ok(other),
        }
    }
}

fn rejected_observation(error: AiError, recovery: NetworkRecovery) -> ChannelObservation {
    let message = error.message().to_owned();
    let body = error.body().map(str::to_owned);
    let http = error.http().cloned();
    ChannelObservation::Rejected {
        recovery,
        error: AiError::new(
            AiErrorReason::Network {
                transport: TransportType::Websocket,
                operation: TransportOperation::Read,
                url: None,
                phase: Some(NetworkPhase::Receive),
                delivery: Some(NetworkDelivery::Rejected),
                recovery: Some(recovery),
            },
            message,
        )
        .with_body(body)
        .with_http(http),
    }
}

struct WsCheckpointData<'a> {
    response_id: &'a str,
    request: &'a Map<String, Value>,
    output: &'a [Value],
}

fn decode_ws_checkpoint(val: &Value) -> Option<WsCheckpointData<'_>> {
    let obj = val.as_object()?;
    if obj.get("version").and_then(Value::as_u64) != Some(WS_CHECKPOINT_VERSION) {
        return None;
    }
    let response_id = obj
        .get("responseID")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())?;
    let request = obj.get("request")?.as_object()?;
    let output = obj.get("output")?.as_array()?;
    Some(WsCheckpointData {
        response_id,
        request,
        output,
    })
}

/// Key-order-independent equality matching canonical JSON serialization (including `-0.0 != 0.0`).
fn ws_value_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(aa), Value::Array(ba)) => {
            aa.len() == ba.len() && aa.iter().zip(ba).all(|(x, y)| ws_value_eq(x, y))
        }
        (Value::Object(am), Value::Object(bm)) => {
            am.len() == bm.len()
                && am
                    .iter()
                    .all(|(k, av)| bm.get(k).is_some_and(|bv| ws_value_eq(av, bv)))
        }
        (Value::Number(an), Value::Number(bn)) => {
            an == bn && an.as_f64().map(f64::to_bits) == bn.as_f64().map(f64::to_bits)
        }
        _ => a == b,
    }
}

fn opt_ws_value_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(av), Some(bv)) => ws_value_eq(av, bv),
        (None, None) => true,
        _ => false,
    }
}

fn nullable_ws_value_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    ws_value_eq(a.unwrap_or(&Value::Null), b.unwrap_or(&Value::Null))
}

fn as_output_text_part(part: &Value) -> Option<&Map<String, Value>> {
    part.as_object()
        .filter(|p| p.get("type").and_then(Value::as_str) == Some("output_text"))
}

fn assistant_content_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(Value::Array(ap)), Some(Value::Array(bp))) => {
            ap.len() == bp.len()
                && ap.iter().zip(bp).all(|(x, y)| {
                    match (as_output_text_part(x), as_output_text_part(y)) {
                        (Some(xo), Some(yo)) => {
                            nullable_ws_value_eq(xo.get("text"), yo.get("text"))
                        }
                        (None, None) => ws_value_eq(x, y),
                        _ => false,
                    }
                })
        }
        _ => nullable_ws_value_eq(a, b),
    }
}

/// Compare a normalized `type: "message", role: "assistant"` item (whose `"type"` is stripped)
/// against a raw object that did not take the assistant-message branch (e.g. omitted `"type"`).
fn assistant_message_eq_raw(msg: &Map<String, Value>, raw: &Map<String, Value>) -> bool {
    if raw.len() != 2 + usize::from(msg.contains_key("phase"))
        || raw.get("role").and_then(Value::as_str) != Some("assistant")
        || !opt_ws_value_eq(msg.get("phase"), raw.get("phase"))
    {
        return false;
    }
    let Some(raw_content) = raw.get("content") else {
        return false;
    };
    match (msg.get("content"), raw_content) {
        (Some(Value::Array(ap)), Value::Array(bp)) => {
            ap.len() == bp.len()
                && ap.iter().zip(bp).all(|(part, raw_part)| {
                    let Some(po) = as_output_text_part(part) else {
                        return ws_value_eq(part, raw_part);
                    };
                    let Some(ro) = as_output_text_part(raw_part) else {
                        return false;
                    };
                    ro.len() == 2
                        && ro
                            .get("text")
                            .is_some_and(|rt| nullable_ws_value_eq(po.get("text"), Some(rt)))
                })
        }
        (other, raw_other) => nullable_ws_value_eq(other, Some(raw_other)),
    }
}

fn ws_function_call_args_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    fn normalize(v: Option<&Value>) -> Cow<'_, Value> {
        match v {
            Some(val @ Value::String(s)) => {
                serde_json::from_str::<Value>(s).map_or(Cow::Borrowed(val), Cow::Owned)
            }
            Some(other) => Cow::Borrowed(other),
            None => Cow::Borrowed(&Value::Null),
        }
    }
    if let (Some(Value::String(sa)), Some(Value::String(sb))) = (a, b)
        && sa == sb
    {
        return true;
    }
    ws_value_eq(&normalize(a), &normalize(b))
}

enum WsItemKind<'a> {
    AssistantMessage(&'a Map<String, Value>),
    FunctionCall(&'a Map<String, Value>),
    CustomToolCall(&'a Map<String, Value>),
    Reasoning(&'a Map<String, Value>),
    Other,
}

fn classify_ws_item(value: &Value) -> WsItemKind<'_> {
    let Some(obj) = value.as_object() else {
        return WsItemKind::Other;
    };
    match obj.get("type").and_then(Value::as_str).unwrap_or("") {
        "message" if obj.get("role").and_then(Value::as_str) == Some("assistant") => {
            WsItemKind::AssistantMessage(obj)
        }
        "function_call" => WsItemKind::FunctionCall(obj),
        "custom_tool_call" => WsItemKind::CustomToolCall(obj),
        "reasoning" => WsItemKind::Reasoning(obj),
        _ => WsItemKind::Other,
    }
}

fn comparable_ws_item_eq(a: &Value, b: &Value) -> bool {
    match (classify_ws_item(a), classify_ws_item(b)) {
        (WsItemKind::AssistantMessage(ao), WsItemKind::AssistantMessage(bo)) => {
            opt_ws_value_eq(ao.get("phase"), bo.get("phase"))
                && assistant_content_eq(ao.get("content"), bo.get("content"))
        }
        (WsItemKind::AssistantMessage(ao), WsItemKind::Other) => b
            .as_object()
            .is_some_and(|bo| assistant_message_eq_raw(ao, bo)),
        (WsItemKind::Other, WsItemKind::AssistantMessage(bo)) => a
            .as_object()
            .is_some_and(|ao| assistant_message_eq_raw(bo, ao)),
        (WsItemKind::FunctionCall(ao), WsItemKind::FunctionCall(bo)) => {
            nullable_ws_value_eq(ao.get("call_id"), bo.get("call_id"))
                && nullable_ws_value_eq(ao.get("name"), bo.get("name"))
                && ws_function_call_args_eq(ao.get("arguments"), bo.get("arguments"))
        }
        (WsItemKind::CustomToolCall(ao), WsItemKind::CustomToolCall(bo)) => {
            nullable_ws_value_eq(ao.get("call_id"), bo.get("call_id"))
                && nullable_ws_value_eq(ao.get("name"), bo.get("name"))
                && nullable_ws_value_eq(ao.get("input"), bo.get("input"))
        }
        (WsItemKind::Reasoning(ao), WsItemKind::Reasoning(bo)) => {
            opt_ws_value_eq(ao.get("summary"), bo.get("summary"))
                && opt_ws_value_eq(ao.get("encrypted_content"), bo.get("encrypted_content"))
        }
        (WsItemKind::Other, WsItemKind::Other) => ws_value_eq(a, b),
        _ => false,
    }
}

fn is_ws_invariant_ignored(key: &str) -> bool {
    matches!(key, "type" | "input" | "previous_response_id")
}

fn ws_invariant_eq(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    let a_count = a.keys().filter(|k| !is_ws_invariant_ignored(k)).count();
    let b_count = b.keys().filter(|k| !is_ws_invariant_ignored(k)).count();
    if a_count != b_count {
        return false;
    }
    a.iter().all(|(k, av)| {
        if is_ws_invariant_ignored(k) {
            return true;
        }
        let Some(bv) = b.get(k) else {
            return false;
        };
        k == "max_output_tokens" || ws_value_eq(av, bv)
    })
}

fn incremental_delta(
    request: &Map<String, Value>,
    checkpoint: &WsCheckpointData<'_>,
) -> Option<Vec<Value>> {
    let input = request.get("input")?.as_array()?;
    let prev_input = checkpoint.request.get("input")?.as_array()?;
    let baseline_len = prev_input.len() + checkpoint.output.len();
    if input.len() <= baseline_len {
        return None;
    }
    if !ws_invariant_eq(request, checkpoint.request) {
        return None;
    }
    if !prev_input
        .iter()
        .chain(checkpoint.output.iter())
        .zip(input.iter())
        .all(|(base_item, item)| comparable_ws_item_eq(base_item, item))
    {
        return None;
    }
    Some(input[baseline_len..].to_vec())
}

#[cfg(all(test, feature = "openai"))]
mod ws_driver_unit_tests {
    use serde_json::{Map, Value, json};

    use crate::api::LanguageProtocol;
    use crate::transport::websocket::{ChannelMode, ChannelObservation};
    use crate::{AiErrorReason, NetworkRecovery};

    fn schema_obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn websocket_continuation_driver_edge_cases() {
        let ws_support = crate::protocols::openai_responses::OpenAiResponsesProtocol
            .websocket_support()
            .unwrap();

        // 1. Out-of-order event before `response.created`, duplicate `response.created`, mismatched response ID,
        //    keepalive before `response.created`, and `websocket_connection_limit_reached` -> RotateAndRetryFull.
        let body = schema_obj(json!({
            "model": "gpt-5.4",
            "input": [{ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "hi" }] }],
            "max_output_tokens": 100
        }));
        let mut driver = (ws_support.make_driver)(body.clone()).unwrap();
        let create = driver.create(None).unwrap();
        assert_eq!(create.mode, ChannelMode::Full);

        // Keepalive before response.created is tolerated.
        let obs = driver.observe(&create, r#"{"type":"keepalive"}"#).unwrap();
        assert!(matches!(obs, ChannelObservation::Frame { .. }));

        // Response event before response.created is rejected.
        let err = driver
            .observe(
                &create,
                r#"{"type":"response.output_text.delta","delta":"x"}"#,
            )
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

        // Fresh driver: duplicate response.created rejected.
        let mut driver2 = (ws_support.make_driver)(body.clone()).unwrap();
        let c2 = driver2.create(None).unwrap();
        driver2
            .observe(&c2, r#"{"type":"response.created","response":{"id":"r1"}}"#)
            .unwrap();
        let err = driver2
            .observe(&c2, r#"{"type":"response.created","response":{"id":"r1"}}"#)
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

        // Mismatched response ID rejected.
        let err = driver2
            .observe(
                &c2,
                r#"{"type":"response.completed","response":{"id":"r2"}}"#,
            )
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

        // Connection limit reached -> RotateAndRetryFull.
        let mut driver3 = (ws_support.make_driver)(body.clone()).unwrap();
        let c3 = driver3.create(None).unwrap();
        let obs = driver3
        .observe(
            &c3,
            r#"{"type":"error","error":{"code":"websocket_connection_limit_reached","message":"60m limit"}}"#,
        )
        .unwrap();
        assert!(matches!(
            obs,
            ChannelObservation::Rejected {
                recovery: NetworkRecovery::RotateAndRetryFull,
                ..
            }
        ));

        // Continuation allows changing `max_output_tokens` value, but removing it forces Full.
        let mut d4 = (ws_support.make_driver)(body).unwrap();
        let c4 = d4.create(None).unwrap();
        d4.observe(
            &c4,
            r#"{"type":"response.created","response":{"id":"resp_a"}}"#,
        )
        .unwrap();
        let cp = match d4
            .observe(
                &c4,
                r#"{"type":"response.completed","response":{"id":"resp_a"}}"#,
            )
            .unwrap()
        {
            ChannelObservation::Completed { checkpoint, .. } => checkpoint.unwrap(),
            other => panic!("expected Completed, got {other:?}"),
        };

        let body_bigger_budget = schema_obj(json!({
            "model": "gpt-5.4",
            "input": [
                { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "hi" }] },
                { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "next" }] }
            ],
            "max_output_tokens": 200
        }));
        let mut d5 = (ws_support.make_driver)(body_bigger_budget).unwrap();
        let c5 = d5.create(Some(&cp)).unwrap();
        assert_eq!(c5.mode, ChannelMode::Incremental);

        let body_no_budget = schema_obj(json!({
            "model": "gpt-5.4",
            "input": [
                { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "hi" }] },
                { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "next" }] }
            ]
        }));
        let mut d6 = (ws_support.make_driver)(body_no_budget).unwrap();
        let c6 = d6.create(Some(&cp)).unwrap();
        assert_eq!(c6.mode, ChannelMode::Full);
    }

    #[test]
    fn comparable_ws_item_eq_and_wire_order_parity() {
        use super::{comparable_ws_item_eq, to_ws_response_create, ws_invariant_eq};

        // Assistant message strips `type`, extra fields, and `output_text` annotations,
        // and matches a raw object that omitted `type` (without stripping the raw object's extras).
        let typed = json!({
            "type": "message",
            "id": "msg_1",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": "hi", "annotations": [] }]
        });
        let typed_other = json!({
            "type": "message",
            "role": "assistant",
            "status": "completed",
            "content": [{ "text": "hi", "type": "output_text" }]
        });
        let untyped_clean = json!({
            "role": "assistant",
            "content": [{ "type": "output_text", "text": "hi" }]
        });
        let untyped_extra = json!({
            "role": "assistant",
            "content": [{ "type": "output_text", "text": "hi", "annotations": [] }]
        });
        assert!(comparable_ws_item_eq(&typed, &typed_other));
        assert!(comparable_ws_item_eq(&typed, &untyped_clean));
        assert!(comparable_ws_item_eq(&untyped_clean, &typed));
        assert!(!comparable_ws_item_eq(&typed, &untyped_extra));

        // `phase` distinguishes absent from explicit `null`; `content` treats absent as `null`.
        let with_null_phase = json!({
            "type": "message",
            "role": "assistant",
            "content": null,
            "phase": null
        });
        let without_phase = json!({ "type": "message", "role": "assistant" });
        let without_phase_null_content = json!({
            "type": "message",
            "role": "assistant",
            "content": null
        });
        assert!(!comparable_ws_item_eq(&with_null_phase, &without_phase));
        assert!(comparable_ws_item_eq(
            &without_phase,
            &without_phase_null_content
        ));

        // `function_call.arguments` parses JSON strings and compares key-order independently.
        assert!(comparable_ws_item_eq(
            &json!({ "type": "function_call", "call_id": "c1", "name": "f", "arguments": "{\"b\":2,\"a\":1}", "id": "fc_1" }),
            &json!({ "type": "function_call", "call_id": "c1", "name": "f", "arguments": "{ \"a\": 1, \"b\": 2 }" }),
        ));
        assert!(comparable_ws_item_eq(
            &json!({ "type": "function_call", "call_id": "c1", "name": "f", "arguments": "null" }),
            &json!({ "type": "function_call", "call_id": "c1", "name": "f" }),
        ));
        assert!(comparable_ws_item_eq(
            &json!({ "type": "function_call", "call_id": "c1", "name": "f", "arguments": "not-json" }),
            &json!({ "type": "function_call", "call_id": "c1", "name": "f", "arguments": "\"not-json\"" }),
        ));

        // `reasoning` distinguishes absent from explicit `null` for `summary` and `encrypted_content`.
        assert!(comparable_ws_item_eq(
            &json!({ "type": "reasoning", "id": "rs_1", "summary": [] }),
            &json!({ "type": "reasoning", "summary": [] }),
        ));
        assert!(!comparable_ws_item_eq(
            &json!({ "type": "reasoning", "summary": null }),
            &json!({ "type": "reasoning" }),
        ));

        // Numbers match canonical JSON formatting (`1 != 1.0`, `-0.0 != 0.0`).
        assert!(!comparable_ws_item_eq(&json!(1), &json!(1.0)));
        assert!(!comparable_ws_item_eq(&json!(-0.0), &json!(0.0)));

        // `ws_invariant_eq` ignores `type`/`input`/`previous_response_id` and key order,
        // and treats any present `max_output_tokens` as equal.
        let inv_a = schema_obj(json!({
            "type": "response.create",
            "model": "gpt-5.4",
            "input": [1],
            "max_output_tokens": null,
            "metadata": { "a": 1, "b": 2 }
        }));
        let inv_b = schema_obj(json!({
            "metadata": { "b": 2, "a": 1 },
            "model": "gpt-5.4",
            "previous_response_id": "resp_1",
            "input": [1, 2],
            "max_output_tokens": 500
        }));
        assert!(ws_invariant_eq(&inv_a, &inv_b));

        // `to_ws_response_create` keeps `type` first and strips HTTP-only fields.
        let ws_body = to_ws_response_create(schema_obj(json!({
            "model": "gpt-5.4",
            "stream": true,
            "stream_options": { "include_obfuscation": false },
            "background": false,
            "input": []
        })))
        .unwrap();
        let keys: Vec<&str> = ws_body.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["type", "model", "input"]);
        assert_eq!(ws_body["type"], json!("response.create"));
    }

    #[test]
    fn websocket_checkpoint_prefers_completed_output_and_keeps_done_reasoning() {
        let ws_support = crate::protocols::openai_responses::OpenAiResponsesProtocol
            .websocket_support()
            .unwrap();
        let body = schema_obj(json!({
            "model": "gpt-5.4",
            "input": [{ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "hi" }] }]
        }));

        // Non-empty response.output wins, except reasoning items with a matching id keep output_item.done.
        let mut driver = (ws_support.make_driver)(body.clone()).unwrap();
        let create = driver.create(None).unwrap();
        driver
            .observe(
                &create,
                r#"{"type":"response.created","response":{"id":"r1"}}"#,
            )
            .unwrap();
        driver
            .observe(
                &create,
                r#"{"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"enc_done"}}"#,
            )
            .unwrap();
        driver
            .observe(
                &create,
                r#"{"type":"response.output_item.done","item":{"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"streamed"}]}}"#,
            )
            .unwrap();
        let cp = match driver
            .observe(
                &create,
                r#"{"type":"response.completed","response":{"id":"r1","output":[{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"enc_reencrypted"},{"type":"reasoning","id":"rs_2","summary":[],"encrypted_content":"enc_new"},{"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"final"}]},{"type":"message","id":"msg_2","role":"assistant","content":[{"type":"output_text","text":"extra"}]}]}}"#,
            )
            .unwrap()
        {
            ChannelObservation::Completed { checkpoint, .. } => checkpoint.unwrap(),
            other => panic!("expected Completed, got {other:?}"),
        };
        assert_eq!(
            cp.value["output"],
            json!([
                {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"enc_done"},
                {"type":"reasoning","id":"rs_2","summary":[],"encrypted_content":"enc_new"},
                {"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"final"}]},
                {"type":"message","id":"msg_2","role":"assistant","content":[{"type":"output_text","text":"extra"}]}
            ])
        );

        // Empty response.output falls back to output_item.done.
        let mut driver2 = (ws_support.make_driver)(body).unwrap();
        let c2 = driver2.create(None).unwrap();
        driver2
            .observe(&c2, r#"{"type":"response.created","response":{"id":"r2"}}"#)
            .unwrap();
        driver2
            .observe(
                &c2,
                r#"{"type":"response.output_item.done","item":{"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"done"}]}}"#,
            )
            .unwrap();
        let cp2 = match driver2
            .observe(
                &c2,
                r#"{"type":"response.completed","response":{"id":"r2","output":[]}}"#,
            )
            .unwrap()
        {
            ChannelObservation::Completed { checkpoint, .. } => checkpoint.unwrap(),
            other => panic!("expected Completed, got {other:?}"),
        };
        assert_eq!(
            cp2.value["output"],
            json!([{"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"done"}]}])
        );
    }
}

#[cfg(all(test, feature = "openai"))]
mod audio_unit_tests {
    use serde_json::json;

    use crate::schema::media::{MediaAsset, MediaInfo};
    use crate::schema::messages::MediaPart;

    #[test]
    fn lowers_inline_audio_as_input_audio() {
        let wav = MediaPart::new(MediaAsset::from_base64("UklGRg==", "audio/wav"));
        assert_eq!(
            super::lower_media(&wav, "openai", "OpenAI Responses", None).unwrap(),
            json!({ "type": "input_audio", "audio_url": "data:audio/wav;base64,UklGRg==" })
        );
        let pcm = MediaPart::new(MediaAsset::from_base64("AAECAw==", "audio/pcm").with_info(
            MediaInfo {
                sample_rate: Some(16000),
                ..Default::default()
            },
        ));
        assert_eq!(
            super::lower_media(&pcm, "openai", "OpenAI Responses", None).unwrap(),
            json!({
                "type": "input_audio",
                "audio_url": "data:audio/pcm;base64,AAECAw==",
                "format": { "type": "audio/pcm", "sample_rate": 16000 }
            })
        );
    }

    #[test]
    fn hosted_tool_null_action_defaults_to_empty_object() {
        let model = crate::providers::openai::OpenAi::from_env()
            .api_key("test")
            .model("gpt-5.4");
        let req = crate::Request::prompt(model, "hi");
        let mut parser = super::ResponsesParser::new(&req, true);
        for (item_type, expected_name) in [
            ("web_search_call", "web_search"),
            ("web_search_preview_call", "web_search_preview"),
            ("computer_call", "computer_use"),
        ] {
            let item = json!({
                "id": "it_1",
                "type": item_type,
                "status": "completed",
                "action": null
            });
            let mut events = Vec::new();
            assert!(
                parser
                    .on_hosted_tool_done(&mut events, item.as_object().unwrap(), "it_1")
                    .unwrap()
            );
            let call = events
                .iter()
                .find_map(|ev| match ev {
                    crate::StreamEvent::ToolCall(tc) => Some(tc),
                    _ => None,
                })
                .unwrap();
            assert_eq!(call.name, expected_name);
            assert_eq!(call.input, json!({}));
        }
    }

    #[test]
    fn file_search_call_null_queries_defaults_to_empty_array() {
        let model = crate::providers::openai::OpenAi::from_env()
            .api_key("test")
            .model("gpt-5.4");
        let req = crate::Request::prompt(model, "hi");
        let mut parser = super::ResponsesParser::new(&req, true);
        let item = json!({
            "id": "fs_1",
            "type": "file_search_call",
            "status": "completed",
            "queries": null
        });
        let mut events = Vec::new();
        assert!(
            parser
                .on_hosted_tool_done(&mut events, item.as_object().unwrap(), "fs_1")
                .unwrap()
        );
        let call = events
            .iter()
            .find_map(|ev| match ev {
                crate::StreamEvent::ToolCall(tc) => Some(tc),
                _ => None,
            })
            .unwrap();
        assert_eq!(call.name, "file_search");
        assert_eq!(call.input, json!({ "queries": [] }));
    }
}
