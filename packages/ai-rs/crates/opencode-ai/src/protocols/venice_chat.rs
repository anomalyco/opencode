//! Venice Chat Completions wire protocol (`POST /chat/completions`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/venice-chat.ts`: wraps OpenAI Chat with
//! `venice_parameters` (defaulting `include_venice_system_prompt: false`),
//! `reasoning` object lowering, `__ENCRYPTED_REASONING__` trailer stripping &
//! lossless replay, per-call and message-level `thought_signature` preservation,
//! and Venice string/issues stream error classification.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::{Api, LanguageProtocol};
use crate::classify::{ProviderFailureInput, classify_provider_failure};
use crate::error::{AiError, Result};
use crate::protocols::openai_chat::{self, LoweringHooks};
use crate::protocols::shared::{json_number_f64, sends_prompt_cache_key};
use crate::protocols::stream_driver::{JsonStreamMachine, drive_json_sse};
use crate::schema::events::{EventStream, ReasoningDeltaEvent, StreamEvent};
use crate::schema::messages::{AssistantContentPart, AssistantMessage};
use crate::schema::native_options::{VeniceOptions, deserialize_options};
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField, NativeMetadata};
use crate::schema::request::TextRequest;
use crate::transport::ExecutedResponse;
use crate::transport::sse::SseOptions;

const ADAPTER: &str = "venice-chat";
const MARKER: &str = "__ENCRYPTED_REASONING__";

pub fn default_compatibility() -> Compatibility {
    Compatibility {
        max_tokens_field: Some(MaxTokensField::MaxCompletionTokens),
        ..Compatibility::default()
    }
}

pub fn default_capabilities() -> Capabilities {
    Capabilities {
        affinity: Some(true),
        ..Capabilities::default()
    }
}

/// Venice Chat Completions protocol implementation.
pub struct VeniceChatProtocol;

/// Construct Venice's `chat-completions` [`Api`] handle.
pub fn api() -> Api {
    Api::language("chat-completions", Arc::new(VeniceChatProtocol)).with(|o| {
        o.capabilities = default_capabilities();
    })
}

impl LanguageProtocol for VeniceChatProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn media_support(&self) -> Option<crate::MediaSupport> {
        Some(crate::MediaSupport::CHAT)
    }

    fn path(&self) -> &'static str {
        "/chat/completions"
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        let opts: VeniceOptions = deserialize_options(&request.native_raw, "Venice")?;
        let reasoning_opt = request
            .native_raw
            .get("reasoning")
            .map(parse_reasoning)
            .transpose()?;
        let venice_parameters = request
            .native_raw
            .get("veniceParameters")
            .map(|v| {
                v.as_object().cloned().ok_or_else(|| {
                    AiError::invalid_request("Venice `veniceParameters` must be an object")
                })
            })
            .transpose()?;
        let response_format = request
            .native_raw
            .get("responseFormat")
            .map(|v| {
                v.as_object().cloned().ok_or_else(|| {
                    AiError::invalid_request("Venice `responseFormat` must be an object")
                })
            })
            .transpose()?;
        let assistant_transform = |source: &AssistantMessage, mut message: Map<String, Value>| {
            if message.get("role").and_then(Value::as_str) != Some("assistant") {
                return message;
            }
            let signature = source.content.iter().find_map(|part| {
                let native = match part {
                    AssistantContentPart::Text(p) => p.native.as_ref(),
                    AssistantContentPart::Reasoning(p) => p.native.as_ref(),
                    AssistantContentPart::ToolCall(p) => p.native.as_ref(),
                    _ => None,
                };
                native
                    .and_then(|m| m.get("venice"))
                    .and_then(|m| m.get("messageThoughtSignature"))
                    .and_then(Value::as_str)
            });
            let raw_encrypted = source.content.iter().find_map(|part| {
                let native = match part {
                    AssistantContentPart::Text(p) => p.native.as_ref(),
                    AssistantContentPart::Reasoning(p) => p.native.as_ref(),
                    AssistantContentPart::ToolCall(p) => p.native.as_ref(),
                    _ => None,
                };
                native
                    .and_then(|m| m.get("venice"))
                    .and_then(|m| m.get("encryptedReasoningContent"))
                    .and_then(Value::as_str)
            });
            if let Some(sig) = signature {
                message.insert("thought_signature".into(), Value::String(sig.to_owned()));
            }
            if let Some(raw) = raw_encrypted {
                message.insert("reasoning_content".into(), Value::String(raw.to_owned()));
            }
            let calls: Vec<_> = source
                .content
                .iter()
                .filter_map(|p| match p {
                    AssistantContentPart::ToolCall(c) => Some(c),
                    _ => None,
                })
                .collect();
            if let Some(Value::Array(wire_calls)) = message.get_mut("tool_calls") {
                for (index, wire) in wire_calls.iter_mut().enumerate() {
                    if let Some(call) = calls.get(index)
                        && let Some(sig) = call
                            .native
                            .as_ref()
                            .and_then(|m| m.get("venice"))
                            .and_then(|m| m.get("thoughtSignature"))
                            .and_then(Value::as_str)
                        && let Some(obj) = wire.as_object_mut()
                    {
                        obj.insert("thought_signature".into(), Value::String(sig.to_owned()));
                    }
                }
            }
            message
        };

        let mut body = openai_chat::encode_request_with_hooks(
            request,
            &LoweringHooks {
                enable_cache_control: true,
                assistant_transform: Some(&assistant_transform),
                ..LoweringHooks::default()
            },
        )?;

        body.remove("reasoning_effort");

        if let Some(max_ct) = opts
            .max_completion_tokens
            .or(opts.max_tokens)
            .or(request.max_tokens)
        {
            body.insert("max_completion_tokens".into(), Value::Number(max_ct.into()));
        }

        let reasoning = match (opts.reasoning_effort, reasoning_opt) {
            (None, None) => None,
            (None, Some(r)) => Some(r),
            (Some(effort), existing) => {
                let mut r = existing.unwrap_or_default();
                r.insert("effort".into(), Value::String(effort.as_str().to_owned()));
                Some(r)
            }
        };
        if let Some(r) = reasoning {
            body.insert("reasoning".into(), Value::Object(r));
        }

        // Match Venice SDK default: include_venice_system_prompt = false unless explicitly overridden.
        let mut vp = Map::new();
        let mut include_sys = false;
        if let Some(params) = venice_parameters {
            for (k, v) in params {
                if k == "includeVeniceSystemPrompt" {
                    if let Some(b) = v.as_bool() {
                        include_sys = b;
                    }
                } else {
                    vp.insert(camel_to_snake(&k), v);
                }
            }
        }
        vp.insert(
            "include_venice_system_prompt".into(),
            Value::Bool(include_sys),
        );
        body.insert("venice_parameters".into(), Value::Object(vp));

        if !sends_prompt_cache_key(request) {
            body.remove("prompt_cache_key");
        } else if let Some(key) = opts.prompt_cache_key {
            body.insert("prompt_cache_key".into(), Value::String(key));
        }
        if let Some(ret) = opts.prompt_cache_retention {
            body.insert("prompt_cache_retention".into(), Value::String(ret));
        }
        if let Some(p) = opts.parallel_tool_calls {
            body.insert("parallel_tool_calls".into(), Value::Bool(p));
        }
        if let Some(v) = opts.min_p.and_then(json_number_f64) {
            body.insert("min_p".into(), v);
        }
        if let Some(k) = request.top_k {
            body.insert("top_k".into(), Value::Number(k.into()));
        }
        if let Some(v) = opts.repetition_penalty.and_then(json_number_f64) {
            body.insert("repetition_penalty".into(), v);
        }
        if let Some(ids) = opts.stop_token_ids {
            body.insert(
                "stop_token_ids".into(),
                Value::Array(ids.into_iter().map(Value::from).collect()),
            );
        }
        if let Some(b) = opts.logprobs {
            body.insert("logprobs".into(), Value::Bool(b));
        }
        if let Some(v) = opts.top_logprobs {
            body.insert("top_logprobs".into(), Value::Number(v.into()));
        }
        if let Some(v) = opts.max_temp.and_then(json_number_f64) {
            body.insert("max_temp".into(), v);
        }
        if let Some(v) = opts.min_temp.and_then(json_number_f64) {
            body.insert("min_temp".into(), v);
        }
        if let Some(rf) = response_format {
            body.insert("response_format".into(), Value::Object(rf));
        }
        if let Some(u) = opts.user {
            body.insert("user".into(), Value::String(u));
        }

        Ok(body)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        let state = VeniceParserState {
            shared: openai_chat::ParserState::from_request(request),
            pending: String::new(),
            reasoning: String::new(),
            encrypted: false,
            signature: None,
            tools: BTreeMap::new(),
        };
        drive_json_sse(
            response.body,
            SseOptions {
                include_done: true,
                allowed_events: None,
            },
            state,
            request.include_raw,
        )
    }
}

impl JsonStreamMachine for VeniceParserState {
    fn step_json(&mut self, raw: &Value, raw_str: &str) -> Result<Vec<StreamEvent>> {
        self.step(raw, raw_str)
    }

    fn invalid_json(&self, raw_str: String, err: serde_json::Error) -> AiError {
        AiError::invalid_output(
            ADAPTER,
            format!("Invalid JSON in Venice Chat SSE chunk: {err}"),
            Some(raw_str),
        )
    }

    fn finish(&mut self) -> Result<Vec<StreamEvent>> {
        self.finalize()
    }
}

struct VeniceParserState {
    shared: openai_chat::ParserState,
    pending: String,
    reasoning: String,
    encrypted: bool,
    signature: Option<String>,
    tools: BTreeMap<String, String>,
}

impl VeniceParserState {
    fn step(&mut self, raw: &Value, raw_str: &str) -> Result<Vec<StreamEvent>> {
        if let Some(obj) = raw.as_object()
            && let Some(err_str) = obj.get("error").and_then(Value::as_str)
        {
            let mut parts = vec![err_str.to_owned()];
            if let Some(issues) = obj.get("issues").and_then(Value::as_array) {
                for issue in issues {
                    if let Some(io) = issue.as_object()
                        && let Some(msg) = io.get("message").and_then(Value::as_str)
                    {
                        let prefix = io
                            .get("path")
                            .and_then(Value::as_array)
                            .filter(|p| !p.is_empty())
                            .map(|p| {
                                let joined: Vec<String> = p
                                    .iter()
                                    .filter_map(|v| {
                                        v.as_str()
                                            .map(str::to_owned)
                                            .or_else(|| v.as_u64().map(|n| n.to_string()))
                                    })
                                    .collect();
                                format!("{}: ", joined.join("."))
                            })
                            .unwrap_or_default();
                        parts.push(format!("{prefix}{msg}"));
                    }
                }
            }
            return Err(classify_provider_failure(ProviderFailureInput {
                message: parts.join("; "),
                status: None,
                raw_body: Some(raw_str.to_owned()),
                data: None,
                http: None,
                retry_after_ms: None,
                rate_limit: None,
            }));
        }

        let mut normalized = raw.clone();
        let delta_copy = raw
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("delta"))
            .and_then(Value::as_object)
            .cloned();

        let scalar = delta_copy
            .as_ref()
            .and_then(|d| d.get("reasoning_content"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let combined = format!("{}{scalar}", self.pending);
        let marker_pos = combined.find(MARKER);
        let pending_len = if marker_pos.is_some() || self.encrypted {
            0
        } else {
            let max_len = combined.len().min(MARKER.len() - 1);
            (1..=max_len)
                .rev()
                .find(|&len| combined.ends_with(&MARKER[..len]))
                .unwrap_or(0)
        };
        let visible = if self.encrypted {
            ""
        } else if let Some(pos) = marker_pos {
            &combined[..pos]
        } else {
            &combined[..combined.len() - pending_len]
        };

        if let Some(choice0) = normalized
            .get_mut("choices")
            .and_then(Value::as_array_mut)
            .and_then(|a| a.first_mut())
            .and_then(Value::as_object_mut)
            && let Some(delta) = choice0.get_mut("delta").and_then(Value::as_object_mut)
        {
            if visible.is_empty() {
                delta.remove("reasoning_content");
            } else {
                delta.insert(
                    "reasoning_content".into(),
                    Value::String(visible.to_owned()),
                );
            }
            if marker_pos.is_some() && delta.get("reasoning_details").is_none_or(Value::is_null) {
                delta.insert("reasoning_details".into(), Value::Array(Vec::new()));
            }
        }

        let events = self.shared.step(&normalized, raw_str)?;

        if let Some(delta) = &delta_copy {
            if let Some(sig) = delta.get("thought_signature").and_then(Value::as_str) {
                self.signature = Some(sig.to_owned());
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for call in tool_calls {
                    let Some(co) = call.as_object() else {
                        continue;
                    };
                    let Some(sig) = co
                        .get("thought_signature")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let index = co
                        .get("index")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .or_else(|| self.shared.latest_tool_index());
                    let id = co
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .or_else(|| index.and_then(|idx| self.shared.tool_id_at(idx)));
                    if let Some(id) = id {
                        self.tools.insert(id.to_owned(), sig.to_owned());
                    }
                }
            }
        }

        self.pending = if pending_len > 0 {
            combined[combined.len() - pending_len..].to_owned()
        } else {
            String::new()
        };
        self.reasoning.push_str(scalar);
        if marker_pos.is_some() {
            self.encrypted = true;
        }

        Ok(events)
    }

    fn finalize(&mut self) -> Result<Vec<StreamEvent>> {
        let events = self.shared.finalize()?;
        let mut out = Vec::with_capacity(events.len() + 1);
        for event in events {
            match event {
                StreamEvent::ReasoningEnd(mut ev) => {
                    if !self.pending.is_empty() {
                        out.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                            id: ev.id.clone(),
                            text: std::mem::take(&mut self.pending),
                            native: None,
                        }));
                    }
                    attach_venice_meta(
                        &mut ev.native,
                        self.signature.as_deref(),
                        None,
                        self.encrypted.then_some(self.reasoning.as_str()),
                    );
                    out.push(StreamEvent::ReasoningEnd(ev));
                }
                StreamEvent::TextEnd(mut ev) => {
                    attach_venice_meta(&mut ev.native, self.signature.as_deref(), None, None);
                    out.push(StreamEvent::TextEnd(ev));
                }
                StreamEvent::ToolInputEnd(mut ev) => {
                    let sig = self.tools.get(&ev.id).map(String::as_str);
                    attach_venice_meta(&mut ev.native, self.signature.as_deref(), sig, None);
                    out.push(StreamEvent::ToolInputEnd(ev));
                }
                StreamEvent::ToolCall(mut ev) => {
                    let sig = self.tools.get(&ev.id).map(String::as_str);
                    attach_venice_meta(&mut ev.native, self.signature.as_deref(), sig, None);
                    out.push(StreamEvent::ToolCall(ev));
                }
                other => out.push(other),
            }
        }
        Ok(out)
    }
}

fn attach_venice_meta(
    target: &mut Option<NativeMetadata>,
    message_sig: Option<&str>,
    tool_sig: Option<&str>,
    encrypted_reasoning: Option<&str>,
) {
    if message_sig.is_none() && tool_sig.is_none() && encrypted_reasoning.is_none() {
        return;
    }
    let meta = target.get_or_insert_with(NativeMetadata::new);
    let venice = meta.entry("venice".into()).or_default();
    if let Some(sig) = message_sig {
        venice.insert(
            "messageThoughtSignature".into(),
            Value::String(sig.to_owned()),
        );
    }
    if let Some(sig) = tool_sig {
        venice.insert("thoughtSignature".into(), Value::String(sig.to_owned()));
    }
    if let Some(enc) = encrypted_reasoning {
        venice.insert(
            "encryptedReasoningContent".into(),
            Value::String(enc.to_owned()),
        );
    }
}

fn camel_to_snake(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        if ch.is_ascii_uppercase() {
            out.push('_');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn parse_reasoning(v: &Value) -> Result<Map<String, Value>> {
    let obj = v
        .as_object()
        .ok_or_else(|| AiError::invalid_request("Venice `reasoning` must be an object"))?;
    let mut out = Map::new();
    if let Some(e) = obj.get("effort") {
        let s = e.as_str().ok_or_else(|| {
            AiError::invalid_request("Venice `reasoning.effort` must be a string")
        })?;
        out.insert("effort".into(), Value::String(s.to_owned()));
    }
    if let Some(en) = obj.get("enabled") {
        let b = en.as_bool().ok_or_else(|| {
            AiError::invalid_request("Venice `reasoning.enabled` must be a boolean")
        })?;
        out.insert("enabled".into(), Value::Bool(b));
    }
    if let Some(s) = obj.get("summary") {
        let s = s.as_str().ok_or_else(|| {
            AiError::invalid_request("Venice `reasoning.summary` must be a string")
        })?;
        out.insert("summary".into(), Value::String(s.to_owned()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::Venice;
    use crate::schema::options::CachePolicy;

    #[test]
    fn forwards_typed_prompt_cache_key_unless_cache_disabled() {
        let model = Venice::from_env().api_key("fixture").model("qwen3-6-27b");

        let req = TextRequest::prompt(model.clone(), "Hello")
            .affinity("session-123")
            .native(VeniceOptions::new().prompt_cache_key("explicit-key"));
        let body = crate::client::compile_request_standalone(&req)
            .expect("compiled")
            .body;
        assert_eq!(
            body.get("prompt_cache_key").and_then(Value::as_str),
            Some("explicit-key")
        );

        let disabled = TextRequest::prompt(model, "Hello")
            .cache(CachePolicy::None)
            .native(VeniceOptions::new().prompt_cache_key("explicit-key"));
        let body = crate::client::compile_request_standalone(&disabled)
            .expect("compiled")
            .body;
        assert!(body.get("prompt_cache_key").is_none());
    }

    #[test]
    fn encrypted_marker_replaces_null_reasoning_details_with_empty_array() {
        let model = Venice::from_env().api_key("fixture").model("qwen3-6-27b");
        let req = TextRequest::prompt(model, "Hello");
        let mut state = VeniceParserState {
            shared: openai_chat::ParserState::from_request(&req),
            pending: String::new(),
            reasoning: String::new(),
            encrypted: false,
            signature: None,
            tools: BTreeMap::new(),
        };
        let chunk = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "reasoning_content": "__ENCRYPTED_REASONING__opaque",
                    "reasoning_details": null,
                    "content": "hi"
                },
                "finish_reason": "stop"
            }]
        });
        let mut events = state.step(&chunk, &chunk.to_string()).unwrap();
        events.extend(state.finalize().unwrap());
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::ReasoningStart(_))),
            "expected ReasoningStart for opaque-only reasoning with null reasoning_details, got {events:?}"
        );
    }
}
