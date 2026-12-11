//! OpenAI Chat Completions wire protocol (`POST /chat/completions`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/openai-chat.ts` — shared by OpenAI Chat,
//! OpenAI-compatible hosts (TogetherAI, Cerebras, DeepInfra, DeepSeek, Fireworks,
//! Groq, OpenRouter, Venice, DigitalOcean, Vercel AI Gateway, Cloudflare, ...),
//! and OpenCode Zen/Go Chat routes.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use futures_util::StreamExt;

use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::classify::{ProviderFailureInput, classify_provider_failure, reported_code};
use crate::error::{AiError, AiErrorReason, ProviderProblem, Result};
use crate::protocols::openai_freeform::{self, CustomToolSpec};
use crate::protocols::prepare::apply_cache_policy;
use crate::protocols::regional_shared::sanitize_tool_definition;
use crate::protocols::shared::{
    CacheControlBudget, apply_openai_request_ttl, flatten_tools, join_text, json_number_f64,
    prompt_cache_key, reported_billing, subtract_tokens, sum_tokens, tool_call_from_json_text,
    tool_result_text, wrapped_system_update,
};
use crate::protocols::shared::{places_markers, request_ttl};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::media::MediaAsset;
use crate::schema::messages::{
    AssistantContentPart, AssistantMessage, MediaPart, Message, ReasoningPart, ToolCallPart,
    ToolResultPart, UserContentPart,
};
use crate::schema::options::{ExplicitCacheCapability, MaxTokensField, NativeMetadata};
use crate::schema::request::Request;
use crate::schema::tools::{ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultValue};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

const ADAPTER: &str = "openai-chat";
const RESERVED_REASONING_FIELDS: &[&str] = &["role", "content", "refusal", "tool_calls"];

pub const NATIVE_KEYS: &[&str] = &[
    "store",
    "metadata",
    "safetyIdentifier",
    "streamOptions",
    "topLogprobs",
    "reasoningEffort",
    "reasoningSummary",
    "include",
    "textVerbosity",
    "serviceTier",
    "truncation",
    "allowedTools",
    "maxToolCalls",
    "parallelToolCalls",
    "contextManagement",
    "reasoningMode",
    "reasoningContext",
];

/// Hook transforming a lowered assistant message JSON object for a Chat dialect.
pub type AssistantTransform<'a> =
    &'a dyn Fn(&AssistantMessage, Map<String, Value>) -> Map<String, Value>;

/// Optional protocol-level overrides when composing OpenAI Chat from dialect protocols.
#[derive(Debug, Clone, Default)]
pub(crate) struct EncodeOptions {
    pub(crate) explicit_cache: Option<ExplicitCacheCapability>,
}

/// Optional per-dialect lowering hooks used by providers built on OpenAI Chat
/// (OpenRouter, DigitalOcean, Venice, Groq).
#[derive(Default)]
pub struct LoweringHooks<'a> {
    pub enable_cache_control: bool,
    pub explicit_cache: Option<ExplicitCacheCapability>,
    pub assistant_transform: Option<AssistantTransform<'a>>,
}

/// OpenAI Chat Completions protocol implementation.
pub struct OpenAiChatProtocol;

/// Construct the canonical `chat-completions` [`Api`] handle.
pub fn api() -> Api {
    Api::language("chat-completions", Arc::new(OpenAiChatProtocol))
}

/// Encode a canonical [`Request`] into an OpenAI Chat Completions JSON body.
pub(crate) fn encode_request(request: &Request) -> Result<Map<String, Value>> {
    encode_request_with_hooks(request, &LoweringHooks::default())
}

/// Encode a canonical [`Request`] with dialect-specific [`EncodeOptions`].
pub(crate) fn encode_request_with(
    request: &Request,
    options: EncodeOptions,
) -> Result<Map<String, Value>> {
    encode_request_with_hooks(
        request,
        &LoweringHooks {
            explicit_cache: options.explicit_cache,
            ..LoweringHooks::default()
        },
    )
}

/// Decode an OpenAI Chat SSE stream using the shared [`ParserState`].
pub(crate) fn decode_stream(request: &Request, response: ExecutedResponse) -> EventStream {
    decode_chat_stream(request, response)
}

/// Encode a canonical [`Request`] into an OpenAI Chat JSON body with optional dialect hooks.
pub fn encode_request_with_hooks(
    request: &Request,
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
        with_cap.model = with_cap.model.with_capabilities(caps);
        owned_request = apply_cache_policy(with_cap);
        &owned_request
    } else {
        request
    };

    let sanitizer = request.model.compatibility().sanitizer;
    let definitions: Vec<ToolDefinition> = flatten_tools(&request.tools)
        .into_iter()
        .map(|t| sanitize_tool_definition(&t, sanitizer, request.model.id()))
        .collect();
    let provider = request.model.provider();
    let base_url = request.model.base_url();
    let max_tokens_field = request
        .model
        .compatibility()
        .max_tokens_field
        .unwrap_or_else(|| detect_max_tokens_field(provider, base_url));
    let supports_store = request
        .model
        .capabilities()
        .store
        .unwrap_or_else(|| detect_supports_store(provider, base_url));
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
        .unwrap_or_else(|| detect_supports_strict_mode(provider, base_url));
    let zai_tool_stream = request
        .model
        .compatibility()
        .zai_tool_stream
        .unwrap_or_else(|| detect_zai_tool_stream(provider, base_url, request.model.id()));

    let has_history = has_tool_history(&request.messages);
    let has_active_tools = !definitions.is_empty();
    let metadata_key = request.model.metadata_key();
    let custom_tools = openai_freeform::tools(request);

    let mut cache_budget = (hooks.enable_cache_control
        || request.model.capabilities().explicit_cache.is_some())
    .then(|| CacheControlBudget::new(4));

    let messages = lower_messages(
        request,
        metadata_key,
        &custom_tools,
        cache_budget.as_mut(),
        hooks.assistant_transform,
    )?;

    let mut body = Map::new();
    body.insert("model".into(), Value::String(request.model.id().to_owned()));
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

/// Decode an OpenAI Chat SSE stream using the shared [`ParserState`].
pub fn decode_chat_stream(request: &Request, response: ExecutedResponse) -> EventStream {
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
            false,
            include_raw,
        ),
        |(mut sse, mut state, mut pending, mut finished, include_raw)| async move {
            loop {
                if let Some(ev) = pending.pop_front() {
                    return Some((Ok(ev), (sse, state, pending, finished, include_raw)));
                }
                if finished {
                    return None;
                }
                match sse.next().await {
                    Some(Ok(frame)) => {
                        if frame.data == "[DONE]" {
                            finished = true;
                            match state.finalize() {
                                Ok(events) => pending.extend(events),
                                Err(err) => {
                                    return Some((
                                        Err(err),
                                        (sse, state, pending, finished, include_raw),
                                    ));
                                }
                            }
                            continue;
                        }
                        let raw_json: Value = match serde_json::from_str(&frame.data) {
                            Ok(v) => v,
                            Err(err) => {
                                finished = true;
                                return Some((
                                    Err(AiError::invalid_output(
                                        ADAPTER,
                                        format!("Invalid JSON in OpenAI Chat SSE chunk: {err}"),
                                        Some(frame.data),
                                    )),
                                    (sse, state, pending, finished, include_raw),
                                ));
                            }
                        };
                        if include_raw {
                            pending.push_back(StreamEvent::Raw(RawEvent {
                                data: raw_json.clone(),
                            }));
                        }
                        match state.step(&raw_json, &frame.data) {
                            Ok(events) => pending.extend(events),
                            Err(err) => {
                                finished = true;
                                return Some((
                                    Err(err),
                                    (sse, state, pending, finished, include_raw),
                                ));
                            }
                        }
                    }
                    Some(Err(err)) => {
                        finished = true;
                        return Some((Err(err), (sse, state, pending, finished, include_raw)));
                    }
                    None => {
                        finished = true;
                        match state.finalize() {
                            Ok(events) => pending.extend(events),
                            Err(err) => {
                                return Some((
                                    Err(err),
                                    (sse, state, pending, finished, include_raw),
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

impl LanguageProtocol for OpenAiChatProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        "/chat/completions"
    }

    fn native_keys(&self) -> &'static [&'static str] {
        NATIVE_KEYS
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        encode_request_with_hooks(request, &LoweringHooks::default())
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        decode_chat_stream(request, response)
    }
}

fn detect_max_tokens_field(provider: &str, base_url: Option<&str>) -> MaxTokensField {
    let p = provider.to_ascii_lowercase();
    let url = base_url.unwrap_or("").to_ascii_lowercase();
    if matches!(
        p.as_str(),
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

fn detect_supports_store(provider: &str, base_url: Option<&str>) -> bool {
    let p = provider.to_ascii_lowercase();
    let url = base_url.unwrap_or("").to_ascii_lowercase();
    p == "openai"
        || p == "azure"
        || url.contains("api.openai.com")
        || url.contains(".openai.azure.com")
        || url.contains(".cognitiveservices.azure.com")
        || url.contains(".services.ai.azure.com")
}

fn detect_supports_strict_mode(provider: &str, base_url: Option<&str>) -> bool {
    let p = provider.to_ascii_lowercase();
    let url = base_url.unwrap_or("").to_ascii_lowercase();
    let is_moonshot = p == "moonshotai" || p == "moonshotai-cn" || url.contains("api.moonshot.");
    let is_together = p == "togetherai" || p == "together" || url.contains("api.together.");
    let is_cf_gateway = p == "cloudflare-ai-gateway" || url.contains("gateway.ai.cloudflare.com");
    let is_nvidia = p == "nvidia" || url.contains("integrate.api.nvidia.com");
    !is_moonshot && !is_together && !is_cf_gateway && !is_nvidia
}

fn detect_zai_tool_stream(provider: &str, base_url: Option<&str>, model_id: &str) -> bool {
    let p = provider.to_ascii_lowercase();
    let url = base_url.unwrap_or("").to_ascii_lowercase();
    let is_zai = matches!(
        p.as_str(),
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
        function.insert(
            "parameters".into(),
            Value::Object(tool.input_schema.clone()),
        );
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
    request: &Request,
    supports_store: bool,
    has_active_tools: bool,
    body: &mut Map<String, Value>,
) {
    let native = &request.native;
    if supports_store {
        let store = native
            .get("store")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        body.insert("store".into(), Value::Bool(store));
    }
    if request.model.capabilities().affinity.unwrap_or(false)
        && let Some(key) = prompt_cache_key(request)
    {
        body.insert("prompt_cache_key".into(), Value::String(key));
    }
    if !places_markers(request) {
        apply_openai_request_ttl(request_ttl(request), body);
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
                    .and_then(|c| c.disable_parallel_tool_use().map(|d| !d))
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

fn lower_messages(
    request: &Request,
    metadata_key: &str,
    custom_tools: &BTreeMap<String, CustomToolSpec>,
    mut cache_budget: Option<&mut CacheControlBudget>,
    assistant_transform: Option<AssistantTransform<'_>>,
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

    let mut pending_attachments: Vec<Value> = Vec::new();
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

    for message in &request.messages {
        if matches!(message, Message::User(_)) {
            bridge_tools(&mut out);
        }
        match message {
            Message::System(sys) => {
                let part = wrapped_system_update(sys);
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
                            parts.push(lower_media_part(m)?);
                        }
                    }
                }
                if all_plain_text {
                    out.push(json!({ "role": "user", "content": plain_buf }));
                } else {
                    out.push(json!({ "role": "user", "content": parts }));
                }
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
                if replays_structured {
                    if let Some(details_vec) = details {
                        obj.insert("reasoning_details".into(), Value::Array(details_vec));
                    }
                    if let Some(op) = opaque {
                        obj.insert("reasoning_opaque".into(), Value::String(op));
                    }
                }
                if let (Some(f), Some(txt)) = (field, scalar_reasoning)
                    && f != "reasoning_details"
                {
                    obj.insert(f.to_owned(), Value::String(txt));
                }

                let final_obj = match assistant_transform {
                    Some(transform) => transform(assistant, obj),
                    None => obj,
                };
                out.push(Value::Object(final_obj));
            }
            Message::Tool(tool_msg) => {
                for part in &tool_msg.content {
                    lower_tool_result(
                        part,
                        &normalize_id,
                        cache_budget.as_deref_mut(),
                        &mut out,
                        &mut pending_attachments,
                    )?;
                }
            }
        }
    }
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
                            attachments.push(lower_media_part(&mp)?);
                        }
                    }
                }
            }
            out.push(tool_message_value(id, texts.join("\n"), cache_ctrl));
        }
    }
    Ok(())
}

fn lower_media_part(part: &MediaPart) -> Result<Value> {
    let mime = part.media.media_type.to_ascii_lowercase();
    if mime == "application/pdf" {
        let data_url = part.media.inline_base64().map(|b64| format!("data:{mime};base64,{b64}")).ok_or_else(|| {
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
    text_started: bool,
    text_ended: bool,
    reasoning_started: bool,
    reasoning_ended: bool,
    tools: BTreeMap<usize, ActiveTool>,
    pending_tools: BTreeMap<usize, PendingTool>,
    finished_tool_events: Vec<StreamEvent>,
    next_tool_index: usize,
    latest_tool_index: Option<usize>,
    usage: Option<Usage>,
    finish: Option<FinishDetails>,
    finalized: bool,
}

impl ParserState {
    pub fn from_request(request: &Request) -> Self {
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
            text_started: false,
            text_ended: false,
            reasoning_started: false,
            reasoning_ended: false,
            tools: BTreeMap::new(),
            pending_tools: BTreeMap::new(),
            finished_tool_events: Vec::new(),
            next_tool_index: 0,
            latest_tool_index: None,
            usage: None,
            finish: None,
            finalized: false,
        }
    }

    pub fn latest_tool_index(&self) -> Option<usize> {
        self.latest_tool_index
    }

    pub fn tool_id_at(&self, index: usize) -> Option<&str> {
        self.tools
            .get(&index)
            .map(|t| t.id.as_str())
            .or_else(|| self.pending_tools.get(&index).and_then(|p| p.id.as_deref()))
    }

    pub fn step(&mut self, raw: &Value, raw_str: &str) -> Result<Vec<StreamEvent>> {
        let obj = raw.as_object().ok_or_else(|| {
            AiError::invalid_output(
                ADAPTER,
                "Failed to decode OpenAI Chat chunk: expected JSON object",
                Some(raw_str.to_owned()),
            )
        })?;

        if let Some(err_val) = obj.get("error").filter(|v| !v.is_null()) {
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
                .and_then(|c| u16::try_from(c).ok());
            return Err(AiError::new(classify_provider_failure(
                ProviderFailureInput {
                    message: msg.to_owned(),
                    status,
                    raw_body: Some(raw_str.to_owned()),
                    data: None,
                    http: None,
                    retry_after_ms: None,
                    rate_limit: None,
                },
            )));
        }

        let choice = obj
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_object);

        if let Some(usage_val) = obj
            .get("usage")
            .filter(|v| !v.is_null())
            .or_else(|| choice.and_then(|c| c.get("usage")).filter(|v| !v.is_null()))
            && let Some(u) = map_usage(usage_val, &self.metadata_key, raw)
        {
            self.usage = Some(u);
        }

        let Some(choice) = choice else {
            return Ok(Vec::new());
        };

        let mut events = Vec::new();
        let mut choice_finish: Option<FinishDetails> = None;

        if let Some(raw_reason) = choice.get("finish_reason").and_then(Value::as_str) {
            let mut details = map_finish_reason(raw_reason, raw_str)?;
            if let Some(native_raw) = choice.get("native_finish_reason").and_then(Value::as_str) {
                details = details.with_raw(native_raw);
            }
            choice_finish = Some(details);
        }

        if let Some(delta) = choice.get("delta").and_then(Value::as_object) {
            let tool_deltas = delta
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            if self.finish.is_some()
                && tool_deltas.iter().any(|tc| {
                    let Some(o) = tc.as_object() else {
                        return false;
                    };
                    o.get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                        || o.get("function")
                            .and_then(Value::as_object)
                            .is_some_and(|f| {
                                f.get("name")
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| !s.is_empty())
                                    || f.get("arguments")
                                        .and_then(Value::as_str)
                                        .is_some_and(|s| !s.is_empty())
                            })
                        || o.get("custom")
                            .and_then(Value::as_object)
                            .and_then(|c| c.get("input"))
                            .and_then(Value::as_str)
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
            let scalar = extract_reasoning_delta(
                delta,
                self.observed_reasoning_field
                    .as_deref()
                    .or(self.configured_reasoning_field.as_deref()),
            )
            .map(|(f, t)| (f.to_owned(), t.to_owned()));
            if let Some((ref field, _)) = scalar {
                self.observed_reasoning_field
                    .get_or_insert_with(|| field.clone());
                self.reasoning_text = ReasoningTextState::Seen;
            }
            let detail_delta: Option<Vec<Value>> = delta
                .get("reasoning_details")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter(|v| is_known_reasoning_detail(v))
                        .cloned()
                        .collect()
                });
            if let Some(ref incoming) = detail_delta {
                let details = self.reasoning_details.get_or_insert_with(Vec::new);
                append_reasoning_details(details, incoming);
            }
            if let Some(op) = delta
                .get("reasoning_opaque")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.reasoning_opaque = Some(op.to_owned());
            }

            let reasoning_text = detail_delta
                .as_deref()
                .filter(|d| !d.is_empty())
                .and_then(|d| detail_text(d, self.reasoning_text == ReasoningTextState::Seen))
                .or_else(|| scalar.map(|(_, t)| t));

            let has_visible_or_tool = delta
                .get("content")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
                || delta
                    .get("refusal")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
                || !tool_deltas.is_empty();

            if let Some(text) = reasoning_text {
                let delta_meta = self.reasoning_delta_metadata();
                if !self.reasoning_started {
                    self.reasoning_started = true;
                    events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                        id: "reasoning-0".into(),
                        native: delta_meta.clone(),
                    }));
                }
                events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                    id: "reasoning-0".into(),
                    text,
                    native: delta_meta,
                }));
            } else if (self.reasoning_details.is_some() || self.reasoning_opaque.is_some())
                && !self.reasoning_started
                && has_visible_or_tool
            {
                self.reasoning_started = true;
                events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                    id: "reasoning-0".into(),
                    native: self.reasoning_delta_metadata(),
                }));
            }

            // 2. Visible text delta
            if let Some(text) = delta.get("content").and_then(Value::as_str)
                && !text.is_empty()
            {
                if !self.text_started {
                    self.text_started = true;
                    events.push(StreamEvent::TextStart(TextStartEvent {
                        id: "text-0".into(),
                        native: None,
                    }));
                }
                events.push(StreamEvent::TextDelta(TextDeltaEvent {
                    id: "text-0".into(),
                    text: text.to_owned(),
                    native: None,
                }));
            }

            // 3. Structured refusal delta -> visible text + content-filter finish
            if let Some(refusal) = delta.get("refusal").and_then(Value::as_str)
                && !refusal.is_empty()
            {
                if !self.text_started {
                    self.text_started = true;
                    events.push(StreamEvent::TextStart(TextStartEvent {
                        id: "text-0".into(),
                        native: None,
                    }));
                }
                events.push(StreamEvent::TextDelta(TextDeltaEvent {
                    id: "text-0".into(),
                    text: refusal.to_owned(),
                    native: None,
                }));
                choice_finish =
                    Some(FinishDetails::new(FinishReason::ContentFilter).with_raw("refusal"));
            }

            // 4. Streaming tool_calls deltas
            if !tool_deltas.is_empty() {
                for (position, tc) in tool_deltas.iter().enumerate() {
                    self.handle_tool_delta(position, tool_deltas.len(), tc, &mut events)?;
                }
            }
        }

        if let Some(finish) = choice_finish {
            let incomplete_tools = matches!(
                finish.reason,
                FinishReason::ContentFilter | FinishReason::Length
            );
            if !incomplete_tools && self.finish.is_none() {
                if !self.pending_tools.is_empty() {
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

        Ok(events)
    }

    fn handle_tool_delta(
        &mut self,
        position: usize,
        batch_len: usize,
        tc: &Value,
        events: &mut Vec<StreamEvent>,
    ) -> Result<()> {
        let Some(obj) = tc.as_object() else {
            return Ok(());
        };
        let tc_id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let matched = self.find_tool_index_by_id(tc_id);
        let fallback = if batch_len > 1 {
            position
        } else {
            self.latest_tool_index.unwrap_or(position)
        };
        let fallback_id = self.tool_id_at(fallback);
        let index = obj
            .get("index")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .or(matched)
            .unwrap_or_else(|| {
                if let (Some(id), Some(existing)) = (tc_id, fallback_id)
                    && existing != id
                {
                    self.next_tool_index
                } else {
                    fallback
                }
            });

        self.latest_tool_index = Some(index);
        self.next_tool_index = self.next_tool_index.max(index + 1);

        let func = obj.get("function").and_then(Value::as_object);
        let custom_obj = obj.get("custom").and_then(Value::as_object);
        let name = func
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                custom_obj
                    .and_then(|c| c.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            });
        let existing_name = self
            .tools
            .get(&index)
            .map(|t| t.name.as_str())
            .or_else(|| {
                self.pending_tools
                    .get(&index)
                    .and_then(|p| p.name.as_deref())
            })
            .or(name)
            .unwrap_or("");
        let fragment = if let Some(c) = custom_obj {
            let opening = self.custom_calls.insert(index);
            let raw = c.get("input").and_then(Value::as_str).unwrap_or("");
            if opening {
                openai_freeform::stream_start(self.custom_tools.get(existing_name), raw)
            } else {
                openai_freeform::stream_delta(raw)
            }
        } else {
            func.and_then(|f| f.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let extra = obj
            .get("extra_content")
            .filter(|v| is_valid_extra_content(v))
            .cloned();

        if let Some(active) = self.tools.get_mut(&index) {
            if !fragment.is_empty() {
                active.arguments.push_str(&fragment);
                events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                    id: active.id.clone(),
                    name: active.name.clone(),
                    namespace: None,
                    text: fragment,
                    input: None,
                }));
            }
            if active.extra_content.is_none() && extra.is_some() {
                active.extra_content = extra;
            }
            return Ok(());
        }

        let pending = self.pending_tools.entry(index).or_default();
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
            && let Some(pending) = self.pending_tools.remove(&index)
            && let (Some(id), Some(name)) = (pending.id, pending.name)
        {
            let native = self.tool_native(pending.extra_content.as_ref(), None);
            events.push(StreamEvent::ToolInputStart(ToolInputStartEvent {
                id: id.clone(),
                name: name.clone(),
                namespace: None,
                provider_executed: None,
                native,
            }));
            if !pending.arguments.is_empty() {
                events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                    id: id.clone(),
                    name: name.clone(),
                    namespace: None,
                    text: pending.arguments.clone(),
                    input: None,
                }));
            }
            self.tools.insert(
                index,
                ActiveTool {
                    id,
                    name,
                    arguments: pending.arguments,
                    extra_content: pending.extra_content,
                    header: None,
                },
            );
        }

        Ok(())
    }

    fn find_tool_index_by_id(&self, id: Option<&str>) -> Option<usize> {
        let id = id?;
        if let Some((&idx, _)) = self.tools.iter().find(|(_, t)| t.id == id) {
            return Some(idx);
        }
        self.pending_tools
            .iter()
            .find(|(_, t)| t.id.as_deref() == Some(id))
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
            .observed_reasoning_field
            .as_deref()
            .or(self.configured_reasoning_field.as_deref())?;
        let mut inner = Map::new();
        inner.insert("reasoningField".into(), Value::String(field.to_owned()));
        let mut meta = NativeMetadata::new();
        meta.insert(self.metadata_key.clone(), inner);
        Some(meta)
    }

    fn reasoning_final_metadata(&self) -> Option<NativeMetadata> {
        let mut inner = Map::new();
        if let Some(field) = self
            .observed_reasoning_field
            .as_deref()
            .or(self.configured_reasoning_field.as_deref())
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
            && !self.reasoning_started
        {
            self.reasoning_started = true;
            events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                id: "reasoning-0".into(),
                native: self.reasoning_delta_metadata(),
            }));
        }
        if self.reasoning_started && !self.reasoning_ended {
            self.reasoning_ended = true;
            events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                id: "reasoning-0".into(),
                text: None,
                native: self.reasoning_final_metadata(),
            }));
        }
    }

    fn close_text(&mut self, events: &mut Vec<StreamEvent>) {
        if self.text_started && !self.text_ended {
            self.text_ended = true;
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
        for (idx, mut tool) in tools {
            if self.custom_calls.contains(&idx) {
                let closed = format!("{}{}", tool.arguments, openai_freeform::STREAM_END);
                out.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                    id: tool.id.clone(),
                    name: tool.name.clone(),
                    namespace: None,
                    text: openai_freeform::STREAM_END.to_owned(),
                    input: None,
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
        if self.finalized {
            return Ok(Vec::new());
        }
        self.finalized = true;

        if self.finish.is_none() && self.require_finish_reason {
            return Err(AiError::new(AiErrorReason::Provider {
                message: "OpenAI Chat stream ended without finish_reason".into(),
                body: None,
                http: None,
                code: None,
                problem: ProviderProblem::IncompleteStream,
                retry_after_ms: None,
            }));
        }

        let mut events = Vec::new();
        self.close_reasoning(&mut events);
        self.close_text(&mut events);

        if self.finish.is_none() && !self.tools.is_empty() {
            let flushed = self.flush_tools();
            self.finished_tool_events.extend(flushed);
        }
        let tool_events = std::mem::take(&mut self.finished_tool_events);
        let has_tool_calls = tool_events
            .iter()
            .any(|e| matches!(e, StreamEvent::ToolCall(_)));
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

        events.push(StreamEvent::Finish(FinishEvent {
            finish,
            usage: self.usage.take(),
            message: None,
            native: None,
        }));
        Ok(events)
    }
}

fn extract_reasoning_delta<'a>(
    delta: &'a Map<String, Value>,
    configured: Option<&'a str>,
) -> Option<(&'a str, &'a str)> {
    let candidates = [
        configured,
        Some("reasoning_content"),
        Some("reasoning"),
        Some("reasoning_text"),
    ];
    for field in candidates.into_iter().flatten() {
        if let Some(text) = delta.get(field).and_then(Value::as_str)
            && !text.is_empty()
        {
            return Some((field, text));
        }
    }
    None
}

fn map_finish_reason(raw: &str, body: &str) -> Result<FinishDetails> {
    match raw {
        "error" => Err(AiError::new(AiErrorReason::Provider {
            message: "Provider reported an error (finish_reason: error)".into(),
            body: Some(body.to_owned()),
            http: None,
            code: reported_code(Some(body), None),
            problem: ProviderProblem::Unknown,
            retry_after_ms: None,
        })),
        "network_error" => Err(AiError::new(AiErrorReason::Provider {
            message: "Provider reported a network error (finish_reason: network_error)".into(),
            body: Some(body.to_owned()),
            http: None,
            code: reported_code(Some(body), None),
            problem: ProviderProblem::Internal,
            retry_after_ms: None,
        })),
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

fn map_usage(value: &Value, metadata_key: &str, frame: &Value) -> Option<Usage> {
    let obj = value.as_object()?;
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
    let cost = reported_billing(obj, &[frame]);
    let mut native = NativeMetadata::new();
    native.insert(metadata_key.to_owned(), obj.clone());
    Some(Usage {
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
    })
}
