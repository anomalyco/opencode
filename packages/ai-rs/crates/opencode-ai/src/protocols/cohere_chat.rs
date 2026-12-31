//! Cohere native v2 Chat wire protocol (`POST /chat`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/cohere-chat.ts`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::classify::reported_code;
use crate::error::{AiError, AiErrorReason, ProviderProblem, Result};
use crate::protocols::shared::{
    fit_thinking_budget, flatten_tools, json_number_f64, subtract_tokens, sum_tokens,
    tool_call_from_json_text, tool_result_text, wrapped_system_update,
};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::media::{MediaAsset, MediaKind};
use crate::schema::messages::{AssistantContentPart, Message, ToolResultPart, UserContentPart};
use crate::schema::options::NativeMetadata;
use crate::schema::request::TextRequest;
use crate::schema::tools::{ToolChoice, ToolResultContentPart, ToolResultValue};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

const ADAPTER: &str = "cohere-chat";
pub const DEFAULT_BASE_URL: &str = "https://api.cohere.com/v2";
pub const PATH: &str = "/chat";

const KNOWN_EVENT_TYPES: &[&str] = &[
    "message-start",
    "content-start",
    "content-delta",
    "content-end",
    "tool-plan-delta",
    "tool-call-start",
    "tool-call-delta",
    "tool-call-end",
    "message-end",
    "citation-start",
    "citation-end",
];

/// Cohere native v2 Chat protocol implementation.
pub struct CohereChatProtocol;

/// Construct the canonical `cohere-chat` [`Api`] handle.
pub fn api() -> Api {
    Api::language("cohere-chat", Arc::new(CohereChatProtocol))
}

fn lower_image(media: &MediaAsset) -> Result<Value> {
    if media.kind() != MediaKind::Image {
        return Err(AiError::invalid_request(format!(
            "Cohere Chat does not support media type {}",
            media.media_type
        )));
    }
    let url = media.wire_url().ok_or_else(|| {
        AiError::invalid_request("Cohere Chat requires inline media (bytes or base64) or a URL")
    })?;
    Ok(json!({ "type": "image_url", "image_url": { "url": url } }))
}

fn tool_content(part: &ToolResultPart) -> Result<Value> {
    let ToolResultValue::Content { value } = &part.result else {
        return Ok(Value::String(tool_result_text(part)));
    };
    if !value
        .iter()
        .any(|item| matches!(item, ToolResultContentPart::File { .. }))
    {
        return Ok(Value::String(tool_result_text(part)));
    }
    // Command A+ accepts image_url directly in tool messages.
    let mut content = Vec::with_capacity(value.len());
    for item in value {
        match item {
            ToolResultContentPart::Text { text } => {
                content.push(json!({ "type": "text", "text": text }))
            }
            ToolResultContentPart::File {
                uri, data, mime, ..
            } => {
                let media = MediaAsset::from_tool_file(uri.as_deref(), data.as_deref(), mime)
                    .ok_or_else(|| {
                        AiError::invalid_request("Cohere Chat tool image requires data or a URL")
                    })?;
                content.push(lower_image(&media)?);
            }
        }
    }
    Ok(Value::Array(content))
}

impl LanguageProtocol for CohereChatProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn media_support(&self) -> Option<crate::MediaSupport> {
        Some(crate::MediaSupport {
            image: crate::MediaSupportRule::Any,
            document: crate::MediaSupportRule::None,
            audio: crate::MediaSupportRule::None,
            video: crate::MediaSupportRule::None,
        })
    }

    fn path(&self) -> &'static str {
        PATH
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        let thinking =
            parse_thinking_option(request.native_raw.get("thinking"), request.max_tokens)?;
        let definitions = flatten_tools(&request.tools);

        let mut messages: Vec<Value> = Vec::new();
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

        for message in &request.messages {
            match message {
                Message::System(sys) => {
                    let wrapped = wrapped_system_update(sys);
                    messages.push(json!({ "role": "user", "content": wrapped.text }));
                }
                Message::Tool(tool_msg) => {
                    for part in &tool_msg.content {
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": part.id,
                            "content": tool_content(part)?,
                        }));
                    }
                }
                Message::User(user) => {
                    let mut content = Vec::new();
                    for part in &user.content {
                        match part {
                            UserContentPart::Text(t) => {
                                content.push(json!({ "type": "text", "text": t.text }));
                            }
                            UserContentPart::Media(m) => content.push(lower_image(&m.media)?),
                        }
                    }
                    let mut obj = Map::new();
                    obj.insert("role".into(), Value::String("user".into()));
                    if !content.is_empty() {
                        obj.insert("content".into(), Value::Array(content));
                    }
                    messages.push(Value::Object(obj));
                }
                Message::Assistant(assistant) => {
                    let mut content = Vec::new();
                    let mut calls = Vec::new();
                    let mut plans = Vec::new();
                    for part in &assistant.content {
                        match part {
                            AssistantContentPart::Text(t) => {
                                content.push(json!({ "type": "text", "text": t.text }));
                            }
                            AssistantContentPart::Reasoning(r) => {
                                let is_plan = r
                                    .native
                                    .as_ref()
                                    .and_then(|m| m.get("cohere"))
                                    .and_then(|m| m.get("toolPlan"))
                                    .and_then(Value::as_bool)
                                    == Some(true);
                                if is_plan {
                                    plans.push(r.text.as_str());
                                } else {
                                    content.push(json!({ "type": "thinking", "thinking": r.text }));
                                }
                            }
                            AssistantContentPart::ToolCall(call) => {
                                let args = serde_json::to_string(&call.input)
                                    .unwrap_or_else(|_| "{}".into());
                                calls.push(json!({
                                    "id": call.id,
                                    "type": "function",
                                    "function": { "name": call.name, "arguments": args }
                                }));
                            }
                            _ => {
                                return Err(AiError::invalid_request(
                                    "Cohere Chat assistant messages only support text, reasoning, and tool-call content for now",
                                ));
                            }
                        }
                    }
                    let mut obj = Map::new();
                    obj.insert("role".into(), Value::String("assistant".into()));
                    if !content.is_empty() {
                        obj.insert("content".into(), Value::Array(content));
                    }
                    if !calls.is_empty() {
                        obj.insert("tool_calls".into(), Value::Array(calls));
                    }
                    if !plans.is_empty() {
                        obj.insert("tool_plan".into(), Value::String(plans.concat()));
                    }
                    messages.push(Value::Object(obj));
                }
            }
        }

        let selected = match &request.tool_choice {
            Some(ToolChoice::Tool { name, .. }) => Some(name.as_str()),
            _ => None,
        };
        let tools: Vec<_> = match selected {
            Some(name) => definitions.into_iter().filter(|t| t.name == name).collect(),
            None => definitions,
        };
        if selected.is_some() && tools.is_empty() {
            return Err(AiError::invalid_request(
                "Cohere Chat tool choice must name an available tool",
            ));
        }
        if tools.iter().any(|t| t.native.is_some()) {
            return Err(AiError::invalid_request(
                "Cohere Chat does not support provider-defined tools",
            ));
        }

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("messages".into(), Value::Array(messages));
        body.insert("stream".into(), Value::Bool(true));

        if !tools.is_empty() {
            let lowered: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.input_schema,
                        }
                    })
                })
                .collect();
            body.insert("tools".into(), Value::Array(lowered));
        }

        if let Some(choice) = &request.tool_choice {
            let wire = match choice {
                ToolChoice::Auto { .. } => None,
                ToolChoice::None => Some("NONE"),
                ToolChoice::Required { .. } | ToolChoice::Tool { .. } => Some("REQUIRED"),
            };
            if let Some(w) = wire {
                body.insert("tool_choice".into(), Value::String(w.into()));
            }
        }

        if let Some(th) = thinking {
            body.insert("thinking".into(), th);
        }
        if let Some(max_tokens) = request.max_tokens {
            body.insert("max_tokens".into(), Value::Number(max_tokens.into()));
        }
        if let Some(temp) = request.temperature.and_then(json_number_f64) {
            body.insert("temperature".into(), temp);
        }
        if let Some(p) = request.top_p.and_then(json_number_f64) {
            body.insert("p".into(), p);
        }
        if let Some(k) = request.top_k {
            body.insert("k".into(), Value::Number(k.into()));
        }
        if let Some(seed) = request.seed {
            body.insert("seed".into(), Value::Number(seed.into()));
        }
        if let Some(stop) = &request.stop {
            body.insert(
                "stop_sequences".into(),
                Value::Array(stop.iter().cloned().map(Value::String).collect()),
            );
        }
        if let Some(fp) = request.frequency_penalty.and_then(json_number_f64) {
            body.insert("frequency_penalty".into(), fp);
        }
        if let Some(pp) = request.presence_penalty.and_then(json_number_f64) {
            body.insert("presence_penalty".into(), pp);
        }

        Ok(body)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        let include_raw = request.include_raw;
        let state = CohereStreamState::default();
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
                VecDeque::<StreamEvent>::new(),
                StreamPhase::Reading,
                include_raw,
            ),
            |(mut sse, mut state, mut pending, mut phase, include_raw)| async move {
                loop {
                    if let Some(ev) = pending.pop_front() {
                        return Some((Ok(ev), (sse, state, pending, phase, include_raw)));
                    }
                    if phase == StreamPhase::Done {
                        return None;
                    }
                    match sse.next().await {
                        Some(Ok(frame)) => {
                            let step_res = if !include_raw
                                && let Some(fast) = state.try_step_content_delta(&frame.data)
                            {
                                fast
                            } else {
                                match serde_json::from_str::<Value>(&frame.data) {
                                    Ok(raw_json) => {
                                        let res = state.step(&raw_json, &frame.data);
                                        if include_raw && res.is_ok() {
                                            pending.push_back(StreamEvent::Raw(RawEvent {
                                                data: raw_json,
                                            }));
                                        }
                                        res
                                    }
                                    Err(err) => Err(AiError::invalid_output(
                                        ADAPTER,
                                        format!("Invalid JSON in Cohere Chat SSE chunk: {err}"),
                                        Some(frame.data),
                                    )),
                                }
                            };
                            match step_res {
                                Ok(events) => {
                                    pending.extend(events);
                                    if state.finished {
                                        sse.drain_in_background();
                                        phase = StreamPhase::Done;
                                    }
                                }
                                Err(err) => {
                                    phase = StreamPhase::Done;
                                    return Some((
                                        Err(err),
                                        (sse, state, pending, phase, include_raw),
                                    ));
                                }
                            }
                        }
                        Some(Err(err)) => {
                            phase = StreamPhase::Done;
                            return Some((Err(err), (sse, state, pending, phase, include_raw)));
                        }
                        None => {
                            phase = StreamPhase::Done;
                            if !state.finished {
                                return Some((
                                    Err(AiError::new(
                                        AiErrorReason::Provider {
                                            problem: ProviderProblem::IncompleteStream,
                                            retry_after: None,
                                        },
                                        "Cohere Chat stream ended without message-end",
                                    )),
                                    (sse, state, pending, phase, include_raw),
                                ));
                            }
                        }
                    }
                }
            },
        );

        EventStream::new(stream)
    }
}

fn parse_thinking_option(value: Option<&Value>, max_tokens: Option<u64>) -> Result<Option<Value>> {
    let Some(val) = value else {
        return Ok(None);
    };
    let Some(obj) = val.as_object() else {
        return Err(AiError::invalid_request(
            "Cohere Chat option `thinking` must be an object",
        ));
    };
    let ty = match obj.get("type") {
        None => "enabled",
        Some(Value::String(s)) if s == "enabled" || s == "disabled" => s.as_str(),
        _ => {
            return Err(AiError::invalid_request(
                "Cohere Chat `thinking.type` must be \"enabled\" or \"disabled\"",
            ));
        }
    };
    let budget = match obj.get("tokenBudget") {
        None => None,
        Some(v) => {
            let Some(n) = v.as_u64().filter(|&n| n > 0) else {
                return Err(AiError::invalid_request(
                    "Cohere Chat `thinking.tokenBudget` must be a positive integer",
                ));
            };
            Some(fit_thinking_budget(i64::try_from(n).unwrap_or(i64::MAX), max_tokens, 1) as u64)
        }
    };
    let mut out = Map::new();
    out.insert("type".into(), Value::String(ty.to_owned()));
    if let Some(b) = budget {
        out.insert("token_budget".into(), Value::Number(b.into()));
    }
    Ok(Some(Value::Object(out)))
}

#[derive(Debug, Clone)]
struct CohereTool {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
struct CohereStreamState {
    open_text: BTreeSet<String>,
    open_reasoning: BTreeSet<String>,
    tools: BTreeMap<usize, CohereTool>,
    finished: bool,
}

impl CohereStreamState {
    fn try_step_content_delta(&mut self, raw_str: &str) -> Option<Result<Vec<StreamEvent>>> {
        #[derive(serde::Deserialize)]
        struct WireContent<'a> {
            #[serde(borrow, default)]
            text: Option<std::borrow::Cow<'a, str>>,
            #[serde(borrow, default)]
            thinking: Option<std::borrow::Cow<'a, str>>,
        }
        #[derive(serde::Deserialize)]
        struct WireMessage<'a> {
            #[serde(borrow)]
            content: WireContent<'a>,
        }
        #[derive(serde::Deserialize)]
        struct WireDelta<'a> {
            #[serde(borrow)]
            message: WireMessage<'a>,
        }
        #[derive(serde::Deserialize)]
        struct HotContentDelta<'a> {
            #[serde(rename = "type", borrow)]
            ev_type: std::borrow::Cow<'a, str>,
            index: u64,
            #[serde(borrow)]
            delta: WireDelta<'a>,
        }

        let parsed: HotContentDelta<'_> = serde_json::from_str(raw_str).ok()?;
        if parsed.ev_type != "content-delta" {
            return None;
        }
        let id = parsed.index.to_string();
        let mut events = Vec::with_capacity(2);
        if let Some(th) = parsed.delta.message.content.thinking {
            if self.open_reasoning.insert(id.clone()) {
                events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                    id: id.clone(),
                    native: None,
                }));
            }
            if !th.is_empty() {
                events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                    id,
                    text: th.into_owned(),
                    native: None,
                }));
            }
        } else {
            let txt = parsed.delta.message.content.text;
            if self.open_text.insert(id.clone()) {
                events.push(StreamEvent::TextStart(TextStartEvent {
                    id: id.clone(),
                    native: None,
                }));
            }
            if let Some(txt) = txt
                && !txt.is_empty()
            {
                events.push(StreamEvent::TextDelta(TextDeltaEvent {
                    id,
                    text: txt.into_owned(),
                    native: None,
                }));
            }
        }
        Some(Ok(events))
    }

    fn step(&mut self, raw: &Value, raw_str: &str) -> Result<Vec<StreamEvent>> {
        let Some(obj) = raw.as_object() else {
            return Err(AiError::invalid_output(
                ADAPTER,
                "Cohere Chat event must be a JSON object",
                Some(raw_str.to_owned()),
            ));
        };
        let Some(ev_type) = obj.get("type").and_then(Value::as_str) else {
            return Err(AiError::invalid_output(
                ADAPTER,
                "Cohere Chat event missing `type`",
                Some(raw_str.to_owned()),
            ));
        };
        if !KNOWN_EVENT_TYPES.contains(&ev_type) {
            return Ok(Vec::new());
        }

        let mut events = Vec::new();
        match ev_type {
            "message-start" | "citation-start" | "citation-end" => {}
            "content-start" => {
                // Validate required shape for known event type.
                require_content_event(obj, raw_str)?;
            }
            "content-delta" => {
                let (index, text, thinking) = require_content_event(obj, raw_str)?;
                let id = index.to_string();
                if let Some(th) = thinking {
                    if self.open_reasoning.insert(id.clone()) {
                        events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                            id: id.clone(),
                            native: None,
                        }));
                    }
                    if !th.is_empty() {
                        events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                            id,
                            text: th.to_owned(),
                            native: None,
                        }));
                    }
                } else {
                    let txt = text.unwrap_or("");
                    if self.open_text.insert(id.clone()) {
                        events.push(StreamEvent::TextStart(TextStartEvent {
                            id: id.clone(),
                            native: None,
                        }));
                    }
                    if !txt.is_empty() {
                        events.push(StreamEvent::TextDelta(TextDeltaEvent {
                            id,
                            text: txt.to_owned(),
                            native: None,
                        }));
                    }
                }
            }
            "content-end" => {
                let index = obj
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| malformed(raw_str, "content-end missing numeric index"))?;
                let id = index.to_string();
                if self.open_reasoning.remove(&id) {
                    events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                        id: id.clone(),
                        text: None,
                        native: None,
                    }));
                }
                if self.open_text.remove(&id) {
                    events.push(StreamEvent::TextEnd(TextEndEvent {
                        id,
                        text: None,
                        native: None,
                    }));
                }
            }
            "tool-plan-delta" => {
                let plan = obj
                    .get("delta")
                    .and_then(Value::as_object)
                    .and_then(|d| d.get("message"))
                    .and_then(Value::as_object)
                    .and_then(|m| m.get("tool_plan"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| malformed(raw_str, "tool-plan-delta missing tool_plan"))?;
                let mut inner = Map::new();
                inner.insert("toolPlan".into(), Value::Bool(true));
                let mut meta = NativeMetadata::new();
                meta.insert("cohere".into(), inner);
                let id = "tool-plan".to_owned();
                if self.open_reasoning.insert(id.clone()) {
                    events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                        id: id.clone(),
                        native: Some(meta.clone()),
                    }));
                }
                events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                    id,
                    text: plan.to_owned(),
                    native: Some(meta),
                }));
            }
            "tool-call-start" | "tool-call-delta" => {
                let index = obj
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| malformed(raw_str, "tool-call event missing index"))?
                    as usize;
                let tc = obj
                    .get("delta")
                    .and_then(Value::as_object)
                    .and_then(|d| d.get("message"))
                    .and_then(Value::as_object)
                    .and_then(|m| m.get("tool_calls"))
                    .and_then(Value::as_object)
                    .ok_or_else(|| malformed(raw_str, "tool-call event missing tool_calls"))?;
                let func = tc
                    .get("function")
                    .and_then(Value::as_object)
                    .ok_or_else(|| malformed(raw_str, "tool-call event missing function"))?;
                let args = func.get("arguments").and_then(Value::as_str).unwrap_or("");
                if let Some(existing) = self.tools.get_mut(&index) {
                    if !args.is_empty() {
                        existing.arguments.push_str(args);
                        events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                            id: existing.id.clone(),
                            name: existing.name.clone(),
                            namespace: None,
                            text: args.to_owned(),
                        }));
                    }
                } else {
                    let id = tc
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            AiError::invalid_output(
                                ADAPTER,
                                "Cohere tool call is missing id or name",
                                Some(raw_str.to_owned()),
                            )
                        })?
                        .to_owned();
                    let name = func
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            AiError::invalid_output(
                                ADAPTER,
                                "Cohere tool call is missing id or name",
                                Some(raw_str.to_owned()),
                            )
                        })?
                        .to_owned();
                    events.push(StreamEvent::ToolInputStart(ToolInputStartEvent {
                        id: id.clone(),
                        name: name.clone(),
                        namespace: None,
                        provider_executed: None,
                        native: None,
                    }));
                    if !args.is_empty() {
                        events.push(StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                            id: id.clone(),
                            name: name.clone(),
                            namespace: None,
                            text: args.to_owned(),
                        }));
                    }
                    self.tools.insert(
                        index,
                        CohereTool {
                            id,
                            name,
                            arguments: args.to_owned(),
                        },
                    );
                }
            }
            "tool-call-end" => {
                let index = obj
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| malformed(raw_str, "tool-call-end missing index"))?
                    as usize;
                if let Some(tool) = self.tools.remove(&index) {
                    events.push(StreamEvent::ToolInputEnd(ToolInputEndEvent {
                        id: tool.id.clone(),
                        name: tool.name.clone(),
                        namespace: None,
                        native: None,
                    }));
                    events.push(tool_call_from_json_text(
                        tool.id,
                        tool.name,
                        None,
                        tool.arguments,
                        None,
                        None,
                    ));
                }
            }
            "message-end" => {
                self.finished = true;
                let delta = obj
                    .get("delta")
                    .and_then(Value::as_object)
                    .ok_or_else(|| malformed(raw_str, "message-end missing delta"))?;
                let raw_reason = delta
                    .get("finish_reason")
                    .and_then(Value::as_str)
                    .ok_or_else(|| malformed(raw_str, "message-end missing finish_reason"))?;
                let finish = map_finish_reason(raw_reason);
                if finish.reason == FinishReason::Error {
                    return Err(AiError::new(
                        AiErrorReason::Provider {
                            problem: if raw_reason == "TIMEOUT" {
                                ProviderProblem::Internal
                            } else {
                                ProviderProblem::Unknown
                            },
                            retry_after: None,
                        },
                        format!("Cohere Chat stopped with {raw_reason}"),
                    )
                    .with_body(Some(raw_str.to_owned()))
                    .with_code(reported_code(Some(raw_str), None)));
                }
                // Close any open reasoning / text blocks
                for id in std::mem::take(&mut self.open_reasoning) {
                    events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                        id,
                        text: None,
                        native: None,
                    }));
                }
                for id in std::mem::take(&mut self.open_text) {
                    events.push(StreamEvent::TextEnd(TextEndEvent {
                        id,
                        text: None,
                        native: None,
                    }));
                }
                self.tools.clear();
                let usage = delta.get("usage").and_then(map_usage);
                events.push(StreamEvent::Finish(FinishEvent {
                    finish,
                    usage,
                    message: None,
                    native: None,
                }));
            }
            _ => {}
        }

        Ok(events)
    }
}

fn malformed(raw: &str, msg: &str) -> AiError {
    AiError::invalid_output(
        ADAPTER,
        format!("Malformed Cohere Chat event: {msg}"),
        Some(raw.to_owned()),
    )
}

fn require_content_event<'a>(
    obj: &'a Map<String, Value>,
    raw: &str,
) -> Result<(u64, Option<&'a str>, Option<&'a str>)> {
    let index = obj
        .get("index")
        .and_then(Value::as_u64)
        .ok_or_else(|| malformed(raw, "content event missing numeric index"))?;
    let content = obj
        .get("delta")
        .and_then(Value::as_object)
        .and_then(|d| d.get("message"))
        .and_then(Value::as_object)
        .and_then(|m| m.get("content"))
        .and_then(Value::as_object)
        .ok_or_else(|| malformed(raw, "content event missing delta.message.content"))?;
    let text = match content.get("text") {
        None => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err(malformed(raw, "content.text must be a string")),
    };
    let thinking = match content.get("thinking") {
        None => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err(malformed(raw, "content.thinking must be a string")),
    };
    Ok((index, text, thinking))
}

fn map_finish_reason(raw: &str) -> FinishDetails {
    let reason = match raw {
        "COMPLETE" | "STOP_SEQUENCE" => FinishReason::Stop,
        "MAX_TOKENS" => FinishReason::Length,
        "TOOL_CALL" => FinishReason::ToolCalls,
        "ERROR" | "TIMEOUT" => FinishReason::Error,
        _ => FinishReason::Unknown,
    };
    FinishDetails::new(reason).with_raw(raw)
}

fn map_usage(value: &Value) -> Option<Usage> {
    let obj = value.as_object()?;
    let tokens = obj.get("tokens").and_then(Value::as_object);
    let input = tokens
        .and_then(|t| t.get("input_tokens"))
        .and_then(Value::as_u64);
    let output = tokens
        .and_then(|t| t.get("output_tokens"))
        .and_then(Value::as_u64);
    let reasoning = tokens
        .and_then(|t| t.get("reasoning_tokens"))
        .and_then(Value::as_u64);
    let cached = obj.get("cached_tokens").and_then(Value::as_u64);
    let non_cached = subtract_tokens(input, cached);
    let total = sum_tokens(input, output);
    let mut native = NativeMetadata::new();
    native.insert("cohere".into(), obj.clone());
    Some(Usage {
        context_tokens: None,
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cached,
        cache_write_input_tokens: None,
        reasoning_tokens: reasoning,
        total_tokens: total,
        native: Some(native),
        ..Usage::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_and_timeout_finish_reasons_return_provider_error() {
        for (raw_reason, expected_problem) in [
            ("ERROR", ProviderProblem::Unknown),
            ("TIMEOUT", ProviderProblem::Internal),
        ] {
            let mut state = CohereStreamState::default();
            let raw =
                format!(r#"{{"type":"message-end","delta":{{"finish_reason":"{raw_reason}"}}}}"#);
            let parsed: Value = serde_json::from_str(&raw).expect("json");
            let err = state
                .step(&parsed, &raw)
                .expect_err("expected provider error");
            assert!(matches!(
                err.reason(),
                AiErrorReason::Provider { problem, .. } if *problem == expected_problem
            ));
        }
    }

    #[test]
    fn discards_unclosed_tool_calls_at_message_end() {
        let mut state = CohereStreamState::default();
        let frames = [
            json!({ "type": "message-start" }),
            json!({
                "type": "tool-call-start",
                "index": 0,
                "delta": { "message": { "tool_calls": { "id": "call_1", "function": { "name": "lookup", "arguments": "" } } } }
            }),
            json!({
                "type": "tool-call-delta",
                "index": 0,
                "delta": { "message": { "tool_calls": { "function": { "arguments": r#"{"query":"wea"# } } } }
            }),
            json!({ "type": "message-end", "delta": { "finish_reason": "MAX_TOKENS" } }),
        ];
        let mut events = Vec::new();
        for parsed in frames {
            let raw = parsed.to_string();
            events.extend(state.step(&parsed, &raw).expect("step"));
        }
        assert!(state.tools.is_empty());
        assert!(!events.iter().any(|ev| matches!(
            ev,
            StreamEvent::ToolInputEnd(_)
                | StreamEvent::ToolCall(_)
                | StreamEvent::ToolInputError(_)
        )));
        assert!(events.iter().any(|ev| matches!(
            ev,
            StreamEvent::Finish(f)
                if f.finish.reason == FinishReason::Length
                    && f.finish.raw.as_deref() == Some("MAX_TOKENS")
        )));
    }

    #[test]
    fn thinking_token_budget_does_not_wrap_above_i64_max() {
        let capped = parse_thinking_option(Some(&json!({ "tokenBudget": u64::MAX })), Some(1000))
            .unwrap()
            .unwrap();
        assert_eq!(capped, json!({ "type": "enabled", "token_budget": 500 }));

        let uncapped = parse_thinking_option(Some(&json!({ "tokenBudget": u64::MAX })), None)
            .unwrap()
            .unwrap();
        assert_eq!(
            uncapped,
            json!({ "type": "enabled", "token_budget": i64::MAX as u64 })
        );
    }
}
