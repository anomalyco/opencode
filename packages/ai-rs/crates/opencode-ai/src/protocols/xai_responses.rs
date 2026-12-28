//! xAI Responses wire protocol (`POST /responses`, HTTP/SSE + WebSocket + `/responses/compact`).
//!
//! Port of `packages/ai/src/protocols/xai-responses.ts`: composes the Open Responses
//! baseline with xAI's `top_k` / `min_p`, omits unsupported penalties, rejects
//! `contextManagement`, lowers video media as `input_file`, and handles xAI hosted tools
//! (`x_search_call`, `image_generation_call`).

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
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
use crate::schema::request::Request;
use crate::schema::tools::ToolDefinition;
use crate::transport::ExecutedResponse;

const ADAPTER: &str = "xai-responses";
const NAME: &str = "xAI Responses";
const WEBSOCKET_ROTATE_AFTER: Duration = Duration::from_secs(24 * 60);
// xAI streams server-side x_search invocations as `custom_tool_call` items (not `x_search_call`).
const X_SEARCH_SUB_TOOLS: &[&str] = &[
    "x_user_search",
    "x_keyword_search",
    "x_semantic_search",
    "x_thread_fetch",
];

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

#[derive(Deserialize, Serialize)]
#[serde(tag = "type")]
enum XaiHostedTool {
    #[serde(rename = "web_search")]
    WebSearch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allowed_domains: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        excluded_domains: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enable_image_search: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enable_image_understanding: Option<bool>,
    },
    #[serde(rename = "x_search")]
    XSearch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allowed_x_handles: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        excluded_x_handles: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enable_image_understanding: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enable_video_understanding: Option<bool>,
    },
    #[serde(rename = "code_interpreter")]
    CodeInterpreter {},
    #[serde(rename = "file_search")]
    FileSearch {
        vector_store_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_num_results: Option<NonZeroU32>,
    },
}

impl XaiHostedTool {
    fn lower(native: &Map<String, Value>, tool_name: &str) -> Result<Value> {
        let xai = native.get("xai").filter(|v| v.is_object()).ok_or_else(|| {
            AiError::invalid_request(format!(
                "{NAME} does not support provider-native tool {tool_name}"
            ))
        })?;
        let parsed: Self = serde_json::from_value(xai.clone()).map_err(|err| {
            AiError::invalid_request(format!("Invalid xAI native tool `{tool_name}`: {err}"))
        })?;
        serde_json::to_value(parsed).map_err(|err| {
            AiError::invalid_request(format!("Invalid xAI native tool `{tool_name}`: {err}"))
        })
    }
}

struct XaiAdapter;

impl ProviderAdapter for XaiAdapter {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn name(&self) -> &'static str {
        NAME
    }

    fn lower_native_tool(&self, tool: &ToolDefinition) -> Option<Result<Value>> {
        let native = tool.native.as_ref()?;
        Some(XaiHostedTool::lower(native, &tool.name))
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
            "custom_tool_call"
                if obj.get("call_id").and_then(Value::as_str).is_some()
                    && obj.get("name").and_then(Value::as_str).is_some() =>
            {
                Some(item.clone())
            }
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

    fn hosted_tool_for_item(
        &self,
        item_type: &str,
        item: &Map<String, Value>,
    ) -> Option<HostedToolDef> {
        if item_type == "custom_tool_call" {
            let name = item.get("name").and_then(Value::as_str)?;
            return X_SEARCH_SUB_TOOLS.contains(&name).then_some(HostedToolDef {
                name: "x_search",
                input: |item| {
                    let mut m = Map::new();
                    if let Some(name) = item.get("name") {
                        m.insert("name".into(), name.clone());
                    }
                    if let Some(input) = item.get("input") {
                        m.insert("input".into(), input.clone());
                    }
                    Value::Object(m)
                },
            });
        }
        self.hosted_tool_def(item_type)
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

    fn supports_effort_updates(&self, request: &Request) -> bool {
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

    #[test]
    fn lowers_hosted_tools_and_rejects_invalid_ones() {
        use crate::providers::xai::{
            self, FileSearchOptions, WebSearchOptions, XSearchOptions, Xai,
        };

        let model = Xai::from_env().model("grok-4.6");
        let req = Request::prompt(model.clone(), "Search").tools([
            xai::web_search(WebSearchOptions {
                allowed_domains: Some(vec!["x.ai".into()]),
                enable_image_search: Some(true),
                enable_image_understanding: Some(true),
                ..Default::default()
            }),
            xai::x_search(XSearchOptions {
                allowed_x_handles: Some(vec!["xai".into()]),
                from_date: Some("2026-01-01".into()),
                to_date: Some("2026-12-28".into()),
                enable_image_understanding: Some(true),
                enable_video_understanding: Some(false),
                ..Default::default()
            }),
            xai::code_execution(),
            xai::file_search(FileSearchOptions {
                vector_store_ids: vec!["col_1".into(), "col_2".into()],
                max_num_results: Some(5),
            }),
            ToolDefinition::new("lookup", "Lookup", json!({ "type": "object" })),
        ]);

        let expected = json!([
            {
                "type": "web_search",
                "allowed_domains": ["x.ai"],
                "enable_image_search": true,
                "enable_image_understanding": true,
            },
            {
                "type": "x_search",
                "allowed_x_handles": ["xai"],
                "from_date": "2026-01-01",
                "to_date": "2026-12-28",
                "enable_image_understanding": true,
                "enable_video_understanding": false,
            },
            { "type": "code_interpreter" },
            { "type": "file_search", "vector_store_ids": ["col_1", "col_2"], "max_num_results": 5 },
            { "type": "function", "name": "lookup", "description": "Lookup", "parameters": { "type": "object" }, "strict": false },
        ]);

        let body = XaiResponsesProtocol.encode_request(&req).unwrap();
        assert_eq!(body.get("tools"), Some(&expected));
        // Compaction uses `lower_tools_with_adapter` and must lower hosted tools identically.
        let compacted = open_responses::lower_tools_with_adapter(&req, &XaiAdapter).unwrap();
        assert_eq!(Value::Array(compacted), expected);

        let excluded = XaiResponsesProtocol
            .encode_request(&Request::prompt(model.clone(), "Search").tools([
                xai::web_search(WebSearchOptions {
                    excluded_domains: Some(vec!["example.com".into()]),
                    ..Default::default()
                }),
                xai::x_search(XSearchOptions {
                    excluded_x_handles: Some(vec!["spam".into()]),
                    ..Default::default()
                }),
            ]))
            .unwrap();
        assert_eq!(
            excluded.get("tools"),
            Some(&json!([
                { "type": "web_search", "excluded_domains": ["example.com"] },
                { "type": "x_search", "excluded_x_handles": ["spam"] },
            ]))
        );

        let defaults = XaiResponsesProtocol
            .encode_request(&Request::prompt(model.clone(), "Search").tools([
                xai::web_search(WebSearchOptions::default()),
                xai::x_search(XSearchOptions::default()),
                xai::file_search(FileSearchOptions {
                    vector_store_ids: vec!["col_1".into()],
                    ..Default::default()
                }),
            ]))
            .unwrap();
        assert_eq!(
            defaults.get("tools"),
            Some(&json!([
                { "type": "web_search" },
                { "type": "x_search" },
                { "type": "file_search", "vector_store_ids": ["col_1"] },
            ]))
        );

        for bad in [
            ToolDefinition::hosted(
                "foreign",
                "Foreign",
                "other",
                json!({ "type": "web_search" }),
            ),
            ToolDefinition::hosted(
                "unknown",
                "Unknown",
                "xai",
                json!({ "type": "unknown_tool" }),
            ),
            xai::file_search(FileSearchOptions {
                vector_store_ids: vec!["col_1".into()],
                max_num_results: Some(0),
            }),
        ] {
            let err = XaiResponsesProtocol
                .encode_request(&Request::prompt(model.clone(), "Hi").tools([bad]))
                .unwrap_err();
            assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
        }
    }

    #[tokio::test]
    async fn decodes_and_replays_hosted_tools_including_custom_x_search() {
        use crate::FinishReason;
        use crate::providers::xai::Xai;
        use crate::schema::messages::Message;

        let model = Xai::from_env().model("grok-4.6");
        let x_item = json!({
            "type": "custom_tool_call",
            "id": "ctc_1",
            "call_id": "xs_call_1",
            "name": "x_keyword_search",
            "input": "{\"query\":\"from:xai\"}",
            "status": "completed",
        });
        let ws_item = json!({
            "type": "web_search_call",
            "id": "ws_1",
            "status": "completed",
            "action": { "type": "search", "query": "x" },
        });
        let ci_item = json!({
            "type": "code_interpreter_call",
            "id": "ci_1",
            "status": "completed",
            "code": "print(2)",
            "outputs": [{ "type": "logs", "logs": "2" }],
        });
        let fs_item = json!({
            "type": "file_search_call",
            "id": "fs_1",
            "status": "completed",
            "queries": ["q"],
            "results": [{ "file_id": "f1", "filename": "a.txt", "score": 0.9, "text": "hi" }],
        });

        let frames = [
            json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": {
                    "type": "custom_tool_call",
                    "id": "ctc_1",
                    "call_id": "xs_call_1",
                    "name": "x_keyword_search",
                    "input": "",
                    "status": "in_progress",
                },
            }),
            json!({
                "type": "response.custom_tool_call_input.delta",
                "output_index": 0,
                "item_id": "ctc_1",
                "delta": "{\"query\":\"from:xai\"}",
            }),
            json!({
                "type": "response.custom_tool_call_input.done",
                "output_index": 0,
                "item_id": "ctc_1",
                "input": "{\"query\":\"from:xai\"}",
            }),
            json!({ "type": "response.output_item.done", "output_index": 0, "item": x_item }),
            json!({ "type": "response.output_item.done", "output_index": 1, "item": ws_item }),
            json!({ "type": "response.output_item.done", "output_index": 2, "item": ci_item }),
            json!({ "type": "response.output_item.done", "output_index": 3, "item": fs_item }),
            json!({
                "type": "response.completed",
                "response": { "id": "resp_1", "output": [x_item, ws_item, ci_item, fs_item] },
            }),
        ];
        let payload: String = frames.iter().map(|f| format!("data: {f}\n\n")).collect();
        let req = Request::prompt(model.clone(), "Go");
        let resp = ExecutedResponse {
            url: "https://api.x.ai/v1/responses".to_owned(),
            status: 200,
            headers: BTreeMap::new(),
            body: Box::pin(futures_util::stream::iter(vec![Ok(bytes::Bytes::from(
                payload,
            ))])),
        };

        let collected = XaiResponsesProtocol
            .decode_stream(&req, resp)
            .collect_response()
            .await
            .unwrap();
        assert_eq!(collected.finish.reason, FinishReason::Stop);
        let calls: Vec<_> = collected
            .message
            .tool_calls()
            .into_iter()
            .map(|c| {
                (
                    c.id.as_str(),
                    c.name.as_str(),
                    c.provider_executed,
                    &c.input,
                )
            })
            .collect();
        assert_eq!(calls.len(), 4);
        assert_eq!(
            (calls[0].0, calls[0].1, calls[0].2, calls[0].3),
            (
                "ctc_1",
                "x_search",
                Some(true),
                &json!({ "name": "x_keyword_search", "input": "{\"query\":\"from:xai\"}" })
            )
        );
        assert_eq!(
            (calls[1].0, calls[1].1, calls[1].2),
            ("ws_1", "web_search", Some(true))
        );
        assert_eq!(
            (calls[2].0, calls[2].1, calls[2].2),
            ("ci_1", "code_interpreter", Some(true))
        );
        assert_eq!(
            (calls[3].0, calls[3].1, calls[3].2),
            ("fs_1", "file_search", Some(true))
        );

        let next = Request::messages(
            model,
            vec![
                Message::user("Go"),
                Message::Assistant(collected.message),
                Message::user("Next"),
            ],
        );
        let encoded = XaiResponsesProtocol.encode_request(&next).unwrap();
        assert_eq!(
            encoded.get("input"),
            Some(&json!([
                { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Go" }] },
                x_item,
                ws_item,
                ci_item,
                fs_item,
                { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Next" }] },
            ]))
        );
    }
}
