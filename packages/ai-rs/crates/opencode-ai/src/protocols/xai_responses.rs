//! xAI Responses wire protocol (`POST /responses`, HTTP/SSE + WebSocket + `/responses/compact`).
//!
//! Port of `packages/ai/src/protocols/xai-responses.ts`: composes the Open Responses
//! baseline with xAI's `top_k` / `min_p`, omits unsupported penalties, rejects
//! `contextManagement`, lowers video media as `input_file`, and handles xAI hosted tools
//! (`x_search_call`, `image_generation_call`).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::api::{Api, CompactionProtocol, LanguageProtocol, WebSocketProtocolSupport};
use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::compaction::OpenResponsesEndpointCompaction;
use crate::protocols::open_responses::{
    self, HostedToolDef, ProviderAdapter, common_hosted_tool, decode_stream_with_adapter,
    decode_ws_stream_with_adapter, encode_request_with_adapter,
};
use crate::protocols::open_responses_channel::{
    OpenResponsesContinuationDriver, to_ws_response_create,
};
use crate::protocols::shared::json_number_f64;
use crate::schema::events::EventStream;
use crate::schema::messages::MediaPart;
use crate::schema::request::TextRequest;
use crate::transport::ExecutedResponse;

const ADAPTER: &str = "xai-responses";
const NAME: &str = "xAI Responses";
const WEBSOCKET_ROTATE_AFTER: Duration = Duration::from_secs(24 * 60);

// xAI continues a chain only from stored responses: with `store: false` (the route default)
// `previous_response_id` fails with "Response with id=… not found", so those steps are sent in
// full over the reused connection. It also rejects `instructions` next to `previous_response_id`
// and keeps the instructions of the response it continues.
fn xai_continuation(request: &Map<String, Value>) -> Option<Map<String, Value>> {
    if request.get("store") == Some(&Value::Bool(false)) {
        return None;
    }
    let mut fields = Map::with_capacity(request.len() + 1);
    for (k, v) in request {
        if k != "instructions" && k != "input" {
            fields.insert(k.clone(), v.clone());
        }
    }
    Some(fields)
}

struct XaiAdapter;

impl ProviderAdapter for XaiAdapter {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn name(&self) -> &'static str {
        NAME
    }

    fn lower_media(&self, part: &MediaPart, _request: &TextRequest) -> Option<Value> {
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

    fn media_support(&self) -> Option<crate::MediaSupport> {
        Some(crate::MediaSupport::IMAGE_PDF_VIDEO)
    }

    fn path(&self) -> &'static str {
        open_responses::PATH
    }

    fn supports_effort_updates(&self, request: &TextRequest) -> bool {
        open_responses::OpenResponsesProtocol.supports_effort_updates(request)
    }

    fn websocket_support(&self) -> Option<WebSocketProtocolSupport> {
        Some(WebSocketProtocolSupport {
            rotate_after: Some(WEBSOCKET_ROTATE_AFTER),
            enabled: None,
            url: None,
            headers: None,
            make_driver: Box::new(|body| {
                let ws_body = to_ws_response_create(body)?;
                Ok(Box::new(
                    OpenResponsesContinuationDriver::new(ADAPTER, NAME, ws_body)
                        .with_continuation(xai_continuation),
                ))
            }),
            decode_ws_stream: Box::new(|request, execution| {
                decode_ws_stream_with_adapter(request, execution, Arc::new(XaiAdapter))
            }),
        })
    }

    fn compaction(&self) -> Option<Arc<dyn CompactionProtocol>> {
        Some(Arc::new(OpenResponsesEndpointCompaction::new(Arc::new(
            XaiAdapter,
        ))))
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        if request.native_raw.contains_key("contextManagement") {
            return Err(AiError::new(
                AiErrorReason::Unsupported {
                    operation: "in-band-compaction".into(),
                    provider: Some(request.model.provider().to_owned()),
                    route: Some(request.model.api().name().to_owned()),
                },
                "xAI requires explicit compaction through ai.compact; automatic context management is not supported",
            ));
        }

        let min_p = match request.native_raw.get("minP") {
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

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        decode_stream_with_adapter(request, response, Arc::new(XaiAdapter))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use super::*;
    use crate::transport::websocket::{ChannelCheckpoint, ChannelMode, ChannelObservation};

    fn obj(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => panic!("expected JSON object"),
        }
    }

    fn complete_step(
        support: &crate::api::WebSocketProtocolSupport,
        body: Value,
        id: &str,
    ) -> ChannelCheckpoint {
        let mut driver = (support.make_driver)(obj(body)).unwrap();
        let create = driver.create(None).unwrap();
        assert_eq!(create.mode, ChannelMode::Full);
        driver
            .observe(
                &create,
                &json!({ "type": "response.created", "response": { "id": id } }).to_string(),
            )
            .unwrap();
        match driver
            .observe(
                &create,
                &json!({ "type": "response.completed", "response": { "id": id } }).to_string(),
            )
            .unwrap()
        {
            ChannelObservation::Completed {
                checkpoint: Some(cp),
                ..
            } => cp,
            other => panic!("expected completed checkpoint, got {other:?}"),
        }
    }

    #[test]
    fn websocket_support_config_and_driver_identity() {
        let support = XaiResponsesProtocol
            .websocket_support()
            .expect("xai-responses should support WebSocket");
        assert_eq!(support.rotate_after, Some(Duration::from_secs(24 * 60)));
        assert!(support.enabled.is_none());
        assert!(support.url.is_none());
        assert!(support.headers.is_none());

        let mut http_headers = BTreeMap::new();
        http_headers.insert("authorization".into(), "Bearer test".into());
        http_headers.insert("content-length".into(), "42".into());
        let handshake = support
            .prepare_handshake(
                "https://api.x.ai/v1/responses",
                &http_headers,
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .unwrap()
            .expect("xAI WebSocket is enabled");
        assert_eq!(handshake.url, "wss://api.x.ai/v1/responses");
        assert_eq!(
            handshake.headers.get("authorization").map(String::as_str),
            Some("Bearer test")
        );
        assert!(!handshake.headers.contains_key("openai-beta"));
        assert!(!handshake.headers.contains_key("content-length"));

        let mut driver = (support.make_driver)(obj(json!({
            "model": "grok-4.6",
            "input": [],
            "stream": true,
        })))
        .unwrap();
        let create = driver.create(None).unwrap();
        let err = driver
            .observe(
                &create,
                r#"{"type":"response.output_text.delta","delta":"hi"}"#,
            )
            .unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::InvalidOutput { route: Some(route) } if route == "xai-responses"
        ));
        assert!(err.message().contains("xAI Responses"));

        let compaction = XaiResponsesProtocol
            .compaction()
            .expect("xai-responses should support compaction");
        assert!(compaction.supports_endpoint());
        assert!(!compaction.supports_trigger());
    }

    #[test]
    fn websocket_continuation_stored_vs_unstored_and_instructions() {
        let support = XaiResponsesProtocol
            .websocket_support()
            .expect("xai-responses should support WebSocket");
        let first = json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "First" }] });
        let second = json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Second" }] });

        // Stored response chains incrementally and strips `instructions`.
        let cp = complete_step(
            &support,
            json!({
                "model": "grok-4.6",
                "store": true,
                "instructions": "You are terse.",
                "include": ["reasoning.encrypted_content"],
                "input": [first.clone()],
                "stream": true,
            }),
            "resp_1",
        );
        let mut next = (support.make_driver)(obj(json!({
            "model": "grok-4.6",
            "store": true,
            "instructions": "You are terse.",
            "include": ["reasoning.encrypted_content"],
            "input": [first.clone(), second.clone()],
            "stream": true,
        })))
        .unwrap();
        let created = next.create(Some(&cp)).unwrap();
        assert_eq!(created.mode, ChannelMode::Incremental);
        let parsed: Value = serde_json::from_str(&created.message).unwrap();
        assert_eq!(
            parsed,
            json!({
                "type": "response.create",
                "model": "grok-4.6",
                "store": true,
                "include": ["reasoning.encrypted_content"],
                "previous_response_id": "resp_1",
                "input": [second.clone()],
            })
        );

        // Changing `instructions` breaks the invariant and sends a full request.
        let mut changed = (support.make_driver)(obj(json!({
            "model": "grok-4.6",
            "store": true,
            "instructions": "You are verbose.",
            "include": ["reasoning.encrypted_content"],
            "input": [first.clone(), second.clone()],
        })))
        .unwrap();
        let changed_create = changed.create(Some(&cp)).unwrap();
        assert_eq!(changed_create.mode, ChannelMode::Full);
        let changed_json: Value = serde_json::from_str(&changed_create.message).unwrap();
        assert_eq!(changed_json["instructions"], "You are verbose.");
        assert!(changed_json.get("previous_response_id").is_none());

        // Omitted `store` (not strictly `false`) still chains and strips `instructions`.
        let cp_omitted = complete_step(
            &support,
            json!({
                "model": "grok-4.6",
                "instructions": "You are terse.",
                "input": [first.clone()],
            }),
            "resp_2",
        );
        let mut omitted = (support.make_driver)(obj(json!({
            "model": "grok-4.6",
            "instructions": "You are terse.",
            "input": [first.clone(), second.clone()],
        })))
        .unwrap();
        let omitted_create = omitted.create(Some(&cp_omitted)).unwrap();
        assert_eq!(omitted_create.mode, ChannelMode::Incremental);
        let omitted_json: Value = serde_json::from_str(&omitted_create.message).unwrap();
        assert!(omitted_json.get("instructions").is_none());
        assert_eq!(omitted_json["previous_response_id"], "resp_2");

        // `store: false` (the route default) never chains and sends the full request.
        let cp_unstored = complete_step(
            &support,
            json!({
                "model": "grok-4.6",
                "store": false,
                "instructions": "You are terse.",
                "input": [first.clone()],
            }),
            "resp_3",
        );
        let mut unstored = (support.make_driver)(obj(json!({
            "model": "grok-4.6",
            "store": false,
            "instructions": "You are terse.",
            "input": [first, second],
        })))
        .unwrap();
        let unstored_create = unstored.create(Some(&cp_unstored)).unwrap();
        assert_eq!(unstored_create.mode, ChannelMode::Full);
        let unstored_json: Value = serde_json::from_str(&unstored_create.message).unwrap();
        assert_eq!(unstored_json["store"], false);
        assert_eq!(unstored_json["instructions"], "You are terse.");
        assert_eq!(unstored_json["input"].as_array().unwrap().len(), 2);
        assert!(unstored_json.get("previous_response_id").is_none());
    }
}
