//! Anthropic message threads transport — port of `packages/ai/src/protocols/anthropic-threads.ts`.
//!
//! When a caller binds a [`Continuation`] in [`RunOptions`] and the model keeps threads
//! (`capabilities.message_threads`, defaulting to `true` on `api.anthropic.com`), the server holds
//! the conversation so follow-up requests send only new messages with
//! `thread: { "type": "continue", "previous_message_id": ... }` instead of replaying full history.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use bytes::Bytes;
use serde_json::{Map, Value, json};

use crate::api::CompiledRequest;
use crate::client::RunOptions;
use crate::error::{AiError, Result};
use crate::protocols::prepare::canonical_json;
use crate::schema::options::TimeoutConfig;
use crate::schema::request::Request;
use crate::transport::{ChannelCheckpoint, ContinuationAttempt, ExecutedResponse, RequestExecutor};

pub const BETA: &str = "message-threads-2026-08-12";
pub const PROTOCOL: &str = "anthropic-messages.thread.v1";
const VERSION: u64 = 1;

const RECREATE_CODES: &[&str] = &[
    "thread_already_continued",
    "thread_not_found",
    "thread_continue_in_flight",
    "thread_fingerprint_mismatch",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Create,
    Continue,
    None,
}

#[derive(Debug, Clone)]
struct CheckpointValue {
    id: String,
    fixed: String,
    messages: Vec<String>,
}

/// Whether Anthropic message threads should be active for `request` targeting `url`.
pub fn is_enabled(request: &Request, url: &str) -> bool {
    if let Some(explicit) = request.model.capabilities().message_threads {
        return explicit;
    }
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.eq_ignore_ascii_case("api.anthropic.com"))
        })
        .unwrap_or(false)
}

/// Whether `body` is eligible for message threads (has a `messages` array, no `context_management`,
/// and no `compaction` blocks).
pub fn is_body_eligible(body: &Map<String, Value>) -> bool {
    if body.contains_key("context_management") {
        return false;
    }
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return false;
    };
    !messages.iter().any(has_compaction)
}

/// Execute `compiled` using Anthropic message threads when eligible, falling back and recovering
/// automatically on server thread rejections.
pub async fn execute(
    request: &Request,
    compiled: CompiledRequest,
    executor: &RequestExecutor,
    timeouts: TimeoutConfig,
    options: &RunOptions,
) -> Result<(ExecutedResponse, Option<ThreadObserver>)> {
    let Some(continuation) = options.continuation.as_ref() else {
        let resp = executor
            .execute(compiled.http_request, timeouts, &options.middlewares)
            .await?;
        return Ok((resp, None));
    };

    if !is_enabled(request, &compiled.http_request.url) || !is_body_eligible(&compiled.body) {
        let resp = executor
            .execute(compiled.http_request, timeouts, &options.middlewares)
            .await?;
        return Ok((resp, None));
    }

    let attempt = continuation.start();
    if attempt.disabled() {
        let resp = executor
            .execute(compiled.http_request, timeouts, &options.middlewares)
            .await?;
        return Ok((resp, None));
    }

    let betas = beta_list(
        compiled
            .http_request
            .headers
            .get("anthropic-beta")
            .map(String::as_str),
    );
    let fixed = hash_text(&fixed_fields(
        &compiled.http_request.url,
        &betas,
        &compiled.body,
    ));
    let messages_val = compiled
        .body
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let message_hashes: Vec<String> = messages_val
        .iter()
        .map(|msg| hash_text(&canonical_json(&comparable(msg))))
        .collect();

    let previous = attempt.checkpoint().and_then(|cp| parse_checkpoint(&cp));
    let delta = previous
        .as_ref()
        .and_then(|prev| incremental(prev, &fixed, &message_hashes));

    let mut mode = if delta.is_some() {
        Mode::Continue
    } else {
        Mode::Create
    };

    loop {
        if mode == Mode::None {
            let resp = executor
                .execute(compiled.http_request, timeouts, &options.middlewares)
                .await?;
            return Ok((resp, None));
        }

        let body_map = match (mode, previous.as_ref(), delta) {
            (Mode::Continue, Some(prev), Some(offset)) => {
                let mut map = without_fixed(&compiled.body);
                map.insert(
                    "messages".into(),
                    Value::Array(messages_val[offset..].to_vec()),
                );
                map.insert(
                    "thread".into(),
                    json!({ "type": "continue", "previous_message_id": prev.id }),
                );
                map
            }
            _ => {
                let mut map = compiled.body.clone();
                map.insert("thread".into(), json!({ "type": "create" }));
                map
            }
        };

        let bytes = serde_json::to_vec(&Value::Object(body_map)).map_err(|err| {
            AiError::invalid_request(format!("Failed to serialize thread request body: {err}"))
        })?;

        let mut http_req = compiled.http_request.clone();
        let mut next_betas = betas.clone();
        next_betas.push(BETA.to_owned());
        http_req.set_header("anthropic-beta", next_betas.join(","));
        http_req.body = Some(Bytes::from(bytes));

        match executor
            .execute(http_req, timeouts, &options.middlewares)
            .await
        {
            Ok(resp) => {
                let observer = ThreadObserver::new(attempt, fixed, message_hashes);
                return Ok((resp, Some(observer)));
            }
            Err(err) => {
                let Some(next_mode) = recovery(mode, &err) else {
                    return Err(err);
                };
                if next_mode == Mode::None {
                    attempt.disable();
                }
                mode = next_mode;
            }
        }
    }
}

/// Observes raw SSE JSON events from an Anthropic stream, reconstructs the assistant message
/// as it will be replayed on the next turn, stages the checkpoint on `message_stop`, and commits
/// it only when [`Self::complete`] is called after the full stream finishes cleanly.
pub struct ThreadObserver {
    attempt: Arc<dyn ContinuationAttempt>,
    fixed: String,
    messages: Vec<String>,
    blocks: BTreeMap<usize, Map<String, Value>>,
    inputs: BTreeMap<usize, String>,
    signed: HashSet<usize>,
    message_id: Option<String>,
    invalid: bool,
}

impl ThreadObserver {
    fn new(attempt: Arc<dyn ContinuationAttempt>, fixed: String, messages: Vec<String>) -> Self {
        Self {
            attempt,
            fixed,
            messages,
            blocks: BTreeMap::new(),
            inputs: BTreeMap::new(),
            signed: HashSet::new(),
            message_id: None,
            invalid: false,
        }
    }

    pub fn observe(&mut self, event: &Value) {
        let Some(obj) = event.as_object() else {
            return;
        };
        let event_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let index = obj.get("index").and_then(Value::as_u64).map(|n| n as usize);

        match event_type {
            "message_start" => {
                if let Some(id) = obj
                    .get("message")
                    .and_then(Value::as_object)
                    .and_then(|m| m.get("id"))
                    .and_then(Value::as_str)
                {
                    self.message_id = Some(id.to_owned());
                }
            }
            "content_block_start" => {
                if let (Some(idx), Some(block)) =
                    (index, obj.get("content_block").and_then(Value::as_object))
                {
                    self.blocks.insert(idx, block.clone());
                }
            }
            "content_block_delta" => {
                if let (Some(idx), Some(delta)) =
                    (index, obj.get("delta").and_then(Value::as_object))
                    && let Some(block) = self.blocks.get_mut(&idx)
                {
                    match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text_delta" => {
                            if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                let existing =
                                    block.get("text").and_then(Value::as_str).unwrap_or("");
                                block.insert(
                                    "text".into(),
                                    Value::String(format!("{existing}{text}")),
                                );
                            }
                        }
                        "thinking_delta" => {
                            if let Some(thinking) = delta.get("thinking").and_then(Value::as_str) {
                                let existing =
                                    block.get("thinking").and_then(Value::as_str).unwrap_or("");
                                block.insert(
                                    "thinking".into(),
                                    Value::String(format!("{existing}{thinking}")),
                                );
                            }
                        }
                        "signature_delta" => {
                            if let Some(sig) = delta.get("signature").and_then(Value::as_str) {
                                let next = if self.signed.contains(&idx) {
                                    let existing = block
                                        .get("signature")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    format!("{existing}{sig}")
                                } else {
                                    sig.to_owned()
                                };
                                block.insert("signature".into(), Value::String(next));
                                self.signed.insert(idx);
                            }
                        }
                        "input_json_delta" => {
                            if let Some(partial) = delta.get("partial_json").and_then(Value::as_str)
                            {
                                self.inputs.entry(idx).or_default().push_str(partial);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "content_block_stop" => {
                if let Some(idx) = index
                    && let Some(block) = self.blocks.get_mut(&idx)
                    && let Some(raw_input) = self.inputs.get(&idx)
                    && !raw_input.is_empty()
                {
                    match serde_json::from_str::<Value>(raw_input) {
                        Ok(parsed) => {
                            block.insert("input".into(), parsed);
                        }
                        Err(_) => {
                            self.invalid = true;
                        }
                    }
                }
            }
            "message_stop" => {
                if self.invalid {
                    return;
                }
                let Some(id) = self.message_id.clone() else {
                    return;
                };
                let content: Vec<Value> =
                    self.blocks.values().cloned().map(Value::Object).collect();
                let reply_message = json!({
                    "role": "assistant",
                    "content": content,
                });
                let mut next_messages = self.messages.clone();
                next_messages.push(hash_text(&canonical_json(&comparable(&reply_message))));
                self.attempt.stage(ChannelCheckpoint {
                    protocol: PROTOCOL.to_owned(),
                    value: json!({
                        "version": VERSION,
                        "id": id,
                        "fixed": self.fixed,
                        "messages": next_messages,
                    }),
                });
            }
            _ => {}
        }
    }

    pub fn complete(&self) {
        self.attempt.complete();
    }
}

fn incremental(previous: &CheckpointValue, fixed: &str, messages: &[String]) -> Option<usize> {
    if previous.fixed != fixed {
        return None;
    }
    if messages.len() <= previous.messages.len() {
        return None;
    }
    if previous.messages != messages[..previous.messages.len()] {
        return None;
    }
    Some(previous.messages.len())
}

fn recovery(mode: Mode, error: &AiError) -> Option<Mode> {
    if mode == Mode::None {
        return None;
    }
    let code = thread_code(error);
    if let Some(code_str) = code.as_deref() {
        if RECREATE_CODES.contains(&code_str) {
            return Some(if mode == Mode::Continue {
                Mode::Create
            } else {
                Mode::None
            });
        }
        if code_str.starts_with("thread_") {
            return Some(Mode::None);
        }
    }
    if code.is_none() && error.status() == Some(400) {
        let combined = format!(
            "{} {}",
            error.message(),
            error.reason().body().unwrap_or("")
        );
        if combined.to_ascii_lowercase().contains("thread") {
            return Some(Mode::None);
        }
    }
    None
}

fn thread_code(error: &AiError) -> Option<String> {
    let raw = error.reason().body()?;
    let value: Value = serde_json::from_str(raw).ok()?;
    value
        .as_object()?
        .get("error")?
        .as_object()?
        .get("details")?
        .as_object()?
        .get("error_code")?
        .as_str()
        .map(str::to_owned)
}

fn parse_checkpoint(checkpoint: &ChannelCheckpoint) -> Option<CheckpointValue> {
    if checkpoint.protocol != PROTOCOL {
        return None;
    }
    let obj = checkpoint.value.as_object()?;
    if obj.get("version")?.as_u64()? != VERSION {
        return None;
    }
    let id = obj.get("id")?.as_str()?.to_owned();
    let fixed = obj.get("fixed")?.as_str()?.to_owned();
    let messages_arr = obj.get("messages")?.as_array()?;
    let mut messages = Vec::with_capacity(messages_arr.len());
    for item in messages_arr {
        messages.push(item.as_str()?.to_owned());
    }
    Some(CheckpointValue {
        id,
        fixed,
        messages,
    })
}

fn beta_list(header: Option<&str>) -> Vec<String> {
    header
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != BETA)
        .map(str::to_owned)
        .collect()
}

fn without_fixed(body: &Map<String, Value>) -> Map<String, Value> {
    body.iter()
        .filter(|(k, _)| !matches!(k.as_str(), "system" | "tools" | "messages"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn fixed_fields(url: &str, betas: &[String], body: &Map<String, Value>) -> String {
    let mut sorted_betas = betas.to_vec();
    sorted_betas.sort();

    let mut rest = Map::new();
    for (k, v) in body {
        match k.as_str() {
            "messages" | "max_tokens" => {}
            "system" => {
                let mapped = match v {
                    Value::Array(arr) => Value::Array(arr.iter().map(uncached).collect()),
                    other => other.clone(),
                };
                rest.insert(k.clone(), mapped);
            }
            "tools" => {
                let mapped = match v {
                    Value::Array(arr) => Value::Array(arr.iter().map(uncached).collect()),
                    other => other.clone(),
                };
                rest.insert(k.clone(), mapped);
            }
            _ => {
                rest.insert(k.clone(), v.clone());
            }
        }
    }

    canonical_json(&json!({
        "url": url,
        "betas": sorted_betas,
        "body": Value::Object(rest),
    }))
}

fn uncached(value: &Value) -> Value {
    let Some(obj) = value.as_object() else {
        return value.clone();
    };
    let mut out = Map::new();
    for (k, v) in obj {
        if k != "cache_control" {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

fn has_compaction(message: &Value) -> bool {
    message
        .as_object()
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks.iter().any(|b| {
                b.as_object()
                    .and_then(|o| o.get("type"))
                    .and_then(Value::as_str)
                    == Some("compaction")
            })
        })
}

fn comparable(message: &Value) -> Value {
    let Some(obj) = message.as_object() else {
        return message.clone();
    };
    let mut out = obj.clone();
    if let Some(content) = obj.get("content") {
        let normalized = match content {
            Value::String(s) => Value::Array(vec![json!({ "type": "text", "text": s })]),
            Value::Array(arr) => Value::Array(arr.iter().map(comparable_block).collect()),
            other => other.clone(),
        };
        out.insert("content".into(), normalized);
    }
    Value::Object(out)
}

fn comparable_block(block: &Value) -> Value {
    let Some(obj) = block.as_object() else {
        return block.clone();
    };
    match obj.get("type").and_then(Value::as_str).unwrap_or("") {
        "text" => {
            let mut out = Map::new();
            out.insert("type".into(), Value::String("text".into()));
            if let Some(t) = obj.get("text") {
                out.insert("text".into(), t.clone());
            }
            Value::Object(out)
        }
        "thinking" => {
            let mut out = Map::new();
            out.insert("type".into(), Value::String("thinking".into()));
            if let Some(t) = obj.get("thinking") {
                out.insert("thinking".into(), t.clone());
            }
            if let Some(s) = obj.get("signature") {
                out.insert("signature".into(), s.clone());
            }
            Value::Object(out)
        }
        "redacted_thinking" => {
            let mut out = Map::new();
            out.insert("type".into(), Value::String("redacted_thinking".into()));
            if let Some(d) = obj.get("data") {
                out.insert("data".into(), d.clone());
            }
            Value::Object(out)
        }
        "tool_use" | "server_tool_use" => {
            let mut out = Map::new();
            if let Some(t) = obj.get("type") {
                out.insert("type".into(), t.clone());
            }
            if let Some(id) = obj.get("id") {
                out.insert("id".into(), id.clone());
            }
            if let Some(name) = obj.get("name") {
                out.insert("name".into(), name.clone());
            }
            if let Some(input) = obj.get("input") {
                out.insert("input".into(), input.clone());
            }
            Value::Object(out)
        }
        "tool_result" => {
            let mut out = uncached(block).as_object().cloned().unwrap_or_default();
            if let Some(Value::Array(arr)) = out.get("content").cloned() {
                out.insert(
                    "content".into(),
                    Value::Array(arr.iter().map(comparable_block).collect()),
                );
            }
            Value::Object(out)
        }
        "tool_addition" => {
            let mut out = uncached(block).as_object().cloned().unwrap_or_default();
            if let Some(Value::Object(mut tool_obj)) = out.get("tool").cloned() {
                if let Some(def) = tool_obj.get("definition").cloned() {
                    tool_obj.insert("definition".into(), uncached(&def));
                }
                out.insert("tool".into(), Value::Object(tool_obj));
            }
            Value::Object(out)
        }
        _ => uncached(block),
    }
}

/// Deterministic dual 53-bit hash (matches TS `cyrb53` over UTF-16 code units).
fn hash_text(text: &str) -> String {
    format!(
        "{}:{}:{}",
        text.encode_utf16().count(),
        cyrb53(text, 0x9e37_79b9),
        cyrb53(text, 0x85eb_ca6b)
    )
}

fn cyrb53(text: &str, seed: u32) -> u64 {
    let mut h1: u32 = 0xdead_beef ^ seed;
    let mut h2: u32 = 0x41c6_ce57 ^ seed;
    for ch in text.encode_utf16() {
        let c = u32::from(ch);
        h1 = (h1 ^ c).wrapping_mul(2_654_435_761);
        h2 = (h2 ^ c).wrapping_mul(1_597_334_677);
    }
    h1 = (h1 ^ (h1 >> 16)).wrapping_mul(2_246_822_507)
        ^ (h2 ^ (h2 >> 13)).wrapping_mul(3_266_489_909);
    h2 = (h2 ^ (h2 >> 16)).wrapping_mul(2_246_822_507)
        ^ (h1 ^ (h1 >> 13)).wrapping_mul(3_266_489_909);
    (u64::from(h2 & 0x001f_ffff) << 32) | u64::from(h1)
}
