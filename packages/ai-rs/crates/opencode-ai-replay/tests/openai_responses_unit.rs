//! Exhaustive protocol unit tests porting:
//! - `test/provider/open-responses-errors.test.ts`
//! - `test/provider/open-responses-finals.test.ts`
//! - `test/provider/open-responses-lifecycle.test.ts`
//! - `test/provider/open-responses-replay.test.ts`
//! - `test/provider/openai-responses.test.ts`
//! - `test/provider/openai-compatible-responses.test.ts`
//! - `test/openai-freeform.test.ts`

use std::collections::BTreeMap;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::StreamExt;
use opencode_ai::LanguageProtocol;
use opencode_ai::providers::openai::{
    self, AllowedTools, ImageGenerationOptions, OpenAiResponsesOptions, ReasoningContext,
    ReasoningMode, ServiceTier, StreamOptions, TextVerbosity, Truncation,
};
use opencode_ai::providers::openai_compatible;
use opencode_ai::transport::websocket::{ChannelMode, ChannelObservation};
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiErrorReason, AssistantContentPart, AssistantMessage, CachePolicy, Capabilities, Client,
    FinishReason, Freeform, HttpOptions, Message, MessagePhase, ModelDefinition, NativeMetadata,
    NetworkRecovery, ReasoningCapabilities, ReasoningEffort, ReasoningPart, Request, StreamEvent,
    TextPart, ToolCallPart, ToolCapabilities, ToolChanges, ToolDefinition, ToolEntry,
    ToolNamespace, ToolResultPart, ToolResultValue, ToolUpdateKind, UsageCostSource,
};
use serde_json::{Map, Value, json};

struct MockTransport(Arc<dyn Fn(HttpRequest) -> HttpResponse + Send + Sync>);

impl MockTransport {
    fn sse(events: Vec<Value>) -> Arc<Self> {
        Arc::new(Self(Arc::new(move |_| {
            let mut body = String::new();
            for ev in &events {
                body.push_str("data: ");
                body.push_str(&serde_json::to_string(ev).unwrap());
                body.push_str("\n\n");
            }
            let mut headers = BTreeMap::new();
            headers.insert("content-type".into(), "text/event-stream".into());
            HttpResponse {
                status: 200,
                headers,
                body: Box::pin(futures_util::stream::once(
                    async move { Ok(Bytes::from(body)) },
                )),
            }
        })))
    }
}

impl Transport for MockTransport {
    fn send(
        &self,
        request: HttpRequest,
    ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
        let resp = (self.0)(request);
        Box::pin(async move { Ok(resp) })
    }
}

fn client_sse(events: Vec<Value>) -> Client {
    Client::builder()
        .transport(MockTransport::sse(events))
        .build()
        .unwrap()
}

fn schema_obj(v: Value) -> Map<String, Value> {
    serde_json::from_value(v).unwrap()
}

fn openai_model(id: &str) -> opencode_ai::Model {
    openai::provider().api_key("test").model(id)
}

fn open_responses_model(provider: &str, id: &str) -> opencode_ai::Model {
    openai_compatible::provider_with_id(provider, "https://compat.example/v1")
        .api_key("test")
        .model_with(id, ModelDefinition::api("responses"))
        .unwrap()
}

// =============================================================================
// open-responses-errors.test.ts
// =============================================================================

#[tokio::test]
async fn error_frames_untyped_envelopes_and_classification() {
    // Untyped error envelope decodes as error; other untyped frames & bare `null` are ignored.
    let client = client_sse(vec![
        json!({ "keepalive": true }),
        Value::Null,
        json!({ "error": { "message": "rate limited", "code": "rate_limit_exceeded" }, "status": 429 }),
    ]);
    let err = client
        .generate(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::RateLimit { .. }));
    assert!(err.message().contains("rate_limit_exceeded"));
    assert!(err.message().contains("rate limited"));

    // String error message preserved verbatim with raw body.
    let client = client_sse(vec![json!({
        "type": "response.failed",
        "response": { "id": "resp_1", "error": "upstream overloaded" },
        "status": 503
    })]);
    let err = client
        .generate(Request::prompt(
            open_responses_model("meta", "llama-5"),
            "hi",
        ))
        .await
        .unwrap_err();
    assert!(err.message().contains("upstream overloaded"));
    assert!(err.reason().body().is_some());

    // Bare `{ "type": "error" }` classifies as Provider Internal rather than crashing.
    let client = client_sse(vec![json!({ "type": "error" })]);
    let err = client
        .generate(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Provider { .. }));

    // Context overflow error frame classifies as ContextOverflow.
    let client = client_sse(vec![json!({
        "type": "error",
        "code": "context_length_exceeded",
        "message": "Your input exceeds the context window of this model."
    })]);
    let err = client
        .generate(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap_err();
    assert!(err.is_context_overflow());
}

// =============================================================================
// open-responses-finals.test.ts
// =============================================================================

#[tokio::test]
async fn finals_reconcile_text_refusals_and_reasoning_summaries() {
    // 1. Replaces streamed text with authoritative completed item text.
    let client = client_sse(vec![
        json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "message", "id": "msg_1" } }),
        json!({ "type": "response.output_text.delta", "item_id": "msg_1", "delta": "draft" }),
        json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "message", "id": "msg_1", "content": [{ "type": "output_text", "text": "authoritative" }] } }),
        json!({ "type": "response.completed", "response": { "id": "r1" } }),
    ]);
    let res = client
        .generate(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "authoritative");

    // 2. Joins completed text + refusal without streamed deltas and marks finish as ContentFilter (raw = "refusal").
    let client = client_sse(vec![
        json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "message", "id": "msg_r", "phase": "final_answer" } }),
        json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {
                "type": "message",
                "id": "msg_r",
                "content": [
                    { "type": "output_text", "text": "Prefix: " },
                    { "type": "refusal", "refusal": "Cannot comply." }
                ]
            }
        }),
        json!({ "type": "response.completed", "response": { "id": "r2" } }),
    ]);
    let res = client
        .generate(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "Prefix: Cannot comply.");
    assert_eq!(res.finish.reason, FinishReason::ContentFilter);
    assert_eq!(res.finish.raw.as_deref(), Some("refusal"));

    // 3. Does not create an empty text part for an empty completed message.
    let client = client_sse(vec![
        json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "message", "id": "msg_empty" } }),
        json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "message", "id": "msg_empty", "content": [] } }),
        json!({ "type": "response.completed", "response": { "id": "r3" } }),
    ]);
    let res = client
        .generate(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap();
    assert!(res.message.content.is_empty());

    // 4. Multi-summary reasoning replaces only the still-open summary without repeating earlier parts.
    let client = client_sse(vec![
        json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "reasoning", "id": "rs_1" } }),
        json!({ "type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "summary_index": 0, "delta": "part0" }),
        json!({ "type": "response.reasoning_summary_part.done", "item_id": "rs_1", "summary_index": 0 }),
        json!({ "type": "response.reasoning_summary_part.added", "item_id": "rs_1", "summary_index": 1 }),
        json!({ "type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "summary_index": 1, "delta": "part1-draft" }),
        json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {
                "type": "reasoning",
                "id": "rs_1",
                "encrypted_content": "enc_rs",
                "summary": [
                    { "type": "summary_text", "text": "part0" },
                    { "type": "summary_text", "text": "part1-final" }
                ]
            }
        }),
        json!({ "type": "response.completed", "response": { "id": "r4" } }),
    ]);
    let res = client
        .generate(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap();
    let rs_parts: Vec<&str> = res
        .message
        .content
        .iter()
        .filter_map(|p| match p {
            AssistantContentPart::Reasoning(r) => Some(r.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(rs_parts, vec!["part0", "part1-final"]);
}

// =============================================================================
// open-responses-lifecycle.test.ts
// =============================================================================

#[tokio::test]
async fn lifecycle_boundaries_done_only_items_and_terminal_recovery() {
    // 1. Done-only reasoning and done-only tool (minting missing ID) open and close cleanly.
    let client = client_sse(vec![
        json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {
                "type": "reasoning",
                "id": "rs_done",
                "encrypted_content": "enc_1",
                "summary": [{ "type": "summary_text", "text": "thought" }]
            }
        }),
        json!({
            "type": "response.output_item.done",
            "output_index": 1,
            "item": {
                "type": "function_call",
                "call_id": "call_1",
                "name": "ping",
                "arguments": "{\"ok\":true}"
            }
        }),
        json!({ "type": "response.completed", "response": { "id": "r1" } }),
    ]);
    let mut stream = client
        .stream(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap();
    let mut saw_tool_start = false;
    let mut saw_tool_end = false;
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        let ev = ev.unwrap();
        if matches!(ev, StreamEvent::ToolInputStart(_)) {
            saw_tool_start = true;
        }
        if matches!(ev, StreamEvent::ToolInputEnd(_)) {
            saw_tool_end = true;
        }
        events.push(ev);
    }
    assert!(saw_tool_start && saw_tool_end);
    let mut fold = opencode_ai::response::ResponseFold::new();
    for ev in events {
        fold.push(ev);
    }
    let res = fold.complete().unwrap();
    assert_eq!(res.message.reasoning(), "thought");
    assert_eq!(res.message.tool_calls().len(), 1);
    assert_eq!(res.finish.reason, FinishReason::ToolCalls);

    // 2. Overlapping reasoning items rejected with InvalidOutput.
    let client = client_sse(vec![
        json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "reasoning", "id": "rs_1" } }),
        json!({ "type": "response.output_item.added", "output_index": 1, "item": { "type": "reasoning", "id": "rs_2" } }),
    ]);
    let err = client
        .generate(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // 3. Pending tool calls flush when `output_item.done` is omitted on `response.completed`,
    //    but are NOT reconciled on `response.incomplete`.
    let client_complete = client_sse(vec![
        json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "function_call", "id": "fc_1", "call_id": "c1", "name": "f" } }),
        json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": "{\"a\":1}" }),
        json!({ "type": "response.completed", "response": { "id": "r_c" } }),
    ]);
    let res_c = client_complete
        .generate(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap();
    assert_eq!(res_c.message.tool_calls().len(), 1);
    assert_eq!(res_c.finish.reason, FinishReason::ToolCalls);

    let client_incomplete = client_sse(vec![
        json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "function_call", "id": "fc_1", "call_id": "c1", "name": "f" } }),
        json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": "{\"a\":1}" }),
        json!({ "type": "response.incomplete", "response": { "id": "r_i", "incomplete_details": { "reason": "max_output_tokens" } } }),
    ]);
    let res_i = client_incomplete
        .generate(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap();
    assert!(res_i.message.tool_calls().is_empty());
    assert_eq!(res_i.finish.reason, FinishReason::Length);

    // 4. Rejects missing or null `item_id` even when `output_index` is registered.
    let client_bad_id = client_sse(vec![
        json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "message", "id": "msg_1" } }),
        json!({ "type": "response.output_text.delta", "output_index": 0, "item_id": null, "delta": "hi" }),
    ]);
    let err = client_bad_id
        .generate(Request::prompt(openai_model("gpt-4.1-mini"), "hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

// =============================================================================
// open-responses-replay.test.ts
// =============================================================================

#[test]
fn replay_marks_assistant_completed_enforces_strict_phase_and_meta_muse_commentary_rule() {
    let client = Client::builder().build().unwrap();

    // Strict MessagePhase: rejects unknown phase string in message native metadata.
    let mut bad_fields = Map::new();
    bad_fields.insert("phase".into(), json!("not_a_real_phase"));
    let mut bad_native: NativeMetadata = BTreeMap::new();
    bad_native.insert("openai".into(), bad_fields);
    let bad_msg = Message::Assistant(
        AssistantMessage::new(vec![AssistantContentPart::Text(TextPart::new("hi"))])
            .with_native(bad_native),
    );
    let err = client
        .compile_request(&Request::messages(openai_model("gpt-5.4"), [bad_msg]))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));

    // Valid commentary + tool call + commentary: OpenAI keeps commentary phase after tool call,
    // while Meta / Muse models drop pending commentary phase after tool call.
    let mut comment_fields = Map::new();
    comment_fields.insert("itemId".into(), json!("msg_after"));
    comment_fields.insert("phase".into(), json!(MessagePhase::Commentary));
    let mut comment_native: NativeMetadata = BTreeMap::new();
    comment_native.insert("openai".into(), comment_fields.clone());
    comment_native.insert("meta".into(), comment_fields);

    let msg = Message::assistant_parts([
        AssistantContentPart::ToolCall(ToolCallPart::new("c1", "lookup", json!({}))),
        AssistantContentPart::Text(TextPart::new("working...").with_native(comment_native)),
    ]);

    let openai_compiled = client
        .compile_request(&Request::messages(openai_model("gpt-5.4"), [msg.clone()]))
        .unwrap();
    let openai_input = openai_compiled.body["input"].as_array().unwrap();
    assert_eq!(openai_input[1]["status"], "completed");
    assert_eq!(openai_input[1]["phase"], "commentary");

    let meta_compiled = client
        .compile_request(&Request::messages(
            open_responses_model("meta", "muse-1"),
            [msg],
        ))
        .unwrap();
    let meta_input = meta_compiled.body["input"].as_array().unwrap();
    assert_eq!(meta_input[1]["status"], "completed");
    assert!(meta_input[1].get("phase").is_none());
}

// =============================================================================
// openai-responses.test.ts (request lowering, options, namespaces, updates, WS driver)
// =============================================================================

#[test]
fn openai_responses_options_headers_namespaces_tool_updates_and_effort_updates() {
    let client = Client::builder().build().unwrap();

    // 1. Auth + organization + project headers.
    let provider = openai::with_project(
        openai::with_organization(openai::provider().api_key("sk-test"), "org_123"),
        "proj_456",
    );
    let model = provider.model("gpt-4.1-mini");
    let compiled = client
        .compile_request(&Request::prompt(model.clone(), "hello"))
        .unwrap();
    assert_eq!(
        compiled.http_request.url,
        "https://api.openai.com/v1/responses"
    );
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer sk-test")
    );
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("openai-organization")
            .map(String::as_str),
        Some("org_123")
    );
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("openai-project")
            .map(String::as_str),
        Some("proj_456")
    );

    // 2. Typed options, custom open strings, lenient drop of malformed individual option,
    //    unknown native pass-through, and http.body final overlay.
    let mut overlay = Map::new();
    overlay.insert("service_tier".into(), json!("overlaid_tier"));
    let req = Request::prompt(model.clone(), "hello")
        .affinity("a".repeat(80)) // clamped to 64 chars
        .cache(CachePolicy::Custom(opencode_ai::CachePolicyObject {
            ttl: Some("24h".into()),
            ..Default::default()
        }))
        .native(
            OpenAiResponsesOptions::default()
                .reasoning_effort(ReasoningEffort::Other("custom_effort".into()))
                .reasoning_mode(ReasoningMode::Pro)
                .reasoning_context(ReasoningContext::CurrentTurn)
                .text_verbosity(TextVerbosity::Other("ultra".into()))
                .service_tier(ServiceTier::Other("custom_tier".into()))
                .truncation(Truncation::Disabled)
                .max_tool_calls(3)
                .parallel_tool_calls(false)
                .stream_options(StreamOptions {
                    include_obfuscation: Some(true),
                })
                .extra("future_openai_flag", json!({ "v": 1 })),
        )
        // Malformed topLogprobs (>20) is dropped leniently without breaking valid siblings!
        .native_entry("topLogprobs", 99)
        .http(HttpOptions::default().body(overlay));
    let compiled = client.compile_request(&req).unwrap();
    assert_eq!(
        compiled.body["prompt_cache_key"].as_str().unwrap().len(),
        64
    );
    assert_eq!(compiled.body["prompt_cache_retention"], "24h");
    assert_eq!(compiled.body["reasoning"]["effort"], "custom_effort");
    assert_eq!(compiled.body["reasoning"]["mode"], "pro");
    assert_eq!(compiled.body["reasoning"]["context"], "current_turn");
    assert_eq!(compiled.body["text"]["verbosity"], "ultra");
    assert_eq!(compiled.body["service_tier"], "overlaid_tier");
    assert_eq!(compiled.body["truncation"], "disabled");
    assert_eq!(compiled.body["max_tool_calls"], 3);
    assert_eq!(compiled.body["parallel_tool_calls"], false);
    assert_eq!(compiled.body["stream_options"]["include_obfuscation"], true);
    assert_eq!(compiled.body["future_openai_flag"], json!({ "v": 1 }));
    assert!(compiled.body.get("top_logprobs").is_none());

    // Non-24h TTL uses `prompt_cache_options.ttl`.
    let compiled_1h = client
        .compile_request(
            &Request::prompt(model.clone(), "hi").cache(CachePolicy::Custom(
                opencode_ai::CachePolicyObject {
                    ttl: Some("1h".into()),
                    ..Default::default()
                },
            )),
        )
        .unwrap();
    assert_eq!(compiled_1h.body["prompt_cache_options"]["ttl"], "1h");

    // 3. Tool namespaces (preserved on OpenAI Responses with nested flattening & default description,
    //    flattened on Open Responses).
    let leaf = ToolDefinition::new(
        "lookup",
        "Lookup customer",
        schema_obj(json!({ "type": "object", "properties": {} })),
    );
    let ns = ToolEntry::Namespace(ToolNamespace {
        name: "crm".into(),
        description: None,
        tools: vec![ToolEntry::Namespace(ToolNamespace {
            name: "accounts".into(),
            description: None,
            tools: vec![leaf.into()],
        })],
    });
    let compiled_ns = client
        .compile_request(&Request::prompt(model.clone(), "hi").tools([ns.clone()]))
        .unwrap();
    assert_eq!(compiled_ns.body["tools"][0]["type"], "namespace");
    assert_eq!(compiled_ns.body["tools"][0]["name"], "crm");
    assert_eq!(
        compiled_ns.body["tools"][0]["description"],
        "Tools in the crm namespace."
    );
    assert_eq!(
        compiled_ns.body["tools"][0]["tools"][0]["name"],
        "accounts_lookup"
    );

    let open_ns = client
        .compile_request(&Request::prompt(open_responses_model("compat", "m"), "hi").tools([ns]))
        .unwrap();
    assert_eq!(open_ns.body["tools"][0]["type"], "function");
    assert_eq!(open_ns.body["tools"][0]["name"], "crm_accounts_lookup");

    // 4. Rejects invalid hosted image generation tool options locally.
    let bad_img = openai::image_generation(ImageGenerationOptions::new().size("not-a-size"));
    assert!(matches!(
        client
            .compile_request(&Request::prompt(model.clone(), "hi").tools([bad_img]))
            .unwrap_err()
            .reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    // 5. Rejects OpenAI-native image tool on provider-neutral Open Responses.
    let valid_img = openai::image_generation(ImageGenerationOptions::new().quality("low"));
    assert!(matches!(
        client
            .compile_request(
                &Request::prompt(open_responses_model("compat", "m"), "hi").tools([valid_img])
            )
            .unwrap_err()
            .reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    // 6. Effort updates (`configuration_update`) on GPT-6+, suppressed on `reasoningMode: "pro"`.
    let gpt6 = openai_model("gpt-6-luna");
    let effort_req = Request::messages(
        gpt6.clone(),
        [
            Message::user("first"),
            Message::effort(Some(ReasoningEffort::High), Some(ReasoningEffort::Low)),
            Message::user("second"),
        ],
    )
    .native_entry("reasoningEffort", "high");
    let compiled_eff = client.compile_request(&effort_req).unwrap();
    assert_eq!(compiled_eff.body["reasoning"]["effort"], "low");
    assert!(
        compiled_eff.body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["type"] == "configuration_update" && i["reasoning"]["effort"] == "high")
    );

    // Suppressed in pro mode.
    let pro_eff = client
        .compile_request(&effort_req.native_entry("reasoningMode", "pro"))
        .unwrap();
    assert!(
        !pro_eff.body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["type"] == "configuration_update")
    );

    // 7. In-place `additional_tools` + incremental notice + removal notice on GPT-6+.
    let t1 = ToolDefinition::new(
        "a",
        "Tool A",
        schema_obj(json!({ "type": "object", "properties": {} })),
    );
    let t2 = ToolDefinition::new(
        "b",
        "Tool B",
        schema_obj(json!({ "type": "object", "properties": {} })),
    );
    let tool_update_req = Request::messages(
        gpt6,
        [
            Message::user("start"),
            Message::tools(ToolChanges {
                add: vec![t2.into()],
                remove: vec!["a".into()],
            }),
            Message::user("next"),
        ],
    )
    .tools([t1]);
    let compiled_tu = client.compile_request(&tool_update_req).unwrap();
    assert!(compiled_tu.body.get("tools").is_none());
    let input = compiled_tu.body["input"].as_array().unwrap();
    assert_eq!(input[0]["type"], "additional_tools");
    assert!(input.iter().any(|i| {
        i["type"] == "message"
            && i["role"] == "developer"
            && i["content"]
                .as_str()
                .is_some_and(|c| c.contains("no longer available"))
    }));

    // 8. AllowedTools choice lowers to `allowed_tools`.
    let allowed_req = Request::prompt(model, "hi")
        .tools([ToolDefinition::new(
            "a",
            "A",
            schema_obj(json!({ "type": "object", "properties": {} })),
        )])
        .native(
            OpenAiResponsesOptions::default().allowed_tools(AllowedTools {
                tool_names: vec!["a".into()],
                mode: Some("required".into()),
            }),
        );
    let compiled_at = client.compile_request(&allowed_req).unwrap();
    assert_eq!(
        compiled_at.body["tool_choice"],
        json!({ "type": "allowed_tools", "mode": "required", "tools": [{ "type": "function", "name": "a" }] })
    );
}

#[test]
fn websocket_continuation_driver_edge_cases() {
    let ws_support = opencode_ai::protocols::openai_responses::OpenAiResponsesProtocol
        .websocket_support()
        .unwrap();

    // 1. Out-of-order event before `response.created`, duplicate `response.created`, mismatched response ID,
    //    keepalive before `response.created`, and `websocket_connection_limit_reached` -> RotateAndRetryFull.
    let body = schema_obj(json!({
        "model": "gpt-5.4",
        "input": [{ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "hi" }] }],
        "max_output_tokens": 100
    }));
    let mut driver = (ws_support.make_driver)(&body).unwrap();
    let create = driver.create(None).unwrap();
    assert_eq!(create.mode, ChannelMode::Full);

    // Keepalive before response.created is tolerated.
    let obs = driver.observe(&create, r#"{"type":"keepalive"}"#).unwrap();
    assert!(matches!(obs, ChannelObservation::Frame { .. }));

    // Response event before response.created is rejected.
    let err = driver
        .observe(
            &create,
            r#"{"type":"response.output_text.delta","delta":"x"}"#,
        )
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // Fresh driver: duplicate response.created rejected.
    let mut driver2 = (ws_support.make_driver)(&body).unwrap();
    let c2 = driver2.create(None).unwrap();
    driver2
        .observe(&c2, r#"{"type":"response.created","response":{"id":"r1"}}"#)
        .unwrap();
    let err = driver2
        .observe(&c2, r#"{"type":"response.created","response":{"id":"r1"}}"#)
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // Mismatched response ID rejected.
    let err = driver2
        .observe(
            &c2,
            r#"{"type":"response.completed","response":{"id":"r2"}}"#,
        )
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // Connection limit reached -> RotateAndRetryFull.
    let mut driver3 = (ws_support.make_driver)(&body).unwrap();
    let c3 = driver3.create(None).unwrap();
    let obs = driver3
        .observe(
            &c3,
            r#"{"type":"error","error":{"code":"websocket_connection_limit_reached","message":"60m limit"}}"#,
        )
        .unwrap();
    assert!(matches!(
        obs,
        ChannelObservation::Rejected {
            recovery: NetworkRecovery::RotateAndRetryFull,
            ..
        }
    ));

    // Continuation allows changing `max_output_tokens` value, but removing it forces Full.
    let mut d4 = (ws_support.make_driver)(&body).unwrap();
    let c4 = d4.create(None).unwrap();
    d4.observe(
        &c4,
        r#"{"type":"response.created","response":{"id":"resp_a"}}"#,
    )
    .unwrap();
    let cp = match d4
        .observe(
            &c4,
            r#"{"type":"response.completed","response":{"id":"resp_a"}}"#,
        )
        .unwrap()
    {
        ChannelObservation::Completed { checkpoint, .. } => checkpoint.unwrap(),
        other => panic!("expected Completed, got {other:?}"),
    };

    let body_bigger_budget = schema_obj(json!({
        "model": "gpt-5.4",
        "input": [
            { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "hi" }] },
            { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "next" }] }
        ],
        "max_output_tokens": 200
    }));
    let mut d5 = (ws_support.make_driver)(&body_bigger_budget).unwrap();
    let c5 = d5.create(Some(&cp)).unwrap();
    assert_eq!(c5.mode, ChannelMode::Incremental);

    let body_no_budget = schema_obj(json!({
        "model": "gpt-5.4",
        "input": [
            { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "hi" }] },
            { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "next" }] }
        ]
    }));
    let mut d6 = (ws_support.make_driver)(&body_no_budget).unwrap();
    let c6 = d6.create(Some(&cp)).unwrap();
    assert_eq!(c6.mode, ChannelMode::Full);
}

// =============================================================================
// openai-compatible-responses.test.ts (Copilot item IDs, content filters, billing)
// =============================================================================

#[tokio::test]
async fn copilot_changing_item_ids_content_filters_and_billing() {
    let client = client_sse(vec![
        json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "message", "id": "msg_initial" } }),
        // Copilot sends a different item_id on every delta/done event for the same output_index.
        json!({ "type": "response.output_text.delta", "output_index": 0, "item_id": "msg_other_1", "delta": "partial" }),
        json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "message", "id": "msg_other_2", "content": [{ "type": "output_text", "text": "partial" }] } }),
        json!({
            "type": "response.incomplete",
            "copilot_usage": { "total_nano_aiu": 5_000_000_000u64 },
            "response": {
                "id": "r_cop",
                "incomplete_details": { "reason": "content_filter" },
                "content_filters": [{
                    "source_type": "completion",
                    "blocked": true,
                    "content_filter_raw": [{ "action": "BLOCK", "label": "hate", "result": true }]
                }],
                "usage": { "input_tokens": 10, "output_tokens": 5, "total_tokens": 15 }
            }
        }),
    ]);

    let res = client
        .generate(Request::prompt(
            open_responses_model("copilot", "gpt-5"),
            "hi",
        ))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "partial");
    assert_eq!(res.finish.reason, FinishReason::ContentFilter);
    assert_eq!(res.finish.detail.as_deref(), Some("hate"));
    let cost = res.usage.unwrap().cost.unwrap();
    assert_eq!(cost.source, UsageCostSource::Provider);
    assert!((cost.usd - 0.05).abs() < 1e-9);
}

// =============================================================================
// openai-freeform.test.ts (custom tools, grammars, `// @options:` header round-trip)
// =============================================================================

#[tokio::test]
async fn freeform_tools_grammar_streaming_header_roundtrip_and_fallback() {
    let freeform_caps = Capabilities {
        tools: Some(ToolCapabilities {
            freeform: Some(vec![
                opencode_ai::FreeformFormat::Text,
                opencode_ai::FreeformFormat::Lark,
                opencode_ai::FreeformFormat::Regex,
            ]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let model = openai::provider()
        .api_key("test")
        .model_with(
            "gpt-5.4-mini",
            ModelDefinition::api("responses").capabilities(freeform_caps),
        )
        .unwrap();

    // 1. Tool with extra option parameter generates Lark grammar + `// @options:` description.
    let run_tool = ToolDefinition::new(
        "run",
        "Run code.",
        schema_obj(json!({
            "type": "object",
            "properties": {
                "code": { "type": "string" },
                "timeout": { "type": "integer", "minimum": 1, "description": "ms" },
                "mode": { "type": "string", "enum": ["fast", "safe"] }
            },
            "required": ["code"]
        })),
    )
    .with_freeform(Freeform::Text);

    let client = Client::builder().build().unwrap();
    let compiled = client
        .compile_request(&Request::prompt(model.clone(), "run").tools([run_tool.clone()]))
        .unwrap();
    assert_eq!(compiled.body["tools"][0]["type"], "custom");
    assert_eq!(compiled.body["tools"][0]["format"]["type"], "grammar");
    assert_eq!(compiled.body["tools"][0]["format"]["syntax"], "lark");
    assert!(
        compiled.body["tools"][0]["description"]
            .as_str()
            .unwrap()
            .contains("// @options:")
    );

    // 2. Streams raw custom tool chunks as JSON fragments and preserves `header` in native metadata.
    let stream_client = client_sse(vec![
        json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "custom_tool_call", "id": "ctc_1", "call_id": "call_ff", "name": "run", "input": "" } }),
        json!({ "type": "response.custom_tool_call_input.delta", "item_id": "ctc_1", "delta": "// @options: {\"mode\": \"safe\", \"timeout\": 5000}\n" }),
        json!({ "type": "response.custom_tool_call_input.delta", "item_id": "ctc_1", "delta": "print(1)" }),
        json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "custom_tool_call", "id": "ctc_1", "call_id": "call_ff", "name": "run", "input": "// @options: {\"mode\": \"safe\", \"timeout\": 5000}\nprint(1)" } }),
        json!({ "type": "response.completed", "response": { "id": "r_ff" } }),
    ]);

    let res = stream_client
        .generate(Request::prompt(model.clone(), "run").tools([run_tool.clone()]))
        .await
        .unwrap();
    let call = res.message.tool_calls()[0];
    assert_eq!(call.name, "run");
    assert_eq!(call.input["code"], "print(1)");
    assert_eq!(call.input["mode"], "safe");
    assert_eq!(call.input["timeout"], 5000);
    assert_eq!(
        call.native.as_ref().unwrap()["openai"]["header"],
        "// @options: {\"mode\": \"safe\", \"timeout\": 5000}"
    );

    // 3. Replaying the call preserves the exact saved header line AND item id (`ctc_1`).
    let replay_compiled = client
        .compile_request(
            &Request::messages(
                model.clone(),
                [
                    Message::user("run"),
                    Message::assistant(res.message.clone()),
                    Message::tool(ToolResultPart::new(
                        "call_ff",
                        "run",
                        ToolResultValue::text("1"),
                    )),
                ],
            )
            .tools([run_tool.clone()]),
        )
        .unwrap();
    let input = replay_compiled.body["input"].as_array().unwrap();
    assert_eq!(input[1]["type"], "custom_tool_call");
    assert_eq!(input[1]["id"], "ctc_1");
    assert_eq!(
        input[1]["input"],
        "// @options: {\"mode\": \"safe\", \"timeout\": 5000}\nprint(1)"
    );
    assert_eq!(input[2]["type"], "custom_tool_call_output");

    // 4. Switching to a model without freeform capabilities replays as `function_call` and drops `ctc_1` item id!
    let plain_model = openai::provider()
        .api_key("test")
        .model_with("gpt-4.1-mini", ModelDefinition::api("responses"))
        .unwrap();
    let plain_compiled = client
        .compile_request(
            &Request::messages(
                plain_model,
                [
                    Message::user("run"),
                    Message::assistant(res.message),
                    Message::tool(ToolResultPart::new(
                        "call_ff",
                        "run",
                        ToolResultValue::text("1"),
                    )),
                ],
            )
            .tools([run_tool]),
        )
        .unwrap();
    let plain_input = plain_compiled.body["input"].as_array().unwrap();
    assert_eq!(plain_input[1]["type"], "function_call");
    assert!(plain_input[1].get("id").is_none());
    assert_eq!(plain_input[2]["type"], "function_call_output");

    // 5. Invalid `// @options:` header fails as ToolInputError rather than silently swallowing it.
    let bad_header_client = client_sse(vec![
        json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "custom_tool_call", "id": "ctc_bad", "call_id": "call_bad", "name": "run", "input": "" } }),
        json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "custom_tool_call", "id": "ctc_bad", "call_id": "call_bad", "name": "run", "input": "// @options: not-json\nprint(1)" } }),
        json!({ "type": "response.completed", "response": { "id": "r_bad" } }),
    ]);
    let mut st = bad_header_client
        .stream(
            Request::prompt(model, "run").tools([ToolDefinition::new(
                "run",
                "Run code.",
                schema_obj(json!({
                    "type": "object",
                    "properties": { "code": { "type": "string" }, "flag": { "type": "boolean" } },
                    "required": ["code"]
                })),
            )
            .with_freeform(Freeform::Text)]),
        )
        .await
        .unwrap();
    let mut saw_input_error = false;
    while let Some(ev) = st.next().await {
        if matches!(ev.unwrap(), StreamEvent::ToolInputError(_)) {
            saw_input_error = true;
        }
    }
    assert!(saw_input_error);

    let _ = ReasoningCapabilities::default();
    let _ = ToolUpdateKind::Add;
    let _ = ReasoningPart::new("");
}
