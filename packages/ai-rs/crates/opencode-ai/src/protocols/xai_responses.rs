//! xAI Responses wire protocol (`POST /responses`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/xai-responses.ts`: composes the Open Responses
//! baseline with xAI's `top_k` / `min_p`, omits unsupported penalties, rejects
//! `contextManagement`, lowers video media as `input_file`, and handles xAI hosted tools
//! (`x_search_call`, `image_generation_call`).

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::open_responses::{
    self, HostedToolDef, ProviderAdapter, common_hosted_tool, decode_stream_with_adapter,
    encode_request_with_adapter,
};
use crate::protocols::shared::json_number_f64;
use crate::schema::events::EventStream;
use crate::schema::messages::MediaPart;
use crate::schema::request::Request;
use crate::transport::ExecutedResponse;

const ADAPTER: &str = "xai-responses";
const NAME: &str = "xAI Responses";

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
    "minP",
    "contextManagement",
];

struct XaiAdapter;

impl ProviderAdapter for XaiAdapter {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn name(&self) -> &'static str {
        NAME
    }

    fn lower_media(&self, part: &MediaPart, _request: &Request) -> Option<Value> {
        if part.media.kind() != crate::schema::media::MediaKind::Video {
            return None;
        }
        let filename = part.filename.as_deref().unwrap_or("file");
        if let Some(url) = part.media.remote_url() {
            return Some(json!({
                "type": "input_file",
                "filename": filename,
                "file_url": url,
            }));
        }
        let data_url = part.media.wire_url()?;
        Some(json!({
            "type": "input_file",
            "filename": filename,
            "file_data": data_url,
        }))
    }

    fn restore_hosted_tool_item(&self, item: &Value) -> Option<Value> {
        let obj = item.as_object()?;
        obj.get("id").and_then(Value::as_str)?;
        let ty = obj.get("type").and_then(Value::as_str)?;
        match ty {
            "x_search_call" | "image_generation_call" => Some(item.clone()),
            _ => None,
        }
    }

    fn hosted_tool_def(&self, item_type: &str) -> Option<HostedToolDef> {
        match item_type {
            "x_search_call" => Some(HostedToolDef {
                name: "x_search",
                input: |item| {
                    item.get("action")
                        .filter(|v| !v.is_null())
                        .cloned()
                        .unwrap_or_else(|| json!({}))
                },
            }),
            "image_generation_call" => Some(HostedToolDef {
                name: "image_generation",
                input: |_| json!({}),
            }),
            other => common_hosted_tool(other),
        }
    }

    fn handle_hosted_tools(&self) -> bool {
        true
    }
}

/// xAI Responses protocol implementation.
pub struct XaiResponsesProtocol;

/// Construct the xAI `responses` [`Api`] handle.
pub fn api() -> Api {
    Api::language("responses", Arc::new(XaiResponsesProtocol))
}

impl LanguageProtocol for XaiResponsesProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        open_responses::PATH
    }

    fn native_keys(&self) -> &'static [&'static str] {
        NATIVE_KEYS
    }

    fn supports_effort_updates(&self, request: &Request) -> bool {
        open_responses::OpenResponsesProtocol.supports_effort_updates(request)
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        if request.native.contains_key("contextManagement") {
            return Err(AiError::new(
                AiErrorReason::Unsupported {
                    operation: "in-band-compaction".into(),
                    provider: Some(request.model.provider().to_owned()),
                    route: Some(request.model.api().name().to_owned()),
                },
                "xAI requires explicit compaction through ai.compact; automatic context management is not supported",
            ));
        }

        let min_p = match request.native.get("minP") {
            None => None,
            Some(v) => match v.as_f64().and_then(json_number_f64) {
                Some(n) => Some(n),
                None => {
                    return Err(AiError::invalid_request(
                        "xAI Responses option `minP` must be a finite number",
                    ));
                }
            },
        };

        let mut body = encode_request_with_adapter(request, &XaiAdapter)?;
        body.remove("presence_penalty");
        body.remove("frequency_penalty");
        if let Some(top_k) = request.top_k {
            body.insert("top_k".into(), Value::Number(top_k.into()));
        }
        if let Some(min_p) = min_p {
            body.insert("min_p".into(), min_p);
        }
        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        decode_stream_with_adapter(request, response, Arc::new(XaiAdapter))
    }
}
