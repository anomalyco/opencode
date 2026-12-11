//! AWS Bedrock Converse wire protocol (`POST /model/{modelId}/converse-stream`, AWS binary event-stream).
//!
//! Port of `packages/ai/src/protocols/bedrock-converse.ts`, `bedrock-cache.ts`, `bedrock-media.ts`,
//! `claude-model.ts`, and `mistral-tool-id.ts`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::classify::{ProviderFailureInput, classify_provider_failure, reported_code};
use crate::error::{AiError, AiErrorReason, HttpContext, ProviderProblem, Result};
use crate::protocols::anthropic_messages::{
    THINKING_BINDING_BETA, claude_version, supports_thinking_block_binding,
};
use crate::protocols::prepare::{fit_thinking_budget, wrap_system_update};
use crate::protocols::shared::{
    flatten_tools, json_number_f64, sanitize_tool_name, sum_tokens, tool_call_from_json_text,
    total_tokens,
};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::media::MediaAsset;
use crate::schema::messages::{
    AssistantContentPart, MediaPart, Message, ReasoningPart, SystemPart, ToolCallPart,
    ToolResultPart, UserContentPart,
};
use crate::schema::options::{
    CacheHint, CacheTarget, ExplicitCacheCapability, NativeMetadata, NativeOptions, ReasoningEffort,
};
use crate::schema::request::Request;
use crate::schema::tools::{ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultValue};
use crate::transport::ExecutedResponse;
use crate::transport::aws_eventstream::AwsEventStream;

const ADAPTER: &str = "bedrock-converse";
const MIN_THINKING_BUDGET: u64 = 1_024;
const BEDROCK_BREAKPOINT_CAP: usize = 4;

const NATIVE_KEYS: &[&str] = &[
    "thinking",
    "effort",
    "serviceTier",
    "outputFormat",
    "guardrail",
    "requestMetadata",
];

const LEGACY_CLAUDE: &[&str] = &[
    "anthropic.claude-instant",
    "anthropic.claude-v1",
    "anthropic.claude-v2",
    "anthropic.claude-3-",
];

const CLAUDE_5M: &[&str] = &[
    "anthropic.claude-3-5-sonnet-20241022-v2:0",
    "anthropic.claude-3-5-haiku-20241022-v1:0",
    "anthropic.claude-3-7-sonnet-20250219-v1:0",
    "anthropic.claude-sonnet-4-20250514-v1:0",
    "anthropic.claude-opus-4-20250514-v1:0",
    "anthropic.claude-opus-4-1-20250805-v1:0",
];

static NOVA_2_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bamazon\.nova-2-").expect("valid nova 2 regex"));

static MISTRAL_VALID_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9]{9}$").expect("valid mistral id regex"));

// =============================================================================
// Typed Provider Options (unknown keys pass through to additionalModelRequestFields)
// =============================================================================

/// Claude thinking configuration for Bedrock Converse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum BedrockThinking {
    Enabled {
        #[serde(rename = "budgetTokens")]
        budget_tokens: u64,
    },
    Adaptive {
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<String>,
    },
    Disabled,
}

impl BedrockThinking {
    pub fn enabled(budget_tokens: u64) -> Self {
        Self::Enabled { budget_tokens }
    }

    pub fn adaptive() -> Self {
        Self::Adaptive { display: None }
    }

    pub fn adaptive_display(display: impl Into<String>) -> Self {
        Self::Adaptive {
            display: Some(display.into()),
        }
    }

    pub fn disabled() -> Self {
        Self::Disabled
    }
}

/// JSON schema structured output constraint for Bedrock Converse (`outputConfig.textFormat`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BedrockOutputFormat {
    #[serde(rename = "type")]
    pub format_type: String,
    pub schema: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl BedrockOutputFormat {
    pub fn json_schema(schema: Map<String, Value>) -> Self {
        Self {
            format_type: "json_schema".into(),
            schema,
            name: None,
            description: None,
        }
    }

    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// Guardrail configuration for Bedrock Converse (`guardrailConfig`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BedrockGuardrail {
    pub identifier: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
    #[serde(
        rename = "streamProcessingMode",
        skip_serializing_if = "Option::is_none"
    )]
    pub stream_processing_mode: Option<String>,
}

impl BedrockGuardrail {
    pub fn new(identifier: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            identifier: identifier.into(),
            version: version.into(),
            trace: None,
            stream_processing_mode: None,
        }
    }

    pub fn trace(mut self, trace: impl Into<String>) -> Self {
        self.trace = Some(trace.into());
        self
    }

    pub fn stream_processing_mode(mut self, mode: impl Into<String>) -> Self {
        self.stream_processing_mode = Some(mode.into());
        self
    }
}

/// Typed Bedrock Converse native request options. Unknown keys in `extra` pass through
/// into `additionalModelRequestFields`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BedrockConverseOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<BedrockThinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    #[serde(rename = "serviceTier", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    #[serde(rename = "outputFormat", skip_serializing_if = "Option::is_none")]
    pub output_format: Option<BedrockOutputFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guardrail: Option<BedrockGuardrail>,
    #[serde(rename = "requestMetadata", skip_serializing_if = "Option::is_none")]
    pub request_metadata: Option<BTreeMap<String, String>>,
    /// Unknown provider-native options pass through unchanged into `additionalModelRequestFields`.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl BedrockConverseOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn thinking(mut self, thinking: BedrockThinking) -> Self {
        self.thinking = Some(thinking);
        self
    }

    pub fn effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.effort = Some(effort.into());
        self
    }

    pub fn service_tier(mut self, tier: impl Into<String>) -> Self {
        self.service_tier = Some(tier.into());
        self
    }

    pub fn output_format(mut self, format: BedrockOutputFormat) -> Self {
        self.output_format = Some(format);
        self
    }

    pub fn guardrail(mut self, guardrail: BedrockGuardrail) -> Self {
        self.guardrail = Some(guardrail);
        self
    }

    pub fn request_metadata(mut self, metadata: BTreeMap<String, String>) -> Self {
        self.request_metadata = Some(metadata);
        self
    }

    pub fn extra(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.extra.insert(key.into(), value.into());
        self
    }
}

impl From<BedrockConverseOptions> for NativeOptions {
    fn from(options: BedrockConverseOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

// =============================================================================
// Protocol & API Handle
// =============================================================================

/// AWS Bedrock Converse protocol implementation.
pub struct BedrockConverseProtocol;

/// Construct the canonical `converse` [`Api`] handle.
pub fn api() -> Api {
    Api::language("converse", Arc::new(BedrockConverseProtocol)).with(|o| {
        o.capabilities.explicit_cache = Some(ExplicitCacheCapability::All);
    })
}

impl LanguageProtocol for BedrockConverseProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        "/converse-stream"
    }

    fn request_path(&self, request: &Request, body: &Map<String, Value>) -> String {
        let model_id = body
            .get("modelId")
            .and_then(Value::as_str)
            .unwrap_or_else(|| request.model.id());
        format!("/model/{}/converse-stream", encode_uri_component(model_id))
    }

    fn native_keys(&self) -> &'static [&'static str] {
        NATIVE_KEYS
    }

    fn native_field(&self) -> Option<&'static str> {
        Some("additionalModelRequestFields")
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        encode_converse_request(request)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        let include_raw = request.include_raw;
        let http = HttpContext {
            url: response.url.clone(),
            status: response.status,
            headers: response.headers.clone(),
        };
        let state = ParserState::new(request.model.metadata_key().to_owned(), http.clone());
        let event_stream = AwsEventStream::new(response.body, ADAPTER, Some(http));

        let stream = futures_util::stream::unfold(
            (
                event_stream,
                state,
                VecDeque::<StreamEvent>::new(),
                false,
                include_raw,
            ),
            |(mut frames, mut state, mut pending, mut finished, include_raw)| async move {
                loop {
                    if let Some(ev) = pending.pop_front() {
                        return Some((Ok(ev), (frames, state, pending, finished, include_raw)));
                    }
                    if finished {
                        return None;
                    }
                    match frames.next().await {
                        Some(Ok(frame)) => {
                            if include_raw {
                                pending.push_back(StreamEvent::Raw(RawEvent {
                                    data: frame.event.clone(),
                                }));
                            }
                            match state.step(&frame.event, &frame.raw_body) {
                                Ok(events) => pending.extend(events),
                                Err(err) => {
                                    finished = true;
                                    return Some((
                                        Err(err),
                                        (frames, state, pending, finished, include_raw),
                                    ));
                                }
                            }
                        }
                        Some(Err(err)) => {
                            finished = true;
                            return Some((
                                Err(err),
                                (frames, state, pending, finished, include_raw),
                            ));
                        }
                        None => {
                            finished = true;
                            match state.finalize() {
                                Ok(events) => pending.extend(events),
                                Err(err) => {
                                    return Some((
                                        Err(err),
                                        (frames, state, pending, finished, include_raw),
                                    ));
                                }
                            }
                        }
                    }
                }
            },
        );
        EventStream::new(stream)
    }
}

/// Match JavaScript `encodeURIComponent` for path segments (e.g. `:` -> `%3A`).
pub fn encode_uri_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

// =============================================================================
// Claude Version & Thinking Binding
// =============================================================================

fn supports_adaptive_thinking(model_id: &str) -> bool {
    claude_version(model_id).is_some_and(|v| v.major > 4 || (v.major == 4 && v.minor >= 6))
}

fn is_nova2(model_id: &str) -> bool {
    NOVA_2_RE.is_match(model_id)
}

fn http_body_is_high_reasoning_effort(http_body: Option<&Map<String, Value>>) -> bool {
    http_body
        .and_then(|b| b.get("additionalModelRequestFields"))
        .and_then(Value::as_object)
        .and_then(|f| f.get("reasoningConfig"))
        .and_then(Value::as_object)
        .and_then(|r| r.get("maxReasoningEffort"))
        .and_then(Value::as_str)
        == Some("high")
}

fn http_body_disables_thinking(http_body: Option<&Map<String, Value>>) -> bool {
    matches!(
        http_body
            .and_then(|b| b.get("additionalModelRequestFields"))
            .and_then(Value::as_object)
            .and_then(|f| f.get("thinking"))
            .and_then(Value::as_object)
            .and_then(|t| t.get("type"))
            .and_then(Value::as_str),
        Some("disabled" | "between_tools")
    )
}

fn effort_fields(model_id: &str, effort: &str) -> (String, Value) {
    if model_id.contains("anthropic") {
        return ("output_config".into(), json!({ "effort": effort }));
    }
    if model_id.contains("openai.gpt-oss") {
        return ("reasoning_effort".into(), Value::String(effort.to_owned()));
    }
    if model_id.contains("openai.") || model_id.contains("xai.") {
        return ("reasoning".into(), json!({ "effort": effort }));
    }
    (
        "reasoningConfig".into(),
        json!({ "type": "enabled", "maxReasoningEffort": effort }),
    )
}

// =============================================================================
// Bedrock Cache Breakpoints
// =============================================================================

struct BedrockBreakpoints {
    remaining: usize,
    supported: bool,
    ttl1h: bool,
}

impl BedrockBreakpoints {
    fn for_request(request: &Request) -> Self {
        let model_id = request.model.id();
        let short = CLAUDE_5M.iter().any(|id| model_id.contains(id));
        let caps = request.model.capabilities();
        let declared_tools = matches!(
            &caps.explicit_cache,
            Some(ExplicitCacheCapability::Configured { targets: Some(targets), .. })
                if targets.contains(&CacheTarget::Tools)
        );
        let supported = if caps.explicit_cache.is_none() {
            false
        } else {
            declared_tools
                || (model_id.contains("anthropic.claude-")
                    && (short || !LEGACY_CLAUDE.iter().any(|id| model_id.contains(id))))
        };
        Self {
            remaining: BEDROCK_BREAKPOINT_CAP,
            supported,
            ttl1h: !short,
        }
    }

    fn block(&mut self, cache: Option<&CacheHint>) -> Option<Value> {
        let hint = cache?;
        if !self.supported || self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let ttl = match hint.ttl.as_deref() {
            Some("1h") if !self.ttl1h => None,
            other => other,
        };
        let mut cp = Map::new();
        cp.insert("type".into(), Value::String("default".into()));
        if let Some(ttl) = ttl {
            cp.insert("ttl".into(), Value::String(ttl.to_owned()));
        }
        Some(json!({ "cachePoint": cp }))
    }
}

// =============================================================================
// Mistral Tool Call ID Normalization
// =============================================================================

struct MistralIdNormalizer {
    used: HashSet<String>,
    normalized: HashMap<String, String>,
}

impl MistralIdNormalizer {
    fn new(messages: &[Message]) -> Self {
        let mut used = HashSet::new();
        for msg in messages {
            match msg {
                Message::Assistant(a) => {
                    for p in &a.content {
                        match p {
                            AssistantContentPart::ToolCall(tc)
                                if MISTRAL_VALID_ID_RE.is_match(&tc.id) =>
                            {
                                used.insert(tc.id.clone());
                            }
                            AssistantContentPart::ToolResult(tr)
                                if MISTRAL_VALID_ID_RE.is_match(&tr.id) =>
                            {
                                used.insert(tr.id.clone());
                            }
                            _ => {}
                        }
                    }
                }
                Message::Tool(t) => {
                    for tr in &t.content {
                        if MISTRAL_VALID_ID_RE.is_match(&tr.id) {
                            used.insert(tr.id.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        Self {
            used,
            normalized: HashMap::new(),
        }
    }

    fn normalize(&mut self, id: &str) -> String {
        if MISTRAL_VALID_ID_RE.is_match(id) {
            return id.to_owned();
        }
        if let Some(existing) = self.normalized.get(id) {
            return existing.clone();
        }
        let mut attempt = 0u64;
        let mut candidate = mistral_hash(id);
        while self.used.contains(&candidate) {
            attempt += 1;
            candidate = mistral_hash(&format!("{id}:{attempt}"));
        }
        self.used.insert(candidate.clone());
        self.normalized.insert(id.to_owned(), candidate.clone());
        candidate
    }
}

fn mistral_hash(value: &str) -> String {
    fn fnv1a_base36(value: &str, seed: u32) -> String {
        let mut result = seed;
        for unit in value.encode_utf16() {
            result = (result ^ u32::from(unit)).wrapping_mul(16_777_619);
        }
        let encoded = to_base36(result);
        if encoded.len() >= 7 {
            encoded
        } else {
            format!("{}{encoded}", "0".repeat(7 - encoded.len()))
        }
    }
    let combined = format!(
        "{}{}",
        fnv1a_base36(value, 2_166_136_261),
        fnv1a_base36(value, 2_246_822_519)
    );
    combined[combined.len() - 9..].to_owned()
}

fn to_base36(mut n: u32) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_owned();
    }
    let mut chars = Vec::new();
    while n > 0 {
        chars.push(DIGITS[(n % 36) as usize] as char);
        n /= 36;
    }
    chars.into_iter().rev().collect()
}

// =============================================================================
// Bedrock Media Lowering
// =============================================================================

fn image_format(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpeg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

fn document_format(mime: &str) -> Option<&'static str> {
    match mime {
        "application/pdf" => Some("pdf"),
        "text/csv" => Some("csv"),
        "application/msword" => Some("doc"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some("docx"),
        "application/vnd.ms-excel" => Some("xls"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some("xlsx"),
        "text/html" => Some("html"),
        "text/plain" => Some("txt"),
        "text/markdown" => Some("md"),
        _ => None,
    }
}

fn sanitize_document_name(filename: Option<&str>, used_names: &mut HashSet<String>) -> String {
    let raw = filename.unwrap_or("");
    let stem = match raw.rfind('.') {
        Some(dot) => &raw[..dot],
        None => raw,
    };
    let replaced: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '(' | ')' | '[' | ']' | '-') {
                c
            } else {
                ' '
            }
        })
        .collect();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let truncated: String = collapsed.chars().take(200).collect();
    let base = truncated.trim();
    let base = if base.is_empty() { "document" } else { base };

    let mut name = base.to_owned();
    let mut index = 2usize;
    while used_names.contains(&name) {
        let suffix = format!(" {index}");
        let max_base = 200usize.saturating_sub(suffix.len());
        let prefix: String = base.chars().take(max_base).collect();
        name = format!("{}{suffix}", prefix.trim_end());
        index += 1;
    }
    used_names.insert(name.clone());
    name
}

fn inline_validated_base64(asset: &MediaAsset) -> Result<String> {
    let raw_b64 = asset.inline_base64().ok_or_else(|| {
        AiError::invalid_request(
            "Bedrock Converse requires inline media (bytes or base64); remote or ref sources must be materialized first",
        )
    })?;
    let bytes = STANDARD.decode(raw_b64.trim()).map_err(|err| {
        AiError::invalid_request(format!(
            "Bedrock Converse media data must be valid base64: {err}"
        ))
    })?;
    Ok(STANDARD.encode(bytes))
}

fn lower_media_blocks(
    part: &MediaPart,
    document_names: &mut HashSet<String>,
) -> Result<Vec<Value>> {
    let mime = part.media.media_type.to_ascii_lowercase();
    if let Some(fmt) = image_format(&mime) {
        let b64 = inline_validated_base64(&part.media)?;
        return Ok(vec![json!({
            "image": {
                "format": fmt,
                "source": { "bytes": b64 }
            }
        })]);
    }
    if mime.starts_with("image/") {
        return Err(AiError::invalid_request(format!(
            "Bedrock Converse does not support image media type {}",
            part.media.media_type
        )));
    }
    if let Some(fmt) = document_format(&mime) {
        let name = sanitize_document_name(part.filename.as_deref(), document_names);
        let b64 = inline_validated_base64(&part.media)?;
        let doc_block = json!({
            "document": {
                "format": fmt,
                "name": name,
                "source": { "bytes": b64 }
            }
        });
        if let Some(orig) = part.filename.as_deref()
            && orig != name
        {
            let orig_json = serde_json::to_string(orig).unwrap_or_else(|_| format!("\"{orig}\""));
            let name_json = serde_json::to_string(&name).unwrap_or_else(|_| format!("\"{name}\""));
            return Ok(vec![
                json!({
                    "text": format!("Attached file {orig_json} has document label {name_json}.")
                }),
                doc_block,
            ]);
        }
        return Ok(vec![doc_block]);
    }
    Err(AiError::invalid_request(format!(
        "Bedrock Converse does not support media type {}",
        part.media.media_type
    )))
}

// =============================================================================
// Request Lowering
// =============================================================================

fn encode_converse_request(request: &Request) -> Result<Map<String, Value>> {
    let definitions = flatten_tools(&request.tools);
    let declared_tools: HashSet<String> = definitions.iter().map(|t| t.name.clone()).collect();

    // Parse typed options from request.native
    let options: BedrockConverseOptions = if request.native.is_empty() {
        BedrockConverseOptions::default()
    } else {
        serde_json::from_value(Value::Object(request.native.clone())).map_err(|err| {
            AiError::invalid_request(format!("Invalid Bedrock Converse native options: {err}"))
        })?
    };

    let merged_http = request.model.http().merge(&request.http);
    let http_body = merged_http.body.as_ref();

    let effort_str = options.effort.as_ref().map(ReasoningEffort::as_str);
    let max_tokens = if is_nova2(request.model.id())
        && (effort_str == Some("high") || http_body_is_high_reasoning_effort(http_body))
    {
        None
    } else {
        request.max_tokens
    };

    // Build thinking configuration
    let raw_thinking: Option<Map<String, Value>> = match &options.thinking {
        Some(BedrockThinking::Enabled { budget_tokens }) => {
            let mut m = Map::new();
            m.insert("type".into(), Value::String("enabled".into()));
            m.insert(
                "budget_tokens".into(),
                Value::Number(
                    fit_thinking_budget(*budget_tokens, max_tokens, MIN_THINKING_BUDGET).into(),
                ),
            );
            Some(m)
        }
        Some(BedrockThinking::Adaptive { display }) => {
            let mut m = Map::new();
            m.insert("type".into(), Value::String("adaptive".into()));
            if let Some(d) = display {
                m.insert("display".into(), Value::String(d.clone()));
            }
            Some(m)
        }
        Some(BedrockThinking::Disabled) => {
            let mut m = Map::new();
            m.insert("type".into(), Value::String("disabled".into()));
            Some(m)
        }
        None => {
            if effort_str.is_some() && supports_adaptive_thinking(request.model.id()) {
                let mut m = Map::new();
                m.insert("type".into(), Value::String("adaptive".into()));
                Some(m)
            } else {
                None
            }
        }
    };

    // Apply Claude 5.1+ thinking block binding default unless disabled
    let thinking = if raw_thinking
        .as_ref()
        .and_then(|t| t.get("type"))
        .and_then(Value::as_str)
        == Some("disabled")
        || http_body_disables_thinking(http_body)
        || !supports_thinking_block_binding(request)
    {
        raw_thinking
    } else {
        let mut m = raw_thinking.unwrap_or_else(|| {
            let mut adaptive = Map::new();
            adaptive.insert("type".into(), Value::String("adaptive".into()));
            adaptive
        });
        m.insert(
            "block_binding".into(),
            json!({ "prefix_mismatch_behavior": "drop_block" }),
        );
        Some(m)
    };

    let mut additional = Map::new();
    if let Some(top_k) = request.top_k {
        additional.insert("top_k".into(), Value::Number(top_k.into()));
    }
    let has_block_binding = thinking
        .as_ref()
        .is_some_and(|t| t.contains_key("block_binding"));
    if let Some(t) = thinking {
        additional.insert("thinking".into(), Value::Object(t));
    }
    if let Some(effort) = effort_str {
        let (k, v) = effort_fields(request.model.id(), effort);
        additional.insert(k, v);
    }
    if has_block_binding {
        additional.insert(
            "anthropic_beta".into(),
            Value::Array(vec![Value::String(THINKING_BINDING_BETA.to_owned())]),
        );
    }

    // Spend 4-breakpoint budget in tools -> system -> messages order.
    let mut breakpoints = BedrockBreakpoints::for_request(request);

    let tool_config = if definitions.is_empty() {
        None
    } else {
        let mut tools = Vec::new();
        for tool in &definitions {
            tools.push(lower_tool_spec(tool));
            if let Some(cp) = breakpoints.block(tool.cache.as_ref()) {
                tools.push(cp);
            }
        }
        let mut cfg = Map::new();
        cfg.insert("tools".into(), Value::Array(tools));
        if let Some(choice) = request.tool_choice.as_ref().and_then(lower_tool_choice) {
            cfg.insert("toolChoice".into(), choice);
        }
        Some(Value::Object(cfg))
    };

    let system = lower_system(&mut breakpoints, &request.system);
    let messages = lower_messages(
        request,
        &request.messages,
        &declared_tools,
        &mut breakpoints,
    )?;

    let inference_config = build_inference_config(request, max_tokens);

    let mut body = Map::new();
    body.insert(
        "modelId".into(),
        Value::String(request.model.id().to_owned()),
    );
    body.insert("messages".into(), Value::Array(messages));
    if let Some(sys) = system {
        body.insert("system".into(), Value::Array(sys));
    }
    if let Some(cfg) = inference_config {
        body.insert("inferenceConfig".into(), Value::Object(cfg));
    }
    if let Some(tc) = tool_config {
        body.insert("toolConfig".into(), tc);
    }
    if !additional.is_empty() {
        body.insert(
            "additionalModelRequestFields".into(),
            Value::Object(additional),
        );
    }
    if let Some(tier) = options.service_tier {
        body.insert("serviceTier".into(), json!({ "type": tier }));
    }
    if let Some(g) = options.guardrail {
        let mut gc = Map::new();
        gc.insert("guardrailIdentifier".into(), Value::String(g.identifier));
        gc.insert("guardrailVersion".into(), Value::String(g.version));
        if let Some(trace) = g.trace {
            gc.insert("trace".into(), Value::String(trace));
        }
        if let Some(mode) = g.stream_processing_mode {
            gc.insert("streamProcessingMode".into(), Value::String(mode));
        }
        body.insert("guardrailConfig".into(), Value::Object(gc));
    }
    if let Some(fmt) = options.output_format {
        let schema_str = serde_json::to_string(&Value::Object(fmt.schema)).map_err(|err| {
            AiError::invalid_request(format!(
                "Failed to serialize Bedrock outputFormat schema: {err}"
            ))
        })?;
        let mut js = Map::new();
        js.insert("schema".into(), Value::String(schema_str));
        if let Some(name) = fmt.name {
            js.insert("name".into(), Value::String(name));
        }
        if let Some(desc) = fmt.description {
            js.insert("description".into(), Value::String(desc));
        }
        body.insert(
            "outputConfig".into(),
            json!({
                "textFormat": {
                    "type": fmt.format_type,
                    "structure": {
                        "jsonSchema": Value::Object(js)
                    }
                }
            }),
        );
    }
    if let Some(meta) = options.request_metadata {
        let map: Map<String, Value> = meta
            .into_iter()
            .map(|(k, v)| (k, Value::String(v)))
            .collect();
        body.insert("requestMetadata".into(), Value::Object(map));
    }

    Ok(body)
}

fn build_inference_config(
    request: &Request,
    max_tokens: Option<u64>,
) -> Option<Map<String, Value>> {
    let mut cfg = Map::new();
    if let Some(mt) = max_tokens {
        cfg.insert("maxTokens".into(), Value::Number(mt.into()));
    }
    if let Some(temp) = request.temperature.and_then(json_number_f64) {
        cfg.insert("temperature".into(), temp);
    }
    if let Some(top_p) = request.top_p.and_then(json_number_f64) {
        cfg.insert("topP".into(), top_p);
    }
    if let Some(stop) = &request.stop
        && !stop.is_empty()
    {
        cfg.insert(
            "stopSequences".into(),
            Value::Array(stop.iter().cloned().map(Value::String).collect()),
        );
    }
    (!cfg.is_empty()).then_some(cfg)
}

fn lower_tool_spec(tool: &ToolDefinition) -> Value {
    let mut spec = Map::new();
    spec.insert("name".into(), Value::String(tool.name.clone()));
    if !tool.description.trim().is_empty() {
        spec.insert(
            "description".into(),
            Value::String(tool.description.clone()),
        );
    }
    spec.insert(
        "inputSchema".into(),
        json!({ "json": Value::Object(tool.input_schema.clone()) }),
    );
    json!({ "toolSpec": Value::Object(spec) })
}

fn lower_tool_choice(choice: &ToolChoice) -> Option<Value> {
    match choice {
        ToolChoice::Auto { .. } => Some(json!({ "auto": {} })),
        ToolChoice::None => None,
        ToolChoice::Required { .. } => Some(json!({ "any": {} })),
        ToolChoice::Tool { name, .. } => Some(json!({ "tool": { "name": name } })),
    }
}

fn lower_system(breakpoints: &mut BedrockBreakpoints, system: &[SystemPart]) -> Option<Vec<Value>> {
    let mut blocks = Vec::new();
    for part in system {
        if part.text.is_empty() {
            continue;
        }
        blocks.push(json!({ "text": part.text }));
        if let Some(cp) = breakpoints.block(part.cache.as_ref()) {
            blocks.push(cp);
        }
    }
    (!blocks.is_empty()).then_some(blocks)
}

fn remove_empty_tool_input_keys(input: &Value) -> Value {
    match input {
        Value::Array(items) => {
            Value::Array(items.iter().map(remove_empty_tool_input_keys).collect())
        }
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if !k.is_empty() {
                    out.insert(k.clone(), remove_empty_tool_input_keys(v));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn lower_tool_call(
    call: &ToolCallPart,
    declared: &HashSet<String>,
    mistral: &mut Option<MistralIdNormalizer>,
) -> Value {
    let tool_use_id = match mistral {
        Some(norm) => norm.normalize(&call.id),
        None => call.id.clone(),
    };
    let clean_name = sanitize_tool_name(&call.name, call.namespace.as_deref(), declared);
    let truncated_name: String = clean_name.chars().take(64).collect();
    json!({
        "toolUse": {
            "toolUseId": tool_use_id,
            "name": truncated_name,
            "input": remove_empty_tool_input_keys(&call.input),
        }
    })
}

fn tool_result_text_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn lower_tool_result(
    part: &ToolResultPart,
    document_names: &mut HashSet<String>,
    mistral: &mut Option<MistralIdNormalizer>,
) -> Result<(String, Vec<Value>, &'static str)> {
    let tool_use_id = match mistral {
        Some(norm) => norm.normalize(&part.id),
        None => part.id.clone(),
    };
    let status = match part.result {
        ToolResultValue::Error { .. } => "error",
        _ => "success",
    };
    let content = match &part.result {
        ToolResultValue::Text { value } | ToolResultValue::Error { value } => {
            vec![json!({ "text": tool_result_text_string(value) })]
        }
        ToolResultValue::Json { value } => vec![json!({ "json": value })],
        ToolResultValue::Content { value } => {
            let mut items = Vec::new();
            for item in value {
                match item {
                    ToolResultContentPart::Text { text } => items.push(json!({ "text": text })),
                    ToolResultContentPart::File {
                        uri,
                        data,
                        mime,
                        filename,
                    } => {
                        let asset = if let Some(u) = uri {
                            MediaAsset::from_data_url(u)
                                .unwrap_or_else(|| MediaAsset::url(u.clone(), mime.clone()))
                        } else if let Some(d) = data {
                            MediaAsset::base64(d.clone(), mime.clone())
                        } else {
                            return Err(AiError::invalid_request(
                                "Bedrock Converse tool-result file must provide data or uri",
                            ));
                        };
                        let media_part = MediaPart {
                            media: asset,
                            filename: filename.clone(),
                            cache: None,
                            native: None,
                        };
                        items.extend(lower_media_blocks(&media_part, document_names)?);
                    }
                }
            }
            items
        }
    };
    Ok((tool_use_id, content, status))
}

fn reasoning_signature(part: &ReasoningPart, metadata_key: &str) -> Option<String> {
    if let Some(encrypted) = &part.encrypted {
        return Some(encrypted.clone());
    }
    let meta = part.native.as_ref()?.get(metadata_key)?;
    meta.get("signature")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn reasoning_redacted_data(part: &ReasoningPart, metadata_key: &str) -> Option<String> {
    let meta = part.native.as_ref()?.get(metadata_key)?;
    meta.get("redactedData")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn keep_tool_images_inline(model_id: &str) -> bool {
    model_id.contains("anthropic.claude-") || model_id.contains("amazon.nova-")
}

fn push_user_blocks(messages: &mut Vec<Value>, blocks: Vec<Value>) {
    if let Some(last) = messages.last_mut().and_then(Value::as_object_mut)
        && last.get("role").and_then(Value::as_str) == Some("user")
        && let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut)
    {
        arr.extend(blocks);
        return;
    }
    messages.push(json!({ "role": "user", "content": blocks }));
}

fn lower_messages(
    request: &Request,
    normalized: &[Message],
    declared_tools: &HashSet<String>,
    breakpoints: &mut BedrockBreakpoints,
) -> Result<Vec<Value>> {
    let mut messages: Vec<Value> = Vec::new();
    let mut document_names: HashSet<String> = HashSet::new();
    let mut mistral = request
        .model
        .id()
        .contains("mistral.")
        .then(|| MistralIdNormalizer::new(normalized));
    let metadata_key = request.model.metadata_key();
    let hoist_images = !keep_tool_images_inline(request.model.id());
    let mut pending_images: Vec<Value> = Vec::new();

    let flush_images = |messages: &mut Vec<Value>, pending: &mut Vec<Value>| {
        if pending.is_empty() {
            return;
        }
        if let Some(last) = messages.last_mut().and_then(Value::as_object_mut)
            && last.get("role").and_then(Value::as_str) == Some("user")
            && let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut)
        {
            arr.append(pending);
        }
        pending.clear();
    };

    for message in normalized {
        if !matches!(message, Message::Tool(_)) {
            flush_images(&mut messages, &mut pending_images);
        }

        match message {
            Message::System(sys) => {
                let text = wrap_system_update(&sys.content);
                let cache = sys.content.last().and_then(|p| p.cache.as_ref());
                let mut content = vec![json!({ "text": text })];
                if let Some(cp) = breakpoints.block(cache) {
                    content.push(cp);
                }
                push_user_blocks(&mut messages, content);
            }
            Message::User(user) => {
                let mut content = Vec::new();
                for part in &user.content {
                    match part {
                        UserContentPart::Text(t) => {
                            content.push(json!({ "text": t.text }));
                            if let Some(cp) = breakpoints.block(t.cache.as_ref()) {
                                content.push(cp);
                            }
                        }
                        UserContentPart::Media(m) => {
                            content.extend(lower_media_blocks(m, &mut document_names)?);
                        }
                    }
                }
                push_user_blocks(&mut messages, content);
            }
            Message::Assistant(assistant) => {
                let mut content = Vec::new();
                for part in &assistant.content {
                    match part {
                        AssistantContentPart::Text(t) => {
                            content.push(json!({ "text": t.text }));
                            if let Some(cp) = breakpoints.block(t.cache.as_ref()) {
                                content.push(cp);
                            }
                        }
                        AssistantContentPart::Reasoning(r) => {
                            let sig = reasoning_signature(r, metadata_key);
                            let redacted = reasoning_redacted_data(r, metadata_key);
                            if sig.is_none()
                                && let Some(redacted_data) = redacted
                            {
                                content.push(json!({
                                    "reasoningContent": { "redactedContent": redacted_data }
                                }));
                                continue;
                            }
                            if let Some(signature) = sig
                                && !signature.trim().is_empty()
                            {
                                content.push(json!({
                                    "reasoningContent": {
                                        "reasoningText": {
                                            "text": r.text,
                                            "signature": signature,
                                        }
                                    }
                                }));
                            }
                        }
                        AssistantContentPart::ToolCall(tc) => {
                            content.push(lower_tool_call(tc, declared_tools, &mut mistral));
                        }
                        _ => {
                            return Err(AiError::unsupported(
                                "assistant_content",
                                "Bedrock Converse assistant messages support only text, reasoning, and tool-call parts",
                            ));
                        }
                    }
                }
                if !content.is_empty() {
                    messages.push(json!({ "role": "assistant", "content": content }));
                }
            }
            Message::Tool(tool_msg) => {
                let mut content = Vec::new();
                for part in &tool_msg.content {
                    let (tool_use_id, items, status) =
                        lower_tool_result(part, &mut document_names, &mut mistral)?;
                    if hoist_images {
                        let mut non_images = Vec::new();
                        let mut images = Vec::new();
                        for item in items {
                            if item.as_object().is_some_and(|o| o.contains_key("image")) {
                                images.push(item);
                            } else {
                                non_images.push(item);
                            }
                        }
                        if images.is_empty() {
                            content.push(json!({
                                "toolResult": {
                                    "toolUseId": tool_use_id,
                                    "content": non_images,
                                    "status": status,
                                }
                            }));
                        } else {
                            let effective = if non_images.is_empty() {
                                vec![json!({ "text": "See attached image." })]
                            } else {
                                non_images
                            };
                            content.push(json!({
                                "toolResult": {
                                    "toolUseId": tool_use_id,
                                    "content": effective,
                                    "status": status,
                                }
                            }));
                            pending_images.extend(images);
                        }
                    } else {
                        content.push(json!({
                            "toolResult": {
                                "toolUseId": tool_use_id,
                                "content": items,
                                "status": status,
                            }
                        }));
                    }
                    if let Some(cp) = breakpoints.block(part.cache.as_ref()) {
                        content.push(cp);
                    }
                }
                push_user_blocks(&mut messages, content);
            }
        }
    }

    flush_images(&mut messages, &mut pending_images);
    Ok(messages)
}

// =============================================================================
// Stream Parser State Machine
// =============================================================================

#[derive(Debug, Deserialize)]
struct WireBedrockEvent {
    #[serde(rename = "messageStart")]
    message_start: Option<Value>,
    #[serde(rename = "contentBlockStart")]
    content_block_start: Option<WireContentBlockStart>,
    #[serde(rename = "contentBlockDelta")]
    content_block_delta: Option<WireContentBlockDelta>,
    #[serde(rename = "contentBlockStop")]
    content_block_stop: Option<WireContentBlockStop>,
    #[serde(rename = "messageStop")]
    message_stop: Option<WireMessageStop>,
    metadata: Option<WireMetadata>,
    exception: Option<WireException>,
}

#[derive(Debug, Deserialize)]
struct WireContentBlockStart {
    #[serde(rename = "contentBlockIndex")]
    content_block_index: usize,
    start: Option<WireStartBody>,
}

#[derive(Debug, Deserialize)]
struct WireStartBody {
    #[serde(rename = "toolUse")]
    tool_use: Option<WireToolUseStart>,
}

#[derive(Debug, Deserialize)]
struct WireToolUseStart {
    #[serde(rename = "toolUseId")]
    tool_use_id: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct WireContentBlockDelta {
    #[serde(rename = "contentBlockIndex")]
    content_block_index: usize,
    delta: Option<WireDeltaBody>,
}

#[derive(Debug, Deserialize)]
struct WireDeltaBody {
    text: Option<String>,
    #[serde(rename = "toolUse")]
    tool_use: Option<WireToolUseDelta>,
    #[serde(rename = "reasoningContent")]
    reasoning_content: Option<WireReasoningDelta>,
}

#[derive(Debug, Deserialize)]
struct WireToolUseDelta {
    input: String,
}

#[derive(Debug, Deserialize)]
struct WireReasoningDelta {
    text: Option<String>,
    signature: Option<String>,
    #[serde(rename = "redactedContent")]
    redacted_content: Option<String>,
    data: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireContentBlockStop {
    #[serde(rename = "contentBlockIndex")]
    content_block_index: usize,
}

#[derive(Debug, Deserialize)]
struct WireMessageStop {
    #[serde(rename = "stopReason")]
    stop_reason: String,
}

#[derive(Debug, Deserialize)]
struct WireMetadata {
    usage: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct WireException {
    #[serde(rename = "type")]
    _kind: String,
    details: WireExceptionDetails,
}

#[derive(Debug, Deserialize)]
struct WireExceptionDetails {
    message: Option<String>,
    #[serde(rename = "originalMessage")]
    original_message: Option<String>,
    #[serde(rename = "originalStatusCode")]
    original_status_code: Option<u16>,
}

#[derive(Debug, Clone)]
struct OpenTool {
    id: String,
    name: String,
    input: String,
}

struct ParserState {
    metadata_key: String,
    http: HttpContext,
    open_text: BTreeSet<usize>,
    open_reasoning: BTreeSet<usize>,
    open_tools: BTreeMap<usize, OpenTool>,
    reasoning_signatures: BTreeMap<usize, String>,
    reasoning_redacted: BTreeMap<usize, Vec<Vec<u8>>>,
    finish: Option<FinishDetails>,
    usage: Option<Usage>,
    has_tool_calls: bool,
    finalized: bool,
}

impl ParserState {
    fn new(metadata_key: String, http: HttpContext) -> Self {
        Self {
            metadata_key,
            http,
            open_text: BTreeSet::new(),
            open_reasoning: BTreeSet::new(),
            open_tools: BTreeMap::new(),
            reasoning_signatures: BTreeMap::new(),
            reasoning_redacted: BTreeMap::new(),
            finish: None,
            usage: None,
            has_tool_calls: false,
            finalized: false,
        }
    }

    fn meta(&self, key: &str, value: String) -> NativeMetadata {
        let mut inner = Map::new();
        inner.insert(key.to_owned(), Value::String(value));
        let mut meta = NativeMetadata::new();
        meta.insert(self.metadata_key.clone(), inner);
        meta
    }

    fn step(&mut self, raw: &Value, raw_body: &str) -> Result<Vec<StreamEvent>> {
        let parsed: WireBedrockEvent = serde_json::from_value(raw.clone()).map_err(|err| {
            let code = reported_code(Some(raw_body), Some(&self.http));
            AiError::new(AiErrorReason::InvalidOutput {
                message: format!("Failed to decode Bedrock Converse event: {err}"),
                body: Some(raw_body.to_owned()),
                http: Some(self.http.clone()),
                code,
                route: Some(ADAPTER.to_owned()),
            })
        })?;

        if let Some(exc) = parsed.exception {
            let message = exc
                .details
                .message
                .or(exc.details.original_message)
                .unwrap_or_else(|| "Bedrock Converse stream error".to_owned());
            let body = serde_json::to_string(raw).unwrap_or_else(|_| raw_body.to_owned());
            return Err(AiError::new(classify_provider_failure(
                ProviderFailureInput {
                    message,
                    status: exc.details.original_status_code,
                    raw_body: Some(body),
                    data: Some(raw.clone()),
                    http: Some(self.http.clone()),
                    retry_after_ms: None,
                    rate_limit: None,
                },
            )));
        }

        if let Some(start) = parsed.content_block_start
            && let Some(tool_use) = start.start.and_then(|s| s.tool_use)
        {
            self.open_tools.insert(
                start.content_block_index,
                OpenTool {
                    id: tool_use.tool_use_id.clone(),
                    name: tool_use.name.clone(),
                    input: String::new(),
                },
            );
            return Ok(vec![StreamEvent::ToolInputStart(ToolInputStartEvent {
                id: tool_use.tool_use_id,
                name: tool_use.name,
                namespace: None,
                provider_executed: None,
                native: None,
            })]);
        }

        if let Some(delta_wrap) = parsed.content_block_delta {
            let index = delta_wrap.content_block_index;
            let Some(delta) = delta_wrap.delta else {
                return Ok(Vec::new());
            };
            let mut events = Vec::new();

            if let Some(text) = delta.text
                && !text.is_empty()
            {
                let id = format!("text-{index}");
                if self.open_text.insert(index) {
                    events.push(StreamEvent::TextStart(TextStartEvent {
                        id: id.clone(),
                        native: None,
                    }));
                }
                events.push(StreamEvent::TextDelta(TextDeltaEvent {
                    id,
                    text,
                    native: None,
                }));
                return Ok(events);
            }

            if let Some(reasoning) = delta.reasoning_content {
                let id = format!("reasoning-{index}");
                let redacted_chunk = match &reasoning.redacted_content {
                    Some(b64) => {
                        let bytes = STANDARD.decode(b64).map_err(|err| {
                            AiError::new(AiErrorReason::InvalidOutput {
                                message: format!(
                                    "Bedrock Converse reasoningContent.redactedContent contains invalid base64 data: {err}"
                                ),
                                body: Some(raw_body.to_owned()),
                                http: Some(self.http.clone()),
                                code: None,
                                route: Some(ADAPTER.to_owned()),
                            })
                        })?;
                        Some(bytes)
                    }
                    None => None,
                };
                if let Some(chunk) = &redacted_chunk {
                    self.reasoning_redacted
                        .entry(index)
                        .or_default()
                        .push(chunk.clone());
                } else if reasoning.data.is_some() {
                    self.reasoning_redacted.remove(&index);
                }
                if let Some(sig) = &reasoning.signature
                    && !sig.is_empty()
                {
                    self.reasoning_signatures.insert(index, sig.clone());
                }

                let metadata = if let Some(sig) = reasoning.signature.filter(|s| !s.is_empty()) {
                    Some(self.meta("signature", sig))
                } else if redacted_chunk.is_none()
                    && let Some(data) = reasoning.data
                {
                    Some(self.meta("redactedData", data))
                } else {
                    None
                };

                if reasoning.text.is_some() || metadata.is_some() {
                    if self.open_reasoning.insert(index) {
                        events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                            id: id.clone(),
                            native: None,
                        }));
                    }
                    events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                        id,
                        text: reasoning.text.unwrap_or_default(),
                        native: metadata,
                    }));
                } else if redacted_chunk.is_some() && self.open_reasoning.insert(index) {
                    events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                        id,
                        native: None,
                    }));
                }
                return Ok(events);
            }

            if let Some(tool_delta) = delta.tool_use {
                let Some(tool) = self.open_tools.get_mut(&index) else {
                    return Ok(Vec::new());
                };
                if !tool_delta.input.is_empty() {
                    tool.input.push_str(&tool_delta.input);
                    events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                        id: tool.id.clone(),
                        name: tool.name.clone(),
                        namespace: None,
                        text: tool_delta.input,
                        input: None,
                    }));
                }
                return Ok(events);
            }
        }

        if let Some(stop) = parsed.content_block_stop {
            let index = stop.content_block_index;
            let mut events = Vec::new();
            if let Some(tool) = self.open_tools.remove(&index) {
                events.push(StreamEvent::ToolInputEnd(ToolInputEndEvent {
                    id: tool.id.clone(),
                    name: tool.name.clone(),
                    namespace: None,
                    native: None,
                }));
                let call_ev =
                    tool_call_from_json_text(tool.id, tool.name, None, tool.input, None, None);
                if matches!(
                    call_ev,
                    StreamEvent::ToolCall(_) | StreamEvent::ToolInputError(_)
                ) {
                    self.has_tool_calls = true;
                }
                events.push(call_ev);
                return Ok(events);
            }

            if self.open_text.remove(&index) {
                events.push(StreamEvent::TextEnd(TextEndEvent {
                    id: format!("text-{index}"),
                    text: None,
                    native: None,
                }));
            }
            let sig = self.reasoning_signatures.remove(&index);
            let redacted = self.reasoning_redacted.remove(&index);
            if self.open_reasoning.remove(&index) {
                let native = if let Some(signature) = sig {
                    Some(self.meta("signature", signature))
                } else {
                    redacted.map(|chunks| {
                        let flat: Vec<u8> = chunks.into_iter().flatten().collect();
                        self.meta("redactedData", STANDARD.encode(flat))
                    })
                };
                events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                    id: format!("reasoning-{index}"),
                    text: None,
                    native,
                }));
            }
            return Ok(events);
        }

        if let Some(msg_stop) = parsed.message_stop {
            if matches!(
                msg_stop.stop_reason.as_str(),
                "malformed_model_output" | "malformed_tool_use"
            ) {
                let body = serde_json::to_string(raw).unwrap_or_else(|_| raw_body.to_owned());
                return Err(AiError::new(AiErrorReason::InvalidOutput {
                    message: format!("Bedrock Converse stopped with {}", msg_stop.stop_reason),
                    body: Some(body),
                    http: Some(self.http.clone()),
                    code: None,
                    route: Some(ADAPTER.to_owned()),
                }));
            }
            let reason = map_finish_reason(&msg_stop.stop_reason);
            self.finish = Some(FinishDetails::new(reason).with_raw(msg_stop.stop_reason));
            return Ok(Vec::new());
        }

        if let Some(meta) = parsed.metadata
            && let Some(usage_val) = meta.usage.as_ref()
            && let Some(mapped) = map_usage(usage_val, &self.metadata_key)
        {
            self.usage = Some(mapped);
        }

        let _ = parsed.message_start;
        Ok(Vec::new())
    }

    fn finalize(&mut self) -> Result<Vec<StreamEvent>> {
        if self.finalized {
            return Ok(Vec::new());
        }
        self.finalized = true;

        let Some(mut finish) = self.finish.take() else {
            return Err(AiError::new(AiErrorReason::Provider {
                message: "Bedrock Converse stream ended without messageStop".into(),
                body: None,
                http: Some(self.http.clone()),
                code: None,
                problem: ProviderProblem::IncompleteStream,
                retry_after_ms: None,
            }));
        };

        let mut events = Vec::new();

        // Close any reasoning blocks whose contentBlockStop was omitted, preserving signature/redacted data.
        let open_reasoning: Vec<usize> = self.open_reasoning.iter().copied().collect();
        self.open_reasoning.clear();
        for index in open_reasoning {
            let sig = self.reasoning_signatures.remove(&index);
            let redacted = self.reasoning_redacted.remove(&index);
            let native = if let Some(signature) = sig {
                Some(self.meta("signature", signature))
            } else {
                redacted.map(|chunks| {
                    let flat: Vec<u8> = chunks.into_iter().flatten().collect();
                    self.meta("redactedData", STANDARD.encode(flat))
                })
            };
            events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                id: format!("reasoning-{index}"),
                text: None,
                native,
            }));
        }

        let open_text: Vec<usize> = self.open_text.iter().copied().collect();
        self.open_text.clear();
        for index in open_text {
            events.push(StreamEvent::TextEnd(TextEndEvent {
                id: format!("text-{index}"),
                text: None,
                native: None,
            }));
        }

        if finish.reason == FinishReason::Stop && self.has_tool_calls {
            finish.reason = FinishReason::ToolCalls;
        }

        events.push(StreamEvent::Finish(FinishEvent {
            finish,
            usage: self.usage.take(),
            message: None,
            native: None,
        }));
        Ok(events)
    }
}

fn map_finish_reason(reason: &str) -> FinishReason {
    match reason {
        "end_turn" | "stop_sequence" => FinishReason::Stop,
        "max_tokens" | "model_context_window_exceeded" => FinishReason::Length,
        "tool_use" => FinishReason::ToolCalls,
        "content_filtered" | "guardrail_intervened" => FinishReason::ContentFilter,
        _ => FinishReason::Unknown,
    }
}

fn map_usage(raw: &Value, metadata_key: &str) -> Option<Usage> {
    let obj = raw.as_object()?;
    let non_cached_input = obj.get("inputTokens").and_then(Value::as_u64);
    let output_tokens = obj.get("outputTokens").and_then(Value::as_u64);
    let cache_read = obj.get("cacheReadInputTokens").and_then(Value::as_u64);
    let cache_write = obj.get("cacheWriteInputTokens").and_then(Value::as_u64);
    let provider_total = obj.get("totalTokens").and_then(Value::as_u64);

    let input_tokens = sum_tokens(sum_tokens(non_cached_input, cache_read), cache_write);
    let total = total_tokens(input_tokens, output_tokens, provider_total);

    let mut native = NativeMetadata::new();
    native.insert(metadata_key.to_owned(), obj.clone());

    Some(Usage {
        context_tokens: None,
        input_tokens,
        output_tokens,
        non_cached_input_tokens: non_cached_input,
        cache_read_input_tokens: cache_read,
        cache_write_input_tokens: cache_write,
        reasoning_tokens: None,
        total_tokens: total,
        web_searches: None,
        cost: None,
        native: Some(native),
        ..Usage::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_model_id_uri_component_matching_js() {
        assert_eq!(
            encode_uri_component("us.amazon.nova-micro-v1:0"),
            "us.amazon.nova-micro-v1%3A0"
        );
        assert_eq!(
            encode_uri_component(
                "arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-sonnet-4-6"
            ),
            "arn%3Aaws%3Abedrock%3Aus-east-1%3A%3Afoundation-model%2Fanthropic.claude-sonnet-4-6"
        );
    }

    #[test]
    fn detects_adaptive_thinking_on_claude_4_6_and_newer() {
        assert!(supports_adaptive_thinking("us.anthropic.claude-sonnet-4-6"));
        assert!(supports_adaptive_thinking(
            "global.anthropic.claude-opus-5-5"
        ));
        assert!(!supports_adaptive_thinking(
            "us.anthropic.claude-haiku-4-5-20251001-v1:0"
        ));
        assert!(!supports_adaptive_thinking("us.amazon.nova-2-lite-v1:0"));
    }

    #[test]
    fn hashes_mistral_ids_deterministically_to_9_alphanumeric_chars() {
        let h1 = mistral_hash("a");
        let h2 = mistral_hash("tooluse_GQn7COr2AN8bw2oVKYyYzZ");
        assert!(MISTRAL_VALID_ID_RE.is_match(&h1));
        assert!(MISTRAL_VALID_ID_RE.is_match(&h2));
        assert_eq!(h1, mistral_hash("a"));
        assert_ne!(h1, h2);
    }
}
