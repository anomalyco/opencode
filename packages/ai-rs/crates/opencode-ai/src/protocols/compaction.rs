//! OpenAI Responses compaction:
//! - Explicit endpoint compaction (`POST /responses/compact`), port of `responses-compaction.ts`
//! - Streamed checkpoint trigger compaction (`compaction_trigger`), port of `responses-checkpoint.ts`

use std::collections::BTreeMap;
#[cfg(feature = "openai-responses")]
use std::collections::HashMap;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{Map, Value, json};

#[cfg(feature = "openai-responses")]
use crate::api::ApiImpl;
use crate::api::CompactionProtocol;
use crate::classify::reported_code;
use crate::error::{AiError, AiErrorReason, HttpContext, Result};
#[cfg(feature = "xai")]
use crate::protocols::open_responses::{self, ProviderAdapter};
#[cfg(feature = "openai-responses")]
use crate::protocols::openai_responses::{
    PATH, PERSISTENT_ITEMS, encode_openai_responses_body, lower_conversation,
    lower_openai_tool_entry, map_usage, persistent_reasoning_deadline, provider_failure,
    resolve_freeform_tools, resolve_options,
};
#[cfg(feature = "openai-responses")]
use crate::protocols::shared::mint_item_id;
use crate::protocols::shared::{
    apply_openai_request_ttl, fold_tool_updates, join_url, prompt_cache_key, strip_effort_updates,
};
#[cfg(feature = "openai-responses")]
use crate::schema::events::CompactionCheckpointResponse;
use crate::schema::events::{CompactionResponse, Usage};
use crate::schema::media::MediaAsset;
use crate::schema::messages::{
    AssistantContentPart, AssistantMessage, CompactionPart, MediaPart, Message, MessagePhase,
    ReasoningPart, TextPart, UserContentPart, UserMessage,
};
use crate::schema::options::{CachePolicy, deep_merge_json, format_cache_ttl};
use crate::schema::request::Request;
#[cfg(feature = "openai-responses")]
use crate::transport::WebSocketOptions;
#[cfg(feature = "openai-responses")]
use crate::transport::sse::{SseOptions, SseStream};
#[cfg(feature = "openai-responses")]
use crate::transport::websocket::{FrameStream, WebSocketChannelExchange, WebSocketSource};
use crate::transport::{BoxFuture, HttpMiddleware, HttpRequest, RequestExecutor};

/// Allowed top-level wire keys on `POST /responses/compact` before lowered `ProviderOptions` keys.
const COMPACT_ALLOWED_KEYS: &[&str] = &[
    "model",
    "input",
    "instructions",
    "previous_response_id",
    "service_tier",
    "reasoning",
    "text",
    "include",
    "parallel_tool_calls",
    "tools",
    "prompt_cache_key",
    "prompt_cache_retention",
    "prompt_cache_options",
];

/// Compaction implementation for OpenAI Responses (`/responses/compact` + `compaction_trigger`).
#[cfg(feature = "openai-responses")]
pub struct OpenAiResponsesCompaction;

#[cfg(feature = "openai-responses")]
impl CompactionProtocol for OpenAiResponsesCompaction {
    fn supports_endpoint(&self) -> bool {
        true
    }

    fn supports_trigger(&self) -> bool {
        true
    }

    fn compact_endpoint<'a>(
        &'a self,
        request: &'a Request,
        executor: &'a RequestExecutor,
        middlewares: &'a [Arc<dyn HttpMiddleware>],
    ) -> BoxFuture<'a, Result<CompactionResponse>> {
        Box::pin(execute_endpoint_compaction(request, executor, middlewares))
    }

    fn compact_trigger<'a>(
        &'a self,
        request: &'a Request,
        executor: &'a RequestExecutor,
        middlewares: &'a [Arc<dyn HttpMiddleware>],
        websocket: Option<(&'a WebSocketSource, &'a WebSocketOptions)>,
    ) -> BoxFuture<'a, Result<CompactionCheckpointResponse>> {
        Box::pin(execute_trigger_compaction(
            request,
            executor,
            middlewares,
            websocket,
        ))
    }
}

/// Endpoint-only compaction for OpenAI Responses hosts without `compaction_trigger` (e.g. Azure).
#[cfg(feature = "azure")]
pub(crate) struct OpenAiResponsesEndpointCompaction;

#[cfg(feature = "azure")]
impl CompactionProtocol for OpenAiResponsesEndpointCompaction {
    fn supports_endpoint(&self) -> bool {
        true
    }

    fn compact_endpoint<'a>(
        &'a self,
        request: &'a Request,
        executor: &'a RequestExecutor,
        middlewares: &'a [Arc<dyn HttpMiddleware>],
    ) -> BoxFuture<'a, Result<CompactionResponse>> {
        Box::pin(execute_endpoint_compaction(request, executor, middlewares))
    }
}

/// Endpoint-only compaction for Open Responses adapters without `compaction_trigger` (e.g. xAI).
#[cfg(feature = "xai")]
pub(crate) struct OpenResponsesEndpointCompaction {
    adapter: Arc<dyn ProviderAdapter>,
}

#[cfg(feature = "xai")]
impl OpenResponsesEndpointCompaction {
    pub(crate) fn new(adapter: Arc<dyn ProviderAdapter>) -> Self {
        Self { adapter }
    }
}

#[cfg(feature = "xai")]
impl CompactionProtocol for OpenResponsesEndpointCompaction {
    fn supports_endpoint(&self) -> bool {
        true
    }

    fn compact_endpoint<'a>(
        &'a self,
        request: &'a Request,
        executor: &'a RequestExecutor,
        middlewares: &'a [Arc<dyn HttpMiddleware>],
    ) -> BoxFuture<'a, Result<CompactionResponse>> {
        Box::pin(execute_open_responses_endpoint_compaction(
            self.adapter.as_ref(),
            request,
            executor,
            middlewares,
        ))
    }
}

// =============================================================================
// Endpoint compaction (`POST /responses/compact`)
// =============================================================================

#[cfg(feature = "xai")]
async fn execute_open_responses_endpoint_compaction(
    adapter: &dyn ProviderAdapter,
    request: &Request,
    executor: &RequestExecutor,
    middlewares: &[Arc<dyn HttpMiddleware>],
) -> Result<CompactionResponse> {
    let base_url = require_base_url(request)?;

    // Standalone `/compact` rejects effort updates and keeps every tool in top-level `tools`.
    let folded = fold_tool_updates(strip_effort_updates(request));
    let input = open_responses::lower_conversation_with_adapter(&folded, adapter)?;
    let options = open_responses::resolve_options(&request.native);
    let lowered_tools = if folded.tools.is_empty() {
        Vec::new()
    } else {
        open_responses::lower_tools_with_adapter(&folded, adapter)?
    };

    let mut candidate = Map::new();
    candidate.insert(
        "model".into(),
        Value::String(request.model.id().as_str().to_owned()),
    );
    candidate.insert("input".into(), Value::Array(input));
    if let Some(tier) = options.service_tier {
        candidate.insert("service_tier".into(), Value::String(tier));
    }
    if options.reasoning_effort.is_some() || options.reasoning_summary.is_some() {
        let mut reasoning = Map::new();
        if let Some(effort) = options.reasoning_effort {
            reasoning.insert("effort".into(), Value::String(effort));
        }
        if let Some(summary) = options.reasoning_summary {
            reasoning.insert("summary".into(), Value::String(summary));
        }
        candidate.insert("reasoning".into(), Value::Object(reasoning));
    }
    if let Some(verbosity) = options.text_verbosity {
        candidate.insert("text".into(), json!({ "verbosity": verbosity }));
    }
    if let Some(include) = options.include {
        candidate.insert(
            "include".into(),
            Value::Array(include.into_iter().map(Value::String).collect()),
        );
    }
    let parallel = options.parallel_tool_calls.or_else(|| {
        request
            .tool_choice
            .as_ref()
            .and_then(|tc| tc.parallel_tool_use_disabled())
            .map(|disabled| !disabled)
    });
    if let Some(p) = parallel {
        candidate.insert("parallel_tool_calls".into(), Value::Bool(p));
    }
    if !lowered_tools.is_empty() {
        candidate.insert("tools".into(), Value::Array(lowered_tools));
    }
    if let Some(cache_key) = prompt_cache_key(request) {
        candidate.insert("prompt_cache_key".into(), Value::String(cache_key));
    }
    let ttl = request
        .cache
        .as_ref()
        .and_then(CachePolicy::ttl)
        .map(format_cache_ttl);
    apply_openai_request_ttl(ttl.as_deref(), &mut candidate);

    send_endpoint_compaction(
        request,
        base_url,
        open_responses::PATH,
        candidate,
        open_responses::map_compaction_usage,
        executor,
        middlewares,
    )
    .await
}

fn require_base_url(request: &Request) -> Result<&str> {
    request.model.base_url().ok_or_else(|| {
        AiError::invalid_request(format!(
            "{}/{} needs a base_url",
            request.model.provider(),
            request.model.api().name()
        ))
    })
}

#[cfg(feature = "openai-responses")]
async fn execute_endpoint_compaction(
    request: &Request,
    executor: &RequestExecutor,
    middlewares: &[Arc<dyn HttpMiddleware>],
) -> Result<CompactionResponse> {
    let base_url = require_base_url(request)?;

    // Standalone `/compact` rejects effort updates and keeps every tool in top-level `tools`.
    let persistent = persistent_reasoning_deadline(&request.native)?;
    let folded = fold_tool_updates(strip_effort_updates(request));
    let custom = resolve_freeform_tools(&folded);
    let mut input = lower_conversation(&folded, true, false, &custom)?;
    if persistent.is_none() {
        input.retain(|item| {
            !item
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|ty| PERSISTENT_ITEMS.contains(&ty))
        });
    }
    let options = resolve_options(&request.native);

    let mut lowered_tools =
        Vec::with_capacity(folded.tools.len() + usize::from(persistent.is_some()));
    for entry in &folded.tools {
        lowered_tools.push(lower_openai_tool_entry(entry, &custom)?);
    }
    if persistent.is_some() {
        lowered_tools.push(json!({ "type": "clock" }));
    }

    let mut candidate = Map::new();
    candidate.insert(
        "model".into(),
        Value::String(request.model.id().as_str().to_owned()),
    );
    candidate.insert("input".into(), Value::Array(input));
    if let Some(tier) = &options.service_tier {
        candidate.insert("service_tier".into(), Value::String(tier.clone()));
    }
    let mut reasoning = Map::new();
    if persistent.is_none()
        && let Some(effort) = &options.reasoning_effort
    {
        reasoning.insert("effort".into(), Value::String(effort.as_str().to_owned()));
    }
    if let Some(summary) = &options.reasoning_summary {
        reasoning.insert("summary".into(), Value::String(summary.clone()));
    }
    if let Some(deadline) = &persistent {
        reasoning.insert(
            "experimental".into(),
            json!({ "persistent": { "deadline": deadline } }),
        );
    }
    if !reasoning.is_empty() {
        candidate.insert("reasoning".into(), Value::Object(reasoning));
    }
    if let Some(verbosity) = &options.text_verbosity {
        candidate.insert("text".into(), json!({ "verbosity": verbosity }));
    }
    if let Some(include) = &options.include {
        candidate.insert(
            "include".into(),
            Value::Array(include.iter().map(|s| Value::String(s.clone())).collect()),
        );
    }
    let parallel = options.parallel_tool_calls.or_else(|| {
        request
            .tool_choice
            .as_ref()
            .and_then(|tc| tc.parallel_tool_use_disabled())
            .map(|disabled| !disabled)
    });
    if let Some(p) = parallel {
        candidate.insert("parallel_tool_calls".into(), Value::Bool(p));
    }
    if !lowered_tools.is_empty() {
        candidate.insert("tools".into(), Value::Array(lowered_tools));
    }
    if let Some(cache_key) = prompt_cache_key(request) {
        candidate.insert("prompt_cache_key".into(), Value::String(cache_key));
    }
    let ttl = request
        .cache
        .as_ref()
        .and_then(CachePolicy::ttl)
        .map(format_cache_ttl);
    apply_openai_request_ttl(ttl.as_deref(), &mut candidate);

    send_endpoint_compaction(
        request,
        base_url,
        PATH,
        candidate,
        |raw, key| map_usage(raw, key, &[None]),
        executor,
        middlewares,
    )
    .await
}

async fn send_endpoint_compaction(
    request: &Request,
    base_url: &str,
    default_path: &str,
    mut candidate: Map<String, Value>,
    map_usage_fn: fn(Option<&Value>, &str) -> Option<Usage>,
    executor: &RequestExecutor,
    middlewares: &[Arc<dyn HttpMiddleware>],
) -> Result<CompactionResponse> {
    // Filter to the `/compact` contract keys and validate before applying the caller's `http.body` overlay.
    let mut final_body = Map::new();
    for &key in COMPACT_ALLOWED_KEYS {
        if let Some(val) = candidate.remove(key) {
            final_body.insert(key.to_owned(), val);
        }
    }
    validate_compact_request_body(&final_body)?;

    let merged_http = request.model.http().merge(&request.http);
    if let Some(overlay) = merged_http.body_object()? {
        // Shared generation/compaction requests often carry `stream` or `store` in `http.body`,
        // which `/compact` rejects.
        let filtered: Map<String, Value> = overlay
            .iter()
            .filter(|(k, _)| k.as_str() != "stream" && k.as_str() != "store")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !filtered.is_empty() {
            deep_merge_json(&mut final_body, filtered);
        }
    }

    let base_path = request
        .model
        .api()
        .overrides
        .path
        .as_deref()
        .unwrap_or(default_path);
    let compact_path = format!("{}/compact", base_path.trim_end_matches('/'));
    let mut query = request.model.query().clone();
    query.extend(
        merged_http
            .query
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    let url = join_url(base_url, &compact_path, &query)?;

    let bytes = serde_json::to_vec(&final_body).map_err(|err| {
        AiError::invalid_request(format!("Failed to serialize compaction body: {err}"))
    })?;

    let mut http_req = HttpRequest::new("POST", url.clone());
    http_req.set_header("content-type", "application/json");
    for (k, v) in request.model.headers() {
        http_req.set_header(k.clone(), v.clone());
    }
    for (auth_header, auth_value) in request
        .model
        .auth()
        .resolve_async(request.model.provider(), request.api_key.as_ref())
        .await?
    {
        http_req.set_header(auth_header, auth_value);
    }
    for (k, v) in &merged_http.headers {
        http_req.set_header(k.clone(), v.clone());
    }
    http_req.body = Some(Bytes::from(bytes));
    request
        .model
        .auth()
        .apply_custom(&mut http_req, request.api_key.as_ref())?;

    let timeouts = merged_http.timeout.unwrap_or_default();
    let executed = executor.execute(http_req, timeouts, middlewares).await?;
    let http_ctx = HttpContext {
        url,
        status: executed.status,
        headers: executed.headers.clone(),
    };

    let mut raw_bytes = Vec::new();
    let mut body_stream = executed.body;
    while let Some(chunk) = body_stream.next().await {
        raw_bytes.extend_from_slice(&chunk?);
    }
    let text = String::from_utf8_lossy(&raw_bytes).into_owned();

    let invalid = |msg: &str| {
        let code = reported_code(Some(&text), Some(&http_ctx));
        AiError::new(
            AiErrorReason::InvalidOutput {
                route: Some(request.model.api().name().to_owned()),
            },
            msg.to_owned(),
        )
        .with_body(Some(text.clone()))
        .with_http(Some(http_ctx.clone()))
        .with_code(code)
    };

    let parsed: Value =
        serde_json::from_str(&text).map_err(|_| invalid("Invalid compaction response"))?;
    let Some(obj) = parsed.as_object() else {
        return Err(invalid("Invalid compaction response"));
    };
    if obj.get("object").and_then(Value::as_str) != Some("response.compaction") {
        return Err(invalid("Invalid compaction response"));
    }
    let Some(output_arr) = obj.get("output").and_then(Value::as_array) else {
        return Err(invalid("Invalid compaction response"));
    };

    let mut has_checkpoint = false;
    let mut replacement = Vec::new();
    let key = request.model.metadata_key();

    for item in output_arr {
        let Some(item_obj) = item.as_object() else {
            return Err(invalid("Invalid compaction response"));
        };
        let Some(item_type) = item_obj.get("type").and_then(Value::as_str) else {
            return Err(invalid("Invalid compaction response"));
        };
        match item_type {
            "compaction" => {
                let Some(enc) = item_obj.get("encrypted_content").and_then(Value::as_str) else {
                    return Err(invalid("Invalid compaction response"));
                };
                let id = match item_obj.get("id") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(_) => return Err(invalid("Invalid compaction response")),
                };
                has_checkpoint = true;
                replacement.push(Message::assistant_parts([
                    AssistantContentPart::Compaction(CompactionPart::encrypted(
                        request.model.provider(),
                        id,
                        enc,
                    )),
                ]));
            }
            "reasoning" => {
                let id = match item_obj.get("id") {
                    None => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(_) => return Err(invalid("Invalid compaction response")),
                };
                let encrypted = match item_obj.get("encrypted_content") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(_) => return Err(invalid("Invalid compaction response")),
                };
                let Some(summary_arr) = item_obj.get("summary").and_then(Value::as_array) else {
                    return Err(invalid("Invalid compaction response"));
                };
                let mut summaries = Vec::with_capacity(summary_arr.len());
                for s in summary_arr {
                    let Some(so) = s.as_object() else {
                        return Err(invalid("Invalid compaction response"));
                    };
                    if so.get("type").and_then(Value::as_str) != Some("summary_text") {
                        return Err(invalid("Invalid compaction response"));
                    }
                    let Some(t) = so.get("text").and_then(Value::as_str) else {
                        return Err(invalid("Invalid compaction response"));
                    };
                    summaries.push(t.to_owned());
                }
                if summaries.is_empty() {
                    summaries.push(String::new());
                }
                let mut parts = Vec::with_capacity(summaries.len());
                for text_val in summaries {
                    let mut fields = Map::new();
                    if let Some(ref item_id) = id {
                        fields.insert("itemId".into(), Value::String(item_id.clone()));
                    }
                    if let Some(ref enc) = encrypted {
                        fields.insert(
                            "reasoningEncryptedContent".into(),
                            Value::String(enc.clone()),
                        );
                    }
                    let mut native = BTreeMap::new();
                    native.insert(key.to_owned(), fields);
                    parts.push(AssistantContentPart::Reasoning(
                        ReasoningPart::new(text_val).native(native),
                    ));
                }
                replacement.push(Message::assistant_parts(parts));
            }
            "message" => {
                let role = item_obj
                    .get("role")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("Invalid compaction response"))?;
                let id = match item_obj.get("id") {
                    None => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(_) => return Err(invalid("Invalid compaction response")),
                };
                let status = match item_obj.get("status") {
                    None => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(_) => return Err(invalid("Invalid compaction response")),
                };
                // Intentionally strict MessagePhase decoding (`commentary` | `final_answer` | null).
                let phase: Option<Option<MessagePhase>> = match item_obj.get("phase") {
                    None => None,
                    Some(Value::Null) => Some(None),
                    Some(v) => {
                        let p: MessagePhase = serde_json::from_value(v.clone())
                            .map_err(|_| invalid("Invalid compaction response"))?;
                        Some(Some(p))
                    }
                };

                if role == "developer" {
                    // System prompt echoed back as developer message; next request leads with its own.
                    continue;
                }

                let mut msg_fields = Map::new();
                if let Some(item_id) = id {
                    msg_fields.insert("itemId".into(), Value::String(item_id));
                }
                msg_fields.insert("type".into(), Value::String("message".into()));
                if let Some(st) = status {
                    msg_fields.insert("status".into(), Value::String(st));
                }
                if let Some(p) = phase {
                    match p {
                        Some(mp) => {
                            msg_fields
                                .insert("phase".into(), Value::String(mp.as_str().to_owned()));
                        }
                        None => {
                            msg_fields.insert("phase".into(), Value::Null);
                        }
                    }
                }
                let mut msg_native = BTreeMap::new();
                msg_native.insert(key.to_owned(), msg_fields);

                let Some(content_arr) = item_obj.get("content").and_then(Value::as_array) else {
                    return Err(invalid("Invalid compaction response"));
                };
                if content_arr.is_empty() {
                    return Err(invalid("Invalid compaction response"));
                }

                match role {
                    "user" => {
                        let mut parts = Vec::with_capacity(content_arr.len());
                        for p in content_arr {
                            let Some(po) = p.as_object() else {
                                return Err(invalid("Invalid compaction response"));
                            };
                            match po.get("type").and_then(Value::as_str) {
                                Some("input_text" | "output_text") => {
                                    let Some(t) = po.get("text").and_then(Value::as_str) else {
                                        return Err(invalid("Invalid compaction response"));
                                    };
                                    parts.push(UserContentPart::Text(TextPart::new(t)));
                                }
                                Some("input_image") => {
                                    let Some(img_url) = po.get("image_url").and_then(Value::as_str)
                                    else {
                                        return Err(invalid("Invalid compaction response"));
                                    };
                                    let detail = match po.get("detail") {
                                        None => None,
                                        Some(Value::String(s)) => Some(s.clone()),
                                        Some(_) => {
                                            return Err(invalid("Invalid compaction response"));
                                        }
                                    };
                                    let mut media_part =
                                        MediaPart::new(replay_media(img_url, "image/*"));
                                    if let Some(d) = detail {
                                        let mut m = Map::new();
                                        m.insert("detail".into(), Value::String(d));
                                        let mut nat = BTreeMap::new();
                                        nat.insert(key.to_owned(), m);
                                        media_part.native = Some(nat);
                                    }
                                    parts.push(UserContentPart::Media(media_part));
                                }
                                Some("input_file") => {
                                    let file_url = po.get("file_url");
                                    let file_data = po.get("file_data");
                                    let location = match (file_url, file_data) {
                                        (Some(Value::String(u)), None) => u.as_str(),
                                        (None, Some(Value::String(d))) => d.as_str(),
                                        _ => return Err(invalid("Invalid compaction response")),
                                    };
                                    let filename = match po.get("filename") {
                                        None => None,
                                        Some(Value::String(s)) => Some(s.clone()),
                                        Some(_) => {
                                            return Err(invalid("Invalid compaction response"));
                                        }
                                    };
                                    let detail = match po.get("detail") {
                                        None => None,
                                        Some(Value::String(s)) => Some(s.clone()),
                                        Some(_) => {
                                            return Err(invalid("Invalid compaction response"));
                                        }
                                    };
                                    let mut media_part = MediaPart::new(replay_media(
                                        location,
                                        "application/octet-stream",
                                    ));
                                    media_part.filename = filename;
                                    if let Some(d) = detail {
                                        let mut m = Map::new();
                                        m.insert("detail".into(), Value::String(d));
                                        let mut nat = BTreeMap::new();
                                        nat.insert(key.to_owned(), m);
                                        media_part.native = Some(nat);
                                    }
                                    parts.push(UserContentPart::Media(media_part));
                                }
                                _ => return Err(invalid("Invalid compaction response")),
                            }
                        }
                        replacement.push(Message::User(UserMessage::new(parts).native(msg_native)));
                    }
                    "assistant" => {
                        let mut parts = Vec::with_capacity(content_arr.len());
                        for p in content_arr {
                            let Some(po) = p.as_object() else {
                                return Err(invalid("Invalid compaction response"));
                            };
                            match po.get("type").and_then(Value::as_str) {
                                Some("input_text" | "output_text") => {
                                    let Some(t) = po.get("text").and_then(Value::as_str) else {
                                        return Err(invalid("Invalid compaction response"));
                                    };
                                    parts.push(AssistantContentPart::Text(TextPart::new(t)));
                                }
                                _ => return Err(invalid("Invalid compaction response")),
                            }
                        }
                        replacement.push(Message::Assistant(
                            AssistantMessage::new(parts).native(msg_native),
                        ));
                    }
                    _ => return Err(invalid("Invalid compaction response")),
                }
            }
            _ => return Err(invalid("Invalid compaction response")),
        }
    }

    if !has_checkpoint {
        return Err(invalid("Compaction response did not contain a checkpoint"));
    }

    let usage = map_usage_fn(obj.get("usage"), key);
    Ok(CompactionResponse { replacement, usage })
}

fn validate_compact_request_body(body: &Map<String, Value>) -> Result<()> {
    if !body.get("model").is_some_and(Value::is_string) {
        return Err(AiError::invalid_request(
            "Compaction request requires a string `model`",
        ));
    }
    if !body.get("input").is_some_and(Value::is_array) {
        return Err(AiError::invalid_request(
            "Compaction request requires an array `input`",
        ));
    }
    Ok(())
}

fn replay_media(value: &str, fallback_type: &str) -> MediaAsset {
    if let Some(asset) = MediaAsset::parse_data_url(value) {
        return asset;
    }
    if value.starts_with("http://") || value.starts_with("https://") {
        MediaAsset::from_url(value).media_type(fallback_type)
    } else {
        MediaAsset::from_base64(value, fallback_type)
    }
}

// =============================================================================
// Trigger compaction (`compaction_trigger`, HTTP SSE or WebSocket)
// =============================================================================

#[cfg(feature = "openai-responses")]
async fn execute_trigger_compaction(
    request: &Request,
    executor: &RequestExecutor,
    middlewares: &[Arc<dyn HttpMiddleware>],
    websocket: Option<(&WebSocketSource, &WebSocketOptions)>,
) -> Result<CompactionCheckpointResponse> {
    let merged_http = request.model.http().merge(&request.http);
    if let Some(overlay) = merged_http.body_object()? {
        if overlay.contains_key("input")
            || overlay.contains_key("previous_response_id")
            || overlay.contains_key("conversation")
        {
            return Err(AiError::invalid_request(
                "Trigger compaction requires complete canonical history, not an input or continuation override",
            ));
        }
        if let Some(stream_val) = overlay.get("stream")
            && stream_val.as_bool() != Some(true)
        {
            return Err(AiError::invalid_request(
                "Trigger compaction requires a streamed response",
            ));
        }
    }

    let base_url = request.model.base_url().ok_or_else(|| {
        AiError::invalid_request(format!(
            "{}/{} needs a base_url",
            request.model.provider(),
            request.model.api().name()
        ))
    })?;

    let mut encoded = encode_openai_responses_body(request)?;
    if let Some(Value::Array(input)) = encoded.get_mut("input") {
        input.push(json!({ "type": "compaction_trigger" }));
    }
    let mut body = encoded;
    if let Some(overlay) = merged_http.body_object()?.cloned() {
        deep_merge_json(&mut body, overlay);
    }

    let path = request
        .model
        .api()
        .overrides
        .path
        .as_deref()
        .unwrap_or(PATH);
    let mut query = request.model.query().clone();
    query.extend(
        merged_http
            .query
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    let url = join_url(base_url, path, &query)?;

    let mut http_req = HttpRequest::new("POST", url.clone());
    http_req.set_header("content-type", "application/json");
    for (k, v) in request.model.headers() {
        http_req.set_header(k.clone(), v.clone());
    }
    for (auth_header, auth_value) in request
        .model
        .auth()
        .resolve_async(request.model.provider(), request.api_key.as_ref())
        .await?
    {
        http_req.set_header(auth_header, auth_value);
    }
    for (k, v) in &merged_http.headers {
        http_req.set_header(k.clone(), v.clone());
    }
    let bytes = serde_json::to_vec(&body).map_err(|err| {
        AiError::invalid_request(format!(
            "Failed to serialize trigger compaction body: {err}"
        ))
    })?;
    http_req.body = Some(Bytes::from(bytes));
    request
        .model
        .auth()
        .apply_custom(&mut http_req, request.api_key.as_ref())?;

    let timeouts = merged_http.timeout.unwrap_or_default();

    let ws_support = match &request.model.api().implementation {
        ApiImpl::Language(protocol) => protocol.websocket_support(),
        _ => None,
    };
    if let (Some((ws_source, ws_options)), Some(ws_support)) = (websocket, ws_support)
        && let Some(handshake) = ws_support.prepare_handshake(
            &url,
            &http_req.headers,
            request.model.headers(),
            &merged_http.headers,
        )?
    {
        let driver = (ws_support.make_driver)(body)?;
        let exec_clone = executor.clone();
        let req_clone = http_req.clone();
        let mw_clone = middlewares.to_vec();
        let fallback = Box::new(move || {
            Box::pin(async move {
                let resp = exec_clone.execute(req_clone, timeouts, &mw_clone).await?;
                let sse = SseStream::new(resp.body, SseOptions::default());
                let frames: FrameStream = Box::pin(sse.map(|item| item.map(|ev| ev.data)));
                Ok(frames)
            }) as crate::transport::ws_trait::WsBoxFuture<'static, Result<FrameStream>>
        });

        let exchange = WebSocketChannelExchange {
            handshake,
            rotate_after: ws_support.rotate_after,
            fallback,
            driver,
            request: Some(request.clone()),
        };

        let mut execution = ws_source.execute(ws_options, exchange).await?;
        let mut collector = CheckpointCollector::new(request);
        let http_ctx = execution.http_context();
        while let Some(frame_res) = execution.frames.next().await {
            let frame = frame_res?;
            if let Some(done) = collector.step(&frame, http_ctx.as_ref())? {
                // Only commit the WebSocket channel AFTER checkpoint validation succeeded.
                execution.commit();
                return Ok(done);
            }
        }
        return Err(collector.eof_error(http_ctx.as_ref()));
    }

    let executed = executor.execute(http_req, timeouts, middlewares).await?;
    let http_ctx = HttpContext {
        url,
        status: executed.status,
        headers: executed.headers.clone(),
    };
    let mut sse = SseStream::new(executed.body, SseOptions::default());
    let mut collector = CheckpointCollector::new(request);
    while let Some(ev_res) = sse.next().await {
        let ev = ev_res?;
        if let Some(done) = collector.step(&ev.data, Some(&http_ctx))? {
            return Ok(done);
        }
    }
    Err(collector.eof_error(Some(&http_ctx)))
}

#[cfg(feature = "openai-responses")]
struct CheckpointCollector {
    route: String,
    provider: crate::schema::ids::ProviderId,
    metadata_key: String,
    output_items: HashMap<u64, String>,
    checkpoints: BTreeMap<String, CompactionPart>,
    response_id: Option<String>,
}

#[cfg(feature = "openai-responses")]
impl CheckpointCollector {
    fn new(request: &Request) -> Self {
        Self {
            route: request.model.api().name().to_owned(),
            provider: request.model.provider().to_owned(),
            metadata_key: request.model.metadata_key().to_owned(),
            output_items: HashMap::new(),
            checkpoints: BTreeMap::new(),
            response_id: None,
        }
    }

    fn invalid(&self, msg: &str, body: Option<&str>, http: Option<&HttpContext>) -> AiError {
        AiError::new(
            AiErrorReason::InvalidOutput {
                route: Some(self.route.clone()),
            },
            msg.to_owned(),
        )
        .with_body(body.map(str::to_owned))
        .with_http(http.cloned())
        .with_code(reported_code(body, http))
    }

    fn eof_error(&self, http: Option<&HttpContext>) -> AiError {
        self.invalid("Compaction response ended without a checkpoint", None, http)
    }

    fn resolve_id(&self, item: &Map<String, Value>, output_index: Option<u64>) -> String {
        if let Some(idx) = output_index
            && let Some(existing) = self.output_items.get(&idx)
        {
            return existing.clone();
        }
        if let Some(id) = item.get("id").and_then(Value::as_str) {
            return id.to_owned();
        }
        let ty = item.get("type").and_then(Value::as_str).unwrap_or("item");
        let prefix = if ty == "compaction" { "cmp" } else { "item" };
        mint_item_id(prefix)
    }

    fn on_output_item(
        &mut self,
        is_added: bool,
        item: &Map<String, Value>,
        output_index: Option<u64>,
        raw_frame: &str,
        http: Option<&HttpContext>,
    ) -> Result<()> {
        let item_id = self.resolve_id(item, output_index);
        let prev_slot_id = output_index.and_then(|i| self.output_items.get(&i).cloned());
        if let Some(idx) = output_index
            && prev_slot_id.as_deref() != Some(item_id.as_str())
        {
            // Check duplicate ID across distinct output slots BEFORE registering.
            if !is_added
                && item.get("type").and_then(Value::as_str) == Some("compaction")
                && self
                    .output_items
                    .iter()
                    .any(|(&other_idx, other_id)| other_id == &item_id && other_idx != idx)
            {
                return Err(self.invalid(
                    "Compaction checkpoint appeared in multiple output slots",
                    Some(raw_frame),
                    http,
                ));
            }
            self.output_items.insert(idx, item_id.clone());
        } else if !is_added
            && item.get("type").and_then(Value::as_str) == Some("compaction")
            && let Some(idx) = output_index
            && self
                .output_items
                .iter()
                .any(|(&other_idx, other_id)| other_id == &item_id && other_idx != idx)
        {
            return Err(self.invalid(
                "Compaction checkpoint appeared in multiple output slots",
                Some(raw_frame),
                http,
            ));
        }

        if is_added || item.get("type").and_then(Value::as_str) != Some("compaction") {
            return Ok(());
        }

        let Some(encrypted) = item
            .get("encrypted_content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Err(self.invalid(
                "Compaction output is missing its encrypted content",
                Some(raw_frame),
                http,
            ));
        };

        if let Some(existing) = self.checkpoints.get(&item_id) {
            if existing.encrypted_data() != Some(encrypted) {
                return Err(self.invalid(
                    "Compaction output changed after completion",
                    Some(raw_frame),
                    http,
                ));
            }
            return Ok(());
        }

        self.checkpoints.insert(
            item_id.clone(),
            CompactionPart::encrypted(self.provider.clone(), Some(item_id), encrypted),
        );
        Ok(())
    }

    fn step(
        &mut self,
        raw_frame: &str,
        http: Option<&HttpContext>,
    ) -> Result<Option<CompactionCheckpointResponse>> {
        let trimmed = raw_frame.trim();
        if trimmed == "[DONE]" {
            return Ok(None);
        }
        let parsed: Value = serde_json::from_str(trimmed)
            .map_err(|_| self.invalid("Invalid compaction stream event", Some(raw_frame), http))?;
        if parsed.is_null() {
            return Ok(None);
        }
        let Value::Object(mut obj) = parsed else {
            return Err(self.invalid("Invalid compaction stream event", Some(raw_frame), http));
        };
        if !obj.contains_key("type") {
            if obj.get("error").is_some_and(|v| !v.is_null()) {
                obj.insert("type".into(), Value::String("error".into()));
            } else {
                return Ok(None);
            }
        }
        let ev_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if let Some(ev_rid) = obj
            .get("response")
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            && let Some(ref current_rid) = self.response_id
            && ev_rid != current_rid
        {
            return Err(self.invalid(
                "Compaction response ID changed during execution",
                Some(raw_frame),
                http,
            ));
        }

        match ev_type {
            "response.created" => {
                if let Some(rid) = obj
                    .get("response")
                    .and_then(|r| r.get("id"))
                    .and_then(Value::as_str)
                {
                    self.response_id = Some(rid.to_owned());
                }
                Ok(None)
            }
            "error" | "response.failed" => Err(provider_failure(
                &obj,
                "Compaction request failed",
                raw_frame,
            )),
            "response.incomplete" => {
                Err(self.invalid("Compaction response was incomplete", Some(raw_frame), http))
            }
            "response.output_item.added" | "response.output_item.done" => {
                if let Some(Value::Object(item)) = obj.get("item") {
                    let output_index = obj.get("output_index").and_then(Value::as_u64);
                    self.on_output_item(
                        ev_type == "response.output_item.added",
                        item,
                        output_index,
                        raw_frame,
                        http,
                    )?;
                }
                Ok(None)
            }
            "response.completed" => {
                let response_obj = obj.get("response").and_then(Value::as_object);
                let Some(rid) = response_obj
                    .and_then(|r| r.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                else {
                    return Err(self.invalid(
                        "Compaction response is missing its response ID",
                        Some(raw_frame),
                        http,
                    ));
                };
                if let Some(status) = response_obj
                    .and_then(|r| r.get("status"))
                    .and_then(Value::as_str)
                    && status != "completed"
                {
                    return Err(self.invalid(
                        "Compaction response did not complete successfully",
                        Some(raw_frame),
                        http,
                    ));
                }
                if let Some(Value::Array(output_items)) = response_obj.and_then(|r| r.get("output"))
                {
                    for (index, item) in output_items.iter().enumerate() {
                        if let Some(item_obj) = item.as_object() {
                            self.on_output_item(
                                false,
                                item_obj,
                                Some(index as u64),
                                raw_frame,
                                http,
                            )?;
                        }
                    }
                }
                let Some(checkpoint) = (self.checkpoints.len() == 1)
                    .then(|| self.checkpoints.values().next().cloned())
                    .flatten()
                else {
                    return Err(self.invalid(
                        "Compaction response must contain exactly one checkpoint",
                        Some(raw_frame),
                        http,
                    ));
                };
                let usage = map_usage(
                    response_obj.and_then(|r| r.get("usage")),
                    &self.metadata_key,
                    &[Some(&Value::Object(obj.clone()))],
                );
                Ok(Some(CompactionCheckpointResponse {
                    checkpoint,
                    response_id: rid.to_owned(),
                    usage,
                }))
            }
            _ => Ok(None),
        }
    }
}
