//! OpenAI Chat Completions wire protocol (`POST /chat/completions`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/openai-chat.ts` — shared by OpenAI Chat,
//! OpenAI-compatible hosts (TogetherAI, Cerebras, DeepInfra, Gemini OpenAI endpoint,
//! Ollama, vLLM, ...), and OpenCode Zen/Go Chat routes.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::classify::{ProviderFailureInput, classify_provider_failure, reported_code};
use crate::error::{AiError, AiErrorReason, ProviderProblem, Result};
use crate::protocols::prepare::apply_cache_policy;
use crate::protocols::regional_shared::sanitize_tool_definition;
use crate::protocols::shared::{
    flatten_tools, json_number_f64, subtract_tokens, sum_tokens, tool_call_from_json_text,
};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::messages::{
    AssistantContentPart, Message, ToolCallPart, ToolResultPart, UserContentPart,
};
use crate::schema::options::{CacheHint, ExplicitCacheCapability, MaxTokensField, NativeMetadata};
use crate::schema::request::Request;
use crate::schema::tools::{ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultValue};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

const ADAPTER: &str = "openai-chat";
const RESERVED_REASONING_FIELDS: &[&str] = &["role", "content", "refusal", "tool_calls"];
pub(crate) const NATIVE_KEYS: &[&str] = &[
    "store",
    "reasoningEffort",
    "reasoningSummary",
    "textVerbosity",
    "serviceTier",
    "parallelToolCalls",
    "metadata",
    "safetyIdentifier",
    "include",
    "previousResponseId",
    "promptCacheRetention",
    "contextManagement",
    "reasoningMode",
    "reasoningContext",
];

/// Optional protocol-level overrides when composing OpenAI Chat from dialect protocols.
#[derive(Debug, Clone, Default)]
pub(crate) struct EncodeOptions {
    pub(crate) explicit_cache: Option<ExplicitCacheCapability>,
}

/// OpenAI Chat Completions protocol implementation.
pub struct OpenAiChatProtocol;

/// Construct the canonical `chat-completions` [`Api`] handle.
pub fn api() -> Api {
    Api::language("chat-completions", Arc::new(OpenAiChatProtocol))
}

/// Encode a canonical [`Request`] into an OpenAI Chat Completions JSON body.
pub(crate) fn encode_request(request: &Request) -> Result<Map<String, Value>> {
    encode_request_with(request, EncodeOptions::default())
}

/// Encode a canonical [`Request`] with dialect-specific [`EncodeOptions`].
pub(crate) fn encode_request_with(
    request: &Request,
    options: EncodeOptions,
) -> Result<Map<String, Value>> {
    if let Some(field) = request.model.compatibility().reasoning_field.as_deref()
        && RESERVED_REASONING_FIELDS.contains(&field)
    {
        return Err(AiError::invalid_request(format!(
            "OpenAI Chat reasoning field conflicts with reserved field {field}"
        )));
    }

    let explicit_cache = options
        .explicit_cache
        .or_else(|| request.model.capabilities().explicit_cache.clone());
    let owned_request;
    let request = if let Some(ref explicit) = explicit_cache {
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
        .unwrap_or_else(|| detect_supports_strict_mode(provider, base_url));
    let zai_tool_stream = request
        .model
        .compatibility()
        .zai_tool_stream
        .unwrap_or_else(|| detect_zai_tool_stream(provider, base_url, request.model.id()));

    let has_history = has_tool_history(&request.messages);
    let has_active_tools = !definitions.is_empty();
    let metadata_key = request.model.metadata_key();
    let mut cache_budget = CacheBudget::new(explicit_cache.is_some());

    let mut body = Map::new();
    body.insert("model".into(), Value::String(request.model.id().to_owned()));

    let lowered_tools: Option<Vec<Value>> = if !definitions.is_empty() {
        Some(
            definitions
                .iter()
                .map(|t| lower_tool(t, supports_strict_mode, &mut cache_budget))
                .collect(),
        )
    } else if has_history {
        Some(Vec::new())
    } else {
        None
    };

    let messages = lower_messages(request, metadata_key, &mut cache_budget)?;
    body.insert("messages".into(), Value::Array(messages));

    if let Some(tools) = lowered_tools {
        body.insert("tools".into(), Value::Array(tools));
    }

    if has_active_tools && let Some(choice) = &request.tool_choice {
        body.insert("tool_choice".into(), lower_tool_choice(choice));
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

/// Decode an OpenAI Chat Completions SSE response stream into [`StreamEvent`]s.
pub(crate) fn decode_stream(request: &Request, response: ExecutedResponse) -> EventStream {
    OpenAiChatProtocol.decode_stream(request, response)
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
        encode_request(request)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        let include_raw = request.include_raw;
        let state = ParserState::new(
            request.model.metadata_key().to_owned(),
            request.model.compatibility().reasoning_field.clone(),
            request
                .model
                .compatibility()
                .require_finish_reason
                .unwrap_or(true),
        );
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

struct CacheBudget {
    enabled: bool,
    remaining: usize,
}

impl CacheBudget {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            remaining: 4,
        }
    }

    fn take(&mut self, hint: Option<&CacheHint>) -> Option<Value> {
        if !self.enabled {
            return None;
        }
        let hint = hint?;
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("ephemeral".into()));
        if let Some(ttl) = &hint.ttl {
            obj.insert("ttl".into(), Value::String(ttl.clone()));
        }
        Some(Value::Object(obj))
    }
}

fn lower_tool(tool: &ToolDefinition, supports_strict_mode: bool, cache: &mut CacheBudget) -> Value {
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
    let mut out = Map::new();
    out.insert("type".into(), Value::String("function".into()));
    out.insert("function".into(), Value::Object(function));
    if let Some(cc) = cache.take(tool.cache.as_ref()) {
        out.insert("cache_control".into(), cc);
    }
    Value::Object(out)
}

fn lower_tool_choice(choice: &ToolChoice) -> Value {
    match choice {
        ToolChoice::Auto { .. } => Value::String("auto".into()),
        ToolChoice::None => Value::String("none".into()),
        ToolChoice::Required { .. } => Value::String("required".into()),
        ToolChoice::Tool { name, .. } => {
            json!({ "type": "function", "function": { "name": name } })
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
        && let Some(affinity) = &request.affinity
    {
        body.insert("prompt_cache_key".into(), Value::String(affinity.clone()));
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
    cache: &mut CacheBudget,
) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    if !request.system.is_empty() {
        let has_cache = cache.enabled && request.system.iter().any(|p| p.cache.is_some());
        if has_cache {
            let parts: Vec<Value> = request
                .system
                .iter()
                .map(|p| {
                    let mut m = Map::new();
                    m.insert("type".into(), Value::String("text".into()));
                    m.insert("text".into(), Value::String(p.text.clone()));
                    if let Some(cc) = cache.take(p.cache.as_ref()) {
                        m.insert("cache_control".into(), cc);
                    }
                    Value::Object(m)
                })
                .collect();
            out.push(json!({ "role": "system", "content": parts }));
        } else {
            let text = request
                .system
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            out.push(json!({ "role": "system", "content": text }));
        }
    }

    let model_lower = request.model.id().to_ascii_lowercase();
    let is_mistral = ["mistral", "devstral", "codestral", "pixtral", "mixtral"]
        .iter()
        .any(|f| model_lower.contains(f));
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

    for message in &request.messages {
        match message {
            Message::System(sys) => {
                let text = sys
                    .content
                    .iter()
                    .map(|p| p.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                out.push(json!({ "role": "system", "content": text }));
            }
            Message::User(user) => {
                let mut parts = Vec::with_capacity(user.content.len());
                let mut any_structured = false;
                for part in &user.content {
                    match part {
                        UserContentPart::Text(t) => {
                            let mut m = Map::new();
                            m.insert("type".into(), Value::String("text".into()));
                            m.insert("text".into(), Value::String(t.text.clone()));
                            if let Some(cc) = cache.take(t.cache.as_ref()) {
                                m.insert("cache_control".into(), cc);
                                any_structured = true;
                            }
                            parts.push(Value::Object(m));
                        }
                        UserContentPart::Media(m) => {
                            any_structured = true;
                            parts.push(lower_media_part(m)?);
                        }
                    }
                }
                if !any_structured && user.content.len() == 1 {
                    if let UserContentPart::Text(t) = &user.content[0] {
                        out.push(json!({ "role": "user", "content": t.text }));
                    }
                } else if !any_structured {
                    let joined = user
                        .content
                        .iter()
                        .filter_map(|p| match p {
                            UserContentPart::Text(t) => Some(t.text.as_str()),
                            UserContentPart::Media(_) => None,
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    out.push(json!({ "role": "user", "content": joined }));
                } else {
                    out.push(json!({ "role": "user", "content": parts }));
                }
            }
            Message::Assistant(assistant) => {
                let mut text_buf = String::new();
                let mut text_parts: Vec<Value> = Vec::new();
                let mut text_has_cache = false;
                let mut reasoning_buf = String::new();
                let mut reasoning_details: Vec<Value> = Vec::new();
                let mut saw_reasoning_details = false;
                let mut reasoning_opaque: Option<String> = None;
                let mut tool_calls = Vec::new();
                let mut observed_reasoning_field: Option<String> = None;

                for part in &assistant.content {
                    match part {
                        AssistantContentPart::Text(t) => {
                            text_buf.push_str(&t.text);
                            let mut m = Map::new();
                            m.insert("type".into(), Value::String("text".into()));
                            m.insert("text".into(), Value::String(t.text.clone()));
                            if let Some(cc) = cache.take(t.cache.as_ref()) {
                                m.insert("cache_control".into(), cc);
                                text_has_cache = true;
                            }
                            text_parts.push(Value::Object(m));
                        }
                        AssistantContentPart::Reasoning(r) => {
                            reasoning_buf.push_str(&r.text);
                            if let Some(meta) = r.native.as_ref().and_then(|m| m.get(metadata_key))
                            {
                                if observed_reasoning_field.is_none()
                                    && let Some(field) =
                                        meta.get("reasoningField").and_then(Value::as_str)
                                {
                                    observed_reasoning_field = Some(field.to_owned());
                                }
                                if let Some(Value::Array(details)) = meta.get("reasoningDetails") {
                                    saw_reasoning_details = true;
                                    for d in details {
                                        if let Some(lowered) = lower_reasoning_detail(d) {
                                            reasoning_details.push(lowered);
                                        }
                                    }
                                }
                                if reasoning_opaque.is_none()
                                    && let Some(opaque) =
                                        meta.get("reasoningOpaque").and_then(Value::as_str)
                                {
                                    reasoning_opaque = Some(opaque.to_owned());
                                }
                            }
                        }
                        AssistantContentPart::ToolCall(call) => {
                            tool_calls.push(lower_tool_call(call, metadata_key, is_mistral));
                        }
                        _ => {}
                    }
                }

                let mut obj = Map::new();
                obj.insert("role".into(), Value::String("assistant".into()));
                if text_has_cache {
                    obj.insert("content".into(), Value::Array(text_parts));
                } else if text_buf.is_empty() && !tool_calls.is_empty() {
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
                if let Some(opaque) = reasoning_opaque {
                    obj.insert("reasoning_opaque".into(), Value::String(opaque));
                }
                let replays_structured =
                    reasoning_field.is_none() || reasoning_field == Some("reasoning_details");
                if saw_reasoning_details && replays_structured && !reasoning_details.is_empty() {
                    obj.insert("reasoning_details".into(), Value::Array(reasoning_details));
                }
                if (!reasoning_buf.is_empty() || require_reasoning)
                    && reasoning_field != Some("reasoning_details")
                {
                    let field = reasoning_field
                        .or(observed_reasoning_field.as_deref())
                        .unwrap_or("reasoning_content");
                    obj.insert(field.into(), Value::String(reasoning_buf));
                }
                out.push(Value::Object(obj));
            }
            Message::Tool(tool_msg) => {
                for part in &tool_msg.content {
                    lower_tool_result(part, is_mistral, cache, &mut out);
                }
            }
        }
    }
    Ok(out)
}

fn lower_reasoning_detail(value: &Value) -> Option<Value> {
    let obj = value.as_object()?;
    let ty = obj.get("type")?.as_str()?;
    match ty {
        "reasoning.text" | "reasoning.summary" | "reasoning.encrypted" => Some(value.clone()),
        "summary" | "encrypted" => {
            // Kimi's OpenAI-compatible surface rejects the streaming `index` on replay.
            let mut stripped = obj.clone();
            stripped.remove("index");
            Some(Value::Object(stripped))
        }
        _ => None,
    }
}

fn normalize_tool_call_id(id: &str, is_mistral: bool) -> String {
    if !is_mistral {
        return id.to_owned();
    }
    let mut cleaned: String = id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(9)
        .collect();
    while cleaned.len() < 9 {
        cleaned.push('0');
    }
    cleaned
}

fn lower_tool_call(call: &ToolCallPart, metadata_key: &str, is_mistral: bool) -> Value {
    let arguments = serde_json::to_string(&call.input).unwrap_or_else(|_| "{}".to_owned());
    let mut obj = Map::new();
    obj.insert(
        "id".into(),
        Value::String(normalize_tool_call_id(&call.id, is_mistral)),
    );
    obj.insert("type".into(), Value::String("function".into()));
    obj.insert(
        "function".into(),
        json!({ "name": call.name, "arguments": arguments }),
    );

    // Preserve Gemini OpenAI-compatible `extra_content.google.thought_signature` on replay.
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

fn make_tool_message(id: String, text: String, cache_control: Option<Value>) -> Value {
    match cache_control {
        Some(cc) => json!({
            "role": "tool",
            "tool_call_id": id,
            "content": [{ "type": "text", "text": text, "cache_control": cc }]
        }),
        None => json!({ "role": "tool", "tool_call_id": id, "content": text }),
    }
}

fn lower_tool_result(
    part: &ToolResultPart,
    is_mistral: bool,
    cache: &mut CacheBudget,
    out: &mut Vec<Value>,
) {
    let id = normalize_tool_call_id(&part.id, is_mistral);
    let cc = cache.take(part.cache.as_ref());
    match &part.result {
        ToolResultValue::Json { value } => {
            let content = serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned());
            out.push(make_tool_message(id, content, cc));
        }
        ToolResultValue::Text { value } | ToolResultValue::Error { value } => {
            let content = match value {
                Value::String(s) => s.clone(),
                other => serde_json::to_string(other).unwrap_or_default(),
            };
            out.push(make_tool_message(id, content, cc));
        }
        ToolResultValue::Content { value } => {
            let mut texts = Vec::new();
            let mut media = Vec::new();
            for item in value {
                match item {
                    ToolResultContentPart::Text { text } => texts.push(text.as_str()),
                    ToolResultContentPart::File {
                        uri,
                        data,
                        mime,
                        filename,
                    } => {
                        let url = uri.clone().or_else(|| {
                            data.as_ref().map(|b64| format!("data:{mime};base64,{b64}"))
                        });
                        if let Some(url) = url {
                            if mime.eq_ignore_ascii_case("application/pdf") {
                                media.push(json!({
                                    "type": "file",
                                    "file": { "filename": filename.as_deref().unwrap_or("document.pdf"), "file_data": url }
                                }));
                            } else if mime.to_ascii_lowercase().starts_with("video/") {
                                media.push(
                                    json!({ "type": "video_url", "video_url": { "url": url } }),
                                );
                            } else {
                                media.push(
                                    json!({ "type": "image_url", "image_url": { "url": url } }),
                                );
                            }
                        }
                    }
                }
            }
            out.push(make_tool_message(id, texts.join("\n"), cc));
            if !media.is_empty() {
                out.push(json!({ "role": "user", "content": media }));
            }
        }
    }
}

fn lower_media_part(part: &crate::schema::messages::MediaPart) -> Result<Value> {
    let mime = part.media.media_type.to_ascii_lowercase();
    let url = part.media.wire_url().ok_or_else(|| {
        AiError::unsupported(
            "media_ref",
            "OpenAI Chat Completions does not support provider file references; pass bytes, base64, or a URL",
        )
    })?;
    if mime == "application/pdf" {
        return Ok(json!({
            "type": "file",
            "file": {
                "filename": part.filename.as_deref().unwrap_or("document.pdf"),
                "file_data": url,
            }
        }));
    }
    if mime.starts_with("video/") {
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
// Streaming Parser State Machine
// =============================================================================

#[derive(Debug, Deserialize)]
struct WireChunk {
    #[serde(default)]
    choices: Vec<WireChoice>,
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct WireChoice {
    #[serde(default)]
    delta: Option<Map<String, Value>>,
    #[serde(default)]
    finish_reason: Option<String>,
    #[serde(default)]
    usage: Option<Value>,
}

#[derive(Debug, Clone)]
struct ActiveTool {
    id: String,
    name: String,
    arguments: String,
    extra_content: Option<Value>,
}

#[derive(Debug, Default)]
struct PendingTool {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
    extra_content: Option<Value>,
}

struct ParserState {
    metadata_key: String,
    configured_reasoning_field: Option<String>,
    observed_reasoning_field: Option<String>,
    reasoning_text_observed: bool,
    reasoning_details: Vec<Map<String, Value>>,
    reasoning_details_observed: bool,
    reasoning_opaque: Option<String>,
    require_finish_reason: bool,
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
    fn new(
        metadata_key: String,
        configured_reasoning_field: Option<String>,
        require_finish_reason: bool,
    ) -> Self {
        Self {
            metadata_key,
            configured_reasoning_field,
            observed_reasoning_field: None,
            reasoning_text_observed: false,
            reasoning_details: Vec::new(),
            reasoning_details_observed: false,
            reasoning_opaque: None,
            require_finish_reason,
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

    fn step(&mut self, raw: &Value, raw_str: &str) -> Result<Vec<StreamEvent>> {
        let chunk: WireChunk = serde_json::from_value(raw.clone()).map_err(|err| {
            AiError::invalid_output(
                ADAPTER,
                format!("Failed to decode OpenAI Chat chunk: {err}"),
                Some(raw_str.to_owned()),
            )
        })?;

        if let Some(err_val) = chunk.error.as_ref().filter(|v| !v.is_null()) {
            let message = err_val
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("OpenAI Chat stream error")
                .to_owned();
            let status = err_val
                .get("code")
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok());
            return Err(AiError::new(classify_provider_failure(
                ProviderFailureInput {
                    message,
                    status,
                    raw_body: Some(raw_str.to_owned()),
                    data: Some(raw.clone()),
                    http: None,
                    retry_after_ms: None,
                    rate_limit: None,
                },
            )));
        }

        if let Some(usage_val) = chunk.usage.as_ref().filter(|v| !v.is_null())
            && let Some(u) = map_usage(usage_val, &self.metadata_key)
        {
            self.usage = Some(u);
        }

        let Some(choice) = chunk.choices.into_iter().next() else {
            return Ok(Vec::new());
        };

        if let Some(usage_val) = choice.usage.as_ref().filter(|v| !v.is_null())
            && let Some(u) = map_usage(usage_val, &self.metadata_key)
        {
            self.usage = Some(u);
        }

        let mut events = Vec::new();
        let mut choice_finish: Option<FinishDetails> = None;

        if let Some(raw_reason) = choice.finish_reason.as_deref() {
            choice_finish = Some(map_finish_reason(raw_reason, raw_str)?);
        }

        if let Some(delta) = choice.delta {
            // 1. Reasoning delta + structured reasoning_details (MiniMax / OpenRouter / Kimi)
            let scalar =
                extract_reasoning_delta(&delta, self.configured_reasoning_field.as_deref());
            if let Some((field, _)) = scalar {
                self.observed_reasoning_field
                    .get_or_insert_with(|| field.to_owned());
                self.reasoning_text_observed = true;
            }
            let detail_delta = delta
                .get("reasoning_details")
                .and_then(Value::as_array)
                .map(|arr| known_reasoning_details(arr));
            if let Some(ref details) = detail_delta {
                append_reasoning_details(&mut self.reasoning_details, details);
                self.reasoning_details_observed = true;
            }
            if let Some(opaque) = delta
                .get("reasoning_opaque")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.reasoning_opaque = Some(opaque.to_owned());
            }

            let reasoning_text: Option<String> = detail_delta
                .as_deref()
                .filter(|d| !d.is_empty())
                .and_then(|d| detail_text(d, self.reasoning_text_observed))
                .or_else(|| scalar.map(|(_, t)| t.to_owned()));

            if let Some(text) = reasoning_text {
                if !self.reasoning_started {
                    self.reasoning_started = true;
                    events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                        id: "reasoning-0".into(),
                        native: self.reasoning_metadata(false),
                    }));
                }
                events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                    id: "reasoning-0".into(),
                    text,
                    native: None,
                }));
            } else if (self.reasoning_details_observed || self.reasoning_opaque.is_some())
                && !self.reasoning_started
                && (delta
                    .get("content")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
                    || delta
                        .get("refusal")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                    || delta
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty()))
            {
                self.reasoning_started = true;
                events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                    id: "reasoning-0".into(),
                    native: self.reasoning_metadata(false),
                }));
            }

            // 2. Visible text delta
            if let Some(text) = delta.get("content").and_then(Value::as_str)
                && !text.is_empty()
            {
                self.close_reasoning(&mut events);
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
                self.close_reasoning(&mut events);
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
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                self.close_reasoning(&mut events);
                self.close_text(&mut events);
                for tc in tool_calls {
                    self.handle_tool_delta(tc, &mut events)?;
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

    fn handle_tool_delta(&mut self, tc: &Value, events: &mut Vec<StreamEvent>) -> Result<()> {
        let Some(obj) = tc.as_object() else {
            return Ok(());
        };
        let tc_id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let index = obj
            .get("index")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .or_else(|| self.find_tool_index_by_id(tc_id))
            .or_else(|| {
                if tc_id.is_none() {
                    self.latest_tool_index
                } else {
                    None
                }
            })
            .unwrap_or(self.next_tool_index);

        self.latest_tool_index = Some(index);
        self.next_tool_index = self.next_tool_index.max(index + 1);

        let func = obj.get("function").and_then(Value::as_object);
        let name = func
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let args = func
            .and_then(|f| f.get("arguments"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let extra = obj
            .get("extra_content")
            .filter(|v| is_valid_extra_content(v))
            .cloned();

        if let Some(active) = self.tools.get_mut(&index) {
            if !args.is_empty() {
                active.arguments.push_str(args);
                events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                    id: active.id.clone(),
                    name: active.name.clone(),
                    namespace: None,
                    text: args.to_owned(),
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
        pending.arguments.push_str(args);
        if pending.extra_content.is_none() && extra.is_some() {
            pending.extra_content = extra;
        }

        if let (Some(id), Some(name)) = (pending.id.clone(), pending.name.clone()) {
            let pending = self.pending_tools.remove(&index).unwrap();
            let native = self.tool_native(pending.extra_content.as_ref());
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

    fn tool_native(&self, extra_content: Option<&Value>) -> Option<NativeMetadata> {
        let extra = extra_content?;
        let mut inner = Map::new();
        inner.insert("extraContent".into(), extra.clone());
        let mut meta = NativeMetadata::new();
        meta.insert(self.metadata_key.clone(), inner);
        Some(meta)
    }

    fn reasoning_metadata(&self, include_details: bool) -> Option<NativeMetadata> {
        let mut inner = Map::new();
        if let Some(field) = self
            .observed_reasoning_field
            .as_deref()
            .or(self.configured_reasoning_field.as_deref())
        {
            inner.insert("reasoningField".into(), Value::String(field.to_owned()));
        }
        if include_details && self.reasoning_details_observed {
            inner.insert(
                "reasoningDetails".into(),
                Value::Array(
                    self.reasoning_details
                        .iter()
                        .cloned()
                        .map(Value::Object)
                        .collect(),
                ),
            );
        }
        if include_details && let Some(opaque) = &self.reasoning_opaque {
            inner.insert("reasoningOpaque".into(), Value::String(opaque.clone()));
        }
        if inner.is_empty() {
            return None;
        }
        let mut meta = NativeMetadata::new();
        meta.insert(self.metadata_key.clone(), inner);
        Some(meta)
    }

    fn close_reasoning(&mut self, events: &mut Vec<StreamEvent>) {
        if self.reasoning_started && !self.reasoning_ended {
            self.reasoning_ended = true;
            events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                id: "reasoning-0".into(),
                text: None,
                native: self.reasoning_metadata(true),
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
        let mut out = Vec::with_capacity(tools.len() * 2);
        for (_, tool) in tools {
            let native = self.tool_native(tool.extra_content.as_ref());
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

    fn finalize(&mut self) -> Result<Vec<StreamEvent>> {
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

fn known_reasoning_details(details: &[Value]) -> Vec<Map<String, Value>> {
    let mut out = Vec::new();
    for item in details {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(ty) = obj.get("type").and_then(Value::as_str) else {
            continue;
        };
        let valid = match ty {
            "reasoning.text" | "reasoning.summary" => true,
            "reasoning.encrypted" => obj.get("data").and_then(Value::as_str).is_some(),
            "summary" => obj.get("summary").and_then(Value::as_str).is_some(),
            "encrypted" => obj.get("encrypted").and_then(Value::as_str).is_some(),
            _ => false,
        };
        if valid {
            out.push(obj.clone());
        }
    }
    out
}

fn detail_text(details: &[Map<String, Value>], hide_kimi_summary: bool) -> Option<String> {
    let mut out = String::new();
    for detail in details {
        match detail.get("type").and_then(Value::as_str) {
            Some("reasoning.text") => {
                if let Some(t) = detail.get("text").and_then(Value::as_str) {
                    out.push_str(t);
                }
            }
            Some("reasoning.summary") => {
                if let Some(s) = detail.get("summary").and_then(Value::as_str) {
                    out.push_str(s);
                }
            }
            Some("summary") if !hide_kimi_summary => {
                if let Some(s) = detail.get("summary").and_then(Value::as_str) {
                    out.push_str(s);
                }
            }
            _ => {}
        }
    }
    (!out.is_empty()).then_some(out)
}

fn append_reasoning_details(result: &mut Vec<Map<String, Value>>, details: &[Map<String, Value>]) {
    for detail in details {
        if let Some(prev) = result.last_mut()
            && let Some(merged) = merge_reasoning_detail(prev, detail)
        {
            *prev = merged;
            continue;
        }
        result.push(detail.clone());
    }
}

fn conflicting_detail_value(prev: Option<&Value>, curr: Option<&Value>) -> bool {
    match (prev, curr) {
        (Some(p), Some(c)) if !p.is_null() && !c.is_null() => p != c,
        _ => false,
    }
}

fn conflicting_reasoning_details(prev: &Map<String, Value>, curr: &Map<String, Value>) -> bool {
    let sig_conflict = prev
        .get("signature")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .zip(
            curr.get("signature")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty()),
        )
        .is_some_and(|(a, b)| a != b);
    conflicting_detail_value(prev.get("id"), curr.get("id"))
        || conflicting_detail_value(prev.get("index"), curr.get("index"))
        || conflicting_detail_value(prev.get("format"), curr.get("format"))
        || sig_conflict
}

fn merge_reasoning_detail(
    prev: &Map<String, Value>,
    curr: &Map<String, Value>,
) -> Option<Map<String, Value>> {
    if conflicting_reasoning_details(prev, curr) {
        return None;
    }
    let prev_ty = prev.get("type").and_then(Value::as_str)?;
    let curr_ty = curr.get("type").and_then(Value::as_str)?;
    if prev_ty != curr_ty {
        return None;
    }
    let field = match prev_ty {
        "reasoning.text" => "text",
        "reasoning.summary" | "summary" => "summary",
        _ => return None,
    };
    let mut merged = prev.clone();
    for (k, v) in curr {
        merged.insert(k.clone(), v.clone());
    }
    let combined = format!(
        "{}{}",
        prev.get(field).and_then(Value::as_str).unwrap_or(""),
        curr.get(field).and_then(Value::as_str).unwrap_or("")
    );
    merged.insert(field.into(), Value::String(combined));
    for key in ["signature", "format"] {
        let p = prev.get(key);
        let c = curr.get(key);
        let chosen = match (p, c) {
            (Some(Value::String(s)), _) if !s.is_empty() => Some(Value::String(s.clone())),
            (_, Some(Value::String(s))) if !s.is_empty() => Some(Value::String(s.clone())),
            (Some(v), _) => Some(v.clone()),
            (None, Some(v)) => Some(v.clone()),
            (None, None) => None,
        };
        if let Some(v) = chosen {
            merged.insert(key.into(), v);
        }
    }
    Some(merged)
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

fn map_usage(value: &Value, metadata_key: &str) -> Option<Usage> {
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
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(Value::as_u64)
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
        cost: None,
        native: Some(native),
        ..Default::default()
    })
}
