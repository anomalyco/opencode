//! OpenAI Responses wire protocol (`POST /responses`, HTTP SSE + WebSocket + compaction).
//!
//! Port of `packages/ai/src/protocols/openai-responses.ts`: a thin adapter on top of the
//! shared [`crate::protocols::open_responses`] engine adding OpenAI-specific options
//! (`contextManagement`, `reasoningMode`, `reasoningContext`, `experimental.persistentReasoning`),
//! request cache TTL, GPT-6+ effort-update defaults, `additional_tools` in-place tool updates,
//! native `namespace` tools, `image_generation` / `video_read` hosted tools, `input_video_reference`
//! and inline `input_audio` media lowering, and the `openai-beta` WebSocket handshake header.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::api::{Api, CompactionProtocol, LanguageProtocol, WebSocketProtocolSupport};
use crate::error::{AiError, Result};
use crate::protocols::compaction::OpenAiResponsesCompaction;
use crate::protocols::open_responses::{
    self, HostedToolDef, ProviderAdapter, common_hosted_tool, decode_stream_with_adapter,
    decode_ws_stream_with_adapter, insert_generation_fields, lower_choice,
    lower_conversation_with_tool_changes, lower_custom_tool, lower_function_tool, named_tool,
    resolve_options,
};
pub(crate) use crate::protocols::open_responses_channel::OpenResponsesContinuationDriver;
use crate::protocols::open_responses_channel::to_ws_response_create;
use crate::protocols::openai_freeform::{self, CustomToolSpec};
use crate::protocols::prepare::{adds_tools, resolve_effort_updates};
use crate::protocols::shared::{apply_openai_request_ttl, flatten_tools};
use crate::schema::events::EventStream;
use crate::schema::media::MediaKind;
use crate::schema::messages::MediaPart;
use crate::schema::options::{
    CachePolicy, NativeOptions, ReasoningEffort, ToolUpdateKind, format_cache_ttl,
};
use crate::schema::request::Request;
use crate::schema::tools::{
    ToolChanges, ToolChoice, ToolDefinition, ToolEntry, ToolResultContentPart, ToolResultValue,
};
use crate::transport::ExecutedResponse;
use crate::transport::websocket::WebSocketChannelExecution;

pub const OPENAI_RESPONSES_ADAPTER: &str = "openai-responses";
const NAME: &str = "OpenAI Responses";
pub const PATH: &str = open_responses::PATH;
pub const WEBSOCKET_PROTOCOL_HEADER: &str = "responses_websockets=2026-02-06";
pub const WEBSOCKET_ROTATE_AFTER: Duration = Duration::from_secs(55 * 60);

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
        decode_ws_stream: Box::new(decode_ws_frame_stream),
    }
}

pub(crate) fn decode_ws_frame_stream(
    request: &Request,
    execution: WebSocketChannelExecution,
) -> EventStream {
    decode_ws_stream_with_adapter(request, execution, Arc::new(OpenAiAdapter))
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

    fn supports_namespaces(&self) -> bool {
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
        let mut support =
            channel_support(OPENAI_RESPONSES_ADAPTER, NAME, Some(WEBSOCKET_ROTATE_AFTER));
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
        decode_stream_with_adapter(request, response, Arc::new(OpenAiAdapter))
    }
}

// =============================================================================
// OpenAI Adapter on the Shared Open Responses Engine
// =============================================================================

pub(crate) struct OpenAiAdapter;

impl ProviderAdapter for OpenAiAdapter {
    fn id(&self) -> &'static str {
        OPENAI_RESPONSES_ADAPTER
    }

    fn name(&self) -> &'static str {
        NAME
    }

    fn supports_async_tools(&self) -> bool {
        true
    }

    fn lower_media(&self, part: &MediaPart, request: &Request) -> Option<Value> {
        // A video uploaded through the Files API goes as a reference the `video_read` tool reads.
        if part.media.kind() == MediaKind::Video
            && let Some(file_id) = part.media.provider_ref_id(request.model.provider())
        {
            return Some(json!({
                "type": "input_video_reference",
                "execution": "server",
                "file_id": file_id,
            }));
        }
        // Inline audio goes as an `input_audio` data URL; headerless PCM also needs its sample rate.
        if part.media.kind() == MediaKind::Audio
            && let Some(data_url) = part.media.inline_data_url()
        {
            let mut obj = Map::new();
            obj.insert("type".into(), Value::String("input_audio".into()));
            obj.insert("audio_url".into(), Value::String(data_url));
            if part.media.media_type.eq_ignore_ascii_case("audio/pcm") {
                let mut format = Map::new();
                format.insert("type".into(), Value::String("audio/pcm".into()));
                if let Some(rate) = part.media.info().and_then(|info| info.sample_rate) {
                    format.insert("sample_rate".into(), json!(rate));
                }
                obj.insert("format".into(), Value::Object(format));
            }
            return Some(Value::Object(obj));
        }
        None
    }

    fn restore_hosted_tool_item(&self, item: &Value) -> Option<Value> {
        is_openai_hosted_tool_item(item).then(|| item.clone())
    }

    fn hosted_tool_def(&self, item_type: &str) -> Option<HostedToolDef> {
        let action_or_empty = |item: &Map<String, Value>| {
            item.get("action")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}))
        };
        let call_id_input = |item: &Map<String, Value>| json!({ "call_id": item.get("call_id").cloned().unwrap_or(Value::Null) });
        match item_type {
            "web_search_preview_call" => Some(HostedToolDef {
                name: "web_search_preview",
                input: action_or_empty,
            }),
            "computer_call" => Some(HostedToolDef {
                name: "computer_use",
                input: action_or_empty,
            }),
            "image_generation_call" => Some(HostedToolDef {
                name: "image_generation",
                input: |_| json!({}),
            }),
            // Each `video_read` call and its output arrive as separate items. They're kept whole,
            // frames and audio included, because a stateless follow-up must replay them unchanged.
            "video_metadata_call" | "video_read_call" => Some(HostedToolDef {
                name: "video_read",
                input: |item| {
                    Value::Object(
                        item.iter()
                            .filter(|(k, _)| *k != "id" && *k != "type")
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect(),
                    )
                },
            }),
            "video_metadata_call_output" | "video_read_call_output" => Some(HostedToolDef {
                name: "video_read",
                input: call_id_input,
            }),
            // Persistent reasoning's deadline, time reminders and hosted clock reads.
            "reasoning_deadline" => Some(HostedToolDef {
                name: "reasoning_deadline",
                input: |item| {
                    let mut input = Map::new();
                    input.insert(
                        "deadline".into(),
                        item.get("deadline").cloned().unwrap_or(Value::Null),
                    );
                    if let Some(reason) = item.get("reason").filter(|v| !v.is_null()) {
                        input.insert("reason".into(), reason.clone());
                    }
                    Value::Object(input)
                },
            }),
            "current_time_reminder" => Some(HostedToolDef {
                name: "current_time_reminder",
                input: |item| json!({ "current_time": item.get("current_time").cloned().unwrap_or(Value::Null) }),
            }),
            "clock_call" | "clock_call_output" => Some(HostedToolDef {
                name: "clock",
                input: call_id_input,
            }),
            other => common_hosted_tool(other),
        }
    }

    fn hosted_tool_result(
        &self,
        item_type: &str,
        item: &Map<String, Value>,
    ) -> Result<Option<ToolResultValue>> {
        if item_type != "image_generation_call" {
            return Ok(None);
        }
        if item
            .get("result")
            .is_some_and(|v| !v.is_null() && !v.is_string())
            || item
                .get("output_format")
                .is_some_and(|v| !v.is_null() && !v.is_string())
        {
            return Err(AiError::invalid_output(
                OPENAI_RESPONSES_ADAPTER,
                "OpenAI Responses returned a malformed image_generation_call item",
                None,
            ));
        }
        let Some(b64) = item
            .get("result")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        STANDARD.decode(b64).map_err(|_| {
            AiError::invalid_output(
                OPENAI_RESPONSES_ADAPTER,
                "OpenAI Responses returned invalid image base64",
                None,
            )
        })?;
        let fmt = item
            .get("output_format")
            .and_then(Value::as_str)
            .unwrap_or("png");
        let mime = if fmt == "svg" {
            "image/svg+xml".to_owned()
        } else {
            format!("image/{fmt}")
        };
        Ok(Some(ToolResultValue::Content {
            value: vec![ToolResultContentPart::File {
                uri: Some(format!("data:{mime};base64,{b64}")),
                data: None,
                mime,
                filename: None,
            }],
        }))
    }

    fn handle_hosted_tools(&self) -> bool {
        true
    }
}

// =============================================================================
// OpenAI-Specific Option Validation, Tools & Request Encoding
// =============================================================================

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
const PERSISTENT_ITEMS: [&str; 4] = [
    "reasoning_deadline",
    "current_time_reminder",
    "clock_call",
    "clock_call_output",
];

pub(crate) fn is_persistent_item(item: &Value) -> bool {
    item.get("type")
        .and_then(Value::as_str)
        .is_some_and(|ty| PERSISTENT_ITEMS.contains(&ty))
}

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

fn validate_openai_image_tool(native: &Map<String, Value>) -> Result<Value> {
    let invalid =
        || AiError::invalid_request("OpenAI Responses image generation tool options are invalid");
    if native.get("type").and_then(Value::as_str) != Some("image_generation") {
        return Err(invalid());
    }
    let mut out = Map::new();
    out.insert("type".into(), Value::String("image_generation".into()));

    for field in [
        "action",
        "background",
        "input_fidelity",
        "output_format",
        "quality",
    ] {
        if let Some(v) = native.get(field) {
            let s = v.as_str().ok_or_else(invalid)?;
            out.insert(field.into(), Value::String(s.to_owned()));
        }
    }
    if let Some(v) = native.get("output_compression") {
        let n = v.as_u64().filter(|&n| n <= 100).ok_or_else(invalid)?;
        out.insert("output_compression".into(), Value::Number(n.into()));
    }
    if let Some(v) = native.get("partial_images") {
        let n = v.as_u64().ok_or_else(invalid)?;
        out.insert("partial_images".into(), Value::Number(n.into()));
    }
    if let Some(v) = native.get("size") {
        let valid = v.as_str().is_some_and(|s| {
            if s == "auto" {
                return true;
            }
            s.split_once('x').is_some_and(|(w, h)| {
                w.parse::<u32>().is_ok_and(|n| n > 0) && h.parse::<u32>().is_ok_and(|n| n > 0)
            })
        });
        if !valid {
            return Err(invalid());
        }
        out.insert("size".into(), v.clone());
    }
    Ok(Value::Object(out))
}

fn string_array(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    items.iter().all(Value::is_string).then(|| value.clone())
}

fn validate_openai_web_search_tool(native: &Map<String, Value>) -> Result<Value> {
    let invalid =
        || AiError::invalid_request("OpenAI Responses web_search tool options are invalid");
    let mut out = Map::new();
    out.insert("type".into(), Value::String("web_search".into()));
    if let Some(v) = native.get("external_web_access") {
        out.insert(
            "external_web_access".into(),
            Value::Bool(v.as_bool().ok_or_else(invalid)?),
        );
    }
    if let Some(v) = native.get("filters") {
        let obj = v.as_object().ok_or_else(invalid)?;
        let mut filters = Map::new();
        if let Some(domains) = obj.get("allowed_domains") {
            filters.insert(
                "allowed_domains".into(),
                string_array(domains).ok_or_else(invalid)?,
            );
        }
        out.insert("filters".into(), Value::Object(filters));
    }
    if let Some(v) = native.get("search_content_types") {
        out.insert(
            "search_content_types".into(),
            string_array(v).ok_or_else(invalid)?,
        );
    }
    if let Some(v) = native.get("search_context_size") {
        out.insert(
            "search_context_size".into(),
            Value::String(v.as_str().ok_or_else(invalid)?.to_owned()),
        );
    }
    if let Some(v) = native.get("user_location") {
        let obj = v.as_object().ok_or_else(invalid)?;
        if obj.get("type").and_then(Value::as_str) != Some("approximate") {
            return Err(invalid());
        }
        let mut loc = Map::new();
        loc.insert("type".into(), Value::String("approximate".into()));
        for field in ["city", "country", "region", "timezone"] {
            if let Some(val) = obj.get(field) {
                loc.insert(
                    field.into(),
                    Value::String(val.as_str().ok_or_else(invalid)?.to_owned()),
                );
            }
        }
        out.insert("user_location".into(), Value::Object(loc));
    }
    Ok(Value::Object(out))
}

fn validate_openai_file_search_tool(native: &Map<String, Value>) -> Result<Value> {
    let invalid =
        || AiError::invalid_request("OpenAI Responses file_search tool options are invalid");
    let mut out = Map::new();
    out.insert("type".into(), Value::String("file_search".into()));
    let ids = native
        .get("vector_store_ids")
        .and_then(string_array)
        .ok_or_else(invalid)?;
    out.insert("vector_store_ids".into(), ids);
    if let Some(v) = native.get("max_num_results") {
        let n = v
            .as_u64()
            .filter(|n| (1..=50).contains(n))
            .ok_or_else(invalid)?;
        out.insert("max_num_results".into(), Value::Number(n.into()));
    }
    if let Some(v) = native.get("filters") {
        if !v.is_object() {
            return Err(invalid());
        }
        out.insert("filters".into(), v.clone());
    }
    if let Some(v) = native.get("ranking_options") {
        let obj = v.as_object().ok_or_else(invalid)?;
        let mut ranking = Map::new();
        if let Some(ranker) = obj.get("ranker") {
            ranking.insert(
                "ranker".into(),
                Value::String(ranker.as_str().ok_or_else(invalid)?.to_owned()),
            );
        }
        if let Some(threshold) = obj.get("score_threshold") {
            threshold
                .as_f64()
                .filter(|t| (0.0..=1.0).contains(t))
                .ok_or_else(invalid)?;
            ranking.insert("score_threshold".into(), threshold.clone());
        }
        if let Some(hybrid) = obj.get("hybrid_search") {
            let h = hybrid.as_object().ok_or_else(invalid)?;
            let emb = h
                .get("embedding_weight")
                .filter(|w| w.as_f64().is_some_and(f64::is_finite))
                .ok_or_else(invalid)?;
            let txt = h
                .get("text_weight")
                .filter(|w| w.as_f64().is_some_and(f64::is_finite))
                .ok_or_else(invalid)?;
            ranking.insert(
                "hybrid_search".into(),
                json!({ "embedding_weight": emb, "text_weight": txt }),
            );
        }
        out.insert("ranking_options".into(), Value::Object(ranking));
    }
    Ok(Value::Object(out))
}

fn validate_openai_code_interpreter_tool(native: &Map<String, Value>) -> Result<Value> {
    let invalid =
        || AiError::invalid_request("OpenAI Responses code_interpreter tool options are invalid");
    let container = match native.get("container").ok_or_else(invalid)? {
        Value::String(id) => Value::String(id.clone()),
        Value::Object(obj) if obj.get("type").and_then(Value::as_str) == Some("auto") => {
            let mut c = Map::new();
            c.insert("type".into(), Value::String("auto".into()));
            if let Some(ids) = obj.get("file_ids") {
                c.insert("file_ids".into(), string_array(ids).ok_or_else(invalid)?);
            }
            if let Some(limit) = obj.get("memory_limit") {
                c.insert(
                    "memory_limit".into(),
                    Value::String(limit.as_str().ok_or_else(invalid)?.to_owned()),
                );
            }
            Value::Object(c)
        }
        _ => return Err(invalid()),
    };
    Ok(json!({ "type": "code_interpreter", "container": container }))
}

fn hosted_tool_choice_type(tool: &ToolDefinition) -> Option<&str> {
    let ty = tool
        .native
        .as_ref()?
        .get("openai")?
        .as_object()?
        .get("type")?
        .as_str()?;
    matches!(
        ty,
        "image_generation" | "web_search" | "file_search" | "code_interpreter"
    )
    .then_some(ty)
}

fn validate_openai_video_read_tool(native: &Map<String, Value>) -> Result<Value> {
    if native.get("execution").and_then(Value::as_str) != Some("server") {
        return Err(AiError::invalid_request(
            "OpenAI Responses video_read tool supports only server execution",
        ));
    }
    Ok(json!({ "type": "video_read", "execution": "server" }))
}

pub(crate) fn lower_openai_tool_entry(
    entry: &ToolEntry,
    custom: &BTreeMap<String, CustomToolSpec>,
) -> Result<Value> {
    match entry {
        ToolEntry::Tool(def) => {
            if let Some(openai) = def
                .native
                .as_ref()
                .and_then(|n| n.get("openai"))
                .and_then(Value::as_object)
            {
                match openai.get("type").and_then(Value::as_str) {
                    Some("video_read") => return validate_openai_video_read_tool(openai),
                    Some("image_generation") => return validate_openai_image_tool(openai),
                    Some("web_search") => return validate_openai_web_search_tool(openai),
                    Some("file_search") => return validate_openai_file_search_tool(openai),
                    Some("code_interpreter") => {
                        return validate_openai_code_interpreter_tool(openai);
                    }
                    _ => {}
                }
            }
            if def.native.is_none()
                && let Some(spec) = custom.get(&def.name)
            {
                return Ok(lower_custom_tool(def, spec));
            }
            lower_function_tool(NAME, def)
        }
        ToolEntry::Namespace(ns) => {
            let desc = ns
                .description
                .clone()
                .unwrap_or_else(|| format!("Tools in the {} namespace.", ns.name));
            let lowered = flatten_tools(&ns.tools)
                .iter()
                .map(|leaf| lower_function_tool(NAME, leaf))
                .collect::<Result<Vec<_>>>()?;
            Ok(json!({
                "type": "namespace",
                "name": ns.name,
                "description": desc,
                "tools": lowered,
            }))
        }
    }
}

fn lower_tool_choice_openai(
    choice: &ToolChoice,
    tools: &[ToolEntry],
    custom: &BTreeMap<String, CustomToolSpec>,
) -> Value {
    match choice {
        ToolChoice::Auto { .. } => Value::String("auto".into()),
        ToolChoice::None => Value::String("none".into()),
        ToolChoice::Required { .. } => Value::String("required".into()),
        ToolChoice::Tool { name, .. } => tools
            .iter()
            .find_map(|entry| match entry {
                ToolEntry::Tool(def) if def.name == *name => hosted_tool_choice_type(def),
                _ => None,
            })
            .map_or_else(|| named_tool(name, custom), |ty| json!({ "type": ty })),
    }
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
        "clock_call"
        | "clock_call_output"
        | "video_metadata_call"
        | "video_metadata_call_output"
        | "video_read_call"
        | "video_read_call_output" => has("call_id"),
        _ => false,
    }
}

struct ToolChangeLoweringState<'a> {
    declared: bool,
    unavailable: Vec<String>,
    custom: &'a BTreeMap<String, CustomToolSpec>,
}

impl ToolChangeLoweringState<'_> {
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
            let lowered = changes
                .add
                .iter()
                .map(|entry| lower_openai_tool_entry(entry, self.custom))
                .collect::<Result<Vec<_>>>()?;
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

pub(crate) fn encode_openai_responses_body(request: &Request) -> Result<Map<String, Value>> {
    let management = validate_context_management(&request.native)?;
    let persistent = persistent_reasoning_deadline(&request.native)?;
    let mut options = resolve_options(&request.native);
    if persistent.is_some() && options.truncation.as_deref() == Some("auto") {
        return Err(AiError::invalid_request(
            "OpenAI persistent reasoning requires truncation: \"disabled\"",
        ));
    }
    let reasoning_mode = request.native.get("reasoningMode").and_then(Value::as_str);
    let reasoning_context = request
        .native
        .get("reasoningContext")
        .and_then(Value::as_str);
    let (messages, resolved_effort) =
        resolve_effort_updates(request, options.reasoning_effort.as_deref());
    // Persistent reasoning replaces the effort: OpenAI rejects a request that sets both.
    options.reasoning_effort = resolved_effort.filter(|_| persistent.is_none());

    let custom = openai_freeform::tools(request);

    // Leading tool layout: top-level `tools` or leading `additional_tools` item when model adds tools in place.
    let mut head_items: Vec<Value> = Vec::new();
    let mut top_tools: Vec<Value> = Vec::new();
    if openai_declares_in_place(request) {
        let mut declared_tools = Vec::new();
        for entry in &request.tools {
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
        for entry in &request.tools {
            top_tools.push(lower_openai_tool_entry(entry, &custom)?);
        }
    }

    let mut tool_changes_state = ToolChangeLoweringState {
        declared: !head_items.is_empty(),
        unavailable: Vec::new(),
        custom: &custom,
    };
    let mut conversation = lower_conversation_with_tool_changes(
        request,
        &messages,
        &OpenAiAdapter,
        &custom,
        &mut |changes| tool_changes_state.lower(changes),
    )?;
    // OpenAI treats a history holding timing items as persistent, so they go only while it stays on.
    if persistent.is_none() {
        conversation.retain(|item| !is_persistent_item(item));
    }
    let mut input = head_items;
    input.extend(conversation);

    let mut body = Map::new();
    body.insert(
        "model".into(),
        Value::String(request.model.id().as_str().to_owned()),
    );
    body.insert("input".into(), Value::Array(input));
    insert_generation_fields(&mut body, request, &options);

    if (reasoning_mode.is_some() || reasoning_context.is_some() || persistent.is_some())
        && let Value::Object(reasoning) = body
            .entry("reasoning")
            .or_insert_with(|| Value::Object(Map::new()))
    {
        if let Some(mode) = reasoning_mode {
            reasoning.insert("mode".into(), Value::String(mode.to_owned()));
        }
        if let Some(ctx) = reasoning_context {
            reasoning.insert("context".into(), Value::String(ctx.to_owned()));
        }
        if let Some(deadline) = &persistent {
            reasoning.insert(
                "experimental".into(),
                json!({ "persistent": { "deadline": deadline } }),
            );
        }
    }
    if persistent.is_some() {
        // Persistent reasoning requires OpenAI's hosted clock.
        top_tools.push(json!({ "type": "clock" }));
    }

    let ttl = request
        .cache
        .as_ref()
        .and_then(CachePolicy::ttl)
        .map(format_cache_ttl);
    apply_openai_request_ttl(ttl.as_deref(), &mut body);

    if let Some(edits) = management {
        body.insert("context_management".into(), Value::Array(edits));
    }
    if !top_tools.is_empty() {
        body.insert("tools".into(), Value::Array(top_tools));
    }
    if let Some(choice) = lower_choice(
        !request.tools.is_empty() || adds_tools(request),
        request,
        &options,
        &custom,
        |c| lower_tool_choice_openai(c, &request.tools, &custom),
    ) {
        body.insert("tool_choice".into(), choice);
    }

    Ok(body)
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
        use crate::protocols::open_responses_channel::{
            comparable_ws_item_eq, to_ws_response_create, ws_invariant_eq,
        };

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

    use std::sync::Arc;

    use crate::protocols::open_responses::{ParserState, lower_media, tool_file_to_media_part};
    use crate::schema::media::{MediaAsset, MediaInfo};
    use crate::schema::messages::MediaPart;

    fn test_request() -> crate::Request {
        let model = crate::providers::openai::OpenAi::from_env()
            .api_key("test")
            .model("gpt-5.4");
        crate::Request::prompt(model, "hi")
    }

    #[test]
    fn lowers_inline_audio_as_input_audio() {
        let req = test_request();
        let wav = MediaPart::new(MediaAsset::from_base64("UklGRg==", "audio/wav"));
        assert_eq!(
            lower_media(&wav, &req, &super::OpenAiAdapter).unwrap(),
            json!({ "type": "input_audio", "audio_url": "data:audio/wav;base64,UklGRg==" })
        );
        let pcm = MediaPart::new(MediaAsset::from_base64("AAECAw==", "audio/pcm").with_info(
            MediaInfo {
                sample_rate: Some(16000),
                ..Default::default()
            },
        ));
        assert_eq!(
            lower_media(&pcm, &req, &super::OpenAiAdapter).unwrap(),
            json!({
                "type": "input_audio",
                "audio_url": "data:audio/pcm;base64,AAECAw==",
                "format": { "type": "audio/pcm", "sample_rate": 16000 }
            })
        );
    }

    #[test]
    fn hosted_tool_null_action_defaults_to_empty_object() {
        let req = test_request();
        let mut parser = ParserState::new(&req, Arc::new(super::OpenAiAdapter));
        for (item_type, expected_name) in [
            ("web_search_call", "web_search"),
            ("web_search_preview_call", "web_search_preview"),
            ("computer_call", "computer_use"),
        ] {
            let frame = json!({
                "type": "response.output_item.done",
                "item": {
                    "id": "it_1",
                    "type": item_type,
                    "status": "completed",
                    "action": null
                }
            });
            let events = parser.step_frame(&frame.to_string(), false).unwrap();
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
        let req = test_request();
        let mut parser = ParserState::new(&req, Arc::new(super::OpenAiAdapter));
        let frame = json!({
            "type": "response.output_item.done",
            "item": {
                "id": "fs_1",
                "type": "file_search_call",
                "status": "completed",
                "queries": null
            }
        });
        let events = parser.step_frame(&frame.to_string(), false).unwrap();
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

    #[test]
    fn terminal_compaction_recovery_recovers_multiple_unstreamed_items() {
        use crate::schema::messages::CompactionPart;

        let req = test_request();
        let mut parser = ParserState::new(&req, Arc::new(super::OpenAiAdapter));
        let completed = json!({
            "type": "response.completed",
            "response": {
                "id": "resp_1",
                "output": [
                    { "type": "compaction", "id": "cmp_1", "encrypted_content": "enc_1" },
                    { "type": "compaction", "id": "cmp_2", "encrypted_content": "enc_2" }
                ]
            }
        });
        let recovered: Vec<_> = parser
            .step_frame(&completed.to_string(), false)
            .unwrap()
            .into_iter()
            .filter_map(|ev| match ev {
                crate::StreamEvent::Compaction(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(
            recovered,
            vec![
                CompactionPart::encrypted("openai", Some("cmp_1".into()), "enc_1"),
                CompactionPart::encrypted("openai", Some("cmp_2".into()), "enc_2"),
            ]
        );
    }

    #[test]
    fn tool_file_to_media_part_handles_raw_base64_and_mime_override() {
        let req = test_request();
        let raw_b64 =
            tool_file_to_media_part(Some("JVBERi0="), None, "application/pdf", Some("doc.pdf"));
        assert_eq!(
            lower_media(&raw_b64, &req, &super::OpenAiAdapter).unwrap(),
            json!({
                "type": "input_file",
                "filename": "doc.pdf",
                "file_data": "data:application/pdf;base64,JVBERi0="
            })
        );

        let data_url = tool_file_to_media_part(
            Some("data:application/octet-stream;base64,iVBORw0="),
            None,
            "image/png",
            None,
        );
        assert_eq!(
            lower_media(&data_url, &req, &super::OpenAiAdapter).unwrap(),
            json!({
                "type": "input_image",
                "image_url": "data:image/png;base64,iVBORw0=",
                "detail": "auto"
            })
        );

        let upper_url =
            tool_file_to_media_part(Some("HTTPS://example.com/a.png"), None, "image/png", None);
        assert_eq!(
            lower_media(&upper_url, &req, &super::OpenAiAdapter).unwrap(),
            json!({
                "type": "input_image",
                "image_url": "HTTPS://example.com/a.png",
                "detail": "auto"
            })
        );
    }
}
