//! Anthropic Messages wire protocol (`POST /messages`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/anthropic-messages.ts` — shared by Anthropic,
//! Anthropic-compatible hosts (MiniMax, Kimi, Alibaba, Z.AI, Meta, ...), Vertex Messages,
//! and OpenCode Zen/Go Messages routes.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::{Api, ApiImpl, CompiledRequest, LanguageProtocol};
use crate::classify::{ProviderFailureInput, classify_provider_failure};
use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, HttpContext, ProviderProblem, Result};
use crate::protocols::anthropic_threads::{self, ThreadObserver};
use crate::protocols::prepare::{
    adds_tools, effort_update, resolve_effort_updates, tools_update, wrap_system_update,
};
use crate::protocols::shared::{
    can_finalize_tools, fit_thinking_budget, flatten_tools, is_http_url, json_number_f64,
    reported_billing, sum_tokens,
};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent, ToolCallEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputErrorEvent, ToolInputStartEvent,
    ToolResultEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::media::{MediaAsset, MediaSource};
use crate::schema::messages::{
    AssistantContentPart, CompactionPart, MediaPart, Message, SystemPart, ToolCallPart,
    ToolResultPart, UserContentPart,
};
use crate::schema::options::{
    CacheHint, CacheHintKind, ExplicitCacheCapability, NativeMetadata, NativeOptions,
    TimeoutConfig, ToolUpdateKind, deep_merge_json, is_valid_cache_ttl,
};
use crate::schema::request::Request;
use crate::schema::tools::{
    ToolChanges, ToolChoice, ToolDefinition, ToolEntry, ToolResultContentPart, ToolResultValue,
};
use crate::transport::sse::{SseOptions, SseStream};
use crate::transport::{BoxFuture, ExecutedResponse, RequestExecutor};

pub const ADAPTER: &str = "anthropic-messages";
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com/v1";
pub const PATH: &str = "/messages";
pub const DEFAULT_MAX_TOKENS: u64 = 32_000;
const MIN_THINKING_BUDGET: i64 = 1_024;
const ANTHROPIC_BREAKPOINT_CAP: usize = 4;
pub const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";
pub const THINKING_TITLES_BETA: &str = "thinking-display-titles-2026-12-01";
pub const THINKING_UPDATES_BETA: &str = "thinking-display-updates-2026-08-18";
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

const SSE_EVENTS: &[&str] = &[
    "message",
    "message_start",
    "message_delta",
    "message_stop",
    "content_block_start",
    "content_block_delta",
    "content_block_stop",
    "ping",
    "error",
];

const TOOL_UPDATE_KINDS: &[ToolUpdateKind] = &[
    ToolUpdateKind::Add,
    ToolUpdateKind::Remove,
    ToolUpdateKind::Replace,
];

// =============================================================================
// Typed Anthropic Provider Options (with open `extra` pass-through)
// =============================================================================

/// Thinking block binding.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ThinkingBlockBinding {
    /// Prefix mismatch behavior.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix_mismatch_behavior: Option<String>,
}

/// Anthropic thinking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnthropicThinking {
    /// Enabled variant.
    Enabled {
        /// Optional maximum reasoning token budget.
        #[serde(skip_serializing_if = "Option::is_none")]
        budget_tokens: Option<u64>,
        /// Display.
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<String>,
        /// Block binding.
        #[serde(skip_serializing_if = "Option::is_none")]
        block_binding: Option<ThinkingBlockBinding>,
    },
    /// Adaptive variant.
    Adaptive {
        /// Display.
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<String>,
        /// Block binding.
        #[serde(skip_serializing_if = "Option::is_none")]
        block_binding: Option<ThinkingBlockBinding>,
    },
    /// Disabled variant.
    Disabled,
    /// Between tools variant.
    BetweenTools,
}

impl AnthropicThinking {
    /// Enabled.
    pub fn enabled(budget_tokens: u64) -> Self {
        Self::Enabled {
            budget_tokens: Some(budget_tokens),
            display: None,
            block_binding: None,
        }
    }

    /// Enable thinking without an explicit token budget (for compatible Messages hosts such as
    /// Z.AI and Alibaba that accept `{"type": "enabled"}` directly).
    pub fn enabled_without_budget() -> Self {
        Self::Enabled {
            budget_tokens: None,
            display: None,
            block_binding: None,
        }
    }

    /// Adaptive.
    pub fn adaptive() -> Self {
        Self::Adaptive {
            display: None,
            block_binding: None,
        }
    }

    /// Disabled.
    pub fn disabled() -> Self {
        Self::Disabled
    }

    /// Set between tools.
    pub fn between_tools() -> Self {
        Self::BetweenTools
    }

    /// Set display.
    pub fn display(mut self, display: impl Into<String>) -> Self {
        match &mut self {
            Self::Enabled { display: d, .. } | Self::Adaptive { display: d, .. } => {
                *d = Some(display.into());
            }
            Self::Disabled | Self::BetweenTools => {}
        }
        self
    }

    /// Set block binding.
    pub fn block_binding(mut self, binding: ThinkingBlockBinding) -> Self {
        match &mut self {
            Self::Enabled { block_binding, .. } | Self::Adaptive { block_binding, .. } => {
                *block_binding = Some(binding);
            }
            Self::Disabled | Self::BetweenTools => {}
        }
        self
    }

    fn is_off(&self) -> bool {
        matches!(self, Self::Disabled | Self::BetweenTools)
    }
}

/// JSON output format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonOutputFormat {
    /// Discriminator identifying the item kind.
    #[serde(rename = "type")]
    pub kind: String,
    /// JSON Schema object describing the required structured output.
    pub schema: Value,
}

impl JsonOutputFormat {
    /// Construct a `json_schema` output format from a JSON Schema value.
    pub fn json_schema(schema: impl Into<Value>) -> Self {
        Self {
            kind: "json_schema".into(),
            schema: schema.into(),
        }
    }
}

/// Output config.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputConfig {
    /// Requested reasoning effort level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Requested output audio or data format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<JsonOutputFormat>,
}

/// Anthropic metadata.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AnthropicMetadata {
    /// User ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
}

/// Anthropic container.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AnthropicContainer {
    /// ID variant.
    Id(String),
    /// Params variant.
    Params {
        /// Unique identifier.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Skills.
        #[serde(skip_serializing_if = "Option::is_none")]
        skills: Option<Vec<Value>>,
    },
}

/// Context management trigger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextManagementTrigger {
    /// Discriminator identifying the item kind.
    #[serde(rename = "type")]
    pub kind: String,
    /// Extracted or configured value.
    pub value: u64,
}

impl ContextManagementTrigger {
    /// Input tokens.
    pub fn input_tokens(value: u64) -> Self {
        Self {
            kind: "input_tokens".into(),
            value,
        }
    }
}

/// Context management edit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextManagementEdit {
    /// Discriminator identifying the item kind.
    #[serde(rename = "type")]
    pub kind: String,
    /// Trigger.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<ContextManagementTrigger>,
    #[serde(
        rename = "pauseAfterCompaction",
        skip_serializing_if = "Option::is_none"
    )]
    /// Pause after compaction.
    pub pause_after_compaction: Option<bool>,
    /// Guidance or style instructions for the model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

impl ContextManagementEdit {
    /// Compact 20260112.
    pub fn compact_20260112() -> Self {
        Self {
            kind: "compact_20260112".into(),
            trigger: None,
            pause_after_compaction: None,
            instructions: None,
        }
    }
}

/// Context management.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextManagement {
    /// Edits.
    pub edits: Vec<ContextManagementEdit>,
}

/// Anthropic cache control.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnthropicCacheControl {
    /// Discriminator identifying the item kind.
    #[serde(rename = "type")]
    pub kind: String,
    /// Requested cache lifetime (for example `5m` or `1h`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

impl AnthropicCacheControl {
    /// Ephemeral.
    pub fn ephemeral() -> Self {
        Self {
            kind: "ephemeral".into(),
            ttl: None,
        }
    }

    /// Ephemeral with TTL.
    pub fn ephemeral_with_ttl(ttl: impl Into<String>) -> Self {
        Self {
            kind: "ephemeral".into(),
            ttl: Some(ttl.into()),
        }
    }
}

/// Typed per-provider options for Anthropic Messages.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AnthropicOptions {
    /// Thinking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<AnthropicThinking>,
    /// Requested reasoning effort level.
    /// Reasoning effort hint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<crate::schema::options::ReasoningEffort>,
    /// Service tier (`auto`, `standard_only`, etc.).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<crate::schema::options::ServiceTier>,
    /// Inference speed mode (`standard`, `fast`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<crate::schema::options::AnthropicSpeed>,
    /// Metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<AnthropicMetadata>,
    /// Container.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<AnthropicContainer>,
    /// Inference geo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inference_geo: Option<String>,
    /// Cache control.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<AnthropicCacheControl>,
    /// Output config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_config: Option<OutputConfig>,
    /// Context management.
    #[serde(rename = "contextManagement", skip_serializing_if = "Option::is_none")]
    pub context_management: Option<ContextManagement>,
}

impl AnthropicOptions {
    /// Create a new `AnthropicOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set thinking.
    pub fn thinking(mut self, thinking: AnthropicThinking) -> Self {
        self.thinking = Some(thinking);
        self
    }

    /// Set reasoning effort.
    pub fn effort(mut self, effort: impl Into<crate::schema::options::ReasoningEffort>) -> Self {
        self.effort = Some(effort.into());
        self
    }

    /// Set service tier.
    pub fn service_tier(mut self, tier: impl Into<crate::schema::options::ServiceTier>) -> Self {
        self.service_tier = Some(tier.into());
        self
    }

    /// Set inference speed mode.
    pub fn speed(mut self, speed: impl Into<crate::schema::options::AnthropicSpeed>) -> Self {
        self.speed = Some(speed.into());
        self
    }

    /// Set metadata.
    pub fn metadata(mut self, metadata: AnthropicMetadata) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// Set container.
    pub fn container(mut self, container: AnthropicContainer) -> Self {
        self.container = Some(container);
        self
    }

    /// Set inference geo.
    pub fn inference_geo(mut self, geo: impl Into<String>) -> Self {
        self.inference_geo = Some(geo.into());
        self
    }

    /// Set cache control.
    pub fn cache_control(mut self, cache_control: AnthropicCacheControl) -> Self {
        self.cache_control = Some(cache_control);
        self
    }

    /// Set output config.
    pub fn output_config(mut self, output_config: OutputConfig) -> Self {
        self.output_config = Some(output_config);
        self
    }

    /// Set context management.
    pub fn context_management(mut self, context_management: ContextManagement) -> Self {
        self.context_management = Some(context_management);
        self
    }
}

impl From<AnthropicOptions> for NativeOptions {
    fn from(options: AnthropicOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

// =============================================================================
// Claude Model Version & Capability Detection
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeVersion {
    pub family: String,
    pub major: u32,
    pub minor: u32,
}

/// Parse a Claude model identifier into `(family, major, minor)` without treating snapshot dates
/// (`-20260901`) as minor versions.
pub fn claude_version(id: &str) -> Option<ClaudeVersion> {
    let bytes = id.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        let rest = &bytes[start..];
        if rest.len() > 7
            && rest[..7].eq_ignore_ascii_case(b"claude-")
            && let Some(parsed) = parse_claude_version_at(&id[start + 7..])
        {
            return Some(parsed);
        }
        // Advance to the next '.' or '/' boundary (matches `(?:^|[./])`).
        match rest.iter().position(|&b| b == b'.' || b == b'/') {
            Some(sep) => start += sep + 1,
            None => break,
        }
    }
    None
}

fn parse_claude_version_at(rest: &str) -> Option<ClaudeVersion> {
    let bytes = rest.as_bytes();
    let family_end = bytes.iter().position(|b| !b.is_ascii_alphabetic())?;
    if family_end == 0 || bytes.get(family_end) != Some(&b'-') {
        return None;
    }
    let after_family = &rest[family_end + 1..];
    let major_end = after_family
        .as_bytes()
        .iter()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(after_family.len());
    if major_end == 0 {
        return None;
    }
    let major: u32 = after_family[..major_end].parse().ok()?;
    let tail = &after_family[major_end..];
    let is_valid_end = |s: &str| s.is_empty() || matches!(s.as_bytes()[0], b'-' | b':' | b'@');
    let (minor, after_minor) = match tail.as_bytes().first() {
        Some(b'.' | b'-') => {
            let digits = &tail[1..];
            let digit_end = digits
                .as_bytes()
                .iter()
                .position(|b| !b.is_ascii_digit())
                .unwrap_or(digits.len());
            let rest_after_minor = &digits[digit_end..];
            if (1..=2).contains(&digit_end) && is_valid_end(rest_after_minor) {
                let minor: u32 = digits[..digit_end].parse().ok()?;
                (minor, rest_after_minor)
            } else {
                (0, tail)
            }
        }
        _ => (0, tail),
    };
    if !is_valid_end(after_minor) {
        return None;
    }
    Some(ClaudeVersion {
        family: rest[..family_end].to_ascii_lowercase(),
        major,
        minor,
    })
}

pub fn supports_thinking_block_binding(request: &Request) -> bool {
    if let Some(override_val) = request.model.capabilities().reasoning_block_binding() {
        return override_val;
    }
    claude_version(request.model.id())
        .is_some_and(|v| v.major > 5 || (v.major == 5 && v.minor >= 1))
}

// Anthropic rejects `effort: null` on mid-conversation resets, so resolve the model's actual default.
fn default_claude_effort(request: &Request) -> &str {
    if let Some(effort) = request
        .model
        .capabilities()
        .reasoning
        .as_ref()
        .and_then(|r| r.default.as_ref())
        .filter(|d| d.kind.as_deref() == Some("effort"))
        .and_then(|d| d.value.as_ref())
        .and_then(Value::as_str)
    {
        return effort;
    }
    let Some(v) = claude_version(request.model.id()) else {
        return "high";
    };
    let is_medium = match v.family.as_str() {
        "opus" | "haiku" => (v.major, v.minor) >= (5, 5),
        "sonnet" => (v.major, v.minor) >= (5, 6),
        _ => false,
    };
    if is_medium { "medium" } else { "high" }
}

fn supports_native_system_updates(request: &Request) -> bool {
    if let Some(override_val) = request.model.capabilities().system_updates {
        return override_val;
    }
    let Some(v) = claude_version(request.model.id()) else {
        return false;
    };
    if v.family == "opus" && v.major == 4 {
        return v.minor >= 8;
    }
    v.major >= 5
}

fn is_thinking_off_value(val: Option<&Value>) -> bool {
    val.and_then(Value::as_object)
        .and_then(|o| o.get("type"))
        .and_then(Value::as_str)
        .is_some_and(|t| matches!(t, "disabled" | "between_tools"))
}

// =============================================================================
// Protocol Registration
// =============================================================================

/// Anthropic Messages wire protocol implementation.
pub struct AnthropicMessagesProtocol;

/// Construct the canonical `messages` [`Api`] handle.
pub fn api() -> Api {
    Api::language("messages", Arc::new(AnthropicMessagesProtocol)).with(|o| {
        o.capabilities.explicit_cache = Some(ExplicitCacheCapability::All);
    })
}

/// Plain HTTP/SSE Messages API without Anthropic-only beta headers or message threads,
/// used by compatible hosts (Moonshot, MiniMax, Vercel AI Gateway).
#[cfg(any(
    feature = "minimax",
    feature = "moonshot",
    feature = "vercel-ai-gateway"
))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VersionHeader {
    #[cfg_attr(not(feature = "minimax"), allow(dead_code))]
    Send,
    Omit,
}

#[cfg(any(feature = "minimax", feature = "moonshot"))]
pub(crate) fn api_plain(version_header: VersionHeader) -> Api {
    Api::language(
        "messages",
        Arc::new(PlainAnthropicMessagesProtocol { version_header }),
    )
    .with(|o| {
        o.capabilities.explicit_cache = Some(ExplicitCacheCapability::All);
    })
}

#[cfg(any(
    feature = "minimax",
    feature = "moonshot",
    feature = "vercel-ai-gateway"
))]
pub(crate) struct PlainAnthropicMessagesProtocol {
    pub(crate) version_header: VersionHeader,
}

#[cfg(any(
    feature = "minimax",
    feature = "moonshot",
    feature = "vercel-ai-gateway"
))]
impl LanguageProtocol for PlainAnthropicMessagesProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        PATH
    }

    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        match self.version_header {
            VersionHeader::Send => &[("anthropic-version", ANTHROPIC_VERSION)],
            VersionHeader::Omit => &[],
        }
    }

    fn supports_effort_updates(&self, request: &Request) -> bool {
        AnthropicMessagesProtocol.supports_effort_updates(request)
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        AnthropicMessagesProtocol.tool_update_kinds()
    }

    fn tool_update_placeable(&self, request: &Request, index: usize) -> bool {
        AnthropicMessagesProtocol.tool_update_placeable(request, index)
    }

    fn tool_update_declarable(&self, tool: &ToolEntry) -> bool {
        AnthropicMessagesProtocol.tool_update_declarable(tool)
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        encode_anthropic_request(request)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        decode_anthropic_stream(request, response, None)
    }
}

#[cfg(any(feature = "alibaba", feature = "meta", feature = "zai-coding-plan"))]
pub(crate) fn encode_request(request: &Request) -> Result<Map<String, Value>> {
    encode_anthropic_request(request)
}

#[cfg(any(feature = "alibaba", feature = "meta", feature = "zai-coding-plan"))]
pub(crate) fn decode_stream(request: &Request, response: ExecutedResponse) -> EventStream {
    decode_anthropic_stream(request, response, None)
}

impl LanguageProtocol for AnthropicMessagesProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        PATH
    }

    fn path_for(&self, request: &Request) -> Cow<'static, str> {
        if request.model.provider() == "anthropic" {
            Cow::Borrowed("/messages?beta=true")
        } else {
            Cow::Borrowed(PATH)
        }
    }

    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        &[("anthropic-version", ANTHROPIC_VERSION)]
    }

    fn extra_headers(
        &self,
        _request: &Request,
        body: &Map<String, Value>,
        existing_headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let required = required_beta_headers(body);
        if required.is_empty() {
            return BTreeMap::new();
        }
        let mut ordered = Vec::new();
        let mut seen = BTreeSet::new();
        if let Some(existing) = existing_headers.get("anthropic-beta") {
            for item in existing.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if seen.insert(item.to_owned()) {
                    ordered.push(item.to_owned());
                }
            }
        }
        for beta in required {
            if seen.insert(beta.to_owned()) {
                ordered.push(beta.to_owned());
            }
        }
        let mut out = BTreeMap::new();
        out.insert("anthropic-beta".into(), ordered.join(","));
        out
    }

    fn supports_effort_updates(&self, request: &Request) -> bool {
        if is_thinking_off_value(request.native.get("thinking")) {
            return false;
        }
        if let Some(override_val) = request.model.capabilities().reasoning_updates() {
            return override_val;
        }
        let Some(v) = claude_version(request.model.id()) else {
            return false;
        };
        if v.family == "opus" && v.major >= 5 {
            return true;
        }
        v.major > 5 || (v.major == 5 && v.minor >= 1)
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        TOOL_UPDATE_KINDS
    }

    fn tool_update_placeable(&self, request: &Request, index: usize) -> bool {
        if !supports_native_system_updates(request) {
            return false;
        }
        let end = request
            .messages
            .iter()
            .enumerate()
            .skip(index + 1)
            .find_map(|(i, m)| {
                (matches!(m, Message::Assistant(_)) && emits_message(request, m)).then_some(i)
            })
            .unwrap_or(request.messages.len());
        let last_non_system = request.messages[..end]
            .iter()
            .rev()
            .find(|m| emits_message(request, m));
        matches!(last_non_system, Some(Message::User(_) | Message::Tool(_)))
    }

    fn tool_update_declarable(&self, tool: &ToolEntry) -> bool {
        flatten_tools(std::slice::from_ref(tool))
            .iter()
            .all(|def| def.native.is_none())
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        encode_anthropic_request(request)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        decode_anthropic_stream(request, response, None)
    }

    fn execute_stream<'a>(
        &'a self,
        request: &'a Request,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutConfig,
        options: &'a RunOptions,
    ) -> BoxFuture<'a, Result<EventStream>> {
        Box::pin(async move {
            let (response, observer) =
                anthropic_threads::execute(request, compiled, executor, timeouts, options).await?;
            let http_ctx = response.http_context();
            Ok(crate::api::guard_http_stream(
                request,
                decode_anthropic_stream(request, response, observer),
                http_ctx,
            ))
        })
    }
}

fn required_beta_headers(body: &Map<String, Value>) -> Vec<&'static str> {
    let mut betas = vec!["interleaved-thinking-2025-05-14"];

    let requests_compaction = body
        .get("context_management")
        .and_then(Value::as_object)
        .and_then(|cm| cm.get("edits"))
        .and_then(Value::as_array)
        .is_some_and(|edits| !edits.is_empty());

    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let replays_compaction = messages.iter().any(|m| {
        m.as_object()
            .and_then(|o| o.get("content"))
            .and_then(Value::as_array)
            .is_some_and(|blocks| {
                blocks.iter().any(|b| {
                    b.as_object()
                        .and_then(|o| o.get("type"))
                        .and_then(Value::as_str)
                        == Some("compaction")
                })
            })
    });
    if requests_compaction || replays_compaction {
        betas.push("compact-2026-01-12");
    }

    let has_effort_update = messages.iter().any(|m| {
        m.as_object().is_some_and(|o| {
            o.get("role").and_then(Value::as_str) == Some("system")
                && o.get("output_config").is_some_and(|v| !v.is_null())
        })
    });
    if has_effort_update {
        betas.push("mid-conversation-output-config-2026-07-01");
    }

    let has_tool_update = messages.iter().any(|m| {
        m.as_object().is_some_and(|o| {
            o.get("role").and_then(Value::as_str) == Some("system")
                && o.get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|blocks| {
                        blocks.iter().any(|b| {
                            matches!(
                                b.as_object()
                                    .and_then(|bo| bo.get("type"))
                                    .and_then(Value::as_str),
                                Some("tool_addition" | "tool_removal")
                            )
                        })
                    })
        })
    });
    if has_tool_update {
        betas.push("inline-tools-2026-09-15");
    }

    if body.get("speed").is_some_and(|v| !v.is_null()) {
        betas.push("fast-mode-2026-02-01");
    }

    if let Some(thinking) = body.get("thinking").and_then(Value::as_object) {
        let is_off = thinking
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| matches!(t, "disabled" | "between_tools"));
        if !is_off {
            if thinking.get("block_binding").is_some_and(|v| !v.is_null()) {
                betas.push(THINKING_BINDING_BETA);
            }
            match thinking.get("display").and_then(Value::as_str) {
                Some("titles") => betas.push(THINKING_TITLES_BETA),
                Some("updates") => betas.push(THINKING_UPDATES_BETA),
                _ => {}
            }
        }
    }

    betas
}

// =============================================================================
// Request Validation & Lowering
// =============================================================================

struct DecodedOptions {
    context_management: Option<ContextManagement>,
    thinking: Option<AnthropicThinking>,
    effort: Option<String>,
    service_tier: Option<String>,
    speed: Option<String>,
    metadata: Option<Value>,
    container: Option<Value>,
    inference_geo: Option<String>,
    cache_control: Option<Value>,
    output_config_effort: Option<String>,
    output_config_format: Option<Value>,
}

fn decode_native_options(native: &NativeOptions) -> Result<DecodedOptions> {
    let context_management = match native.get("contextManagement") {
        None | Some(Value::Null) => None,
        Some(v) => Some(decode_context_management(v)?),
    };
    let thinking = match native.get("thinking") {
        None | Some(Value::Null) => None,
        Some(v) => Some(decode_thinking(v)?),
    };
    let effort = decode_opt_string(native.get("effort"), "effort")?;

    let service_tier_snake = decode_opt_string(native.get("service_tier"), "service_tier")?;
    let service_tier_camel = decode_opt_string(native.get("serviceTier"), "serviceTier")?;
    let service_tier = service_tier_snake.or(service_tier_camel);

    let speed = decode_opt_string(native.get("speed"), "speed")?;

    let metadata = match native.get("metadata") {
        None | Some(Value::Null) => None,
        Some(v) => Some(decode_metadata(v)?),
    };

    let container = match native.get("container") {
        None => None,
        Some(Value::Null) => None,
        Some(v) => Some(decode_container(v)?),
    };

    let geo_snake = decode_nullable_string(native.get("inference_geo"), "inference_geo")?;
    let geo_camel = decode_nullable_string(native.get("inferenceGeo"), "inferenceGeo")?;
    let inference_geo = geo_snake.or(geo_camel);

    let cc_snake = match native.get("cache_control") {
        None | Some(Value::Null) => None,
        Some(v) => Some(decode_cache_control(v, "cache_control")?),
    };
    let cc_camel = match native.get("cacheControl") {
        None | Some(Value::Null) => None,
        Some(v) => Some(decode_cache_control(v, "cacheControl")?),
    };
    let cache_control = cc_snake.or(cc_camel);

    let oc_snake = match native.get("output_config") {
        None | Some(Value::Null) => None,
        Some(v) => Some(decode_output_config(v, "output_config")?),
    };
    let oc_camel = match native.get("outputConfig") {
        None | Some(Value::Null) => None,
        Some(v) => Some(decode_output_config(v, "outputConfig")?),
    };
    let (output_config_effort, output_config_format) = match oc_snake.or(oc_camel) {
        Some((e, f)) => (e, f),
        None => (None, None),
    };

    Ok(DecodedOptions {
        context_management,
        thinking,
        effort,
        service_tier,
        speed,
        metadata,
        container,
        inference_geo,
        cache_control,
        output_config_effort,
        output_config_format,
    })
}

fn decode_opt_string(val: Option<&Value>, name: &str) -> Result<Option<String>> {
    match val {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(AiError::invalid_request(format!(
            "Anthropic option `{name}` must be a string"
        ))),
    }
}

fn decode_nullable_string(val: Option<&Value>, name: &str) -> Result<Option<String>> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(AiError::invalid_request(format!(
            "Anthropic option `{name}` must be a string or null"
        ))),
    }
}

fn decode_thinking(val: &Value) -> Result<AnthropicThinking> {
    let obj = val
        .as_object()
        .ok_or_else(|| AiError::invalid_request("Anthropic `thinking` option must be an object"))?;
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| AiError::invalid_request("Anthropic `thinking.type` must be a string"))?;
    match kind {
        "enabled" => {
            let budget_val = obj
                .get("budgetTokens")
                .or_else(|| obj.get("budget_tokens"))
                .ok_or_else(|| {
                    AiError::invalid_request(
                        "Anthropic `thinking` with type \"enabled\" requires `budgetTokens` (or `budget_tokens`)",
                    )
                })?;
            let budget = budget_val.as_u64().ok_or_else(|| {
                AiError::invalid_request(
                    "Anthropic `thinking.budgetTokens` must be a non-negative integer",
                )
            })?;
            let display = decode_opt_string(obj.get("display"), "thinking.display")?;
            let block_binding = decode_block_binding(obj.get("block_binding"))?;
            Ok(AnthropicThinking::Enabled {
                budget_tokens: Some(budget),
                display,
                block_binding,
            })
        }
        "adaptive" => {
            let display = decode_opt_string(obj.get("display"), "thinking.display")?;
            let block_binding = decode_block_binding(obj.get("block_binding"))?;
            Ok(AnthropicThinking::Adaptive {
                display,
                block_binding,
            })
        }
        "disabled" => Ok(AnthropicThinking::Disabled),
        "between_tools" => Ok(AnthropicThinking::BetweenTools),
        other => Err(AiError::invalid_request(format!(
            "Invalid Anthropic `thinking.type`: {other}"
        ))),
    }
}

fn decode_block_binding(val: Option<&Value>) -> Result<Option<ThinkingBlockBinding>> {
    let Some(v) = val else {
        return Ok(None);
    };
    let obj = v.as_object().ok_or_else(|| {
        AiError::invalid_request("Anthropic `thinking.block_binding` must be an object")
    })?;
    let prefix_mismatch_behavior = decode_opt_string(
        obj.get("prefix_mismatch_behavior"),
        "thinking.block_binding.prefix_mismatch_behavior",
    )?;
    Ok(Some(ThinkingBlockBinding {
        prefix_mismatch_behavior,
    }))
}

fn decode_metadata(val: &Value) -> Result<Value> {
    let obj = val
        .as_object()
        .ok_or_else(|| AiError::invalid_request("Anthropic `metadata` must be an object"))?;
    if let Some(uid) = obj.get("user_id")
        && !uid.is_null()
        && !uid.is_string()
    {
        return Err(AiError::invalid_request(
            "Anthropic `metadata.user_id` must be a string or null",
        ));
    }
    Ok(val.clone())
}

fn decode_container(val: &Value) -> Result<Value> {
    if val.is_string() {
        return Ok(val.clone());
    }
    let obj = val.as_object().ok_or_else(|| {
        AiError::invalid_request("Anthropic `container` must be a string or object")
    })?;
    if let Some(id) = obj.get("id")
        && !id.is_null()
        && !id.is_string()
    {
        return Err(AiError::invalid_request(
            "Anthropic `container.id` must be a string or null",
        ));
    }
    if let Some(skills) = obj.get("skills")
        && !skills.is_null()
    {
        let arr = skills.as_array().ok_or_else(|| {
            AiError::invalid_request("Anthropic `container.skills` must be an array of objects")
        })?;
        if !arr.iter().all(Value::is_object) {
            return Err(AiError::invalid_request(
                "Anthropic `container.skills` entries must be objects",
            ));
        }
    }
    Ok(val.clone())
}

fn decode_cache_control(val: &Value, name: &str) -> Result<Value> {
    let obj = val
        .as_object()
        .ok_or_else(|| AiError::invalid_request(format!("Anthropic `{name}` must be an object")))?;
    if obj.get("type").and_then(Value::as_str) != Some("ephemeral") {
        return Err(AiError::invalid_request(format!(
            "Anthropic `{name}.type` must be \"ephemeral\""
        )));
    }
    let mut out = Map::new();
    out.insert("type".into(), Value::String("ephemeral".into()));
    if let Some(ttl) = obj.get("ttl") {
        let s = ttl.as_str().ok_or_else(|| {
            AiError::invalid_request(format!("Anthropic `{name}.ttl` must be a string"))
        })?;
        if !is_valid_cache_ttl(s) {
            return Err(AiError::invalid_request(format!(
                "Anthropic `{name}.ttl` has invalid duration `{s}`"
            )));
        }
        out.insert("ttl".into(), Value::String(s.to_owned()));
    }
    Ok(Value::Object(out))
}

fn decode_output_config(val: &Value, name: &str) -> Result<(Option<String>, Option<Value>)> {
    let obj = val
        .as_object()
        .ok_or_else(|| AiError::invalid_request(format!("Anthropic `{name}` must be an object")))?;
    let effort = decode_nullable_string(obj.get("effort"), &format!("{name}.effort"))?;
    let format = match obj.get("format") {
        None | Some(Value::Null) => None,
        Some(f) => {
            let fobj = f.as_object().ok_or_else(|| {
                AiError::invalid_request(format!("Anthropic `{name}.format` must be an object"))
            })?;
            if fobj.get("type").and_then(Value::as_str) != Some("json_schema") {
                return Err(AiError::invalid_request(format!(
                    "Anthropic `{name}.format.type` must be \"json_schema\""
                )));
            }
            if !fobj.get("schema").is_some_and(Value::is_object) {
                return Err(AiError::invalid_request(format!(
                    "Anthropic `{name}.format.schema` must be an object"
                )));
            }
            Some(f.clone())
        }
    };
    Ok((effort, format))
}

fn decode_context_management(val: &Value) -> Result<ContextManagement> {
    let obj = val.as_object().ok_or_else(|| {
        AiError::invalid_request("Anthropic `contextManagement` must be an object")
    })?;
    let edits_arr = obj.get("edits").and_then(Value::as_array).ok_or_else(|| {
        AiError::invalid_request("Anthropic `contextManagement.edits` must be an array")
    })?;
    let mut edits = Vec::with_capacity(edits_arr.len());
    for edit in edits_arr {
        let eobj = edit.as_object().ok_or_else(|| {
            AiError::invalid_request("Anthropic `contextManagement.edits[]` must be an object")
        })?;
        let kind = eobj.get("type").and_then(Value::as_str).ok_or_else(|| {
            AiError::invalid_request("Anthropic `contextManagement.edits[].type` is required")
        })?;
        if kind != "compact_20260112" {
            return Err(AiError::invalid_request(format!(
                "Unsupported Anthropic contextManagement edit type `{kind}`"
            )));
        }
        let trigger = match eobj.get("trigger") {
            None | Some(Value::Null) => None,
            Some(t) => {
                let tobj = t.as_object().ok_or_else(|| {
                    AiError::invalid_request("Anthropic compaction `trigger` must be an object")
                })?;
                if tobj.get("type").and_then(Value::as_str) != Some("input_tokens") {
                    return Err(AiError::invalid_request(
                        "Anthropic compaction `trigger.type` must be \"input_tokens\"",
                    ));
                }
                let value = tobj.get("value").and_then(Value::as_u64).ok_or_else(|| {
                    AiError::invalid_request("Anthropic compaction `trigger.value` must be an int")
                })?;
                if value < 50_000 {
                    return Err(AiError::invalid_request(
                        "Anthropic compaction `trigger.value` must be >= 50000",
                    ));
                }
                Some(ContextManagementTrigger {
                    kind: "input_tokens".into(),
                    value,
                })
            }
        };
        let pause = match eobj
            .get("pauseAfterCompaction")
            .or_else(|| eobj.get("pause_after_compaction"))
        {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => {
                return Err(AiError::invalid_request(
                    "Anthropic compaction `pauseAfterCompaction` must be a boolean",
                ));
            }
        };
        let instructions = decode_opt_string(
            eobj.get("instructions"),
            "contextManagement.edits[].instructions",
        )?;
        edits.push(ContextManagementEdit {
            kind: kind.to_owned(),
            trigger,
            pause_after_compaction: pause,
            instructions,
        });
    }
    Ok(ContextManagement { edits })
}

struct Breakpoints {
    remaining: usize,
}

impl Breakpoints {
    fn new(cap: usize) -> Self {
        Self { remaining: cap }
    }

    fn take(&mut self, hint: Option<&CacheHint>) -> Option<Value> {
        let hint = hint?;
        if !matches!(
            hint.kind,
            CacheHintKind::Ephemeral | CacheHintKind::Persistent
        ) {
            return None;
        }
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("ephemeral".into()));
        if let Some(ttl) = hint.ttl_wire() {
            obj.insert("ttl".into(), Value::String(ttl));
        }
        Some(Value::Object(obj))
    }
}

fn encode_anthropic_request(request: &Request) -> Result<Map<String, Value>> {
    let options = decode_native_options(&request.native)?;
    let requested_effort = options
        .effort
        .as_deref()
        .or(options.output_config_effort.as_deref());
    let (resolved_messages, effective_effort) = resolve_effort_updates(request, requested_effort);

    // Top-level cache_control counts against the same 4-breakpoint limit.
    let inline_breakpoint_cap = if options.cache_control.is_some() {
        ANTHROPIC_BREAKPOINT_CAP - 1
    } else {
        ANTHROPIC_BREAKPOINT_CAP
    };
    let mut breakpoints = Breakpoints::new(inline_breakpoint_cap);

    // meta-messages lowers and validates tool.native after calling encode_request.
    let defer_native = matches!(
        &request.model.api().implementation,
        ApiImpl::Language(p) if p.id() == "meta-messages"
    );
    let definitions = flatten_tools(&request.tools);
    let tools: Option<Vec<Value>> = if definitions.is_empty() {
        None
    } else {
        Some(
            definitions
                .iter()
                .map(|t| lower_tool(&mut breakpoints, t, defer_native))
                .collect::<Result<Vec<_>>>()?,
        )
    };

    let declared = tools.is_some() || adds_tools(request);
    let tool_choice = if declared {
        request.tool_choice.as_ref().map(lower_tool_choice)
    } else {
        None
    };

    let system_parts: Vec<&SystemPart> = request
        .system
        .iter()
        .filter(|p| !p.text.is_empty())
        .collect();
    let system: Option<Vec<Value>> = if system_parts.is_empty() {
        None
    } else {
        Some(
            system_parts
                .into_iter()
                .map(|p| {
                    let mut obj = Map::new();
                    obj.insert("type".into(), Value::String("text".into()));
                    obj.insert("text".into(), Value::String(p.text.clone()));
                    if let Some(cc) = breakpoints.take(p.cache.as_ref()) {
                        obj.insert("cache_control".into(), cc);
                    }
                    Value::Object(obj)
                })
                .collect(),
        )
    };

    let messages = lower_messages(request, &resolved_messages, &mut breakpoints)?;

    let max_tokens = request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
    let fitted_thinking = options.thinking.map(|t| match t {
        AnthropicThinking::Enabled {
            budget_tokens,
            display,
            block_binding,
        } => AnthropicThinking::Enabled {
            budget_tokens: budget_tokens.map(|b| {
                fit_thinking_budget(
                    i64::try_from(b).unwrap_or(i64::MAX),
                    Some(max_tokens),
                    MIN_THINKING_BUDGET,
                ) as u64
            }),
            display,
            block_binding,
        },
        other => other,
    });
    let thinking = apply_thinking_binding_default(request, fitted_thinking);

    let output_config = if effective_effort.is_some() || options.output_config_format.is_some() {
        let mut oc = Map::new();
        if let Some(e) = effective_effort {
            oc.insert("effort".into(), Value::String(e));
        }
        if let Some(f) = options.output_config_format {
            oc.insert("format".into(), f);
        }
        Some(Value::Object(oc))
    } else {
        None
    };

    let mut body = Map::new();
    body.insert(
        "model".into(),
        Value::String(request.model.id().as_str().to_owned()),
    );
    if let Some(sys) = system {
        body.insert("system".into(), Value::Array(sys));
    }
    body.insert("messages".into(), Value::Array(messages));
    if let Some(tools) = tools {
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(choice) = tool_choice {
        body.insert("tool_choice".into(), choice);
    }
    body.insert("stream".into(), Value::Bool(true));
    body.insert("max_tokens".into(), Value::Number(max_tokens.into()));

    if let Some(temp) = request.temperature.and_then(json_number_f64) {
        body.insert("temperature".into(), temp);
    }
    if let Some(top_p) = request.top_p.and_then(json_number_f64) {
        body.insert("top_p".into(), top_p);
    }
    if let Some(top_k) = request.top_k {
        body.insert("top_k".into(), Value::Number(top_k.into()));
    }
    if let Some(stop) = &request.stop {
        body.insert(
            "stop_sequences".into(),
            Value::Array(stop.iter().cloned().map(Value::String).collect()),
        );
    }
    if let Some(thinking) = thinking {
        let encoded = serde_json::to_value(thinking).map_err(|err| {
            AiError::invalid_request(format!(
                "Failed to serialize Anthropic thinking option: {err}"
            ))
        })?;
        body.insert("thinking".into(), encoded);
    }
    if let Some(oc) = output_config {
        body.insert("output_config".into(), oc);
    }
    if let Some(cc) = options.cache_control {
        body.insert("cache_control".into(), cc);
    }
    if let Some(container) = options.container {
        body.insert("container".into(), container);
    }
    if let Some(geo) = options.inference_geo {
        body.insert("inference_geo".into(), Value::String(geo));
    }
    if let Some(metadata) = options.metadata {
        body.insert("metadata".into(), metadata);
    }
    if let Some(tier) = options.service_tier {
        body.insert("service_tier".into(), Value::String(tier));
    }
    if let Some(speed) = options.speed {
        body.insert("speed".into(), Value::String(speed));
    }
    if let Some(cm) = options.context_management {
        let edits: Vec<Value> = cm
            .edits
            .into_iter()
            .map(|e| {
                let mut obj = Map::new();
                obj.insert("type".into(), Value::String(e.kind));
                if let Some(trigger) = e.trigger {
                    obj.insert(
                        "trigger".into(),
                        json!({ "type": trigger.kind, "value": trigger.value }),
                    );
                }
                if let Some(pause) = e.pause_after_compaction {
                    obj.insert("pause_after_compaction".into(), Value::Bool(pause));
                }
                if let Some(instr) = e.instructions {
                    obj.insert("instructions".into(), Value::String(instr));
                }
                Value::Object(obj)
            })
            .collect();
        body.insert("context_management".into(), json!({ "edits": edits }));
    }

    Ok(body)
}

fn apply_thinking_binding_default(
    request: &Request,
    thinking: Option<AnthropicThinking>,
) -> Option<AnthropicThinking> {
    if thinking.as_ref().is_some_and(AnthropicThinking::is_off) {
        return thinking;
    }
    if !supports_thinking_block_binding(request) {
        return thinking;
    }
    let with_default = |existing: Option<ThinkingBlockBinding>| {
        let mut binding = existing.unwrap_or_default();
        if binding.prefix_mismatch_behavior.is_none() {
            binding.prefix_mismatch_behavior = Some("drop_block".into());
        }
        Some(binding)
    };
    Some(match thinking {
        Some(AnthropicThinking::Enabled {
            budget_tokens,
            display,
            block_binding,
        }) => AnthropicThinking::Enabled {
            budget_tokens,
            display,
            block_binding: with_default(block_binding),
        },
        Some(AnthropicThinking::Adaptive {
            display,
            block_binding,
        }) => AnthropicThinking::Adaptive {
            display,
            block_binding: with_default(block_binding),
        },
        None => AnthropicThinking::Adaptive {
            display: None,
            block_binding: with_default(None),
        },
        Some(other) => other,
    })
}

#[derive(Deserialize, Serialize)]
struct WireUserLocation {
    #[serde(rename = "type")]
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    city: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    country: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timezone: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct WireCitationsConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "name")]
enum WireHostedTool {
    #[serde(rename = "web_search")]
    WebSearch {
        #[serde(rename = "type")]
        kind: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        max_uses: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        allowed_domains: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        blocked_domains: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        user_location: Option<WireUserLocation>,
        #[serde(skip_serializing_if = "Option::is_none")]
        allowed_callers: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        response_inclusion: Option<String>,
    },
    #[serde(rename = "web_fetch")]
    WebFetch {
        #[serde(rename = "type")]
        kind: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        max_uses: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        allowed_domains: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        blocked_domains: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        citations: Option<WireCitationsConfig>,
        #[serde(skip_serializing_if = "Option::is_none")]
        max_content_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        use_cache: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        response_inclusion: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        allowed_callers: Option<Vec<String>>,
    },
    #[serde(rename = "code_execution")]
    CodeExecution {
        #[serde(rename = "type")]
        kind: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        allowed_callers: Option<Vec<String>>,
    },
}

fn lower_function_tool(breakpoints: &mut Breakpoints, tool: &ToolDefinition) -> Value {
    let mut obj = Map::new();
    obj.insert("name".into(), Value::String(tool.name.clone()));
    obj.insert(
        "description".into(),
        Value::String(tool.description.clone()),
    );
    obj.insert("input_schema".into(), tool.input_schema.clone());
    if let Some(cc) = breakpoints.take(tool.cache.as_ref()) {
        obj.insert("cache_control".into(), cc);
    }
    Value::Object(obj)
}

fn lower_tool(
    breakpoints: &mut Breakpoints,
    tool: &ToolDefinition,
    defer_native: bool,
) -> Result<Value> {
    let Some(native) = tool.native.as_ref().filter(|_| !defer_native) else {
        return Ok(lower_function_tool(breakpoints, tool));
    };
    let Some(raw) = native.get("anthropic") else {
        return Err(AiError::invalid_request(format!(
            "Anthropic Messages does not support provider-native tool {}",
            tool.name
        )));
    };
    let hosted: WireHostedTool = serde_json::from_value(raw.clone()).map_err(|err| {
        AiError::invalid_request(format!(
            "Invalid Anthropic Messages hosted tool {}: {err}",
            tool.name
        ))
    })?;
    let kind = match &hosted {
        WireHostedTool::WebSearch {
            kind,
            user_location,
            ..
        } => {
            if user_location
                .as_ref()
                .is_some_and(|loc| loc.kind != "approximate")
            {
                return Err(AiError::invalid_request(
                    "Invalid Anthropic web_search `user_location.type`: expected `approximate`",
                ));
            }
            kind
        }
        WireHostedTool::WebFetch { kind, .. } | WireHostedTool::CodeExecution { kind, .. } => kind,
    };
    if kind.is_empty() {
        return Err(AiError::invalid_request(format!(
            "Anthropic Messages hosted tool {} requires a non-empty type",
            tool.name
        )));
    }
    let mut value = serde_json::to_value(hosted).map_err(|err| {
        AiError::invalid_request(format!(
            "Invalid Anthropic Messages hosted tool {}: {err}",
            tool.name
        ))
    })?;
    if let (Some(obj), Some(cc)) = (value.as_object_mut(), breakpoints.take(tool.cache.as_ref())) {
        obj.insert("cache_control".into(), cc);
    }
    Ok(value)
}

fn lower_tool_choice(choice: &ToolChoice) -> Value {
    let mut obj = Map::new();
    match choice {
        ToolChoice::Auto {
            disable_parallel_tool_use,
        } => {
            obj.insert("type".into(), Value::String("auto".into()));
            if let Some(d) = disable_parallel_tool_use {
                obj.insert("disable_parallel_tool_use".into(), Value::Bool(*d));
            }
        }
        ToolChoice::None => {
            obj.insert("type".into(), Value::String("none".into()));
        }
        ToolChoice::Required {
            disable_parallel_tool_use,
        } => {
            obj.insert("type".into(), Value::String("any".into()));
            if let Some(d) = disable_parallel_tool_use {
                obj.insert("disable_parallel_tool_use".into(), Value::Bool(*d));
            }
        }
        ToolChoice::Tool {
            name,
            disable_parallel_tool_use,
        } => {
            obj.insert("type".into(), Value::String("tool".into()));
            obj.insert("name".into(), Value::String(name.clone()));
            if let Some(d) = disable_parallel_tool_use {
                obj.insert("disable_parallel_tool_use".into(), Value::Bool(*d));
            }
        }
    }
    Value::Object(obj)
}

fn scrub_tool_call_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn lower_tool_call(
    part: &ToolCallPart,
    server: bool,
    cache_control: Option<Value>,
    metadata_key: &str,
) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "type".into(),
        Value::String(
            if server {
                "server_tool_use"
            } else {
                "tool_use"
            }
            .into(),
        ),
    );
    obj.insert("id".into(), Value::String(scrub_tool_call_id(&part.id)));
    obj.insert("name".into(), Value::String(part.name.clone()));
    obj.insert("input".into(), part.input.clone());
    if server {
        if let Some(caller) = part
            .native
            .as_ref()
            .and_then(|m| m.get(metadata_key))
            .and_then(|m| m.get("caller"))
            .filter(|v| v.is_object())
        {
            obj.insert("caller".into(), caller.clone());
        }
    } else if let Some(cc) = cache_control {
        obj.insert("cache_control".into(), cc);
    }
    Value::Object(obj)
}

fn server_tool_result_type(name: &str) -> Option<&'static str> {
    match name {
        "web_search" => Some("web_search_tool_result"),
        "code_execution" => Some("code_execution_tool_result"),
        "bash_code_execution" => Some("bash_code_execution_tool_result"),
        "text_editor_code_execution" => Some("text_editor_code_execution_tool_result"),
        "web_fetch" => Some("web_fetch_tool_result"),
        _ => None,
    }
}

fn server_tool_result_name(block_type: &str) -> Option<&'static str> {
    match block_type {
        "web_search_tool_result" => Some("web_search"),
        "code_execution_tool_result" => Some("code_execution"),
        "bash_code_execution_tool_result" => Some("bash_code_execution"),
        "text_editor_code_execution_tool_result" => Some("text_editor_code_execution"),
        "web_fetch_tool_result" => Some("web_fetch"),
        _ => None,
    }
}

fn lower_server_tool_result(part: &ToolResultPart, metadata_key: &str) -> Result<Value> {
    let wire_type = server_tool_result_type(&part.name).ok_or_else(|| {
        AiError::invalid_request(format!(
            "Anthropic Messages does not know how to round-trip server tool result for {}",
            part.name
        ))
    })?;
    let payload = part
        .native
        .as_ref()
        .and_then(|m| m.get(metadata_key))
        .and_then(|m| m.get("result"))
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| match &part.result {
            ToolResultValue::Json { value } => value.clone(),
            ToolResultValue::Text { value } | ToolResultValue::Error { value } => {
                Value::String(value.clone())
            }
            ToolResultValue::Content { value } => {
                serde_json::to_value(value).unwrap_or(Value::Null)
            }
        });
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String(wire_type.into()));
    obj.insert(
        "tool_use_id".into(),
        Value::String(scrub_tool_call_id(&part.id)),
    );
    obj.insert("content".into(), payload);
    if let Some(caller) = part
        .native
        .as_ref()
        .and_then(|m| m.get(metadata_key))
        .and_then(|m| m.get("caller"))
        .filter(|v| v.is_object())
    {
        obj.insert("caller".into(), caller.clone());
    }
    Ok(Value::Object(obj))
}

fn tool_result_text(part: &ToolResultPart) -> String {
    match &part.result {
        ToolResultValue::Text { value } | ToolResultValue::Error { value } => value.clone(),
        ToolResultValue::Json { value } => {
            serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned())
        }
        ToolResultValue::Content { .. } => String::new(),
    }
}

fn lower_tool_result_content(part: &ToolResultPart, request: &Request) -> Result<Value> {
    let ToolResultValue::Content { value } = &part.result else {
        return Ok(Value::String(tool_result_text(part)));
    };
    let mut blocks = Vec::with_capacity(value.len());
    for item in value {
        match item {
            ToolResultContentPart::Text { text } => {
                blocks.push(json!({ "type": "text", "text": text }));
            }
            ToolResultContentPart::File {
                uri,
                data,
                mime,
                filename,
            } => {
                let media = tool_file_to_media(uri.as_deref(), data.as_deref(), mime)?;
                let mut media_part = MediaPart::new(media);
                if let Some(name) = filename {
                    media_part.filename = Some(name.clone());
                }
                blocks.push(lower_media(&media_part, request, None)?);
            }
        }
    }
    Ok(Value::Array(blocks))
}

fn tool_file_to_media(uri: Option<&str>, data: Option<&str>, mime: &str) -> Result<MediaAsset> {
    MediaAsset::from_tool_file(uri, data, mime).ok_or_else(|| {
        AiError::invalid_request("Tool result file item must specify either `uri` or `data`")
    })
}

struct MediaOptions {
    file_id: Option<String>,
    title: Option<String>,
    context: Option<String>,
    citations: Option<Value>,
    transformations: Option<Value>,
}

fn decode_media_options(raw: Option<&Map<String, Value>>) -> Result<MediaOptions> {
    let Some(obj) = raw else {
        return Ok(MediaOptions {
            file_id: None,
            title: None,
            context: None,
            citations: None,
            transformations: None,
        });
    };
    let file_id = decode_opt_string(obj.get("file_id"), "media.file_id")?;
    let title = decode_opt_string(obj.get("title"), "media.title")?;
    let context = decode_opt_string(obj.get("context"), "media.context")?;
    let citations = match obj.get("citations") {
        None => None,
        Some(c) => {
            let cobj = c.as_object().ok_or_else(|| {
                AiError::invalid_request("Anthropic media `citations` must be an object")
            })?;
            if !cobj.get("enabled").is_some_and(Value::is_boolean) {
                return Err(AiError::invalid_request(
                    "Anthropic media `citations.enabled` must be a boolean",
                ));
            }
            Some(c.clone())
        }
    };
    let transformations = match obj.get("transformations") {
        None => None,
        Some(t) => {
            let tobj = t.as_object().ok_or_else(|| {
                AiError::invalid_request("Anthropic media `transformations` must be an object")
            })?;
            if let Some(ov) = tobj.get("oversized_image") {
                match ov.as_str() {
                    Some("downsize" | "error") => {}
                    _ => {
                        return Err(AiError::invalid_request(
                            "Anthropic media `transformations.oversized_image` must be \"downsize\" or \"error\"",
                        ));
                    }
                }
            }
            Some(t.clone())
        }
    };
    Ok(MediaOptions {
        file_id,
        title,
        context,
        citations,
        transformations,
    })
}

fn lower_media(
    part: &MediaPart,
    request: &Request,
    breakpoints: Option<&mut Breakpoints>,
) -> Result<Value> {
    let mime = part.media.media_type.to_ascii_lowercase();
    let cache_ctrl = breakpoints.and_then(|bp| bp.take(part.cache.as_ref()));

    if mime.starts_with("video/") {
        let source = if let Some(b64) = part.media.inline_base64() {
            json!({ "type": "base64", "media_type": mime, "data": b64 })
        } else {
            match &part.media.source {
                MediaSource::Url { url } => json!({ "type": "url", "url": url }),
                MediaSource::Ref { provider, id } => {
                    if provider != request.model.provider() {
                        return Err(AiError::invalid_request(format!(
                            "Messages video accepts inline bytes, data URLs, http(s) URLs, and {} references; got {provider}:{id}",
                            request.model.provider()
                        )));
                    }
                    if id.contains("://") {
                        json!({ "type": "url", "url": id })
                    } else {
                        json!({ "type": "file", "file_id": id })
                    }
                }
                _ => unreachable!("inline_base64 handled Bytes and Base64"),
            }
        };
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("video".into()));
        obj.insert("source".into(), source);
        if let Some(cc) = cache_ctrl {
            obj.insert("cache_control".into(), cc);
        }
        return Ok(Value::Object(obj));
    }

    let metadata_key = request.model.metadata_key();
    let options = decode_media_options(part.native.as_ref().and_then(|m| m.get(metadata_key)))?;

    let build_image = |source: Value| -> Value {
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("image".into()));
        obj.insert("source".into(), source);
        if let Some(cc) = &cache_ctrl {
            obj.insert("cache_control".into(), cc.clone());
        }
        if let Some(tr) = &options.transformations {
            obj.insert("transformations".into(), tr.clone());
        }
        Value::Object(obj)
    };

    let build_document = |source: Value| -> Value {
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("document".into()));
        obj.insert("source".into(), source);
        if let Some(cc) = &cache_ctrl {
            obj.insert("cache_control".into(), cc.clone());
        }
        if let Some(title) = options
            .title
            .as_deref()
            .or_else(|| part.filename.as_deref().filter(|s| !s.is_empty()))
        {
            obj.insert("title".into(), Value::String(title.to_owned()));
        }
        if let Some(ctx) = &options.context {
            obj.insert("context".into(), Value::String(ctx.clone()));
        }
        if let Some(cit) = &options.citations {
            obj.insert("citations".into(), cit.clone());
        }
        Value::Object(obj)
    };

    if let Some(file_id) = options.file_id.as_deref().filter(|s| !s.is_empty()) {
        let source = json!({ "type": "file", "file_id": file_id });
        return Ok(if mime.starts_with("image/") {
            build_image(source)
        } else {
            build_document(source)
        });
    }

    if let MediaSource::Url { url } = &part.media.source {
        let trimmed = url.trim();
        if is_http_url(trimmed) {
            if mime.starts_with("image/") {
                return Ok(build_image(json!({ "type": "url", "url": trimmed })));
            }
            if mime == "application/pdf" {
                return Ok(build_document(json!({ "type": "url", "url": trimmed })));
            }
        }
    }

    let b64 = part.media.inline_base64().ok_or_else(|| {
        AiError::invalid_request(format!(
            "Anthropic Messages requires inline media (bytes or base64); {:?} sources must be materialized first",
            part.media.source
        ))
    })?;

    if mime == "text/plain" {
        let decoded = STANDARD.decode(&b64).map_err(|err| {
            AiError::invalid_request(format!("Invalid base64 in text/plain document: {err}"))
        })?;
        let text = String::from_utf8_lossy(&decoded).into_owned();
        return Ok(build_document(json!({
            "type": "text",
            "media_type": "text/plain",
            "data": text,
        })));
    }

    if mime == "application/pdf" {
        return Ok(build_document(json!({
            "type": "base64",
            "media_type": "application/pdf",
            "data": b64,
        })));
    }

    if !mime.starts_with("image/") {
        return Err(AiError::invalid_request(format!(
            "Anthropic Messages does not support media type {}",
            part.media.media_type
        )));
    }

    Ok(build_image(json!({
        "type": "base64",
        "media_type": mime,
        "data": b64,
    })))
}

fn require_thinking_signature(request: &Request, signature: Option<&str>) -> bool {
    if let Some(explicit) = request.model.compatibility().require_signature {
        return explicit;
    }
    if signature == Some("") {
        return false;
    }
    let provider = request.model.provider().to_ascii_lowercase();
    let model = request.model.id().to_ascii_lowercase();
    let base_url = request.model.base_url().unwrap_or("").to_ascii_lowercase();
    if matches!(
        provider.as_str(),
        "kimi-for-coding" | "moonshotai" | "moonshotai-cn"
    ) || model.starts_with("kimi-")
        || base_url.contains("api.kimi.com/coding")
        || base_url.contains("api.moonshot.ai/anthropic")
        || base_url.contains("api.moonshot.cn/anthropic")
    {
        return false;
    }
    if provider.contains("xiaomi") || model.contains("mimo") || base_url.contains("xiaomimimo.com")
    {
        return false;
    }
    if model.starts_with("qwen") || model.starts_with("minimax-") {
        return false;
    }
    true
}

fn accepts_native_system_after(message: Option<&Value>) -> bool {
    let Some(obj) = message.and_then(Value::as_object) else {
        return false;
    };
    let role = obj.get("role").and_then(Value::as_str);
    if role == Some("user") {
        return true;
    }
    role == Some("assistant")
        && obj
            .get("content")
            .and_then(Value::as_array)
            .and_then(|arr| arr.last())
            .and_then(Value::as_object)
            .and_then(|b| b.get("type"))
            .and_then(Value::as_str)
            == Some("server_tool_use")
}

fn lower_native_system_update(parts: &[SystemPart], breakpoints: &mut Breakpoints) -> Value {
    let content: Vec<Value> = parts
        .iter()
        .map(|p| {
            let mut obj = Map::new();
            obj.insert("type".into(), Value::String("text".into()));
            obj.insert("text".into(), Value::String(p.text.clone()));
            if let Some(cc) = breakpoints.take(p.cache.as_ref()) {
                obj.insert("cache_control".into(), cc);
            }
            Value::Object(obj)
        })
        .collect();
    json!({ "role": "system", "content": content })
}

fn lower_wrapped_system_update(parts: &[SystemPart], breakpoints: &mut Breakpoints) -> Value {
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String("text".into()));
    obj.insert("text".into(), Value::String(wrap_system_update(parts)));
    if let Some(cc) = breakpoints.take(parts.last().and_then(|p| p.cache.as_ref())) {
        obj.insert("cache_control".into(), cc);
    }
    Value::Object(obj)
}

fn lower_tools_update(
    parts: &[SystemPart],
    changes: &ToolChanges,
    breakpoints: &mut Breakpoints,
) -> Value {
    let mut content = Vec::new();
    for tool in flatten_tools(&changes.add) {
        content.push(json!({
            "type": "tool_addition",
            "tool": {
                "type": "tool_definition",
                "definition": lower_function_tool(breakpoints, &tool),
            }
        }));
    }
    for name in &changes.remove {
        content.push(json!({
            "type": "tool_removal",
            "tool": {
                "type": "tool_reference",
                "name": name,
            }
        }));
    }
    for p in parts {
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("text".into()));
        obj.insert("text".into(), Value::String(p.text.clone()));
        if let Some(cc) = breakpoints.take(p.cache.as_ref()) {
            obj.insert("cache_control".into(), cc);
        }
        content.push(Value::Object(obj));
    }
    json!({ "role": "system", "content": content })
}

fn append_to_user_turn(messages: &mut Vec<Value>, block: Value) {
    if let Some(last) = messages.last_mut().and_then(Value::as_object_mut)
        && last.get("role").and_then(Value::as_str) == Some("user")
        && let Some(content) = last.get_mut("content").and_then(Value::as_array_mut)
    {
        content.push(block);
        return;
    }
    messages.push(json!({ "role": "user", "content": [block] }));
}

fn release_held(
    messages: &mut Vec<Value>,
    held: &mut Vec<Message>,
    breakpoints: &mut Breakpoints,
) -> Result<()> {
    if held.is_empty() {
        return Ok(());
    }
    let last_non_system = messages.iter().rev().find(|m| {
        m.as_object()
            .and_then(|o| o.get("role"))
            .and_then(Value::as_str)
            != Some("system")
    });
    let native = accepts_native_system_after(last_non_system);

    for update in held.drain(..) {
        let Message::System(sys) = update else {
            continue;
        };
        if let Some(changes) = &sys.tools {
            if !native {
                return Err(AiError::invalid_request(
                    "Anthropic Messages tool updates must follow a user message or tool result",
                ));
            }
            let lowered = lower_tools_update(&sys.content, changes, breakpoints);
            let non_empty = lowered
                .as_object()
                .and_then(|o| o.get("content"))
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if non_empty {
                messages.push(lowered);
            }
            continue;
        }
        if native {
            messages.push(lower_native_system_update(&sys.content, breakpoints));
        } else {
            append_to_user_turn(
                messages,
                lower_wrapped_system_update(&sys.content, breakpoints),
            );
        }
    }
    Ok(())
}

fn signature_from_metadata<'a>(metadata: Option<&'a NativeMetadata>, key: &str) -> Option<&'a str> {
    metadata?.get(key)?.get("signature")?.as_str()
}

fn redacted_data_from_metadata<'a>(
    metadata: Option<&'a NativeMetadata>,
    key: &str,
) -> Option<&'a str> {
    metadata?.get(key)?.get("redactedData")?.as_str()
}

fn emits_message(request: &Request, message: &Message) -> bool {
    match message {
        Message::System(_) => false,
        Message::User(user) => user.content.iter().any(|part| match part {
            UserContentPart::Text(t) => !t.text.trim().is_empty(),
            UserContentPart::Media(_) => true,
        }),
        Message::Tool(tool) => !tool.content.is_empty(),
        Message::Assistant(assistant) => {
            let metadata_key = request.model.metadata_key();
            assistant.content.iter().any(|part| match part {
                AssistantContentPart::Text(t) => !t.text.trim().is_empty(),
                AssistantContentPart::Reasoning(r) => {
                    let signature = r
                        .encrypted
                        .as_deref()
                        .or_else(|| signature_from_metadata(r.native.as_ref(), metadata_key));
                    if signature.is_none()
                        && redacted_data_from_metadata(r.native.as_ref(), metadata_key).is_some()
                    {
                        return true;
                    }
                    if signature.is_some_and(|sig| !sig.trim().is_empty()) {
                        return true;
                    }
                    !r.text.trim().is_empty() && !require_thinking_signature(request, signature)
                }
                _ => true,
            })
        }
    }
}

fn lower_messages(
    request: &Request,
    input_messages: &[Message],
    breakpoints: &mut Breakpoints,
) -> Result<Vec<Value>> {
    let mut messages: Vec<Value> = Vec::with_capacity(input_messages.len());
    let metadata_key = request.model.metadata_key();
    let hold_updates = supports_native_system_updates(request);
    let mut held: Vec<Message> = Vec::new();
    let mut pending_local_tools: BTreeSet<&str> = BTreeSet::new();

    for message in input_messages {
        match message {
            Message::System(sys) => {
                if let Some(update) = effort_update(message) {
                    let effort = update
                        .effort
                        .as_ref()
                        .map(|e| e.as_str())
                        .unwrap_or_else(|| default_claude_effort(request));
                    messages.push(json!({
                        "role": "system",
                        "content": [],
                        "output_config": { "effort": effort },
                    }));
                    continue;
                }
                if tools_update(message).is_some() {
                    held.push(message.clone());
                    continue;
                }
                if !pending_local_tools.is_empty() {
                    return Err(AiError::invalid_request(
                        "Anthropic Messages system updates cannot split a local tool call from its tool result",
                    ));
                }
                if hold_updates {
                    held.push(message.clone());
                } else {
                    append_to_user_turn(
                        &mut messages,
                        lower_wrapped_system_update(&sys.content, breakpoints),
                    );
                }
            }
            Message::User(user) => {
                let mut content = Vec::new();
                for part in &user.content {
                    match part {
                        UserContentPart::Text(t) => {
                            if t.text.trim().is_empty() {
                                continue;
                            }
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String("text".into()));
                            obj.insert("text".into(), Value::String(t.text.clone()));
                            if let Some(cc) = breakpoints.take(t.cache.as_ref()) {
                                obj.insert("cache_control".into(), cc);
                            }
                            content.push(Value::Object(obj));
                        }
                        UserContentPart::Media(m) => {
                            content.push(lower_media(m, request, Some(breakpoints))?);
                        }
                    }
                }
                if !content.is_empty() {
                    messages.push(json!({ "role": "user", "content": content }));
                }
            }
            Message::Assistant(assistant) => {
                let mut content = Vec::new();
                for part in &assistant.content {
                    match part {
                        AssistantContentPart::Compaction(c) => {
                            let text_opt = c.summary_text().map(|opt| opt.map(str::to_owned));
                            let Some(compaction_text) = text_opt.filter(|_| {
                                c.provider.as_deref() == Some(request.model.provider())
                            }) else {
                                return Err(AiError::invalid_request(
                                    "Compaction state must be replayed to its originating provider and API",
                                ));
                            };
                            let wire_content = match compaction_text {
                                Some(s) => Value::String(s),
                                None => Value::Null,
                            };
                            content.push(json!({
                                "type": "compaction",
                                "content": wire_content,
                            }));
                        }
                        AssistantContentPart::Text(t) => {
                            if t.text.trim().is_empty() {
                                continue;
                            }
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String("text".into()));
                            obj.insert("text".into(), Value::String(t.text.clone()));
                            if let Some(cc) = breakpoints.take(t.cache.as_ref()) {
                                obj.insert("cache_control".into(), cc);
                            }
                            content.push(Value::Object(obj));
                        }
                        AssistantContentPart::Reasoning(r) => {
                            let signature = r.encrypted.as_deref().or_else(|| {
                                signature_from_metadata(r.native.as_ref(), metadata_key)
                            });
                            let redacted =
                                redacted_data_from_metadata(r.native.as_ref(), metadata_key);
                            if signature.is_none()
                                && let Some(data) = redacted
                            {
                                content.push(json!({
                                    "type": "redacted_thinking",
                                    "data": data,
                                }));
                                continue;
                            }
                            match signature {
                                None => {
                                    if !r.text.trim().is_empty()
                                        && !require_thinking_signature(request, None)
                                    {
                                        content.push(json!({
                                            "type": "thinking",
                                            "thinking": r.text,
                                            "signature": "",
                                        }));
                                    }
                                }
                                Some(sig) if sig.trim().is_empty() => {
                                    if !r.text.trim().is_empty()
                                        && !require_thinking_signature(request, Some(sig))
                                    {
                                        content.push(json!({
                                            "type": "thinking",
                                            "thinking": r.text,
                                            "signature": "",
                                        }));
                                    }
                                }
                                Some(sig) => {
                                    content.push(json!({
                                        "type": "thinking",
                                        "thinking": r.text,
                                        "signature": sig,
                                    }));
                                }
                            }
                        }
                        AssistantContentPart::ToolCall(call) => {
                            let server = call.provider_executed == Some(true);
                            if !server {
                                pending_local_tools.insert(call.id.as_str());
                            }
                            let cc = if server {
                                None
                            } else {
                                breakpoints.take(call.cache.as_ref())
                            };
                            content.push(lower_tool_call(call, server, cc, metadata_key));
                        }
                        AssistantContentPart::ToolResult(res)
                            if res.provider_executed == Some(true) =>
                        {
                            content.push(lower_server_tool_result(res, metadata_key)?);
                        }
                        _ => {
                            return Err(AiError::invalid_request(
                                "Anthropic Messages assistant messages only support text, reasoning, and tool-call content for now",
                            ));
                        }
                    }
                }
                if content.is_empty() {
                    continue;
                }
                release_held(&mut messages, &mut held, breakpoints)?;
                messages.push(json!({ "role": "assistant", "content": content }));
            }
            Message::Tool(tool_msg) => {
                let mut content = Vec::with_capacity(tool_msg.content.len());
                for part in &tool_msg.content {
                    pending_local_tools.remove(part.id.as_str());
                    let mut obj = Map::new();
                    obj.insert("type".into(), Value::String("tool_result".into()));
                    obj.insert(
                        "tool_use_id".into(),
                        Value::String(scrub_tool_call_id(&part.id)),
                    );
                    obj.insert("content".into(), lower_tool_result_content(part, request)?);
                    if matches!(part.result, ToolResultValue::Error { .. }) {
                        obj.insert("is_error".into(), Value::Bool(true));
                    }
                    if let Some(cc) = breakpoints.take(part.cache.as_ref()) {
                        obj.insert("cache_control".into(), cc);
                    }
                    content.push(Value::Object(obj));
                }
                let prev_is_tool_results =
                    messages.last().and_then(Value::as_object).is_some_and(|m| {
                        m.get("role").and_then(Value::as_str) == Some("user")
                            && m.get("content")
                                .and_then(Value::as_array)
                                .is_some_and(|arr| {
                                    !arr.is_empty()
                                        && arr.iter().all(|b| {
                                            b.as_object()
                                                .and_then(|o| o.get("type"))
                                                .and_then(Value::as_str)
                                                == Some("tool_result")
                                        })
                                })
                    });
                if prev_is_tool_results
                    && let Some(prev_content) = messages
                        .last_mut()
                        .and_then(Value::as_object_mut)
                        .and_then(|m| m.get_mut("content"))
                        .and_then(Value::as_array_mut)
                {
                    prev_content.extend(content);
                } else {
                    messages.push(json!({ "role": "user", "content": content }));
                }
            }
        }
    }

    release_held(&mut messages, &mut held, breakpoints)?;
    Ok(messages)
}

// =============================================================================
// Streaming SSE Parser State Machine
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodePhase {
    Reading,
    Done,
}

fn deserialize_non_null_cow<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Cow<'de, str>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s: Cow<'de, str> = Deserialize::deserialize(deserializer)?;
    Ok(Some(s))
}

fn deserialize_present_nullable_cow<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<Cow<'de, str>>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt: Option<Cow<'de, str>> = Deserialize::deserialize(deserializer)?;
    Ok(Some(opt))
}

fn deserialize_present_value<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct WireStopDetails<'a> {
    #[serde(borrow, default)]
    category: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    explanation: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct WireContentBlock<'a> {
    #[serde(rename = "type", borrow)]
    block_type: Cow<'a, str>,
    #[serde(default, deserialize_with = "deserialize_non_null_cow")]
    id: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_non_null_cow")]
    name: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_non_null_cow")]
    text: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_non_null_cow")]
    thinking: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_non_null_cow")]
    signature: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_non_null_cow")]
    data: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_non_null_cow")]
    tool_use_id: Option<Cow<'a, str>>,
    #[serde(default)]
    input: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present_value")]
    content: Option<Value>,
    #[serde(default)]
    caller: Option<Value>,
}

#[derive(Deserialize)]
struct WireDelta<'a> {
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_non_null_cow"
    )]
    delta_type: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_non_null_cow")]
    text: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_non_null_cow")]
    thinking: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_non_null_cow")]
    partial_json: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_non_null_cow")]
    signature: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "deserialize_present_nullable_cow")]
    content: Option<Option<Cow<'a, str>>>,
    #[serde(borrow, default)]
    stop_reason: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    stop_sequence: Option<Cow<'a, str>>,
    #[serde(default)]
    stop_details: Option<WireStopDetails<'a>>,
}

#[derive(Deserialize)]
struct WireMessageStart {
    #[serde(default)]
    usage: Option<Value>,
}

#[derive(Deserialize)]
struct WireStreamError<'a> {
    #[serde(rename = "type", borrow, default)]
    error_type: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    message: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct WireAnthropicEvent<'a> {
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_non_null_cow"
    )]
    event_type: Option<Cow<'a, str>>,
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    incomplete: Option<bool>,
    #[serde(borrow, default)]
    content_block: Option<WireContentBlock<'a>>,
    #[serde(borrow, default)]
    delta: Option<WireDelta<'a>>,
    #[serde(default)]
    message: Option<WireMessageStart>,
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    copilot_usage: Option<Value>,
    #[serde(borrow, default)]
    error: Option<WireStreamError<'a>>,
}

fn decode_anthropic_stream(
    request: &Request,
    response: ExecutedResponse,
    observer: Option<ThreadObserver>,
) -> EventStream {
    let include_raw = request.include_raw;
    let http_ctx = HttpContext {
        url: response.url,
        status: response.status,
        headers: response.headers,
    };
    let state = ParserState::new(
        request.model.provider().to_owned(),
        request.model.metadata_key().to_owned(),
        http_ctx,
    );
    let sse = SseStream::new(
        response.body,
        SseOptions {
            include_done: false,
            allowed_events: Some(SSE_EVENTS.to_vec()),
        },
    );

    let stream = futures_util::stream::unfold(
        (
            sse,
            state,
            observer,
            VecDeque::<StreamEvent>::new(),
            DecodePhase::Reading,
            include_raw,
        ),
        |(mut sse, mut state, mut observer, mut pending, mut phase, include_raw)| async move {
            loop {
                if let Some(ev) = pending.pop_front() {
                    return Some((Ok(ev), (sse, state, observer, pending, phase, include_raw)));
                }
                if phase == DecodePhase::Done {
                    return None;
                }
                match sse.next().await {
                    Some(Ok(frame)) => {
                        let step_result = if include_raw || observer.is_some() {
                            match serde_json::from_str::<Value>(&frame.data) {
                                Ok(raw_json) => {
                                    if let Some(obs) = observer.as_mut() {
                                        obs.observe(&raw_json);
                                    }
                                    let res = state.step_value(&raw_json, &frame.data);
                                    if include_raw && res.is_ok() {
                                        pending.push_back(StreamEvent::Raw(RawEvent {
                                            data: raw_json,
                                        }));
                                    }
                                    res
                                }
                                Err(_) => Err(state.invalid_event_raw(&frame.data)),
                            }
                        } else {
                            state.step_str(&frame.data)
                        };
                        match step_result {
                            Ok(events) => pending.extend(events),
                            Err(err) => {
                                phase = DecodePhase::Done;
                                return Some((
                                    Err(err),
                                    (sse, state, observer, pending, phase, include_raw),
                                ));
                            }
                        }
                    }
                    Some(Err(err)) => {
                        phase = DecodePhase::Done;
                        return Some((
                            Err(err),
                            (sse, state, observer, pending, phase, include_raw),
                        ));
                    }
                    None => {
                        if state.saw_message_stop
                            && let Some(obs) = observer.as_ref()
                        {
                            obs.complete();
                        }
                        return None;
                    }
                }
            }
        },
    );

    EventStream::new(stream)
}

#[derive(Debug, Clone)]
struct PendingTool {
    id: String,
    name: String,
    input: String,
    provider_executed: bool,
    native: Option<NativeMetadata>,
}

#[derive(Debug, Clone)]
struct SignatureState {
    signature: String,
    streamed: bool,
}

/// Exclusive per-index state of an open Anthropic content block.
///
/// Replaces five separate collections (`open_text`, `open_reasoning`, `compactions`,
/// `tools`, `reasoning_signatures`) so conflicting states for one index are unrepresentable
/// and hot delta frames never re-format block IDs.
enum OpenBlock {
    Text {
        id: String,
    },
    Reasoning {
        id: String,
        signature: Option<SignatureState>,
    },
    Tool(PendingTool),
    Compaction {
        content: Option<String>,
    },
}

struct PendingFinish {
    finish: FinishDetails,
    native: Option<NativeMetadata>,
}

enum FinishedTool {
    Call(ToolCallEvent),
    Error(ToolInputErrorEvent),
}

struct ParserState {
    provider: crate::schema::ids::ProviderId,
    metadata_key: String,
    http_ctx: HttpContext,
    blocks: BTreeMap<usize, OpenBlock>,
    usage: Option<Usage>,
    pending_finish: Option<PendingFinish>,
    // Hold the last completed tool-call until the next non-fallback block starts
    // or a safe terminal stop_reason arrives, so refused/truncated replies never
    // dispatch a cut-off tool call that happened to close as valid JSON.
    pending_tool_call: Option<ToolCallEvent>,
    saw_message_stop: bool,
}

impl ParserState {
    fn new(
        provider: crate::schema::ids::ProviderId,
        metadata_key: String,
        http_ctx: HttpContext,
    ) -> Self {
        Self {
            provider,
            metadata_key,
            http_ctx,
            blocks: BTreeMap::new(),
            usage: None,
            pending_finish: None,
            pending_tool_call: None,
            saw_message_stop: false,
        }
    }

    fn take_pending_tool_call(&mut self) -> Option<StreamEvent> {
        self.pending_tool_call.take().map(StreamEvent::ToolCall)
    }

    fn invalid_event(&self, message: impl Into<String>, body: Option<String>) -> AiError {
        let code = crate::classify::reported_code(body.as_deref(), Some(&self.http_ctx));
        AiError::new(
            AiErrorReason::InvalidOutput {
                route: Some(ADAPTER.into()),
            },
            message.into(),
        )
        .with_body(body)
        .with_http(Some(self.http_ctx.clone()))
        .with_code(code)
    }

    fn invalid_event_raw(&self, raw: &str) -> AiError {
        self.invalid_event(
            "Invalid anthropic/messages stream event",
            Some(raw.to_owned()),
        )
    }

    fn native_meta(&self, map: Map<String, Value>) -> NativeMetadata {
        let mut meta = NativeMetadata::new();
        meta.insert(self.metadata_key.clone(), map);
        meta
    }

    /// Fast path: deserialize directly from the SSE JSON slice into borrowed wire structs
    /// with zero `serde_json::Value` allocation on token deltas.
    ///
    /// Falls back to `step_value` only when typed parsing fails (e.g. unknown future block/delta
    /// shapes with arbitrary fields or malformed frames needing exact validation semantics).
    fn step_str(&mut self, raw_str: &str) -> Result<Vec<StreamEvent>> {
        let Ok(wire) = serde_json::from_str::<WireAnthropicEvent<'_>>(raw_str) else {
            let raw_json: Value =
                serde_json::from_str(raw_str).map_err(|_| self.invalid_event_raw(raw_str))?;
            return self.step_value(&raw_json, raw_str);
        };
        self.step_wire(wire, raw_str)
    }

    fn step_wire(
        &mut self,
        wire: WireAnthropicEvent<'_>,
        raw_str: &str,
    ) -> Result<Vec<StreamEvent>> {
        let event_type = match wire.event_type.as_deref() {
            None => {
                if wire.error.is_some() {
                    "error"
                } else {
                    return Ok(Vec::new());
                }
            }
            Some(s) => s,
        };

        if !SSE_EVENTS.contains(&event_type) {
            return Ok(Vec::new());
        }

        match event_type {
            "message_start" => {
                if let Some(usage_val) = wire.message.and_then(|m| m.usage) {
                    let frame_copilot = wire.copilot_usage.map(|cu| json!({ "copilot_usage": cu }));
                    if let Some(mapped) =
                        map_usage(&usage_val, &self.metadata_key, frame_copilot.as_ref())
                    {
                        self.usage =
                            merge_usage(self.usage.take(), Some(mapped), &self.metadata_key);
                    }
                }
                Ok(Vec::new())
            }
            "content_block_start" => {
                let Some(block) = wire.content_block else {
                    return Err(self.invalid_event_raw(raw_str));
                };
                self.on_wire_block_start(wire.index, block, raw_str)
            }
            "content_block_delta" => {
                let Some(delta) = wire.delta else {
                    return Err(self.invalid_event_raw(raw_str));
                };
                self.on_wire_block_delta(wire.index, delta)
            }
            "content_block_stop" => {
                self.on_content_block_stop(wire.index, wire.incomplete.unwrap_or(false))
            }
            "message_delta" => {
                let Some(delta) = wire.delta else {
                    return Err(self.invalid_event_raw(raw_str));
                };
                let frame_copilot = wire.copilot_usage.map(|cu| json!({ "copilot_usage": cu }));
                if let Some(usage_val) = wire.usage
                    && let Some(mapped) =
                        map_usage(&usage_val, &self.metadata_key, frame_copilot.as_ref())
                {
                    self.usage = merge_usage(self.usage.take(), Some(mapped), &self.metadata_key);
                }
                self.apply_message_delta_stop(
                    delta.stop_reason.as_deref(),
                    delta.stop_sequence.as_deref(),
                    delta.stop_details.as_ref().map(|d| {
                        (
                            d.category.as_deref().filter(|s| !s.is_empty()),
                            d.explanation.as_deref().filter(|s| !s.is_empty()),
                        )
                    }),
                    raw_str,
                )
            }
            "message_stop" => {
                self.saw_message_stop = true;
                self.on_message_stop()
            }
            "error" => Err(self.on_error_parts(
                wire.error
                    .as_ref()
                    .and_then(|e| e.error_type.as_deref())
                    .filter(|s| !s.is_empty()),
                wire.error
                    .as_ref()
                    .and_then(|e| e.message.as_deref())
                    .filter(|s| !s.is_empty()),
                raw_str,
            )),
            _ => Ok(Vec::new()),
        }
    }

    fn on_wire_block_start(
        &mut self,
        index: Option<usize>,
        block: WireContentBlock<'_>,
        raw_str: &str,
    ) -> Result<Vec<StreamEvent>> {
        let block_type = block.block_type.as_ref();
        if block_type == "fallback" {
            self.pending_tool_call = None;
            return Ok(Vec::new());
        }
        if block_type == "compaction" {
            let idx = index.ok_or_else(|| self.invalid_event_raw(raw_str))?;
            let content = match block.content {
                Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s),
                _ => return Err(self.invalid_event_raw(raw_str)),
            };
            self.blocks.insert(idx, OpenBlock::Compaction { content });
            return Ok(self.take_pending_tool_call().into_iter().collect());
        }

        let mut events = Vec::new();
        match block_type {
            "tool_use" | "server_tool_use" => {
                let idx = index.ok_or_else(|| {
                    self.invalid_event(format!("Anthropic {block_type} missing index"), None)
                })?;
                let id = block
                    .id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        self.invalid_event(
                            format!("Anthropic tool_use missing id at index {idx}"),
                            None,
                        )
                    })?
                    .to_owned();
                if let Some(ev) = self.take_pending_tool_call() {
                    events.push(ev);
                }
                let name = block.name.map(Cow::into_owned).unwrap_or_default();
                let initial_input = match block.input {
                    Some(Value::Object(map)) if map.is_empty() => String::new(),
                    Some(v) => serde_json::to_string(&v).unwrap_or_default(),
                    None => String::new(),
                };
                let provider_executed = block_type == "server_tool_use";
                let native = if provider_executed && let Some(Value::Object(caller)) = block.caller
                {
                    let mut m = Map::new();
                    m.insert("caller".into(), Value::Object(caller));
                    Some(self.native_meta(m))
                } else {
                    None
                };
                self.blocks.insert(
                    idx,
                    OpenBlock::Tool(PendingTool {
                        id: id.clone(),
                        name: name.clone(),
                        input: initial_input,
                        provider_executed,
                        native: native.clone(),
                    }),
                );
                events.push(StreamEvent::ToolInputStart(ToolInputStartEvent {
                    id,
                    name,
                    namespace: None,
                    provider_executed: provider_executed.then_some(true),
                    native,
                }));
            }
            "text" => {
                if let Some(ev) = self.take_pending_tool_call() {
                    events.push(ev);
                }
                if let Some(text) = block.text {
                    let idx = index.unwrap_or(0);
                    let id = match self.blocks.get(&idx) {
                        Some(OpenBlock::Text { id }) => id.clone(),
                        _ => {
                            let id = format!("text-{idx}");
                            self.blocks.insert(idx, OpenBlock::Text { id: id.clone() });
                            events.push(StreamEvent::TextStart(TextStartEvent {
                                id: id.clone(),
                                native: None,
                            }));
                            id
                        }
                    };
                    if !text.is_empty() {
                        events.push(StreamEvent::TextDelta(TextDeltaEvent {
                            id,
                            text: text.into_owned(),
                            native: None,
                        }));
                    }
                }
            }
            "thinking" => {
                if let Some(ev) = self.take_pending_tool_call() {
                    events.push(ev);
                }
                if let Some(thinking) = block.thinking {
                    let idx = index.unwrap_or(0);
                    let sig = block.signature.as_deref();
                    let meta = sig.map(|s| {
                        let mut m = Map::new();
                        m.insert("signature".into(), Value::String(s.to_owned()));
                        self.native_meta(m)
                    });
                    let initial_sig = match (index, sig) {
                        (Some(_), Some(s)) => Some(SignatureState {
                            signature: s.to_owned(),
                            streamed: false,
                        }),
                        _ => None,
                    };
                    let id = match self.blocks.get_mut(&idx) {
                        Some(OpenBlock::Reasoning { id, signature }) => {
                            if initial_sig.is_some() {
                                *signature = initial_sig;
                            }
                            id.clone()
                        }
                        _ => {
                            let id = format!("reasoning-{idx}");
                            self.blocks.insert(
                                idx,
                                OpenBlock::Reasoning {
                                    id: id.clone(),
                                    signature: initial_sig,
                                },
                            );
                            events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                                id: id.clone(),
                                native: meta.clone(),
                            }));
                            id
                        }
                    };
                    if !thinking.is_empty() {
                        events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                            id,
                            text: thinking.into_owned(),
                            native: meta,
                        }));
                    }
                }
            }
            "redacted_thinking" => {
                if let Some(ev) = self.take_pending_tool_call() {
                    events.push(ev);
                }
                if let Some(data) = block.data {
                    let idx = index.unwrap_or(0);
                    let mut m = Map::new();
                    m.insert("redactedData".into(), Value::String(data.into_owned()));
                    let meta = self.native_meta(m);
                    if !matches!(self.blocks.get(&idx), Some(OpenBlock::Reasoning { .. })) {
                        let id = format!("reasoning-{idx}");
                        self.blocks.insert(
                            idx,
                            OpenBlock::Reasoning {
                                id: id.clone(),
                                signature: None,
                            },
                        );
                        events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                            id,
                            native: Some(meta),
                        }));
                    }
                }
            }
            other => {
                if let Some(ev) = self.take_pending_tool_call() {
                    events.push(ev);
                }
                if let Some(tool_name) = server_tool_result_name(other) {
                    let content = block.content.unwrap_or(Value::Null);
                    let is_error = content
                        .as_object()
                        .and_then(|o| o.get("type"))
                        .and_then(Value::as_str)
                        .is_some_and(|t| t.ends_with("_tool_result_error"));
                    let mut meta_inner = Map::new();
                    meta_inner.insert("blockType".into(), Value::String(other.to_owned()));
                    meta_inner.insert("result".into(), content.clone());
                    if let Some(Value::Object(caller)) = block.caller {
                        meta_inner.insert("caller".into(), Value::Object(caller));
                    }
                    let result = if is_error {
                        ToolResultValue::error_from_value(content)
                    } else {
                        ToolResultValue::Json { value: content }
                    };
                    events.push(StreamEvent::ToolResult(ToolResultEvent {
                        id: block.tool_use_id.map(Cow::into_owned).unwrap_or_default(),
                        name: tool_name.to_owned(),
                        namespace: None,
                        result,
                        provider_executed: Some(true),
                        native: Some(self.native_meta(meta_inner)),
                    }));
                }
            }
        }
        Ok(events)
    }

    fn on_wire_block_delta(
        &mut self,
        index: Option<usize>,
        delta: WireDelta<'_>,
    ) -> Result<Vec<StreamEvent>> {
        let delta_type = delta.delta_type.as_deref().unwrap_or("");
        let mut events = Vec::new();
        match delta_type {
            "compaction_delta" => {
                let idx = index.ok_or_else(|| {
                    self.invalid_event("Compaction delta is missing its block or content", None)
                })?;
                let Some(next_content) = delta.content else {
                    return Err(self
                        .invalid_event("Compaction delta is missing its block or content", None));
                };
                let Some(OpenBlock::Compaction { content }) = self.blocks.get_mut(&idx) else {
                    return Err(self
                        .invalid_event("Compaction delta is missing its block or content", None));
                };
                *content = next_content.map(Cow::into_owned);
            }
            "text_delta" => {
                if let Some(text) = delta.text
                    && !text.is_empty()
                    && let Some(OpenBlock::Text { id }) = self.blocks.get(&index.unwrap_or(0))
                {
                    events.push(StreamEvent::TextDelta(TextDeltaEvent {
                        id: id.clone(),
                        text: text.into_owned(),
                        native: None,
                    }));
                }
            }
            "thinking_delta" => {
                if let Some(thinking) = delta.thinking
                    && !thinking.is_empty()
                    && let Some(OpenBlock::Reasoning { id, .. }) =
                        self.blocks.get(&index.unwrap_or(0))
                {
                    events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                        id: id.clone(),
                        text: thinking.into_owned(),
                        native: None,
                    }));
                }
            }
            "signature_delta" => {
                if let Some(sig) = delta.signature
                    && let Some(OpenBlock::Reasoning { signature, .. }) =
                        self.blocks.get_mut(&index.unwrap_or(0))
                {
                    match signature {
                        Some(existing) if existing.streamed => {
                            existing.signature.push_str(&sig);
                        }
                        slot => {
                            *slot = Some(SignatureState {
                                signature: sig.into_owned(),
                                streamed: true,
                            });
                        }
                    }
                }
            }
            "input_json_delta" => {
                if let Some(idx) = index
                    && let Some(partial) = delta.partial_json
                    && !partial.is_empty()
                    && let Some(OpenBlock::Tool(tool)) = self.blocks.get_mut(&idx)
                {
                    tool.input.push_str(&partial);
                    events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                        id: tool.id.clone(),
                        name: tool.name.clone(),
                        namespace: None,
                        text: partial.into_owned(),
                    }));
                }
            }
            _ => {}
        }
        Ok(events)
    }

    fn step_value(&mut self, raw: &Value, raw_str: &str) -> Result<Vec<StreamEvent>> {
        let Some(obj) = raw.as_object() else {
            return Err(self.invalid_event_raw(raw_str));
        };

        // Untyped frames (e.g. gateway keepalives or untyped error envelopes).
        let event_type = match obj.get("type") {
            None => {
                if obj.get("error").is_some_and(|v| !v.is_null()) {
                    "error"
                } else {
                    return Ok(Vec::new());
                }
            }
            Some(Value::String(s)) => s.as_str(),
            Some(_) => return Err(self.invalid_event_raw(raw_str)),
        };

        if !SSE_EVENTS.contains(&event_type) {
            return Ok(Vec::new());
        }

        // Validate `index` and `incomplete` if present.
        let index: Option<usize> = match obj.get("index") {
            None => None,
            Some(v) => Some(v.as_u64().ok_or_else(|| self.invalid_event_raw(raw_str))? as usize),
        };
        let incomplete = match obj.get("incomplete") {
            None | Some(Value::Null) => false,
            Some(v) => v.as_bool().ok_or_else(|| self.invalid_event_raw(raw_str))?,
        };

        // Validate unrelated payload shapes strictly (matches TS TypedAnthropicEvent).
        if event_type != "content_block_start"
            && let Some(cb) = obj.get("content_block")
            && !is_valid_stream_block(cb)
        {
            return Err(self.invalid_event_raw(raw_str));
        }
        if event_type != "content_block_delta"
            && let Some(delta) = obj.get("delta")
            && !is_valid_stream_delta(delta)
        {
            return Err(self.invalid_event_raw(raw_str));
        }

        match event_type {
            "message_start" => {
                if let Some(usage_val) = obj
                    .get("message")
                    .and_then(Value::as_object)
                    .and_then(|m| m.get("usage"))
                    && let Some(mapped) = map_usage(usage_val, &self.metadata_key, Some(raw))
                {
                    self.usage = merge_usage(self.usage.take(), Some(mapped), &self.metadata_key);
                }
                Ok(Vec::new())
            }
            "content_block_start" => {
                let Some(cb_val) = obj.get("content_block") else {
                    return Err(self.invalid_event_raw(raw_str));
                };
                let Some(block) = cb_val.as_object() else {
                    return Err(self.invalid_event_raw(raw_str));
                };
                let Some(block_type) = block.get("type").and_then(Value::as_str) else {
                    return Err(self.invalid_event_raw(raw_str));
                };
                if block_type == "fallback" {
                    self.pending_tool_call = None;
                    return Ok(Vec::new());
                }
                if block_type == "compaction" {
                    let idx = index.ok_or_else(|| self.invalid_event_raw(raw_str))?;
                    let content = match block.get("content") {
                        Some(Value::Null) => None,
                        Some(Value::String(s)) => Some(s.clone()),
                        _ => return Err(self.invalid_event_raw(raw_str)),
                    };
                    self.blocks.insert(idx, OpenBlock::Compaction { content });
                    return Ok(self.take_pending_tool_call().into_iter().collect());
                }
                let recognized = matches!(
                    block_type,
                    "text" | "thinking" | "redacted_thinking" | "tool_use" | "server_tool_use"
                ) || server_tool_result_name(block_type).is_some();
                if !recognized {
                    return Ok(self.take_pending_tool_call().into_iter().collect());
                }
                if !is_valid_stream_block(cb_val) {
                    return Err(self.invalid_event_raw(raw_str));
                }
                let wire_block = WireContentBlock {
                    block_type: Cow::Borrowed(block_type),
                    id: block.get("id").and_then(Value::as_str).map(Cow::Borrowed),
                    name: block.get("name").and_then(Value::as_str).map(Cow::Borrowed),
                    text: block.get("text").and_then(Value::as_str).map(Cow::Borrowed),
                    thinking: block
                        .get("thinking")
                        .and_then(Value::as_str)
                        .map(Cow::Borrowed),
                    signature: block
                        .get("signature")
                        .and_then(Value::as_str)
                        .map(Cow::Borrowed),
                    data: block.get("data").and_then(Value::as_str).map(Cow::Borrowed),
                    tool_use_id: block
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .map(Cow::Borrowed),
                    input: block.get("input").cloned(),
                    content: block.get("content").cloned(),
                    caller: block.get("caller").cloned(),
                };
                self.on_wire_block_start(index, wire_block, raw_str)
            }
            "content_block_delta" => {
                let Some(delta_val) = obj.get("delta") else {
                    return Err(self.invalid_event_raw(raw_str));
                };
                let Some(delta) = delta_val.as_object() else {
                    return Err(self.invalid_event_raw(raw_str));
                };
                if let Some(dt) = delta.get("type").and_then(Value::as_str)
                    && !matches!(
                        dt,
                        "compaction_delta"
                            | "text_delta"
                            | "thinking_delta"
                            | "signature_delta"
                            | "input_json_delta"
                    )
                {
                    return Ok(Vec::new());
                }
                if !is_valid_stream_delta(delta_val) {
                    return Err(self.invalid_event_raw(raw_str));
                }
                let wire_delta = WireDelta {
                    delta_type: delta.get("type").and_then(Value::as_str).map(Cow::Borrowed),
                    text: delta.get("text").and_then(Value::as_str).map(Cow::Borrowed),
                    thinking: delta
                        .get("thinking")
                        .and_then(Value::as_str)
                        .map(Cow::Borrowed),
                    partial_json: delta
                        .get("partial_json")
                        .and_then(Value::as_str)
                        .map(Cow::Borrowed),
                    signature: delta
                        .get("signature")
                        .and_then(Value::as_str)
                        .map(Cow::Borrowed),
                    content: delta.get("content").map(|v| v.as_str().map(Cow::Borrowed)),
                    stop_reason: delta
                        .get("stop_reason")
                        .and_then(Value::as_str)
                        .map(Cow::Borrowed),
                    stop_sequence: delta
                        .get("stop_sequence")
                        .and_then(Value::as_str)
                        .map(Cow::Borrowed),
                    stop_details: None,
                };
                self.on_wire_block_delta(index, wire_delta)
            }
            "content_block_stop" => self.on_content_block_stop(index, incomplete),
            "message_delta" => {
                let Some(delta) = obj.get("delta").and_then(Value::as_object) else {
                    return Err(self.invalid_event_raw(raw_str));
                };
                self.on_message_delta(obj, delta, raw, raw_str)
            }
            "message_stop" => {
                self.saw_message_stop = true;
                self.on_message_stop()
            }
            "error" => Err(self.on_error(obj, raw_str)),
            _ => Ok(Vec::new()),
        }
    }

    fn on_content_block_stop(
        &mut self,
        index: Option<usize>,
        incomplete: bool,
    ) -> Result<Vec<StreamEvent>> {
        let Some(idx) = index else {
            return Ok(Vec::new());
        };
        let Some(block) = self.blocks.remove(&idx) else {
            return Ok(Vec::new());
        };
        if incomplete {
            return match block {
                OpenBlock::Compaction { .. } | OpenBlock::Tool(_) => Ok(Vec::new()),
                OpenBlock::Text { id } => Ok(vec![StreamEvent::TextEnd(TextEndEvent {
                    id,
                    text: None,
                    native: None,
                })]),
                OpenBlock::Reasoning { id, .. } => {
                    Ok(vec![StreamEvent::ReasoningEnd(ReasoningEndEvent {
                        id,
                        text: None,
                        native: None,
                    })])
                }
            };
        }
        match block {
            OpenBlock::Compaction { content } => Ok(vec![StreamEvent::Compaction(
                CompactionPart::summary(self.provider.clone(), None, content),
            )]),
            OpenBlock::Tool(tool) => {
                let (end, outcome) = self.finish_tool(tool)?;
                match outcome {
                    FinishedTool::Call(call) => {
                        let mut events = Vec::with_capacity(2);
                        if let Some(prior) = self.pending_tool_call.replace(call) {
                            events.push(StreamEvent::ToolCall(prior));
                        }
                        events.push(StreamEvent::ToolInputEnd(end));
                        Ok(events)
                    }
                    FinishedTool::Error(err_ev) => Ok(vec![
                        StreamEvent::ToolInputEnd(end),
                        StreamEvent::ToolInputError(err_ev),
                    ]),
                }
            }
            OpenBlock::Text { id } => Ok(vec![StreamEvent::TextEnd(TextEndEvent {
                id,
                text: None,
                native: None,
            })]),
            OpenBlock::Reasoning { id, signature } => {
                let native = signature.map(|sig| {
                    let mut m = Map::new();
                    m.insert("signature".into(), Value::String(sig.signature));
                    self.native_meta(m)
                });
                Ok(vec![StreamEvent::ReasoningEnd(ReasoningEndEvent {
                    id,
                    text: None,
                    native,
                })])
            }
        }
    }

    fn finish_tool(&self, tool: PendingTool) -> Result<(ToolInputEndEvent, FinishedTool)> {
        let end = ToolInputEndEvent {
            id: tool.id.clone(),
            name: tool.name.clone(),
            namespace: None,
            native: tool.native.clone(),
        };
        let raw_text = if tool.input.is_empty() {
            "{}"
        } else {
            tool.input.as_str()
        };
        let outcome = match serde_json::from_str::<Value>(raw_text) {
            Ok(input) => FinishedTool::Call(ToolCallEvent {
                id: tool.id,
                name: tool.name,
                namespace: None,
                input,
                provider_executed: tool.provider_executed.then_some(true),
                native: tool.native,
            }),
            Err(_) if tool.provider_executed => {
                return Err(self.invalid_event(
                    format!("Invalid JSON input for {ADAPTER} tool call {}", tool.name),
                    Some(tool.input),
                ));
            }
            Err(_) => FinishedTool::Error(ToolInputErrorEvent {
                id: tool.id,
                name: tool.name,
                namespace: None,
                raw: tool.input,
            }),
        };
        Ok((end, outcome))
    }

    fn apply_message_delta_stop(
        &mut self,
        stop_reason: Option<&str>,
        stop_sequence: Option<&str>,
        stop_details: Option<(Option<&str>, Option<&str>)>,
        raw_str: &str,
    ) -> Result<Vec<StreamEvent>> {
        let Some(stop_reason) = stop_reason else {
            return Ok(Vec::new());
        };
        if stop_reason == "schema_enforcement_failed" {
            self.pending_tool_call = None;
            return Err(AiError::new(
                AiErrorReason::Provider {
                    problem: ProviderProblem::IncompleteStream,
                    retry_after: None,
                },
                "Anthropic Messages stopped with schema_enforcement_failed",
            )
            .with_body(Some(raw_str.to_owned()))
            .with_http(Some(self.http_ctx.clone()))
            .with_code(Some("schema_enforcement_failed".to_owned())));
        }
        let native = match stop_sequence {
            Some(seq) => {
                let mut m = Map::new();
                m.insert("stopSequence".into(), Value::String(seq.to_owned()));
                Some(self.native_meta(m))
            }
            None => self
                .pending_finish
                .as_ref()
                .and_then(|pf| pf.native.clone()),
        };
        let detail = stop_details.and_then(|(cat, exp)| match (exp, cat) {
            (Some(e), Some(c)) => Some(format!("{e} ({c})")),
            (Some(e), None) => Some(e.to_owned()),
            (None, Some(c)) => Some(c.to_owned()),
            (None, None) => None,
        });
        let mut finish = FinishDetails::new(map_finish_reason(stop_reason)).with_raw(stop_reason);
        if let Some(d) = detail {
            finish = finish.with_detail(d);
        }
        let events = if allows_anthropic_tool_release(&finish) {
            self.take_pending_tool_call().into_iter().collect()
        } else {
            self.pending_tool_call = None;
            Vec::new()
        };
        self.pending_finish = Some(PendingFinish { finish, native });
        Ok(events)
    }

    fn on_message_delta(
        &mut self,
        obj: &Map<String, Value>,
        delta: &Map<String, Value>,
        raw: &Value,
        raw_str: &str,
    ) -> Result<Vec<StreamEvent>> {
        if let Some(usage_val) = obj.get("usage")
            && let Some(mapped) = map_usage(usage_val, &self.metadata_key, Some(raw))
        {
            self.usage = merge_usage(self.usage.take(), Some(mapped), &self.metadata_key);
        }
        let stop_details = delta
            .get("stop_details")
            .and_then(Value::as_object)
            .map(|d| {
                (
                    d.get("category")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty()),
                    d.get("explanation")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty()),
                )
            });
        self.apply_message_delta_stop(
            delta.get("stop_reason").and_then(Value::as_str),
            delta.get("stop_sequence").and_then(Value::as_str),
            stop_details,
            raw_str,
        )
    }

    fn on_message_stop(&mut self) -> Result<Vec<StreamEvent>> {
        if self
            .blocks
            .values()
            .any(|b| matches!(b, OpenBlock::Compaction { .. }))
        {
            return Err(
                self.invalid_event("Response ended with an incomplete compaction block", None)
            );
        }

        let (finish, native) = match self.pending_finish.take() {
            Some(pf) => (pf.finish, pf.native),
            None => (FinishDetails::new(FinishReason::Unknown), None),
        };
        let released_pending = if allows_anthropic_tool_release(&finish) {
            self.take_pending_tool_call()
        } else {
            self.pending_tool_call = None;
            None
        };

        let remaining = std::mem::take(&mut self.blocks);
        let mut reasoning_ends = Vec::new();
        let mut text_ends = Vec::new();

        for (_, block) in remaining {
            match block {
                OpenBlock::Reasoning { id, signature } => {
                    let native = signature.map(|sig| {
                        let mut m = Map::new();
                        m.insert("signature".into(), Value::String(sig.signature));
                        self.native_meta(m)
                    });
                    reasoning_ends.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                        id,
                        text: None,
                        native,
                    }));
                }
                OpenBlock::Text { id } => {
                    text_ends.push(StreamEvent::TextEnd(TextEndEvent {
                        id,
                        text: None,
                        native: None,
                    }));
                }
                OpenBlock::Tool(_) | OpenBlock::Compaction { .. } => {}
            }
        }

        let mut events = Vec::with_capacity(
            usize::from(released_pending.is_some()) + reasoning_ends.len() + text_ends.len() + 1,
        );
        if let Some(ev) = released_pending {
            events.push(ev);
        }
        events.extend(reasoning_ends);
        events.extend(text_ends);
        events.push(StreamEvent::Finish(FinishEvent {
            finish,
            usage: self.usage.take(),
            message: None,
            native,
        }));
        Ok(events)
    }

    fn on_error_parts(
        &self,
        err_type: Option<&str>,
        err_msg: Option<&str>,
        raw_str: &str,
    ) -> AiError {
        let message = match (err_type, err_msg) {
            (Some(t), Some(m)) => format!("{t}: {m}"),
            (None, Some(m)) => m.to_owned(),
            (Some(t), None) => t.to_owned(),
            (None, None) => "Anthropic Messages stream error".to_owned(),
        };
        classify_provider_failure(ProviderFailureInput {
            message,
            status: None,
            raw_body: Some(raw_str.to_owned()),
            data: None,
            http: None,
            retry_after_ms: None,
            rate_limit: None,
        })
    }

    fn on_error(&self, obj: &Map<String, Value>, raw_str: &str) -> AiError {
        let err_obj = obj.get("error").and_then(Value::as_object);
        let err_type = err_obj
            .and_then(|e| e.get("type"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let err_msg = err_obj
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        self.on_error_parts(err_type, err_msg, raw_str)
    }
}

fn is_valid_stream_block(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    if !obj.get("type").is_some_and(Value::is_string) {
        return false;
    }
    for key in [
        "id",
        "name",
        "text",
        "thinking",
        "signature",
        "data",
        "tool_use_id",
    ] {
        if let Some(v) = obj.get(key)
            && !v.is_string()
        {
            return false;
        }
    }
    true
}

fn is_valid_stream_delta(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    for key in ["type", "text", "thinking", "partial_json", "signature"] {
        if let Some(v) = obj.get(key)
            && !v.is_string()
        {
            return false;
        }
    }
    for key in ["content", "stop_reason", "stop_sequence"] {
        if let Some(v) = obj.get(key)
            && !v.is_null()
            && !v.is_string()
        {
            return false;
        }
    }
    if let Some(sd) = obj.get("stop_details")
        && !sd.is_null()
    {
        let Some(sd_obj) = sd.as_object() else {
            return false;
        };
        for key in ["category", "explanation"] {
            if let Some(v) = sd_obj.get(key)
                && !v.is_null()
                && !v.is_string()
            {
                return false;
            }
        }
    }
    true
}

fn map_finish_reason(reason: &str) -> FinishReason {
    match reason {
        "end_turn" | "stop_sequence" | "pause_turn" => FinishReason::Stop,
        "max_tokens" | "model_context_window_exceeded" => FinishReason::Length,
        "tool_use" => FinishReason::ToolCalls,
        "refusal" => FinishReason::ContentFilter,
        "schema_enforcement_failed" => FinishReason::Error,
        _ => FinishReason::Unknown,
    }
}

fn allows_anthropic_tool_release(finish: &FinishDetails) -> bool {
    can_finalize_tools(finish.reason) && finish.raw.as_deref() != Some("pause_turn")
}

fn sum_opt_slice(values: impl IntoIterator<Item = Option<u64>>) -> Option<u64> {
    let mut acc: Option<u64> = None;
    for n in values.into_iter().flatten() {
        acc = Some(acc.unwrap_or(0).saturating_add(n));
    }
    acc
}

fn map_usage(value: &Value, metadata_key: &str, frame: Option<&Value>) -> Option<Usage> {
    let obj = value.as_object()?;
    let iterations_arr = obj
        .get("iterations")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty());

    let items: Vec<&Map<String, Value>> = match iterations_arr {
        Some(arr) => arr.iter().filter_map(Value::as_object).collect(),
        None => vec![obj],
    };

    let non_cached = sum_opt_slice(
        items
            .iter()
            .map(|it| it.get("input_tokens").and_then(Value::as_u64)),
    );
    let cache_read = sum_opt_slice(
        items
            .iter()
            .map(|it| it.get("cache_read_input_tokens").and_then(Value::as_u64)),
    );
    let cache_write = sum_opt_slice(items.iter().map(|it| {
        it.get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
    }));
    let input_tokens = sum_opt_slice([non_cached, cache_read, cache_write]);
    let output_tokens = sum_opt_slice(
        items
            .iter()
            .map(|it| it.get("output_tokens").and_then(Value::as_u64)),
    );
    let reasoning_tokens = sum_opt_slice(items.iter().map(|it| {
        it.get("output_tokens_details")
            .and_then(Value::as_object)
            .and_then(|d| d.get("thinking_tokens"))
            .and_then(Value::as_u64)
    }))
    .or_else(|| {
        obj.get("output_tokens_details")
            .and_then(Value::as_object)
            .and_then(|d| d.get("thinking_tokens"))
            .and_then(Value::as_u64)
    });

    let context_tokens = iterations_arr
        .and_then(|arr| arr.last())
        .and_then(Value::as_object)
        .filter(|last| {
            matches!(
                last.get("type").and_then(Value::as_str),
                Some("message" | "fallback_message")
            )
        })
        .and_then(|last| {
            sum_opt_slice([
                last.get("input_tokens").and_then(Value::as_u64),
                last.get("cache_read_input_tokens").and_then(Value::as_u64),
                last.get("cache_creation_input_tokens")
                    .and_then(Value::as_u64),
            ])
        });

    let total_tokens = sum_tokens(input_tokens, output_tokens);
    let cost = match frame {
        Some(frame) => reported_billing(obj, &[value, frame]),
        None => reported_billing(obj, &[value]),
    };
    let web_searches = sum_opt_slice(items.iter().map(|it| {
        it.get("server_tool_use")
            .and_then(Value::as_object)
            .and_then(|s| s.get("web_search_requests"))
            .and_then(Value::as_u64)
    }))
    .or_else(|| {
        obj.get("server_tool_use")
            .and_then(Value::as_object)
            .and_then(|s| s.get("web_search_requests"))
            .and_then(Value::as_u64)
    });

    let mut native = NativeMetadata::new();
    native.insert(metadata_key.to_owned(), obj.clone());

    Some(Usage {
        context_tokens,
        input_tokens,
        output_tokens,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cache_read,
        cache_write_input_tokens: cache_write,
        reasoning_tokens,
        total_tokens,
        web_searches,
        cost,
        native: Some(native),
        ..Default::default()
    })
}

fn merge_usage(left: Option<Usage>, right: Option<Usage>, metadata_key: &str) -> Option<Usage> {
    let (l, r) = match (left, right) {
        (Some(l), Some(r)) => (l, r),
        (l, r) => return l.or(r),
    };
    let non_cached = r.non_cached_input_tokens.or(l.non_cached_input_tokens);
    let cache_read = r.cache_read_input_tokens.or(l.cache_read_input_tokens);
    let cache_write = r.cache_write_input_tokens.or(l.cache_write_input_tokens);
    let input_tokens = sum_opt_slice([non_cached, cache_read, cache_write]);
    let output_tokens = r.output_tokens.or(l.output_tokens);
    let reasoning_tokens = r.reasoning_tokens.or(l.reasoning_tokens);
    let total_tokens = sum_tokens(input_tokens, output_tokens);

    let mut merged_raw = l
        .native
        .as_ref()
        .and_then(|m| m.get(metadata_key))
        .cloned()
        .unwrap_or_default();
    if let Some(r_raw) = r.native.as_ref().and_then(|m| m.get(metadata_key)).cloned() {
        deep_merge_json(&mut merged_raw, r_raw);
    }
    let mut native = NativeMetadata::new();
    native.insert(metadata_key.to_owned(), merged_raw);

    Some(Usage {
        context_tokens: r.context_tokens.or(l.context_tokens),
        input_tokens,
        output_tokens,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cache_read,
        cache_write_input_tokens: cache_write,
        reasoning_tokens,
        total_tokens,
        web_searches: r.web_searches.or(l.web_searches),
        image: r.image.or(l.image),
        audio: r.audio.or(l.audio),
        video: r.video.or(l.video),
        cost: r.cost.or(l.cost),
        experimental: r.experimental.or(l.experimental),
        native: Some(native),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_versions_without_treating_dates_as_minor() {
        assert_eq!(
            claude_version("claude-opus-4-8-20260901"),
            Some(ClaudeVersion {
                family: "opus".into(),
                major: 4,
                minor: 8,
            })
        );
        assert_eq!(
            claude_version("anthropic.claude-sonnet-5-1:0"),
            Some(ClaudeVersion {
                family: "sonnet".into(),
                major: 5,
                minor: 1,
            })
        );
        assert_eq!(
            claude_version("us.anthropic.CLAUDE-OPUS-4.8@20260901"),
            Some(ClaudeVersion {
                family: "opus".into(),
                major: 4,
                minor: 8,
            })
        );
        assert_eq!(
            claude_version("claude-opus-4-20250514"),
            Some(ClaudeVersion {
                family: "opus".into(),
                major: 4,
                minor: 0,
            })
        );
        assert_eq!(
            claude_version("claude-opus-4-1m"),
            Some(ClaudeVersion {
                family: "opus".into(),
                major: 4,
                minor: 0,
            })
        );
        assert_eq!(
            claude_version("claude-opus-4-5x"),
            Some(ClaudeVersion {
                family: "opus".into(),
                major: 4,
                minor: 0,
            })
        );
        assert_eq!(claude_version("gpt-5"), None);
    }

    fn test_request() -> Request {
        let model = crate::provider::Provider::builder("anthropic")
            .base_url("https://api.anthropic.com/v1")
            .api(api())
            .build_builtin()
            .try_model("claude-sonnet-4-6")
            .unwrap();
        Request::prompt(model, "hi")
    }

    #[test]
    fn tool_file_to_media_treats_bare_base64_uri_as_inline() {
        let req = test_request();
        let img = tool_file_to_media(Some("AQID"), None, "image/png").unwrap();
        let img_block = lower_media(&MediaPart::new(img), &req, None).unwrap();
        assert_eq!(
            img_block["source"],
            json!({ "type": "base64", "media_type": "image/png", "data": "AQID" })
        );

        let vid = tool_file_to_media(Some("AQID"), None, "video/mp4").unwrap();
        let vid_block = lower_media(&MediaPart::new(vid), &req, None).unwrap();
        assert_eq!(
            vid_block["source"],
            json!({ "type": "base64", "media_type": "video/mp4", "data": "AQID" })
        );

        let url = tool_file_to_media(Some("https://example.com/a.png"), None, "image/png").unwrap();
        assert!(matches!(url.source, MediaSource::Url { .. }));
    }

    #[test]
    fn lower_media_lowercases_inline_image_media_type() {
        let req = test_request();
        let part = MediaPart::new(MediaAsset::from_base64("AQID", "image/PNG"));
        let block = lower_media(&part, &req, None).unwrap();
        assert_eq!(
            block["source"],
            json!({ "type": "base64", "media_type": "image/png", "data": "AQID" })
        );
    }

    #[test]
    fn lower_server_tool_result_falls_back_when_native_result_is_null() {
        let mut inner = Map::new();
        inner.insert("result".into(), Value::Null);
        let mut native = NativeMetadata::new();
        native.insert("anthropic".into(), inner);
        let part = ToolResultPart::new(
            "srvtoolu_1",
            "web_search",
            ToolResultValue::Json {
                value: json!([{ "type": "web_search_result", "url": "https://example.com" }]),
            },
        )
        .provider_executed(true)
        .native(native);
        let block = lower_server_tool_result(&part, "anthropic").unwrap();
        assert_eq!(
            block["content"],
            json!([{ "type": "web_search_result", "url": "https://example.com" }])
        );
    }

    #[test]
    fn lower_media_ignores_empty_filename_and_file_id() {
        let req = test_request();
        let mut inner = Map::new();
        inner.insert("file_id".into(), Value::String(String::new()));
        let mut native = NativeMetadata::new();
        native.insert("anthropic".into(), inner);

        let mut part = MediaPart::new(MediaAsset::from_base64("JVBERi0=", "application/pdf"));
        part.filename = Some(String::new());
        part.native = Some(native);
        let block = lower_media(&part, &req, None).unwrap();
        assert_eq!(block.get("title"), None);
        assert_eq!(
            block["source"],
            json!({ "type": "base64", "media_type": "application/pdf", "data": "JVBERi0=" })
        );

        let mut titled = Map::new();
        titled.insert("title".into(), Value::String(String::new()));
        let mut titled_native = NativeMetadata::new();
        titled_native.insert("anthropic".into(), titled);
        part.native = Some(titled_native);
        let block = lower_media(&part, &req, None).unwrap();
        assert_eq!(block.get("title"), Some(&json!("")));
    }
}
