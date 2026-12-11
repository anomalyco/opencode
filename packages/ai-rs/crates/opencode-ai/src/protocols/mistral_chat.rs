//! Mistral Chat Completions wire protocol (`POST /chat/completions`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/mistral-chat.ts` and
//! `packages/ai/src/protocols/utils/mistral-tool-id.ts`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::classify::{ProviderFailureInput, classify_provider_failure, reported_code};
use crate::error::{AiError, AiErrorReason, ProviderProblem, Result};
use crate::protocols::shared::{
    flatten_tools, json_number_f64, sends_prompt_cache_key, subtract_tokens, sum_tokens,
    tool_call_from_json_text, tool_result_text, wrapped_system_update,
};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::media::MediaAsset;
use crate::schema::messages::{
    AssistantContentPart, AssistantMessage, MediaPart, Message, ToolCallPart, ToolMessage,
    UserContentPart, UserMessage,
};
use crate::schema::options::NativeMetadata;
use crate::schema::request::Request;
use crate::schema::tools::{ToolChoice, ToolResultContentPart, ToolResultValue};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

const ADAPTER: &str = "mistral-chat";
pub const DEFAULT_BASE_URL: &str = "https://api.mistral.ai/v1";
pub const PATH: &str = "/chat/completions";

pub const NATIVE_KEYS: &[&str] = &[
    "safePrompt",
    "documentImageLimit",
    "documentPageLimit",
    "parallelToolCalls",
    "reasoningEffort",
    "promptMode",
    "promptCacheKey",
];

/// Mistral Chat Completions protocol implementation.
pub struct MistralChatProtocol;

/// Construct the canonical `mistral-chat` [`Api`] handle.
pub fn api() -> Api {
    Api::language("mistral-chat", Arc::new(MistralChatProtocol))
}

impl LanguageProtocol for MistralChatProtocol {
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
        let options = parse_options(&request.native)?;
        if options.reasoning_effort.is_some() && options.prompt_mode.is_some() {
            return Err(AiError::invalid_request(
                "Mistral Chat reasoningEffort and promptMode provider options are mutually exclusive",
            ));
        }

        let definitions = flatten_tools(&request.tools);
        let messages = lower_messages(request)?;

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
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.input_schema,
                            "strict": false,
                        }
                    })
                })
                .collect();
            body.insert("tools".into(), Value::Array(lowered));
        }
        if let Some(choice) = &request.tool_choice {
            let wire = match choice {
                ToolChoice::Auto { .. } => Value::String("auto".into()),
                ToolChoice::None => Value::String("none".into()),
                ToolChoice::Required { .. } => Value::String("any".into()),
                ToolChoice::Tool { name, .. } => {
                    json!({ "type": "function", "function": { "name": name } })
                }
            };
            body.insert("tool_choice".into(), wire);
        }

        body.insert("stream".into(), Value::Bool(true));

        if let Some(max_tokens) = request.max_tokens {
            body.insert("max_tokens".into(), Value::Number(max_tokens.into()));
        }
        if let Some(seed) = request.seed {
            body.insert("random_seed".into(), Value::Number(seed.into()));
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
        if let Some(stop) = &request.stop {
            body.insert(
                "stop".into(),
                Value::Array(stop.iter().cloned().map(Value::String).collect()),
            );
        }
        if sends_prompt_cache_key(request)
            && let Some(key) = options
                .prompt_cache_key
                .as_deref()
                .or(request.affinity.as_deref())
        {
            body.insert("prompt_cache_key".into(), Value::String(key.to_owned()));
        }
        if let Some(sp) = options.safe_prompt {
            body.insert("safe_prompt".into(), Value::Bool(sp));
        }
        if let Some(v) = options.document_image_limit {
            body.insert("document_image_limit".into(), Value::Number(v.into()));
        }
        if let Some(v) = options.document_page_limit {
            body.insert("document_page_limit".into(), Value::Number(v.into()));
        }
        let parallel = options.parallel_tool_calls.or_else(|| {
            request
                .tool_choice
                .as_ref()
                .and_then(|c| (c.disable_parallel_tool_use() == Some(true)).then_some(false))
        });
        if let Some(p) = parallel {
            body.insert("parallel_tool_calls".into(), Value::Bool(p));
        }
        if let Some(effort) = options.reasoning_effort {
            body.insert("reasoning_effort".into(), Value::String(effort));
        }
        if let Some(mode) = options.prompt_mode {
            body.insert("prompt_mode".into(), Value::String(mode));
        }

        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        let include_raw = request.include_raw;
        let state = MistralParserState::default();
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
                                            format!(
                                                "Invalid JSON in Mistral Chat SSE chunk: {err}"
                                            ),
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

// =============================================================================
// Mistral Tool Call ID Normalization (exact port of utils/mistral-tool-id.ts)
// =============================================================================

pub fn is_valid_mistral_tool_id(id: &str) -> bool {
    id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn write_base36_padded_7(mut value: u32, dst: &mut [u8; 7]) {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    *dst = [b'0'; 7];
    let mut pos = 7;
    while value > 0 && pos > 0 {
        pos -= 1;
        dst[pos] = DIGITS[(value % 36) as usize];
        value /= 36;
    }
}

pub fn hash_mistral_tool_id(value: &str) -> String {
    let hash_with = |seed: u32| -> u32 {
        let mut result = seed;
        let mut utf16 = [0u16; 2];
        for ch in value.chars() {
            let code = ch.encode_utf16(&mut utf16)[0] as u32;
            result = (result ^ code).wrapping_mul(16_777_619);
        }
        result
    };
    let mut first = [b'0'; 7];
    let mut second = [b'0'; 7];
    write_base36_padded_7(hash_with(2_166_136_261), &mut first);
    write_base36_padded_7(hash_with(2_246_822_519), &mut second);
    let mut out = String::with_capacity(9);
    for &b in first[5..].iter().chain(second.iter()) {
        out.push(b as char);
    }
    out
}

struct MistralIdNormalizer {
    used: HashSet<String>,
    mapped: HashMap<String, String>,
}

impl MistralIdNormalizer {
    fn from_request(request: &Request) -> Self {
        let mut used = HashSet::new();
        for msg in &request.messages {
            match msg {
                Message::Assistant(a) => {
                    for part in &a.content {
                        if let AssistantContentPart::ToolCall(c) = part
                            && is_valid_mistral_tool_id(&c.id)
                        {
                            used.insert(c.id.clone());
                        }
                    }
                }
                Message::Tool(t) => {
                    for part in &t.content {
                        if is_valid_mistral_tool_id(&part.id) {
                            used.insert(part.id.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        Self {
            used,
            mapped: HashMap::new(),
        }
    }

    fn normalize(&mut self, id: &str) -> String {
        if is_valid_mistral_tool_id(id) {
            return id.to_owned();
        }
        if let Some(prev) = self.mapped.get(id) {
            return prev.clone();
        }
        let mut attempt = 0u64;
        let mut candidate = hash_mistral_tool_id(id);
        while self.used.contains(&candidate) {
            attempt += 1;
            candidate = hash_mistral_tool_id(&format!("{id}:{attempt}"));
        }
        self.used.insert(candidate.clone());
        self.mapped.insert(id.to_owned(), candidate.clone());
        candidate
    }
}

// =============================================================================
// Options & Request Lowering
// =============================================================================

#[derive(Default)]
struct MistralOptions {
    safe_prompt: Option<bool>,
    document_image_limit: Option<u64>,
    document_page_limit: Option<u64>,
    parallel_tool_calls: Option<bool>,
    reasoning_effort: Option<String>,
    prompt_mode: Option<String>,
    prompt_cache_key: Option<String>,
}

fn parse_options(native: &Map<String, Value>) -> Result<MistralOptions> {
    let mut opts = MistralOptions::default();
    if let Some(v) = native.get("safePrompt") {
        opts.safe_prompt =
            Some(v.as_bool().ok_or_else(|| {
                AiError::invalid_request("Mistral `safePrompt` must be a boolean")
            })?);
    }
    if let Some(v) = native.get("documentImageLimit") {
        opts.document_image_limit = Some(v.as_u64().ok_or_else(|| {
            AiError::invalid_request("Mistral `documentImageLimit` must be a non-negative integer")
        })?);
    }
    if let Some(v) = native.get("documentPageLimit") {
        opts.document_page_limit = Some(v.as_u64().ok_or_else(|| {
            AiError::invalid_request("Mistral `documentPageLimit` must be a non-negative integer")
        })?);
    }
    if let Some(v) = native.get("parallelToolCalls") {
        opts.parallel_tool_calls = Some(v.as_bool().ok_or_else(|| {
            AiError::invalid_request("Mistral `parallelToolCalls` must be a boolean")
        })?);
    }
    if let Some(v) = native.get("reasoningEffort") {
        opts.reasoning_effort = Some(
            v.as_str()
                .ok_or_else(|| {
                    AiError::invalid_request("Mistral `reasoningEffort` must be a string")
                })?
                .to_owned(),
        );
    }
    if let Some(v) = native.get("promptMode") {
        let s = v.as_str().filter(|s| *s == "reasoning").ok_or_else(|| {
            AiError::invalid_request("Mistral `promptMode` must be \"reasoning\"")
        })?;
        opts.prompt_mode = Some(s.to_owned());
    }
    if let Some(v) = native.get("promptCacheKey") {
        opts.prompt_cache_key = Some(
            v.as_str()
                .ok_or_else(|| {
                    AiError::invalid_request("Mistral `promptCacheKey` must be a string")
                })?
                .to_owned(),
        );
    }
    Ok(opts)
}

fn is_mistral_thinking_content(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    obj.get("type").and_then(Value::as_str) == Some("thinking")
        && obj
            .get("thinking")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().all(Value::is_object))
}

fn lower_media(part: &MediaPart) -> Result<Value> {
    let mime = part.media.media_type.to_ascii_lowercase();
    let url = part.media.wire_url().ok_or_else(|| {
        AiError::invalid_request("Mistral Chat requires inline media (bytes or base64) or a URL")
    })?;
    if mime.starts_with("image/") {
        return Ok(json!({ "type": "image_url", "image_url": url }));
    }
    if mime == "application/pdf" {
        return Ok(json!({ "type": "document_url", "document_url": url }));
    }
    Err(AiError::invalid_request(format!(
        "Mistral Chat does not support media type {}",
        part.media.media_type
    )))
}

fn lower_user(user: &UserMessage) -> Result<Value> {
    let mut content = Vec::with_capacity(user.content.len());
    let mut all_text = true;
    let mut text_buf = String::new();
    for part in &user.content {
        match part {
            UserContentPart::Text(t) => {
                text_buf.push_str(&t.text);
                content.push(json!({ "type": "text", "text": t.text }));
            }
            UserContentPart::Media(m) => {
                all_text = false;
                content.push(lower_media(m)?);
            }
        }
    }
    if all_text {
        Ok(json!({ "role": "user", "content": text_buf }))
    } else {
        Ok(json!({ "role": "user", "content": content }))
    }
}

fn lower_assistant(
    assistant: &AssistantMessage,
    norm: &mut MistralIdNormalizer,
) -> Result<Option<Value>> {
    let has_tool_calls = assistant
        .content
        .iter()
        .any(|p| matches!(p, AssistantContentPart::ToolCall(_)));
    let has_native_thinking = assistant.content.iter().any(|p| {
        matches!(p, AssistantContentPart::Reasoning(r) if r
            .native
            .as_ref()
            .and_then(|m| m.get("mistral"))
            .and_then(|m| m.get("thinking"))
            .is_some_and(is_mistral_thinking_content))
    });
    let text_joined: String = assistant
        .content
        .iter()
        .filter_map(|p| match p {
            AssistantContentPart::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect();
    if !has_tool_calls && !has_native_thinking && text_joined.trim().is_empty() {
        return Ok(None);
    }

    let mut structured_content = Vec::new();
    let mut plain_text = String::new();
    let mut tool_calls = Vec::new();
    for part in &assistant.content {
        match part {
            AssistantContentPart::Text(t) => {
                if has_native_thinking {
                    structured_content.push(json!({ "type": "text", "text": t.text }));
                } else {
                    plain_text.push_str(&t.text);
                }
            }
            AssistantContentPart::Reasoning(r) => {
                if has_native_thinking
                    && let Some(th) = r
                        .native
                        .as_ref()
                        .and_then(|m| m.get("mistral"))
                        .and_then(|m| m.get("thinking"))
                        .filter(|v| is_mistral_thinking_content(v))
                {
                    structured_content.push(th.clone());
                }
            }
            AssistantContentPart::ToolCall(call) => {
                tool_calls.push(lower_tool_call(call, norm));
            }
            _ => {
                return Err(AiError::invalid_request(
                    "Mistral Chat assistant messages only support text, reasoning, and tool-call content for now",
                ));
            }
        }
    }

    let mut obj = Map::new();
    obj.insert("role".into(), Value::String("assistant".into()));
    if has_native_thinking {
        obj.insert("content".into(), Value::Array(structured_content));
    } else {
        obj.insert("content".into(), Value::String(plain_text));
    }
    if !tool_calls.is_empty() {
        obj.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    Ok(Some(Value::Object(obj)))
}

fn lower_tool_call(call: &ToolCallPart, norm: &mut MistralIdNormalizer) -> Value {
    let args = serde_json::to_string(&call.input).unwrap_or_else(|_| "{}".into());
    json!({
        "id": norm.normalize(&call.id),
        "type": "function",
        "function": { "name": call.name, "arguments": args }
    })
}

fn lower_tool_results(
    tool_msg: &ToolMessage,
    norm: &mut MistralIdNormalizer,
) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(tool_msg.content.len());
    for part in &tool_msg.content {
        let id = norm.normalize(&part.id);
        match &part.result {
            ToolResultValue::Json { .. }
            | ToolResultValue::Text { .. }
            | ToolResultValue::Error { .. } => {
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": id,
                    "name": part.name,
                    "content": tool_result_text(part),
                }));
            }
            ToolResultValue::Content { value } => {
                let mut content = Vec::with_capacity(value.len());
                let mut all_text = true;
                let mut text_buf = String::new();
                for item in value {
                    match item {
                        ToolResultContentPart::Text { text } => {
                            text_buf.push_str(text);
                            content.push(json!({ "type": "text", "text": text }));
                        }
                        ToolResultContentPart::File {
                            uri,
                            data,
                            mime,
                            filename,
                        } => {
                            all_text = false;
                            if let Some(asset) =
                                MediaAsset::from_tool_file(uri.as_deref(), data.as_deref(), mime)
                            {
                                let mut mp = MediaPart::new(asset);
                                mp.filename = filename.clone();
                                content.push(lower_media(&mp)?);
                            }
                        }
                    }
                }
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": id,
                    "name": part.name,
                    "content": if all_text { Value::String(text_buf) } else { Value::Array(content) },
                }));
            }
        }
    }
    Ok(out)
}

fn lower_messages(request: &Request) -> Result<Vec<Value>> {
    let mut norm = MistralIdNormalizer::from_request(request);
    let mut messages = Vec::new();
    if !request.system.is_empty() {
        let content = if request.system.len() == 1 {
            Value::String(request.system[0].text.clone())
        } else {
            Value::Array(
                request
                    .system
                    .iter()
                    .map(|p| json!({ "type": "text", "text": p.text }))
                    .collect(),
            )
        };
        messages.push(json!({ "role": "system", "content": content }));
    }

    for msg in &request.messages {
        match msg {
            Message::System(sys) => {
                let wrapped = wrapped_system_update(sys);
                messages.push(json!({ "role": "user", "content": wrapped.text }));
            }
            Message::User(user) => {
                messages.push(lower_user(user)?);
            }
            Message::Assistant(assistant) => {
                if let Some(v) = lower_assistant(assistant, &mut norm)? {
                    messages.push(v);
                }
            }
            Message::Tool(tool_msg) => {
                messages.extend(lower_tool_results(tool_msg, &mut norm)?);
            }
        }
    }

    if let Some(last) = messages.last_mut().and_then(Value::as_object_mut)
        && last.get("role").and_then(Value::as_str) == Some("assistant")
        && !last.contains_key("tool_calls")
    {
        last.insert("prefix".into(), Value::Bool(true));
    }

    Ok(messages)
}

// =============================================================================
// Streaming Parser State Machine
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ToolKey {
    Index(usize),
    Str(String),
}

struct ActiveMistralTool {
    id: String,
    name: String,
    arguments: String,
}

struct PendingMistralTool {
    id: String,
    arguments: String,
}

enum ActiveBlock {
    Text {
        id: String,
    },
    Reasoning {
        id: String,
        thinking_obj: Map<String, Value>,
        units: Vec<Value>,
    },
}

#[derive(Default)]
struct MistralParserState {
    active: Option<ActiveBlock>,
    next_content: usize,
    tools: BTreeMap<ToolKey, ActiveMistralTool>,
    pending_tools: BTreeMap<ToolKey, PendingMistralTool>,
    tool_ids: HashMap<String, String>,
    used_tool_ids: BTreeSet<String>,
    completed_tools: Vec<StreamEvent>,
    latest_tool_key: Option<ToolKey>,
    generated_tools: usize,
    usage: Option<Usage>,
    finish: Option<FinishDetails>,
    finalized: bool,
}

impl MistralParserState {
    fn normalize_stream_id(&mut self, source: &str) -> String {
        if is_valid_mistral_tool_id(source) {
            self.used_tool_ids.insert(source.to_owned());
            return source.to_owned();
        }
        if let Some(prev) = self.tool_ids.get(source) {
            return prev.clone();
        }
        let mut attempt = 0u64;
        let mut id = hash_mistral_tool_id(source);
        while self.used_tool_ids.contains(&id) {
            attempt += 1;
            id = hash_mistral_tool_id(&format!("{source}:{attempt}"));
        }
        self.tool_ids.insert(source.to_owned(), id.clone());
        self.used_tool_ids.insert(id.clone());
        id
    }

    fn close_active(&mut self, events: &mut Vec<StreamEvent>) {
        let Some(active) = self.active.take() else {
            return;
        };
        match active {
            ActiveBlock::Text { id } => {
                events.push(StreamEvent::TextEnd(TextEndEvent {
                    id,
                    text: None,
                    native: None,
                }));
            }
            ActiveBlock::Reasoning {
                id,
                mut thinking_obj,
                units,
            } => {
                let text = thinking_units_text(&units);
                thinking_obj.insert("type".into(), Value::String("thinking".into()));
                thinking_obj.insert("thinking".into(), Value::Array(units));
                let mut inner = Map::new();
                inner.insert("thinking".into(), Value::Object(thinking_obj));
                let mut meta = NativeMetadata::new();
                meta.insert("mistral".into(), inner);
                events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                    id,
                    text: Some(text),
                    native: Some(meta),
                }));
            }
        }
    }

    fn append_text(&mut self, events: &mut Vec<StreamEvent>, text: &str) {
        if text.is_empty() {
            return;
        }
        if !matches!(self.active, Some(ActiveBlock::Text { .. })) {
            self.close_active(events);
            let id = format!("text-{}", self.next_content);
            self.next_content += 1;
            events.push(StreamEvent::TextStart(TextStartEvent {
                id: id.clone(),
                native: None,
            }));
            self.active = Some(ActiveBlock::Text { id });
        }
        if let Some(ActiveBlock::Text { id }) = &self.active {
            events.push(StreamEvent::TextDelta(TextDeltaEvent {
                id: id.clone(),
                text: text.to_owned(),
                native: None,
            }));
        }
    }

    fn append_thinking(&mut self, events: &mut Vec<StreamEvent>, part: &Map<String, Value>) {
        if !matches!(self.active, Some(ActiveBlock::Reasoning { .. })) {
            self.close_active(events);
            let id = format!("reasoning-{}", self.next_content);
            self.next_content += 1;
            events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                id: id.clone(),
                native: None,
            }));
            self.active = Some(ActiveBlock::Reasoning {
                id,
                thinking_obj: Map::new(),
                units: Vec::new(),
            });
        }
        let incoming_units = extract_thinking_units(part.get("thinking"));
        let delta_text = thinking_units_text(&incoming_units);
        if let Some(ActiveBlock::Reasoning {
            id,
            thinking_obj,
            units,
        }) = &mut self.active
        {
            for (k, v) in part {
                thinking_obj.insert(k.clone(), v.clone());
            }
            thinking_obj.insert("type".into(), Value::String("thinking".into()));
            thinking_obj.insert("thinking".into(), Value::Array(Vec::new()));
            units.extend(incoming_units);
            if !delta_text.is_empty() {
                events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                    id: id.clone(),
                    text: delta_text,
                    native: None,
                }));
            }
        }
    }

    fn append_content(&mut self, events: &mut Vec<StreamEvent>, content: &Value) {
        if let Some(s) = content.as_str() {
            self.append_text(events, s);
            return;
        }
        let Some(arr) = content.as_array() else {
            return;
        };
        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            match obj.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = obj.get("text").and_then(Value::as_str) {
                        self.append_text(events, t);
                    }
                }
                Some("thinking") => {
                    self.append_thinking(events, obj);
                }
                _ => {
                    self.close_active(events);
                }
            }
        }
    }

    fn append_tools(&mut self, events: &mut Vec<StreamEvent>, deltas: &[Value]) -> Result<()> {
        if deltas.is_empty() {
            return Ok(());
        }
        self.close_active(events);
        for (position, delta) in deltas.iter().enumerate() {
            let Some(obj) = delta.as_object() else {
                continue;
            };
            let wire_id = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "null");
            let key = if let Some(idx) = obj.get("index").and_then(Value::as_u64) {
                ToolKey::Index(idx as usize)
            } else if let Some(id) = wire_id {
                ToolKey::Str(format!("id:{id}"))
            } else if deltas.len() > 1 {
                ToolKey::Str(format!("position:{position}"))
            } else if let Some(latest) = &self.latest_tool_key {
                latest.clone()
            } else {
                ToolKey::Str(format!("missing:{}", self.generated_tools))
            };

            let has_existing = self.tools.contains_key(&key);
            let has_pending = self.pending_tools.contains_key(&key);

            let id = if let Some(t) = self.tools.get(&key) {
                t.id.clone()
            } else if let Some(p) = self.pending_tools.get(&key) {
                p.id.clone()
            } else {
                let source = match wire_id {
                    Some(w) => w.to_owned(),
                    None => format!("generated:{key:?}"),
                };
                self.normalize_stream_id(&source)
            };

            let func = obj.get("function").and_then(Value::as_object);
            let delta_name = func
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let delta_args = match func.and_then(|f| f.get("arguments")) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Object(o)) => {
                    serde_json::to_string(&Value::Object(o.clone())).unwrap_or_default()
                }
                _ => String::new(),
            };

            if !has_existing && !has_pending && wire_id.is_none() {
                self.generated_tools += 1;
            }
            self.latest_tool_key = Some(key.clone());

            if let Some(active) = self.tools.get_mut(&key) {
                if !delta_args.is_empty() {
                    active.arguments.push_str(&delta_args);
                    events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                        id: active.id.clone(),
                        name: active.name.clone(),
                        namespace: None,
                        text: delta_args,
                        input: None,
                    }));
                }
                continue;
            }

            let Some(name) = delta_name else {
                let entry = self
                    .pending_tools
                    .entry(key)
                    .or_insert_with(|| PendingMistralTool {
                        id,
                        arguments: String::new(),
                    });
                entry.arguments.push_str(&delta_args);
                continue;
            };

            let mut full_args = self
                .pending_tools
                .remove(&key)
                .map(|p| p.arguments)
                .unwrap_or_default();
            full_args.push_str(&delta_args);

            events.push(StreamEvent::ToolInputStart(ToolInputStartEvent {
                id: id.clone(),
                name: name.to_owned(),
                namespace: None,
                provider_executed: None,
                native: None,
            }));
            if !full_args.is_empty() {
                events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                    id: id.clone(),
                    name: name.to_owned(),
                    namespace: None,
                    text: full_args.clone(),
                    input: None,
                }));
            }
            self.tools.insert(
                key,
                ActiveMistralTool {
                    id,
                    name: name.to_owned(),
                    arguments: full_args,
                },
            );
        }
        Ok(())
    }

    fn step(&mut self, raw: &Value, raw_str: &str) -> Result<Vec<StreamEvent>> {
        let Some(obj) = raw.as_object() else {
            return Err(AiError::invalid_output(
                ADAPTER,
                "Mistral Chat chunk is not a JSON object",
                Some(raw_str.to_owned()),
            ));
        };

        if let Some(err_obj) = obj.get("error").and_then(Value::as_object) {
            let msg = err_obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Mistral Chat stream error");
            let status = err_obj
                .get("code")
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

        if let Some(usage_val) = obj.get("usage").filter(|v| !v.is_null())
            && let Some(u) = map_usage(usage_val)
        {
            self.usage = Some(u);
        }

        let choice = obj
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_object);

        if self.finish.is_some() {
            if let Some(delta) = choice
                .and_then(|c| c.get("delta"))
                .and_then(Value::as_object)
                && has_late_content(delta)
            {
                return Err(AiError::invalid_output(
                    ADAPTER,
                    "Mistral Chat received content after the finish reason",
                    Some(raw_str.to_owned()),
                ));
            }
            return Ok(Vec::new());
        }

        let mut events = Vec::new();
        if let Some(delta) = choice
            .and_then(|c| c.get("delta"))
            .and_then(Value::as_object)
        {
            if let Some(content) = delta.get("content").filter(|v| !v.is_null()) {
                self.append_content(&mut events, content);
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                self.append_tools(&mut events, tool_calls)?;
            }
        }

        if let Some(raw_reason) = choice
            .and_then(|c| c.get("finish_reason"))
            .and_then(Value::as_str)
        {
            let reason = map_finish_reason(raw_reason);
            if reason == FinishReason::Error {
                return Err(AiError::new(AiErrorReason::Provider {
                    message: format!("Mistral Chat stopped with {raw_reason}"),
                    body: Some(raw_str.to_owned()),
                    http: None,
                    code: reported_code(Some(raw_str), None),
                    problem: if raw_reason == "network_error" {
                        ProviderProblem::Internal
                    } else {
                        ProviderProblem::Unknown
                    },
                    retry_after_ms: None,
                }));
            }
            let incomplete = matches!(reason, FinishReason::Length | FinishReason::ContentFilter);
            if !incomplete && !self.pending_tools.is_empty() {
                return Err(AiError::invalid_output(
                    ADAPTER,
                    "Mistral Chat tool call delta is missing a name",
                    Some(raw_str.to_owned()),
                ));
            }
            if !incomplete && !self.tools.is_empty() {
                let tools = std::mem::take(&mut self.tools);
                for (_, t) in tools {
                    self.completed_tools
                        .push(StreamEvent::ToolInputEnd(ToolInputEndEvent {
                            id: t.id.clone(),
                            name: t.name.clone(),
                            namespace: None,
                            native: None,
                        }));
                    self.completed_tools.push(tool_call_from_json_text(
                        t.id,
                        t.name,
                        None,
                        t.arguments,
                        None,
                        None,
                    ));
                }
            }
            self.finish = Some(FinishDetails::new(reason).with_raw(raw_reason));
        }

        Ok(events)
    }

    fn finalize(&mut self) -> Result<Vec<StreamEvent>> {
        if self.finalized {
            return Ok(Vec::new());
        }
        self.finalized = true;
        let Some(mut finish) = self.finish.take() else {
            return Err(AiError::new(AiErrorReason::Provider {
                message: "Mistral Chat stream ended without finish_reason".into(),
                body: None,
                http: None,
                code: None,
                problem: ProviderProblem::IncompleteStream,
                retry_after_ms: None,
            }));
        };
        let mut events = Vec::new();
        self.close_active(&mut events);
        let tool_events = std::mem::take(&mut self.completed_tools);
        let has_tool_calls = tool_events
            .iter()
            .any(|e| matches!(e, StreamEvent::ToolCall(_)));
        events.extend(tool_events);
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

fn has_late_content(delta: &Map<String, Value>) -> bool {
    match delta.get("content") {
        Some(Value::String(s)) if !s.is_empty() => return true,
        Some(Value::Array(a)) if !a.is_empty() => return true,
        _ => {}
    }
    delta
        .get("tool_calls")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|t| {
                t.as_object().is_some_and(|o| {
                    o.get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                        || o.get("function")
                            .and_then(Value::as_object)
                            .is_some_and(|f| {
                                f.get("name")
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| !s.is_empty())
                                    || f.get("arguments").is_some_and(|a| !a.is_null())
                            })
                })
            })
        })
}

fn extract_thinking_units(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::String(s)) => vec![json!({ "type": "text", "text": s })],
        Some(Value::Array(arr)) => arr.iter().filter(|v| v.is_object()).cloned().collect(),
        _ => Vec::new(),
    }
}

fn thinking_units_text(units: &[Value]) -> String {
    let mut buf = String::new();
    for u in units {
        if let Some(t) = u
            .as_object()
            .and_then(|o| o.get("text"))
            .and_then(Value::as_str)
        {
            buf.push_str(t);
        }
    }
    buf
}

fn map_finish_reason(raw: &str) -> FinishReason {
    match raw {
        "stop" => FinishReason::Stop,
        "length" | "model_length" => FinishReason::Length,
        "tool_calls" => FinishReason::ToolCalls,
        "content_filter" => FinishReason::ContentFilter,
        "error" | "network_error" => FinishReason::Error,
        _ => FinishReason::Unknown,
    }
}

fn map_usage(value: &Value) -> Option<Usage> {
    let obj = value.as_object()?;
    let input = obj.get("prompt_tokens").and_then(Value::as_u64);
    let reported_cached = obj
        .get("num_cached_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            obj.get("prompt_tokens_details")
                .and_then(Value::as_object)
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            obj.get("prompt_token_details")
                .and_then(Value::as_object)
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
        });
    let cached = match (input, reported_cached) {
        (Some(inp), Some(c)) => Some(c.min(inp)),
        _ => None,
    };
    let output = obj.get("completion_tokens").and_then(Value::as_u64);
    let non_cached = subtract_tokens(input, cached);
    let total = obj
        .get("total_tokens")
        .and_then(Value::as_u64)
        .or_else(|| sum_tokens(input, output));
    let mut native = NativeMetadata::new();
    native.insert("mistral".into(), obj.clone());
    Some(Usage {
        context_tokens: None,
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cached,
        cache_write_input_tokens: None,
        reasoning_tokens: None,
        total_tokens: total,
        native: Some(native),
        ..Usage::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mistral_tool_id_validation_and_hashing() {
        assert!(is_valid_mistral_tool_id("abcDEF123"));
        assert!(!is_valid_mistral_tool_id("call_123456"));
        let hashed = hash_mistral_tool_id("call_123456");
        assert!(is_valid_mistral_tool_id(&hashed));
        assert_eq!(hashed, hash_mistral_tool_id("call_123456"));
    }
}
