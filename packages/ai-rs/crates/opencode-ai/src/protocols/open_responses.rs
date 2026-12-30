//! Provider-neutral Open Responses wire protocol (`POST /responses`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/open-responses.ts`,
//! `packages/ai/src/protocols/utils/open-responses-options.ts`, and
//! `packages/ai/src/protocols/utils/responses-hosted-tools.ts`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::async_tools::async_tools_enabled;
use crate::classify::{ProviderFailureInput, classify_provider_failure, reported_code};
use crate::error::{AiError, AiErrorReason, ProviderProblem, Result};
use crate::protocols::openai_freeform::{self, CustomToolSpec};
use crate::protocols::prepare::{effort_update, resolve_effort_updates};
use crate::protocols::responses_reasoning::{Channel, ReasoningText};
use crate::protocols::shared::{
    can_finalize_tools, flatten_tools, join_text, json_number_f64, mint_item_id, prompt_cache_key,
    reported_billing, subtract_tokens, sum_tokens, tool_call_from_json_text, tool_result_text,
    total_tokens,
};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent, ToolCallEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, ToolResultEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::ids::ProviderId;
use crate::schema::media::MediaAsset;
use crate::schema::messages::{
    AssistantContentPart, CompactionPart, MediaPart, Message, ReasoningPart, TextPart,
    ToolCallPart, ToolResultPart, UserContentPart,
};
use crate::schema::options::{NativeMap, NativeMetadata, ReasoningEffort};
use crate::schema::request::TextRequest;
use crate::schema::tools::{
    ToolChanges, ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultValue,
};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

const ADAPTER: &str = "open-responses";
const NAME: &str = "Open Responses";
pub const PATH: &str = "/responses";
const DEFAULT_EFFORT: &str = "medium";

/// The output slot an event's `item` resolves its id through. An
/// `output_item.added` with its own id opens a new item, so it keeps that id
/// even when a gateway reuses an earlier item's slot.
pub(crate) fn item_resolution_index(
    is_added: bool,
    item: &Map<String, Value>,
    output_index: Option<u64>,
) -> Option<u64> {
    let has_own_id = item
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty());
    if is_added && has_own_id {
        None
    } else {
        output_index
    }
}

/// Default native options for stateless Responses hosts (`store: false`, `include: ["reasoning.encrypted_content"]`).
#[cfg(any(
    feature = "cloudflare-ai-gateway",
    feature = "digitalocean",
    feature = "google-vertex",
    feature = "openai-compatible",
    feature = "openrouter",
    feature = "venice",
    feature = "vercel-ai-gateway",
    feature = "xai",
))]
pub fn stateless_responses() -> NativeMap {
    let mut map = NativeMap::new();
    map.insert("store".into(), Value::Bool(false));
    map.insert("include".into(), json!(["reasoning.encrypted_content"]));
    map
}

/// Definition of a hosted (provider-executed) Responses tool output item.
pub struct HostedToolDef {
    pub name: &'static str,
    pub input: fn(&Map<String, Value>) -> Value,
}

/// Standard hosted tool item definitions shared across Responses providers.
pub fn common_hosted_tool(item_type: &str) -> Option<HostedToolDef> {
    match item_type {
        "web_search_call" => Some(HostedToolDef {
            name: "web_search",
            input: |item| {
                item.get("action")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({}))
            },
        }),
        "file_search_call" => Some(HostedToolDef {
            name: "file_search",
            input: |item| {
                json!({
                    "queries": item.get("queries").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!([]))
                })
            },
        }),
        "code_interpreter_call" => Some(HostedToolDef {
            name: "code_interpreter",
            input: |item| {
                let mut m = Map::new();
                if let Some(code) = item.get("code") {
                    m.insert("code".into(), code.clone());
                }
                if let Some(cid) = item.get("container_id") {
                    m.insert("container_id".into(), cid.clone());
                }
                Value::Object(m)
            },
        }),
        "mcp_call" => Some(HostedToolDef {
            name: "mcp",
            input: |item| {
                let mut m = Map::new();
                if let Some(v) = item.get("server_label") {
                    m.insert("server_label".into(), v.clone());
                }
                if let Some(v) = item.get("name") {
                    m.insert("name".into(), v.clone());
                }
                if let Some(v) = item.get("arguments") {
                    m.insert("arguments".into(), v.clone());
                }
                Value::Object(m)
            },
        }),
        _ => None,
    }
}

/// Extension points for provider-specific Responses dialects (e.g. xAI Responses).
pub trait ProviderAdapter: Send + Sync {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn name(&self) -> &'static str {
        NAME
    }

    fn lower_media(&self, _part: &MediaPart, _request: &TextRequest) -> Option<Value> {
        None
    }

    fn restore_hosted_tool_item(&self, _item: &Value) -> Option<Value> {
        None
    }

    fn hosted_tool_def(&self, item_type: &str) -> Option<HostedToolDef> {
        common_hosted_tool(item_type)
    }

    fn hosted_tool_result(
        &self,
        _item_type: &str,
        _item: &Map<String, Value>,
    ) -> Result<Option<ToolResultValue>> {
        Ok(None)
    }

    fn handle_hosted_tools(&self) -> bool {
        false
    }

    fn supports_async_tools(&self) -> bool {
        false
    }
}

pub struct BaseAdapter;
impl ProviderAdapter for BaseAdapter {}

/// Internal dialect extension hooks for provider-specific Responses dialects
/// (e.g. Alibaba Model Studio, Meta) sharing the single Open Responses engine.
#[cfg(any(feature = "alibaba", feature = "meta"))]
pub(crate) trait DialectAdapter: ProviderAdapter {
    fn lower_native_tool(&self, _tool: &ToolDefinition) -> Option<Result<Value>> {
        None
    }

    fn has_stream_hooks(&self) -> bool {
        false
    }

    fn intercept_event(
        &self,
        _state: &mut ParserState,
        _event: &mut Map<String, Value>,
        _raw_str: &str,
    ) -> Result<Option<Vec<StreamEvent>>> {
        Ok(None)
    }

    fn post_process_events(
        &self,
        _state: &ParserState,
        _event: &Map<String, Value>,
        events: Vec<StreamEvent>,
    ) -> Result<Vec<StreamEvent>> {
        Ok(events)
    }
}

pub(crate) fn is_common_hosted_item(item: &Map<String, Value>) -> bool {
    let Some(ty) = item.get("type").and_then(Value::as_str) else {
        return false;
    };
    item.get("id").and_then(Value::as_str).is_some()
        && matches!(
            ty,
            "web_search_call" | "file_search_call" | "code_interpreter_call" | "mcp_call"
        )
}

#[cfg(any(feature = "alibaba", feature = "meta"))]
pub(crate) fn emit_hosted_tool_done(
    state: &ParserState,
    item: &Map<String, Value>,
    tool_name: &str,
    input: Value,
    result_override: Option<ToolResultValue>,
) -> Vec<StreamEvent> {
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut meta_inner = Map::new();
    meta_inner.insert("itemId".into(), Value::String(id.clone()));
    let native = Some(state.meta(meta_inner));
    let result = match result_override {
        Some(r) => r,
        None => {
            if let Some(err) = item.get("error").filter(|v| !v.is_null()) {
                ToolResultValue::error_from_value(err.clone())
            } else {
                ToolResultValue::Json {
                    value: Value::Object(item.clone()),
                }
            }
        }
    };
    vec![
        StreamEvent::ToolCall(ToolCallEvent {
            id: id.clone(),
            name: tool_name.to_owned(),
            namespace: None,
            input,
            provider_executed: Some(true),
            native: native.clone(),
        }),
        StreamEvent::ToolResult(ToolResultEvent {
            id,
            name: tool_name.to_owned(),
            namespace: None,
            result,
            provider_executed: Some(true),
            native,
        }),
    ]
}

/// Provider-neutral Open Responses protocol.
pub struct OpenResponsesProtocol;

/// Construct the canonical `responses` [`Api`] handle.
pub fn api() -> Api {
    Api::language("responses", Arc::new(OpenResponsesProtocol))
}

impl LanguageProtocol for OpenResponsesProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        PATH
    }

    fn supports_effort_updates(&self, request: &TextRequest) -> bool {
        request.model.capabilities().reasoning_updates() == Some(true)
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        encode_request_with_adapter(request, &BaseAdapter)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        decode_stream_with_adapter(request, response, Arc::new(BaseAdapter))
    }
}

// =============================================================================
// Options Resolution (lenient per field, matching open-responses-options.ts)
// =============================================================================

#[derive(Debug, Default)]
pub struct ResolvedOptions {
    pub store: Option<bool>,
    pub metadata: Option<Map<String, Value>>,
    pub safety_identifier: Option<String>,
    pub include_obfuscation: Option<bool>,
    pub top_logprobs: Option<u64>,
    pub reasoning_effort: Option<String>,
    pub reasoning_summary: Option<String>,
    pub include: Option<Vec<String>>,
    pub text_verbosity: Option<String>,
    pub service_tier: Option<String>,
    pub truncation: Option<String>,
    pub allowed_tools: Option<(String, Vec<String>)>,
    pub max_tool_calls: Option<u64>,
    pub parallel_tool_calls: Option<bool>,
}

pub fn resolve_options(native: &NativeMap) -> ResolvedOptions {
    let store = native.get("store").and_then(Value::as_bool);
    let metadata = native
        .get("metadata")
        .and_then(Value::as_object)
        .filter(|m| m.values().all(Value::is_string))
        .cloned();
    let safety_identifier = native
        .get("safetyIdentifier")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let include_obfuscation = native
        .get("streamOptions")
        .and_then(Value::as_object)
        .and_then(|o| o.get("includeObfuscation"))
        .and_then(Value::as_bool);
    let top_logprobs = native
        .get("topLogprobs")
        .and_then(Value::as_u64)
        .filter(|&v| v <= 20);
    let reasoning_effort = native
        .get("reasoningEffort")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let reasoning_summary = native
        .get("reasoningSummary")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "auto" | "concise" | "detailed"))
        .map(str::to_owned);
    let include = native
        .get("include")
        .and_then(Value::as_array)
        .and_then(|arr| {
            let items: Option<Vec<String>> =
                arr.iter().map(|v| v.as_str().map(str::to_owned)).collect();
            items.filter(|v| !v.is_empty())
        });
    let text_verbosity = native
        .get("textVerbosity")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let service_tier = native
        .get("serviceTier")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let truncation = native
        .get("truncation")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "auto" | "disabled"))
        .map(str::to_owned);
    let allowed_tools = native
        .get("allowedTools")
        .and_then(Value::as_object)
        .and_then(|obj| {
            let names: Vec<String> = obj
                .get("toolNames")
                .and_then(Value::as_array)?
                .iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            if names.is_empty() {
                return None;
            }
            let mode = match obj.get("mode") {
                None => "auto".to_owned(),
                Some(Value::String(m)) if matches!(m.as_str(), "auto" | "none" | "required") => {
                    m.clone()
                }
                _ => return None,
            };
            Some((mode, names))
        });
    let max_tool_calls = native.get("maxToolCalls").and_then(Value::as_u64);
    let parallel_tool_calls = native.get("parallelToolCalls").and_then(Value::as_bool);

    ResolvedOptions {
        store,
        metadata,
        safety_identifier,
        include_obfuscation,
        top_logprobs,
        reasoning_effort,
        reasoning_summary,
        include,
        text_verbosity,
        service_tier,
        truncation,
        allowed_tools,
        max_tool_calls,
        parallel_tool_calls,
    }
}

// =============================================================================
// Request Lowering
// =============================================================================

pub fn encode_request_with_adapter(
    request: &TextRequest,
    adapter: &dyn ProviderAdapter,
) -> Result<Map<String, Value>> {
    encode_request_inner(request, adapter, &|_| None)
}

#[cfg(any(feature = "alibaba", feature = "meta"))]
pub(crate) fn encode_request_with_dialect(
    request: &TextRequest,
    dialect: &dyn DialectAdapter,
) -> Result<Map<String, Value>> {
    encode_request_inner(request, dialect, &|tool| dialect.lower_native_tool(tool))
}

/// Lower a request's system prompt and message history into Open Responses `input` items.
#[cfg(any(feature = "openai-responses", feature = "xai"))]
pub(crate) fn lower_conversation_with_adapter(
    request: &TextRequest,
    adapter: &dyn ProviderAdapter,
) -> Result<Vec<Value>> {
    let custom = openai_freeform::tools(request);
    lower_conversation_inner(request, &request.messages, adapter, &custom, None)
}

type ToolChangeLowerer<'a> = dyn FnMut(&ToolChanges) -> Result<Vec<Value>> + 'a;

/// Lower a request's system prompt and message history with a stateful mid-conversation
/// tool-change callback (used by OpenAI Responses `additional_tools`).
#[cfg(feature = "openai-responses")]
pub(crate) fn lower_conversation_with_tool_changes(
    request: &TextRequest,
    messages: &[Message],
    adapter: &dyn ProviderAdapter,
    custom: &BTreeMap<String, CustomToolSpec>,
    lower_tool_changes: &mut ToolChangeLowerer<'_>,
) -> Result<Vec<Value>> {
    lower_conversation_inner(request, messages, adapter, custom, Some(lower_tool_changes))
}

/// Flatten and lower a request's tools using the Open Responses baseline and `adapter`.
#[cfg(feature = "xai")]
pub(crate) fn lower_tools_with_adapter(
    request: &TextRequest,
    adapter: &dyn ProviderAdapter,
) -> Result<Vec<Value>> {
    let definitions = flatten_tools(&request.tools);
    let custom = openai_freeform::tools(request);
    definitions
        .iter()
        .map(|def| lower_tool(def, adapter, custom.get(&def.name), &|_| None))
        .collect()
}

fn lower_conversation_inner(
    request: &TextRequest,
    messages: &[Message],
    adapter: &dyn ProviderAdapter,
    custom: &BTreeMap<String, CustomToolSpec>,
    lower_tool_changes: Option<&mut ToolChangeLowerer<'_>>,
) -> Result<Vec<Value>> {
    let mut input = Vec::new();
    // System prompt leads `input` as a developer message so providers cache it.
    let system_text = join_text(request.system.iter().map(|p| p.text.as_str()));
    if !system_text.is_empty() {
        input.push(json!({
            "type": "message",
            "role": "developer",
            "content": system_text,
        }));
    }
    lower_messages(
        request,
        messages,
        adapter,
        custom,
        lower_tool_changes,
        &mut input,
    )?;
    if crate::protocols::shared::served_by_meta(request) {
        input = crate::protocols::shared::attach_tool_media(input);
    }
    Ok(input)
}

/// Insert shared Open Responses generation fields (including `stream: true`) into `body`.
pub(crate) fn insert_generation_fields(
    body: &mut Map<String, Value>,
    request: &TextRequest,
    options: &ResolvedOptions,
) {
    body.insert("stream".into(), Value::Bool(true));

    if let Some(max_tokens) = request.max_tokens {
        body.insert("max_output_tokens".into(), Value::Number(max_tokens.into()));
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
    if let Some(metadata) = &options.metadata {
        body.insert("metadata".into(), Value::Object(metadata.clone()));
    }
    if let Some(safety) = &options.safety_identifier {
        body.insert("safety_identifier".into(), Value::String(safety.clone()));
    }
    if let Some(inc) = options.include_obfuscation {
        body.insert(
            "stream_options".into(),
            json!({ "include_obfuscation": inc }),
        );
    }
    if let Some(top_lp) = options.top_logprobs {
        body.insert("top_logprobs".into(), Value::Number(top_lp.into()));
    }
    if let Some(key) = prompt_cache_key(request) {
        body.insert("prompt_cache_key".into(), Value::String(key));
    }
    if let Some(include) = &options.include {
        body.insert(
            "include".into(),
            Value::Array(include.iter().map(|s| Value::String(s.clone())).collect()),
        );
    }
    if options.reasoning_effort.is_some() || options.reasoning_summary.is_some() {
        let mut r = Map::new();
        if let Some(effort) = &options.reasoning_effort {
            r.insert("effort".into(), Value::String(effort.clone()));
        }
        if let Some(summary) = &options.reasoning_summary {
            r.insert("summary".into(), Value::String(summary.clone()));
        }
        body.insert("reasoning".into(), Value::Object(r));
    }
    if let Some(verbosity) = &options.text_verbosity {
        body.insert("text".into(), json!({ "verbosity": verbosity }));
    }
    if let Some(tier) = &options.service_tier {
        body.insert("service_tier".into(), Value::String(tier.clone()));
    }
    if let Some(max_tc) = options.max_tool_calls {
        body.insert("max_tool_calls".into(), Value::Number(max_tc.into()));
    }
    let parallel = options.parallel_tool_calls.or_else(|| {
        request
            .tool_choice
            .as_ref()
            .and_then(|c| c.parallel_tool_use_disabled().map(|d| !d))
    });
    if let Some(p) = parallel {
        body.insert("parallel_tool_calls".into(), Value::Bool(p));
    }
    if let Some(trunc) = &options.truncation {
        body.insert("truncation".into(), Value::String(trunc.clone()));
    }
}

pub(crate) fn lower_choice(
    has_tools: bool,
    request: &TextRequest,
    options: &ResolvedOptions,
    custom: &BTreeMap<String, CustomToolSpec>,
    lower: impl FnOnce(&ToolChoice) -> Value,
) -> Option<Value> {
    if !has_tools {
        return None;
    }
    if let Some((mode, names)) = &options.allowed_tools {
        let tools_arr: Vec<Value> = names.iter().map(|name| named_tool(name, custom)).collect();
        return Some(json!({
            "type": "allowed_tools",
            "mode": mode,
            "tools": tools_arr,
        }));
    }
    request.tool_choice.as_ref().map(lower)
}

fn encode_request_inner(
    request: &TextRequest,
    adapter: &dyn ProviderAdapter,
    lower_native_tool: &dyn Fn(&ToolDefinition) -> Option<Result<Value>>,
) -> Result<Map<String, Value>> {
    let definitions = flatten_tools(&request.tools);
    let mut options = resolve_options(&request.native_raw);
    let custom = openai_freeform::tools(request);
    let (messages, resolved_effort) =
        resolve_effort_updates(request, options.reasoning_effort.as_deref());
    options.reasoning_effort = resolved_effort;
    let input = lower_conversation_inner(request, &messages, adapter, &custom, None)?;

    let mut body = Map::new();
    body.insert(
        "model".into(),
        Value::String(request.model.id().as_str().to_owned()),
    );
    body.insert("input".into(), Value::Array(input));
    insert_generation_fields(&mut body, request, &options);

    if !definitions.is_empty() {
        let mut lowered = Vec::with_capacity(definitions.len());
        for def in &definitions {
            lowered.push(lower_tool(
                def,
                adapter,
                custom.get(&def.name),
                lower_native_tool,
            )?);
        }
        body.insert("tools".into(), Value::Array(lowered));
    }

    if let Some(choice) = lower_choice(!definitions.is_empty(), request, &options, &custom, |c| {
        lower_tool_choice(c, &custom)
    }) {
        body.insert("tool_choice".into(), choice);
    }

    Ok(body)
}

pub(crate) fn lower_function_tool(protocol_name: &str, tool: &ToolDefinition) -> Result<Value> {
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
    // `apply_async_tools` strips `is_async` on routes without async tools.
    if tool.is_async == Some(true) {
        obj.insert("async".into(), Value::Bool(true));
    }
    Ok(Value::Object(obj))
}

pub(crate) fn lower_custom_tool(tool: &ToolDefinition, spec: &CustomToolSpec) -> Value {
    let format = match openai_freeform::grammar(spec) {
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
        Value::String(openai_freeform::description(tool, spec)),
    );
    obj.insert("format".into(), format);
    if tool.is_async == Some(true) {
        obj.insert("async".into(), Value::Bool(true));
    }
    Value::Object(obj)
}

fn lower_tool(
    tool: &ToolDefinition,
    adapter: &dyn ProviderAdapter,
    custom: Option<&CustomToolSpec>,
    lower_native_tool: &dyn Fn(&ToolDefinition) -> Option<Result<Value>>,
) -> Result<Value> {
    if tool.native.is_some()
        && let Some(res) = lower_native_tool(tool)
    {
        return res;
    }
    if let Some(spec) = custom {
        return Ok(lower_custom_tool(tool, spec));
    }
    lower_function_tool(adapter.name(), tool)
}

pub(crate) fn named_tool(name: &str, custom: &BTreeMap<String, CustomToolSpec>) -> Value {
    json!({
        "type": if custom.contains_key(name) { "custom" } else { "function" },
        "name": name,
    })
}

fn lower_tool_choice(choice: &ToolChoice, custom: &BTreeMap<String, CustomToolSpec>) -> Value {
    match choice {
        ToolChoice::Auto { .. } => Value::String("auto".into()),
        ToolChoice::None => Value::String("none".into()),
        ToolChoice::Required { .. } => Value::String("required".into()),
        ToolChoice::Tool { name, .. } => named_tool(name, custom),
    }
}

fn valid_item_id<'a>(native: Option<&'a NativeMetadata>, key: &str) -> Option<&'a str> {
    let id = native?.get(key)?.get("itemId")?.as_str()?;
    let sep = id.find('_')?;
    (sep > 0 && sep + 1 < id.len()).then_some(id)
}

fn valid_phase(value: Option<&Value>) -> Option<Option<&str>> {
    match value? {
        Value::Null => Some(None),
        Value::String(s) if s == "commentary" || s == "final_answer" => Some(Some(s.as_str())),
        _ => None,
    }
}

#[derive(Default)]
struct DecodedMessageMetadata<'a> {
    item_id: Option<&'a str>,
    status: Option<&'a str>,
    phase: Option<Option<&'a str>>,
}

fn decode_message_metadata<'a>(
    native: Option<&'a NativeMetadata>,
    key: &str,
) -> Result<DecodedMessageMetadata<'a>> {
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
        out.item_id = Some(s);
    }
    if let Some(v) = map.get("status") {
        let Some(s) = v.as_str() else {
            return Err(AiError::invalid_request(
                "Invalid message metadata: `status` must be a string",
            ));
        };
        out.status = Some(s);
    }
    if let Some(v) = map.get("phase") {
        let Some(phase) = valid_phase(Some(v)) else {
            return Err(AiError::invalid_request(format!(
                "Invalid assistant message phase `{v}`: expected \"commentary\", \"final_answer\", or null"
            )));
        };
        out.phase = Some(phase);
    }
    Ok(out)
}

pub(crate) fn lower_media(
    part: &MediaPart,
    request: &TextRequest,
    adapter: &dyn ProviderAdapter,
) -> Result<Value> {
    if let Some(custom) = adapter.lower_media(part, request) {
        return Ok(custom);
    }
    let metadata_key = request.model.metadata_key();
    let detail = match part
        .native
        .as_ref()
        .and_then(|m| m.get(metadata_key))
        .and_then(|m| m.get("detail"))
    {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(AiError::invalid_request(
                "Invalid image/file detail metadata: expected a string",
            ));
        }
    };
    let mime = part.media.media_type.to_ascii_lowercase();
    let kind = part.media.kind();
    let remote = part.media.remote_url();
    let location = match remote {
        Some(url) => url.to_owned(),
        None => part.media.wire_url().ok_or_else(|| {
            AiError::invalid_request(format!(
                "{} requires inline media (bytes or base64) or a URL",
                adapter.name()
            ))
        })?,
    };
    if kind != crate::schema::media::MediaKind::Image {
        if kind == crate::schema::media::MediaKind::Video {
            return Ok(json!({ "type": "input_video", "video_url": location }));
        }
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("input_file".into()));
        if remote.is_some() {
            obj.insert("file_url".into(), Value::String(location));
            if let Some(d) = detail {
                obj.insert("detail".into(), Value::String(d));
            }
        } else {
            let filename = part
                .filename
                .as_deref()
                .unwrap_or(if mime == "application/pdf" {
                    "document.pdf"
                } else {
                    "file"
                });
            obj.insert("filename".into(), Value::String(filename.to_owned()));
            if let Some(d) = detail {
                obj.insert("detail".into(), Value::String(d));
            }
            obj.insert("file_data".into(), Value::String(location));
        }
        return Ok(Value::Object(obj));
    }
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String("input_image".into()));
    obj.insert("image_url".into(), Value::String(location));
    obj.insert(
        "detail".into(),
        Value::String(detail.unwrap_or_else(|| "auto".into())),
    );
    Ok(Value::Object(obj))
}

pub(crate) fn tool_file_to_media_part(
    uri: Option<&str>,
    data: Option<&str>,
    mime: &str,
    filename: Option<&str>,
) -> MediaPart {
    let asset = MediaAsset::from_tool_file(uri, data, mime)
        .unwrap_or_else(|| MediaAsset::from_base64("", mime));
    let mut part = MediaPart::new(asset);
    part.filename = filename.map(str::to_owned);
    part
}

fn lower_tool_result_content_item(
    item: &ToolResultContentPart,
    request: &TextRequest,
    adapter: &dyn ProviderAdapter,
) -> Result<Value> {
    match item {
        ToolResultContentPart::Text { text } => Ok(json!({ "type": "input_text", "text": text })),
        ToolResultContentPart::File {
            uri,
            data,
            mime,
            filename,
        } => {
            let mp =
                tool_file_to_media_part(uri.as_deref(), data.as_deref(), mime, filename.as_deref());
            lower_media(&mp, request, adapter)
        }
    }
}

fn lower_tool_result_output(
    part: &ToolResultPart,
    request: &TextRequest,
    adapter: &dyn ProviderAdapter,
) -> Result<Value> {
    match &part.result {
        ToolResultValue::Content { value } => value
            .iter()
            .map(|item| lower_tool_result_content_item(item, request, adapter))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
        _ => Ok(Value::String(tool_result_text(part))),
    }
}

fn lower_reasoning(part: &ReasoningPart, key: &str) -> Option<Map<String, Value>> {
    let meta = part.native.as_ref()?.get(key)?;
    let id = valid_item_id(part.native.as_ref(), key);
    let encrypted = match meta.get("reasoningEncryptedContent") {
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
        obj.insert("id".into(), Value::String(id.to_owned()));
    }
    let summary = if part.text.is_empty() {
        Vec::new()
    } else {
        vec![json!({ "type": "summary_text", "text": part.text })]
    };
    obj.insert("summary".into(), Value::Array(summary));
    if let Some(enc) = encrypted {
        obj.insert("encrypted_content".into(), enc);
    }
    Some(obj)
}

fn lower_tool_call_item(
    part: &ToolCallPart,
    key: &str,
    custom: Option<&CustomToolSpec>,
    is_async: bool,
) -> Value {
    let id = if openai_freeform::keeps_item_id(part.native.as_ref(), key, custom.is_some()) {
        valid_item_id(part.native.as_ref(), key)
    } else {
        None
    };
    let mut obj = Map::new();
    if let Some(spec) = custom {
        obj.insert("type".into(), Value::String("custom_tool_call".into()));
        if let Some(id) = id {
            obj.insert("id".into(), Value::String(id.to_owned()));
        }
        obj.insert("call_id".into(), Value::String(part.id.clone()));
        obj.insert("name".into(), Value::String(part.name.clone()));
        let header = part
            .native
            .as_ref()
            .and_then(|m| m.get(key))
            .and_then(|m| m.get("header"))
            .and_then(Value::as_str);
        obj.insert(
            "input".into(),
            Value::String(openai_freeform::to_raw(spec, &part.input, header)),
        );
        obj.insert("status".into(), Value::String("completed".into()));
    } else {
        obj.insert("type".into(), Value::String("function_call".into()));
        if let Some(id) = id {
            obj.insert("id".into(), Value::String(id.to_owned()));
        }
        obj.insert("call_id".into(), Value::String(part.id.clone()));
        obj.insert("name".into(), Value::String(part.name.clone()));
        if let Some(ns) = &part.namespace {
            obj.insert("namespace".into(), Value::String(ns.clone()));
        }
        let args = serde_json::to_string(&part.input).unwrap_or_else(|_| "{}".into());
        obj.insert("arguments".into(), Value::String(args));
        obj.insert("status".into(), Value::String("completed".into()));
    }
    if is_async {
        obj.insert("async".into(), Value::Bool(true));
    }
    Value::Object(obj)
}

fn lower_messages(
    request: &TextRequest,
    messages: &[Message],
    adapter: &dyn ProviderAdapter,
    custom: &BTreeMap<String, CustomToolSpec>,
    mut lower_tool_changes: Option<&mut ToolChangeLowerer<'_>>,
    input: &mut Vec<Value>,
) -> Result<()> {
    let key = request.model.metadata_key();
    let rejects_pending_commentary = crate::protocols::shared::served_by_meta(request);
    let async_enabled = async_tools_enabled(request, adapter.supports_async_tools());
    let running_calls: HashSet<&str> = if async_enabled {
        messages
            .iter()
            .filter_map(|m| match m {
                Message::Tool(tm) => Some(tm.content.as_slice()),
                _ => None,
            })
            .flatten()
            .filter(|p| p.running == Some(true))
            .map(|p| p.id.as_str())
            .collect()
    } else {
        HashSet::new()
    };

    for message in messages {
        match message {
            Message::System(sys) => {
                if let Some(eff) = effort_update(message) {
                    // Consecutive updates are rejected, so a newer one replaces its predecessor.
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
                    && let Some(lower) = lower_tool_changes.as_deref_mut()
                {
                    input.extend(lower(changes)?);
                    if sys.content.is_empty() {
                        continue;
                    }
                }
                let text = join_text(sys.content.iter().map(|p| p.text.as_str()));
                input.push(json!({
                    "type": "message",
                    "role": "developer",
                    "content": text,
                }));
            }
            Message::User(user) => {
                let meta = decode_message_metadata(user.native.as_ref(), key)?;
                let mut content = Vec::with_capacity(user.content.len());
                for part in &user.content {
                    match part {
                        UserContentPart::Text(t) => {
                            content.push(json!({ "type": "input_text", "text": t.text }));
                        }
                        UserContentPart::Media(m) => {
                            content.push(lower_media(m, request, adapter)?);
                        }
                    }
                }
                if !content.is_empty() {
                    let mut obj = Map::new();
                    obj.insert("type".into(), Value::String("message".into()));
                    obj.insert("role".into(), Value::String("user".into()));
                    obj.insert("content".into(), Value::Array(content));
                    if let Some(id) = meta.item_id {
                        obj.insert("id".into(), Value::String(id.to_owned()));
                    }
                    if let Some(status) = meta.status {
                        obj.insert("status".into(), Value::String(status.to_owned()));
                    }
                    input.push(Value::Object(obj));
                }
            }
            Message::Assistant(assistant) => {
                let meta = decode_message_metadata(assistant.native.as_ref(), key)?;
                let mut text_buf: Vec<&TextPart> = Vec::new();
                let mut reasoning_indices: BTreeMap<String, usize> = BTreeMap::new();
                let mut hosted_seen: BTreeSet<String> = BTreeSet::new();
                let mut called_tool = false;

                let flush_text = |buf: &mut Vec<&TextPart>, out: &mut Vec<Value>, called: bool| {
                    if buf.is_empty() {
                        return;
                    }
                    struct Group<'a> {
                        id: Option<&'a str>,
                        phase: Option<Option<&'a str>>,
                        parts: Vec<&'a TextPart>,
                    }
                    let mut groups: Vec<Group<'_>> = Vec::new();
                    for part in buf.drain(..) {
                        let id = valid_item_id(part.native.as_ref(), key).or(meta.item_id);
                        let declared = part
                            .native
                            .as_ref()
                            .and_then(|m| m.get(key))
                            .and_then(|m| valid_phase(m.get("phase")))
                            .or(meta.phase);
                        let phase = if called
                            && declared == Some(Some("commentary"))
                            && rejects_pending_commentary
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
                            obj.insert("id".into(), Value::String(id.to_owned()));
                        }
                        obj.insert("role".into(), Value::String("assistant".into()));
                        obj.insert("status".into(), Value::String("completed".into()));
                        obj.insert(
                            "content".into(),
                            Value::Array(
                                group
                                    .parts
                                    .iter()
                                    .map(|p| json!({ "type": "output_text", "text": p.text }))
                                    .collect(),
                            ),
                        );
                        if let Some(phase) = group.phase {
                            obj.insert(
                                "phase".into(),
                                match phase {
                                    Some(p) => Value::String(p.to_owned()),
                                    None => Value::Null,
                                },
                            );
                        }
                        out.push(Value::Object(obj));
                    }
                };

                for part in &assistant.content {
                    match part {
                        AssistantContentPart::Text(t) => text_buf.push(t),
                        AssistantContentPart::Reasoning(r) => {
                            flush_text(&mut text_buf, input, called_tool);
                            if let Some(item) = lower_reasoning(r, key) {
                                if let Some(id) = item.get("id").and_then(Value::as_str)
                                    && let Some(&idx) = reasoning_indices.get(id)
                                    && let Some(existing) = input[idx].as_object_mut()
                                {
                                    if let Some(new_sum) =
                                        item.get("summary").and_then(Value::as_array)
                                        && let Some(dst_sum) = existing
                                            .get_mut("summary")
                                            .and_then(Value::as_array_mut)
                                    {
                                        dst_sum.extend(new_sum.iter().cloned());
                                    }
                                    if let Some(Value::String(enc)) = item.get("encrypted_content")
                                    {
                                        existing.insert(
                                            "encrypted_content".into(),
                                            Value::String(enc.clone()),
                                        );
                                    }
                                    continue;
                                }
                                if let Some(id) = item.get("id").and_then(Value::as_str) {
                                    reasoning_indices.insert(id.to_owned(), input.len());
                                }
                                input.push(Value::Object(item));
                            }
                        }
                        AssistantContentPart::ToolCall(call) => {
                            flush_text(&mut text_buf, input, called_tool);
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
                            input.push(lower_tool_call_item(call, key, spec, is_async));
                            called_tool = true;
                        }
                        AssistantContentPart::ToolResult(res)
                            if res.provider_executed == Some(true) =>
                        {
                            flush_text(&mut text_buf, input, called_tool);
                            let id = valid_item_id(res.native.as_ref(), key);
                            let hosted = match &res.result {
                                ToolResultValue::Json { value } => {
                                    if value.as_object().is_some_and(is_common_hosted_item) {
                                        Some(value.clone())
                                    } else {
                                        adapter.restore_hosted_tool_item(value)
                                    }
                                }
                                _ => None,
                            };
                            if let (Some(id), Some(hosted_val)) = (id, hosted)
                                && hosted_val.get("id").and_then(Value::as_str) == Some(id)
                            {
                                if hosted_seen.insert(id.to_owned()) {
                                    input.push(hosted_val);
                                }
                                continue;
                            }
                            let content = match &res.result {
                                ToolResultValue::Content { value } => value
                                    .iter()
                                    .map(|item| {
                                        lower_tool_result_content_item(item, request, adapter)
                                    })
                                    .collect::<Result<Vec<_>>>()?,
                                _ => vec![
                                    json!({ "type": "input_text", "text": tool_result_text(res) }),
                                ],
                            };
                            input.push(json!({
                                "type": "message",
                                "role": "user",
                                "content": content,
                            }));
                        }
                        AssistantContentPart::Media(m) => {
                            flush_text(&mut text_buf, input, called_tool);
                            input.push(json!({
                                "type": "message",
                                "role": "user",
                                "content": [lower_media(m, request, adapter)?],
                            }));
                        }
                        AssistantContentPart::Compaction(c) => {
                            flush_text(&mut text_buf, input, called_tool);
                            let provider_matches = c
                                .provider
                                .as_deref()
                                .is_some_and(|p| p == request.model.provider());
                            let Some(encrypted) = c.encrypted_data().filter(|_| provider_matches)
                            else {
                                return Err(AiError::invalid_request(
                                    "Compaction state must be replayed to its originating provider and API",
                                ));
                            };
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String("compaction".into()));
                            if let Some(id) = &c.id {
                                obj.insert("id".into(), Value::String(id.clone()));
                            }
                            obj.insert(
                                "encrypted_content".into(),
                                Value::String(encrypted.to_owned()),
                            );
                            input.push(Value::Object(obj));
                        }
                        _ => {
                            return Err(AiError::invalid_request(format!(
                                "{} assistant messages only support text, reasoning, tool-call, tool-result, and media content for now",
                                adapter.name()
                            )));
                        }
                    }
                }
                flush_text(&mut text_buf, input, called_tool);
            }
            Message::Tool(tool_msg) => {
                for part in &tool_msg.content {
                    // An async call's running result has no output until its final result arrives.
                    if part.running == Some(true) {
                        continue;
                    }
                    let is_custom = part.namespace.is_none() && custom.contains_key(&part.name);
                    input.push(json!({
                        "type": if is_custom { "custom_tool_call_output" } else { "function_call_output" },
                        "call_id": part.id,
                        "output": lower_tool_result_output(part, request, adapter)?,
                    }));
                }
            }
        }
    }
    Ok(())
}

// =============================================================================
// Streaming Parser State Machine
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SummaryStatus {
    Active,
    CanConclude,
    Concluded,
}

#[derive(Debug, Default)]
struct ReasoningStreamItem {
    encrypted_content: Option<String>,
    summary_parts: BTreeMap<u64, SummaryStatus>,
    text: ReasoningText,
}

#[derive(Debug, Clone)]
enum ToolCallKind {
    Function,
    Custom { header: Option<String> },
}

#[derive(Debug, Clone)]
struct OpenTool {
    id: String,
    name: String,
    namespace: Option<String>,
    input: String,
    kind: ToolCallKind,
    native: Option<NativeMetadata>,
}

struct ActiveMessage {
    id: String,
    phase: Option<Option<String>>,
}

pub struct ParserState {
    adapter: Arc<dyn ProviderAdapter>,
    api_name: String,
    provider: ProviderId,
    metadata_key: String,
    custom_tools: BTreeMap<String, CustomToolSpec>,
    output_items: BTreeMap<u64, String>,
    /// The slot each item id was opened in, including ids a later item replaced there.
    item_slots: BTreeMap<String, u64>,
    completed_compactions: BTreeSet<String>,
    #[cfg(feature = "meta")]
    pub(crate) completed_items: BTreeSet<String>,
    active_message: Option<ActiveMessage>,
    open_texts: Vec<String>,
    reasoning_items: BTreeMap<String, ReasoningStreamItem>,
    open_reasonings: Vec<String>,
    tools: BTreeMap<String, OpenTool>,
    tool_order: Vec<String>,
    has_function_call: bool,
    refused: bool,
    started: bool,
    finished: bool,
}

/// Newtype so `Option<BorrowedStr<'a>>` borrows unescaped JSON strings; `serde_derive` only
/// specializes `#[serde(borrow)]` on a direct `Cow<'a, str>` field, not `Option<Cow<'a, str>>`.
#[derive(serde::Deserialize)]
struct BorrowedStr<'a>(#[serde(borrow)] Cow<'a, str>);

#[derive(serde::Deserialize)]
struct DeltaFrame<'a> {
    #[serde(rename = "type", borrow)]
    event_type: Cow<'a, str>,
    #[serde(default, borrow)]
    item_id: Option<BorrowedStr<'a>>,
    #[serde(default)]
    output_index: Option<u64>,
    #[serde(default)]
    summary_index: Option<u64>,
    #[serde(default)]
    content_index: Option<u64>,
    #[serde(default, borrow)]
    delta: Option<BorrowedStr<'a>>,
}

fn remove_id(list: &mut Vec<String>, id: &str) -> bool {
    if let Some(pos) = list.iter().position(|x| x == id) {
        list.remove(pos);
        true
    } else {
        false
    }
}

impl ParserState {
    pub(crate) fn new(request: &TextRequest, adapter: Arc<dyn ProviderAdapter>) -> Self {
        Self {
            adapter,
            api_name: request.model.api().name().to_owned(),
            provider: request.model.provider().to_owned(),
            metadata_key: request.model.metadata_key().to_owned(),
            custom_tools: openai_freeform::tools(request),
            output_items: BTreeMap::new(),
            item_slots: BTreeMap::new(),
            completed_compactions: BTreeSet::new(),
            #[cfg(feature = "meta")]
            completed_items: BTreeSet::new(),
            active_message: None,
            open_texts: Vec::new(),
            reasoning_items: BTreeMap::new(),
            open_reasonings: Vec::new(),
            tools: BTreeMap::new(),
            tool_order: Vec::new(),
            has_function_call: false,
            refused: false,
            started: false,
            finished: false,
        }
    }

    #[cfg(feature = "meta")]
    pub(crate) fn metadata_key(&self) -> &str {
        &self.metadata_key
    }

    #[cfg(feature = "meta")]
    pub(crate) fn output_item_id(&self, index: usize) -> Option<&str> {
        self.output_items.get(&(index as u64)).map(String::as_str)
    }

    /// The id open in an output slot. A gateway can put several items in one
    /// slot, so an id opened in that slot names its own item.
    fn slot_item_id(&self, id: Option<&str>, output_index: Option<u64>) -> Option<&String> {
        let output_index = output_index?;
        if id
            .filter(|id| !id.is_empty())
            .and_then(|id| self.item_slots.get(id))
            == Some(&output_index)
        {
            return None;
        }
        self.output_items.get(&output_index)
    }

    #[cfg(any(feature = "alibaba", feature = "meta"))]
    pub(crate) fn normalize_event(&self, event: &mut Map<String, Value>) -> Result<()> {
        let output_index = event.get("output_index").and_then(Value::as_u64);
        if let Some(id) = event.get("item_id").and_then(Value::as_str)
            && let Some(mapped) = self.slot_item_id(Some(id), output_index)
        {
            event.insert("item_id".into(), Value::String(mapped.clone()));
        }
        let is_added =
            event.get("type").and_then(Value::as_str) == Some("response.output_item.added");
        if let Some(Value::Object(item)) = event.get_mut("item") {
            let resolved_id =
                self.resolve_item_id(item, item_resolution_index(is_added, item, output_index))?;
            item.insert("id".into(), Value::String(resolved_id));
        }
        Ok(())
    }

    #[cfg(feature = "meta")]
    pub(crate) fn step_default(
        &mut self,
        event: &Map<String, Value>,
        raw_str: &str,
    ) -> Result<Vec<StreamEvent>> {
        self.step(&Value::Object(event.clone()), raw_str)
    }

    #[cfg(feature = "meta")]
    pub(crate) fn handle_output_item_done(
        &mut self,
        item: &Map<String, Value>,
        item_id: &str,
    ) -> Result<Vec<StreamEvent>> {
        let mut events = Vec::new();
        self.on_output_item_done(item, item_id, &mut events)?;
        if !events.is_empty() {
            self.started = true;
        }
        Ok(events)
    }

    fn meta(&self, fields: Map<String, Value>) -> NativeMetadata {
        let mut m = NativeMetadata::new();
        m.insert(self.metadata_key.clone(), fields);
        m
    }

    fn item_meta(&self, item_id: &str, phase: Option<&Option<String>>) -> NativeMetadata {
        let mut inner = Map::new();
        inner.insert("itemId".into(), Value::String(item_id.to_owned()));
        if let Some(p) = phase {
            inner.insert(
                "phase".into(),
                match p {
                    Some(s) => Value::String(s.clone()),
                    None => Value::Null,
                },
            );
        }
        self.meta(inner)
    }

    fn reasoning_meta(&self, item_id: &str, encrypted: Option<&str>) -> NativeMetadata {
        let mut inner = Map::new();
        inner.insert("itemId".into(), Value::String(item_id.to_owned()));
        inner.insert(
            "reasoningEncryptedContent".into(),
            encrypted.map_or(Value::Null, |s| Value::String(s.to_owned())),
        );
        self.meta(inner)
    }

    fn call_meta(&self, item_id: &str, is_custom: bool, is_async: bool) -> NativeMetadata {
        let mut inner = Map::new();
        inner.insert("itemId".into(), Value::String(item_id.to_owned()));
        if is_custom {
            inner.insert("custom".into(), Value::Bool(true));
        }
        if is_async {
            inner.insert("async".into(), Value::Bool(true));
        }
        self.meta(inner)
    }

    fn resolve_item_id(
        &self,
        item: &Map<String, Value>,
        output_index: Option<u64>,
    ) -> Result<String> {
        if let Some(existing) =
            self.slot_item_id(item.get("id").and_then(Value::as_str), output_index)
        {
            return Ok(existing.clone());
        }
        if let Some(raw_id) = item.get("id") {
            if let Some(id) = raw_id.as_str() {
                return Ok(id.to_owned());
            }
            if !raw_id.is_null() {
                return Err(AiError::invalid_output(
                    self.adapter.id(),
                    "Output item `id` must be a string",
                    None,
                ));
            }
        }
        let prefix = match item.get("type").and_then(Value::as_str).unwrap_or("item") {
            "message" => "msg",
            "reasoning" => "rs",
            "function_call" => "fc",
            "custom_tool_call" => "ctc",
            "compaction" => "cmp",
            _ => "item",
        };
        Ok(mint_item_id(prefix))
    }

    fn route_item_id(&self, obj: &Map<String, Value>) -> Result<Option<String>> {
        let Some(raw) = obj.get("item_id") else {
            return Ok(None);
        };
        // Kept strict: `item_id` on item-scoped events must be a string, never null/non-string.
        let Some(raw_item_id) = raw.as_str() else {
            return Err(AiError::invalid_output(
                self.adapter.id(),
                "Stream event `item_id` must be a string",
                None,
            ));
        };
        if let Some(mapped) = self.slot_item_id(
            Some(raw_item_id),
            obj.get("output_index").and_then(Value::as_u64),
        ) {
            return Ok(Some(mapped.clone()));
        }
        Ok(Some(raw_item_id.to_owned()))
    }

    fn require_item_id(
        &self,
        obj: &Map<String, Value>,
        ev_type: &str,
        raw_str: &str,
    ) -> Result<String> {
        self.route_item_id(obj)?.ok_or_else(|| {
            AiError::invalid_output(
                self.adapter.id(),
                format!("{ev_type} is missing item_id"),
                Some(raw_str.to_owned()),
            )
        })
    }

    /// Fast path for high-frequency token/reasoning/argument delta frames: borrows `Cow<'_, str>`
    /// directly from `trimmed` without materializing a `serde_json::Value` tree.
    fn try_step_delta_fast(&mut self, trimmed: &str) -> Option<Result<Vec<StreamEvent>>> {
        let frame: DeltaFrame<'_> = serde_json::from_str(trimmed).ok()?;
        let event_type = frame.event_type.as_ref();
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
            return Some(Err(AiError::invalid_output(
                self.adapter.id(),
                format!("Provider emitted {event_type} after the terminal event"),
                Some(trimmed.to_owned()),
            )));
        }
        let Some(raw_item_id) = frame.item_id.as_ref().map(|s| s.0.as_ref()) else {
            return Some(Err(AiError::invalid_output(
                self.adapter.id(),
                format!("{event_type} is missing item_id"),
                Some(trimmed.to_owned()),
            )));
        };
        let item_id: Cow<'_, str> = match self.slot_item_id(Some(raw_item_id), frame.output_index) {
            Some(mapped) if mapped != raw_item_id => Cow::Owned(mapped.clone()),
            _ => Cow::Borrowed(raw_item_id),
        };
        let delta = frame.delta.map(|s| s.0);

        let mut events = Vec::with_capacity(2);
        match event_type {
            "response.output_text.delta" => {
                if let Some(delta) = delta
                    && !delta.is_empty()
                {
                    self.emit_text_delta_owned(&item_id, delta.into_owned(), &mut events);
                }
            }
            "response.reasoning.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta" => {
                if let Some(delta) = delta.as_deref() {
                    let channel = if event_type == "response.reasoning_text.delta" {
                        Channel::Raw(frame.content_index.unwrap_or(0))
                    } else {
                        Channel::Summary(frame.summary_index.unwrap_or(0))
                    };
                    self.on_reasoning_text(&item_id, channel, delta, false, &mut events);
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(delta) = delta
                    && !delta.is_empty()
                    && let Some(tool) = self.tools.get_mut(item_id.as_ref())
                {
                    tool.input.push_str(&delta);
                    events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                        id: tool.id.clone(),
                        name: tool.name.clone(),
                        namespace: tool.namespace.clone(),
                        text: delta.into_owned(),
                    }));
                }
            }
            "response.custom_tool_call_input.delta" => {
                let raw_delta = delta.as_deref().unwrap_or("");
                let escaped = openai_freeform::stream_delta(raw_delta);
                if !escaped.is_empty()
                    && let Some(tool) = self.tools.get_mut(item_id.as_ref())
                {
                    tool.input.push_str(&escaped);
                    events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                        id: tool.id.clone(),
                        name: tool.name.clone(),
                        namespace: tool.namespace.clone(),
                        text: escaped,
                    }));
                }
            }
            _ => return None,
        }
        if !events.is_empty() {
            self.started = true;
        }
        Some(Ok(events))
    }

    /// Parse and step a single raw SSE or WebSocket JSON frame.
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
            AiError::invalid_output(
                self.api_name.as_str(),
                format!("Invalid {} stream event: {err}", self.adapter.name()),
                Some(raw_frame.to_owned()),
            )
        })?;
        if parsed.is_null() {
            return Ok(Vec::new());
        }
        let mut events = self.step(&parsed, raw_frame)?;
        if include_raw {
            events.insert(0, StreamEvent::Raw(RawEvent { data: parsed }));
        }
        Ok(events)
    }

    fn step(&mut self, raw: &Value, raw_str: &str) -> Result<Vec<StreamEvent>> {
        if raw.is_null() {
            return Ok(Vec::new());
        }
        let Some(obj) = raw.as_object() else {
            return Err(AiError::invalid_output(
                self.api_name.as_str(),
                format!(
                    "Invalid {} stream event: expected object",
                    self.adapter.name()
                ),
                Some(raw_str.to_owned()),
            ));
        };

        // Untyped frames: gateways inject keep-alives without `type`, or error frames with `error`.
        let ev_type = match obj.get("type") {
            None => {
                if obj.get("error").is_some_and(|v| !v.is_null()) {
                    "error"
                } else {
                    return Ok(Vec::new());
                }
            }
            Some(Value::String(s)) => s.as_str(),
            Some(_) => {
                return Err(AiError::invalid_output(
                    self.api_name.as_str(),
                    format!(
                        "Invalid {} stream event: `type` must be a string",
                        self.adapter.name()
                    ),
                    Some(raw_str.to_owned()),
                ));
            }
        };

        if self.finished {
            return Err(AiError::invalid_output(
                self.adapter.id(),
                format!("Provider emitted {ev_type} after the terminal event"),
                Some(raw_str.to_owned()),
            ));
        }

        let mut events = Vec::new();
        match ev_type {
            "response.output_item.added" => {
                if let Some(item) = obj.get("item").and_then(Value::as_object) {
                    let output_index = obj.get("output_index").and_then(Value::as_u64);
                    let item_id = self
                        .resolve_item_id(item, item_resolution_index(true, item, output_index))?;
                    if item.get("type").and_then(Value::as_str) == Some("reasoning")
                        && !self.reasoning_items.contains_key(&item_id)
                        && !self.open_reasonings.is_empty()
                    {
                        return Err(AiError::invalid_output(
                            self.adapter.id(),
                            "response.output_item.added started reasoning before the previous item ended",
                            None,
                        ));
                    }
                    if let Some(idx) = output_index {
                        self.output_items.insert(idx, item_id.clone());
                        self.item_slots.insert(item_id.clone(), idx);
                    }
                    self.on_output_item_added(item, &item_id, &mut events);
                }
            }
            "response.output_text.delta" => {
                let item_id = self.require_item_id(obj, ev_type, raw_str)?;
                if let Some(delta) = obj.get("delta").and_then(Value::as_str) {
                    self.emit_text_delta(&item_id, delta, &mut events);
                }
            }
            "response.output_text.done" => {
                let item_id = self.require_item_id(obj, ev_type, raw_str)?;
                self.on_output_text_done(
                    &item_id,
                    obj.get("text").and_then(Value::as_str),
                    &mut events,
                );
            }
            "response.refusal.delta" | "response.refusal.done" => {
                let item_id = self.route_item_id(obj)?;
                let value = if ev_type == "response.refusal.delta" {
                    obj.get("delta").and_then(Value::as_str)
                } else {
                    obj.get("refusal").and_then(Value::as_str)
                };
                let (Some(item_id), Some(text)) = (item_id, value) else {
                    return Err(AiError::invalid_output(
                        self.adapter.id(),
                        format!("{ev_type} is malformed"),
                        Some(raw_str.to_owned()),
                    ));
                };
                if self
                    .active_message
                    .as_ref()
                    .is_some_and(|m| m.id == item_id)
                    && !text.is_empty()
                {
                    self.started = true;
                    self.refused = true;
                }
                if ev_type == "response.refusal.delta" {
                    self.emit_text_delta(&item_id, text, &mut events);
                } else {
                    self.on_output_text_done(&item_id, Some(text), &mut events);
                }
            }
            "response.reasoning.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning.done"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.done" => {
                let item_id = self.require_item_id(obj, ev_type, raw_str)?;
                let done = ev_type.ends_with(".done");
                if let Some(text) = obj
                    .get(if done { "text" } else { "delta" })
                    .and_then(Value::as_str)
                {
                    let channel = Channel::from_event(ev_type, obj);
                    self.on_reasoning_text(&item_id, channel, text, done, &mut events);
                }
            }
            "response.reasoning_summary_part.added" => {
                let item_id = self.require_item_id(obj, ev_type, raw_str)?;
                if let Some(summary_idx) = obj.get("summary_index").and_then(Value::as_u64) {
                    self.start_reasoning_summary_part(&item_id, summary_idx, &mut events);
                }
            }
            "response.reasoning_summary_part.done" => {
                let item_id = self.require_item_id(obj, ev_type, raw_str)?;
                if let Some(summary_idx) = obj.get("summary_index").and_then(Value::as_u64)
                    && let Some(item) = self.reasoning_items.get_mut(&item_id)
                    && item.summary_parts.get(&summary_idx) == Some(&SummaryStatus::Active)
                {
                    item.summary_parts
                        .insert(summary_idx, SummaryStatus::CanConclude);
                }
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                let item_id = self.require_item_id(obj, ev_type, raw_str)?;
                self.on_function_call_args(&item_id, ev_type, obj, &mut events);
            }
            "response.custom_tool_call_input.delta" => {
                let item_id = self.require_item_id(obj, ev_type, raw_str)?;
                let raw_delta = obj.get("delta").and_then(Value::as_str).unwrap_or("");
                let escaped = openai_freeform::stream_delta(raw_delta);
                if !escaped.is_empty()
                    && let Some(tool) = self.tools.get_mut(&item_id)
                {
                    tool.input.push_str(&escaped);
                    events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                        id: tool.id.clone(),
                        name: tool.name.clone(),
                        namespace: tool.namespace.clone(),
                        text: escaped,
                    }));
                }
            }
            "response.output_item.done" => {
                if let Some(item) = obj.get("item").and_then(Value::as_object) {
                    let output_index = obj.get("output_index").and_then(Value::as_u64);
                    let item_id = self.resolve_item_id(item, output_index)?;
                    self.on_output_item_done(item, &item_id, &mut events)?;
                }
            }
            "response.completed" | "response.incomplete" => {
                self.on_response_finish(ev_type, obj, raw, &mut events)?;
            }
            "response.failed" => {
                self.finished = true;
                return Err(provider_failure(
                    obj,
                    &format!("{} response failed", self.adapter.name()),
                    raw_str,
                ));
            }
            "error" => {
                self.finished = true;
                return Err(provider_failure(
                    obj,
                    &format!("{} stream error", self.adapter.name()),
                    raw_str,
                ));
            }
            _ => {}
        }
        if !events.is_empty() && !self.finished {
            self.started = true;
        }
        Ok(events)
    }

    fn emit_text_delta(&mut self, item_id: &str, delta: &str, events: &mut Vec<StreamEvent>) {
        if !delta.is_empty() {
            self.emit_text_delta_owned(item_id, delta.to_owned(), events);
        }
    }

    fn emit_text_delta_owned(
        &mut self,
        item_id: &str,
        delta: String,
        events: &mut Vec<StreamEvent>,
    ) {
        let Some(active) = &self.active_message else {
            return;
        };
        if active.id != item_id {
            return;
        }
        if !self.open_texts.iter().any(|id| id == item_id) {
            let meta = self.item_meta(item_id, active.phase.as_ref());
            self.open_texts.push(item_id.to_owned());
            events.push(StreamEvent::TextStart(TextStartEvent {
                id: item_id.to_owned(),
                native: Some(meta),
            }));
        }
        events.push(StreamEvent::TextDelta(TextDeltaEvent {
            id: item_id.to_owned(),
            text: delta,
            native: None,
        }));
    }

    fn on_output_text_done(
        &mut self,
        item_id: &str,
        text: Option<&str>,
        events: &mut Vec<StreamEvent>,
    ) {
        if self
            .active_message
            .as_ref()
            .is_some_and(|m| m.id == item_id)
        {
            if !self.open_texts.iter().any(|id| id == item_id)
                && let Some(t) = text
            {
                self.emit_text_delta(item_id, t, events);
            }
        } else if remove_id(&mut self.open_texts, item_id) {
            events.push(StreamEvent::TextEnd(TextEndEvent {
                id: item_id.to_owned(),
                text: None,
                native: None,
            }));
        }
    }

    fn on_output_item_added(
        &mut self,
        item: &Map<String, Value>,
        item_id: &str,
        events: &mut Vec<StreamEvent>,
    ) {
        let Some(item_type) = item.get("type").and_then(Value::as_str) else {
            return;
        };
        match item_type {
            "message" => {
                let phase = valid_phase(item.get("phase")).map(|p| p.map(str::to_owned));
                let to_close: Vec<String> = self
                    .open_texts
                    .iter()
                    .filter(|id| id.as_str() != item_id)
                    .cloned()
                    .collect();
                for id in to_close {
                    remove_id(&mut self.open_texts, &id);
                    let open_phase = self
                        .active_message
                        .as_ref()
                        .filter(|m| m.id == id)
                        .and_then(|m| m.phase.as_ref());
                    let meta = self.item_meta(&id, open_phase);
                    events.push(StreamEvent::TextEnd(TextEndEvent {
                        id,
                        text: None,
                        native: Some(meta),
                    }));
                }
                let next_phase = match phase {
                    Some(p) => Some(p),
                    None if self
                        .active_message
                        .as_ref()
                        .is_some_and(|m| m.id == item_id) =>
                    {
                        self.active_message.as_ref().and_then(|m| m.phase.clone())
                    }
                    None => None,
                };
                self.active_message = Some(ActiveMessage {
                    id: item_id.to_owned(),
                    phase: next_phase,
                });
            }
            "reasoning" => {
                if self.reasoning_items.contains_key(item_id) {
                    return;
                }
                let encrypted = item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let block_id = format!("{item_id}:0");
                let meta = self.reasoning_meta(item_id, encrypted.as_deref());
                self.open_reasonings.push(block_id.clone());
                events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                    id: block_id,
                    native: Some(meta),
                }));
                let mut summary_parts = BTreeMap::new();
                summary_parts.insert(0, SummaryStatus::Active);
                self.reasoning_items.insert(
                    item_id.to_owned(),
                    ReasoningStreamItem {
                        encrypted_content: encrypted,
                        summary_parts,
                        text: ReasoningText::default(),
                    },
                );
            }
            "function_call" | "custom_tool_call" => {
                let Some(call_id) = item.get("call_id").and_then(Value::as_str) else {
                    return;
                };
                if self.tools.contains_key(item_id) {
                    return;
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
                let meta = Some(self.call_meta(item_id, is_custom, is_async));
                events.push(StreamEvent::ToolInputStart(ToolInputStartEvent {
                    id: call_id.to_owned(),
                    name: name.clone(),
                    namespace: namespace.clone(),
                    provider_executed: None,
                    native: meta.clone(),
                }));
                let initial_input = if is_custom {
                    let raw = item.get("input").and_then(Value::as_str).unwrap_or("");
                    let opened = openai_freeform::stream_start(self.custom_tools.get(&name), raw);
                    if !opened.is_empty() {
                        events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                            id: call_id.to_owned(),
                            name: name.clone(),
                            namespace: namespace.clone(),
                            text: opened.clone(),
                        }));
                    }
                    opened
                } else {
                    item.get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned()
                };
                self.tool_order.push(item_id.to_owned());
                self.tools.insert(
                    item_id.to_owned(),
                    OpenTool {
                        id: call_id.to_owned(),
                        name,
                        namespace,
                        input: initial_input,
                        kind: if is_custom {
                            ToolCallKind::Custom { header: None }
                        } else {
                            ToolCallKind::Function
                        },
                        native: meta,
                    },
                );
            }
            _ => {}
        }
    }

    fn start_reasoning_summary_part(
        &mut self,
        item_id: &str,
        index: u64,
        events: &mut Vec<StreamEvent>,
    ) {
        let Some(item) = self.reasoning_items.get_mut(item_id) else {
            return;
        };
        if index == 0 || item.summary_parts.contains_key(&index) {
            return;
        }
        let to_close: Vec<u64> = item
            .summary_parts
            .iter()
            .filter(|&(_, &s)| s != SummaryStatus::Concluded)
            .map(|(&idx, _)| idx)
            .collect();
        let encrypted = item.encrypted_content.clone();
        let mut correction = item.text.split();

        for idx in &to_close {
            let block_id = format!("{item_id}:{idx}");
            if remove_id(&mut self.open_reasonings, &block_id) {
                let mut inner = Map::new();
                inner.insert("itemId".into(), Value::String(item_id.to_owned()));
                events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                    id: block_id,
                    text: correction.take(),
                    native: Some(self.meta(inner)),
                }));
            }
        }

        let new_block_id = format!("{item_id}:{index}");
        let meta = self.reasoning_meta(item_id, encrypted.as_deref());
        self.open_reasonings.push(new_block_id.clone());
        events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
            id: new_block_id,
            native: Some(meta),
        }));

        if let Some(item) = self.reasoning_items.get_mut(item_id) {
            for idx in to_close {
                item.summary_parts.insert(idx, SummaryStatus::Concluded);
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
        self.start_reasoning_summary_part(item_id, index, events);
        let Some(item) = self.reasoning_items.get_mut(item_id) else {
            return;
        };
        if item.summary_parts.get(&index) == Some(&SummaryStatus::Concluded)
            || !item.text.push(channel, text, done)
            || text.is_empty()
        {
            return;
        }
        let block_id = format!("{item_id}:{index}");
        if !self.open_reasonings.iter().any(|id| id == &block_id) {
            self.open_reasonings.push(block_id.clone());
            events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                id: block_id.clone(),
                native: None,
            }));
        }
        events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
            id: block_id,
            text: text.to_owned(),
            native: None,
        }));
    }

    fn on_function_call_args(
        &mut self,
        item_id: &str,
        ev_type: &str,
        obj: &Map<String, Value>,
        events: &mut Vec<StreamEvent>,
    ) {
        let Some(tool) = self.tools.get_mut(item_id) else {
            return;
        };
        if ev_type == "response.function_call_arguments.done" {
            let Some(final_args) = obj.get("arguments").and_then(Value::as_str) else {
                return;
            };
            if !final_args.starts_with(&tool.input) {
                tool.input = final_args.to_owned();
                return;
            }
            let suffix = &final_args[tool.input.len()..];
            if !suffix.is_empty() {
                tool.input.push_str(suffix);
                events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                    id: tool.id.clone(),
                    name: tool.name.clone(),
                    namespace: tool.namespace.clone(),
                    text: suffix.to_owned(),
                }));
            }
        } else if let Some(delta) = obj.get("delta").and_then(Value::as_str)
            && !delta.is_empty()
        {
            tool.input.push_str(delta);
            events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                id: tool.id.clone(),
                name: tool.name.clone(),
                namespace: tool.namespace.clone(),
                text: delta.to_owned(),
            }));
        }
    }

    fn finish_open_tool(
        &mut self,
        item_id: &str,
        final_override: Option<&str>,
        events: &mut Vec<StreamEvent>,
    ) {
        let Some(mut tool) = self.tools.remove(item_id) else {
            return;
        };
        self.tool_order.retain(|k| k != item_id);
        if let ToolCallKind::Custom { header: slot } = &mut tool.kind {
            let spec = self.custom_tools.get(&tool.name);
            let closed = format!("{}{}", tool.input, openai_freeform::STREAM_END);
            let streamed = serde_json::from_str::<Value>(&closed).ok().and_then(|v| {
                v.as_object()
                    .and_then(|o| o.get(openai_freeform::field_name(spec)))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
            if let Some(final_raw) = final_override
                && streamed.as_deref() != Some(final_raw)
            {
                let (parsed, parsed_header) = openai_freeform::parse(spec, final_raw);
                tool.input = parsed;
                *slot = parsed_header;
            } else {
                events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                    id: tool.id.clone(),
                    name: tool.name.clone(),
                    namespace: tool.namespace.clone(),
                    text: openai_freeform::STREAM_END.to_owned(),
                }));
                if let Some(raw) = streamed {
                    let (parsed, parsed_header) = openai_freeform::parse(spec, &raw);
                    tool.input = parsed;
                    *slot = parsed_header;
                } else {
                    tool.input = closed;
                }
            }
            if let Some(header) = slot.as_ref() {
                let meta = tool.native.get_or_insert_with(NativeMetadata::new);
                meta.entry(self.metadata_key.clone())
                    .or_default()
                    .insert("header".into(), Value::String(header.clone()));
            }
        } else if let Some(args) = final_override {
            tool.input = args.to_owned();
        }
        events.push(StreamEvent::ToolInputEnd(ToolInputEndEvent {
            id: tool.id.clone(),
            name: tool.name.clone(),
            namespace: tool.namespace.clone(),
            native: tool.native.clone(),
        }));
        let call_ev = tool_call_from_json_text(
            tool.id,
            tool.name,
            tool.namespace,
            tool.input,
            None,
            tool.native,
        );
        if matches!(
            call_ev,
            StreamEvent::ToolCall(_) | StreamEvent::ToolInputError(_)
        ) {
            self.has_function_call = true;
        }
        events.push(call_ev);
    }

    fn on_output_item_done(
        &mut self,
        item: &Map<String, Value>,
        item_id: &str,
        events: &mut Vec<StreamEvent>,
    ) -> Result<()> {
        let Some(item_type) = item.get("type").and_then(Value::as_str) else {
            return Ok(());
        };

        if self.adapter.handle_hosted_tools()
            && let Some(def) = self.adapter.hosted_tool_def(item_type)
        {
            let mut inner = Map::new();
            inner.insert("itemId".into(), Value::String(item_id.to_owned()));
            let native = Some(self.meta(inner));
            let input = (def.input)(item);
            let result = match self.adapter.hosted_tool_result(item_type, item)? {
                Some(custom) => custom,
                None => {
                    if let Some(err) = item.get("error").filter(|v| !v.is_null()) {
                        ToolResultValue::error_from_value(err.clone())
                    } else {
                        let mut item_with_id = item.clone();
                        item_with_id.insert("id".into(), Value::String(item_id.to_owned()));
                        ToolResultValue::Json {
                            value: Value::Object(item_with_id),
                        }
                    }
                }
            };
            events.push(StreamEvent::ToolCall(ToolCallEvent {
                id: item_id.to_owned(),
                name: def.name.to_owned(),
                namespace: None,
                input,
                provider_executed: Some(true),
                native: native.clone(),
            }));
            events.push(StreamEvent::ToolResult(ToolResultEvent {
                id: item_id.to_owned(),
                name: def.name.to_owned(),
                namespace: None,
                result,
                provider_executed: Some(true),
                native,
            }));
            return Ok(());
        }

        match item_type {
            "compaction" => {
                let Some(encrypted) = item.get("encrypted_content").and_then(Value::as_str) else {
                    return Err(AiError::invalid_output(
                        self.adapter.id(),
                        "Compaction output is missing its encrypted content",
                        None,
                    ));
                };
                if !self.completed_compactions.insert(item_id.to_owned()) {
                    return Ok(());
                }
                self.started = true;
                events.push(StreamEvent::Compaction(CompactionPart::encrypted(
                    self.provider.clone(),
                    Some(item_id.to_owned()),
                    encrypted,
                )));
            }
            "message" => {
                let active = self
                    .active_message
                    .as_ref()
                    .is_some_and(|m| m.id == item_id);
                let item_phase = valid_phase(item.get("phase")).map(|p| p.map(str::to_owned));
                let phase = match item_phase {
                    Some(p) => Some(p),
                    None if active => self.active_message.as_ref().and_then(|m| m.phase.clone()),
                    None => None,
                };
                let mut parts_text = String::new();
                let mut has_any = false;
                if let Some(arr) = item.get("content").and_then(Value::as_array) {
                    for part in arr {
                        let Some(po) = part.as_object() else {
                            continue;
                        };
                        match po.get("type").and_then(Value::as_str) {
                            Some("output_text") => {
                                if let Some(t) = po.get("text").and_then(Value::as_str) {
                                    parts_text.push_str(t);
                                    has_any = true;
                                }
                            }
                            Some("refusal") => {
                                if let Some(r) = po.get("refusal").and_then(Value::as_str) {
                                    if !r.is_empty() {
                                        self.refused = true;
                                    }
                                    parts_text.push_str(r);
                                    has_any = true;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let meta = self.item_meta(item_id, phase.as_ref());
                if has_any
                    && !parts_text.is_empty()
                    && !self.open_texts.iter().any(|id| id == item_id)
                {
                    self.open_texts.push(item_id.to_owned());
                    events.push(StreamEvent::TextStart(TextStartEvent {
                        id: item_id.to_owned(),
                        native: Some(meta.clone()),
                    }));
                }
                if remove_id(&mut self.open_texts, item_id) {
                    events.push(StreamEvent::TextEnd(TextEndEvent {
                        id: item_id.to_owned(),
                        text: has_any.then_some(parts_text),
                        native: Some(meta),
                    }));
                }
                if active {
                    self.active_message = None;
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
                let registered = self.tools.contains_key(item_id);
                if !registered {
                    let meta = Some(self.call_meta(item_id, is_custom, is_async));
                    events.push(StreamEvent::ToolInputStart(ToolInputStartEvent {
                        id: call_id.to_owned(),
                        name: name.to_owned(),
                        namespace: namespace.clone(),
                        provider_executed: None,
                        native: meta.clone(),
                    }));
                    self.tool_order.push(item_id.to_owned());
                    self.tools.insert(
                        item_id.to_owned(),
                        OpenTool {
                            id: call_id.to_owned(),
                            name: name.to_owned(),
                            namespace,
                            input: String::new(),
                            kind: if is_custom {
                                ToolCallKind::Custom { header: None }
                            } else {
                                ToolCallKind::Function
                            },
                            native: meta,
                        },
                    );
                }
                let final_override = if is_custom {
                    Some(item.get("input").and_then(Value::as_str).unwrap_or(""))
                } else {
                    item.get("arguments").and_then(Value::as_str)
                };
                self.finish_open_tool(item_id, final_override, events);
            }
            "reasoning" => {
                let meta = self.reasoning_meta(
                    item_id,
                    item.get("encrypted_content").and_then(Value::as_str),
                );
                let summary: Vec<Option<&str>> = item
                    .get("summary")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|p| {
                                p.as_object()
                                    .filter(|o| {
                                        o.get("type").and_then(Value::as_str)
                                            == Some("summary_text")
                                    })
                                    .and_then(|o| o.get("text"))
                                    .and_then(Value::as_str)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let content_texts: Vec<&str> = item
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|p| {
                                p.as_object()
                                    .filter(|o| {
                                        o.get("type").and_then(Value::as_str)
                                            == Some("reasoning_text")
                                    })
                                    .and_then(|o| o.get("text"))
                                    .and_then(Value::as_str)
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let summary_joined = {
                    let present: Vec<&str> = summary.iter().flatten().copied().collect();
                    present
                        .iter()
                        .any(|s| !s.is_empty())
                        .then(|| present.join("\n\n"))
                };
                let content_joined = content_texts
                    .iter()
                    .any(|s| !s.is_empty())
                    .then(|| content_texts.join("\n\n"));
                let item_text =
                    summary_joined.or_else(|| match self.reasoning_items.get(item_id) {
                        Some(item) => item.text.finish(content_joined),
                        None => content_joined,
                    });

                if let Some(ritem) = self.reasoning_items.remove(item_id) {
                    let count = ritem.summary_parts.len();
                    for (idx, status) in ritem.summary_parts {
                        if status == SummaryStatus::Concluded {
                            continue;
                        }
                        let block_id = format!("{item_id}:{idx}");
                        if remove_id(&mut self.open_reasonings, &block_id) {
                            let final_text = if count == 1 {
                                item_text.clone()
                            } else {
                                summary
                                    .get(idx as usize)
                                    .and_then(|opt| opt.map(str::to_owned))
                                    .filter(|s| !s.is_empty())
                                    .or_else(|| ritem.text.finish(None))
                            };
                            events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                                id: block_id,
                                text: final_text,
                                native: Some(meta.clone()),
                            }));
                        }
                    }
                } else {
                    events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                        id: item_id.to_owned(),
                        native: Some(meta.clone()),
                    }));
                    events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                        id: item_id.to_owned(),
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
        ev_type: &str,
        obj: &Map<String, Value>,
        raw_frame: &Value,
        events: &mut Vec<StreamEvent>,
    ) -> Result<()> {
        let resp_obj = obj.get("response").and_then(Value::as_object);
        let is_completed = ev_type == "response.completed";
        let incomplete_reason = resp_obj
            .and_then(|r| r.get("incomplete_details"))
            .and_then(Value::as_object)
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str);
        if is_completed {
            let finalize_tools =
                can_finalize_tools(map_finish_reason(true, incomplete_reason, false));
            let had_started = self.started;
            if let Some(outputs) = resp_obj
                .and_then(|r| r.get("output"))
                .and_then(Value::as_array)
            {
                for (index, item_val) in outputs.iter().enumerate() {
                    let Some(item) = item_val.as_object() else {
                        continue;
                    };
                    let item_id = self.resolve_item_id(item, Some(index as u64))?;
                    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                    if item_type == "compaction"
                        && had_started
                        && !self.completed_compactions.contains(&item_id)
                    {
                        return Err(AiError::invalid_output(
                            self.adapter.id(),
                            "Cannot recover a compaction checkpoint after output has been emitted",
                            None,
                        ));
                    }
                    let recoverable = item_type == "compaction"
                        || (finalize_tools
                            && matches!(item_type, "function_call" | "custom_tool_call")
                            && self.tools.contains_key(&item_id));
                    if recoverable {
                        self.on_output_item_done(item, &item_id, events)?;
                    }
                }
            }
            if finalize_tools {
                let remaining_ids: Vec<String> = self.tool_order.clone();
                for id in remaining_ids {
                    self.finish_open_tool(&id, None, events);
                }
            }
        }

        // Close any still-open reasoning and text blocks before finish.
        for id in std::mem::take(&mut self.open_reasonings) {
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
        for id in std::mem::take(&mut self.open_texts) {
            events.push(StreamEvent::TextEnd(TextEndEvent {
                id,
                text: None,
                native: None,
            }));
        }

        let mapped_reason =
            map_finish_reason(is_completed, incomplete_reason, self.has_function_call);
        let detail = (mapped_reason == FinishReason::ContentFilter)
            .then(|| {
                resp_obj
                    .and_then(|r| r.get("content_filters"))
                    .and_then(content_filter_category)
            })
            .flatten();
        let (reason, raw_reason) = if self.refused && mapped_reason == FinishReason::Stop {
            (FinishReason::ContentFilter, Some("refusal"))
        } else {
            (mapped_reason, incomplete_reason)
        };

        let mut finish = FinishDetails::new(reason);
        if let Some(raw_r) = raw_reason {
            finish = finish.with_raw(raw_r);
        }
        finish.detail = detail;

        let usage = map_usage(
            resp_obj.and_then(|r| r.get("usage")),
            &self.metadata_key,
            &[Some(raw_frame), obj.get("response")],
        );

        let finish_native = resp_obj.and_then(|r| {
            let rid = r.get("id").and_then(Value::as_str);
            let tier = r.get("service_tier").and_then(Value::as_str);
            if rid.is_none() && tier.is_none() {
                return None;
            }
            let mut inner = Map::new();
            if let Some(id) = rid {
                inner.insert("responseId".into(), Value::String(id.to_owned()));
            }
            if let Some(t) = tier {
                inner.insert("serviceTier".into(), Value::String(t.to_owned()));
            }
            Some(self.meta(inner))
        });

        self.finished = true;
        self.started = false;
        self.refused = false;
        events.push(StreamEvent::Finish(FinishEvent {
            finish,
            usage,
            message: None,
            native: finish_native,
        }));
        Ok(())
    }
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
        .filter(|v| !v.is_null())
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

    if obj.get("type").and_then(Value::as_str) == Some("error")
        && obj.get("error").is_none()
        && obj.get("response").is_none()
        && summary.is_none()
        && status.is_none()
    {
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

fn content_filter_category(raw: &Value) -> Option<String> {
    let arr = raw.as_array()?;
    let blocked: Vec<&Map<String, Value>> = arr
        .iter()
        .filter_map(Value::as_object)
        .filter(|o| o.get("blocked").and_then(Value::as_bool) == Some(true))
        .collect();
    let filter = blocked
        .iter()
        .find(|o| o.get("source_type").and_then(Value::as_str) == Some("completion"))
        .or_else(|| blocked.first())?;
    if let Some(label) = filter
        .get("content_filter_raw")
        .and_then(Value::as_array)
        .and_then(|rules| {
            rules.iter().find_map(|r| {
                let ro = r.as_object()?;
                if ro.get("action").and_then(Value::as_str) == Some("BLOCK")
                    && ro.get("result").and_then(Value::as_bool) == Some(true)
                {
                    ro.get("label").and_then(Value::as_str).map(str::to_owned)
                } else {
                    None
                }
            })
        })
    {
        return Some(label);
    }
    filter
        .get("content_filter_results")
        .and_then(Value::as_object)
        .and_then(|res| {
            res.iter().find_map(|(k, v)| {
                let triggered = match v {
                    Value::Object(o) if o.contains_key("filtered") => {
                        o.get("filtered").and_then(Value::as_bool) == Some(true)
                    }
                    Value::Bool(b) => *b,
                    Value::Null => false,
                    _ => true,
                };
                triggered.then(|| k.clone())
            })
        })
}

pub(crate) fn map_usage(
    raw: Option<&Value>,
    metadata_key: &str,
    frames: &[Option<&Value>],
) -> Option<Usage> {
    let obj = raw?.as_object()?;
    let input = obj.get("input_tokens").and_then(Value::as_u64);
    let output = obj.get("output_tokens").and_then(Value::as_u64);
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
    let non_cached = subtract_tokens(input, sum_tokens(cached, cache_write));
    let total = total_tokens(input, output, total_reported);
    let frame_refs: Vec<&Value> = frames.iter().flatten().copied().collect();
    let cost = reported_billing(obj, &frame_refs);
    let mut native = NativeMetadata::new();
    native.insert(metadata_key.to_owned(), obj.clone());
    Some(Usage {
        input_tokens: input,
        output_tokens: output,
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

fn incomplete_stream_error() -> AiError {
    AiError::new(
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            retry_after: None,
        },
        "The provider response ended unexpectedly.",
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamPhase {
    Reading,
    Done,
}

/// Decode an Open Responses WebSocket frame stream using `adapter`, committing the channel
/// checkpoint only after protocol parsing reaches a terminal finish event.
#[cfg(any(feature = "openai-responses", feature = "xai"))]
pub(crate) fn decode_ws_stream_with_adapter(
    request: &TextRequest,
    mut execution: crate::transport::websocket::WebSocketChannelExecution,
    adapter: Arc<dyn ProviderAdapter>,
) -> EventStream {
    let commit = execution.take_commit();
    decode_frames(
        request,
        execution.frames,
        adapter,
        commit,
        |_| {},
        #[cfg(any(feature = "alibaba", feature = "meta"))]
        None,
    )
}

pub fn decode_stream_with_adapter(
    request: &TextRequest,
    response: ExecutedResponse,
    adapter: Arc<dyn ProviderAdapter>,
) -> EventStream {
    let sse = SseStream::new(response.body, SseOptions::default())
        .map(|item| item.map(|frame| frame.data));
    decode_frames(
        request,
        sse,
        adapter,
        None,
        |frames| frames.get_mut().drain_in_background(),
        #[cfg(any(feature = "alibaba", feature = "meta"))]
        None,
    )
}

#[cfg(any(feature = "alibaba", feature = "meta"))]
pub(crate) fn decode_stream_with_dialect(
    request: &TextRequest,
    response: ExecutedResponse,
    dialect: Arc<dyn DialectAdapter>,
) -> EventStream {
    let adapter: Arc<dyn ProviderAdapter> = dialect.clone();
    let sse = SseStream::new(response.body, SseOptions::default())
        .map(|item| item.map(|frame| frame.data));
    decode_frames(
        request,
        sse,
        adapter,
        None,
        |frames| frames.get_mut().drain_in_background(),
        Some(dialect),
    )
}

#[cfg(any(feature = "alibaba", feature = "meta"))]
fn step_frame_with_dialect(
    parser: &mut ParserState,
    dialect: &dyn DialectAdapter,
    raw_frame: &str,
    include_raw: bool,
) -> Result<Vec<StreamEvent>> {
    let trimmed = raw_frame.trim();
    if trimmed == "[DONE]" {
        return Ok(Vec::new());
    }
    if !include_raw && let Some(fast) = parser.try_step_delta_fast(trimmed) {
        return fast;
    }
    let raw_json: Value = serde_json::from_str(trimmed).map_err(|err| {
        AiError::invalid_output(
            parser.api_name.as_str(),
            format!("Invalid {} stream event: {err}", parser.adapter.name()),
            Some(raw_frame.to_owned()),
        )
    })?;
    if raw_json.is_null() {
        return Ok(Vec::new());
    }
    let is_untyped_keepalive = raw_json.as_object().is_some_and(|obj| {
        !obj.contains_key("type") && !obj.get("error").is_some_and(|v| !v.is_null())
    });
    if is_untyped_keepalive {
        return Ok(include_raw
            .then(|| StreamEvent::Raw(RawEvent { data: raw_json }))
            .into_iter()
            .collect());
    }
    let raw_for_event = include_raw.then(|| raw_json.clone());
    let mut events = match raw_json {
        Value::Object(mut obj) => {
            parser.normalize_event(&mut obj)?;
            match dialect.intercept_event(parser, &mut obj, raw_frame)? {
                Some(events) => events,
                None => {
                    let normalized = Value::Object(obj);
                    let events = parser.step(&normalized, raw_frame)?;
                    match normalized {
                        Value::Object(ref norm_obj) => {
                            dialect.post_process_events(parser, norm_obj, events)?
                        }
                        _ => events,
                    }
                }
            }
        }
        other => parser.step(&other, raw_frame)?,
    };
    if !events.is_empty() && !parser.finished {
        parser.started = true;
    }
    if let Some(raw_data) = raw_for_event {
        events.insert(0, StreamEvent::Raw(RawEvent { data: raw_data }));
    }
    Ok(events)
}

fn decode_frames<S>(
    request: &TextRequest,
    frames: S,
    adapter: Arc<dyn ProviderAdapter>,
    commit: Option<Box<dyn FnOnce() + Send>>,
    on_terminal: fn(&mut S),
    #[cfg(any(feature = "alibaba", feature = "meta"))] dialect: Option<Arc<dyn DialectAdapter>>,
) -> EventStream
where
    S: futures_core::Stream<Item = Result<String>> + Unpin + Send + 'static,
{
    struct DecodeState<S> {
        frames: S,
        parser: ParserState,
        #[cfg(any(feature = "alibaba", feature = "meta"))]
        dialect: Option<Arc<dyn DialectAdapter>>,
        pending: VecDeque<StreamEvent>,
        commit: Option<Box<dyn FnOnce() + Send>>,
        on_terminal: fn(&mut S),
        phase: StreamPhase,
        include_raw: bool,
    }

    let initial = DecodeState {
        frames,
        parser: ParserState::new(request, adapter),
        #[cfg(any(feature = "alibaba", feature = "meta"))]
        dialect,
        pending: VecDeque::new(),
        commit,
        on_terminal,
        phase: StreamPhase::Reading,
        include_raw: request.include_raw,
    };

    let stream = futures_util::stream::unfold(initial, |mut st| async move {
        loop {
            if let Some(ev) = st.pending.pop_front() {
                return Some((Ok(ev), st));
            }
            if st.phase == StreamPhase::Done {
                return None;
            }
            match st.frames.next().await {
                Some(Ok(frame)) => {
                    #[cfg(any(feature = "alibaba", feature = "meta"))]
                    let step_result = if let Some(ref d) = st.dialect
                        && d.has_stream_hooks()
                    {
                        step_frame_with_dialect(&mut st.parser, d.as_ref(), &frame, st.include_raw)
                    } else {
                        st.parser.step_frame(&frame, st.include_raw)
                    };
                    #[cfg(not(any(feature = "alibaba", feature = "meta")))]
                    let step_result = st.parser.step_frame(&frame, st.include_raw);

                    match step_result {
                        Ok(events) => {
                            st.pending.extend(events);
                            if st.parser.finished {
                                (st.on_terminal)(&mut st.frames);
                                st.phase = StreamPhase::Done;
                                // Commit checkpoint ONLY once protocol parsing reached finish.
                                if let Some(commit) = st.commit.take() {
                                    commit();
                                }
                            }
                        }
                        Err(err) => {
                            st.phase = StreamPhase::Done;
                            // Drop commit without calling it so invalid frames never commit.
                            st.commit.take();
                            return Some((Err(err), st));
                        }
                    }
                }
                Some(Err(err)) => {
                    st.phase = StreamPhase::Done;
                    st.commit.take();
                    return Some((Err(err), st));
                }
                None => {
                    st.phase = StreamPhase::Done;
                    if !st.parser.finished {
                        st.commit.take();
                        return Some((Err(incomplete_stream_error()), st));
                    }
                    if let Some(commit) = st.commit.take() {
                        commit();
                    }
                }
            }
        }
    });

    EventStream::new(stream)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{AuthSource, Provider};
    use crate::response::ResponseFold;
    use crate::schema::messages::AssistantMessage;
    use crate::schema::tools::ToolChoice;

    #[test]
    fn keeps_a_new_items_own_id_when_its_output_slot_is_reused() {
        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let request = TextRequest::prompt(provider.try_model("model").unwrap(), "Hi");
        let mut parser = ParserState::new(&request, Arc::new(BaseAdapter));
        let mut fold = ResponseFold::new();
        let call = json!({"type":"function_call","id":"fc_test","call_id":"call_test","name":"lookup","arguments":"{}"});
        let reasoning = json!({"type":"reasoning","id":"rs_test","summary":[{"type":"summary_text","text":"Thinking"}],"encrypted_content":"opaque"});
        let frames = [
            json!({"type":"response.output_item.added","output_index":0,"item":call}),
            json!({"type":"response.output_item.done","output_index":0,"item":call}),
            json!({"type":"response.output_item.added","output_index":0,"item":reasoning}),
            json!({"type":"response.reasoning_summary_text.delta","output_index":0,"item_id":"rs_test","summary_index":0,"delta":"Thinking"}),
            json!({"type":"response.output_item.done","output_index":0,"item":reasoning}),
        ];
        for frame in &frames {
            for event in parser.step(frame, &frame.to_string()).unwrap() {
                fold.push(event);
            }
        }
        let replay = TextRequest::messages(
            provider.try_model("model").unwrap(),
            [Message::Assistant(fold.assistant_message())],
        );
        let body = encode_request_inner(&replay, &BaseAdapter, &|_| None).unwrap();
        let input = body["input"].as_array().unwrap();
        let replayed = input
            .iter()
            .find(|item| item["type"] == "reasoning")
            .expect("reasoning item replayed");
        assert_eq!(replayed["id"], "rs_test");
        assert_eq!(replayed["encrypted_content"], "opaque");
    }

    #[test]
    fn keeps_tool_calls_apart_when_they_share_an_output_slot() {
        let call = |key: &str, arguments: &str| json!({"type":"function_call","id":format!("fc_{key}"),"call_id":format!("call_{key}"),"name":"lookup","arguments":arguments});
        let arguments = |key: &str| json!({ "key": key }).to_string();
        for with_done in [true, false] {
            let provider = Provider::builder("fixture").api(api()).build().unwrap();
            let request = TextRequest::prompt(provider.try_model("model").unwrap(), "Hi");
            let mut parser = ParserState::new(&request, Arc::new(BaseAdapter));
            let mut fold = ResponseFold::new();
            let mut frames = Vec::new();
            for key in ["a", "b"] {
                frames.push(json!({"type":"response.output_item.added","output_index":0,"item":call(key, "")}));
            }
            for key in ["a", "b"] {
                frames.push(json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":format!("fc_{key}"),"delta":arguments(key)}));
            }
            if with_done {
                for key in ["a", "b"] {
                    frames.push(json!({"type":"response.output_item.done","output_index":0,"item":call(key, &arguments(key))}));
                }
            }
            frames.push(json!({"type":"response.completed","response":{"id":"resp_1","output":[call("a", &arguments("a")), call("b", &arguments("b"))]}}));
            for frame in &frames {
                let raw = frame.to_string();
                let events = match parser.try_step_delta_fast(&raw) {
                    Some(events) => events.unwrap(),
                    None => parser.step(frame, &raw).unwrap(),
                };
                for event in events {
                    fold.push(event);
                }
            }
            let replay = TextRequest::messages(
                provider.try_model("model").unwrap(),
                [Message::Assistant(fold.assistant_message())],
            );
            let body = encode_request_inner(&replay, &BaseAdapter, &|_| None).unwrap();
            let replayed: Vec<_> = body["input"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["type"] == "function_call")
                .map(|item| {
                    (
                        item["id"].as_str().unwrap().to_owned(),
                        item["call_id"].as_str().unwrap().to_owned(),
                        item["arguments"].as_str().unwrap().to_owned(),
                    )
                })
                .collect();
            assert_eq!(
                replayed,
                ["a", "b"].map(|key| (format!("fc_{key}"), format!("call_{key}"), arguments(key))),
                "with_done={with_done}"
            );
        }
    }

    #[test]
    fn output_slot_wins_over_an_id_opened_in_another_slot() {
        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let request = TextRequest::prompt(provider.try_model("model").unwrap(), "Hi");
        let mut parser = ParserState::new(&request, Arc::new(BaseAdapter));
        for (index, id) in [(1, "fc_1"), (3, "fc_2")] {
            let frame = json!({"type":"response.output_item.added","output_index":index,"item":{"type":"function_call","id":id,"call_id":id,"name":"lookup","arguments":""}});
            parser.step(&frame, &frame.to_string()).unwrap();
        }
        let delta = json!({"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fc_2"});
        assert_eq!(
            parser
                .route_item_id(delta.as_object().unwrap())
                .unwrap()
                .as_deref(),
            Some("fc_1")
        );
        // An empty id does not stay pinned after a newer item takes the slot, matching @opencode/ai.
        for id in ["", "fc_3"] {
            let frame = json!({"type":"response.output_item.added","output_index":5,"item":{"type":"function_call","id":id,"call_id":id,"name":"lookup","arguments":""}});
            parser.step(&frame, &frame.to_string()).unwrap();
        }
        let empty =
            json!({"type":"response.function_call_arguments.delta","output_index":5,"item_id":""});
        assert_eq!(
            parser
                .route_item_id(empty.as_object().unwrap())
                .unwrap()
                .as_deref(),
            Some("fc_3")
        );
    }

    #[cfg(any(feature = "alibaba", feature = "meta"))]
    #[test]
    fn normalize_event_keeps_own_id_on_added_slot_reuse() {
        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let request = TextRequest::prompt(provider.try_model("model").unwrap(), "Hi");
        let mut parser = ParserState::new(&request, Arc::new(BaseAdapter));
        parser.output_items.insert(0, "fc_test".to_owned());
        let mut added = json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": { "type": "reasoning", "id": "rs_test" },
        });
        parser
            .normalize_event(added.as_object_mut().unwrap())
            .unwrap();
        assert_eq!(added["item"]["id"], "rs_test");
        let mut done = json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": { "type": "reasoning", "id": "rs_other" },
        });
        parser
            .normalize_event(done.as_object_mut().unwrap())
            .unwrap();
        assert_eq!(done["item"]["id"], "fc_test");
    }

    fn reasoning(events: &[Value], mut item: Value) -> (Vec<String>, AssistantMessage) {
        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let request = TextRequest::prompt(provider.try_model("model").unwrap(), "Hi");
        let mut parser = ParserState::new(&request, Arc::new(BaseAdapter));
        #[cfg(feature = "openai-responses")]
        let mut native = ParserState::new(
            &request,
            Arc::new(crate::protocols::openai_responses::OpenAiAdapter),
        );
        let mut fold = ResponseFold::new();
        let mut deltas = Vec::new();
        let added = json!({"type": "response.output_item.added", "item": {"type": "reasoning", "id": "rs_1"}});
        item["type"] = json!("reasoning");
        item["id"] = json!("rs_1");
        let done = json!({"type": "response.output_item.done", "item": item});
        for frame in std::iter::once(&added).chain(events).chain([&done]) {
            let raw = frame.to_string();
            let emitted = parser.step(frame, &raw).unwrap();
            #[cfg(feature = "openai-responses")]
            assert_eq!(native.step_frame(&raw, false).unwrap(), emitted);
            for event in emitted {
                if let Some(delta) = event.as_reasoning_delta() {
                    deltas.push(delta.to_owned());
                }
                fold.push(event);
            }
        }
        (deltas, fold.assistant_message())
    }

    #[test]
    fn streams_raw_reasoning_deltas_without_repeating_the_final_text() {
        let (deltas, message) = reasoning(
            &[
                json!({"type":"response.reasoning_text.delta","item_id":"rs_1","delta":"Think"}),
                json!({"type":"response.reasoning_text.delta","item_id":"rs_1","delta":"ing"}),
                json!({"type":"response.reasoning_text.done","item_id":"rs_1","text":"Thinking"}),
            ],
            json!({}),
        );
        assert_eq!(deltas, ["Think", "ing"]);
        assert_eq!(message.reasoning(), "Thinking");
    }

    #[test]
    fn corrects_partial_raw_reasoning_and_keeps_done_only_content_indexes() {
        let parts = [
            json!({"type":"response.reasoning_text.delta","item_id":"rs_1","content_index":0,"delta":"Th"}),
            json!({"type":"response.reasoning_text.done","item_id":"rs_1","content_index":0,"text":"Thinking"}),
            json!({"type":"response.reasoning_text.done","item_id":"rs_1","content_index":1,"text":"More"}),
        ];
        let (deltas, message) = reasoning(&parts[..2], json!({}));
        assert_eq!(deltas, ["Th"]);
        assert_eq!(message.reasoning(), "Thinking");

        let (deltas, message) = reasoning(&parts, json!({}));
        assert_eq!(deltas, ["Th", "More"]);
        assert_eq!(message.reasoning(), "Thinking\n\nMore");
    }

    #[test]
    fn keeps_raw_reasoning_out_of_summary_fragments() {
        let summary =
            json!([{"type":"summary_text","text":"First"},{"type":"summary_text","text":"Second"}]);
        let (_, message) = reasoning(
            &[
                json!({"type":"response.reasoning_summary_text.delta","item_id":"rs_1","summary_index":0,"delta":"First"}),
                json!({"type":"response.reasoning_text.delta","item_id":"rs_1","content_index":0,"delta":"Raw"}),
                json!({"type":"response.reasoning_summary_text.delta","item_id":"rs_1","summary_index":1,"delta":"Second"}),
            ],
            json!({"summary": summary}),
        );
        assert_eq!(message.reasoning(), "FirstSecond");
        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let replay = TextRequest::messages(
            provider.try_model("model").unwrap(),
            [Message::Assistant(message)],
        );
        let body = encode_request_inner(&replay, &BaseAdapter, &|_| None).unwrap();
        assert_eq!(body["input"][0]["summary"], summary);
    }

    #[test]
    fn emits_done_only_text_once_across_channels() {
        for (first, last) in [
            (
                json!({"item_id":"rs_1","type":"response.reasoning_text.delta","delta":"Thinking"}),
                "response.reasoning_summary_text.done",
            ),
            (
                json!({"item_id":"rs_1","type":"response.reasoning.delta","delta":"Thinking"}),
                "response.reasoning_text.done",
            ),
            (
                json!({"item_id":"rs_1","type":"response.reasoning_text.done","text":""}),
                "response.reasoning_text.done",
            ),
        ] {
            let (deltas, message) = reasoning(
                &[
                    first,
                    json!({"type":last,"item_id":"rs_1","text":"Thinking"}),
                ],
                json!({}),
            );
            assert_eq!(deltas, ["Thinking"]);
            assert_eq!(message.reasoning(), "Thinking");
        }
    }

    #[test]
    fn completed_content_beats_part_finals_which_beat_streamed_summaries() {
        for (text, expected) in [
            ("Completed", "Completed"),
            ("Thinking", "Thinking"),
            ("", "Thinking"),
        ] {
            let (_, message) = reasoning(
                &[
                    json!({"item_id":"rs_1","type":"response.reasoning_summary_text.delta","delta":"Draft"}),
                    json!({"item_id":"rs_1","type":"response.reasoning_text.delta","delta":"Th"}),
                    json!({"item_id":"rs_1","type":"response.reasoning_text.done","text":"Thinking"}),
                ],
                json!({"summary":[],"content":[{"type":"reasoning_text","text":text}]}),
            );
            assert_eq!(message.reasoning(), expected);
        }
    }

    #[test]
    fn omits_tool_choice_and_allowed_tools_without_tools() {
        let provider = Provider::builder("fixture")
            .base_url("https://responses.test/v1")
            .auth(AuthSource::bearer("test"))
            .api(api())
            .build()
            .expect("provider");
        let model = provider.try_model("model").expect("model");

        let req_required =
            TextRequest::prompt(model.clone(), "Hi").tool_choice(ToolChoice::required());
        let body_required =
            encode_request_inner(&req_required, &BaseAdapter, &|_| None).expect("body");
        assert!(body_required.get("tool_choice").is_none());

        let mut req_allowed = TextRequest::prompt(model, "Hi");
        req_allowed.native_raw.insert(
            "allowedTools".into(),
            json!({ "mode": "required", "toolNames": ["lookup"] }),
        );
        let body_allowed =
            encode_request_inner(&req_allowed, &BaseAdapter, &|_| None).expect("body");
        assert!(body_allowed.get("tool_choice").is_none());
    }

    #[test]
    fn completed_incomplete_details_gates_tool_finalization_in_lockstep() {
        let run = |completed_frame: Value| -> Vec<StreamEvent> {
            let provider = Provider::builder("fixture").api(api()).build().unwrap();
            let request = TextRequest::prompt(provider.try_model("model").unwrap(), "Hi");
            let mut parser = ParserState::new(&request, Arc::new(BaseAdapter));
            #[cfg(feature = "openai-responses")]
            let mut native = ParserState::new(
                &request,
                Arc::new(crate::protocols::openai_responses::OpenAiAdapter),
            );
            let frames = [
                json!({
                    "type": "response.output_item.added",
                    "output_index": 0,
                    "item": { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "lookup", "arguments": "" }
                }),
                json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": "fc_1",
                    "delta": r#"{"q":"a"}"#
                }),
                completed_frame,
            ];
            let mut out = Vec::new();
            for frame in &frames {
                let raw = frame.to_string();
                let emitted = parser.step(frame, &raw).unwrap();
                #[cfg(feature = "openai-responses")]
                assert_eq!(native.step_frame(&raw, false).unwrap(), emitted);
                out.extend(emitted);
            }
            out
        };

        let truncated = run(json!({
            "type": "response.completed",
            "response": {
                "id": "resp_1",
                "incomplete_details": { "reason": "max_output_tokens" },
                "output": [{ "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "lookup", "arguments": r#"{"q":"a"}"# }]
            }
        }));
        assert!(
            !truncated
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolCall(_)))
        );
        assert!(matches!(
            truncated.last(),
            Some(StreamEvent::Finish(f))
                if f.finish.reason == FinishReason::Length
                    && f.finish.raw.as_deref() == Some("max_output_tokens")
        ));

        let null_reason = run(json!({
            "type": "response.completed",
            "response": {
                "id": "resp_1",
                "incomplete_details": { "reason": null }
            }
        }));
        assert!(null_reason.iter().any(|e| matches!(
            e,
            StreamEvent::ToolCall(tc) if tc.id == "call_1" && tc.name == "lookup" && tc.input == json!({"q": "a"})
        )));
        assert!(matches!(
            null_reason.last(),
            Some(StreamEvent::Finish(f)) if f.finish.reason == FinishReason::ToolCalls
        ));
    }

    #[test]
    fn refusal_only_rewrites_stop_finish_reason() {
        let run = |extra: &[Value], terminal: Value| -> FinishDetails {
            let provider = Provider::builder("fixture").api(api()).build().unwrap();
            let request = TextRequest::prompt(provider.try_model("model").unwrap(), "Hi");
            let mut parser = ParserState::new(&request, Arc::new(BaseAdapter));
            let refusal = json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "message",
                    "id": "msg_1",
                    "role": "assistant",
                    "content": [{ "type": "refusal", "refusal": "Cannot comply." }]
                }
            });
            let mut out = Vec::new();
            for frame in std::iter::once(&refusal).chain(extra).chain([&terminal]) {
                let raw = frame.to_string();
                out.extend(parser.step(frame, &raw).unwrap());
            }
            match out.pop() {
                Some(StreamEvent::Finish(f)) => f.finish,
                other => panic!("expected Finish event, got {other:?}"),
            }
        };

        let content_filters = json!([{
            "blocked": true,
            "source_type": "completion",
            "content_filter_raw": [{"action": "BLOCK", "result": true, "label": "hate"}]
        }]);
        let stop = run(
            &[],
            json!({
                "type": "response.completed",
                "response": {"id": "resp_1", "content_filters": content_filters}
            }),
        );
        assert_eq!(stop.reason, FinishReason::ContentFilter);
        assert_eq!(stop.raw.as_deref(), Some("refusal"));
        assert_eq!(stop.detail, None);

        let filtered = run(
            &[],
            json!({
                "type": "response.incomplete",
                "response": {
                    "id": "resp_1b",
                    "incomplete_details": {"reason": "content_filter"},
                    "content_filters": content_filters
                }
            }),
        );
        assert_eq!(filtered.reason, FinishReason::ContentFilter);
        assert_eq!(filtered.detail.as_deref(), Some("hate"));

        let length = run(
            &[],
            json!({
                "type": "response.incomplete",
                "response": {"id": "resp_2", "incomplete_details": {"reason": "max_output_tokens"}}
            }),
        );
        assert_eq!(length.reason, FinishReason::Length);
        assert_eq!(length.raw.as_deref(), Some("max_output_tokens"));

        let tool_call = json!({
            "type": "response.output_item.done",
            "item": {
                "type": "function_call",
                "id": "fc_1",
                "call_id": "call_1",
                "name": "lookup",
                "arguments": "{}"
            }
        });
        let tools = run(
            &[tool_call],
            json!({"type": "response.completed", "response": {"id": "resp_3"}}),
        );
        assert_eq!(tools.reason, FinishReason::ToolCalls);
        assert_eq!(tools.raw, None);

        let unknown = run(
            &[],
            json!({"type": "response.incomplete", "response": {"id": "resp_4"}}),
        );
        assert_eq!(unknown.reason, FinishReason::Unknown);
        assert_eq!(unknown.raw, None);
    }

    #[test]
    fn replays_message_level_native_metadata_and_validates_types() {
        use crate::schema::messages::{UserContentPart, UserMessage};

        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let model = provider.try_model("model").unwrap();
        let native = |val: Value| -> NativeMetadata {
            let mut m = NativeMetadata::new();
            m.insert("fixture".into(), val.as_object().cloned().unwrap());
            m
        };

        let user = UserMessage::new(vec![UserContentPart::Text(TextPart::new("hi"))])
            .native(native(json!({ "itemId": "msg_u1", "status": "completed" })));

        let mut overridden = TextPart::new("second");
        overridden.native = Some(native(json!({ "itemId": "msg_p2", "phase": null })));
        let assistant = AssistantMessage::new(vec![
            AssistantContentPart::Text(TextPart::new("first")),
            AssistantContentPart::Text(overridden),
        ])
        .native(native(json!({ "itemId": "msg_a1", "phase": "commentary" })));

        let req = TextRequest::messages(
            model.clone(),
            [Message::User(user), Message::Assistant(assistant)],
        );
        let body = encode_request_inner(&req, &BaseAdapter, &|_| None).unwrap();
        assert_eq!(
            body["input"],
            json!([
                {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "hi" }],
                    "id": "msg_u1",
                    "status": "completed"
                },
                {
                    "type": "message",
                    "id": "msg_a1",
                    "role": "assistant",
                    "status": "completed",
                    "content": [{ "type": "output_text", "text": "first" }],
                    "phase": "commentary"
                },
                {
                    "type": "message",
                    "id": "msg_p2",
                    "role": "assistant",
                    "status": "completed",
                    "content": [{ "type": "output_text", "text": "second" }],
                    "phase": null
                }
            ])
        );

        let bad_phase = AssistantMessage::new(vec![AssistantContentPart::Text(TextPart::new("x"))])
            .native(native(json!({ "phase": "bogus" })));
        let err = encode_request_inner(
            &TextRequest::messages(model, [Message::Assistant(bad_phase)]),
            &BaseAdapter,
            &|_| None,
        )
        .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    }

    #[test]
    fn file_search_call_null_queries_defaults_to_empty_array() {
        let def = common_hosted_tool("file_search_call").unwrap();
        let item = json!({
            "id": "fs_1",
            "type": "file_search_call",
            "queries": null
        });
        assert_eq!(
            (def.input)(item.as_object().unwrap()),
            json!({ "queries": [] })
        );
    }

    #[test]
    fn compaction_replay_checks_provider_and_preserves_id() {
        use crate::schema::messages::CompactionPart;

        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let model = provider.try_model("model").unwrap();

        let ok_msg = AssistantMessage::new(vec![AssistantContentPart::Compaction(
            CompactionPart::encrypted("fixture", Some("cmp_1".into()), "enc_1"),
        )]);
        let body = encode_request_inner(
            &TextRequest::messages(model.clone(), [Message::Assistant(ok_msg)]),
            &BaseAdapter,
            &|_| None,
        )
        .unwrap();
        assert_eq!(
            body["input"],
            json!([{ "type": "compaction", "id": "cmp_1", "encrypted_content": "enc_1" }])
        );

        let wrong_provider = AssistantMessage::new(vec![AssistantContentPart::Compaction(
            CompactionPart::encrypted("other", Some("cmp_1".into()), "enc_1"),
        )]);
        let err = encode_request_inner(
            &TextRequest::messages(model.clone(), [Message::Assistant(wrong_provider)]),
            &BaseAdapter,
            &|_| None,
        )
        .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));

        let summary_only = AssistantMessage::new(vec![AssistantContentPart::Compaction(
            CompactionPart::summary("fixture", None, Some("sum".into())),
        )]);
        let err = encode_request_inner(
            &TextRequest::messages(model, [Message::Assistant(summary_only)]),
            &BaseAdapter,
            &|_| None,
        )
        .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    }

    #[test]
    fn compaction_stream_and_terminal_recovery() {
        use crate::schema::messages::CompactionPart;

        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let req = TextRequest::prompt(provider.try_model("model").unwrap(), "hi");

        // Streamed compaction emits once and is deduped on repeat and on response.completed.
        let mut parser = ParserState::new(&req, Arc::new(BaseAdapter));
        let done = json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": { "type": "compaction", "id": "cmp_1", "encrypted_content": "enc_1" }
        });
        let emitted = parser.step(&done, &done.to_string()).unwrap();
        assert_eq!(
            emitted,
            vec![StreamEvent::Compaction(CompactionPart::encrypted(
                "fixture",
                Some("cmp_1".into()),
                "enc_1",
            ))]
        );
        assert!(parser.step(&done, &done.to_string()).unwrap().is_empty());
        let completed = json!({
            "type": "response.completed",
            "response": {
                "id": "resp_1",
                "output": [{ "type": "compaction", "id": "cmp_1", "encrypted_content": "enc_1" }]
            }
        });
        let finish_events = parser.step(&completed, &completed.to_string()).unwrap();
        assert!(
            !finish_events
                .iter()
                .any(|e| matches!(e, StreamEvent::Compaction(_)))
        );

        // Missing encrypted_content fails with InvalidOutput.
        let mut parser = ParserState::new(&req, Arc::new(BaseAdapter));
        let bad = json!({
            "type": "response.output_item.done",
            "item": { "type": "compaction", "id": "cmp_bad" }
        });
        let err = parser.step(&bad, &bad.to_string()).unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

        // Terminal recovery emits multiple unstreamed compaction items when no output started.
        let mut parser = ParserState::new(&req, Arc::new(BaseAdapter));
        let completed_two = json!({
            "type": "response.completed",
            "response": {
                "id": "resp_2",
                "output": [
                    { "type": "compaction", "id": "cmp_1", "encrypted_content": "enc_1" },
                    { "type": "compaction", "id": "cmp_2", "encrypted_content": "enc_2" }
                ]
            }
        });
        let recovered: Vec<_> = parser
            .step(&completed_two, &completed_two.to_string())
            .unwrap()
            .into_iter()
            .filter_map(|e| match e {
                StreamEvent::Compaction(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(
            recovered,
            vec![
                CompactionPart::encrypted("fixture", Some("cmp_1".into()), "enc_1"),
                CompactionPart::encrypted("fixture", Some("cmp_2".into()), "enc_2"),
            ]
        );

        // Terminal recovery rejects an unstreamed compaction item after output has started.
        let mut parser = ParserState::new(&req, Arc::new(BaseAdapter));
        let added = json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": { "type": "message", "id": "msg_1", "role": "assistant", "content": [] }
        });
        parser.step(&added, &added.to_string()).unwrap();
        let delta = json!({
            "type": "response.output_text.delta",
            "item_id": "msg_1",
            "delta": "hello"
        });
        assert!(!parser.step(&delta, &delta.to_string()).unwrap().is_empty());
        let err = parser.step(&completed, &completed.to_string()).unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    }

    #[test]
    fn provider_failure_ignores_null_error_and_non_numeric_status() {
        let frame = json!({
            "type": "response.failed",
            "error": null,
            "status": "failed",
            "status_code": 429,
            "response": {
                "error": { "code": "rate_limit_exceeded", "message": "Slow down" }
            }
        });
        let raw = frame.to_string();
        let err = provider_failure(frame.as_object().unwrap(), "fallback", &raw);
        assert_eq!(err.message(), "rate_limit_exceeded: Slow down");
        assert!(err.is_rate_limit());

        let null_status = json!({
            "type": "response.failed",
            "status": null,
            "status_code": 401,
            "message": "nope"
        });
        let raw = null_status.to_string();
        let err = provider_failure(null_status.as_object().unwrap(), "fallback", &raw);
        assert!(err.is_auth());
    }

    #[test]
    fn effort_updates_respect_nested_capability_and_lower_configuration_update() {
        use crate::provider::ModelDefinition;
        use crate::schema::options::{Capabilities, ReasoningCapabilities, ReasoningEffort};

        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let def = ModelDefinition::default().capabilities(Capabilities {
            reasoning: Some(ReasoningCapabilities {
                updates: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        });
        let model = provider.try_model_with("model", def).unwrap();
        assert!(
            OpenResponsesProtocol
                .supports_effort_updates(&TextRequest::prompt(model.clone(), "hi"))
        );

        // Matching final effort keeps markers, collapses consecutive ones, and uses first `previous`.
        let mut req = TextRequest::messages(
            model.clone(),
            [
                Message::user("one"),
                Message::effort(Some(ReasoningEffort::Medium), Some(ReasoningEffort::Low)),
                Message::effort(Some(ReasoningEffort::High), Some(ReasoningEffort::Medium)),
                Message::user("two"),
            ],
        );
        req.native_raw
            .insert("reasoningEffort".into(), json!("high"));
        let body = encode_request_inner(&req, &BaseAdapter, &|_| None).unwrap();
        assert_eq!(body["reasoning"], json!({ "effort": "low" }));
        let items = body["input"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(
            items[1],
            json!({ "type": "configuration_update", "reasoning": { "effort": "high" } })
        );

        // `None` effort defaults to "medium" when matching an unset top-level effort.
        let req_default = TextRequest::messages(
            model.clone(),
            [
                Message::user("one"),
                Message::effort(None, Some(ReasoningEffort::High)),
            ],
        );
        let body_default = encode_request_inner(&req_default, &BaseAdapter, &|_| None).unwrap();
        assert_eq!(body_default["reasoning"], json!({ "effort": "high" }));
        assert_eq!(
            body_default["input"][1],
            json!({ "type": "configuration_update", "reasoning": { "effort": "medium" } })
        );

        // Mismatching final effort strips markers and preserves the requested top-level effort.
        let mut req_mismatch = TextRequest::messages(
            model,
            [
                Message::user("one"),
                Message::effort(Some(ReasoningEffort::High), Some(ReasoningEffort::Low)),
                Message::user("two"),
            ],
        );
        req_mismatch
            .native_raw
            .insert("reasoningEffort".into(), json!("low"));
        let body_mismatch = encode_request_inner(&req_mismatch, &BaseAdapter, &|_| None).unwrap();
        assert_eq!(body_mismatch["reasoning"], json!({ "effort": "low" }));
        assert_eq!(body_mismatch["input"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn delta_frame_borrows_unescaped_strings() {
        let plain = r#"{"type":"response.output_text.delta","item_id":"msg_1","delta":"hello"}"#;
        let parsed: DeltaFrame<'_> = serde_json::from_str(plain).unwrap();
        assert!(matches!(
            parsed.event_type,
            Cow::Borrowed("response.output_text.delta")
        ));
        assert!(matches!(
            parsed.item_id,
            Some(BorrowedStr(Cow::Borrowed("msg_1")))
        ));
        assert!(matches!(
            parsed.delta,
            Some(BorrowedStr(Cow::Borrowed("hello")))
        ));

        let escaped = r#"{"type":"response.output_text.delta","item_id":"msg_1","delta":"a\"b"}"#;
        let parsed: DeltaFrame<'_> = serde_json::from_str(escaped).unwrap();
        assert!(matches!(parsed.delta, Some(BorrowedStr(Cow::Owned(ref s))) if s == "a\"b"));

        let nulls = r#"{"type":"response.output_text.delta","item_id":null}"#;
        let parsed: DeltaFrame<'_> = serde_json::from_str(nulls).unwrap();
        assert!(parsed.item_id.is_none());
        assert!(parsed.delta.is_none());
    }

    #[test]
    fn untyped_keepalive_emits_raw_when_requested_and_null_is_skipped() {
        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let req = TextRequest::prompt(provider.try_model("model").unwrap(), "hi");
        let mut parser = ParserState::new(&req, Arc::new(BaseAdapter));

        assert!(parser.step_frame("null", true).unwrap().is_empty());
        assert!(
            parser
                .step_frame(r#"{"keepalive":true}"#, false)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            parser.step_frame(r#"{"keepalive":true}"#, true).unwrap(),
            vec![StreamEvent::Raw(RawEvent {
                data: json!({ "keepalive": true }),
            })]
        );
    }

    #[test]
    fn null_tool_call_input_serializes_as_null() {
        let call = ToolCallPart {
            id: "call_1".into(),
            name: "noop".into(),
            namespace: None,
            input: Value::Null,
            provider_executed: None,
            cache: None,
            native: None,
        };
        let lowered = lower_tool_call_item(&call, "fixture", None, false);
        assert_eq!(lowered["arguments"], "null");
    }

    #[cfg(any(feature = "alibaba", feature = "meta"))]
    #[test]
    fn normalize_event_rejects_non_string_item_id() {
        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let req = TextRequest::prompt(provider.try_model("model").unwrap(), "hi");
        let parser = ParserState::new(&req, Arc::new(BaseAdapter));
        let mut event = json!({
            "type": "response.output_item.done",
            "item": { "type": "web_search_call", "id": 123 }
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(parser.normalize_event(&mut event).is_err());
    }

    #[test]
    fn malformed_frame_reports_api_name_as_invalid_output_route() {
        let provider = Provider::builder("fixture").api(api()).build().unwrap();
        let req = TextRequest::prompt(provider.try_model("model").unwrap(), "hi");
        let mut parser = ParserState::new(&req, Arc::new(BaseAdapter));
        let err = parser.step_frame("{not json", false).unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::InvalidOutput { route: Some(route) } if route == "responses"
        ));

        #[cfg(feature = "openai-responses")]
        {
            let mut native = ParserState::new(
                &req,
                Arc::new(crate::protocols::openai_responses::OpenAiAdapter),
            );
            let err = native.step_frame("{not json", false).unwrap_err();
            assert!(matches!(
                err.reason(),
                AiErrorReason::InvalidOutput { route: Some(route) } if route == "responses"
            ));
        }
    }
}
