//! OpenAI Chat Completions wire protocol (`POST /chat/completions`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/openai-chat.ts` — shared by OpenAI Chat,
//! OpenAI-compatible hosts (TogetherAI, Cerebras, DeepInfra, DeepSeek, Fireworks,
//! Groq, OpenRouter, Venice, DigitalOcean, Vercel AI Gateway, Cloudflare, ...),
//! and OpenCode Zen/Go Chat routes.

use std::borrow::Cow;
use std::collections::HashSet;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::Arc;

use futures_util::StreamExt;
use serde::de::{
    self, Deserialize, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor,
};
use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::classify::{ProviderFailureInput, classify_provider_failure, reported_code};
use crate::error::{AiError, AiErrorReason, ProviderProblem, Result};
use crate::protocols::openai_freeform::{self, CustomToolSpec};
use crate::protocols::prepare::apply_cache_policy;
use crate::protocols::shared::{
    CacheControlBudget, apply_openai_request_ttl, can_finalize_tools, flatten_tools, join_text,
    json_number_f64, prompt_cache_key, subtract_tokens, sum_tokens, tool_call_from_json_text,
    tool_result_text, wrapped_system_update,
};
use crate::protocols::shared::{places_markers, request_ttl};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, Usage, UsageCost, UsageCostSource,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::media::MediaAsset;
use crate::schema::messages::{
    AssistantContentPart, AssistantMessage, MediaPart, Message, ReasoningPart, ToolCallPart,
    ToolResultPart, UserContentPart,
};
use crate::schema::options::{ExplicitCacheCapability, MaxTokensField, NativeMetadata};
use crate::schema::request::TextRequest;
use crate::schema::tools::{ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultValue};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

const ADAPTER: &str = "openai-chat";
const RESERVED_REASONING_FIELDS: &[&str] = &["role", "content", "refusal", "tool_calls"];

/// Hook transforming a lowered assistant message JSON object for a Chat dialect.
pub type AssistantTransform<'a> =
    &'a dyn Fn(&AssistantMessage, Map<String, Value>) -> Map<String, Value>;

/// Optional per-dialect lowering hooks used by providers built on OpenAI Chat
/// (OpenRouter, DigitalOcean, Venice, Groq).
#[derive(Default)]
pub struct LoweringHooks<'a> {
    pub audio_data_url: bool,
    pub enable_cache_control: bool,
    pub replay_reasoning_details: bool,
    pub explicit_cache: Option<ExplicitCacheCapability>,
    pub assistant_transform: Option<AssistantTransform<'a>>,
}

/// OpenAI Chat Completions protocol implementation.
pub struct OpenAiChatProtocol;

/// Construct the canonical `chat-completions` [`Api`] handle.
pub fn api() -> Api {
    Api::language("chat-completions", Arc::new(OpenAiChatProtocol))
}

/// Encode a canonical [`TextRequest`] into an OpenAI Chat Completions JSON body.
#[cfg(any(feature = "minimax", feature = "moonshot", feature = "zai"))]
pub(crate) fn encode_request(request: &TextRequest) -> Result<Map<String, Value>> {
    encode_request_with_hooks(request, &LoweringHooks::default())
}

/// Decode an OpenAI Chat SSE stream using the shared [`ParserState`].
#[cfg(any(
    feature = "alibaba",
    feature = "minimax",
    feature = "moonshot",
    feature = "zai"
))]
pub(crate) fn decode_stream(request: &TextRequest, response: ExecutedResponse) -> EventStream {
    decode_chat_stream(request, response)
}

/// Encode a canonical [`TextRequest`] into an OpenAI Chat JSON body with optional dialect hooks.
pub fn encode_request_with_hooks(
    request: &TextRequest,
    hooks: &LoweringHooks<'_>,
) -> Result<Map<String, Value>> {
    if let Some(field) = request.model.compatibility().reasoning_field.as_deref()
        && RESERVED_REASONING_FIELDS.contains(&field)
    {
        return Err(AiError::invalid_request(format!(
            "OpenAI Chat reasoning field conflicts with reserved field {field}"
        )));
    }

    let owned_request;
    let request = if let Some(ref explicit) = hooks.explicit_cache {
        let mut with_cap = request.clone();
        let mut caps = with_cap.model.capabilities().clone();
        caps.explicit_cache = Some(explicit.clone());
        with_cap.model = with_cap.model.with_capabilities_internal(caps);
        owned_request = apply_cache_policy(with_cap);
        &owned_request
    } else {
        request
    };

    let definitions = flatten_tools(&request.tools);
    let provider = request.model.provider().to_ascii_lowercase();
    let base_url = request.model.base_url().unwrap_or("").to_ascii_lowercase();
    let max_tokens_field = request
        .model
        .compatibility()
        .max_tokens_field
        .unwrap_or_else(|| detect_max_tokens_field(&provider, &base_url));
    let supports_store = request
        .model
        .capabilities()
        .store
        .unwrap_or_else(|| detect_supports_store(&provider, &base_url));
    let supports_strict_mode = request
        .model
        .capabilities()
        .strict_tools
        .or_else(|| {
            request
                .model
                .capabilities()
                .tools
                .as_ref()
                .and_then(|t| t.strict)
        })
        .unwrap_or_else(|| detect_supports_strict_mode(&provider, &base_url));
    let zai_tool_stream = request
        .model
        .compatibility()
        .zai_tool_stream
        .unwrap_or_else(|| detect_zai_tool_stream(&provider, &base_url, request.model.id()));

    let has_history = has_tool_history(&request.messages);
    let has_active_tools = !definitions.is_empty();
    let metadata_key = request.model.metadata_key();
    let custom_tools = openai_freeform::tools(request);

    let mut cache_budget = (hooks.enable_cache_control
        || request.model.capabilities().explicit_cache().is_some())
    .then(|| CacheControlBudget::new(4));

    let messages = lower_messages(
        request,
        metadata_key,
        &custom_tools,
        cache_budget.as_mut(),
        hooks,
    )?;

    let mut body = Map::new();
    body.insert(
        "model".into(),
        Value::String(request.model.id().as_str().to_owned()),
    );
    body.insert("messages".into(), Value::Array(messages));

    if !definitions.is_empty() {
        let lowered: Vec<Value> = definitions
            .iter()
            .map(|t| {
                lower_tool(
                    t,
                    supports_strict_mode,
                    custom_tools.get(&t.name),
                    cache_budget.as_mut(),
                )
            })
            .collect();
        body.insert("tools".into(), Value::Array(lowered));
    } else if has_history {
        body.insert("tools".into(), Value::Array(Vec::new()));
    }

    if has_active_tools && let Some(choice) = &request.tool_choice {
        body.insert(
            "tool_choice".into(),
            lower_tool_choice(choice, &custom_tools),
        );
    }

    body.insert("stream".into(), Value::Bool(true));

    if request.model.capabilities().stream_usage.unwrap_or(true) {
        body.insert("stream_options".into(), json!({ "include_usage": true }));
    }

    if zai_tool_stream && has_active_tools {
        body.insert("tool_stream".into(), Value::Bool(true));
    }

    if let Some(max_tokens) = request.max_tokens {
        let key = match max_tokens_field {
            MaxTokensField::MaxTokens => "max_tokens",
            MaxTokensField::MaxCompletionTokens => "max_completion_tokens",
        };
        body.insert(key.into(), Value::Number(max_tokens.into()));
    }

    if let Some(temp) = request.temperature.and_then(json_number_f64) {
        body.insert("temperature".into(), temp);
    }
    if let Some(top_p) = request.top_p.and_then(json_number_f64) {
        body.insert("top_p".into(), top_p);
    }
    if let Some(fp) = request.frequency_penalty.and_then(json_number_f64) {
        body.insert("frequency_penalty".into(), fp);
    }
    if let Some(pp) = request.presence_penalty.and_then(json_number_f64) {
        body.insert("presence_penalty".into(), pp);
    }
    if let Some(seed) = request.seed {
        body.insert("seed".into(), Value::Number(seed.into()));
    }
    if let Some(stop) = &request.stop {
        body.insert(
            "stop".into(),
            Value::Array(stop.iter().cloned().map(Value::String).collect()),
        );
    }

    lower_native_options(request, supports_store, has_active_tools, &mut body);
    Ok(body)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodePhase {
    Reading,
    Done,
}

/// Decode an OpenAI Chat SSE stream using the shared [`ParserState`].
pub fn decode_chat_stream(request: &TextRequest, response: ExecutedResponse) -> EventStream {
    let include_raw = request.include_raw;
    let state = ParserState::from_request(request);
    let sse = SseStream::new(
        response.body,
        SseOptions {
            include_done: true,
            allowed_events: None,
        },
    );

    let stream = futures_util::stream::unfold(
        (
            sse,
            state,
            VecDeque::<StreamEvent>::new(),
            DecodePhase::Reading,
            include_raw,
        ),
        |(mut sse, mut state, mut pending, mut phase, include_raw)| async move {
            loop {
                if let Some(ev) = pending.pop_front() {
                    return Some((Ok(ev), (sse, state, pending, phase, include_raw)));
                }
                if phase == DecodePhase::Done {
                    return None;
                }
                match sse.next().await {
                    Some(Ok(frame)) => {
                        if frame.data == "[DONE]" {
                            sse.drain_in_background();
                            phase = DecodePhase::Done;
                            match state.finalize() {
                                Ok(events) => pending.extend(events),
                                Err(err) => {
                                    return Some((
                                        Err(err),
                                        (sse, state, pending, phase, include_raw),
                                    ));
                                }
                            }
                            continue;
                        }
                        if include_raw {
                            let raw_json: Value = match serde_json::from_str(&frame.data) {
                                Ok(v) => v,
                                Err(err) => {
                                    phase = DecodePhase::Done;
                                    return Some((
                                        Err(AiError::invalid_output(
                                            ADAPTER,
                                            format!("Invalid JSON in OpenAI Chat SSE chunk: {err}"),
                                            Some(frame.data),
                                        )),
                                        (sse, state, pending, phase, include_raw),
                                    ));
                                }
                            };
                            match state.step(&raw_json, &frame.data) {
                                Ok(events) => {
                                    pending
                                        .push_back(StreamEvent::Raw(RawEvent { data: raw_json }));
                                    pending.extend(events);
                                }
                                Err(err) => {
                                    phase = DecodePhase::Done;
                                    return Some((
                                        Err(err),
                                        (sse, state, pending, phase, include_raw),
                                    ));
                                }
                            }
                        } else if let Err(err) = state.step_str_into(&frame.data, &mut pending) {
                            pending.clear();
                            phase = DecodePhase::Done;
                            return Some((Err(err), (sse, state, pending, phase, include_raw)));
                        }
                    }
                    Some(Err(err)) => {
                        phase = DecodePhase::Done;
                        return Some((Err(err), (sse, state, pending, phase, include_raw)));
                    }
                    None => {
                        phase = DecodePhase::Done;
                        match state.finalize() {
                            Ok(events) => pending.extend(events),
                            Err(err) => {
                                return Some((Err(err), (sse, state, pending, phase, include_raw)));
                            }
                        }
                    }
                }
            }
        },
    );

    EventStream::new(stream)
}

impl LanguageProtocol for OpenAiChatProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        "/chat/completions"
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        encode_request_with_hooks(request, &LoweringHooks::default())
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        decode_chat_stream(request, response)
    }
}

/// OpenAI Chat as compatible hosts serve it: active tools without a tool choice send `tool_choice: "auto"`.
#[cfg(feature = "openai-compatible")]
struct OpenAiCompatibleChatProtocol;

/// Construct the `chat-completions` [`Api`] handle for OpenAI-compatible hosts.
#[cfg(feature = "openai-compatible")]
pub fn compatible_api() -> Api {
    Api::language("chat-completions", Arc::new(OpenAiCompatibleChatProtocol))
}

#[cfg(feature = "openai-compatible")]
impl LanguageProtocol for OpenAiCompatibleChatProtocol {
    fn id(&self) -> &'static str {
        OpenAiChatProtocol.id()
    }

    fn path(&self) -> &'static str {
        OpenAiChatProtocol.path()
    }

    // Some hosts, such as vLLM gateways, only parse tool calls when `tool_choice` is set.
    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        let mut body = OpenAiChatProtocol.encode_request(request)?;
        if body
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|tools| !tools.is_empty())
        {
            body.entry("tool_choice")
                .or_insert_with(|| Value::String("auto".into()));
        }
        Ok(body)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        OpenAiChatProtocol.decode_stream(request, response)
    }
}

fn detect_max_tokens_field(provider: &str, url: &str) -> MaxTokensField {
    if matches!(
        provider,
        "deepseek"
            | "moonshotai"
            | "togetherai"
            | "zai"
            | "zai-coding-plan"
            | "zhipuai"
            | "zhipuai-coding-plan"
            | "nvidia"
            | "cerebras"
            | "chutes"
            | "cloudflare-ai-gateway"
            | "cloudflare-workers-ai"
    ) || url.contains("deepseek.com")
        || url.contains("api.moonshot.ai")
        || url.contains("api.together.")
        || url.contains("api.z.ai")
        || url.contains("open.bigmodel.cn")
        || url.contains("integrate.api.nvidia.com")
        || url.contains("cerebras.ai")
        || url.contains("llm.chutes.ai")
        || url.contains("gateway.ai.cloudflare.com")
        || url.contains("api.cloudflare.com")
    {
        return MaxTokensField::MaxTokens;
    }
    MaxTokensField::MaxCompletionTokens
}

fn detect_supports_store(provider: &str, url: &str) -> bool {
    provider == "openai"
        || provider == "azure"
        || url.contains("api.openai.com")
        || url.contains(".openai.azure.com")
        || url.contains(".cognitiveservices.azure.com")
        || url.contains(".services.ai.azure.com")
}

fn detect_supports_strict_mode(provider: &str, url: &str) -> bool {
    let is_moonshot =
        provider == "moonshotai" || provider == "moonshotai-cn" || url.contains("api.moonshot.");
    let is_together =
        provider == "togetherai" || provider == "together" || url.contains("api.together.");
    let is_cf_gateway =
        provider == "cloudflare-ai-gateway" || url.contains("gateway.ai.cloudflare.com");
    let is_nvidia = provider == "nvidia" || url.contains("integrate.api.nvidia.com");
    !is_moonshot && !is_together && !is_cf_gateway && !is_nvidia
}

fn detect_zai_tool_stream(provider: &str, url: &str, model_id: &str) -> bool {
    let is_zai = matches!(
        provider,
        "zai" | "zai-coding-plan" | "zhipuai" | "zhipuai-coding-plan"
    ) || url.contains("api.z.ai")
        || url.contains("open.bigmodel.cn");
    if !is_zai {
        return false;
    }
    let id = model_id.to_ascii_lowercase();
    !matches!(
        id.as_str(),
        "glm-4.5" | "glm-4.5-air" | "glm-4.5-flash" | "glm-4.5v"
    )
}

fn has_tool_history(messages: &[Message]) -> bool {
    messages.iter().any(|msg| match msg {
        Message::Tool(t) => !t.content.is_empty(),
        Message::Assistant(a) => a
            .content
            .iter()
            .any(|p| matches!(p, AssistantContentPart::ToolCall(_))),
        _ => false,
    })
}

fn lower_tool(
    tool: &ToolDefinition,
    supports_strict_mode: bool,
    custom: Option<&CustomToolSpec>,
    cache_budget: Option<&mut CacheControlBudget>,
) -> Value {
    let cache_ctrl = cache_budget.and_then(|b| b.take(tool.cache.as_ref()));
    let mut out = Map::new();
    if let Some(spec) = custom {
        let format = match openai_freeform::grammar(spec) {
            Some(g) => json!({
                "type": "grammar",
                "grammar": { "syntax": g.syntax, "definition": g.definition },
            }),
            None => json!({ "type": "text" }),
        };
        out.insert("type".into(), Value::String("custom".into()));
        out.insert(
            "custom".into(),
            json!({
                "name": tool.name,
                "description": openai_freeform::description(tool, spec),
                "format": format,
            }),
        );
    } else {
        let mut function = Map::new();
        function.insert("name".into(), Value::String(tool.name.clone()));
        function.insert(
            "description".into(),
            Value::String(tool.description.clone()),
        );
        function.insert("parameters".into(), tool.input_schema.clone());
        if supports_strict_mode {
            function.insert("strict".into(), Value::Bool(false));
        }
        out.insert("type".into(), Value::String("function".into()));
        out.insert("function".into(), Value::Object(function));
    }
    if let Some(cc) = cache_ctrl {
        out.insert("cache_control".into(), cc);
    }
    Value::Object(out)
}

fn lower_tool_choice(choice: &ToolChoice, custom: &BTreeMap<String, CustomToolSpec>) -> Value {
    match choice {
        ToolChoice::Auto { .. } => Value::String("auto".into()),
        ToolChoice::None => Value::String("none".into()),
        ToolChoice::Required { .. } => Value::String("required".into()),
        ToolChoice::Tool { name, .. } => {
            if custom.contains_key(name) {
                json!({ "type": "custom", "custom": { "name": name } })
            } else {
                json!({ "type": "function", "function": { "name": name } })
            }
        }
    }
}

fn lower_native_options(
    request: &TextRequest,
    supports_store: bool,
    has_active_tools: bool,
    body: &mut Map<String, Value>,
) {
    let native = &request.native_raw;
    if supports_store {
        let store = native
            .get("store")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        body.insert("store".into(), Value::Bool(store));
    }
    if request
        .model
        .capabilities()
        .accepts_affinity()
        .unwrap_or(false)
        && let Some(key) = prompt_cache_key(request)
    {
        body.insert("prompt_cache_key".into(), Value::String(key));
    }
    if !places_markers(request) {
        apply_openai_request_ttl(request_ttl(request).as_deref(), body);
    }
    if let Some(effort) = native.get("reasoningEffort").and_then(Value::as_str) {
        body.insert("reasoning_effort".into(), Value::String(effort.to_owned()));
    }
    if let Some(verbosity) = native.get("textVerbosity").and_then(Value::as_str) {
        body.insert("verbosity".into(), Value::String(verbosity.to_owned()));
    }
    if let Some(tier) = native.get("serviceTier").and_then(Value::as_str) {
        body.insert("service_tier".into(), Value::String(tier.to_owned()));
    }
    if has_active_tools {
        let parallel = native
            .get("parallelToolCalls")
            .and_then(Value::as_bool)
            .or_else(|| {
                request
                    .tool_choice
                    .as_ref()
                    .and_then(|c| c.parallel_tool_use_disabled().map(|d| !d))
            });
        if let Some(p) = parallel {
            body.insert("parallel_tool_calls".into(), Value::Bool(p));
        }
    }
    if let Some(metadata) = native.get("metadata").filter(|v| v.is_object()) {
        body.insert("metadata".into(), metadata.clone());
    }
    if let Some(safety) = native.get("safetyIdentifier").and_then(Value::as_str) {
        body.insert("safety_identifier".into(), Value::String(safety.to_owned()));
    }
}

/// Templates that need an assistant turn after a tool (Mistral's) also reject two user messages in a row, which a turn
/// that failed before answering leaves behind, so with `strict` those merge.
fn push_user(out: &mut Vec<Value>, content: Value, strict: bool) {
    let previous = out
        .last_mut()
        .filter(|last| strict && last.get("role").and_then(Value::as_str) == Some("user"))
        .and_then(|last| last.get_mut("content"));
    let Some(previous) = previous else {
        out.push(json!({ "role": "user", "content": content }));
        return;
    };
    let as_parts = |value: Value| match value {
        Value::String(text) => vec![json!({ "type": "text", "text": text })],
        Value::Array(parts) => parts,
        other => vec![other],
    };
    *previous = match (std::mem::take(previous), content) {
        (Value::String(before), Value::String(after)) => {
            Value::String(format!("{before}\n{after}"))
        }
        (before, after) => Value::Array([as_parts(before), as_parts(after)].concat()),
    };
}

fn lower_messages(
    request: &TextRequest,
    metadata_key: &str,
    custom_tools: &BTreeMap<String, CustomToolSpec>,
    mut cache_budget: Option<&mut CacheControlBudget>,
    hooks: &LoweringHooks<'_>,
) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    if !request.system.is_empty() {
        let has_cache = request.system.iter().any(|p| p.cache.is_some());
        if has_cache && cache_budget.is_some() {
            let parts: Vec<Value> = request
                .system
                .iter()
                .map(|p| {
                    let mut obj = Map::new();
                    obj.insert("type".into(), Value::String("text".into()));
                    obj.insert("text".into(), Value::String(p.text.clone()));
                    if let Some(cc) = cache_budget
                        .as_deref_mut()
                        .and_then(|b| b.take(p.cache.as_ref()))
                    {
                        obj.insert("cache_control".into(), cc);
                    }
                    Value::Object(obj)
                })
                .collect();
            out.push(json!({ "role": "system", "content": parts }));
        } else {
            let text = join_text(request.system.iter().map(|p| p.text.as_str()));
            out.push(json!({ "role": "system", "content": text }));
        }
    }

    let model_lower = request.model.id().to_ascii_lowercase();
    let is_mistral = ["mistral", "devstral", "codestral", "pixtral", "mixtral"]
        .iter()
        .any(|f| model_lower.contains(f));
    let is_claude = model_lower.contains("claude");
    let is_openai_id = request.model.provider() == "openai"
        || request.model.provider() == "azure"
        || model_lower.starts_with("openai/");
    let normalize_id = |id: &str| -> String {
        if is_mistral {
            let mut cleaned: String = id
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(9)
                .collect();
            while cleaned.len() < 9 {
                cleaned.push('0');
            }
            return cleaned;
        }
        if is_claude {
            return id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
        }
        if is_openai_id {
            return id.chars().take(40).collect();
        }
        id.to_owned()
    };

    let reasoning_field = request.model.compatibility().reasoning_field.as_deref();
    let require_reasoning = request
        .model
        .compatibility()
        .require_reasoning
        .unwrap_or_else(|| {
            reasoning_field.is_some()
                || request.model.provider() == "deepseek"
                || request
                    .model
                    .base_url()
                    .is_some_and(|u| u.to_ascii_lowercase().contains("deepseek.com"))
                || model_lower.contains("deepseek")
        });
    let require_assistant_after_tool = request
        .model
        .compatibility()
        .require_assistant_after_tool
        .unwrap_or(is_mistral);

    let native_mid_turn_system = request.model.capabilities().system_updates == Some(true);

    let mut pending_attachments: Vec<Value> = Vec::new();
    let mut pending_tool_calls: HashSet<String> = HashSet::new();
    let mut pending_system_updates: Vec<Value> = Vec::new();
    let bridge_tools = |msgs: &mut Vec<Value>| {
        if require_assistant_after_tool
            && msgs
                .last()
                .and_then(|v| v.get("role"))
                .and_then(Value::as_str)
                == Some("tool")
        {
            msgs.push(json!({ "role": "assistant", "content": "Done." }));
        }
    };
    let flush_attachments = |msgs: &mut Vec<Value>, pending: &mut Vec<Value>| {
        if pending.is_empty() {
            return;
        }
        bridge_tools(msgs);
        let parts = std::mem::take(pending);
        msgs.push(json!({ "role": "user", "content": parts }));
    };
    let flush_system_updates =
        |msgs: &mut Vec<Value>, attachments: &mut Vec<Value>, sys_updates: &mut Vec<Value>| {
            if sys_updates.is_empty() {
                return;
            }
            flush_attachments(msgs, attachments);
            bridge_tools(msgs);
            msgs.append(sys_updates);
        };

    for message in &request.messages {
        if !matches!(message, Message::Tool(_) | Message::System(_)) {
            pending_tool_calls.clear();
            flush_system_updates(
                &mut out,
                &mut pending_attachments,
                &mut pending_system_updates,
            );
        }
        if matches!(message, Message::User(_)) {
            bridge_tools(&mut out);
        }
        match message {
            Message::System(sys) => {
                if native_mid_turn_system {
                    let has_cache = sys.content.iter().any(|p| p.cache.is_some());
                    let lowered = if has_cache && cache_budget.is_some() {
                        let parts: Vec<Value> = sys
                            .content
                            .iter()
                            .map(|p| {
                                let mut obj = Map::new();
                                obj.insert("type".into(), Value::String("text".into()));
                                obj.insert("text".into(), Value::String(p.text.clone()));
                                if let Some(cc) = cache_budget
                                    .as_deref_mut()
                                    .and_then(|b| b.take(p.cache.as_ref()))
                                {
                                    obj.insert("cache_control".into(), cc);
                                }
                                Value::Object(obj)
                            })
                            .collect();
                        json!({ "role": "system", "content": parts })
                    } else {
                        let text = join_text(sys.content.iter().map(|p| p.text.as_str()));
                        json!({ "role": "system", "content": text })
                    };
                    if !pending_tool_calls.is_empty() {
                        pending_system_updates.push(lowered);
                    } else {
                        flush_attachments(&mut out, &mut pending_attachments);
                        bridge_tools(&mut out);
                        out.push(lowered);
                    }
                    continue;
                }
                let part = wrapped_system_update(sys);
                // Sent as a user message, the update needs the same bridge after a tool result as a prompt.
                bridge_tools(&mut out);
                let cache_ctrl = cache_budget
                    .as_deref_mut()
                    .and_then(|b| b.take(part.cache.as_ref()));
                if !pending_attachments.is_empty() {
                    let mut parts = std::mem::take(&mut pending_attachments);
                    let mut text_obj = Map::new();
                    text_obj.insert("type".into(), Value::String("text".into()));
                    text_obj.insert("text".into(), Value::String(part.text));
                    if let Some(cc) = cache_ctrl {
                        text_obj.insert("cache_control".into(), cc);
                    }
                    parts.push(Value::Object(text_obj));
                    out.push(json!({ "role": "user", "content": parts }));
                    continue;
                }
                let merged_into_prev = if let Some(last) =
                    out.last_mut().and_then(Value::as_object_mut)
                    && last.get("role").and_then(Value::as_str) == Some("user")
                {
                    match last.get_mut("content") {
                        Some(Value::String(existing)) => {
                            if let Some(cc) = cache_ctrl.clone() {
                                let prev = existing.clone();
                                last.insert(
                                    "content".into(),
                                    json!([
                                        { "type": "text", "text": prev },
                                        { "type": "text", "text": part.text, "cache_control": cc }
                                    ]),
                                );
                            } else {
                                existing.push('\n');
                                existing.push_str(&part.text);
                            }
                            true
                        }
                        Some(Value::Array(arr)) => {
                            let mut text_obj = Map::new();
                            text_obj.insert("type".into(), Value::String("text".into()));
                            text_obj.insert("text".into(), Value::String(part.text.clone()));
                            if let Some(cc) = cache_ctrl.clone() {
                                text_obj.insert("cache_control".into(), cc);
                            }
                            arr.push(Value::Object(text_obj));
                            true
                        }
                        _ => false,
                    }
                } else {
                    false
                };
                if !merged_into_prev {
                    if let Some(cc) = cache_ctrl {
                        out.push(json!({
                            "role": "user",
                            "content": [{ "type": "text", "text": part.text, "cache_control": cc }]
                        }));
                    } else {
                        out.push(json!({ "role": "user", "content": part.text }));
                    }
                }
            }
            Message::User(user) => {
                flush_attachments(&mut out, &mut pending_attachments);
                let mut parts: Vec<Value> = Vec::with_capacity(user.content.len());
                let mut all_plain_text = true;
                let mut plain_buf = String::new();
                for part in &user.content {
                    match part {
                        UserContentPart::Text(t) => {
                            let cc = cache_budget
                                .as_deref_mut()
                                .and_then(|b| b.take(t.cache.as_ref()));
                            if cc.is_some() {
                                all_plain_text = false;
                            }
                            plain_buf.push_str(&t.text);
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String("text".into()));
                            obj.insert("text".into(), Value::String(t.text.clone()));
                            if let Some(cc) = cc {
                                obj.insert("cache_control".into(), cc);
                            }
                            parts.push(Value::Object(obj));
                        }
                        UserContentPart::Media(m) => {
                            all_plain_text = false;
                            parts.push(lower_media_part(m, hooks)?);
                        }
                    }
                }
                let content = if all_plain_text {
                    Value::String(plain_buf)
                } else {
                    Value::Array(parts)
                };
                push_user(&mut out, content, require_assistant_after_tool);
            }
            Message::Assistant(assistant) => {
                // Skip reasoning-only / whitespace-only assistant messages without burning cache markers.
                let is_empty_assistant = assistant.content.iter().all(|part| match part {
                    AssistantContentPart::Reasoning(_) => true,
                    AssistantContentPart::Text(t) => t.text.trim().is_empty(),
                    _ => false,
                });
                if is_empty_assistant {
                    continue;
                }
                flush_attachments(&mut out, &mut pending_attachments);

                let mut text_parts: Vec<Value> = Vec::new();
                let mut text_buf = String::new();
                let mut has_text_cache = false;
                let mut reasoning_parts: Vec<&ReasoningPart> = Vec::new();
                let mut tool_calls: Vec<Value> = Vec::new();

                for part in &assistant.content {
                    match part {
                        AssistantContentPart::Text(t) => {
                            let cc = cache_budget
                                .as_deref_mut()
                                .and_then(|b| b.take(t.cache.as_ref()));
                            if cc.is_some() {
                                has_text_cache = true;
                            }
                            text_buf.push_str(&t.text);
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String("text".into()));
                            obj.insert("text".into(), Value::String(t.text.clone()));
                            if let Some(cc) = cc {
                                obj.insert("cache_control".into(), cc);
                            }
                            text_parts.push(Value::Object(obj));
                        }
                        AssistantContentPart::Reasoning(r) => reasoning_parts.push(r),
                        AssistantContentPart::ToolCall(call) => {
                            pending_tool_calls.insert(call.id.clone());
                            tool_calls.push(lower_tool_call(
                                call,
                                metadata_key,
                                custom_tools.get(&call.name),
                                &normalize_id,
                            ));
                        }
                        _ => {
                            return Err(AiError::invalid_request(
                                "OpenAI Chat assistant messages only support text, reasoning, and tool-call content for now",
                            ));
                        }
                    }
                }

                let reasoning_text: String =
                    reasoning_parts.iter().map(|r| r.text.as_str()).collect();
                let details = extract_replay_reasoning_details(&reasoning_parts, metadata_key);
                let observed_field = reasoning_parts.iter().find_map(|r| {
                    r.native
                        .as_ref()
                        .and_then(|m| m.get(metadata_key))
                        .and_then(|m| m.get("reasoningField"))
                        .and_then(Value::as_str)
                });
                let fully_structured = !reasoning_parts.is_empty()
                    && reasoning_parts.iter().all(|r| {
                        r.native
                            .as_ref()
                            .and_then(|m| m.get(metadata_key))
                            .and_then(|m| m.get("reasoningDetails"))
                            .is_some_and(Value::is_array)
                    });
                let opaque = reasoning_parts.iter().rev().find_map(|r| {
                    r.native
                        .as_ref()
                        .and_then(|m| m.get(metadata_key))
                        .and_then(|m| m.get("reasoningOpaque"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                });

                let field = if reasoning_field.is_some()
                    && (require_reasoning || !reasoning_parts.is_empty())
                {
                    reasoning_field
                } else if reasoning_parts.is_empty() {
                    require_reasoning.then_some("reasoning_content")
                } else if let Some(obs) = observed_field {
                    Some(obs)
                } else if !fully_structured
                    || require_reasoning
                    || details
                        .as_ref()
                        .is_some_and(|list| list.iter().any(is_kimi_detail_value))
                {
                    Some("reasoning_content")
                } else {
                    None
                };

                let scalar_reasoning = if reasoning_parts.is_empty()
                    || (opaque.is_some() && reasoning_text.is_empty())
                {
                    require_reasoning.then(String::new)
                } else {
                    Some(reasoning_text)
                };
                let replays_structured =
                    reasoning_field.is_none() || reasoning_field == Some("reasoning_details");

                let mut obj = Map::new();
                obj.insert("role".into(), Value::String("assistant".into()));
                if has_text_cache {
                    obj.insert("content".into(), Value::Array(text_parts));
                } else if text_parts.is_empty() && !tool_calls.is_empty() {
                    if request
                        .model
                        .compatibility()
                        .require_assistant_content
                        .unwrap_or(false)
                    {
                        obj.insert("content".into(), Value::String(String::new()));
                    } else {
                        obj.insert("content".into(), Value::Null);
                    }
                } else {
                    obj.insert("content".into(), Value::String(text_buf));
                }
                if !tool_calls.is_empty() {
                    obj.insert("tool_calls".into(), Value::Array(tool_calls));
                }
                if (replays_structured || hooks.replay_reasoning_details)
                    && let Some(details_vec) = details
                {
                    obj.insert("reasoning_details".into(), Value::Array(details_vec));
                }
                if replays_structured && let Some(op) = opaque {
                    obj.insert("reasoning_opaque".into(), Value::String(op));
                }
                if let (Some(f), Some(txt)) = (field, scalar_reasoning)
                    && f != "reasoning_details"
                {
                    obj.insert(f.to_owned(), Value::String(txt));
                }

                let final_obj = match hooks.assistant_transform {
                    Some(transform) => transform(assistant, obj),
                    None => obj,
                };
                out.push(Value::Object(final_obj));
            }
            Message::Tool(tool_msg) => {
                for part in &tool_msg.content {
                    pending_tool_calls.remove(&part.id);
                    lower_tool_result(
                        part,
                        &normalize_id,
                        cache_budget.as_deref_mut(),
                        &mut out,
                        &mut pending_attachments,
                        hooks,
                    )?;
                }
                if pending_tool_calls.is_empty() {
                    flush_system_updates(
                        &mut out,
                        &mut pending_attachments,
                        &mut pending_system_updates,
                    );
                }
            }
        }
    }
    flush_system_updates(
        &mut out,
        &mut pending_attachments,
        &mut pending_system_updates,
    );
    flush_attachments(&mut out, &mut pending_attachments);
    Ok(out)
}

fn lower_tool_call(
    call: &ToolCallPart,
    metadata_key: &str,
    custom: Option<&CustomToolSpec>,
    normalize_id: &dyn Fn(&str) -> String,
) -> Value {
    let id = normalize_id(&call.id);
    if let Some(spec) = custom {
        let header = call
            .native
            .as_ref()
            .and_then(|m| m.get(metadata_key))
            .and_then(|m| m.get("header"))
            .and_then(Value::as_str);
        return json!({
            "id": id,
            "type": "custom",
            "custom": {
                "name": call.name,
                "input": openai_freeform::to_raw(spec, &call.input, header),
            }
        });
    }
    let arguments = serde_json::to_string(&call.input).unwrap_or_else(|_| "{}".to_owned());
    let mut obj = Map::new();
    obj.insert("id".into(), Value::String(id));
    obj.insert("type".into(), Value::String("function".into()));
    obj.insert(
        "function".into(),
        json!({ "name": call.name, "arguments": arguments }),
    );
    if let Some(extra) = call
        .native
        .as_ref()
        .and_then(|m| m.get(metadata_key))
        .and_then(|m| m.get("extraContent"))
        .filter(|v| is_valid_extra_content(v))
    {
        obj.insert("extra_content".into(), extra.clone());
    }
    Value::Object(obj)
}

fn tool_message_value(tool_call_id: String, text: String, cache_ctrl: Option<Value>) -> Value {
    match cache_ctrl {
        Some(cc) => json!({
            "role": "tool",
            "tool_call_id": tool_call_id,
            "content": [{ "type": "text", "text": text, "cache_control": cc }]
        }),
        None => json!({
            "role": "tool",
            "tool_call_id": tool_call_id,
            "content": text,
        }),
    }
}

fn lower_tool_result(
    part: &ToolResultPart,
    normalize_id: &dyn Fn(&str) -> String,
    cache_budget: Option<&mut CacheControlBudget>,
    out: &mut Vec<Value>,
    attachments: &mut Vec<Value>,
    hooks: &LoweringHooks<'_>,
) -> Result<()> {
    let id = normalize_id(&part.id);
    let cache_ctrl = cache_budget.and_then(|b| b.take(part.cache.as_ref()));
    match &part.result {
        ToolResultValue::Json { .. }
        | ToolResultValue::Text { .. }
        | ToolResultValue::Error { .. } => {
            out.push(tool_message_value(id, tool_result_text(part), cache_ctrl));
        }
        ToolResultValue::Content { value } => {
            let mut texts = Vec::new();
            for item in value {
                match item {
                    ToolResultContentPart::Text { text } => texts.push(text.as_str()),
                    ToolResultContentPart::File {
                        uri,
                        data,
                        mime,
                        filename,
                    } => {
                        if let Some(asset) =
                            MediaAsset::from_tool_file(uri.as_deref(), data.as_deref(), mime)
                        {
                            let mut mp = MediaPart::new(asset);
                            mp.filename = filename.clone();
                            let lowered = lower_media_part(&mp, hooks)?;
                            // Image, video, and audio parts have no wire filename field, so label
                            // hoisted attachments with their name; PDFs already carry file.filename.
                            if let Some(name) = filename.as_deref().filter(|n| !n.is_empty())
                                && lowered.get("type").and_then(Value::as_str) != Some("file")
                            {
                                attachments.push(json!({ "type": "text", "text": name }));
                            }
                            attachments.push(lowered);
                        }
                    }
                }
            }
            out.push(tool_message_value(id, texts.join("\n"), cache_ctrl));
        }
    }
    Ok(())
}

fn lower_media_part(part: &MediaPart, hooks: &LoweringHooks<'_>) -> Result<Value> {
    let mime = part.media.media_type.to_ascii_lowercase();
    if let Some(subtype) = mime.strip_prefix("audio/") {
        let data = if hooks.audio_data_url {
            part.media.inline_data_url()
        } else {
            part.media.inline_base64()
        }
        .ok_or_else(|| {
            AiError::invalid_request(
                "OpenAI Chat requires inline media (bytes or base64); url/ref sources must be materialized first",
            )
        })?;
        let subtype = subtype.split(';').next().unwrap_or_default().trim();
        let format = match subtype.strip_prefix("x-").unwrap_or(subtype) {
            "mpeg" => "mp3",
            "wave" | "vnd.wave" => "wav",
            other => other,
        };
        return Ok(
            json!({ "type": "input_audio", "input_audio": { "data": data, "format": format } }),
        );
    }
    if mime == "application/pdf" {
        let data_url = part.media.inline_data_url().ok_or_else(|| {
            AiError::invalid_request(
                "OpenAI Chat requires inline media (bytes or base64); url/ref sources must be materialized first",
            )
        })?;
        return Ok(json!({
            "type": "file",
            "file": {
                "filename": part.filename.as_deref().unwrap_or("document.pdf"),
                "file_data": data_url,
            }
        }));
    }
    let kind = part.media.kind();
    if kind != crate::schema::media::MediaKind::Image
        && kind != crate::schema::media::MediaKind::Video
    {
        return Err(AiError::invalid_request(format!(
            "OpenAI Chat does not support media type {}",
            part.media.media_type
        )));
    }
    let url = part.media.wire_url().ok_or_else(|| {
        AiError::invalid_request(
            "OpenAI Chat requires inline media or a URL; provider file references are not supported",
        )
    })?;
    if kind == crate::schema::media::MediaKind::Video {
        return Ok(json!({ "type": "video_url", "video_url": { "url": url } }));
    }
    Ok(json!({ "type": "image_url", "image_url": { "url": url } }))
}

fn is_valid_extra_content(value: &Value) -> bool {
    value
        .as_object()
        .and_then(|o| o.get("google"))
        .and_then(Value::as_object)
        .and_then(|g| g.get("thought_signature"))
        .and_then(Value::as_str)
        .is_some()
}

// =============================================================================
// Reasoning Details Normalization & Merging
// =============================================================================

fn is_known_reasoning_detail(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    match obj.get("type").and_then(Value::as_str) {
        Some("reasoning.text") => obj.get("text").is_none_or(Value::is_string),
        Some("reasoning.summary") => obj.get("summary").is_none_or(Value::is_string),
        Some("reasoning.encrypted") => obj.get("data").is_some_and(Value::is_string),
        Some("summary") => obj.get("summary").is_some_and(Value::is_string),
        Some("encrypted") => obj.get("encrypted").is_some_and(Value::is_string),
        _ => false,
    }
}

fn is_kimi_detail_value(value: &Value) -> bool {
    matches!(
        value
            .as_object()
            .and_then(|o| o.get("type"))
            .and_then(Value::as_str),
        Some("summary" | "encrypted")
    )
}

fn lower_reasoning_detail(value: Value) -> Value {
    let Some(obj) = value.as_object() else {
        return value;
    };
    match obj.get("type").and_then(Value::as_str) {
        Some("summary") => {
            json!({ "type": "summary", "summary": obj.get("summary").and_then(Value::as_str).unwrap_or("") })
        }
        Some("encrypted") => {
            json!({ "type": "encrypted", "encrypted": obj.get("encrypted").and_then(Value::as_str).unwrap_or("") })
        }
        _ => value,
    }
}

fn extract_replay_reasoning_details(
    parts: &[&ReasoningPart],
    metadata_key: &str,
) -> Option<Vec<Value>> {
    let any_array = parts.iter().any(|p| {
        p.native
            .as_ref()
            .and_then(|m| m.get(metadata_key))
            .and_then(|m| m.get("reasoningDetails"))
            .is_some_and(Value::is_array)
    });
    if !any_array {
        return None;
    }
    let mut out = Vec::new();
    for part in parts {
        if let Some(arr) = part
            .native
            .as_ref()
            .and_then(|m| m.get(metadata_key))
            .and_then(|m| m.get("reasoningDetails"))
            .and_then(Value::as_array)
        {
            for item in arr {
                if is_known_reasoning_detail(item) {
                    out.push(lower_reasoning_detail(item.clone()));
                }
            }
        }
    }
    Some(out)
}

fn conflicting_detail_value(prev: Option<&Value>, curr: Option<&Value>) -> bool {
    match (prev, curr) {
        (Some(a), Some(b)) if !a.is_null() && !b.is_null() => a != b,
        _ => false,
    }
}

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn conflicting_details(prev: &Map<String, Value>, curr: &Map<String, Value>) -> bool {
    if conflicting_detail_value(prev.get("id"), curr.get("id"))
        || conflicting_detail_value(prev.get("index"), curr.get("index"))
        || conflicting_detail_value(prev.get("format"), curr.get("format"))
    {
        return true;
    }
    if let (Some(a), Some(b)) = (
        non_empty_str(prev.get("signature")),
        non_empty_str(curr.get("signature")),
    ) && a != b
    {
        return true;
    }
    false
}

fn merge_detail_value(prev: Option<&Value>, curr: Option<&Value>) -> Option<Value> {
    let truthy = |v: Option<&Value>| match v {
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    };
    if truthy(prev) {
        prev.cloned()
    } else if truthy(curr) {
        curr.cloned()
    } else if prev.is_some() {
        prev.cloned()
    } else {
        curr.cloned()
    }
}

fn merge_reasoning_detail(prev: &Value, curr: &Value) -> Option<Value> {
    let (Some(p), Some(c)) = (prev.as_object(), curr.as_object()) else {
        return None;
    };
    if conflicting_details(p, c) {
        return None;
    }
    let pt = p.get("type").and_then(Value::as_str)?;
    let ct = c.get("type").and_then(Value::as_str)?;
    if pt != ct {
        return None;
    }
    match pt {
        "reasoning.text" => {
            let mut merged = p.clone();
            for (k, v) in c {
                merged.insert(k.clone(), v.clone());
            }
            let combined = format!(
                "{}{}",
                p.get("text").and_then(Value::as_str).unwrap_or(""),
                c.get("text").and_then(Value::as_str).unwrap_or("")
            );
            merged.insert("text".into(), Value::String(combined));
            if let Some(sig) = merge_detail_value(p.get("signature"), c.get("signature")) {
                merged.insert("signature".into(), sig);
            }
            if let Some(fmt) = merge_detail_value(p.get("format"), c.get("format")) {
                merged.insert("format".into(), fmt);
            }
            Some(Value::Object(merged))
        }
        "reasoning.summary" => {
            let mut merged = p.clone();
            for (k, v) in c {
                merged.insert(k.clone(), v.clone());
            }
            let combined = format!(
                "{}{}",
                p.get("summary").and_then(Value::as_str).unwrap_or(""),
                c.get("summary").and_then(Value::as_str).unwrap_or("")
            );
            merged.insert("summary".into(), Value::String(combined));
            if let Some(sig) = merge_detail_value(p.get("signature"), c.get("signature")) {
                merged.insert("signature".into(), sig);
            }
            if let Some(fmt) = merge_detail_value(p.get("format"), c.get("format")) {
                merged.insert("format".into(), fmt);
            }
            Some(Value::Object(merged))
        }
        "summary" => {
            let mut merged = p.clone();
            for (k, v) in c {
                merged.insert(k.clone(), v.clone());
            }
            let combined = format!(
                "{}{}",
                p.get("summary").and_then(Value::as_str).unwrap_or(""),
                c.get("summary").and_then(Value::as_str).unwrap_or("")
            );
            merged.insert("summary".into(), Value::String(combined));
            Some(Value::Object(merged))
        }
        _ => None,
    }
}

fn append_reasoning_details(acc: &mut Vec<Value>, incoming: &[Value]) {
    for detail in incoming {
        if let Some(last) = acc.last_mut()
            && let Some(merged) = merge_reasoning_detail(last, detail)
        {
            *last = merged;
            continue;
        }
        acc.push(detail.clone());
    }
}

fn detail_text(details: &[Value], hide_kimi_summary: bool) -> Option<String> {
    let mut buf = String::new();
    for d in details {
        let Some(obj) = d.as_object() else {
            continue;
        };
        match obj.get("type").and_then(Value::as_str) {
            Some("reasoning.text") => {
                if let Some(t) = obj.get("text").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    buf.push_str(t);
                }
            }
            Some("reasoning.summary") => {
                if let Some(s) = obj.get("summary").and_then(Value::as_str)
                    && !s.is_empty()
                {
                    buf.push_str(s);
                }
            }
            Some("summary") if !hide_kimi_summary => {
                if let Some(s) = obj.get("summary").and_then(Value::as_str)
                    && !s.is_empty()
                {
                    buf.push_str(s);
                }
            }
            _ => {}
        }
    }
    (!buf.is_empty()).then_some(buf)
}

// =============================================================================
// Borrowed Wire Chunk Deserialization (Zero-Copy Fast Path)
// =============================================================================

/// Generates fallback `Visitor` methods that skip unexpected JSON types and return `$none`.
macro_rules! ignore_other_json {
    (@common $none:expr) => {
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any JSON value")
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok($none)
        }
        fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok($none)
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
            Ok($none)
        }
    };
    (@nums $none:expr) => {
        fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
            Ok($none)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
            Ok($none)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
            Ok($none)
        }
    };
    (@str $none:expr) => {
        fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
            Ok($none)
        }
    };
    (@seq $none:expr) => {
        fn visit_seq<A: SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok($none)
        }
    };
    (@map $none:expr) => {
        fn visit_map<A: MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok($none)
        }
    };
    (except_str => $none:expr) => {
        ignore_other_json!(@common $none);
        ignore_other_json!(@nums $none);
        ignore_other_json!(@seq $none);
        ignore_other_json!(@map $none);
    };
    (except_int => $none:expr) => {
        ignore_other_json!(@common $none);
        fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
            Ok($none)
        }
        ignore_other_json!(@str $none);
        ignore_other_json!(@seq $none);
        ignore_other_json!(@map $none);
    };
    (except_num => $none:expr) => {
        ignore_other_json!(@common $none);
        ignore_other_json!(@str $none);
        ignore_other_json!(@seq $none);
        ignore_other_json!(@map $none);
    };
    (except_seq => $none:expr) => {
        ignore_other_json!(@common $none);
        ignore_other_json!(@nums $none);
        ignore_other_json!(@str $none);
        ignore_other_json!(@map $none);
    };
    (except_map => $none:expr) => {
        ignore_other_json!(@common $none);
        ignore_other_json!(@nums $none);
        ignore_other_json!(@str $none);
        ignore_other_json!(@seq $none);
    };
}

/// Borrows unescaped JSON object keys directly from the input slice (`Cow::deserialize`
/// in `serde` always allocates `Cow::Owned`).
struct BorrowedKey<'a>(Cow<'a, str>);

impl<'de> Deserialize<'de> for BorrowedKey<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = BorrowedKey<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object key")
            }
            fn visit_borrowed_str<E: de::Error>(
                self,
                v: &'de str,
            ) -> std::result::Result<Self::Value, E> {
                Ok(BorrowedKey(Cow::Borrowed(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(BorrowedKey(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Self::Value, E> {
                Ok(BorrowedKey(Cow::Owned(v)))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

struct LossyStr<'a>(Option<Cow<'a, str>>);

impl<'de> Deserialize<'de> for LossyStr<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct LossyStrVisitor;
        impl<'de> Visitor<'de> for LossyStrVisitor {
            type Value = LossyStr<'de>;
            fn visit_borrowed_str<E: de::Error>(
                self,
                v: &'de str,
            ) -> std::result::Result<Self::Value, E> {
                Ok(LossyStr(Some(Cow::Borrowed(v))))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(LossyStr(Some(Cow::Owned(v.to_owned()))))
            }
            fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Self::Value, E> {
                Ok(LossyStr(Some(Cow::Owned(v))))
            }
            ignore_other_json!(except_str => LossyStr(None));
        }
        deserializer.deserialize_any(LossyStrVisitor)
    }
}

struct LossyUsize(Option<usize>);

impl<'de> Deserialize<'de> for LossyUsize {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct LossyUsizeVisitor;
        impl<'de> Visitor<'de> for LossyUsizeVisitor {
            type Value = LossyUsize;
            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
                Ok(LossyUsize(Some(v as usize)))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
                Ok(LossyUsize(usize::try_from(v).ok()))
            }
            ignore_other_json!(except_int => LossyUsize(None));
        }
        deserializer.deserialize_any(LossyUsizeVisitor)
    }
}

struct LossyF64(Option<f64>);

impl<'de> Deserialize<'de> for LossyF64 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct LossyF64Visitor;
        impl<'de> Visitor<'de> for LossyF64Visitor {
            type Value = LossyF64;
            fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<Self::Value, E> {
                Ok(LossyF64(Some(v)))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
                Ok(LossyF64(Some(v as f64)))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
                Ok(LossyF64(Some(v as f64)))
            }
            ignore_other_json!(except_num => LossyF64(None));
        }
        deserializer.deserialize_any(LossyF64Visitor)
    }
}

struct LossyUsageMap(Option<Map<String, Value>>);

impl<'de> Deserialize<'de> for LossyUsageMap {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let val = Value::deserialize(deserializer)?;
        Ok(LossyUsageMap(match val {
            Value::Object(map) => Some(map),
            _ => None,
        }))
    }
}

/// First triggered category key (in wire order) from `copilot_annotations` or
/// `content_filter_results`, matching `ProviderShared.contentFilterCategory`.
struct LossyContentFilterCategory(Option<String>);

impl<'de> Deserialize<'de> for LossyContentFilterCategory {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct CategoryVisitor;
        impl<'de> Visitor<'de> for CategoryVisitor {
            type Value = LossyContentFilterCategory;
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut found = None;
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    if found.is_some() {
                        map.next_value::<IgnoredAny>()?;
                        continue;
                    }
                    let value = map.next_value::<Value>()?;
                    if is_content_filter_triggered(&value) {
                        found = Some(key.0.into_owned());
                    }
                }
                Ok(LossyContentFilterCategory(found))
            }
            ignore_other_json!(except_map => LossyContentFilterCategory(None));
        }
        deserializer.deserialize_any(CategoryVisitor)
    }
}

fn is_content_filter_triggered(value: &Value) -> bool {
    match value {
        Value::Object(map) if map.contains_key("filtered") => {
            map.get("filtered").and_then(Value::as_bool) == Some(true)
        }
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

struct LossyCopilotNano(Option<f64>);

impl<'de> Deserialize<'de> for LossyCopilotNano {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct CopilotVisitor;
        impl<'de> Visitor<'de> for CopilotVisitor {
            type Value = LossyCopilotNano;
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut total_nano_aiu = None;
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    if key.0 == "total_nano_aiu" {
                        total_nano_aiu = map.next_value::<LossyF64>()?.0;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(LossyCopilotNano(total_nano_aiu))
            }
            ignore_other_json!(except_map => LossyCopilotNano(None));
        }
        deserializer.deserialize_any(CopilotVisitor)
    }
}

#[derive(Default)]
struct WireToolFunction<'a> {
    name: Option<Cow<'a, str>>,
    arguments: Option<Cow<'a, str>>,
}

struct LossyToolFunction<'a>(Option<WireToolFunction<'a>>);

impl<'de> Deserialize<'de> for LossyToolFunction<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct FnVisitor;
        impl<'de> Visitor<'de> for FnVisitor {
            type Value = LossyToolFunction<'de>;
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = WireToolFunction::default();
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    match key.0.as_ref() {
                        "name" => out.name = map.next_value::<LossyStr<'de>>()?.0,
                        "arguments" => out.arguments = map.next_value::<LossyStr<'de>>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(LossyToolFunction(Some(out)))
            }
            ignore_other_json!(except_map => LossyToolFunction(None));
        }
        deserializer.deserialize_any(FnVisitor)
    }
}

#[derive(Default)]
struct WireToolCustom<'a> {
    name: Option<Cow<'a, str>>,
    input: Option<Cow<'a, str>>,
}

struct LossyToolCustom<'a>(Option<WireToolCustom<'a>>);

impl<'de> Deserialize<'de> for LossyToolCustom<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct CustomVisitor;
        impl<'de> Visitor<'de> for CustomVisitor {
            type Value = LossyToolCustom<'de>;
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = WireToolCustom::default();
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    match key.0.as_ref() {
                        "name" => out.name = map.next_value::<LossyStr<'de>>()?.0,
                        "input" => out.input = map.next_value::<LossyStr<'de>>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(LossyToolCustom(Some(out)))
            }
            ignore_other_json!(except_map => LossyToolCustom(None));
        }
        deserializer.deserialize_any(CustomVisitor)
    }
}

#[derive(Default)]
struct WireToolCallDelta<'a> {
    index: Option<usize>,
    id: Option<Cow<'a, str>>,
    function: Option<WireToolFunction<'a>>,
    custom: Option<WireToolCustom<'a>>,
    extra_content: Option<Value>,
}

struct LossyToolCallItem<'a>(Option<WireToolCallDelta<'a>>);

impl<'de> Deserialize<'de> for LossyToolCallItem<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ItemVisitor;
        impl<'de> Visitor<'de> for ItemVisitor {
            type Value = LossyToolCallItem<'de>;
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = WireToolCallDelta::default();
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    match key.0.as_ref() {
                        "index" => out.index = map.next_value::<LossyUsize>()?.0,
                        "id" => out.id = map.next_value::<LossyStr<'de>>()?.0,
                        "function" => out.function = map.next_value::<LossyToolFunction<'de>>()?.0,
                        "custom" => out.custom = map.next_value::<LossyToolCustom<'de>>()?.0,
                        "extra_content" => {
                            let val = map.next_value::<Value>()?;
                            if is_valid_extra_content(&val) {
                                out.extra_content = Some(val);
                            }
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(LossyToolCallItem(Some(out)))
            }
            ignore_other_json!(except_map => LossyToolCallItem(None));
        }
        deserializer.deserialize_any(ItemVisitor)
    }
}

struct LossyToolCalls<'a>(Option<Vec<Option<WireToolCallDelta<'a>>>>);

impl<'de> Deserialize<'de> for LossyToolCalls<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct SeqVisitor;
        impl<'de> Visitor<'de> for SeqVisitor {
            type Value = LossyToolCalls<'de>;
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<LossyToolCallItem<'de>>()? {
                    out.push(item.0);
                }
                Ok(LossyToolCalls(Some(out)))
            }
            ignore_other_json!(except_seq => LossyToolCalls(None));
        }
        deserializer.deserialize_any(SeqVisitor)
    }
}

struct LossyReasoningDetails(Option<Vec<Value>>);

impl<'de> Deserialize<'de> for LossyReasoningDetails {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let val = Value::deserialize(deserializer)?;
        Ok(LossyReasoningDetails(match val {
            Value::Array(arr) => Some(arr.into_iter().filter(is_known_reasoning_detail).collect()),
            _ => None,
        }))
    }
}

#[derive(Default)]
struct WireDelta<'a> {
    content: Option<Cow<'a, str>>,
    refusal: Option<Cow<'a, str>>,
    configured_reasoning: Option<Cow<'a, str>>,
    reasoning_content: Option<Cow<'a, str>>,
    reasoning: Option<Cow<'a, str>>,
    reasoning_text: Option<Cow<'a, str>>,
    reasoning_details: Option<Vec<Value>>,
    reasoning_opaque: Option<Cow<'a, str>>,
    copilot_annotation: Option<String>,
    tool_calls: Option<Vec<Option<WireToolCallDelta<'a>>>>,
}

#[derive(Clone, Copy)]
struct WireDeltaSeed<'c> {
    configured_reasoning_field: Option<&'c str>,
}

impl<'de, 'c> DeserializeSeed<'de> for WireDeltaSeed<'c> {
    type Value = Option<WireDelta<'de>>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        struct DeltaVisitor<'c> {
            configured: Option<&'c str>,
        }
        impl<'de, 'c> Visitor<'de> for DeltaVisitor<'c> {
            type Value = Option<WireDelta<'de>>;
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = WireDelta::default();
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    match key.0.as_ref() {
                        "content" => out.content = map.next_value::<LossyStr<'de>>()?.0,
                        "refusal" => out.refusal = map.next_value::<LossyStr<'de>>()?.0,
                        "reasoning_content" => {
                            out.reasoning_content = map.next_value::<LossyStr<'de>>()?.0;
                        }
                        "reasoning" => out.reasoning = map.next_value::<LossyStr<'de>>()?.0,
                        "reasoning_text" => {
                            out.reasoning_text = map.next_value::<LossyStr<'de>>()?.0;
                        }
                        "reasoning_details" => {
                            out.reasoning_details = map.next_value::<LossyReasoningDetails>()?.0;
                        }
                        "reasoning_opaque" => {
                            out.reasoning_opaque = map.next_value::<LossyStr<'de>>()?.0;
                        }
                        "copilot_annotations" => {
                            out.copilot_annotation =
                                map.next_value::<LossyContentFilterCategory>()?.0;
                        }
                        "tool_calls" => out.tool_calls = map.next_value::<LossyToolCalls<'de>>()?.0,
                        other if self.configured == Some(other) => {
                            out.configured_reasoning = map.next_value::<LossyStr<'de>>()?.0;
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(Some(out))
            }
            ignore_other_json!(except_map => None);
        }
        deserializer.deserialize_any(DeltaVisitor {
            configured: self.configured_reasoning_field,
        })
    }
}

#[derive(Default)]
struct WireChoice<'a> {
    finish_reason: Option<Cow<'a, str>>,
    native_finish_reason: Option<Cow<'a, str>>,
    content_filter_result: Option<String>,
    usage: Option<Map<String, Value>>,
    delta: Option<WireDelta<'a>>,
}

#[derive(Clone, Copy)]
struct WireChoiceSeed<'c> {
    configured_reasoning_field: Option<&'c str>,
}

impl<'de, 'c> DeserializeSeed<'de> for WireChoiceSeed<'c> {
    type Value = Option<WireChoice<'de>>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        struct ChoiceVisitor<'c> {
            configured: Option<&'c str>,
        }
        impl<'de, 'c> Visitor<'de> for ChoiceVisitor<'c> {
            type Value = Option<WireChoice<'de>>;
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = WireChoice::default();
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    match key.0.as_ref() {
                        "finish_reason" => out.finish_reason = map.next_value::<LossyStr<'de>>()?.0,
                        "native_finish_reason" => {
                            out.native_finish_reason = map.next_value::<LossyStr<'de>>()?.0;
                        }
                        "content_filter_results" => {
                            out.content_filter_result =
                                map.next_value::<LossyContentFilterCategory>()?.0;
                        }
                        "usage" => out.usage = map.next_value::<LossyUsageMap>()?.0,
                        "delta" => {
                            out.delta = map.next_value_seed(WireDeltaSeed {
                                configured_reasoning_field: self.configured,
                            })?;
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(Some(out))
            }
            ignore_other_json!(except_map => None);
        }
        deserializer.deserialize_any(ChoiceVisitor {
            configured: self.configured_reasoning_field,
        })
    }
}

#[derive(Clone, Copy)]
struct FirstChoiceSeed<'c> {
    configured_reasoning_field: Option<&'c str>,
}

impl<'de, 'c> DeserializeSeed<'de> for FirstChoiceSeed<'c> {
    type Value = Option<WireChoice<'de>>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        struct ChoicesVisitor<'c> {
            configured: Option<&'c str>,
        }
        impl<'de, 'c> Visitor<'de> for ChoicesVisitor<'c> {
            type Value = Option<WireChoice<'de>>;
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let first = seq
                    .next_element_seed(WireChoiceSeed {
                        configured_reasoning_field: self.configured,
                    })?
                    .flatten();
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(first)
            }
            ignore_other_json!(except_seq => None);
        }
        deserializer.deserialize_any(ChoicesVisitor {
            configured: self.configured_reasoning_field,
        })
    }
}

#[derive(Default)]
struct WireChatChunk<'a> {
    error: Option<Value>,
    usage: Option<Map<String, Value>>,
    copilot_nano_aiu: Option<f64>,
    first_choice: Option<WireChoice<'a>>,
}

#[derive(Clone, Copy)]
struct WireChatChunkSeed<'c> {
    configured_reasoning_field: Option<&'c str>,
}

impl<'de, 'c> DeserializeSeed<'de> for WireChatChunkSeed<'c> {
    type Value = WireChatChunk<'de>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        struct ChunkVisitor<'c> {
            configured: Option<&'c str>,
        }
        impl<'de, 'c> Visitor<'de> for ChunkVisitor<'c> {
            type Value = WireChatChunk<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = WireChatChunk::default();
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    match key.0.as_ref() {
                        "error" => {
                            let val = map.next_value::<Value>()?;
                            if !val.is_null() {
                                out.error = Some(val);
                            }
                        }
                        "usage" => out.usage = map.next_value::<LossyUsageMap>()?.0,
                        "copilot_usage" => {
                            out.copilot_nano_aiu = map.next_value::<LossyCopilotNano>()?.0;
                        }
                        "choices" => {
                            out.first_choice = map.next_value_seed(FirstChoiceSeed {
                                configured_reasoning_field: self.configured,
                            })?;
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
        }
        deserializer.deserialize_map(ChunkVisitor {
            configured: self.configured_reasoning_field,
        })
    }
}

// =============================================================================
// Streaming Parser State Machine
// =============================================================================

#[derive(Debug, Clone)]
struct ActiveTool {
    id: String,
    name: String,
    arguments: String,
    extra_content: Option<Value>,
    header: Option<String>,
}

#[derive(Debug, Default)]
struct PendingTool {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
    extra_content: Option<Value>,
}

#[derive(Debug)]
enum ToolSlot {
    Pending(PendingTool),
    Active(ActiveTool),
}

impl ToolSlot {
    fn id(&self) -> Option<&str> {
        match self {
            Self::Pending(p) => p.id.as_deref(),
            Self::Active(a) => Some(a.id.as_str()),
        }
    }

    fn name(&self) -> Option<&str> {
        match self {
            Self::Pending(p) => p.name.as_deref(),
            Self::Active(a) => Some(a.name.as_str()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockPhase {
    Idle,
    Open,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamPhase {
    Active,
    Finalized,
}

/// Reusable streaming state machine for OpenAI Chat Completions and its dialects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReasoningTextState {
    Unseen,
    Seen,
}

pub struct ParserState {
    metadata_key: String,
    configured_reasoning_field: Option<String>,
    observed_reasoning_field: Option<String>,
    reasoning_text: ReasoningTextState,
    reasoning_details: Option<Vec<Value>>,
    reasoning_opaque: Option<String>,
    require_finish_reason: bool,
    custom_tools: BTreeMap<String, CustomToolSpec>,
    custom_calls: BTreeSet<usize>,
    text_phase: BlockPhase,
    reasoning_phase: BlockPhase,
    tools: BTreeMap<usize, ToolSlot>,
    finished_tool_events: Vec<StreamEvent>,
    next_tool_index: usize,
    latest_tool_index: Option<usize>,
    /// Where a wire `index` reused by a call with a new `id` now points, so its later chunks follow that call.
    tool_index_aliases: BTreeMap<usize, usize>,
    usage: Option<Usage>,
    finish: Option<FinishDetails>,
    refused: bool,
    stream_phase: StreamPhase,
}

impl ParserState {
    pub fn from_request(request: &TextRequest) -> Self {
        Self {
            metadata_key: request.model.metadata_key().to_owned(),
            configured_reasoning_field: request.model.compatibility().reasoning_field.clone(),
            observed_reasoning_field: None,
            reasoning_text: ReasoningTextState::Unseen,
            reasoning_details: None,
            reasoning_opaque: None,
            require_finish_reason: request
                .model
                .compatibility()
                .require_finish_reason
                .unwrap_or(true),
            custom_tools: openai_freeform::tools(request),
            custom_calls: BTreeSet::new(),
            text_phase: BlockPhase::Idle,
            reasoning_phase: BlockPhase::Idle,
            tools: BTreeMap::new(),
            finished_tool_events: Vec::new(),
            next_tool_index: 0,
            latest_tool_index: None,
            tool_index_aliases: BTreeMap::new(),
            usage: None,
            finish: None,
            refused: false,
            stream_phase: StreamPhase::Active,
        }
    }

    #[cfg(feature = "venice")]
    pub fn latest_tool_index(&self) -> Option<usize> {
        self.latest_tool_index
    }

    pub fn tool_id_at(&self, index: usize) -> Option<&str> {
        self.tools.get(&index).and_then(ToolSlot::id)
    }

    pub(crate) fn step_str_into(
        &mut self,
        raw_str: &str,
        out: &mut VecDeque<StreamEvent>,
    ) -> Result<()> {
        let first_non_ws = raw_str
            .bytes()
            .find(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
        if first_non_ws != Some(b'{') {
            return match serde_json::from_str::<IgnoredAny>(raw_str) {
                Ok(_) => Err(AiError::invalid_output(
                    ADAPTER,
                    "Failed to decode OpenAI Chat chunk: expected JSON object",
                    Some(raw_str.to_owned()),
                )),
                Err(err) => Err(AiError::invalid_output(
                    ADAPTER,
                    format!("Invalid JSON in OpenAI Chat SSE chunk: {err}"),
                    Some(raw_str.to_owned()),
                )),
            };
        }
        let configured = self
            .configured_reasoning_field
            .as_deref()
            .or(self.observed_reasoning_field.as_deref());
        let mut de = serde_json::Deserializer::from_str(raw_str);
        let chunk = WireChatChunkSeed {
            configured_reasoning_field: configured,
        }
        .deserialize(&mut de)
        .and_then(|chunk| {
            de.end()?;
            Ok(chunk)
        })
        .map_err(|err| {
            AiError::invalid_output(
                ADAPTER,
                format!("Invalid JSON in OpenAI Chat SSE chunk: {err}"),
                Some(raw_str.to_owned()),
            )
        })?;
        self.step_chunk(chunk, raw_str, out)
    }

    pub fn step(&mut self, raw: &Value, raw_str: &str) -> Result<Vec<StreamEvent>> {
        let configured = self
            .configured_reasoning_field
            .as_deref()
            .or(self.observed_reasoning_field.as_deref());
        let chunk = WireChatChunkSeed {
            configured_reasoning_field: configured,
        }
        .deserialize(raw)
        .map_err(|_| {
            AiError::invalid_output(
                ADAPTER,
                "Failed to decode OpenAI Chat chunk: expected JSON object",
                Some(raw_str.to_owned()),
            )
        })?;
        let mut out = VecDeque::new();
        self.step_chunk(chunk, raw_str, &mut out)?;
        Ok(out.into_iter().collect())
    }

    fn step_chunk(
        &mut self,
        chunk: WireChatChunk<'_>,
        raw_str: &str,
        events: &mut VecDeque<StreamEvent>,
    ) -> Result<()> {
        if let Some(err_val) = chunk.error {
            let msg = err_val
                .as_object()
                .and_then(|o| o.get("message"))
                .and_then(Value::as_str)
                .or_else(|| err_val.as_str())
                .unwrap_or("OpenAI Chat stream error");
            let status = err_val
                .as_object()
                .and_then(|o| o.get("code"))
                .and_then(Value::as_u64)
                .and_then(|c| u16::try_from(c).ok())
                .filter(|c| (100..=599).contains(c));
            return Err(classify_provider_failure(ProviderFailureInput {
                message: msg.to_owned(),
                status,
                raw_body: Some(raw_str.to_owned()),
                data: None,
                http: None,
                retry_after_ms: None,
                rate_limit: None,
            }));
        }

        let mut choice = chunk.first_choice;
        let usage_map = chunk
            .usage
            .or_else(|| choice.as_mut().and_then(|c| c.usage.take()));
        if let Some(usage_obj) = usage_map {
            self.usage = Some(map_usage(
                usage_obj,
                &self.metadata_key,
                chunk.copilot_nano_aiu,
            ));
        }

        let Some(mut choice) = choice else {
            return Ok(());
        };

        let mut choice_finish: Option<FinishDetails> = None;

        if let Some(raw_reason) = choice.finish_reason.as_deref().filter(|s| !s.is_empty()) {
            let mut details = map_finish_reason(raw_reason, raw_str)?;
            if let Some(native_raw) = choice.native_finish_reason.as_deref() {
                details = details.with_raw(native_raw);
            }
            if raw_reason == "content_filter"
                && let Some(category) = choice
                    .delta
                    .as_mut()
                    .and_then(|d| d.copilot_annotation.take())
                    .or(choice.content_filter_result)
            {
                details = details.with_detail(category);
            }
            choice_finish = Some(details);
        }

        if let Some(mut delta) = choice.delta {
            let tool_deltas = delta.tool_calls.take().unwrap_or_default();

            if self.finish.is_some()
                && tool_deltas.iter().flatten().any(|tc| {
                    tc.id.as_deref().is_some_and(|s| !s.is_empty())
                        || tc.function.as_ref().is_some_and(|f| {
                            f.name.as_deref().is_some_and(|s| !s.is_empty())
                                || f.arguments.as_deref().is_some_and(|s| !s.is_empty())
                        })
                        || tc
                            .custom
                            .as_ref()
                            .and_then(|c| c.input.as_deref())
                            .is_some_and(|s| !s.is_empty())
                })
            {
                return Err(AiError::invalid_output(
                    ADAPTER,
                    "OpenAI Chat received content after the finish reason",
                    Some(raw_str.to_owned()),
                ));
            }

            // 1. Reasoning delta & structured reasoning_details
            let scalar = match extract_reasoning_delta(
                &mut delta,
                self.configured_reasoning_field
                    .as_deref()
                    .or(self.observed_reasoning_field.as_deref()),
            ) {
                Some((field, text)) => {
                    if self.observed_reasoning_field.is_none() {
                        self.observed_reasoning_field = Some(field.to_owned());
                    }
                    self.reasoning_text = ReasoningTextState::Seen;
                    Some(text)
                }
                None => None,
            };
            let detail_delta = delta.reasoning_details.take();
            if let Some(ref incoming) = detail_delta {
                let details = self.reasoning_details.get_or_insert_with(Vec::new);
                append_reasoning_details(details, incoming);
            }
            if let Some(op) = delta.reasoning_opaque.filter(|s| !s.is_empty()) {
                self.reasoning_opaque = Some(op.into_owned());
            }

            let reasoning_text = detail_delta
                .as_deref()
                .filter(|d| !d.is_empty())
                .and_then(|d| detail_text(d, self.reasoning_text == ReasoningTextState::Seen))
                .or_else(|| scalar.map(Cow::into_owned));

            let has_visible_or_tool = delta.content.as_deref().is_some_and(|s| !s.is_empty())
                || delta.refusal.as_deref().is_some_and(|s| !s.is_empty())
                || !tool_deltas.is_empty();

            if let Some(text) = reasoning_text {
                let delta_meta = self.reasoning_delta_metadata();
                if self.reasoning_phase == BlockPhase::Idle {
                    self.reasoning_phase = BlockPhase::Open;
                    events.push_back(StreamEvent::ReasoningStart(ReasoningStartEvent {
                        id: "reasoning-0".into(),
                        native: delta_meta.clone(),
                    }));
                }
                events.push_back(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                    id: "reasoning-0".into(),
                    text,
                    native: delta_meta,
                }));
            } else if (self.reasoning_details.is_some() || self.reasoning_opaque.is_some())
                && self.reasoning_phase == BlockPhase::Idle
                && has_visible_or_tool
            {
                self.reasoning_phase = BlockPhase::Open;
                events.push_back(StreamEvent::ReasoningStart(ReasoningStartEvent {
                    id: "reasoning-0".into(),
                    native: self.reasoning_delta_metadata(),
                }));
            }

            // 2. Visible text delta
            if let Some(text) = delta.content.filter(|s| !s.is_empty()) {
                if self.text_phase == BlockPhase::Idle {
                    self.text_phase = BlockPhase::Open;
                    events.push_back(StreamEvent::TextStart(TextStartEvent {
                        id: "text-0".into(),
                        native: None,
                    }));
                }
                events.push_back(StreamEvent::TextDelta(TextDeltaEvent {
                    id: "text-0".into(),
                    text: text.into_owned(),
                    native: None,
                }));
            }

            // 3. Structured refusal delta -> visible text + content-filter finish
            if let Some(refusal) = delta.refusal.filter(|s| !s.is_empty()) {
                if self.text_phase == BlockPhase::Idle {
                    self.text_phase = BlockPhase::Open;
                    events.push_back(StreamEvent::TextStart(TextStartEvent {
                        id: "text-0".into(),
                        native: None,
                    }));
                }
                events.push_back(StreamEvent::TextDelta(TextDeltaEvent {
                    id: "text-0".into(),
                    text: refusal.into_owned(),
                    native: None,
                }));
                self.refused = true;
            }

            // 4. Streaming tool_calls deltas
            let batch_len = tool_deltas.len();
            for (position, tc) in tool_deltas.into_iter().enumerate() {
                if let Some(tc) = tc {
                    self.handle_tool_delta(position, batch_len, tc, events)?;
                }
            }
        }

        if let Some(finish) = choice_finish {
            if can_finalize_tools(finish.reason) && self.finish.is_none() {
                if self
                    .tools
                    .values()
                    .any(|slot| matches!(slot, ToolSlot::Pending(_)))
                {
                    return Err(AiError::invalid_output(
                        ADAPTER,
                        "OpenAI Chat tool call delta is missing id or name",
                        Some(raw_str.to_owned()),
                    ));
                }
                if !self.tools.is_empty() {
                    let flushed = self.flush_tools();
                    self.finished_tool_events.extend(flushed);
                }
            }
            if self.finish.is_none() {
                self.finish = Some(finish);
            }
        }

        Ok(())
    }

    fn handle_tool_delta(
        &mut self,
        position: usize,
        batch_len: usize,
        tc: WireToolCallDelta<'_>,
        events: &mut VecDeque<StreamEvent>,
    ) -> Result<()> {
        let tc_id = tc.id.as_deref().filter(|s| !s.is_empty());
        let matched = self.find_tool_index_by_id(tc_id);
        let fallback = if batch_len > 1 {
            position
        } else {
            self.latest_tool_index.unwrap_or(position)
        };
        let fallback_id = self.tool_id_at(fallback);
        // Some (Ollama) send every parallel call at the same `index`, each with a new `id`: that `index` then names
        // the newest call.
        let wire = tc.index.map(|index| {
            self.tool_index_aliases
                .get(&index)
                .copied()
                .unwrap_or(index)
        });
        let reused = match (tc_id, wire.and_then(|index| self.tool_id_at(index))) {
            (Some(id), Some(occupant)) => occupant != id,
            _ => false,
        };
        let slot = if reused {
            Some(matched.unwrap_or(self.next_tool_index))
        } else {
            wire
        };
        let index = slot.or(matched).unwrap_or_else(|| {
            if let (Some(id), Some(existing)) = (tc_id, fallback_id)
                && existing != id
            {
                self.next_tool_index
            } else {
                fallback
            }
        });
        if let (true, Some(raw)) = (reused, tc.index) {
            self.tool_index_aliases.insert(raw, index);
        }

        self.latest_tool_index = Some(index);
        self.next_tool_index = self.next_tool_index.max(index.saturating_add(1));

        let name = tc
            .function
            .as_ref()
            .and_then(|f| f.name.as_deref())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                tc.custom
                    .as_ref()
                    .and_then(|c| c.name.as_deref())
                    .filter(|s| !s.is_empty())
            });
        let existing_name = self
            .tools
            .get(&index)
            .and_then(ToolSlot::name)
            .or(name)
            .unwrap_or("");
        let fragment = if let Some(c) = &tc.custom {
            let opening = self.custom_calls.insert(index);
            let raw = c.input.as_deref().unwrap_or("");
            if opening {
                openai_freeform::stream_start(self.custom_tools.get(existing_name), raw)
            } else {
                openai_freeform::stream_delta(raw)
            }
        } else {
            tc.function
                .as_ref()
                .and_then(|f| f.arguments.as_deref())
                .unwrap_or("")
                .to_owned()
        };
        let extra = tc.extra_content;

        if let Some(ToolSlot::Active(active)) = self.tools.get_mut(&index) {
            if !fragment.is_empty() {
                active.arguments.push_str(&fragment);
                events.push_back(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                    id: active.id.clone(),
                    name: active.name.clone(),
                    namespace: None,
                    text: fragment,
                }));
            }
            if active.extra_content.is_none() && extra.is_some() {
                active.extra_content = extra;
            }
            return Ok(());
        }

        let slot = self
            .tools
            .entry(index)
            .or_insert_with(|| ToolSlot::Pending(PendingTool::default()));
        if let ToolSlot::Pending(pending) = slot {
            if pending.id.is_none() {
                pending.id = tc_id.map(str::to_owned);
            }
            if pending.name.is_none() {
                pending.name = name.map(str::to_owned);
            }
            pending.arguments.push_str(&fragment);
            if pending.extra_content.is_none() && extra.is_some() {
                pending.extra_content = extra;
            }

            if pending.id.is_some()
                && pending.name.is_some()
                && let (Some(id), Some(name)) = (pending.id.take(), pending.name.take())
            {
                let arguments = std::mem::take(&mut pending.arguments);
                let extra_content = pending.extra_content.take();
                *slot = ToolSlot::Active(ActiveTool {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                    extra_content: extra_content.clone(),
                    header: None,
                });
                let native = self.tool_native(extra_content.as_ref(), None);
                events.push_back(StreamEvent::ToolInputStart(ToolInputStartEvent {
                    id: id.clone(),
                    name: name.clone(),
                    namespace: None,
                    provider_executed: None,
                    native,
                }));
                if !arguments.is_empty() {
                    events.push_back(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                        id,
                        name,
                        namespace: None,
                        text: arguments,
                    }));
                }
            }
        }

        Ok(())
    }

    fn find_tool_index_by_id(&self, id: Option<&str>) -> Option<usize> {
        let id = id?;
        self.tools
            .iter()
            .find(|(_, slot)| slot.id() == Some(id))
            .map(|(&idx, _)| idx)
    }

    fn tool_native(
        &self,
        extra_content: Option<&Value>,
        header: Option<&str>,
    ) -> Option<NativeMetadata> {
        let mut inner = Map::new();
        if let Some(extra) = extra_content {
            inner.insert("extraContent".into(), extra.clone());
        }
        if let Some(h) = header {
            inner.insert("header".into(), Value::String(h.to_owned()));
        }
        if inner.is_empty() {
            return None;
        }
        let mut meta = NativeMetadata::new();
        meta.insert(self.metadata_key.clone(), inner);
        Some(meta)
    }

    fn reasoning_delta_metadata(&self) -> Option<NativeMetadata> {
        let field = self
            .configured_reasoning_field
            .as_deref()
            .or(self.observed_reasoning_field.as_deref())?;
        let mut inner = Map::with_capacity(1);
        inner.insert("reasoningField".into(), Value::String(field.to_owned()));
        let mut meta = NativeMetadata::new();
        meta.insert(self.metadata_key.clone(), inner);
        Some(meta)
    }

    fn reasoning_final_metadata(&self) -> Option<NativeMetadata> {
        let mut inner = Map::new();
        if let Some(field) = self
            .configured_reasoning_field
            .as_deref()
            .or(self.observed_reasoning_field.as_deref())
        {
            inner.insert("reasoningField".into(), Value::String(field.to_owned()));
        }
        if let Some(details) = &self.reasoning_details {
            inner.insert("reasoningDetails".into(), Value::Array(details.clone()));
        }
        if let Some(op) = &self.reasoning_opaque {
            inner.insert("reasoningOpaque".into(), Value::String(op.clone()));
        }
        if inner.is_empty() {
            return None;
        }
        let mut meta = NativeMetadata::new();
        meta.insert(self.metadata_key.clone(), inner);
        Some(meta)
    }

    fn close_reasoning(&mut self, events: &mut Vec<StreamEvent>) {
        if (self.reasoning_details.is_some() || self.reasoning_opaque.is_some())
            && self.reasoning_phase == BlockPhase::Idle
        {
            self.reasoning_phase = BlockPhase::Open;
            events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                id: "reasoning-0".into(),
                native: self.reasoning_delta_metadata(),
            }));
        }
        if self.reasoning_phase == BlockPhase::Open {
            self.reasoning_phase = BlockPhase::Closed;
            events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                id: "reasoning-0".into(),
                text: None,
                native: self.reasoning_final_metadata(),
            }));
        }
    }

    fn close_text(&mut self, events: &mut Vec<StreamEvent>) {
        if self.text_phase == BlockPhase::Open {
            self.text_phase = BlockPhase::Closed;
            events.push(StreamEvent::TextEnd(TextEndEvent {
                id: "text-0".into(),
                text: None,
                native: None,
            }));
        }
    }

    fn flush_tools(&mut self) -> Vec<StreamEvent> {
        let tools = std::mem::take(&mut self.tools);
        let mut out = Vec::with_capacity(tools.len() * 3);
        for (idx, slot) in tools {
            let ToolSlot::Active(mut tool) = slot else {
                continue;
            };
            if self.custom_calls.contains(&idx) {
                let closed = format!("{}{}", tool.arguments, openai_freeform::STREAM_END);
                out.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                    id: tool.id.clone(),
                    name: tool.name.clone(),
                    namespace: None,
                    text: openai_freeform::STREAM_END.to_owned(),
                }));
                let spec = self.custom_tools.get(&tool.name);
                if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&closed)
                    && let Some(raw) = obj
                        .get(openai_freeform::field_name(spec))
                        .and_then(Value::as_str)
                {
                    let (parsed_json, header) = openai_freeform::parse(spec, raw);
                    tool.arguments = parsed_json;
                    tool.header = header;
                } else {
                    tool.arguments = closed;
                }
            }
            let native = self.tool_native(tool.extra_content.as_ref(), tool.header.as_deref());
            out.push(StreamEvent::ToolInputEnd(ToolInputEndEvent {
                id: tool.id.clone(),
                name: tool.name.clone(),
                namespace: None,
                native: native.clone(),
            }));
            out.push(tool_call_from_json_text(
                tool.id,
                tool.name,
                None,
                tool.arguments,
                None,
                native,
            ));
        }
        out
    }

    pub fn finalize(&mut self) -> Result<Vec<StreamEvent>> {
        if self.stream_phase == StreamPhase::Finalized {
            return Ok(Vec::new());
        }
        self.stream_phase = StreamPhase::Finalized;

        if self.finish.is_none() && self.require_finish_reason {
            return Err(AiError::new(
                AiErrorReason::Provider {
                    problem: ProviderProblem::IncompleteStream,
                    retry_after: None,
                },
                "OpenAI Chat stream ended without finish_reason",
            ));
        }

        let mut events = Vec::new();
        self.close_reasoning(&mut events);
        self.close_text(&mut events);

        if self.finish.is_none() && !self.tools.is_empty() {
            let flushed = self.flush_tools();
            self.finished_tool_events.extend(flushed);
        }
        let tool_events = std::mem::take(&mut self.finished_tool_events);
        let has_tool_calls = !tool_events.is_empty();
        events.extend(tool_events);

        let mut finish = self.finish.take().unwrap_or_else(|| {
            FinishDetails::new(if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            })
        });
        if finish.reason == FinishReason::Stop && has_tool_calls {
            finish.reason = FinishReason::ToolCalls;
        }
        if self.refused && finish.reason == FinishReason::Stop {
            finish.reason = FinishReason::ContentFilter;
            finish.raw = Some("refusal".into());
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

fn extract_reasoning_delta<'a, 'c>(
    delta: &mut WireDelta<'a>,
    configured: Option<&'c str>,
) -> Option<(&'c str, Cow<'a, str>)> {
    if let Some(field) = configured {
        let candidate = match field {
            "reasoning_content" => &mut delta.reasoning_content,
            "reasoning" => &mut delta.reasoning,
            "reasoning_text" => &mut delta.reasoning_text,
            _ => &mut delta.configured_reasoning,
        };
        if candidate.as_deref().is_some_and(|s| !s.is_empty())
            && let Some(text) = candidate.take()
        {
            return Some((field, text));
        }
    }
    for (field, slot) in [
        ("reasoning_content", &mut delta.reasoning_content),
        ("reasoning", &mut delta.reasoning),
        ("reasoning_text", &mut delta.reasoning_text),
    ] {
        if slot.as_deref().is_some_and(|s| !s.is_empty())
            && let Some(text) = slot.take()
        {
            return Some((field, text));
        }
    }
    None
}

fn map_finish_reason(raw: &str, body: &str) -> Result<FinishDetails> {
    match raw {
        "error" => Err(AiError::new(
            AiErrorReason::Provider {
                problem: ProviderProblem::Unknown,
                retry_after: None,
            },
            "Provider reported an error (finish_reason: error)",
        )
        .with_body(Some(body.to_owned()))
        .with_code(reported_code(Some(body), None))),
        "network_error" => Err(AiError::new(
            AiErrorReason::Provider {
                problem: ProviderProblem::Internal,
                retry_after: None,
            },
            "Provider reported a network error (finish_reason: network_error)",
        )
        .with_body(Some(body.to_owned()))
        .with_code(reported_code(Some(body), None))),
        "stop" | "end" => Ok(FinishDetails::new(FinishReason::Stop).with_raw(raw)),
        "length" | "model_context_window_exceeded" => {
            Ok(FinishDetails::new(FinishReason::Length).with_raw(raw))
        }
        "content_filter" | "sensitive" => {
            Ok(FinishDetails::new(FinishReason::ContentFilter).with_raw(raw))
        }
        "function_call" | "tool_calls" => {
            Ok(FinishDetails::new(FinishReason::ToolCalls).with_raw(raw))
        }
        other => Ok(FinishDetails::new(FinishReason::Unknown).with_raw(other)),
    }
}

fn map_usage(obj: Map<String, Value>, metadata_key: &str, copilot_nano_aiu: Option<f64>) -> Usage {
    let input = obj.get("prompt_tokens").and_then(Value::as_u64);
    let completion = obj.get("completion_tokens").and_then(Value::as_u64);
    let cached = obj
        .get("prompt_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
        .or_else(|| obj.get("prompt_cache_hit_tokens").and_then(Value::as_u64))
        .or_else(|| obj.get("cached_tokens").and_then(Value::as_u64))
        .or_else(|| obj.get("cache_read_input_tokens").and_then(Value::as_u64));
    let cache_write = obj
        .get("prompt_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| {
            d.get("cache_write_tokens")
                .and_then(Value::as_u64)
                .or_else(|| d.get("cache_creation_input_tokens").and_then(Value::as_u64))
        })
        .or_else(|| {
            obj.get("cache_created_input_tokens")
                .and_then(Value::as_u64)
        });
    let reasoning = obj
        .get("completion_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .or_else(|| obj.get("reasoning_tokens").and_then(Value::as_u64));
    let reported_total = obj.get("total_tokens").and_then(Value::as_u64);
    let output = match (completion, reasoning) {
        (Some(c), Some(r)) if reported_total == sum_tokens(input, Some(c.saturating_add(r))) => {
            Some(c.saturating_add(r))
        }
        _ => completion,
    };
    let non_cached = subtract_tokens(input, sum_tokens(cached, cache_write));
    let total = reported_total.or_else(|| sum_tokens(input, output));
    let cost = obj
        .get("cost")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|usd| UsageCost {
            usd,
            source: UsageCostSource::Provider,
        })
        .or_else(|| {
            copilot_nano_aiu
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|nano| UsageCost {
                    usd: nano / 100_000_000_000.0,
                    source: UsageCostSource::Provider,
                })
        });
    let mut native = NativeMetadata::new();
    native.insert(metadata_key.to_owned(), obj);
    Usage {
        context_tokens: None,
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cached,
        cache_write_input_tokens: cache_write,
        reasoning_tokens: reasoning,
        total_tokens: total,
        web_searches: None,
        cost,
        native: Some(native),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Provider;

    fn test_state() -> ParserState {
        let model = Provider::builder("openai")
            .base_url("https://api.openai.com/v1")
            .api(api())
            .build_builtin()
            .try_model("gpt-4.1-mini")
            .unwrap();
        ParserState::from_request(&TextRequest::prompt(model, "hi"))
    }

    #[test]
    fn keeps_parallel_calls_apart_when_each_new_id_reuses_index_zero() {
        let mut state = test_state();
        let mut out = VecDeque::new();
        for chunk in [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_paris","function":{"name":"lookup","arguments":"{\"city\":\"Paris\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_london","function":{"name":"lookup","arguments":"{\"city\":\""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"London\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        ] {
            state.step_str_into(chunk, &mut out).unwrap();
        }
        out.extend(state.finalize().unwrap());
        let calls: Vec<_> = out
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ToolCall(call) => Some((call.id.clone(), call.input.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            calls,
            [
                (
                    "call_paris".to_owned(),
                    serde_json::json!({ "city": "Paris" })
                ),
                (
                    "call_london".to_owned(),
                    serde_json::json!({ "city": "London" })
                ),
            ]
        );
    }

    #[test]
    fn step_str_distinguishes_non_object_json_from_malformed_json_and_handles_escapes() {
        let mut state = test_state();
        let mut out = VecDeque::new();

        for non_obj in ["[1, 2]", "  42 ", r#""hello""#, "null"] {
            let err = state.step_str_into(non_obj, &mut out).unwrap_err();
            assert!(
                err.message().contains("expected JSON object"),
                "for {non_obj}: {}",
                err.message()
            );
        }

        for malformed in ["not-json", "{broken", r#" { "choices": [] } trailing"#] {
            let err = state.step_str_into(malformed, &mut out).unwrap_err();
            assert!(
                err.message().contains("Invalid JSON"),
                "for {malformed}: {}",
                err.message()
            );
        }

        state
            .step_str_into(
                r#"  {"choices":[{"delta":{"content":"hi\nthere","tool_calls":123},"finish_reason":null}]} "#,
                &mut out,
            )
            .unwrap();
        assert_eq!(out.len(), 2);
        assert!(matches!(&out[1], StreamEvent::TextDelta(d) if d.text == "hi
there"));
    }

    #[cfg(feature = "openai-compatible")]
    #[test]
    fn compatible_api_sends_auto_tool_choice_only_with_active_tools_and_no_choice() {
        let model = Provider::builder("custom")
            .base_url("https://gateway.test/v1")
            .api(compatible_api())
            .build_builtin()
            .try_model("test-model")
            .unwrap();
        let tool = ToolDefinition::new(
            "lookup",
            "Look up a value",
            json!({ "type": "object", "properties": {} }),
        );
        let history = [
            Message::user("Look up the value."),
            Message::assistant_parts([AssistantContentPart::ToolCall(ToolCallPart::new(
                "call_1",
                "lookup",
                json!({}),
            ))]),
            Message::tool(ToolResultPart::new(
                "call_1",
                "lookup",
                ToolResultValue::text("OK"),
            )),
        ];
        let tool_choice = |request: TextRequest| {
            OpenAiCompatibleChatProtocol
                .encode_request(&request)
                .unwrap()
                .remove("tool_choice")
        };

        let prompt = || TextRequest::prompt(model.clone(), "Look up the value.");
        assert_eq!(
            tool_choice(prompt().tools([tool.clone()])),
            Some(json!("auto"))
        );
        assert_eq!(
            tool_choice(prompt().tools([tool]).tool_choice(ToolChoice::none())),
            Some(json!("none"))
        );
        assert_eq!(tool_choice(prompt()), None);
        assert_eq!(tool_choice(TextRequest::messages(model, history)), None);
    }

    #[test]
    fn unrecognized_finish_reason_does_not_finalize_pending_tool_calls() {
        let mut state = test_state();
        let mut out = VecDeque::new();
        state
            .step_str_into(
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"lookup","arguments":"{\"q\":\"a\"}"}}]}}]}"#,
                &mut out,
            )
            .unwrap();
        state
            .step_str_into(
                r#"{"choices":[{"delta":{},"finish_reason":"paused"}]}"#,
                &mut out,
            )
            .unwrap();
        out.extend(state.finalize().unwrap());
        assert!(
            !out.iter().any(|e| matches!(e, StreamEvent::ToolCall(_))),
            "unexpected tool call emitted on unknown finish_reason"
        );
        assert!(matches!(
            out.back(),
            Some(StreamEvent::Finish(f))
                if f.finish.reason == FinishReason::Unknown && f.finish.raw.as_deref() == Some("paused")
        ));

        let mut missing_id = test_state();
        let mut missing_out = VecDeque::new();
        missing_id
            .step_str_into(
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_2","function":{"arguments":"{}"}}]}}]}"#,
                &mut missing_out,
            )
            .unwrap();
        missing_id
            .step_str_into(
                r#"{"choices":[{"delta":{},"finish_reason":"paused"}]}"#,
                &mut missing_out,
            )
            .unwrap();
        missing_out.extend(missing_id.finalize().unwrap());
        assert!(
            !missing_out
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolCall(_)))
        );
        assert!(matches!(
            missing_out.back(),
            Some(StreamEvent::Finish(f)) if f.finish.reason == FinishReason::Unknown
        ));
    }

    #[test]
    fn empty_finish_reason_is_ignored_and_does_not_drop_tool_calls() {
        let mut state = test_state();
        let mut out = VecDeque::new();
        state
            .step_str_into(
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"lookup","arguments":"{\"q\":\"a\"}"}}]},"finish_reason":""}]}"#,
                &mut out,
            )
            .unwrap();
        state
            .step_str_into(
                r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
                &mut out,
            )
            .unwrap();
        out.extend(state.finalize().unwrap());
        assert!(out.iter().any(|e| matches!(
            e,
            StreamEvent::ToolCall(tc) if tc.id == "call_1" && tc.name == "lookup"
        )));
        assert!(matches!(
            out.back(),
            Some(StreamEvent::Finish(f))
                if f.finish.reason == FinishReason::ToolCalls
                    && f.finish.raw.as_deref() == Some("tool_calls")
        ));
    }

    #[test]
    fn content_filter_populates_detail_from_annotations_and_results() {
        let run = |frame: &str| {
            let mut state = test_state();
            let mut out = VecDeque::new();
            state.step_str_into(frame, &mut out).unwrap();
            out.extend(state.finalize().unwrap());
            match out.pop_back() {
                Some(StreamEvent::Finish(f)) => f.finish,
                other => panic!("expected finish event, got {other:?}"),
            }
        };

        let copilot = run(
            r#"{"choices":[{"delta":{"copilot_annotations":{"TextCopyright":[{"start":0}]}},"content_filter_results":{"hate":{"filtered":true}},"finish_reason":"content_filter"}]}"#,
        );
        assert_eq!(copilot.reason, FinishReason::ContentFilter);
        assert_eq!(copilot.detail.as_deref(), Some("TextCopyright"));

        let azure = run(
            r#"{"choices":[{"delta":{},"content_filter_results":{"hate":{"filtered":false},"violence":{"filtered":true},"self_harm":{"filtered":true}},"finish_reason":"content_filter"}]}"#,
        );
        assert_eq!(azure.reason, FinishReason::ContentFilter);
        assert_eq!(azure.detail.as_deref(), Some("violence"));

        let falsy = run(
            r#"{"choices":[{"delta":{"copilot_annotations":{"empty":"","zero":0,"nil":null,"off":false}},"content_filter_results":{"hate":{"filtered":false}},"finish_reason":"content_filter"}]}"#,
        );
        assert_eq!(falsy.detail, None);

        let sensitive = run(
            r#"{"choices":[{"delta":{},"content_filter_results":{"hate":{"filtered":true}},"finish_reason":"sensitive"}]}"#,
        );
        assert_eq!(sensitive.reason, FinishReason::ContentFilter);
        assert_eq!(sensitive.detail, None);
    }

    #[test]
    fn refusal_only_rewrites_stop_finish_reason() {
        let run = |frames: &[&str]| {
            let mut state = test_state();
            let mut out = VecDeque::new();
            for frame in frames {
                state.step_str_into(frame, &mut out).unwrap();
            }
            out.extend(state.finalize().unwrap());
            match out.pop_back() {
                Some(StreamEvent::Finish(f)) => f.finish,
                other => panic!("expected finish event, got {other:?}"),
            }
        };

        let stop = run(&[
            r#"{"choices":[{"delta":{"refusal":"Cannot comply."}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        ]);
        assert_eq!(stop.reason, FinishReason::ContentFilter);
        assert_eq!(stop.raw.as_deref(), Some("refusal"));

        let length = run(&[
            r#"{"choices":[{"delta":{"refusal":"Cannot"}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#,
        ]);
        assert_eq!(length.reason, FinishReason::Length);
        assert_eq!(length.raw.as_deref(), Some("length"));

        let tool_calls = run(&[
            r#"{"choices":[{"delta":{"refusal":"Cannot"}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"lookup","arguments":"{}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        ]);
        assert_eq!(tool_calls.reason, FinishReason::ToolCalls);
        assert_eq!(tool_calls.raw.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn preserves_tool_call_id_and_name_split_across_chunks() {
        for frames in [
            [
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"arguments":"{\"q\":"}}]}}]}"#,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"lookup","arguments":"\"a\"}"}}]}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            ],
            [
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"lookup","arguments":"{\"q\":"}}]}}]}"#,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"arguments":"\"a\"}"}}]}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            ],
        ] {
            let mut state = test_state();
            let mut out = VecDeque::new();
            for frame in frames {
                state.step_str_into(frame, &mut out).unwrap();
            }
            out.extend(state.finalize().unwrap());
            assert!(
                out.iter().any(|e| matches!(
                    e,
                    StreamEvent::ToolCall(tc)
                        if tc.id == "call_1"
                            && tc.name == "lookup"
                            && tc.input == serde_json::json!({ "q": "a" })
                )),
                "missing assembled tool call in {out:?}"
            );
        }
    }

    #[tokio::test]
    async fn decode_chat_stream_drops_buffered_events_from_failing_chunk() {
        let model = Provider::builder("openai")
            .base_url("https://api.openai.com/v1")
            .api(api())
            .build_builtin()
            .try_model("gpt-4.1-mini")
            .unwrap();
        let request = TextRequest::prompt(model, "hi");
        let payload = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\",\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let response = ExecutedResponse {
            url: "https://api.openai.com/v1/chat/completions".to_owned(),
            status: 200,
            headers: BTreeMap::new(),
            body: Box::pin(futures_util::stream::iter(vec![Ok(bytes::Bytes::from(
                payload,
            ))])),
        };
        let mut stream = decode_chat_stream(&request, response);
        let first = stream.next().await.expect("expected error item");
        assert!(first.is_err(), "expected Err, got {first:?}");
        let rest = stream.next().await;
        assert!(
            rest.is_none(),
            "unexpected event yielded after Err: {rest:?}"
        );
    }

    #[test]
    fn tool_call_index_usize_max_does_not_overflow() {
        let mut state = test_state();
        let mut out = VecDeque::new();
        let frame = format!(
            r#"{{"choices":[{{"delta":{{"tool_calls":[{{"index":{},"id":"call_max","function":{{"name":"lookup","arguments":"{{}}"}}}}]}}}}]}}"#,
            usize::MAX
        );
        state.step_str_into(&frame, &mut out).unwrap();
        assert_eq!(state.next_tool_index, usize::MAX);
    }

    #[test]
    fn encodes_cache_control_and_affinity_from_cache_capabilities() {
        use crate::provider::ModelDefinition;
        use crate::schema::messages::SystemPart;
        use crate::schema::options::{
            CacheCapabilities, CacheHint, CacheTarget, CacheTierConfig, Capabilities,
            ExplicitCacheCapability,
        };

        let provider = Provider::builder("custom")
            .base_url("https://api.example.test/v1")
            .api(api())
            .build_builtin();

        // cache.explicit enables cache_control and cache.affinity enables prompt_cache_key.
        let enabled = provider
            .try_model_with(
                "m",
                ModelDefinition::default().capabilities(Capabilities {
                    cache: Some(CacheCapabilities::Detailed {
                        implicit: None,
                        explicit: Some(CacheTierConfig::Detailed {
                            ttl: None,
                            max_breakpoints: Some(4),
                            targets: Some(vec![CacheTarget::System]),
                            min_tokens: None,
                        }),
                        affinity: Some(true),
                    }),
                    ..Capabilities::default()
                }),
            )
            .unwrap();
        let req = apply_cache_policy(
            TextRequest::prompt(enabled, "hi")
                .system("sys")
                .affinity("sess-1"),
        );
        let body = encode_request_with_hooks(&req, &LoweringHooks::default()).unwrap();
        assert_eq!(body.get("prompt_cache_key"), Some(&json!("sess-1")));
        let serialized = serde_json::to_string(&body).unwrap();
        assert!(
            serialized.contains("\"cache_control\""),
            "expected cache_control in {serialized}"
        );

        // cache: false suppresses manual cache_control even when explicit_cache is Some(All).
        let disabled = provider
            .try_model_with(
                "m",
                ModelDefinition::default().capabilities(Capabilities {
                    explicit_cache: Some(ExplicitCacheCapability::All),
                    cache: Some(CacheCapabilities::Enabled(false)),
                    ..Capabilities::default()
                }),
            )
            .unwrap();
        let mut part = SystemPart::new("sys");
        part.cache = Some(CacheHint::ephemeral());
        let req = TextRequest::prompt(disabled, "hi").system_parts([part]);
        let body = encode_request_with_hooks(&req, &LoweringHooks::default()).unwrap();
        let serialized = serde_json::to_string(&body).unwrap();
        assert!(
            !serialized.contains("\"cache_control\""),
            "unexpected cache_control in {serialized}"
        );
    }

    #[test]
    fn configured_reasoning_field_wins_over_observed_fallback() {
        use crate::provider::ModelDefinition;
        use crate::schema::options::Compatibility;

        let chunks = [
            r#"{"choices":[{"delta":{"reasoning_content":"fallback"}}]}"#,
            r#"{"choices":[{"delta":{"thought":"primary","reasoning_content":"ignored"}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        ];
        for use_value_step in [false, true] {
            let model = Provider::builder("custom")
                .base_url("https://api.example.test/v1")
                .api(api())
                .build_builtin()
                .try_model_with(
                    "m",
                    ModelDefinition::default().compatibility(Compatibility {
                        reasoning_field: Some("thought".into()),
                        ..Compatibility::default()
                    }),
                )
                .unwrap();
            let mut state = ParserState::from_request(&TextRequest::prompt(model, "hi"));
            let mut out = VecDeque::new();
            for raw in chunks {
                if use_value_step {
                    let parsed: Value = serde_json::from_str(raw).unwrap();
                    out.extend(state.step(&parsed, raw).unwrap());
                } else {
                    state.step_str_into(raw, &mut out).unwrap();
                }
            }
            out.extend(state.finalize().unwrap());

            let deltas: Vec<_> = out
                .iter()
                .filter_map(|ev| match ev {
                    StreamEvent::ReasoningDelta(d) => Some((
                        d.text.as_str(),
                        d.native
                            .as_ref()
                            .and_then(|m| m.get("custom"))
                            .and_then(|m| m.get("reasoningField"))
                            .and_then(Value::as_str),
                    )),
                    _ => None,
                })
                .collect();
            assert_eq!(
                deltas,
                vec![("fallback", Some("thought")), ("primary", Some("thought"))]
            );

            let end_field = out.iter().find_map(|ev| match ev {
                StreamEvent::ReasoningEnd(e) => e
                    .native
                    .as_ref()
                    .and_then(|m| m.get("custom"))
                    .and_then(|m| m.get("reasoningField"))
                    .and_then(Value::as_str),
                _ => None,
            });
            assert_eq!(end_field, Some("thought"));
        }
    }

    #[test]
    fn classifies_string_message_less_and_numeric_status_stream_errors() {
        fn stream_error(frame: &str) -> AiError {
            let mut state = test_state();
            let mut out = VecDeque::new();
            state.step_str_into(frame, &mut out).unwrap_err()
        }

        let string_frame = r#"{"error":"Rate limit exceeded"}"#;
        let string_error = stream_error(string_frame);
        assert!(matches!(
            string_error.reason(),
            AiErrorReason::RateLimit { .. }
        ));
        assert_eq!(string_error.message(), "Rate limit exceeded");
        assert_eq!(string_error.body(), Some(string_frame));
        assert!(string_error.is_retryable());

        let message_less_frame = r#"{"error":{"code":502,"details":{"opaque":true}}}"#;
        let message_less_error = stream_error(message_less_frame);
        assert!(matches!(
            message_less_error.reason(),
            AiErrorReason::Provider {
                problem: ProviderProblem::Internal,
                ..
            }
        ));
        assert_eq!(message_less_error.message(), "OpenAI Chat stream error");
        assert_eq!(message_less_error.body(), Some(message_less_frame));
        assert!(message_less_error.is_retryable());

        for code in [0, 1261, 400003] {
            let overflow_frame =
                format!(r#"{{"error":{{"code":{code},"type":"context_length_exceeded"}}}}"#);
            let overflow_error = stream_error(&overflow_frame);
            assert!(overflow_error.is_context_overflow(), "code {code}");
            assert!(!overflow_error.is_retryable(), "code {code}");
            assert_eq!(overflow_error.body(), Some(overflow_frame.as_str()));
        }

        let normal_frame =
            r#"{"error":{"code":429,"message":"Slow down","details":{"opaque":true}}}"#;
        let normal_error = stream_error(normal_frame);
        assert!(matches!(
            normal_error.reason(),
            AiErrorReason::RateLimit { .. }
        ));
        assert_eq!(normal_error.message(), "Slow down");
        assert_eq!(normal_error.body(), Some(normal_frame));
        assert!(normal_error.is_retryable());

        let mut state = test_state();
        let mut out = VecDeque::new();
        state
            .step_str_into(
                r#"{"choices":[{"delta":{"content":"Hello"},"finish_reason":"stop"}]}"#,
                &mut out,
            )
            .unwrap();
        out.extend(state.finalize().unwrap());
        assert!(
            out.iter().any(
                |event| matches!(event, StreamEvent::TextDelta(delta) if delta.text == "Hello")
            )
        );
    }

    #[test]
    fn malformed_tool_call_only_finishes_as_tool_calls() {
        let mut state = test_state();
        let mut out = VecDeque::new();
        state
            .step_str_into(
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{bad"}}]},"finish_reason":"stop"}]}"#,
                &mut out,
            )
            .unwrap();
        out.extend(state.finalize().unwrap());
        assert!(
            out.iter()
                .any(|event| matches!(event, StreamEvent::ToolInputError(_)))
        );
        assert!(
            !out.iter()
                .any(|event| matches!(event, StreamEvent::ToolCall(_)))
        );
        let finish = out
            .iter()
            .find_map(StreamEvent::as_finish)
            .expect("finish event");
        assert_eq!(finish.finish.reason, FinishReason::ToolCalls);
    }
}
