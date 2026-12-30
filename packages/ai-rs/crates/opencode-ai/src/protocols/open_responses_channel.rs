//! Shared Open Responses WebSocket channel helpers and continuation driver.
//!
//! Port of `packages/ai/src/protocols/open-responses-channel.ts` and
//! `packages/ai/src/protocols/open-responses-continuation.ts`.

use std::borrow::Cow;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::error::{
    AiError, AiErrorReason, NetworkDelivery, NetworkPhase, NetworkRecovery, Result,
    TransportOperation, TransportType,
};
use crate::protocols::open_responses::{error_detail, provider_failure};
use crate::transport::websocket::{
    ChannelCheckpoint, ChannelCreate, ChannelMode, ChannelObservation, WebSocketChannelDriver,
};

const WS_CHECKPOINT_PROTOCOL: &str = "open-responses.websocket.v1";
const WS_CHECKPOINT_VERSION: u64 = 1;

/// Convert an HTTP `/responses` JSON body into a WebSocket `response.create` payload,
/// stripping HTTP-only fields (`stream`, `stream_options`, `background`).
pub(crate) fn to_ws_response_create(body: Map<String, Value>) -> Result<Map<String, Value>> {
    let mut out = Map::with_capacity(body.len() + 1);
    out.insert("type".into(), Value::String("response.create".into()));
    for (k, v) in body {
        if matches!(
            k.as_str(),
            "type" | "stream" | "stream_options" | "background"
        ) {
            continue;
        }
        out.insert(k, v);
    }
    Ok(out)
}

/// Fields to send next to `previous_response_id` on an incremental step, or `None` to send the
/// step in full (port of `OpenResponsesContinuation.Shape`).
pub(crate) type ContinuationShape = fn(&Map<String, Value>) -> Option<Map<String, Value>>;

/// WebSocket continuation driver for Open Responses routes (`open-responses.websocket.v1`).
pub(crate) struct OpenResponsesContinuationDriver {
    id: &'static str,
    name: &'static str,
    request: Map<String, Value>,
    continuation: Option<ContinuationShape>,
    response_id: Option<String>,
    terminal: bool,
    output: Vec<Value>,
}

impl OpenResponsesContinuationDriver {
    pub(crate) fn new(
        id: &'static str,
        name: &'static str,
        mut request: Map<String, Value>,
    ) -> Self {
        let caller_previous = request
            .get("previous_response_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !caller_previous {
            request.remove("previous_response_id");
        }
        Self {
            id,
            name,
            request,
            continuation: None,
            response_id: None,
            terminal: false,
            output: Vec::new(),
        }
    }

    /// Configure a route-specific hook that shapes or declines incremental continuations.
    #[cfg(feature = "xai")]
    pub(crate) fn with_continuation(mut self, continuation: ContinuationShape) -> Self {
        self.continuation = Some(continuation);
        self
    }

    fn observe_base(
        &mut self,
        frame: &str,
        obj: &Map<String, Value>,
    ) -> Result<ChannelObservation> {
        let event_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if self.terminal {
            return Err(AiError::invalid_output(
                self.id,
                format!("{} emitted {event_type} after a terminal event", self.name),
                Some(frame.to_owned()),
            ));
        }
        if event_type == "error" {
            self.terminal = true;
            return Ok(ChannelObservation::ProviderFailure {
                error: provider_failure(obj, &format!("{} stream error", self.name), frame),
            });
        }
        if event_type == "response.failed" {
            self.terminal = true;
            if let Some(ref current_id) = self.response_id
                && let Some(ev_id) = obj
                    .get("response")
                    .and_then(|r| r.get("id"))
                    .and_then(Value::as_str)
                && ev_id != current_id
            {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} response ID changed during execution", self.name),
                    Some(frame.to_owned()),
                ));
            }
            return Ok(ChannelObservation::ProviderFailure {
                error: provider_failure(obj, &format!("{} response failed", self.name), frame),
            });
        }
        if event_type == "response.created" {
            if self.response_id.is_some() {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} emitted duplicate response.created", self.name),
                    Some(frame.to_owned()),
                ));
            }
            let Some(created) = obj
                .get("response")
                .and_then(|r| r.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} response.created is missing response.id", self.name),
                    Some(frame.to_owned()),
                ));
            };
            self.response_id = Some(created.to_owned());
            return Ok(ChannelObservation::Frame {
                frame: frame.to_owned(),
            });
        }
        if !event_type.starts_with("response.") {
            return Ok(ChannelObservation::Frame {
                frame: frame.to_owned(),
            });
        }
        let Some(ref current_id) = self.response_id else {
            return Err(AiError::invalid_output(
                self.id,
                format!("{} emitted {event_type} before response.created", self.name),
                Some(frame.to_owned()),
            ));
        };
        if let Some(ev_id) = obj
            .get("response")
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            && ev_id != current_id
        {
            return Err(AiError::invalid_output(
                self.id,
                format!("{} response ID changed during execution", self.name),
                Some(frame.to_owned()),
            ));
        }
        if event_type == "response.completed" {
            self.terminal = true;
            return Ok(ChannelObservation::Completed {
                frame: frame.to_owned(),
                checkpoint: None,
            });
        }
        if event_type == "response.incomplete" {
            self.terminal = true;
            return Ok(ChannelObservation::Incomplete {
                frame: frame.to_owned(),
            });
        }
        Ok(ChannelObservation::Frame {
            frame: frame.to_owned(),
        })
    }
}

impl WebSocketChannelDriver for OpenResponsesContinuationDriver {
    fn create(&mut self, checkpoint: Option<&ChannelCheckpoint>) -> Result<ChannelCreate> {
        self.output.clear();
        self.response_id = None;
        self.terminal = false;

        if !self.request.contains_key("previous_response_id")
            && let Some(cp) = checkpoint
            && cp.protocol == WS_CHECKPOINT_PROTOCOL
            && let Some(prev) = decode_ws_checkpoint(&cp.value)
        {
            // Ask the route first: diffing the whole history is wasted when it declines the continuation.
            let shaped = match self.continuation {
                Some(shape) => shape(&self.request).map(Some),
                None => Some(None),
            };
            if let Some(fields) = shaped
                && let Some(delta) = incremental_delta(&self.request, &prev)
            {
                let mut msg = match fields {
                    Some(mut fields) => {
                        fields.insert("input".into(), Value::Array(delta));
                        fields
                    }
                    None => {
                        let mut msg = Map::with_capacity(self.request.len() + 1);
                        let mut delta = Some(delta);
                        for (k, v) in &self.request {
                            if k == "input" {
                                if let Some(items) = delta.take() {
                                    msg.insert(k.clone(), Value::Array(items));
                                }
                            } else {
                                msg.insert(k.clone(), v.clone());
                            }
                        }
                        msg
                    }
                };
                msg.insert(
                    "previous_response_id".into(),
                    Value::String(prev.response_id.to_owned()),
                );
                let text = serde_json::to_string(&msg).map_err(|e| {
                    AiError::invalid_request(format!("Failed to serialize WS create: {e}"))
                })?;
                return Ok(ChannelCreate {
                    message: text,
                    mode: ChannelMode::Incremental,
                });
            }
        }

        let text = serde_json::to_string(&self.request)
            .map_err(|e| AiError::invalid_request(format!("Failed to serialize WS create: {e}")))?;
        Ok(ChannelCreate {
            message: text,
            mode: ChannelMode::Full,
        })
    }

    fn observe(&mut self, create: &ChannelCreate, frame: &str) -> Result<ChannelObservation> {
        // Fast path for high-frequency non-terminal frames (e.g. output_text / reasoning / tool-args
        // deltas): peek only `type` and optional `response.id` via borrowed deserialization, avoiding
        // full `serde_json::Value` tree materialization on every WebSocket delta frame.
        #[derive(Deserialize)]
        struct WsResponseId<'a> {
            #[serde(default, borrow)]
            id: Option<Cow<'a, str>>,
        }
        #[derive(Deserialize)]
        struct WsFramePeek<'a> {
            #[serde(rename = "type", default, borrow)]
            event_type: Option<Cow<'a, str>>,
            #[serde(default)]
            response: Option<WsResponseId<'a>>,
        }
        if let Ok(peek) = serde_json::from_str::<WsFramePeek<'_>>(frame)
            && let Some(event_type) = peek.event_type.as_deref()
            && !matches!(
                event_type,
                "error"
                    | "response.created"
                    | "response.failed"
                    | "response.completed"
                    | "response.incomplete"
                    | "response.output_item.done"
            )
        {
            if self.terminal {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} emitted {event_type} after a terminal event", self.name),
                    Some(frame.to_owned()),
                ));
            }
            if !event_type.starts_with("response.") {
                return Ok(ChannelObservation::Frame {
                    frame: frame.to_owned(),
                });
            }
            let Some(ref current_id) = self.response_id else {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} emitted {event_type} before response.created", self.name),
                    Some(frame.to_owned()),
                ));
            };
            if let Some(ev_id) = peek.response.as_ref().and_then(|r| r.id.as_deref())
                && ev_id != current_id
            {
                return Err(AiError::invalid_output(
                    self.id,
                    format!("{} response ID changed during execution", self.name),
                    Some(frame.to_owned()),
                ));
            }
            return Ok(ChannelObservation::Frame {
                frame: frame.to_owned(),
            });
        }

        let parsed: Value = serde_json::from_str(frame).map_err(|err| {
            AiError::invalid_output(
                self.id,
                format!("Invalid {} WebSocket event: {err}", self.name),
                Some(frame.to_owned()),
            )
        })?;
        let Value::Object(mut obj) = parsed else {
            return Err(AiError::invalid_output(
                self.id,
                format!("Invalid {} WebSocket event: expected object", self.name),
                Some(frame.to_owned()),
            ));
        };
        if !obj.contains_key("type") {
            if obj.get("error").is_some_and(|v| !v.is_null()) {
                obj.insert("type".into(), Value::String("error".into()));
            } else {
                obj.insert("type".into(), Value::String("ignored".into()));
            }
        }
        let obs = self.observe_base(frame, &obj)?;
        if obj.get("type").and_then(Value::as_str) == Some("response.output_item.done")
            && let Some(item) = obj.remove("item").filter(Value::is_object)
        {
            self.output.push(item);
        }

        match obs {
            ChannelObservation::ProviderFailure { error } => {
                let (_, rejection_code) = error_detail(&obj);
                if !self.request.contains_key("previous_response_id")
                    && rejection_code.as_deref() == Some("previous_response_not_found")
                {
                    return Ok(rejected_observation(error, NetworkRecovery::RetryFull));
                }
                if rejection_code.as_deref() == Some("websocket_connection_limit_reached") {
                    return Ok(rejected_observation(
                        error,
                        NetworkRecovery::RotateAndRetryFull,
                    ));
                }
                if create.mode == ChannelMode::Incremental
                    && matches!(error.reason(), AiErrorReason::InvalidRequest { .. })
                {
                    return Ok(rejected_observation(error, NetworkRecovery::RetryFull));
                }
                Ok(ChannelObservation::ProviderFailure { error })
            }
            ChannelObservation::Completed { frame, .. } => {
                let has_trigger = self
                    .request
                    .get("input")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter().any(|item| {
                            item.get("type").and_then(Value::as_str) == Some("compaction_trigger")
                        })
                    });
                if self.request.contains_key("previous_response_id") || has_trigger {
                    return Ok(ChannelObservation::Completed {
                        frame,
                        checkpoint: None,
                    });
                }
                let resp_id = obj
                    .get("response")
                    .and_then(|r| r.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned);
                let Some(resp_id) = resp_id else {
                    return Ok(ChannelObservation::Completed {
                        frame,
                        checkpoint: None,
                    });
                };
                let mut done_output = std::mem::take(&mut self.output);
                // Completion can re-encrypt reasoning. Callers replay the item already emitted by output_item.done.
                let completed_output = obj
                    .get_mut("response")
                    .and_then(Value::as_object_mut)
                    .and_then(|r| r.remove("output"))
                    .and_then(|v| match v {
                        Value::Array(arr) if !arr.is_empty() => Some(arr),
                        _ => None,
                    });
                let output = match completed_output {
                    Some(items) => items
                        .into_iter()
                        .map(|item| {
                            if item.get("type").and_then(Value::as_str) == Some("reasoning")
                                && let Some(id) = item.get("id").and_then(Value::as_str)
                                && let Some(pos) = done_output.iter().position(|done| {
                                    done.get("type").and_then(Value::as_str) == Some("reasoning")
                                        && done.get("id").and_then(Value::as_str) == Some(id)
                                })
                            {
                                done_output.swap_remove(pos)
                            } else {
                                item
                            }
                        })
                        .collect(),
                    None => done_output,
                };
                // Build the map directly: `json!` expands expressions to `to_value(&expr)` and would deep-copy.
                let mut value = Map::with_capacity(4);
                value.insert("version".into(), Value::from(WS_CHECKPOINT_VERSION));
                value.insert("responseID".into(), Value::String(resp_id));
                value.insert(
                    "request".into(),
                    Value::Object(std::mem::take(&mut self.request)),
                );
                value.insert("output".into(), Value::Array(output));
                let cp = ChannelCheckpoint {
                    protocol: WS_CHECKPOINT_PROTOCOL.to_owned(),
                    value: Value::Object(value),
                };
                Ok(ChannelObservation::Completed {
                    frame,
                    checkpoint: Some(cp),
                })
            }
            other => Ok(other),
        }
    }
}

fn rejected_observation(error: AiError, recovery: NetworkRecovery) -> ChannelObservation {
    let message = error.message().to_owned();
    let body = error.body().map(str::to_owned);
    let http = error.http().cloned();
    ChannelObservation::Rejected {
        recovery,
        error: AiError::new(
            AiErrorReason::Network {
                transport: TransportType::Websocket,
                operation: TransportOperation::Read,
                url: None,
                phase: Some(NetworkPhase::Receive),
                delivery: Some(NetworkDelivery::Rejected),
                recovery: Some(recovery),
            },
            message,
        )
        .with_body(body)
        .with_http(http),
    }
}

struct WsCheckpointData<'a> {
    response_id: &'a str,
    request: &'a Map<String, Value>,
    output: &'a [Value],
}

fn decode_ws_checkpoint(val: &Value) -> Option<WsCheckpointData<'_>> {
    let obj = val.as_object()?;
    if obj.get("version").and_then(Value::as_u64) != Some(WS_CHECKPOINT_VERSION) {
        return None;
    }
    let response_id = obj
        .get("responseID")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())?;
    let request = obj.get("request")?.as_object()?;
    let output = obj.get("output")?.as_array()?;
    Some(WsCheckpointData {
        response_id,
        request,
        output,
    })
}

/// Key-order-independent equality matching canonical JSON serialization (including `-0.0 != 0.0`).
fn ws_value_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(aa), Value::Array(ba)) => {
            aa.len() == ba.len() && aa.iter().zip(ba).all(|(x, y)| ws_value_eq(x, y))
        }
        (Value::Object(am), Value::Object(bm)) => {
            am.len() == bm.len()
                && am
                    .iter()
                    .all(|(k, av)| bm.get(k).is_some_and(|bv| ws_value_eq(av, bv)))
        }
        (Value::Number(an), Value::Number(bn)) => {
            an == bn && an.as_f64().map(f64::to_bits) == bn.as_f64().map(f64::to_bits)
        }
        _ => a == b,
    }
}

fn opt_ws_value_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(av), Some(bv)) => ws_value_eq(av, bv),
        (None, None) => true,
        _ => false,
    }
}

fn nullable_ws_value_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    ws_value_eq(a.unwrap_or(&Value::Null), b.unwrap_or(&Value::Null))
}

fn as_output_text_part(part: &Value) -> Option<&Map<String, Value>> {
    part.as_object()
        .filter(|p| p.get("type").and_then(Value::as_str) == Some("output_text"))
}

fn assistant_content_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(Value::Array(ap)), Some(Value::Array(bp))) => {
            ap.len() == bp.len()
                && ap.iter().zip(bp).all(|(x, y)| {
                    match (as_output_text_part(x), as_output_text_part(y)) {
                        (Some(xo), Some(yo)) => {
                            nullable_ws_value_eq(xo.get("text"), yo.get("text"))
                        }
                        (None, None) => ws_value_eq(x, y),
                        _ => false,
                    }
                })
        }
        _ => nullable_ws_value_eq(a, b),
    }
}

/// Compare a normalized `type: "message", role: "assistant"` item (whose `"type"` is stripped)
/// against a raw object that did not take the assistant-message branch (e.g. omitted `"type"`).
fn assistant_message_eq_raw(msg: &Map<String, Value>, raw: &Map<String, Value>) -> bool {
    if raw.len() != 2 + usize::from(msg.contains_key("phase"))
        || raw.get("role").and_then(Value::as_str) != Some("assistant")
        || !opt_ws_value_eq(msg.get("phase"), raw.get("phase"))
    {
        return false;
    }
    let Some(raw_content) = raw.get("content") else {
        return false;
    };
    match (msg.get("content"), raw_content) {
        (Some(Value::Array(ap)), Value::Array(bp)) => {
            ap.len() == bp.len()
                && ap.iter().zip(bp).all(|(part, raw_part)| {
                    let Some(po) = as_output_text_part(part) else {
                        return ws_value_eq(part, raw_part);
                    };
                    let Some(ro) = as_output_text_part(raw_part) else {
                        return false;
                    };
                    ro.len() == 2
                        && ro
                            .get("text")
                            .is_some_and(|rt| nullable_ws_value_eq(po.get("text"), Some(rt)))
                })
        }
        (other, raw_other) => nullable_ws_value_eq(other, Some(raw_other)),
    }
}

fn ws_function_call_args_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    fn normalize(v: Option<&Value>) -> Cow<'_, Value> {
        match v {
            Some(val @ Value::String(s)) => {
                serde_json::from_str::<Value>(s).map_or(Cow::Borrowed(val), Cow::Owned)
            }
            Some(other) => Cow::Borrowed(other),
            None => Cow::Borrowed(&Value::Null),
        }
    }
    if let (Some(Value::String(sa)), Some(Value::String(sb))) = (a, b)
        && sa == sb
    {
        return true;
    }
    ws_value_eq(&normalize(a), &normalize(b))
}

enum WsItemKind<'a> {
    AssistantMessage(&'a Map<String, Value>),
    FunctionCall(&'a Map<String, Value>),
    CustomToolCall(&'a Map<String, Value>),
    Reasoning(&'a Map<String, Value>),
    Other,
}

fn classify_ws_item(value: &Value) -> WsItemKind<'_> {
    let Some(obj) = value.as_object() else {
        return WsItemKind::Other;
    };
    match obj.get("type").and_then(Value::as_str).unwrap_or("") {
        "message" if obj.get("role").and_then(Value::as_str) == Some("assistant") => {
            WsItemKind::AssistantMessage(obj)
        }
        "function_call" => WsItemKind::FunctionCall(obj),
        "custom_tool_call" => WsItemKind::CustomToolCall(obj),
        "reasoning" => WsItemKind::Reasoning(obj),
        _ => WsItemKind::Other,
    }
}

pub(super) fn comparable_ws_item_eq(a: &Value, b: &Value) -> bool {
    match (classify_ws_item(a), classify_ws_item(b)) {
        (WsItemKind::AssistantMessage(ao), WsItemKind::AssistantMessage(bo)) => {
            opt_ws_value_eq(ao.get("phase"), bo.get("phase"))
                && assistant_content_eq(ao.get("content"), bo.get("content"))
        }
        (WsItemKind::AssistantMessage(ao), WsItemKind::Other) => b
            .as_object()
            .is_some_and(|bo| assistant_message_eq_raw(ao, bo)),
        (WsItemKind::Other, WsItemKind::AssistantMessage(bo)) => a
            .as_object()
            .is_some_and(|ao| assistant_message_eq_raw(bo, ao)),
        (WsItemKind::FunctionCall(ao), WsItemKind::FunctionCall(bo)) => {
            nullable_ws_value_eq(ao.get("call_id"), bo.get("call_id"))
                && nullable_ws_value_eq(ao.get("name"), bo.get("name"))
                && ws_function_call_args_eq(ao.get("arguments"), bo.get("arguments"))
        }
        (WsItemKind::CustomToolCall(ao), WsItemKind::CustomToolCall(bo)) => {
            nullable_ws_value_eq(ao.get("call_id"), bo.get("call_id"))
                && nullable_ws_value_eq(ao.get("name"), bo.get("name"))
                && nullable_ws_value_eq(ao.get("input"), bo.get("input"))
        }
        (WsItemKind::Reasoning(ao), WsItemKind::Reasoning(bo)) => {
            opt_ws_value_eq(ao.get("summary"), bo.get("summary"))
                && opt_ws_value_eq(ao.get("encrypted_content"), bo.get("encrypted_content"))
        }
        (WsItemKind::Other, WsItemKind::Other) => ws_value_eq(a, b),
        _ => false,
    }
}

fn is_ws_invariant_ignored(key: &str) -> bool {
    matches!(key, "type" | "input" | "previous_response_id")
}

pub(super) fn ws_invariant_eq(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    let a_count = a.keys().filter(|k| !is_ws_invariant_ignored(k)).count();
    let b_count = b.keys().filter(|k| !is_ws_invariant_ignored(k)).count();
    if a_count != b_count {
        return false;
    }
    a.iter().all(|(k, av)| {
        if is_ws_invariant_ignored(k) {
            return true;
        }
        let Some(bv) = b.get(k) else {
            return false;
        };
        k == "max_output_tokens" || ws_value_eq(av, bv)
    })
}

fn incremental_delta(
    request: &Map<String, Value>,
    checkpoint: &WsCheckpointData<'_>,
) -> Option<Vec<Value>> {
    let input = request.get("input")?.as_array()?;
    let prev_input = checkpoint.request.get("input")?.as_array()?;
    let baseline_len = prev_input.len() + checkpoint.output.len();
    if input.len() <= baseline_len {
        return None;
    }
    if !ws_invariant_eq(request, checkpoint.request) {
        return None;
    }
    if !prev_input
        .iter()
        .chain(checkpoint.output.iter())
        .zip(input.iter())
        .all(|(base_item, item)| comparable_ws_item_eq(base_item, item))
    {
        return None;
    }
    Some(input[baseline_len..].to_vec())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn error_detail_ignores_null_top_level_error() {
        let frame = json!({
            "type": "response.failed",
            "error": null,
            "response": {
                "error": {
                    "code": "previous_response_not_found",
                    "message": "Response expired"
                }
            }
        });
        assert_eq!(
            error_detail(frame.as_object().unwrap()),
            (
                Some("Response expired".to_owned()),
                Some("previous_response_not_found".to_owned()),
            )
        );
    }

    #[test]
    fn to_ws_response_create_preserves_type_over_body() {
        let body = json!({
            "type": "custom.override",
            "model": "gpt-5.4",
            "stream": true,
            "stream_options": { "include_obfuscation": false },
            "background": false
        });
        let out = to_ws_response_create(body.as_object().unwrap().clone()).unwrap();
        assert_eq!(
            Value::Object(out),
            json!({
                "type": "response.create",
                "model": "gpt-5.4"
            })
        );
    }

    #[test]
    fn preserves_caller_previous_response_id_without_checkpointing() {
        let first = json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "First" }] });
        let second = json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Second" }] });
        let first_req = json!({
            "type": "response.create",
            "model": "gpt-5.4",
            "store": false,
            "input": [first.clone()]
        });
        let mut d1 = OpenResponsesContinuationDriver::new(
            "openai-responses",
            "OpenAI Responses",
            first_req.as_object().unwrap().clone(),
        );
        let c1 = d1.create(None).unwrap();
        d1.observe(
            &c1,
            r#"{"type":"response.created","response":{"id":"resp_1"}}"#,
        )
        .unwrap();
        let cp = match d1
            .observe(
                &c1,
                r#"{"type":"response.completed","response":{"id":"resp_1"}}"#,
            )
            .unwrap()
        {
            ChannelObservation::Completed {
                checkpoint: Some(cp),
                ..
            } => cp,
            _ => panic!("expected checkpoint"),
        };

        let caller_req = json!({
            "type": "response.create",
            "model": "gpt-5.4",
            "store": false,
            "input": [first.clone(), second.clone()],
            "previous_response_id": "resp_caller"
        });
        let mut caller = OpenResponsesContinuationDriver::new(
            "openai-responses",
            "OpenAI Responses",
            caller_req.as_object().unwrap().clone(),
        );
        for existing in [None, Some(&cp)] {
            let created = caller.create(existing).unwrap();
            assert_eq!(created.mode, ChannelMode::Full);
            assert_eq!(
                serde_json::from_str::<Value>(&created.message).unwrap(),
                caller_req
            );
        }

        let created = caller.create(Some(&cp)).unwrap();
        caller
            .observe(
                &created,
                r#"{"type":"response.created","response":{"id":"resp_2"}}"#,
            )
            .unwrap();
        assert!(matches!(
            caller
                .observe(
                    &created,
                    r#"{"type":"response.completed","response":{"id":"resp_2"}}"#,
                )
                .unwrap(),
            ChannelObservation::Completed {
                checkpoint: None,
                ..
            }
        ));

        let created = caller.create(Some(&cp)).unwrap();
        assert!(matches!(
            caller
                .observe(
                    &created,
                    r#"{"type":"error","error":{"code":"previous_response_not_found","message":"Missing response"}}"#,
                )
                .unwrap(),
            ChannelObservation::ProviderFailure { .. }
        ));

        // Omitted, null, and blank values keep normal checkpoint continuation.
        for extra in [None, Some(Value::Null), Some(json!("")), Some(json!("   "))] {
            let mut req = json!({
                "type": "response.create",
                "model": "gpt-5.4",
                "store": false,
                "input": [first.clone(), second.clone()]
            })
            .as_object()
            .unwrap()
            .clone();
            if let Some(val) = extra {
                req.insert("previous_response_id".into(), val);
            }
            let mut next =
                OpenResponsesContinuationDriver::new("openai-responses", "OpenAI Responses", req);
            let created = next.create(Some(&cp)).unwrap();
            assert_eq!(created.mode, ChannelMode::Incremental);
            assert_eq!(
                serde_json::from_str::<Value>(&created.message).unwrap(),
                json!({
                    "type": "response.create",
                    "model": "gpt-5.4",
                    "store": false,
                    "input": [second.clone()],
                    "previous_response_id": "resp_1"
                })
            );
        }
    }
}
