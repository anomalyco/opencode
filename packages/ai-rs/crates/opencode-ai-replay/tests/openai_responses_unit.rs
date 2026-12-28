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
use opencode_ai::providers::openai::{
    self, AllowedTools, CodeInterpreterAutoContainer, CodeInterpreterOptions,
    FileSearchHybridSearch, FileSearchOptions, FileSearchRankingOptions, ImageGenerationOptions,
    OpenAiResponsesOptions, PersistentReasoning, ReasoningContext, ReasoningMode, ServiceTier,
    StreamOptions, TextVerbosity, Truncation, UserLocation, WebSearchFilters, WebSearchOptions,
};
use opencode_ai::providers::openai_compatible;
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiErrorReason, AssistantContentPart, AssistantMessage, CachePolicy, Capabilities, Client,
    FinishReason, Freeform, HttpOptions, MediaAsset, MediaPart, Message, MessagePhase,
    ModelDefinition, NativeMetadata, ReasoningCapabilities, ReasoningEffort, ReasoningPart,
    Request, StreamEvent, TextPart, ToolCallPart, ToolCapabilities, ToolChanges, ToolChoice,
    ToolDefinition, ToolEntry, ToolNamespace, ToolResultContentPart, ToolResultPart,
    ToolResultValue, ToolUpdateKind, UsageCostSource, UserContentPart,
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
    openai::OpenAi::from_env().api_key("test").model(id)
}

fn open_responses_model(provider: &str, id: &str) -> opencode_ai::Model {
    openai_compatible::OpenAiCompatible::with_id(provider, "https://compat.example/v1")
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
    assert!(err.body().is_some());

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
    let res = opencode_ai::EventStream::new(Box::pin(futures_util::stream::iter(
        events.into_iter().map(Ok),
    )))
    .collect_response()
    .await
    .unwrap();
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
            .native(bad_native),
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
        AssistantContentPart::Text(TextPart::new("working...").native(comment_native)),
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
    let provider = openai::OpenAi::from_env()
        .api_key("sk-test")
        .organization("org_123")
        .project("proj_456");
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
            ttl: Some(std::time::Duration::from_secs(86_400)),
            ..Default::default()
        }))
        .provider_options(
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
                .top_logprobs(99),
        )
        .http(
            HttpOptions::default()
                .body(Value::Object(overlay))
                .body(json!({ "future_openai_flag": { "v": 1 } })),
        );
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
                    ttl: Some(std::time::Duration::from_secs(3_600)),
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
    .reasoning(opencode_ai::ReasoningEffort::High);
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
    let pro_eff =
        client
            .compile_request(&effort_req.provider_options(
                OpenAiResponsesOptions::default().reasoning_mode(ReasoningMode::Pro),
            ))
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
        .provider_options(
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

// =============================================================================
// openai-responses.test.ts (hosted `video_read`)
// =============================================================================

fn video_message() -> Message {
    Message::user_parts([
        UserContentPart::Media(MediaPart::new(
            MediaAsset::from_provider_ref("openai", "file-abc123").media_type("video/mp4"),
        )),
        UserContentPart::Text(TextPart::new("When does the color change?")),
    ])
}

fn video_message_input() -> Value {
    json!({
        "type": "message",
        "role": "user",
        "content": [
            { "type": "input_video_reference", "execution": "server", "file_id": "file-abc123" },
            { "type": "input_text", "text": "When does the color change?" }
        ]
    })
}

#[test]
fn lowers_hosted_video_read_tool_and_uploaded_video_reference() {
    let client = Client::builder().build().unwrap();
    let model = openai_model("gpt-4.1-mini");
    let compiled = client
        .compile_request(
            &Request::messages(model.clone(), [video_message()]).tools([openai::video_read()]),
        )
        .unwrap();
    assert_eq!(
        compiled.body["tools"],
        json!([{ "type": "video_read", "execution": "server" }])
    );
    assert_eq!(compiled.body["input"], json!([video_message_input()]));

    let client_mode = ToolDefinition::hosted(
        "video_read",
        "Read videos.",
        "openai",
        json!({ "type": "video_read", "execution": "client" }),
    );
    let err = client
        .compile_request(&Request::prompt(model, "Watch this.").tools([client_mode]))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert!(
        err.message()
            .contains("video_read tool supports only server execution")
    );
}

#[tokio::test]
async fn lowers_hosted_search_and_code_interpreter_tools_and_svg_image_mime() {
    let client = Client::default();
    let model = openai_model("gpt-4.1-mini");

    let web = client
        .compile_request(
            &Request::prompt(model.clone(), "Search.")
                .tools([openai::web_search(
                    WebSearchOptions::new()
                        .external_web_access(false)
                        .filters(WebSearchFilters::new().allowed_domains(["example.com"]))
                        .search_content_types(["text", "image"])
                        .search_context_size("low")
                        .user_location(
                            UserLocation::new()
                                .city("San Francisco")
                                .region("CA")
                                .country("US")
                                .timezone("America/Los_Angeles"),
                        ),
                )])
                .tool_choice(ToolChoice::tool("web_search")),
        )
        .unwrap();
    assert_eq!(
        web.body["tools"],
        json!([{
            "type": "web_search",
            "external_web_access": false,
            "filters": { "allowed_domains": ["example.com"] },
            "search_content_types": ["text", "image"],
            "search_context_size": "low",
            "user_location": {
                "type": "approximate",
                "city": "San Francisco",
                "region": "CA",
                "country": "US",
                "timezone": "America/Los_Angeles"
            }
        }])
    );
    assert_eq!(web.body["tool_choice"], json!({ "type": "web_search" }));

    let file = client
        .compile_request(
            &Request::prompt(model.clone(), "Find.")
                .tools([openai::file_search(
                    FileSearchOptions::new(["vs_1"])
                        .max_num_results(5)
                        .filters(json!({ "key": "tag", "type": "eq", "value": "docs" }))
                        .ranking_options(
                            FileSearchRankingOptions::new()
                                .ranker("auto")
                                .score_threshold(0.5)
                                .hybrid_search(FileSearchHybridSearch::new(0.7, 0.3)),
                        ),
                )])
                .tool_choice(ToolChoice::tool("file_search")),
        )
        .unwrap();
    assert_eq!(
        file.body["tools"],
        json!([{
            "type": "file_search",
            "vector_store_ids": ["vs_1"],
            "max_num_results": 5,
            "filters": { "key": "tag", "type": "eq", "value": "docs" },
            "ranking_options": {
                "ranker": "auto",
                "score_threshold": 0.5,
                "hybrid_search": { "embedding_weight": 0.7, "text_weight": 0.3 }
            }
        }])
    );
    assert_eq!(file.body["tool_choice"], json!({ "type": "file_search" }));

    let code_default = client
        .compile_request(
            &Request::prompt(model.clone(), "Run.")
                .tools([openai::code_interpreter(CodeInterpreterOptions::new())])
                .tool_choice(ToolChoice::tool("code_interpreter")),
        )
        .unwrap();
    assert_eq!(
        code_default.body["tools"],
        json!([{ "type": "code_interpreter", "container": { "type": "auto" } }])
    );
    assert_eq!(
        code_default.body["tool_choice"],
        json!({ "type": "code_interpreter" })
    );

    let code_id =
        client
            .compile_request(&Request::prompt(model.clone(), "Run.").tools([
                openai::code_interpreter(CodeInterpreterOptions::new().container("cntr_123")),
            ]))
            .unwrap();
    assert_eq!(
        code_id.body["tools"],
        json!([{ "type": "code_interpreter", "container": "cntr_123" }])
    );

    let code_auto = client
        .compile_request(
            &Request::prompt(model.clone(), "Run.").tools([openai::code_interpreter(
                CodeInterpreterOptions::new().container(
                    CodeInterpreterAutoContainer::new()
                        .file_ids(["file_1"])
                        .memory_limit("4g"),
                ),
            )]),
        )
        .unwrap();
    assert_eq!(
        code_auto.body["tools"],
        json!([{
            "type": "code_interpreter",
            "container": { "type": "auto", "file_ids": ["file_1"], "memory_limit": "4g" }
        }])
    );

    let bad_file = client
        .compile_request(
            &Request::prompt(model.clone(), "Find.").tools([openai::file_search(
                FileSearchOptions::new(["vs_1"]).max_num_results(51),
            )]),
        )
        .unwrap_err();
    assert!(matches!(
        bad_file.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    let unknown = ToolDefinition::hosted(
        "mystery",
        "Unknown.",
        "openai",
        json!({ "type": "mystery" }),
    );
    let err = client
        .compile_request(&Request::prompt(model.clone(), "Hi.").tools([unknown]))
        .unwrap_err();
    assert!(
        err.message()
            .contains("does not support provider-native tool mystery")
    );

    let img = client
        .compile_request(
            &Request::prompt(model.clone(), "Draw.").tools([openai::image_generation(
                ImageGenerationOptions::new()
                    .quality("xhigh")
                    .output_format("svg")
                    .action("future-action"),
            )]),
        )
        .unwrap();
    assert_eq!(
        img.body["tools"],
        json!([{
            "type": "image_generation",
            "action": "future-action",
            "output_format": "svg",
            "quality": "xhigh"
        }])
    );

    let svg_b64 = "PHN2Zy8+";
    let resp = client_sse(vec![
        json!({
            "type": "response.output_item.done",
            "item": {
                "type": "image_generation_call",
                "id": "ig_svg",
                "status": "completed",
                "result": svg_b64,
                "output_format": "svg"
            }
        }),
        json!({
            "type": "response.completed",
            "response": { "usage": { "input_tokens": 1, "output_tokens": 1 } }
        }),
    ])
    .generate(Request::prompt(model, "Draw."))
    .await
    .unwrap();
    let result = resp
        .message
        .content
        .iter()
        .find_map(|p| match p {
            AssistantContentPart::ToolResult(tr) => Some(&tr.result),
            _ => None,
        })
        .expect("image tool result");
    assert_eq!(
        result,
        &ToolResultValue::Content {
            value: vec![ToolResultContentPart::File {
                uri: Some(format!("data:image/svg+xml;base64,{svg_b64}")),
                data: None,
                mime: "image/svg+xml".into(),
                filename: None,
            }],
        }
    );
}

#[tokio::test]
async fn keeps_hosted_video_read_items_and_replays_them_unchanged() {
    let items = vec![
        json!({
            "type": "video_metadata_call",
            "id": "vmc_1",
            "call_id": "call_meta",
            "execution": "server",
            "file_id": "file-abc123"
        }),
        json!({
            "type": "video_metadata_call_output",
            "id": "vmco_1",
            "call_id": "call_meta",
            "execution": "server",
            "output": { "duration_seconds": 3, "has_audio": true, "height": 120, "source_fps": 10, "width": 160 }
        }),
        json!({
            "type": "video_read_call",
            "id": "vrc_1",
            "call_id": "call_read",
            "execution": "server",
            "file_id": "file-abc123",
            "status": "completed",
            "start_seconds": 0,
            "end_seconds": 3,
            "modalities": ["frames", "audio"],
            "frames": { "fps": 2, "size": { "width": 48, "height": 36 } },
            "compression": 0.05
        }),
        json!({
            "type": "video_read_call_output",
            "id": "vrco_1",
            "call_id": "call_read",
            "execution": "server",
            "status": "completed",
            "output": {
                "frames": [{ "timestamp_seconds": 0, "image_url": "data:image/png;base64,AQID" }],
                "audio": { "start_seconds": 0, "audio_url": "data:audio/pcm;base64,AAAA" }
            }
        }),
    ];
    let message = json!({
        "type": "message",
        "id": "msg_1",
        "role": "assistant",
        "status": "completed",
        "content": [{ "type": "output_text", "text": "Red, then blue at 1.5s." }]
    });
    let events = items
        .iter()
        .chain([&message])
        .map(|item| json!({ "type": "response.output_item.done", "item": item }))
        .chain([json!({
            "type": "response.completed",
            "response": { "usage": { "input_tokens": 5, "output_tokens": 1 } }
        })])
        .collect();
    let model = openai_model("gpt-4.1-mini");
    let response = client_sse(events)
        .generate(Request::messages(model.clone(), [video_message()]).tools([openai::video_read()]))
        .await
        .unwrap();

    let calls: Vec<_> = response
        .message
        .content
        .iter()
        .filter_map(|part| match part {
            AssistantContentPart::ToolCall(call) => {
                Some((call.id.as_str(), call.name.as_str(), &call.input))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        calls,
        vec![
            (
                "vmc_1",
                "video_read",
                &json!({ "call_id": "call_meta", "execution": "server", "file_id": "file-abc123" })
            ),
            ("vmco_1", "video_read", &json!({ "call_id": "call_meta" })),
            (
                "vrc_1",
                "video_read",
                &json!({
                    "call_id": "call_read",
                    "execution": "server",
                    "file_id": "file-abc123",
                    "status": "completed",
                    "start_seconds": 0,
                    "end_seconds": 3,
                    "modalities": ["frames", "audio"],
                    "frames": { "fps": 2, "size": { "width": 48, "height": 36 } },
                    "compression": 0.05
                })
            ),
            ("vrco_1", "video_read", &json!({ "call_id": "call_read" })),
        ]
    );
    let results: Vec<_> = response
        .message
        .content
        .iter()
        .filter_map(|part| match part {
            AssistantContentPart::ToolResult(ToolResultPart {
                result: ToolResultValue::Json { value },
                provider_executed: Some(true),
                ..
            }) => Some(value.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(results, items);

    let compiled = Client::builder()
        .build()
        .unwrap()
        .compile_request(
            &Request::messages(
                model,
                [
                    video_message(),
                    Message::assistant(response.message),
                    Message::user("And the sound?"),
                ],
            )
            .tools([openai::video_read()]),
        )
        .unwrap();
    let expected: Vec<Value> = [video_message_input()]
        .into_iter()
        .chain(items)
        .chain([
            message,
            json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "And the sound?" }] }),
        ])
        .collect();
    assert_eq!(compiled.body["input"], Value::Array(expected));
}
// =============================================================================
// openai-responses.test.ts (persistent reasoning)
// =============================================================================

fn persistent() -> OpenAiResponsesOptions {
    OpenAiResponsesOptions::default().persistent_reasoning(PersistentReasoning::new("24h"))
}

#[test]
fn sends_persistent_reasoning_without_effort_and_adds_the_hosted_clock() {
    let client = Client::builder().build().unwrap();
    let model = openai_model("gpt-4.1-mini");
    let lookup = ToolDefinition::new(
        "lookup",
        "Look up a team.",
        schema_obj(json!({ "type": "object", "properties": { "team": { "type": "string" } } })),
    );
    let compiled = client
        .compile_request(
            &Request::prompt(model.clone(), "Plan the season.")
                .tools([lookup])
                .provider_options(
                    persistent()
                        .reasoning_effort(ReasoningEffort::High)
                        .reasoning_summary("auto")
                        .truncation(Truncation::Disabled),
                ),
        )
        .unwrap();
    assert_eq!(
        compiled.body["reasoning"],
        json!({ "summary": "auto", "experimental": { "persistent": { "deadline": "24h" } } })
    );
    assert!(compiled.body.get("experimental").is_none());
    assert_eq!(compiled.body["truncation"], "disabled");
    assert_eq!(
        compiled.body["tools"],
        json!([
            {
                "type": "function",
                "name": "lookup",
                "description": "Look up a team.",
                "parameters": { "type": "object", "properties": { "team": { "type": "string" } } },
                "strict": false
            },
            { "type": "clock" }
        ])
    );

    let err = client
        .compile_request(
            &Request::prompt(model, "Plan the season.")
                .provider_options(persistent().truncation(Truncation::Auto)),
        )
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert!(
        err.message()
            .contains("persistent reasoning requires truncation: \"disabled\"")
    );
}

#[tokio::test]
async fn keeps_persistent_reasoning_items_and_replays_them_unchanged_while_it_stays_on() {
    let items = vec![
        json!({ "type": "reasoning_deadline", "id": "rd_1", "deadline": "2026-12-12T23:46:17.96Z", "reason": "activated" }),
        json!({ "type": "reasoning_deadline", "id": "rd_2", "deadline": "2026-12-12T23:46:17.96Z" }),
        json!({ "type": "current_time_reminder", "id": "ctr_1", "current_time": "2026-12-11T23:46:18.10Z" }),
        json!({ "type": "clock_call", "id": "cc_1", "call_id": "call_1" }),
        json!({ "type": "clock_call_output", "id": "cco_1", "call_id": "call_1", "output": "2026-12-11T23:46:20.40Z" }),
    ];
    let message = json!({
        "type": "message",
        "id": "msg_1",
        "role": "assistant",
        "status": "completed",
        "phase": "final_answer",
        "content": [{ "type": "output_text", "text": "23:46 UTC." }]
    });
    let events = items
        .iter()
        .flat_map(|item| {
            [
                json!({ "type": "response.output_item.added", "item": item }),
                json!({ "type": "response.output_item.done", "item": item }),
            ]
        })
        .chain([
            json!({ "type": "response.output_item.done", "item": message }),
            json!({
                "type": "response.completed",
                "response": { "usage": { "input_tokens": 5, "output_tokens": 1 } }
            }),
        ])
        .collect();
    let model = openai_model("gpt-4.1-mini");
    let response = client_sse(events)
        .generate(
            Request::messages(model.clone(), [Message::user("What time is it?")])
                .provider_options(persistent()),
        )
        .await
        .unwrap();

    let calls: Vec<_> = response
        .message
        .content
        .iter()
        .filter_map(|part| match part {
            AssistantContentPart::ToolCall(call) => {
                Some((call.id.as_str(), call.name.as_str(), &call.input))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        calls,
        vec![
            (
                "rd_1",
                "reasoning_deadline",
                &json!({ "deadline": "2026-12-12T23:46:17.96Z", "reason": "activated" })
            ),
            (
                "rd_2",
                "reasoning_deadline",
                &json!({ "deadline": "2026-12-12T23:46:17.96Z" })
            ),
            (
                "ctr_1",
                "current_time_reminder",
                &json!({ "current_time": "2026-12-11T23:46:18.10Z" })
            ),
            ("cc_1", "clock", &json!({ "call_id": "call_1" })),
            ("cco_1", "clock", &json!({ "call_id": "call_1" })),
        ]
    );
    let results: Vec<_> = response
        .message
        .content
        .iter()
        .filter_map(|part| match part {
            AssistantContentPart::ToolResult(ToolResultPart {
                result: ToolResultValue::Json { value },
                provider_executed: Some(true),
                ..
            }) => Some(value.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(results, items);

    let answer = json!({
        "type": "message",
        "id": "msg_1",
        "role": "assistant",
        "status": "completed",
        "content": [{ "type": "output_text", "text": "23:46 UTC." }],
        "phase": "final_answer"
    });
    let question = json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "What time is it?" }] });
    let and_now = json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "And now?" }] });
    let follow_up = Request::messages(
        model,
        [
            Message::user("What time is it?"),
            Message::assistant(response.message),
            Message::user("And now?"),
        ],
    );
    let client = Client::builder().build().unwrap();
    let on = client
        .compile_request(&follow_up.clone().provider_options(persistent()))
        .unwrap();
    let expected: Vec<Value> = [question.clone()]
        .into_iter()
        .chain(items)
        .chain([answer.clone(), and_now.clone()])
        .collect();
    assert_eq!(on.body["input"], Value::Array(expected));

    // OpenAI treats a history with timing items as persistent, so turning it off drops them.
    let off = client.compile_request(&follow_up).unwrap();
    assert_eq!(off.body["input"], json!([question, answer, and_now]));
    assert!(off.body.get("tools").is_none());
}

#[tokio::test]
async fn maps_reasoning_deadline_exceeded_to_stop_and_keeps_raw_reason() {
    let model = openai_model("gpt-4.1-mini");
    let response = client_sse(vec![
        json!({
            "type": "response.output_item.done",
            "item": {
                "type": "message",
                "id": "msg_1",
                "role": "assistant",
                "status": "completed",
                "content": [{ "type": "output_text", "text": "Progress so far." }]
            }
        }),
        json!({
            "type": "response.incomplete",
            "response": {
                "incomplete_details": { "reason": "reasoning_deadline_exceeded" },
                "usage": { "input_tokens": 5, "output_tokens": 3 }
            }
        }),
    ])
    .generate(Request::prompt(model, "Keep working.").provider_options(persistent()))
    .await
    .unwrap();
    assert_eq!(response.finish.reason, FinishReason::Stop);
    assert_eq!(
        response.finish.raw.as_deref(),
        Some("reasoning_deadline_exceeded")
    );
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
    let model = openai::OpenAi::from_env()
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
    .freeform(Freeform::text().field("code"));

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
    let plain_model = openai::OpenAi::from_env()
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
            .freeform(Freeform::text().field("code"))]),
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
