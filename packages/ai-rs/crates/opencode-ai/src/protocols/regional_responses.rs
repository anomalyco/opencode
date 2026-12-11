//! Open Responses wire protocol (`POST /responses`, HTTP/SSE)
//! composed by Tier 2 regional providers (Alibaba, Meta, Moonshot, MiniMax, Z.AI Coding Plan).
//!
//! Port of `packages/ai/src/protocols/open-responses.ts` and
//! `packages/ai/src/protocols/utils/responses-hosted-tools.ts`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::classify::{ProviderFailureInput, classify_provider_failure, reported_code};
use crate::error::{AiError, AiErrorReason, ProviderProblem, Result};
use crate::protocols::regional_shared::sanitize_tool_definition;
use crate::protocols::shared::{
    flatten_tools, json_number_f64, subtract_tokens, sum_tokens, tool_call_from_json_text,
};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent, ToolCallEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, ToolResultEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::messages::{
    AssistantContentPart, MediaPart, Message, TextPart, ToolCallPart, ToolResultPart,
    UserContentPart,
};
use crate::schema::options::{CachePolicy, NativeMetadata};
use crate::schema::request::Request;
use crate::schema::tools::{ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultValue};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

pub const PATH: &str = "/responses";
const ADAPTER: &str = "open-responses";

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
];

/// Adapter callbacks allowing provider-specific Responses dialects (Alibaba, Meta)
/// to customize hosted tool lowering, replay restoration, and stream event handling.
pub(crate) trait ResponsesAdapter: Send + Sync {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn name(&self) -> &'static str {
        "Open Responses"
    }

    fn lower_native_tool(&self, _tool: &ToolDefinition) -> Option<Result<Value>> {
        None
    }

    fn is_hosted_replay_item(&self, item: &Map<String, Value>) -> bool {
        is_common_hosted_item(item)
    }

    /// Optional hook called on each normalized SSE event before default Responses handling.
    /// Returning `Some(events)` consumes the event; returning `None` falls through to default.
    fn intercept_event(
        &self,
        _state: &mut ParserState,
        _event: &mut Map<String, Value>,
    ) -> Result<Option<Vec<StreamEvent>>> {
        Ok(None)
    }

    /// Optional hook called on the events emitted by default handling for a normalized event.
    fn post_process_events(
        &self,
        _state: &ParserState,
        _event: &Map<String, Value>,
        events: Vec<StreamEvent>,
    ) -> Result<Vec<StreamEvent>> {
        Ok(events)
    }
}

pub(crate) struct BaseResponsesAdapter;
impl ResponsesAdapter for BaseResponsesAdapter {}

/// Construct the baseline Open Responses [`Api`] (used by Moonshot, MiniMax, Z.AI Coding Plan).
pub(crate) fn api() -> Api {
    Api::language("responses", Arc::new(RegionalResponsesProtocol))
}

struct RegionalResponsesProtocol;

impl LanguageProtocol for RegionalResponsesProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        PATH
    }

    fn native_keys(&self) -> &'static [&'static str] {
        NATIVE_KEYS
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        encode_request_with_adapter(request, &BaseResponsesAdapter)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        decode_stream_with_adapter(request, response, Arc::new(BaseResponsesAdapter))
    }
}

pub(crate) fn is_common_hosted_item(item: &Map<String, Value>) -> bool {
    let Some(ty) = item.get("type").and_then(Value::as_str) else {
        return false;
    };
    let has_id = item.get("id").and_then(Value::as_str).is_some();
    has_id
        && matches!(
            ty,
            "web_search_call" | "file_search_call" | "code_interpreter_call" | "mcp_call"
        )
}

// =============================================================================
// Request Lowering
// =============================================================================

pub(crate) fn encode_request_with_adapter(
    request: &Request,
    adapter: &dyn ResponsesAdapter,
) -> Result<Map<String, Value>> {
    let sanitizer = request.model.compatibility().sanitizer;
    let definitions: Vec<ToolDefinition> = flatten_tools(&request.tools)
        .into_iter()
        .map(|t| sanitize_tool_definition(&t, sanitizer, request.model.id()))
        .collect();

    let mut input = Vec::new();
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
    input.extend(lower_messages(request, adapter)?);

    let mut body = Map::new();
    body.insert("model".into(), Value::String(request.model.id().to_owned()));
    body.insert("input".into(), Value::Array(input));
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

    let native = &request.native;
    if let Some(store) = native.get("store").and_then(Value::as_bool) {
        body.insert("store".into(), Value::Bool(store));
    }
    if let Some(metadata) = native.get("metadata").and_then(Value::as_object)
        && metadata.values().all(Value::is_string)
    {
        body.insert("metadata".into(), Value::Object(metadata.clone()));
    }
    if let Some(safety) = native.get("safetyIdentifier").and_then(Value::as_str) {
        body.insert("safety_identifier".into(), Value::String(safety.to_owned()));
    }
    if let Some(include_obfuscation) = native
        .get("streamOptions")
        .and_then(Value::as_object)
        .and_then(|s| s.get("includeObfuscation"))
        .and_then(Value::as_bool)
    {
        body.insert(
            "stream_options".into(),
            json!({ "include_obfuscation": include_obfuscation }),
        );
    }
    if let Some(top_logprobs) = native.get("topLogprobs").and_then(Value::as_u64)
        && top_logprobs <= 20
    {
        body.insert("top_logprobs".into(), Value::Number(top_logprobs.into()));
    }
    if !matches!(request.cache, Some(CachePolicy::None))
        && request.model.capabilities().affinity != Some(false)
        && let Some(affinity) = &request.affinity
    {
        let clamped: String = affinity.chars().take(64).collect();
        body.insert("prompt_cache_key".into(), Value::String(clamped));
    }
    if let Some(arr) = native.get("include").and_then(Value::as_array) {
        let strings: Vec<Value> = arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| Value::String(s.to_owned())))
            .collect();
        if strings.len() == arr.len() && !strings.is_empty() {
            body.insert("include".into(), Value::Array(strings));
        }
    }

    let reasoning_effort = native.get("reasoningEffort").and_then(Value::as_str);
    let reasoning_summary = native
        .get("reasoningSummary")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "auto" | "concise" | "detailed"));
    if reasoning_effort.is_some() || reasoning_summary.is_some() {
        let mut r = Map::new();
        if let Some(effort) = reasoning_effort {
            r.insert("effort".into(), Value::String(effort.to_owned()));
        }
        if let Some(summary) = reasoning_summary {
            r.insert("summary".into(), Value::String(summary.to_owned()));
        }
        body.insert("reasoning".into(), Value::Object(r));
    }

    if let Some(verbosity) = native.get("textVerbosity").and_then(Value::as_str) {
        body.insert("text".into(), json!({ "verbosity": verbosity }));
    }
    if let Some(tier) = native.get("serviceTier").and_then(Value::as_str) {
        body.insert("service_tier".into(), Value::String(tier.to_owned()));
    }
    if let Some(max_tc) = native.get("maxToolCalls").and_then(Value::as_u64) {
        body.insert("max_tool_calls".into(), Value::Number(max_tc.into()));
    }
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
    if let Some(trunc) = native
        .get("truncation")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "auto" | "disabled"))
    {
        body.insert("truncation".into(), Value::String(trunc.to_owned()));
    }

    if !definitions.is_empty() {
        let mut lowered = Vec::with_capacity(definitions.len());
        for def in &definitions {
            if def.native.is_some() {
                if let Some(res) = adapter.lower_native_tool(def) {
                    lowered.push(res?);
                } else {
                    return Err(AiError::invalid_request(format!(
                        "{} does not support provider-native tool {}",
                        adapter.name(),
                        def.name
                    )));
                }
            } else {
                lowered.push(json!({
                    "type": "function",
                    "name": def.name,
                    "description": def.description,
                    "parameters": def.input_schema,
                    "strict": false,
                }));
            }
        }
        body.insert("tools".into(), Value::Array(lowered));
    }

    if let Some(allowed) = parse_allowed_tools(native) {
        body.insert("tool_choice".into(), allowed);
    } else if let Some(choice) = &request.tool_choice {
        body.insert("tool_choice".into(), lower_tool_choice(choice));
    }

    Ok(body)
}

fn parse_allowed_tools(native: &Map<String, Value>) -> Option<Value> {
    let obj = native.get("allowedTools")?.as_object()?;
    let names = obj.get("toolNames")?.as_array()?;
    let mut tools = Vec::with_capacity(names.len());
    for n in names {
        let name = n.as_str()?;
        tools.push(json!({ "type": "function", "name": name }));
    }
    if tools.is_empty() {
        return None;
    }
    let mode = obj
        .get("mode")
        .and_then(Value::as_str)
        .filter(|m| matches!(*m, "auto" | "none" | "required"))
        .unwrap_or("auto");
    Some(json!({
        "type": "allowed_tools",
        "mode": mode,
        "tools": tools,
    }))
}

fn lower_tool_choice(choice: &ToolChoice) -> Value {
    match choice {
        ToolChoice::Auto { .. } => Value::String("auto".into()),
        ToolChoice::None => Value::String("none".into()),
        ToolChoice::Required { .. } => Value::String("required".into()),
        ToolChoice::Tool { name, .. } => json!({ "type": "function", "name": name }),
    }
}

fn item_id<'a>(native: Option<&'a NativeMetadata>, metadata_key: &str) -> Option<&'a str> {
    let id = native?.get(metadata_key)?.get("itemId")?.as_str()?;
    let sep = id.find('_')?;
    (sep > 0 && sep < id.len() - 1).then_some(id)
}

fn rejects_pending_commentary(request: &Request) -> bool {
    request.model.provider() == "meta"
        || request.model.id().to_ascii_lowercase().starts_with("muse-")
        || request.model.id().to_ascii_lowercase().contains("/muse-")
}

fn lower_media(part: &MediaPart, adapter: &dyn ResponsesAdapter) -> Result<Value> {
    let mime = part.media.media_type.to_ascii_lowercase();
    let location = part.media.wire_url().ok_or_else(|| {
        AiError::invalid_request(format!(
            "{} requires inline media (bytes or base64) or a URL",
            adapter.name()
        ))
    })?;
    if mime.starts_with("image/") {
        return Ok(json!({ "type": "input_image", "image_url": location }));
    }
    if mime.starts_with("video/") {
        return Ok(json!({ "type": "input_video", "video_url": location }));
    }
    if matches!(
        part.media.source,
        crate::schema::media::MediaSource::Url { .. }
    ) {
        return Ok(json!({ "type": "input_file", "file_url": location }));
    }
    let filename = part
        .filename
        .as_deref()
        .unwrap_or(if mime == "application/pdf" {
            "document.pdf"
        } else {
            "file"
        });
    Ok(json!({
        "type": "input_file",
        "filename": filename,
        "file_data": location,
    }))
}

fn lower_tool_result_output(
    part: &ToolResultPart,
    adapter: &dyn ResponsesAdapter,
) -> Result<Value> {
    match &part.result {
        ToolResultValue::Json { value } => Ok(Value::String(
            serde_json::to_string(value).unwrap_or_else(|_| "null".into()),
        )),
        ToolResultValue::Text { value } | ToolResultValue::Error { value } => {
            let s = match value {
                Value::String(s) => s.clone(),
                other => serde_json::to_string(other).unwrap_or_default(),
            };
            Ok(Value::String(s))
        }
        ToolResultValue::Content { value } => {
            let mut items = Vec::with_capacity(value.len());
            for item in value {
                match item {
                    ToolResultContentPart::Text { text } => {
                        items.push(json!({ "type": "input_text", "text": text }));
                    }
                    ToolResultContentPart::File {
                        uri,
                        data,
                        mime,
                        filename,
                    } => {
                        let asset = if let Some(b64) = data {
                            crate::schema::media::MediaAsset::base64(b64.clone(), mime.clone())
                        } else if let Some(u) = uri {
                            if let Some(parsed) = crate::schema::media::MediaAsset::from_data_url(u)
                            {
                                crate::schema::media::MediaAsset {
                                    media_type: mime.clone(),
                                    ..parsed
                                }
                            } else {
                                crate::schema::media::MediaAsset::url(u.clone(), mime.clone())
                            }
                        } else {
                            continue;
                        };
                        let mut mp = MediaPart::new(asset);
                        if let Some(f) = filename {
                            mp.filename = Some(f.clone());
                        }
                        items.push(lower_media(&mp, adapter)?);
                    }
                }
            }
            Ok(Value::Array(items))
        }
    }
}

fn lower_messages(request: &Request, adapter: &dyn ResponsesAdapter) -> Result<Vec<Value>> {
    let mut input: Vec<Value> = Vec::new();
    let key = request.model.metadata_key();
    let pending_commentary_rejected = rejects_pending_commentary(request);

    for message in &request.messages {
        match message {
            Message::System(sys) => {
                let text = sys
                    .content
                    .iter()
                    .map(|p| p.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                input.push(json!({
                    "type": "message",
                    "role": "developer",
                    "content": text,
                }));
            }
            Message::User(user) => {
                let mut content = Vec::with_capacity(user.content.len());
                for part in &user.content {
                    match part {
                        UserContentPart::Text(t) => {
                            content.push(json!({ "type": "input_text", "text": t.text }));
                        }
                        UserContentPart::Media(m) => {
                            content.push(lower_media(m, adapter)?);
                        }
                    }
                }
                if !content.is_empty() {
                    input.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": content,
                    }));
                }
            }
            Message::Assistant(assistant) => {
                let mut text_buf: Vec<&TextPart> = Vec::new();
                let mut reasoning_indices: HashMap<String, usize> = HashMap::new();
                let mut hosted_items: HashSet<String> = HashSet::new();
                let mut called_tool = false;

                let flush_text =
                    |text_buf: &mut Vec<&TextPart>, input: &mut Vec<Value>, called_tool: bool| {
                        if text_buf.is_empty() {
                            return;
                        }
                        struct Group<'a> {
                            id: Option<String>,
                            phase: Option<MessagePhase>,
                            parts: Vec<&'a TextPart>,
                        }
                        let mut groups: Vec<Group<'_>> = Vec::new();
                        for part in text_buf.drain(..) {
                            let id = item_id(part.native.as_ref(), key).map(str::to_owned);
                            let raw_phase = MessagePhase::parse(
                                part.native
                                    .as_ref()
                                    .and_then(|m| m.get(key))
                                    .and_then(|m| m.get("phase")),
                            );
                            let phase = if called_tool
                                && pending_commentary_rejected
                                && raw_phase == Some(MessagePhase::Commentary)
                            {
                                None
                            } else {
                                raw_phase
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
                            if let Some(phase) = group.phase {
                                obj.insert("phase".into(), phase.to_json());
                            }
                            input.push(Value::Object(obj));
                        }
                    };

                for part in &assistant.content {
                    match part {
                        AssistantContentPart::Text(t) => text_buf.push(t),
                        AssistantContentPart::Reasoning(r) => {
                            flush_text(&mut text_buf, &mut input, called_tool);
                            let Some(meta) = r.native.as_ref().and_then(|m| m.get(key)) else {
                                continue;
                            };
                            let id = item_id(r.native.as_ref(), key).map(str::to_owned);
                            let enc = meta.get("reasoningEncryptedContent").and_then(|v| match v {
                                Value::String(_) | Value::Null => Some(v.clone()),
                                _ => None,
                            });
                            let has_enc_str = enc
                                .as_ref()
                                .and_then(Value::as_str)
                                .is_some_and(|s| !s.is_empty());
                            if r.text.is_empty() && !has_enc_str {
                                continue;
                            }
                            let summary_entry = if r.text.is_empty() {
                                None
                            } else {
                                Some(json!({ "type": "summary_text", "text": r.text }))
                            };
                            if let Some(ref rid) = id
                                && let Some(&idx) = reasoning_indices.get(rid)
                            {
                                if let Some(obj) = input[idx].as_object_mut() {
                                    if let Some(entry) = summary_entry
                                        && let Some(arr) =
                                            obj.get_mut("summary").and_then(Value::as_array_mut)
                                    {
                                        arr.push(entry);
                                    }
                                    if has_enc_str && let Some(e) = enc {
                                        obj.insert("encrypted_content".into(), e);
                                    }
                                }
                                continue;
                            }
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String("reasoning".into()));
                            if let Some(ref rid) = id {
                                obj.insert("id".into(), Value::String(rid.clone()));
                            }
                            let mut summary = Vec::new();
                            if let Some(entry) = summary_entry {
                                summary.push(entry);
                            }
                            obj.insert("summary".into(), Value::Array(summary));
                            if let Some(e) = enc {
                                obj.insert("encrypted_content".into(), e);
                            }
                            let idx = input.len();
                            if let Some(rid) = id {
                                reasoning_indices.insert(rid, idx);
                            }
                            input.push(Value::Object(obj));
                        }
                        AssistantContentPart::ToolCall(tc) => {
                            flush_text(&mut text_buf, &mut input, called_tool);
                            if tc.provider_executed == Some(true) {
                                continue;
                            }
                            input.push(lower_tool_call(tc, key));
                            called_tool = true;
                        }
                        AssistantContentPart::ToolResult(tr)
                            if tr.provider_executed == Some(true) =>
                        {
                            flush_text(&mut text_buf, &mut input, called_tool);
                            let id = item_id(tr.native.as_ref(), key);
                            if let Some(id) = id
                                && let ToolResultValue::Json { value } = &tr.result
                                && let Some(obj) = value.as_object()
                                && adapter.is_hosted_replay_item(obj)
                                && obj.get("id").and_then(Value::as_str) == Some(id)
                            {
                                if hosted_items.insert(id.to_owned()) {
                                    input.push(Value::Object(obj.clone()));
                                }
                                continue;
                            }
                            let out_val = lower_tool_result_output(tr, adapter)?;
                            let user_content = match out_val {
                                Value::Array(arr) => arr,
                                Value::String(s) => {
                                    vec![json!({ "type": "input_text", "text": s })]
                                }
                                other => {
                                    vec![json!({ "type": "input_text", "text": other.to_string() })]
                                }
                            };
                            input.push(json!({
                                "type": "message",
                                "role": "user",
                                "content": user_content,
                            }));
                        }
                        AssistantContentPart::Media(m) => {
                            flush_text(&mut text_buf, &mut input, called_tool);
                            input.push(json!({
                                "type": "message",
                                "role": "user",
                                "content": [lower_media(m, adapter)?],
                            }));
                        }
                        AssistantContentPart::Compaction(c) => {
                            flush_text(&mut text_buf, &mut input, called_tool);
                            let Some(enc) = &c.encrypted else {
                                return Err(AiError::invalid_request(
                                    "Compaction state must include encrypted content for Responses replay",
                                ));
                            };
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String("compaction".into()));
                            obj.insert("encrypted_content".into(), Value::String(enc.clone()));
                            input.push(Value::Object(obj));
                        }
                        _ => {
                            return Err(AiError::invalid_request(format!(
                                "{} assistant messages only support text, reasoning, tool-call, tool-result, and media content",
                                adapter.name()
                            )));
                        }
                    }
                }
                flush_text(&mut text_buf, &mut input, called_tool);
            }
            Message::Tool(tool_msg) => {
                for part in &tool_msg.content {
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": part.id,
                        "output": lower_tool_result_output(part, adapter)?,
                    }));
                }
            }
        }
    }

    Ok(input)
}

fn lower_tool_call(tc: &ToolCallPart, metadata_key: &str) -> Value {
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String("function_call".into()));
    if let Some(id) = item_id(tc.native.as_ref(), metadata_key) {
        obj.insert("id".into(), Value::String(id.to_owned()));
    }
    obj.insert("call_id".into(), Value::String(tc.id.clone()));
    obj.insert("name".into(), Value::String(tc.name.clone()));
    if let Some(ns) = &tc.namespace {
        obj.insert("namespace".into(), Value::String(ns.clone()));
    }
    obj.insert(
        "arguments".into(),
        Value::String(serde_json::to_string(&tc.input).unwrap_or_else(|_| "{}".into())),
    );
    obj.insert("status".into(), Value::String("completed".into()));
    Value::Object(obj)
}

// =============================================================================
// Hosted Tool Helpers (port of responses-hosted-tools.ts)
// =============================================================================

/// Emit provider-executed `ToolCall` + `ToolResult` for a completed hosted tool item.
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
    let native = Some(state.native_meta(meta_inner));
    let result = match result_override {
        Some(r) => r,
        None => {
            if let Some(err) = item.get("error").filter(|v| !v.is_null()) {
                ToolResultValue::Error { value: err.clone() }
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

// =============================================================================
// Streaming Parser State Machine
// =============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum SummaryStatus {
    Active,
    CanConclude,
    Concluded,
}

struct ReasoningItemState {
    encrypted_content: Option<Value>,
    summary_parts: BTreeMap<usize, SummaryStatus>,
    delta_indexes: HashSet<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MessagePhase {
    Commentary,
    FinalAnswer,
    Null,
}

impl MessagePhase {
    fn parse(value: Option<&Value>) -> Option<Self> {
        match value {
            Some(Value::Null) => Some(Self::Null),
            Some(Value::String(s)) if s == "commentary" => Some(Self::Commentary),
            Some(Value::String(s)) if s == "final_answer" => Some(Self::FinalAnswer),
            _ => None,
        }
    }

    fn to_json(self) -> Value {
        match self {
            Self::Commentary => Value::String("commentary".into()),
            Self::FinalAnswer => Value::String("final_answer".into()),
            Self::Null => Value::Null,
        }
    }
}

struct ActiveMessage {
    id: String,
    phase: Option<MessagePhase>,
}

struct ActiveTool {
    call_id: String,
    name: String,
    namespace: Option<String>,
    arguments: String,
    native: Option<NativeMetadata>,
}

pub(crate) struct ParserState {
    pub(crate) adapter_id: &'static str,
    pub(crate) adapter_name: &'static str,
    pub(crate) metadata_key: String,
    pub(crate) output_items: BTreeMap<usize, String>,
    pub(crate) completed_items: HashSet<String>,
    open_text: HashSet<String>,
    open_reasoning: HashSet<String>,
    refused: bool,
    message: Option<ActiveMessage>,
    reasoning_items: HashMap<String, ReasoningItemState>,
    tools: HashMap<String, ActiveTool>,
    has_function_call: bool,
    minted_seq: u64,
    finished: bool,
}

impl ParserState {
    fn new(adapter_id: &'static str, adapter_name: &'static str, metadata_key: String) -> Self {
        Self {
            adapter_id,
            adapter_name,
            metadata_key,
            output_items: BTreeMap::new(),
            completed_items: HashSet::new(),
            open_text: HashSet::new(),
            open_reasoning: HashSet::new(),
            refused: false,
            message: None,
            reasoning_items: HashMap::new(),
            tools: HashMap::new(),
            has_function_call: false,
            minted_seq: 0,
            finished: false,
        }
    }

    pub(crate) fn native_meta(&self, inner: Map<String, Value>) -> NativeMetadata {
        let mut meta = NativeMetadata::new();
        meta.insert(self.metadata_key.clone(), inner);
        meta
    }

    pub(crate) fn normalize(&mut self, mut event: Map<String, Value>) -> Map<String, Value> {
        let output_index = event
            .get("output_index")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        if event.get("item_id").and_then(Value::as_str).is_some()
            && let Some(idx) = output_index
            && let Some(mapped) = self.output_items.get(&idx)
        {
            event.insert("item_id".into(), Value::String(mapped.clone()));
        }
        if let Some(Value::Object(item)) = event.get_mut("item") {
            let resolved_id = output_index
                .and_then(|idx| self.output_items.get(&idx).cloned())
                .or_else(|| item.get("id").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_else(|| {
                    let prefix = match item.get("type").and_then(Value::as_str) {
                        Some("message") => "msg",
                        Some("reasoning") => "rs",
                        Some("function_call") => "fc",
                        Some("custom_tool_call") => "ctc",
                        Some("compaction") => "cmp",
                        _ => "item",
                    };
                    self.minted_seq += 1;
                    format!("{prefix}_{}", self.minted_seq)
                });
            item.insert("id".into(), Value::String(resolved_id));
        }
        event
    }

    fn text_meta(&self, id: &str, phase: Option<MessagePhase>) -> NativeMetadata {
        let mut inner = Map::new();
        inner.insert("itemId".into(), Value::String(id.to_owned()));
        if let Some(p) = phase {
            inner.insert("phase".into(), p.to_json());
        }
        self.native_meta(inner)
    }

    fn reasoning_meta(&self, id: &str, encrypted: Option<&Value>) -> NativeMetadata {
        let mut inner = Map::new();
        inner.insert("itemId".into(), Value::String(id.to_owned()));
        inner.insert(
            "reasoningEncryptedContent".into(),
            encrypted.cloned().unwrap_or(Value::Null),
        );
        self.native_meta(inner)
    }

    pub(crate) fn step_default(
        &mut self,
        event: &Map<String, Value>,
        raw_str: &str,
    ) -> Result<Vec<StreamEvent>> {
        let event_type = match event.get("type").and_then(Value::as_str) {
            Some(t) => t,
            None => {
                if event.get("error").is_some_and(|v| !v.is_null()) {
                    "error"
                } else {
                    return Ok(Vec::new());
                }
            }
        };

        match event_type {
            "response.output_text.delta" => {
                let Some(id) = event.get("item_id").and_then(Value::as_str) else {
                    return Err(AiError::invalid_output(
                        self.adapter_id,
                        "response.output_text.delta is missing item_id",
                        Some(raw_str.to_owned()),
                    ));
                };
                Ok(self.on_output_text_delta(id, event.get("delta").and_then(Value::as_str)))
            }
            "response.output_text.done" => {
                let Some(id) = event.get("item_id").and_then(Value::as_str) else {
                    return Err(AiError::invalid_output(
                        self.adapter_id,
                        "response.output_text.done is missing item_id",
                        Some(raw_str.to_owned()),
                    ));
                };
                Ok(self.on_output_text_done(id, event.get("text").and_then(Value::as_str)))
            }
            "response.refusal.delta" => {
                let (Some(id), Some(delta)) = (
                    event.get("item_id").and_then(Value::as_str),
                    event.get("delta").and_then(Value::as_str),
                ) else {
                    return Err(AiError::invalid_output(
                        self.adapter_id,
                        "response.refusal.delta is malformed",
                        Some(raw_str.to_owned()),
                    ));
                };
                if self.message.as_ref().is_some_and(|m| m.id == id) && !delta.is_empty() {
                    self.refused = true;
                }
                Ok(self.on_output_text_delta(id, Some(delta)))
            }
            "response.refusal.done" => {
                let (Some(id), Some(val)) = (
                    event.get("item_id").and_then(Value::as_str),
                    event.get("refusal").and_then(Value::as_str),
                ) else {
                    return Err(AiError::invalid_output(
                        self.adapter_id,
                        "response.refusal.done is malformed",
                        Some(raw_str.to_owned()),
                    ));
                };
                if self.message.as_ref().is_some_and(|m| m.id == id) && !val.is_empty() {
                    self.refused = true;
                }
                Ok(self.on_output_text_done(id, Some(val)))
            }
            "response.reasoning.delta" | "response.reasoning_summary_text.delta" => {
                let Some(id) = event.get("item_id").and_then(Value::as_str) else {
                    return Err(AiError::invalid_output(
                        self.adapter_id,
                        format!("{event_type} is missing item_id"),
                        Some(raw_str.to_owned()),
                    ));
                };
                let index = event
                    .get("summary_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                Ok(self.on_reasoning_delta(id, index, event.get("delta").and_then(Value::as_str)))
            }
            "response.reasoning.done"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.done" => {
                let Some(id) = event.get("item_id").and_then(Value::as_str) else {
                    return Err(AiError::invalid_output(
                        self.adapter_id,
                        format!("{event_type} is missing item_id"),
                        Some(raw_str.to_owned()),
                    ));
                };
                let index = event
                    .get("summary_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let already_streamed = self
                    .reasoning_items
                    .get(id)
                    .is_some_and(|r| r.delta_indexes.contains(&index));
                if already_streamed {
                    return Ok(Vec::new());
                }
                Ok(self.on_reasoning_delta(id, index, event.get("text").and_then(Value::as_str)))
            }
            "response.reasoning_summary_part.added" => {
                let Some(id) = event.get("item_id").and_then(Value::as_str) else {
                    return Err(AiError::invalid_output(
                        self.adapter_id,
                        "response.reasoning_summary_part.added is missing item_id",
                        Some(raw_str.to_owned()),
                    ));
                };
                if let Some(index) = event.get("summary_index").and_then(Value::as_u64) {
                    Ok(self.start_reasoning_summary_part(id, index as usize))
                } else {
                    Ok(Vec::new())
                }
            }
            "response.reasoning_summary_part.done" => {
                let Some(id) = event.get("item_id").and_then(Value::as_str) else {
                    return Err(AiError::invalid_output(
                        self.adapter_id,
                        "response.reasoning_summary_part.done is missing item_id",
                        Some(raw_str.to_owned()),
                    ));
                };
                if let Some(index) = event.get("summary_index").and_then(Value::as_u64)
                    && let Some(item) = self.reasoning_items.get_mut(id)
                    && item.summary_parts.get(&(index as usize)) == Some(&SummaryStatus::Active)
                {
                    item.summary_parts
                        .insert(index as usize, SummaryStatus::CanConclude);
                }
                Ok(Vec::new())
            }
            "response.output_item.added" => self.on_output_item_added(event, raw_str),
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                let Some(id) = event.get("item_id").and_then(Value::as_str) else {
                    return Err(AiError::invalid_output(
                        self.adapter_id,
                        format!("{event_type} is missing item_id"),
                        Some(raw_str.to_owned()),
                    ));
                };
                Ok(self.on_function_call_args(event_type, id, event))
            }
            "response.output_item.done" => {
                if let Some(item) = event.get("item").and_then(Value::as_object) {
                    self.on_output_item_done(item)
                } else {
                    Ok(Vec::new())
                }
            }
            "response.completed" | "response.incomplete" => {
                self.on_response_finish(event_type, event)
            }
            "response.failed" | "error" => Err(provider_failure(
                event,
                if event_type == "response.failed" {
                    format!("{} response failed", self.adapter_name)
                } else {
                    format!("{} stream error", self.adapter_name)
                },
                raw_str,
            )),
            _ => Ok(Vec::new()),
        }
    }

    fn on_output_text_delta(&mut self, id: &str, delta: Option<&str>) -> Vec<StreamEvent> {
        let Some(delta) = delta.filter(|s| !s.is_empty()) else {
            return Vec::new();
        };
        let Some(active) = &self.message else {
            return Vec::new();
        };
        if active.id != id {
            return Vec::new();
        }
        let mut events = Vec::new();
        if self.open_text.insert(id.to_owned()) {
            let meta = self.text_meta(id, active.phase);
            events.push(StreamEvent::TextStart(TextStartEvent {
                id: id.to_owned(),
                native: Some(meta),
            }));
        }
        events.push(StreamEvent::TextDelta(TextDeltaEvent {
            id: id.to_owned(),
            text: delta.to_owned(),
            native: None,
        }));
        events
    }

    fn on_output_text_done(&mut self, id: &str, text: Option<&str>) -> Vec<StreamEvent> {
        if self.message.as_ref().is_some_and(|m| m.id == id) {
            if self.open_text.contains(id) || text.is_none() {
                return Vec::new();
            }
            return self.on_output_text_delta(id, text);
        }
        if self.open_text.remove(id) {
            return vec![StreamEvent::TextEnd(TextEndEvent {
                id: id.to_owned(),
                text: None,
                native: None,
            })];
        }
        Vec::new()
    }

    fn start_reasoning_summary_part(&mut self, item_id: &str, index: usize) -> Vec<StreamEvent> {
        if index == 0 {
            return Vec::new();
        }
        let Some(item) = self.reasoning_items.get(item_id) else {
            return Vec::new();
        };
        if item.summary_parts.contains_key(&index) {
            return Vec::new();
        }
        let to_close: Vec<usize> = item
            .summary_parts
            .iter()
            .filter_map(|(&idx, &st)| (st != SummaryStatus::Concluded).then_some(idx))
            .collect();
        let encrypted = item.encrypted_content.clone();
        let mut events = Vec::new();
        for prev in &to_close {
            let slot_id = format!("{item_id}:{prev}");
            if self.open_reasoning.remove(&slot_id) {
                let mut m = Map::new();
                m.insert("itemId".into(), Value::String(item_id.to_owned()));
                events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                    id: slot_id,
                    text: None,
                    native: Some(self.native_meta(m)),
                }));
            }
        }
        let new_slot = format!("{item_id}:{index}");
        self.open_reasoning.insert(new_slot.clone());
        let meta = self.reasoning_meta(item_id, encrypted.as_ref());
        events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
            id: new_slot,
            native: Some(meta),
        }));
        if let Some(item) = self.reasoning_items.get_mut(item_id) {
            for prev in to_close {
                item.summary_parts.insert(prev, SummaryStatus::Concluded);
            }
            item.summary_parts.insert(index, SummaryStatus::Active);
        }
        events
    }

    fn on_reasoning_delta(
        &mut self,
        item_id: &str,
        index: usize,
        delta: Option<&str>,
    ) -> Vec<StreamEvent> {
        let Some(delta) = delta.filter(|s| !s.is_empty()) else {
            return Vec::new();
        };
        let Some(item) = self.reasoning_items.get(item_id) else {
            return Vec::new();
        };
        if item.summary_parts.get(&index) == Some(&SummaryStatus::Concluded) {
            return Vec::new();
        }
        let mut events = self.start_reasoning_summary_part(item_id, index);
        let slot_id = format!("{item_id}:{index}");
        if self.open_reasoning.insert(slot_id.clone()) {
            let encrypted = self
                .reasoning_items
                .get(item_id)
                .and_then(|r| r.encrypted_content.clone());
            events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                id: slot_id.clone(),
                native: Some(self.reasoning_meta(item_id, encrypted.as_ref())),
            }));
        }
        events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
            id: slot_id,
            text: delta.to_owned(),
            native: None,
        }));
        if let Some(item) = self.reasoning_items.get_mut(item_id) {
            item.delta_indexes.insert(index);
        }
        events
    }

    fn on_output_item_added(
        &mut self,
        event: &Map<String, Value>,
        raw_str: &str,
    ) -> Result<Vec<StreamEvent>> {
        let Some(item) = event.get("item").and_then(Value::as_object) else {
            return Ok(Vec::new());
        };
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if let Some(output_index) = event.get("output_index").and_then(Value::as_u64) {
            self.output_items.insert(output_index as usize, id.clone());
        }
        let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "message" => {
                let phase = MessagePhase::parse(item.get("phase"));
                let mut events = Vec::new();
                let to_close: Vec<String> = self
                    .open_text
                    .iter()
                    .filter(|open_id| *open_id != &id)
                    .cloned()
                    .collect();
                for prev_id in to_close {
                    self.open_text.remove(&prev_id);
                    let open_phase = self
                        .message
                        .as_ref()
                        .filter(|m| m.id == prev_id)
                        .and_then(|m| m.phase);
                    events.push(StreamEvent::TextEnd(TextEndEvent {
                        id: prev_id.clone(),
                        text: None,
                        native: Some(self.text_meta(&prev_id, open_phase)),
                    }));
                }
                let next_phase = phase.or_else(|| {
                    self.message
                        .as_ref()
                        .filter(|m| m.id == id)
                        .and_then(|m| m.phase)
                });
                self.message = Some(ActiveMessage {
                    id,
                    phase: next_phase,
                });
                Ok(events)
            }
            "reasoning" => {
                if self.reasoning_items.contains_key(&id) {
                    return Ok(Vec::new());
                }
                if !self.open_reasoning.is_empty() {
                    return Err(AiError::invalid_output(
                        self.adapter_id,
                        "response.output_item.added started reasoning before the previous item ended",
                        Some(raw_str.to_owned()),
                    ));
                }
                let encrypted = item.get("encrypted_content").cloned();
                let slot_id = format!("{id}:0");
                let meta = self.reasoning_meta(&id, encrypted.as_ref());
                self.open_reasoning.insert(slot_id.clone());
                let mut summary_parts = BTreeMap::new();
                summary_parts.insert(0, SummaryStatus::Active);
                self.reasoning_items.insert(
                    id,
                    ReasoningItemState {
                        encrypted_content: encrypted,
                        summary_parts,
                        delta_indexes: HashSet::new(),
                    },
                );
                Ok(vec![StreamEvent::ReasoningStart(ReasoningStartEvent {
                    id: slot_id,
                    native: Some(meta),
                })])
            }
            "function_call" => {
                let Some(call_id) = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(Vec::new());
                };
                if self.tools.contains_key(&id) {
                    return Ok(Vec::new());
                }
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let namespace = item
                    .get("namespace")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let arguments = item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let mut inner = Map::new();
                inner.insert("itemId".into(), Value::String(id.clone()));
                let native = Some(self.native_meta(inner));
                self.tools.insert(
                    id,
                    ActiveTool {
                        call_id: call_id.to_owned(),
                        name: name.clone(),
                        namespace: namespace.clone(),
                        arguments,
                        native: native.clone(),
                    },
                );
                Ok(vec![StreamEvent::ToolInputStart(ToolInputStartEvent {
                    id: call_id.to_owned(),
                    name,
                    namespace,
                    provider_executed: None,
                    native,
                })])
            }
            _ => Ok(Vec::new()),
        }
    }

    fn on_function_call_args(
        &mut self,
        event_type: &str,
        item_id: &str,
        event: &Map<String, Value>,
    ) -> Vec<StreamEvent> {
        let Some(tool) = self.tools.get_mut(item_id) else {
            return Vec::new();
        };
        if event_type == "response.function_call_arguments.done" {
            let Some(final_args) = event.get("arguments").and_then(Value::as_str) else {
                return Vec::new();
            };
            if let Some(suffix) = final_args.strip_prefix(&tool.arguments) {
                if suffix.is_empty() {
                    return Vec::new();
                }
                tool.arguments.push_str(suffix);
                return vec![StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                    id: tool.call_id.clone(),
                    name: tool.name.clone(),
                    namespace: tool.namespace.clone(),
                    text: suffix.to_owned(),
                    input: None,
                })];
            }
            tool.arguments = final_args.to_owned();
            return Vec::new();
        }
        let Some(delta) = event
            .get("delta")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Vec::new();
        };
        tool.arguments.push_str(delta);
        vec![StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
            id: tool.call_id.clone(),
            name: tool.name.clone(),
            namespace: tool.namespace.clone(),
            text: delta.to_owned(),
            input: None,
        })]
    }

    pub(crate) fn on_output_item_done(
        &mut self,
        item: &Map<String, Value>,
    ) -> Result<Vec<StreamEvent>> {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "message" => {
                let active = self.message.as_ref().is_some_and(|m| m.id == id);
                let phase = MessagePhase::parse(item.get("phase")).or_else(|| {
                    active
                        .then(|| self.message.as_ref().and_then(|m| m.phase))
                        .flatten()
                });
                let mut combined = String::new();
                let mut has_parts = false;
                if let Some(parts) = item.get("content").and_then(Value::as_array) {
                    for p in parts {
                        let Some(po) = p.as_object() else { continue };
                        match po.get("type").and_then(Value::as_str) {
                            Some("output_text") => {
                                if let Some(t) = po.get("text").and_then(Value::as_str) {
                                    combined.push_str(t);
                                    has_parts = true;
                                }
                            }
                            Some("refusal") => {
                                if let Some(r) = po.get("refusal").and_then(Value::as_str) {
                                    if !r.is_empty() {
                                        self.refused = true;
                                    }
                                    combined.push_str(r);
                                    has_parts = true;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let final_text = has_parts.then_some(combined);
                let meta = self.text_meta(&id, phase);
                let mut events = Vec::new();
                if final_text.as_deref().is_some_and(|s| !s.is_empty())
                    && self.open_text.insert(id.clone())
                {
                    events.push(StreamEvent::TextStart(TextStartEvent {
                        id: id.clone(),
                        native: Some(meta.clone()),
                    }));
                }
                if self.open_text.remove(&id) || final_text.is_some() {
                    events.push(StreamEvent::TextEnd(TextEndEvent {
                        id: id.clone(),
                        text: final_text,
                        native: Some(meta),
                    }));
                }
                if active {
                    self.message = None;
                }
                Ok(events)
            }
            "function_call" => {
                let Some(call_id) = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(Vec::new());
                };
                let Some(name) = item
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(Vec::new());
                };
                let namespace = item
                    .get("namespace")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let mut inner = Map::new();
                inner.insert("itemId".into(), Value::String(id.clone()));
                let meta = Some(self.native_meta(inner));
                let mut events = Vec::new();
                let raw_args = if let Some(tool) = self.tools.remove(&id) {
                    item.get("arguments")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or(tool.arguments)
                } else {
                    events.push(StreamEvent::ToolInputStart(ToolInputStartEvent {
                        id: call_id.to_owned(),
                        name: name.to_owned(),
                        namespace: namespace.clone(),
                        provider_executed: None,
                        native: meta.clone(),
                    }));
                    item.get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned()
                };
                events.push(StreamEvent::ToolInputEnd(ToolInputEndEvent {
                    id: call_id.to_owned(),
                    name: name.to_owned(),
                    namespace: namespace.clone(),
                    native: meta.clone(),
                }));
                let call_ev = tool_call_from_json_text(
                    call_id.to_owned(),
                    name.to_owned(),
                    namespace,
                    raw_args,
                    None,
                    meta,
                );
                if matches!(
                    call_ev,
                    StreamEvent::ToolCall(_) | StreamEvent::ToolInputError(_)
                ) {
                    self.has_function_call = true;
                }
                events.push(call_ev);
                Ok(events)
            }
            "reasoning" => {
                let meta = self.reasoning_meta(&id, item.get("encrypted_content"));
                let summary_texts: Vec<Option<String>> = item
                    .get("summary")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|p| {
                                let po = p.as_object()?;
                                (po.get("type").and_then(Value::as_str) == Some("summary_text"))
                                    .then(|| {
                                        po.get("text").and_then(Value::as_str).map(str::to_owned)
                                    })
                                    .flatten()
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let content_texts: Vec<String> = item
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|p| {
                                let po = p.as_object()?;
                                (po.get("type").and_then(Value::as_str) == Some("reasoning_text"))
                                    .then(|| {
                                        po.get("text").and_then(Value::as_str).map(str::to_owned)
                                    })
                                    .flatten()
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let joined_summary = join_opt_strings(&summary_texts);
                let joined_content = if content_texts.iter().any(|s| !s.is_empty()) {
                    Some(content_texts.join("\n\n"))
                } else {
                    None
                };
                let item_text = joined_summary.or(joined_content);

                let mut events = Vec::new();
                if let Some(ritem) = self.reasoning_items.remove(&id) {
                    let count = ritem.summary_parts.len();
                    for (idx, status) in ritem.summary_parts {
                        if status == SummaryStatus::Concluded {
                            continue;
                        }
                        let slot_id = format!("{id}:{idx}");
                        self.open_reasoning.remove(&slot_id);
                        let final_text = if count == 1 {
                            item_text.clone()
                        } else {
                            summary_texts.get(idx).cloned().flatten()
                        }
                        .filter(|s| !s.is_empty());
                        events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                            id: slot_id,
                            text: final_text,
                            native: Some(meta.clone()),
                        }));
                    }
                    return Ok(events);
                }
                events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                    id: id.clone(),
                    native: Some(meta.clone()),
                }));
                events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                    id,
                    text: item_text,
                    native: Some(meta),
                }));
                Ok(events)
            }
            _ => Ok(Vec::new()),
        }
    }

    fn on_response_finish(
        &mut self,
        event_type: &str,
        event: &Map<String, Value>,
    ) -> Result<Vec<StreamEvent>> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;
        let mut events = Vec::new();
        let response_obj = event.get("response").and_then(Value::as_object);

        if event_type == "response.completed"
            && let Some(output) = response_obj
                .and_then(|r| r.get("output"))
                .and_then(Value::as_array)
        {
            for (idx, raw_item) in output.iter().enumerate() {
                let Some(item_obj) = raw_item.as_object() else {
                    continue;
                };
                let ty = item_obj.get("type").and_then(Value::as_str).unwrap_or("");
                if ty != "function_call" {
                    continue;
                }
                let mut synth = Map::new();
                synth.insert("output_index".into(), Value::Number((idx as u64).into()));
                synth.insert("item".into(), Value::Object(item_obj.clone()));
                let normalized = self.normalize(synth);
                if let Some(norm_item) = normalized.get("item").and_then(Value::as_object)
                    && let Some(item_id) = norm_item.get("id").and_then(Value::as_str)
                    && self.tools.contains_key(item_id)
                {
                    events.extend(self.on_output_item_done(norm_item)?);
                }
            }
            let remaining: Vec<(String, ActiveTool)> = self.tools.drain().collect();
            for (_, tool) in remaining {
                events.push(StreamEvent::ToolInputEnd(ToolInputEndEvent {
                    id: tool.call_id.clone(),
                    name: tool.name.clone(),
                    namespace: tool.namespace.clone(),
                    native: tool.native.clone(),
                }));
                let call_ev = tool_call_from_json_text(
                    tool.call_id,
                    tool.name,
                    tool.namespace,
                    tool.arguments,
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
        }

        // Close any still-open text/reasoning slots before Finish
        for id in self.open_text.drain().collect::<Vec<_>>() {
            events.push(StreamEvent::TextEnd(TextEndEvent {
                id,
                text: None,
                native: None,
            }));
        }
        for id in self.open_reasoning.drain().collect::<Vec<_>>() {
            events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                id,
                text: None,
                native: None,
            }));
        }

        let incomplete_reason = response_obj
            .and_then(|r| r.get("incomplete_details"))
            .and_then(Value::as_object)
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str);

        let reason = if self.refused {
            FinishReason::ContentFilter
        } else {
            match incomplete_reason {
                None => {
                    if self.has_function_call {
                        FinishReason::ToolCalls
                    } else if event_type == "response.incomplete" {
                        FinishReason::Unknown
                    } else {
                        FinishReason::Stop
                    }
                }
                Some("max_output_tokens") => FinishReason::Length,
                Some("content_filter") => FinishReason::ContentFilter,
                Some(_) => {
                    if self.has_function_call {
                        FinishReason::ToolCalls
                    } else {
                        FinishReason::Unknown
                    }
                }
            }
        };
        let mut finish = FinishDetails::new(reason);
        if let Some(raw) = incomplete_reason {
            finish = finish.with_raw(raw);
        }

        let usage = response_obj
            .and_then(|r| r.get("usage"))
            .and_then(|u| map_usage(u, &self.metadata_key));

        let finish_native = response_obj.and_then(|r| {
            let resp_id = r.get("id").and_then(Value::as_str);
            let tier = r.get("service_tier").and_then(Value::as_str);
            if resp_id.is_none() && tier.is_none() {
                return None;
            }
            let mut m = Map::new();
            if let Some(id) = resp_id {
                m.insert("responseId".into(), Value::String(id.to_owned()));
            }
            if let Some(t) = tier {
                m.insert("serviceTier".into(), Value::String(t.to_owned()));
            }
            Some(self.native_meta(m))
        });

        events.push(StreamEvent::Finish(FinishEvent {
            finish,
            usage,
            message: None,
            native: finish_native,
        }));
        Ok(events)
    }
}

fn join_opt_strings(parts: &[Option<String>]) -> Option<String> {
    if !parts
        .iter()
        .any(|p| p.as_deref().is_some_and(|s| !s.is_empty()))
    {
        return None;
    }
    let collected: Vec<&str> = parts.iter().filter_map(|p| p.as_deref()).collect();
    Some(collected.join("\n\n"))
}

fn map_usage(value: &Value, metadata_key: &str) -> Option<Usage> {
    let obj = value.as_object()?;
    let input = obj.get("input_tokens").and_then(Value::as_u64);
    let output = obj.get("output_tokens").and_then(Value::as_u64);
    let cached = obj
        .get("input_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64);
    let cache_write = obj
        .get("input_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(Value::as_u64);
    let reasoning = obj
        .get("output_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64);
    let non_cached = subtract_tokens(input, sum_tokens(cached, cache_write));
    let total = obj
        .get("total_tokens")
        .and_then(Value::as_u64)
        .or_else(|| sum_tokens(input, output));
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
        ..Usage::default()
    })
}

fn provider_failure(event: &Map<String, Value>, fallback: String, raw_str: &str) -> AiError {
    let raw_err = event.get("error").or_else(|| {
        event
            .get("response")
            .and_then(Value::as_object)
            .and_then(|r| r.get("error"))
    });
    let nested_msg = match raw_err {
        Some(Value::String(s)) => Some(s.as_str()),
        Some(Value::Object(o)) => o.get("message").and_then(Value::as_str),
        _ => None,
    };
    let nested_code = raw_err
        .and_then(Value::as_object)
        .and_then(|o| o.get("code"))
        .and_then(Value::as_str);
    let message_opt = event.get("message").and_then(Value::as_str).or(nested_msg);
    let code_opt = event.get("code").and_then(Value::as_str).or(nested_code);
    let summary = match (code_opt, message_opt) {
        (Some(c), Some(m)) => Some(format!("{c}: {m}")),
        (None, Some(m)) => Some(m.to_owned()),
        (Some(c), None) => Some(c.to_owned()),
        (None, None) => None,
    };
    let status = event
        .get("status")
        .or_else(|| event.get("status_code"))
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok());

    let message = summary.clone().unwrap_or_else(|| {
        if raw_str == "{}" {
            fallback
        } else {
            raw_str.to_owned()
        }
    });

    if event.get("type").and_then(Value::as_str) == Some("error")
        && event.get("error").is_none()
        && event.get("response").is_none()
        && summary.is_none()
        && status.is_none()
    {
        return AiError::new(AiErrorReason::Provider {
            message,
            body: Some(raw_str.to_owned()),
            http: None,
            code: reported_code(Some(raw_str), None),
            problem: ProviderProblem::Internal,
            retry_after_ms: None,
        });
    }

    AiError::new(classify_provider_failure(ProviderFailureInput {
        message,
        status,
        raw_body: Some(raw_str.to_owned()),
        data: Some(Value::Object(event.clone())),
        http: None,
        retry_after_ms: None,
        rate_limit: None,
    }))
}

pub(crate) fn decode_stream_with_adapter(
    request: &Request,
    response: ExecutedResponse,
    adapter: Arc<dyn ResponsesAdapter>,
) -> EventStream {
    let include_raw = request.include_raw;
    let state = ParserState::new(
        adapter.id(),
        adapter.name(),
        request.model.metadata_key().to_owned(),
    );
    let sse = SseStream::new(
        response.body,
        SseOptions {
            include_done: false,
            allowed_events: None,
        },
    );

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum StreamPhase {
        Reading,
        Done,
    }

    let stream = futures_util::stream::unfold(
        (
            sse,
            state,
            adapter,
            VecDeque::<StreamEvent>::new(),
            StreamPhase::Reading,
            include_raw,
        ),
        |(mut sse, mut state, adapter, mut pending, mut phase, include_raw)| async move {
            loop {
                if let Some(ev) = pending.pop_front() {
                    return Some((Ok(ev), (sse, state, adapter, pending, phase, include_raw)));
                }
                if phase == StreamPhase::Done {
                    return None;
                }
                match sse.next().await {
                    Some(Ok(frame)) => {
                        let raw_json: Value = match serde_json::from_str(&frame.data) {
                            Ok(v) => v,
                            Err(err) => {
                                phase = StreamPhase::Done;
                                return Some((
                                    Err(AiError::invalid_output(
                                        state.adapter_id,
                                        format!("Invalid JSON in Open Responses SSE chunk: {err}"),
                                        Some(frame.data),
                                    )),
                                    (sse, state, adapter, pending, phase, include_raw),
                                ));
                            }
                        };
                        if include_raw {
                            pending.push_back(StreamEvent::Raw(RawEvent {
                                data: raw_json.clone(),
                            }));
                        }
                        let Value::Object(obj) = raw_json else {
                            phase = StreamPhase::Done;
                            return Some((
                                Err(AiError::invalid_output(
                                    state.adapter_id,
                                    "Expected JSON object in Open Responses SSE chunk",
                                    Some(frame.data),
                                )),
                                (sse, state, adapter, pending, phase, include_raw),
                            ));
                        };
                        let mut normalized = state.normalize(obj);
                        let step_res = match adapter.intercept_event(&mut state, &mut normalized) {
                            Ok(Some(events)) => Ok(events),
                            Ok(None) => {
                                state
                                    .step_default(&normalized, &frame.data)
                                    .and_then(|evs| {
                                        adapter.post_process_events(&state, &normalized, evs)
                                    })
                            }
                            Err(err) => Err(err),
                        };
                        match step_res {
                            Ok(events) => pending.extend(events),
                            Err(err) => {
                                phase = StreamPhase::Done;
                                return Some((
                                    Err(err),
                                    (sse, state, adapter, pending, phase, include_raw),
                                ));
                            }
                        }
                    }
                    Some(Err(err)) => {
                        phase = StreamPhase::Done;
                        return Some((
                            Err(err),
                            (sse, state, adapter, pending, phase, include_raw),
                        ));
                    }
                    None => {
                        phase = StreamPhase::Done;
                    }
                }
            }
        },
    );

    EventStream::new(stream)
}
