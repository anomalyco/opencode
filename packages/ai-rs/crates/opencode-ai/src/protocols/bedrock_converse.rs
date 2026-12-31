//! AWS Bedrock Converse wire protocol (`POST /model/{modelId}/converse-stream`, AWS binary event-stream).
//!
//! Port of `packages/ai/src/protocols/bedrock-converse.ts`, `bedrock-cache.ts`, `bedrock-media.ts`,
//! `claude-model.ts`, and `mistral-tool-id.ts`.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::classify::{ProviderFailureInput, classify_provider_failure, reported_code};
use crate::error::{AiError, AiErrorReason, HttpContext, ProviderProblem, Result};
use crate::protocols::anthropic_messages::{
    THINKING_BINDING_BETA, THINKING_TITLES_BETA, THINKING_UPDATES_BETA, claude_version,
    supports_thinking_block_binding,
};
use crate::protocols::prepare::wrap_system_update;
use crate::protocols::shared::{
    can_finalize_tools, encode_uri_component, fit_thinking_budget, flatten_tools, json_number_f64,
    sum_tokens, tool_call_from_json_text, total_tokens,
};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent, ToolCallEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::media::MediaAsset;
use crate::schema::messages::{
    AssistantContentPart, MediaPart, Message, ReasoningPart, SystemPart, ToolCallPart,
    ToolResultPart, UserContentPart,
};
use crate::schema::options::{
    CacheCapabilities, CacheHint, CacheTarget, Capabilities, ExplicitCacheCapability, NativeMap,
    NativeMetadata, ReasoningEffort,
};
use crate::schema::request::TextRequest;
use crate::schema::tools::{ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultValue};
use crate::transport::ExecutedResponse;
use crate::transport::aws_eventstream::{
    TypedAwsEventStream, TypedEventKind, TypedEventStreamFrame,
};

const ADAPTER: &str = "bedrock-converse";
const MIN_THINKING_BUDGET: i64 = 1_024;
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

fn is_supported_claude(model_id: &str) -> bool {
    model_id.contains("anthropic.claude-")
        && (CLAUDE_5M.iter().any(|id| model_id.contains(id))
            || !LEGACY_CLAUDE.iter().any(|id| model_id.contains(id)))
}

use crate::protocols::shared::MistralIdNormalizer;

// =============================================================================
// Typed Provider Options (unknown keys pass through to additionalModelRequestFields)
// =============================================================================

/// Claude thinking configuration for Bedrock Converse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum BedrockThinking {
    /// Enabled variant.
    Enabled {
        /// Budget tokens.
        #[serde(rename = "budgetTokens")]
        budget_tokens: u64,
    },
    /// Adaptive variant.
    Adaptive {
        /// Display.
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<String>,
    },
    /// Disabled variant.
    Disabled,
}

impl BedrockThinking {
    /// Enabled.
    pub fn enabled(budget_tokens: u64) -> Self {
        Self::Enabled { budget_tokens }
    }

    /// Adaptive.
    pub fn adaptive() -> Self {
        Self::Adaptive { display: None }
    }

    /// Adaptive display.
    pub fn adaptive_display(display: impl Into<String>) -> Self {
        Self::Adaptive {
            display: Some(display.into()),
        }
    }

    /// Disabled.
    pub fn disabled() -> Self {
        Self::Disabled
    }
}

/// JSON schema structured output constraint for Bedrock Converse (`outputConfig.textFormat`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BedrockOutputFormat {
    /// Format type.
    #[serde(rename = "type")]
    pub format_type: String,
    /// Schema.
    pub schema: Map<String, Value>,
    /// Item or tool name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl BedrockOutputFormat {
    /// JSON schema.
    pub fn json_schema(schema: Map<String, Value>) -> Self {
        Self {
            format_type: "json_schema".into(),
            schema,
            name: None,
            description: None,
        }
    }

    /// Set name.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Set description.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// Guardrail configuration for Bedrock Converse (`guardrailConfig`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BedrockGuardrail {
    /// Identifier.
    pub identifier: String,
    /// Version.
    pub version: String,
    /// Trace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
    #[serde(
        rename = "streamProcessingMode",
        skip_serializing_if = "Option::is_none"
    )]
    /// Stream processing mode.
    pub stream_processing_mode: Option<String>,
}

impl BedrockGuardrail {
    /// Create a new `BedrockGuardrail`.
    pub fn new(identifier: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            identifier: identifier.into(),
            version: version.into(),
            trace: None,
            stream_processing_mode: None,
        }
    }

    /// Set trace.
    pub fn trace(mut self, trace: impl Into<String>) -> Self {
        self.trace = Some(trace.into());
        self
    }

    /// Set stream processing mode.
    pub fn stream_processing_mode(mut self, mode: impl Into<String>) -> Self {
        self.stream_processing_mode = Some(mode.into());
        self
    }
}

/// Typed Bedrock Converse request options. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BedrockConverseOptions {
    /// Thinking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<BedrockThinking>,
    /// Requested reasoning effort level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    /// Service tier.
    #[serde(rename = "serviceTier", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<crate::schema::options::ServiceTier>,
    /// Output format.
    #[serde(rename = "outputFormat", skip_serializing_if = "Option::is_none")]
    pub output_format: Option<BedrockOutputFormat>,
    /// Guardrail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guardrail: Option<BedrockGuardrail>,
    /// Request metadata.
    #[serde(rename = "requestMetadata", skip_serializing_if = "Option::is_none")]
    pub request_metadata: Option<BTreeMap<String, String>>,
}

impl BedrockConverseOptions {
    /// Create a new `BedrockConverseOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set thinking.
    pub fn thinking(mut self, thinking: BedrockThinking) -> Self {
        self.thinking = Some(thinking);
        self
    }

    /// Set effort.
    pub fn effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.effort = Some(effort.into());
        self
    }

    /// Set Bedrock service tier.
    pub fn service_tier(mut self, tier: impl Into<crate::schema::options::ServiceTier>) -> Self {
        self.service_tier = Some(tier.into());
        self
    }

    /// Set output format.
    pub fn output_format(mut self, format: BedrockOutputFormat) -> Self {
        self.output_format = Some(format);
        self
    }

    /// Set guardrail.
    pub fn guardrail(mut self, guardrail: BedrockGuardrail) -> Self {
        self.guardrail = Some(guardrail);
        self
    }

    /// Set request metadata.
    pub fn request_metadata(mut self, metadata: BTreeMap<String, String>) -> Self {
        self.request_metadata = Some(metadata);
        self
    }
}

impl From<BedrockConverseOptions> for NativeMap {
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
        o.model_capabilities = Some(Arc::new(|model_id: &str| Capabilities {
            explicit_cache: is_supported_claude(model_id).then_some(ExplicitCacheCapability::All),
            ..Capabilities::default()
        }));
    })
}

impl LanguageProtocol for BedrockConverseProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn media_support(&self) -> Option<crate::MediaSupport> {
        Some(MEDIA_SUPPORT)
    }

    fn path(&self) -> &'static str {
        "/converse-stream"
    }

    fn request_path(&self, request: &TextRequest, body: &Map<String, Value>) -> String {
        let model_id = body
            .get("modelId")
            .and_then(Value::as_str)
            .unwrap_or_else(|| request.model.id());
        format!("/model/{}/converse-stream", encode_uri_component(model_id))
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        encode_converse_request(request)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        let include_raw = request.include_raw;
        let http = HttpContext {
            url: response.url.clone(),
            status: response.status,
            headers: response.headers.clone(),
        };
        let state = ParserState::new(request.model.metadata_key().to_owned(), http.clone());
        let event_stream = TypedAwsEventStream::new(response.body, ADAPTER, Some(http));

        let stream = futures_util::stream::unfold(
            (
                event_stream,
                state,
                VecDeque::<StreamEvent>::new(),
                DecodePhase::Reading,
                include_raw,
            ),
            |(mut frames, mut state, mut pending, mut phase, include_raw)| async move {
                loop {
                    if let Some(ev) = pending.pop_front() {
                        return Some((Ok(ev), (frames, state, pending, phase, include_raw)));
                    }
                    if phase == DecodePhase::Done {
                        return None;
                    }
                    match frames.next().await {
                        Some(Ok(frame)) => {
                            let raw_data = if include_raw {
                                match frame.to_wrapped_json() {
                                    Ok(data) => Some(data),
                                    Err(err) => {
                                        phase = DecodePhase::Done;
                                        return Some((
                                            Err(state.invalid_payload_err(&frame, &err.to_string())),
                                            (frames, state, pending, phase, include_raw),
                                        ));
                                    }
                                }
                            } else {
                                None
                            };
                            match state.step_frame(&frame) {
                                Ok(events) => {
                                    if let Some(data) = raw_data {
                                        pending.push_back(StreamEvent::Raw(RawEvent { data }));
                                    }
                                    pending.extend(events);
                                }
                                Err(err) => {
                                    phase = DecodePhase::Done;
                                    return Some((
                                        Err(err),
                                        (frames, state, pending, phase, include_raw),
                                    ));
                                }
                            }
                        }
                        Some(Err(err)) => {
                            phase = DecodePhase::Done;
                            return Some((Err(err), (frames, state, pending, phase, include_raw)));
                        }
                        None => {
                            phase = DecodePhase::Done;
                            match state.finalize() {
                                Ok(events) => pending.extend(events),
                                Err(err) => {
                                    return Some((
                                        Err(err),
                                        (frames, state, pending, phase, include_raw),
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

// =============================================================================
// Claude Version & Thinking Binding
// =============================================================================

fn supports_adaptive_thinking(model_id: &str) -> bool {
    claude_version(model_id).is_some_and(|v| v.major > 4 || (v.major == 4 && v.minor >= 6))
}

fn is_nova2(model_id: &str) -> bool {
    let needle = "amazon.nova-2-";
    let bytes = model_id.as_bytes();
    let mut start = 0;
    while let Some(pos) = model_id[start..].find(needle) {
        let abs = start + pos;
        let word_boundary =
            abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        if word_boundary {
            return true;
        }
        start = abs + 1;
    }
    false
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
    if model_id.contains("amazon.nova") {
        return (
            "reasoningConfig".into(),
            json!({ "type": "enabled", "maxReasoningEffort": effort }),
        );
    }
    if (model_id.contains("openai.") && !model_id.contains("openai.gpt-oss"))
        || model_id.contains("xai.")
        || model_id.contains("amazon.ergo")
    {
        return ("reasoning".into(), json!({ "effort": effort }));
    }
    ("reasoning_effort".into(), Value::String(effort.to_owned()))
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
    fn for_request(request: &TextRequest) -> Self {
        let model_id = request.model.id();
        let short = CLAUDE_5M.iter().any(|id| model_id.contains(id));
        let caps = request.model.capabilities();
        let declared_tools = matches!(
            caps.explicit_cache(),
            Some(ExplicitCacheCapability::Configured { targets: Some(targets), .. })
                if targets.contains(&CacheTarget::Tools)
        );
        let supported = !matches!(caps.cache, Some(CacheCapabilities::Enabled(false)))
            && (declared_tools || is_supported_claude(model_id));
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
        let ttl = match hint.ttl_wire() {
            Some(ref s) if s == "1h" && !self.ttl1h => None,
            other => other,
        };
        let mut cp = Map::new();
        cp.insert("type".into(), Value::String("default".into()));
        if let Some(ttl) = ttl {
            cp.insert("ttl".into(), Value::String(ttl));
        }
        Some(json!({ "cachePoint": cp }))
    }
}

// =============================================================================
// Mistral Tool Call ID Normalization
// =============================================================================

// Mistral tool call ID normalization is shared in `crate::protocols::shared`.

// =============================================================================
// Bedrock Media Lowering
// =============================================================================

const IMAGE_FORMATS: [(&str, &str); 5] = [
    ("image/png", "png"),
    ("image/jpeg", "jpeg"),
    ("image/jpg", "jpeg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
];

const AUDIO_FORMATS: [(&str, &str); 21] = [
    // Voxtral accepts MP3 as "mp3" but rejects Converse's "mpeg" format.
    ("audio/mpeg", "mp3"),
    ("audio/mp3", "mp3"),
    ("audio/wav", "wav"),
    ("audio/x-wav", "wav"),
    ("audio/wave", "wav"),
    ("audio/vnd.wave", "wav"),
    ("audio/opus", "opus"),
    ("audio/aac", "aac"),
    ("audio/x-aac", "x-aac"),
    ("audio/flac", "flac"),
    ("audio/x-flac", "flac"),
    ("audio/mp4", "mp4"),
    ("audio/ogg", "ogg"),
    ("audio/mkv", "mkv"),
    ("audio/mka", "mka"),
    ("audio/x-matroska", "mka"),
    ("audio/m4a", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/mpga", "mpga"),
    ("audio/pcm", "pcm"),
    ("audio/webm", "webm"),
];

const VIDEO_FORMATS: [(&str, &str); 9] = [
    ("video/x-matroska", "mkv"),
    ("video/quicktime", "mov"),
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("video/x-flv", "flv"),
    ("video/mpeg", "mpeg"),
    ("video/mpg", "mpg"),
    ("video/x-ms-wmv", "wmv"),
    ("video/3gpp", "three_gp"),
];

const fn format_mimes<const N: usize>(
    table: &[(&'static str, &'static str); N],
) -> [&'static str; N] {
    let mut out = [""; N];
    let mut i = 0;
    while i < N {
        out[i] = table[i].0;
        i += 1;
    }
    out
}

const IMAGE_MIMES: [&str; IMAGE_FORMATS.len()] = format_mimes(&IMAGE_FORMATS);
const AUDIO_MIMES: [&str; AUDIO_FORMATS.len()] = format_mimes(&AUDIO_FORMATS);
const VIDEO_MIMES: [&str; VIDEO_FORMATS.len()] = format_mimes(&VIDEO_FORMATS);

const DOCUMENT_FORMATS: [(&str, &str); 9] = [
    ("application/pdf", "pdf"),
    ("text/csv", "csv"),
    ("application/msword", "doc"),
    (
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "docx",
    ),
    ("application/vnd.ms-excel", "xls"),
    (
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsx",
    ),
    ("text/html", "html"),
    ("text/plain", "txt"),
    ("text/markdown", "md"),
];

const DOCUMENT_MIMES: [&str; DOCUMENT_FORMATS.len()] = format_mimes(&DOCUMENT_FORMATS);

const MEDIA_SUPPORT: crate::MediaSupport = crate::MediaSupport {
    image: crate::MediaSupportRule::Types(&IMAGE_MIMES),
    document: crate::MediaSupportRule::Types(&DOCUMENT_MIMES),
    audio: crate::MediaSupportRule::Types(&AUDIO_MIMES),
    video: crate::MediaSupportRule::Types(&VIDEO_MIMES),
};

fn lookup_format(table: &[(&str, &'static str)], mime: &str) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == mime).map(|(_, v)| *v)
}

fn image_format(mime: &str) -> Option<&'static str> {
    lookup_format(&IMAGE_FORMATS, mime)
}

fn audio_format(mime: &str) -> Option<&'static str> {
    lookup_format(&AUDIO_FORMATS, mime.split(';').next()?.trim())
}

fn video_format(mime: &str) -> Option<&'static str> {
    lookup_format(&VIDEO_FORMATS, mime)
}

fn document_format(mime: &str) -> Option<&'static str> {
    lookup_format(&DOCUMENT_FORMATS, mime)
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

fn media_source(asset: &MediaAsset) -> Result<Value> {
    match asset.remote_url() {
        Some(uri) if uri.starts_with("s3://") => Ok(json!({ "s3Location": { "uri": uri } })),
        _ => Ok(json!({ "bytes": inline_validated_base64(asset)? })),
    }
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
    if let Some(format) = audio_format(&mime) {
        let source = media_source(&part.media)?;
        return Ok(vec![
            json!({ "audio": { "format": format, "source": source } }),
        ]);
    }
    if let Some(format) = video_format(&mime) {
        let source = media_source(&part.media)?;
        return Ok(vec![
            json!({ "video": { "format": format, "source": source } }),
        ]);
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

fn decode_bedrock_options(native: &Map<String, Value>) -> Result<BedrockConverseOptions> {
    if native.is_empty() {
        return Ok(BedrockConverseOptions::default());
    }
    let mut typed = Map::new();
    for &key in NATIVE_KEYS {
        if let Some(val) = native.get(key) {
            typed.insert(key.to_owned(), val.clone());
        }
    }
    if typed.is_empty() {
        return Ok(BedrockConverseOptions::default());
    }
    serde_json::from_value(Value::Object(typed)).map_err(|err| {
        AiError::invalid_request(format!("Invalid Bedrock Converse native options: {err}"))
    })
}

fn encode_converse_request(request: &TextRequest) -> Result<Map<String, Value>> {
    let definitions = flatten_tools(&request.tools);

    // Parse only the typed Bedrock keys from request.native_raw without cloning unknown passthrough keys.
    let options = decode_bedrock_options(&request.native_raw)?;

    let merged_http = request.model.http().merge(&request.http);
    let http_body = merged_http.body_object()?;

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
            let fitted = max_tokens.map_or(*budget_tokens, |max| {
                fit_thinking_budget(
                    i64::try_from(*budget_tokens).unwrap_or(i64::MAX),
                    Some(max),
                    MIN_THINKING_BUDGET,
                ) as u64
            });
            m.insert("budget_tokens".into(), Value::Number(fitted.into()));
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
    let mut betas: Vec<Value> = Vec::new();
    if let Some(t) = &thinking {
        if t.contains_key("block_binding") {
            betas.push(Value::String(THINKING_BINDING_BETA.to_owned()));
        }
        match t.get("display").and_then(Value::as_str) {
            Some("titles") => betas.push(Value::String(THINKING_TITLES_BETA.to_owned())),
            Some("updates") => betas.push(Value::String(THINKING_UPDATES_BETA.to_owned())),
            _ => {}
        }
    }
    if let Some(t) = thinking {
        additional.insert("thinking".into(), Value::Object(t));
    }
    // Forward lowered Nova toggle config before `effort_fields` so an explicit `effort` wins.
    if let Some(cfg) = request.native_raw.get("reasoningConfig") {
        additional.insert("reasoningConfig".into(), cfg.clone());
    }
    if let Some(effort) = effort_str {
        let (k, v) = effort_fields(request.model.id(), effort);
        additional.insert(k, v);
    }
    if !betas.is_empty() {
        additional.insert("anthropic_beta".into(), Value::Array(betas));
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
    let messages = lower_messages(request, &request.messages, &mut breakpoints)?;

    let inference_config = build_inference_config(request, max_tokens);

    let mut body = Map::new();
    body.insert(
        "modelId".into(),
        Value::String(request.model.id().as_str().to_owned()),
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
    request: &TextRequest,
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
        json!({ "json": tool.input_schema.clone() }),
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

fn push_text_with_cache(
    blocks: &mut Vec<Value>,
    breakpoints: &mut BedrockBreakpoints,
    text: &str,
    cache: Option<&CacheHint>,
) {
    if text.trim().is_empty() {
        return;
    }
    blocks.push(json!({ "text": text }));
    if let Some(cp) = breakpoints.block(cache) {
        blocks.push(cp);
    }
}

fn lower_system(breakpoints: &mut BedrockBreakpoints, system: &[SystemPart]) -> Option<Vec<Value>> {
    let mut blocks = Vec::new();
    for part in system {
        push_text_with_cache(&mut blocks, breakpoints, &part.text, part.cache.as_ref());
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

fn lower_tool_call(call: &ToolCallPart, mistral: &mut Option<MistralIdNormalizer>) -> Value {
    let tool_use_id = match mistral {
        Some(norm) => norm.normalize(&call.id),
        None => call.id.clone(),
    };
    // Converse rejects replayed names over 64 characters; flatten_request already fixed invalid characters.
    let truncated_name: String = call.name.chars().take(64).collect();
    json!({
        "toolUse": {
            "toolUseId": tool_use_id,
            "name": truncated_name,
            "input": remove_empty_tool_input_keys(&call.input),
        }
    })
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
            vec![json!({ "text": value })]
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
                        let asset = match uri.as_deref() {
                            Some(url) if url.starts_with("s3://") => MediaAsset::from_url(url).media_type(mime),
                            _ => MediaAsset::from_tool_file(uri.as_deref(), data.as_deref(), mime)
                                .ok_or_else(|| AiError::invalid_request(
                                    "Bedrock Converse tool-result file must provide data or uri",
                                ))?,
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
    if blocks.is_empty() {
        return;
    }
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
    request: &TextRequest,
    normalized: &[Message],
    breakpoints: &mut BedrockBreakpoints,
) -> Result<Vec<Value>> {
    let mut messages: Vec<Value> = Vec::new();
    let mut document_names: HashSet<String> = HashSet::new();
    let mut mistral = request
        .model
        .id()
        .contains("mistral.")
        .then(|| MistralIdNormalizer::from_messages(normalized));
    let metadata_key = request.model.metadata_key();
    let hoist_images = !keep_tool_images_inline(request.model.id());
    // toolResult has no audio block, and Nova and GLM reject nested video. Keep parallel results before their media.
    let mut pending_media: Vec<Value> = Vec::new();

    let flush_media = |messages: &mut Vec<Value>, pending: &mut Vec<Value>| {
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
            flush_media(&mut messages, &mut pending_media);
        }

        match message {
            Message::System(sys) => {
                let text = wrap_system_update(&sys.content);
                let cache = sys.content.last().and_then(|p| p.cache.as_ref());
                let mut content = Vec::new();
                push_text_with_cache(&mut content, breakpoints, &text, cache);
                push_user_blocks(&mut messages, content);
            }
            Message::User(user) => {
                let mut content = Vec::new();
                for part in &user.content {
                    match part {
                        UserContentPart::Text(t) => {
                            push_text_with_cache(
                                &mut content,
                                breakpoints,
                                &t.text,
                                t.cache.as_ref(),
                            );
                        }
                        UserContentPart::Media(m) => {
                            content.extend(lower_media_blocks(m, &mut document_names)?);
                            if let Some(cp) = breakpoints.block(m.cache.as_ref()) {
                                content.push(cp);
                            }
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
                            push_text_with_cache(
                                &mut content,
                                breakpoints,
                                &t.text,
                                t.cache.as_ref(),
                            );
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
                            content.push(lower_tool_call(tc, &mut mistral));
                            if let Some(cp) = breakpoints.block(tc.cache.as_ref()) {
                                content.push(cp);
                            }
                        }
                        _ => {
                            return Err(AiError::invalid_request(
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
                    let (moved, mut kept): (Vec<_>, Vec<_>) = items.into_iter().partition(|item| {
                        item.get("audio").is_some()
                            || item.get("video").is_some()
                            || (hoist_images && item.get("image").is_some())
                    });
                    if kept.is_empty() && !moved.is_empty() {
                        let text = if moved.iter().any(|item| item.get("audio").is_some()) {
                            "Audio retrieved."
                        } else if moved.iter().any(|item| item.get("video").is_some()) {
                            "Video retrieved."
                        } else {
                            "See attached image."
                        };
                        kept.push(json!({ "text": text }));
                    }
                    pending_media.extend(moved);
                    content.push(json!({
                        "toolResult": {
                            "toolUseId": tool_use_id,
                            "content": kept,
                            "status": status,
                        }
                    }));
                    if let Some(cp) = breakpoints.block(part.cache.as_ref()) {
                        content.push(cp);
                    }
                }
                push_user_blocks(&mut messages, content);
            }
        }
    }

    flush_media(&mut messages, &mut pending_media);
    Ok(messages)
}

// =============================================================================
// Stream Parser State Machine
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodePhase {
    Reading,
    Done,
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

/// Exclusive per-index state of an open Bedrock Converse content block.
enum OpenBlock {
    Text {
        id: String,
    },
    Reasoning {
        id: String,
        signature: Option<String>,
        redacted: Option<Vec<u8>>,
    },
    Tool(OpenTool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserPhase {
    Active,
    Finalized,
}

struct ParserState {
    metadata_key: String,
    http: HttpContext,
    blocks: BTreeMap<usize, OpenBlock>,
    finish: Option<FinishDetails>,
    usage: Option<Usage>,
    tool_calls_seen: usize,
    // Hold the last completed tool-call until another block starts or a safe
    // terminal stopReason arrives, so content_filtered / guardrail_intervened /
    // max_tokens replies never dispatch a truncated tool call.
    pending_tool_call: Option<ToolCallEvent>,
    phase: ParserPhase,
}

impl ParserState {
    fn new(metadata_key: String, http: HttpContext) -> Self {
        Self {
            metadata_key,
            http,
            blocks: BTreeMap::new(),
            finish: None,
            usage: None,
            tool_calls_seen: 0,
            pending_tool_call: None,
            phase: ParserPhase::Active,
        }
    }

    fn release_pending_tool_call(&mut self, events: &mut Vec<StreamEvent>) {
        if let Some(call) = self.pending_tool_call.take() {
            self.tool_calls_seen += 1;
            events.push(StreamEvent::ToolCall(call));
        }
    }

    fn meta(&self, key: &str, value: String) -> NativeMetadata {
        let mut inner = Map::new();
        inner.insert(key.to_owned(), Value::String(value));
        let mut meta = NativeMetadata::new();
        meta.insert(self.metadata_key.clone(), inner);
        meta
    }

    fn invalid_payload_err(&self, frame: &TypedEventStreamFrame, detail: &str) -> AiError {
        let raw_body = frame.diagnostic_raw_body();
        let code = reported_code(Some(&raw_body), Some(&self.http));
        AiError::new(
            AiErrorReason::InvalidOutput {
                route: Some(ADAPTER.to_owned()),
            },
            format!("Failed to decode Bedrock Converse event: {detail}"),
        )
        .with_body(Some(raw_body))
        .with_http(Some(self.http.clone()))
        .with_code(code)
    }

    fn decode_payload<T: for<'de> Deserialize<'de>>(
        &self,
        frame: &TypedEventStreamFrame,
    ) -> Result<T> {
        serde_json::from_slice(&frame.payload)
            .map_err(|err| self.invalid_payload_err(frame, &err.to_string()))
    }

    fn step_frame(&mut self, frame: &TypedEventStreamFrame) -> Result<Vec<StreamEvent>> {
        match &frame.kind {
            TypedEventKind::Exception { .. } => {
                let details: WireExceptionDetails = self.decode_payload(frame)?;
                let message = details
                    .message
                    .or(details.original_message)
                    .unwrap_or_else(|| "Bedrock Converse stream error".to_owned());
                let raw_val = frame.to_wrapped_json().ok();
                let body = raw_val
                    .as_ref()
                    .and_then(|v| serde_json::to_string(v).ok())
                    .unwrap_or_else(|| frame.diagnostic_raw_body());
                Err(classify_provider_failure(ProviderFailureInput {
                    message,
                    status: details.original_status_code,
                    raw_body: Some(body),
                    data: raw_val,
                    http: Some(self.http.clone()),
                    retry_after_ms: None,
                    rate_limit: None,
                }))
            }
            TypedEventKind::Event { event_type } => match event_type.as_str() {
                "contentBlockStart" => {
                    let start: WireContentBlockStart = self.decode_payload(frame)?;
                    let mut events = Vec::new();
                    self.release_pending_tool_call(&mut events);
                    if let Some(tool_use) = start.start.and_then(|s| s.tool_use) {
                        self.blocks.insert(
                            start.content_block_index,
                            OpenBlock::Tool(OpenTool {
                                id: tool_use.tool_use_id.clone(),
                                name: tool_use.name.clone(),
                                input: String::new(),
                            }),
                        );
                        events.push(StreamEvent::ToolInputStart(ToolInputStartEvent {
                            id: tool_use.tool_use_id,
                            name: tool_use.name,
                            namespace: None,
                            provider_executed: None,
                            native: None,
                        }));
                    }
                    Ok(events)
                }
                "contentBlockDelta" => {
                    let delta_wrap: WireContentBlockDelta = self.decode_payload(frame)?;
                    self.on_content_block_delta(delta_wrap, frame)
                }
                "contentBlockStop" => {
                    let stop: WireContentBlockStop = self.decode_payload(frame)?;
                    Ok(self.on_content_block_stop(stop.content_block_index))
                }
                "messageStop" => {
                    let msg_stop: WireMessageStop = self.decode_payload(frame)?;
                    if matches!(
                        msg_stop.stop_reason.as_str(),
                        "malformed_model_output" | "malformed_tool_use"
                    ) {
                        self.pending_tool_call = None;
                        let body = frame
                            .to_wrapped_json()
                            .ok()
                            .and_then(|v| serde_json::to_string(&v).ok())
                            .unwrap_or_else(|| frame.diagnostic_raw_body());
                        return Err(AiError::new(
                            AiErrorReason::InvalidOutput {
                                route: Some(ADAPTER.to_owned()),
                            },
                            format!("Bedrock Converse stopped with {}", msg_stop.stop_reason),
                        )
                        .with_body(Some(body))
                        .with_http(Some(self.http.clone())));
                    }
                    let reason = map_finish_reason(&msg_stop.stop_reason);
                    let mut events = Vec::new();
                    if can_finalize_tools(reason) {
                        self.release_pending_tool_call(&mut events);
                    } else {
                        self.pending_tool_call = None;
                    }
                    self.finish = Some(FinishDetails::new(reason).with_raw(msg_stop.stop_reason));
                    Ok(events)
                }
                "metadata" => {
                    let meta: WireMetadata = self.decode_payload(frame)?;
                    if let Some(usage_val) = meta.usage.as_ref()
                        && let Some(mapped) = map_usage(usage_val, &self.metadata_key)
                    {
                        self.usage = Some(mapped);
                    }
                    Ok(Vec::new())
                }
                "messageStart" => {
                    let _: serde::de::IgnoredAny = self.decode_payload(frame)?;
                    Ok(Vec::new())
                }
                _ => {
                    let _: Map<String, Value> = self.decode_payload(frame)?;
                    Ok(Vec::new())
                }
            },
        }
    }

    fn on_content_block_delta(
        &mut self,
        delta_wrap: WireContentBlockDelta,
        frame: &TypedEventStreamFrame,
    ) -> Result<Vec<StreamEvent>> {
        let index = delta_wrap.content_block_index;
        let Some(delta) = delta_wrap.delta else {
            return Ok(Vec::new());
        };
        let mut events = Vec::new();

        if let Some(text) = delta.text
            && !text.is_empty()
        {
            self.release_pending_tool_call(&mut events);
            let id = match self.blocks.get(&index) {
                Some(OpenBlock::Text { id }) => id.clone(),
                _ => {
                    let id = format!("text-{index}");
                    self.blocks
                        .insert(index, OpenBlock::Text { id: id.clone() });
                    events.push(StreamEvent::TextStart(TextStartEvent {
                        id: id.clone(),
                        native: None,
                    }));
                    id
                }
            };
            events.push(StreamEvent::TextDelta(TextDeltaEvent {
                id,
                text,
                native: None,
            }));
            return Ok(events);
        }

        if let Some(reasoning) = delta.reasoning_content {
            let redacted_chunk = match &reasoning.redacted_content {
                Some(b64) => {
                    let bytes = STANDARD.decode(b64).map_err(|err| {
                        AiError::new(AiErrorReason::InvalidOutput { route: Some(ADAPTER.to_owned()) }, format!(
                                "Bedrock Converse reasoningContent.redactedContent contains invalid base64 data: {err}"
                            )).with_body(Some(frame.diagnostic_raw_body())).with_http(Some(self.http.clone()))
                    })?;
                    Some(bytes)
                }
                None => None,
            };

            let non_empty_sig = reasoning.signature.filter(|s| !s.is_empty());
            let metadata = if let Some(sig) = non_empty_sig.as_ref() {
                Some(self.meta("signature", sig.clone()))
            } else if redacted_chunk.is_none()
                && let Some(data) = reasoning.data.as_ref()
            {
                Some(self.meta("redactedData", data.clone()))
            } else {
                None
            };

            let emit_delta = reasoning.text.is_some() || metadata.is_some();
            let open_needed = emit_delta || redacted_chunk.is_some();

            if open_needed {
                self.release_pending_tool_call(&mut events);
                let id = match self.blocks.get_mut(&index) {
                    Some(OpenBlock::Reasoning {
                        id,
                        signature,
                        redacted,
                    }) => {
                        if let Some(chunk) = redacted_chunk {
                            redacted
                                .get_or_insert_with(Vec::new)
                                .extend_from_slice(&chunk);
                        } else if reasoning.data.is_some() {
                            *redacted = None;
                        }
                        if let Some(sig) = non_empty_sig {
                            *signature = Some(sig);
                        }
                        id.clone()
                    }
                    _ => {
                        let id = format!("reasoning-{index}");
                        self.blocks.insert(
                            index,
                            OpenBlock::Reasoning {
                                id: id.clone(),
                                signature: non_empty_sig,
                                redacted: redacted_chunk,
                            },
                        );
                        events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                            id: id.clone(),
                            native: None,
                        }));
                        id
                    }
                };
                if emit_delta {
                    events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                        id,
                        text: reasoning.text.unwrap_or_default(),
                        native: metadata,
                    }));
                }
            }
            return Ok(events);
        }

        if let Some(tool_delta) = delta.tool_use {
            if let Some(OpenBlock::Tool(tool)) = self.blocks.get_mut(&index)
                && !tool_delta.input.is_empty()
            {
                tool.input.push_str(&tool_delta.input);
                events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                    id: tool.id.clone(),
                    name: tool.name.clone(),
                    namespace: None,
                    text: tool_delta.input,
                }));
            }
            return Ok(events);
        }

        Ok(events)
    }

    fn on_content_block_stop(&mut self, index: usize) -> Vec<StreamEvent> {
        let Some(block) = self.blocks.remove(&index) else {
            return Vec::new();
        };
        match block {
            OpenBlock::Tool(tool) => {
                let end = StreamEvent::ToolInputEnd(ToolInputEndEvent {
                    id: tool.id.clone(),
                    name: tool.name.clone(),
                    namespace: None,
                    native: None,
                });
                let call_ev =
                    tool_call_from_json_text(tool.id, tool.name, None, tool.input, None, None);
                match call_ev {
                    StreamEvent::ToolCall(call) => {
                        let mut events = Vec::with_capacity(2);
                        self.release_pending_tool_call(&mut events);
                        self.pending_tool_call = Some(call);
                        events.push(end);
                        events
                    }
                    other => {
                        if matches!(other, StreamEvent::ToolInputError(_)) {
                            self.tool_calls_seen += 1;
                        }
                        vec![end, other]
                    }
                }
            }
            OpenBlock::Text { id } => vec![StreamEvent::TextEnd(TextEndEvent {
                id,
                text: None,
                native: None,
            })],
            OpenBlock::Reasoning {
                id,
                signature,
                redacted,
            } => {
                let native = if let Some(sig) = signature {
                    Some(self.meta("signature", sig))
                } else {
                    redacted.map(|bytes| self.meta("redactedData", STANDARD.encode(bytes)))
                };
                vec![StreamEvent::ReasoningEnd(ReasoningEndEvent {
                    id,
                    text: None,
                    native,
                })]
            }
        }
    }

    fn finalize(&mut self) -> Result<Vec<StreamEvent>> {
        if self.phase == ParserPhase::Finalized {
            return Ok(Vec::new());
        }
        self.phase = ParserPhase::Finalized;

        let Some(mut finish) = self.finish.take() else {
            self.pending_tool_call = None;
            return Err(AiError::new(
                AiErrorReason::Provider {
                    problem: ProviderProblem::IncompleteStream,
                    retry_after: None,
                },
                "Bedrock Converse stream ended without messageStop",
            )
            .with_http(Some(self.http.clone())));
        };

        let mut pending_events = Vec::new();
        if can_finalize_tools(finish.reason) {
            self.release_pending_tool_call(&mut pending_events);
        } else {
            self.pending_tool_call = None;
        }

        let remaining = std::mem::take(&mut self.blocks);
        let mut reasoning_ends = Vec::new();
        let mut text_ends = Vec::new();
        for (_, block) in remaining {
            match block {
                OpenBlock::Reasoning {
                    id,
                    signature,
                    redacted,
                } => {
                    let native = if let Some(sig) = signature {
                        Some(self.meta("signature", sig))
                    } else {
                        redacted.map(|bytes| self.meta("redactedData", STANDARD.encode(bytes)))
                    };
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
                OpenBlock::Tool(_) => {}
            }
        }

        if finish.reason == FinishReason::Stop && self.tool_calls_seen > 0 {
            finish.reason = FinishReason::ToolCalls;
        }

        let mut events =
            Vec::with_capacity(pending_events.len() + reasoning_ends.len() + text_ends.len() + 1);
        events.extend(pending_events);
        events.extend(reasoning_ends);
        events.extend(text_ends);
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
    fn advertises_explicit_cache_only_for_supported_claude_models() {
        use crate::provider::ModelDefinition;
        use crate::providers::AmazonBedrock;
        use crate::schema::options::{CacheCapabilities, Capabilities};

        let provider = AmazonBedrock::builder()
            .api_key("k")
            .region("us-east-1")
            .build()
            .expect("bedrock");
        assert!(
            provider
                .model("us.anthropic.claude-sonnet-4-5-20250929-v1:0")
                .capabilities()
                .explicit_cache
                .is_some()
        );
        for id in [
            "meta.llama3-3-70b-instruct-v1:0",
            "amazon.nova-lite-v1:0",
            "anthropic.claude-3-haiku-20240307-v1:0",
        ] {
            assert!(provider.model(id).capabilities().explicit_cache.is_none());
        }

        let request = |model| {
            TextRequest::prompt(model, "Question").tools(vec![
                ToolDefinition::new("lookup", "Lookup", json!({"type": "object"}))
                    .cache(CacheHint::ephemeral()),
            ])
        };
        let arn = "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123";
        let opaque = provider
            .model_with(
                arn,
                ModelDefinition::default().capabilities(Capabilities {
                    explicit_cache: Some(ExplicitCacheCapability::Configured {
                        max_breakpoints: None,
                        targets: Some(vec![CacheTarget::Tools]),
                    }),
                    ..Capabilities::default()
                }),
            )
            .expect("opaque model");
        let body = encode_converse_request(&request(opaque)).expect("body");
        assert!(
            serde_json::to_string(&body)
                .expect("json")
                .contains("cachePoint")
        );

        let disabled = provider.model_with(
            "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
            ModelDefinition::default().capabilities(Capabilities {
                cache: Some(CacheCapabilities::Enabled(false)),
                ..Capabilities::default()
            }),
        );
        let body =
            encode_converse_request(&request(disabled.expect("disabled model"))).expect("body");
        assert!(
            !serde_json::to_string(&body)
                .expect("json")
                .contains("cachePoint")
        );
    }

    #[test]
    fn hashes_mistral_ids_deterministically_to_9_alphanumeric_chars() {
        use crate::protocols::shared::{hash_mistral_tool_id, is_valid_mistral_tool_id};
        let h1 = hash_mistral_tool_id("a");
        let h2 = hash_mistral_tool_id("tooluse_GQn7COr2AN8bw2oVKYyYzZ");
        assert!(is_valid_mistral_tool_id(&h1));
        assert!(is_valid_mistral_tool_id(&h2));
        assert_eq!(h1, hash_mistral_tool_id("a"));
        assert_ne!(h1, h2);
    }

    #[test]
    fn drops_whitespace_only_text_blocks() {
        use crate::providers::AmazonBedrock;
        use crate::schema::media::MediaAsset;
        use crate::schema::messages::{
            AssistantContentPart, MediaPart, TextPart, ToolCallPart, ToolMessage, ToolResultPart,
            UserContentPart,
        };
        use crate::schema::request::TextRequest;
        use crate::schema::tools::{ToolDefinition, ToolResultValue};

        let model = AmazonBedrock::builder()
            .api_key("k")
            .region("us-east-1")
            .build()
            .expect("bedrock")
            .model("anthropic.claude-sonnet-4-5-20250929-v1:0");

        let req = TextRequest::messages(
            model,
            vec![
                Message::user_parts([
                    UserContentPart::Text(TextPart::new("  ")),
                    UserContentPart::Media(MediaPart::new(MediaAsset::from_base64(
                        "AAECAw==",
                        "image/png",
                    ))),
                ]),
                Message::assistant_parts([
                    AssistantContentPart::Text(TextPart::new("\n\n")),
                    AssistantContentPart::ToolCall(ToolCallPart::new(
                        "call_1",
                        "lookup",
                        json!({}),
                    )),
                ]),
                Message::Tool(ToolMessage {
                    content: vec![ToolResultPart::new(
                        "call_1",
                        "lookup",
                        ToolResultValue::text("Result"),
                    )],
                }),
            ],
        )
        .system_parts(vec![
            SystemPart::new("   "),
            SystemPart::new("Follow instructions."),
        ])
        .tools(vec![ToolDefinition::new(
            "lookup",
            "Lookup",
            json!({"type": "object"}),
        )]);

        let body = encode_converse_request(&req).expect("body");
        let serialized = serde_json::to_string(&body).expect("json");
        assert!(!serialized.contains(r#""text":"  ""#));
        assert!(!serialized.contains(r#""text":"\n\n""#));
        assert!(!serialized.contains(r#""text":"   ""#));
        assert_eq!(
            body.get("system").and_then(Value::as_array).map(Vec::len),
            Some(1)
        );
    }

    #[cfg(feature = "mistral")]
    #[test]
    fn bedrock_mistral_hash_matches_mistral_chat_for_astral_chars() {
        let mut normalizer = MistralIdNormalizer::from_messages(&[]);
        assert_eq!(
            normalizer.normalize("call_\u{1F600}"),
            crate::protocols::mistral_chat::hash_mistral_tool_id("call_\u{1F600}")
        );
    }

    #[test]
    fn bedrock_breakpoints_honor_cache_explicit_targets_and_keep_claude_manual_hints() {
        use crate::provider::{ModelDefinition, Provider};
        use crate::schema::options::{CacheCapabilities, CacheTierConfig, Capabilities};

        let provider = Provider::builder("amazon-bedrock")
            .base_url("https://bedrock-runtime.us-east-1.amazonaws.com")
            .api(api())
            .build_builtin();

        let arn = "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123";
        let arn_opted_in = provider
            .try_model_with(
                arn,
                ModelDefinition::default().capabilities(Capabilities {
                    cache: Some(CacheCapabilities::Detailed {
                        implicit: None,
                        explicit: Some(CacheTierConfig::Detailed {
                            ttl: None,
                            max_breakpoints: None,
                            targets: Some(vec![CacheTarget::Tools, CacheTarget::System]),
                            min_tokens: None,
                        }),
                        affinity: None,
                    }),
                    ..Capabilities::default()
                }),
            )
            .unwrap();
        assert!(
            BedrockBreakpoints::for_request(&TextRequest::prompt(arn_opted_in, "hi")).supported
        );

        let arn_disabled = provider
            .try_model_with(
                arn,
                ModelDefinition::default().capabilities(Capabilities {
                    cache: Some(CacheCapabilities::Enabled(false)),
                    ..Capabilities::default()
                }),
            )
            .unwrap();
        assert!(
            !BedrockBreakpoints::for_request(&TextRequest::prompt(arn_disabled, "hi")).supported
        );

        // cache: false disables cache points even for recognized Claude IDs (matching TS).
        let claude_disabled = provider
            .try_model_with(
                "us.anthropic.claude-sonnet-4-6",
                ModelDefinition::default().capabilities(Capabilities {
                    cache: Some(CacheCapabilities::Enabled(false)),
                    ..Capabilities::default()
                }),
            )
            .unwrap();
        assert!(
            !BedrockBreakpoints::for_request(&TextRequest::prompt(claude_disabled, "hi")).supported
        );
    }

    #[test]
    fn unsupported_assistant_content_returns_invalid_request() {
        use crate::provider::Provider;
        use crate::schema::messages::AssistantMessage;

        let model = Provider::builder("amazon-bedrock")
            .base_url("https://bedrock-runtime.us-east-1.amazonaws.com")
            .api(api())
            .build_builtin()
            .try_model("us.anthropic.claude-sonnet-4-6")
            .unwrap();
        let req = TextRequest::messages(
            model,
            [Message::Assistant(AssistantMessage::new(vec![
                AssistantContentPart::Media(MediaPart::new(MediaAsset::from_base64(
                    "AQID",
                    "image/png",
                ))),
            ]))],
        );
        let err = BedrockConverseProtocol
            .encode_request(&req)
            .expect_err("expected error for unsupported assistant media part");
        assert!(
            matches!(err.reason(), AiErrorReason::InvalidRequest { .. }),
            "expected InvalidRequest, got {:?}",
            err.reason()
        );
    }
}
