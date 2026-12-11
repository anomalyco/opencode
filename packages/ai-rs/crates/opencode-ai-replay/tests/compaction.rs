//! Unit and integration tests for OpenAI Responses compaction:
//! ports `test/compaction.test.ts`, `test/provider/compaction.test.ts`,
//! `test/provider/explicit-compaction.test.ts`, `test/provider/checkpoint.test.ts`,
//! and `test/provider/compaction-websocket.test.ts`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use opencode_ai::providers::openai::{self, ContextManagementEntry, OpenAiResponsesOptions};
use opencode_ai::providers::openai_compatible;

use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiErrorReason, Api, AssistantContentPart, Client, CompactionMechanism, CompactionPart,
    CompactionResponse, HttpOptions, MediaAsset, MediaPart, Message, MessagePhase, ModelDefinition,
    Request, RunOptions, StreamEvent, TextPart, ToolChoice, ToolDefinition, ToolResultPart,
    ToolResultValue, UserContentPart, WebSocketChannel, WebSocketConnector, WebSocketFallback,
    WebSocketFrame, WebSocketHandshake, WebSocketOptions, WebSocketPool, WebSocketPoolSettings,
    middleware_fn,
};
use serde_json::{Map, Value, json};

type ResponderFn = Arc<dyn Fn(HttpRequest) -> HttpResponse + Send + Sync>;

struct MockTransport {
    responder: ResponderFn,
}

impl MockTransport {
    fn new(f: impl Fn(HttpRequest) -> HttpResponse + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            responder: Arc::new(f),
        })
    }
}

impl Transport for MockTransport {
    fn send(
        &self,
        request: HttpRequest,
    ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
        let resp = (self.responder)(request);
        Box::pin(async move { Ok(resp) })
    }
}

fn json_response(status: u16, body: Value) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::once(async move {
            Ok(Bytes::from(serde_json::to_vec(&body).unwrap()))
        })),
    }
}

fn text_response(status: u16, content_type: &str, body: String) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), content_type.into());
    HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::once(
            async move { Ok(Bytes::from(body)) },
        )),
    }
}

fn sse_events(events: &[Value]) -> HttpResponse {
    let mut payload = String::new();
    for ev in events {
        payload.push_str("data: ");
        payload.push_str(&serde_json::to_string(ev).unwrap());
        payload.push_str("\n\n");
    }
    text_response(200, "text/event-stream", payload)
}

fn parse_body(req: &HttpRequest) -> Value {
    serde_json::from_slice(req.body.as_deref().unwrap_or_default()).unwrap()
}

// =============================================================================
// compaction.test.ts
// =============================================================================

#[tokio::test]
async fn runtime_capability_checks_and_unsupported_compaction() {
    let client = Client::builder()
        .transport(MockTransport::new(|_| json_response(200, json!({}))))
        .build()
        .unwrap();

    let responses_model = openai::provider().api_key("test").model("gpt-5.4");
    let chat_model = openai::provider()
        .api_key("test")
        .model_with("gpt-4.1-mini", ModelDefinition::api("chat-completions"))
        .unwrap();
    let custom_model = opencode_ai::Provider::builder("custom")
        .api(Api::custom_language("custom", |_| {
            Ok(opencode_ai::EventStream::new(futures_util::stream::empty()))
        }))
        .build()
        .unwrap()
        .model("m");
    let open_resp_model = openai_compatible::provider("https://compat.example/v1")
        .model_with("m", ModelDefinition::api("responses"))
        .unwrap();

    assert!(client.can_compact(
        &Request::prompt(responses_model.clone(), "hi"),
        CompactionMechanism::Endpoint
    ));
    assert!(client.can_compact(
        &Request::prompt(responses_model, "hi"),
        CompactionMechanism::Trigger
    ));

    for unsupported in [chat_model.clone(), custom_model, open_resp_model] {
        assert!(!client.can_compact(
            &Request::prompt(unsupported.clone(), "hi"),
            CompactionMechanism::Endpoint
        ));
        assert!(!client.can_compact(
            &Request::prompt(unsupported.clone(), "hi"),
            CompactionMechanism::Trigger
        ));
        let err = client
            .compact(Request::prompt(unsupported.clone(), "hi"))
            .await
            .unwrap_err();
        assert!(
            matches!(err.reason(), AiErrorReason::Unsupported { operation, .. } if operation == "compact")
        );
        let err_trig = client
            .compact_checkpoint(Request::prompt(unsupported, "hi"))
            .await
            .unwrap_err();
        assert!(
            matches!(err_trig.reason(), AiErrorReason::Unsupported { operation, .. } if operation == "compact.trigger")
        );
    }
}

#[tokio::test]
async fn compaction_part_serialization_representation_and_fold_isolation() {
    let encrypted = CompactionPart::encrypted("openai", Some("cmp_1".into()), "opaque");
    assert!(encrypted.has_valid_representation());
    let summary = CompactionPart::summary("anthropic", None, Some("sum".into()));
    assert!(summary.has_valid_representation());
    let invalid = CompactionPart {
        provider: Some("openai".into()),
        id: None,
        text: None,
        summary: Some("both".into()),
        encrypted: Some("both".into()),
        native: None,
    };
    assert!(!invalid.has_valid_representation());

    let stream = opencode_ai::EventStream::new(Box::pin(futures_util::stream::iter([
        Ok(StreamEvent::Compaction(encrypted.clone())),
        Ok(StreamEvent::Finish(opencode_ai::FinishEvent {
            finish: opencode_ai::FinishDetails::new(opencode_ai::FinishReason::Stop),
            usage: None,
            message: None,
            native: None,
        })),
    ])));
    let res = stream.collect_response().await.unwrap();
    // Compaction part must never bleed into visible assistant text.
    assert_eq!(res.message.text(), "");
    assert_eq!(res.message.content.len(), 1);
    assert!(matches!(
        &res.message.content[0],
        AssistantContentPart::Compaction(c) if c.encrypted.as_deref() == Some("opaque")
    ));

    // CompactionResponse serializes `replacement` without a `messages` alias.
    let resp = CompactionResponse {
        replacement: vec![Message::assistant(res.message)],
        usage: None,
    };
    let val = serde_json::to_value(&resp).unwrap();
    assert!(val.get("replacement").is_some());
    assert!(val.get("messages").is_none());
}

// =============================================================================
// provider/compaction.test.ts (in-band context_management)
// =============================================================================

#[tokio::test]
async fn in_band_compaction_survives_generation_serialization_and_replay() {
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_clone = captured.clone();
    let checkpoint =
        json!({ "type": "compaction", "id": "cmp_1", "encrypted_content": "opaque_blob" });

    let transport = MockTransport::new(move |req| {
        let body = parse_body(&req);
        let n = {
            let mut list = cap_clone.lock().unwrap();
            list.push(body);
            list.len()
        };
        if n == 1 {
            sse_events(&[
                json!({ "type": "response.output_item.done", "output_index": 0, "item": checkpoint }),
                json!({ "type": "response.completed", "response": { "id": "resp_1", "output": [checkpoint] } }),
            ])
        } else {
            sse_events(&[
                json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "message", "id": "msg_1" } }),
                json!({ "type": "response.output_text.delta", "item_id": "msg_1", "delta": "ok" }),
                json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "message", "id": "msg_1", "content": [{ "type": "output_text", "text": "ok" }] } }),
                json!({ "type": "response.completed", "response": { "id": "resp_2" } }),
            ])
        }
    });

    let client = Client::builder().transport(transport).build().unwrap();
    let model = openai::provider().api_key("test").model("gpt-5.3-codex");
    let opts = OpenAiResponsesOptions::default()
        .context_management(vec![ContextManagementEntry::compaction(Some(100_000))]);

    let first = client
        .generate(Request::prompt(model.clone(), "hello").native(opts.clone()))
        .await
        .unwrap();
    // Round-trip message through JSON serialization.
    let serialized = serde_json::to_string(&first.message).unwrap();
    let deserialized: opencode_ai::AssistantMessage = serde_json::from_str(&serialized).unwrap();

    let second = client
        .generate(
            Request::messages(
                model,
                [
                    Message::user("hello"),
                    Message::assistant(deserialized),
                    Message::user("continue"),
                ],
            )
            .native(opts),
        )
        .await
        .unwrap();
    assert_eq!(second.message.text(), "ok");

    let bodies = captured.lock().unwrap();
    assert_eq!(
        bodies[0]["context_management"],
        json!([{ "type": "compaction", "compact_threshold": 100000 }])
    );
    assert_eq!(
        bodies[1]["input"][1],
        json!({ "type": "compaction", "id": "cmp_1", "encrypted_content": "opaque_blob" })
    );
}

#[tokio::test]
async fn recovers_terminal_compaction_mints_missing_id_and_rejects_late_or_incomplete() {
    let model = openai::provider().api_key("test").model("gpt-5.3-codex");

    // 1. Terminal compaction recovered when `output_item.done` was absent, and mints ID if missing.
    let client = Client::builder()
        .transport(MockTransport::new(|_| {
            sse_events(&[json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_1",
                    "output": [{ "type": "compaction", "encrypted_content": "enc_1" }]
                }
            })])
        }))
        .build()
        .unwrap();
    let res = client
        .generate(Request::prompt(model.clone(), "hi"))
        .await
        .unwrap();
    match &res.message.content[0] {
        AssistantContentPart::Compaction(cp) => {
            assert_eq!(cp.encrypted.as_deref(), Some("enc_1"));
            assert!(cp.id.as_deref().is_some_and(|id| id.starts_with("cmp_")));
        }
        other => panic!("expected compaction, got {other:?}"),
    }

    // 2. Rejects terminal compaction if output was already emitted.
    let client = Client::builder()
        .transport(MockTransport::new(|_| {
            sse_events(&[
                json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "message", "id": "msg_1" } }),
                json!({ "type": "response.output_text.delta", "item_id": "msg_1", "delta": "hi" }),
                json!({
                    "type": "response.completed",
                    "response": {
                        "id": "resp_1",
                        "output": [{ "type": "compaction", "id": "cmp_late", "encrypted_content": "enc" }]
                    }
                }),
            ])
        }))
        .build()
        .unwrap();
    let err = client
        .generate(Request::prompt(model.clone(), "hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // 3. Rejects incomplete compaction payload missing encrypted_content.
    let client = Client::builder()
        .transport(MockTransport::new(|_| {
            sse_events(&[
                json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "compaction", "id": "cmp_bad" } }),
                json!({ "type": "response.completed", "response": { "id": "resp_1" } }),
            ])
        }))
        .build()
        .unwrap();
    let err = client
        .generate(Request::prompt(model.clone(), "hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // 4. Rejects replaying a compaction part belonging to a different provider.
    let err = client
        .compile_request(&Request::messages(
            model,
            [Message::assistant_parts([
                AssistantContentPart::Compaction(CompactionPart::encrypted(
                    "anthropic",
                    Some("cmp_1".into()),
                    "enc",
                )),
            ])],
        ))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
}

// =============================================================================
// provider/explicit-compaction.test.ts (`/responses/compact`)
// =============================================================================

#[tokio::test]
async fn explicit_compaction_shares_headers_query_auth_middleware_and_filters_body() {
    let seen_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mw_paths = seen_paths.clone();

    let transport = MockTransport::new(|req| {
        assert_eq!(
            req.headers.get("x-default").map(String::as_str),
            Some("configured")
        );
        assert_eq!(
            req.headers.get("x-override").map(String::as_str),
            Some("request")
        );
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer test")
        );
        assert!(req.url.contains("api-version=fixture"));
        assert!(req.url.contains("trace=request"));

        let parsed = url::Url::parse(&req.url).unwrap();
        if parsed.path().ends_with("/compact") {
            let body = parse_body(&req);
            assert_eq!(body["model"], "overlaid");
            assert_eq!(body["instructions"], "request instructions");
            assert_eq!(body["previous_response_id"], "resp_previous");
            // Generation-only keys from http.body must not leak into /compact.
            assert!(body.get("store").is_none());
            assert!(body.get("stream").is_none());
            // Unknown native keys go through the same /compact filter as http.body: accepted ones are sent,
            // under http.body, and the rest are dropped.
            assert!(body.get("custom_native_flag").is_none());
            assert_eq!(body["prompt_cache_retention"], "24h");
            json_response(
                200,
                json!({
                    "object": "response.compaction",
                    "output": [
                        { "type": "message", "role": "developer", "content": "echoed system" },
                        { "type": "message", "role": "user", "id": "msg_1", "status": "completed", "content": [{ "type": "input_text", "text": "retained" }] },
                        { "type": "compaction", "id": "cmp_1", "encrypted_content": "opaque" }
                    ]
                }),
            )
        } else {
            sse_events(&[json!({ "type": "response.completed", "response": { "id": "resp_1" } })])
        }
    });

    let client = Client::builder().transport(transport).build().unwrap();
    let model = openai::provider()
        .api_key("test")
        .header("x-default", "configured")
        .header("x-override", "configured")
        .model_with(
            "gpt-5.4-mini",
            ModelDefinition::default()
                .http(HttpOptions::default().query_param("api-version", "fixture")),
        )
        .unwrap();

    let mut overlay = Map::new();
    overlay.insert("model".into(), json!("overlaid"));
    overlay.insert("instructions".into(), json!("request instructions"));
    overlay.insert("previous_response_id".into(), json!("resp_previous"));
    overlay.insert("store".into(), json!(false));
    overlay.insert("stream".into(), json!(true));

    let req = Request::prompt(model, "hello")
        .system("system instructions")
        .native_entry("custom_native_flag", true)
        .native_entry("prompt_cache_retention", "24h")
        .native_entry("previous_response_id", "resp_native")
        .http(
            HttpOptions::default()
                .header("x-override", "request")
                .query_param("trace", "request")
                .body(overlay),
        );

    let opts = RunOptions::new().middleware(middleware_fn(move |req, next| {
        let mw_paths = mw_paths.clone();
        async move {
            let p = url::Url::parse(&req.url).unwrap().path().to_owned();
            mw_paths.lock().unwrap().push(p);
            next.run(req).await
        }
    }));

    client
        .generate_with(req.clone(), opts.clone())
        .await
        .unwrap();
    let compacted = client.compact_with(req, opts).await.unwrap();
    // Echoed developer message must be stripped from `replacement`.
    assert_eq!(compacted.replacement.len(), 2);
    assert_eq!(
        *seen_paths.lock().unwrap(),
        vec!["/v1/responses", "/v1/responses/compact"]
    );
}

#[tokio::test]
async fn explicit_compaction_retains_messages_reasoning_media_detail_and_strict_phase() {
    let replayed: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let rep_clone = replayed.clone();

    let transport = MockTransport::new(move |req| {
        if req.url.ends_with("/compact") {
            json_response(
                200,
                json!({
                    "object": "response.compaction",
                    "output": [
                        {
                            "type": "message",
                            "role": "user",
                            "id": "msg_u1",
                            "status": "completed",
                            "content": [{ "type": "input_text", "text": "retained" }]
                        },
                        {
                            "type": "message",
                            "role": "assistant",
                            "id": "msg_a1",
                            "status": "completed",
                            "phase": "commentary",
                            "content": [
                                { "type": "output_text", "text": "First" },
                                { "type": "output_text", "text": "Second" }
                            ]
                        },
                        {
                            "type": "reasoning",
                            "id": "rs_1",
                            "summary": [
                                { "type": "summary_text", "text": "Thinking" },
                                { "type": "summary_text", "text": "More thinking" }
                            ],
                            "encrypted_content": "reasoning-state"
                        },
                        {
                            "type": "reasoning",
                            "id": "rs_2",
                            "summary": [],
                            "encrypted_content": "hidden-reasoning"
                        },
                        {
                            "type": "message",
                            "role": "user",
                            "id": "msg_media",
                            "content": [
                                { "type": "input_image", "image_url": "https://example.com/image.png", "detail": "high" },
                                { "type": "input_file", "filename": "report.pdf", "file_data": "data:application/pdf;base64,cGRm", "detail": "high" },
                                { "type": "input_file", "file_url": "https://example.com/report.pdf", "detail": "low" }
                            ]
                        },
                        { "type": "compaction", "id": "cmp_1", "encrypted_content": "opaque" }
                    ],
                    "usage": { "input_tokens": 50, "output_tokens": 10, "total_tokens": 60 }
                }),
            )
        } else {
            *rep_clone.lock().unwrap() = Some(parse_body(&req));
            sse_events(&[json!({ "type": "response.completed", "response": { "id": "resp_2" } })])
        }
    });

    let client = Client::builder().transport(transport).build().unwrap();
    let model = openai::provider().api_key("test").model("gpt-5.3-codex");

    let compacted = client
        .compact(Request::prompt(model.clone(), "hello"))
        .await
        .unwrap();
    assert_eq!(compacted.replacement.len(), 6);
    assert_eq!(
        compacted.usage.as_ref().and_then(|u| u.total_tokens),
        Some(60)
    );

    // Round-trip through serde and replay on `/responses`.
    let round_tripped: Vec<Message> =
        serde_json::from_str(&serde_json::to_string(&compacted.replacement).unwrap()).unwrap();
    client
        .generate(Request::messages(model, round_tripped))
        .await
        .unwrap();

    let body = replayed.lock().unwrap().clone().unwrap();
    let input = body["input"].as_array().unwrap();
    assert_eq!(input[1]["phase"], "commentary");
    assert_eq!(input[2]["type"], "reasoning");
    assert_eq!(input[2]["summary"].as_array().unwrap().len(), 2);
    assert_eq!(input[3]["encrypted_content"], "hidden-reasoning");
    assert_eq!(input[4]["content"][0]["detail"], "high");
    assert_eq!(input[4]["content"][1]["filename"], "report.pdf");
    assert_eq!(
        input[4]["content"][2]["file_url"],
        "https://example.com/report.pdf"
    );
    assert_eq!(input[5]["type"], "compaction");
}

#[tokio::test]
async fn explicit_compaction_rejects_invalid_outputs_and_preserves_http_context() {
    let bad_payloads = vec![
        // Missing checkpoint
        json!({ "object": "response.compaction", "output": [{ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "x" }] }] }),
        // Wrong object tag
        json!({ "object": "response", "output": [{ "type": "compaction", "encrypted_content": "e" }] }),
        // Strict MessagePhase rejects unknown phase!
        json!({
            "object": "response.compaction",
            "output": [
                { "type": "message", "role": "assistant", "phase": "thinking", "content": [{ "type": "output_text", "text": "x" }] },
                { "type": "compaction", "encrypted_content": "e" }
            ]
        }),
        // Empty content array
        json!({
            "object": "response.compaction",
            "output": [
                { "type": "message", "role": "user", "content": [] },
                { "type": "compaction", "encrypted_content": "e" }
            ]
        }),
        // input_file with BOTH file_url and file_data
        json!({
            "object": "response.compaction",
            "output": [
                { "type": "message", "role": "user", "content": [{ "type": "input_file", "file_url": "https://a", "file_data": "data:x;base64,YQ==" }] },
                { "type": "compaction", "encrypted_content": "e" }
            ]
        }),
        // Unknown output item type
        json!({
            "object": "response.compaction",
            "output": [
                { "type": "function_call", "call_id": "c1", "name": "f", "arguments": "{}" },
                { "type": "compaction", "encrypted_content": "e" }
            ]
        }),
    ];

    let model = openai::provider().api_key("test").model("gpt-5.4");
    for payload in bad_payloads {
        let p = payload.clone();
        let client = Client::builder()
            .transport(MockTransport::new(move |_| json_response(200, p.clone())))
            .build()
            .unwrap();
        let err = client
            .compact(Request::prompt(model.clone(), "hi"))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err.reason(),
                AiErrorReason::InvalidOutput {
                    http: Some(h),
                    body: Some(_),
                    ..
                } if h.status == 200
            ),
            "expected InvalidOutput with HTTP context for {payload}, got {err:?}"
        );
    }

    // Strict tool validation on `/compact`, while ignoring invalid generation-only `contextManagement`.
    let client = Client::builder()
        .transport(MockTransport::new(|_| {
            json_response(
                200,
                json!({
                    "object": "response.compaction",
                    "output": [{ "type": "compaction", "id": "cmp_1", "encrypted_content": "ok" }]
                }),
            )
        }))
        .build()
        .unwrap();

    let mut bad_native = Map::new();
    bad_native.insert("unsupported".into(), json!({}));
    let bad_tool = ToolDefinition::new("bad", "bad", Map::new()).with_native(bad_native);
    let err = client
        .compact(Request::prompt(model.clone(), "hi").tools([bad_tool]))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));

    // Unrelated invalid `contextManagement` fails generation, succeeds on `/compact`.
    let req = Request::prompt(model, "hi").native_entry("contextManagement", "invalid");
    assert!(matches!(
        client.generate(req.clone()).await.unwrap_err().reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    let ok = client.compact(req).await.unwrap();
    assert_eq!(ok.replacement.len(), 1);
}

// =============================================================================
// provider/checkpoint.test.ts (`compaction_trigger`)
// =============================================================================

#[tokio::test]
async fn trigger_compaction_keeps_controls_correlates_idless_and_rejects_bad_inputs() {
    let checkpoint = json!({ "type": "compaction", "id": "cmp_1", "encrypted_content": "opaque" });
    let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let cap_clone = captured.clone();

    let client = Client::builder()
        .transport(MockTransport::new(move |req| {
            assert_eq!(
                req.headers.get("x-beta-features").map(String::as_str),
                Some("remote_compaction_v2")
            );
            assert!(req.url.contains("trace=request"));
            *cap_clone.lock().unwrap() = Some(parse_body(&req));
            sse_events(&[json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_1",
                    "output": [checkpoint],
                    "usage": {
                        "input_tokens": 100,
                        "input_tokens_details": { "cached_tokens": 40 },
                        "output_tokens": 5,
                        "total_tokens": 105
                    }
                }
            })])
        }))
        .build()
        .unwrap();

    let model = openai::provider().api_key("fixture").model("gpt-5.5");
    let schema: Map<String, Value> =
        serde_json::from_value(json!({ "type": "object", "properties": {} })).unwrap();
    let mut overlay = Map::new();
    overlay.insert(
        "text".into(),
        json!({ "verbosity": "high", "format": { "type": "json_object" } }),
    );
    overlay.insert("tool_choice".into(), json!("required"));

    let req = Request::prompt(model.clone(), "hello")
        .system("Keep the context")
        .affinity("session-key")
        .max_tokens(20_000)
        .tools([ToolDefinition::new("lookup", "Lookup", schema)])
        .tool_choice(ToolChoice::tool("lookup"))
        .native_entry("store", true)
        .native_entry("textVerbosity", "low")
        .http(
            HttpOptions::default()
                .header("x-beta-features", "remote_compaction_v2")
                .query_param("trace", "request")
                .body(overlay),
        );

    let res = client.compact_checkpoint(req).await.unwrap();
    assert_eq!(res.response_id, "resp_1");
    assert_eq!(res.checkpoint.id.as_deref(), Some("cmp_1"));
    assert_eq!(res.checkpoint.encrypted.as_deref(), Some("opaque"));
    assert_eq!(
        res.usage.as_ref().and_then(|u| u.cache_read_input_tokens),
        Some(40)
    );

    let body = captured.lock().unwrap().clone().unwrap();
    assert_eq!(body["max_output_tokens"], 20_000);
    assert_eq!(body["text"]["verbosity"], "high");
    assert_eq!(body["tool_choice"], "required");
    assert_eq!(
        body["input"].as_array().unwrap().last().unwrap(),
        &json!({ "type": "compaction_trigger" })
    );

    // Rejects caller-supplied input / previous_response_id / conversation / stream: false before I/O.
    for (k, v) in [
        ("input", json!([])),
        ("previous_response_id", json!("resp_0")),
        ("conversation", json!("conv_0")),
        ("stream", json!(false)),
    ] {
        let mut bad = Map::new();
        bad.insert(k.into(), v);
        let err = client
            .compact_checkpoint(
                Request::prompt(model.clone(), "hi").http(HttpOptions::default().body(bad)),
            )
            .await
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    }

    // Correlates ID-less checkpoint across repeated output_item events & ignores other output.
    let idless = json!({ "type": "compaction", "encrypted_content": "opaque" });
    let idless_client = Client::builder()
        .transport(MockTransport::new(move |_| {
            sse_events(&[
                json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "function_call", "id": "fc_1", "name": "x", "arguments": "not json" } }),
                json!({ "type": "response.output_text.delta", "delta": "ignored" }),
                json!({ "type": "response.output_item.added", "output_index": 1, "item": { "type": "compaction" } }),
                json!({ "type": "response.output_item.done", "output_index": 1, "item": idless }),
                json!({ "type": "response.output_item.done", "output_index": 1, "item": idless }),
                json!({ "type": "response.completed", "response": { "id": "resp_idless", "output": [{ "type": "function_call", "id": "fc_1" }, idless] } }),
            ])
        }))
        .build()
        .unwrap();
    let res = idless_client
        .compact_checkpoint(Request::prompt(model.clone(), "hi"))
        .await
        .unwrap();
    assert_eq!(res.checkpoint.encrypted.as_deref(), Some("opaque"));
    assert!(res.checkpoint.id.is_some());

    // Rejects bad terminal states: clean EOF, incomplete, missing response ID, mismatched response ID,
    // mutated checkpoint, duplicate in another slot, zero checkpoints, two checkpoints.
    let bad_streams: Vec<Vec<Value>> = vec![
        vec![],
        vec![json!({ "type": "response.incomplete", "response": { "id": "r1" } })],
        vec![
            json!({ "type": "response.completed", "response": { "output": [{ "type": "compaction", "id": "c1", "encrypted_content": "e" }] } }),
        ],
        vec![
            json!({ "type": "response.created", "response": { "id": "r1" } }),
            json!({ "type": "response.completed", "response": { "id": "r2", "output": [{ "type": "compaction", "id": "c1", "encrypted_content": "e" }] } }),
        ],
        vec![
            json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "compaction", "id": "c1", "encrypted_content": "e1" } }),
            json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "compaction", "id": "c1", "encrypted_content": "e2" } }),
        ],
        vec![
            json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "compaction", "id": "c1", "encrypted_content": "e1" } }),
            json!({ "type": "response.output_item.done", "output_index": 1, "item": { "type": "compaction", "id": "c1", "encrypted_content": "e1" } }),
        ],
        vec![json!({ "type": "response.completed", "response": { "id": "r1", "output": [] } })],
        vec![json!({
            "type": "response.completed",
            "response": {
                "id": "r1",
                "output": [
                    { "type": "compaction", "id": "c1", "encrypted_content": "e1" },
                    { "type": "compaction", "id": "c2", "encrypted_content": "e2" }
                ]
            }
        })],
    ];
    for events in bad_streams {
        let evs = events.clone();
        let c = Client::builder()
            .transport(MockTransport::new(move |_| sse_events(&evs)))
            .build()
            .unwrap();
        let err = c
            .compact_checkpoint(Request::prompt(model.clone(), "hi"))
            .await
            .unwrap_err();
        assert!(
            matches!(err.reason(), AiErrorReason::InvalidOutput { .. }),
            "expected InvalidOutput for {events:?}, got {err:?}"
        );
    }
}

// =============================================================================
// provider/compaction-websocket.test.ts
// =============================================================================

struct ScriptedWsConnector {
    sent: Arc<Mutex<Vec<Value>>>,
    responses: Arc<Mutex<Vec<Vec<Value>>>>,
}

struct ScriptedWsChannel {
    sent: Arc<Mutex<Vec<Value>>>,
    responses: Arc<Mutex<Vec<Vec<Value>>>>,
    current_queue: std::collections::VecDeque<String>,
}

impl WebSocketConnector for ScriptedWsConnector {
    fn connect(
        &self,
        _session: &str,
        _handshake: WebSocketHandshake,
    ) -> opencode_ai::transport::WsBoxFuture<'_, opencode_ai::Result<Box<dyn WebSocketChannel>>>
    {
        let sent = self.sent.clone();
        let responses = self.responses.clone();
        Box::pin(async move {
            Ok(Box::new(ScriptedWsChannel {
                sent,
                responses,
                current_queue: std::collections::VecDeque::new(),
            }) as Box<dyn WebSocketChannel>)
        })
    }
}

impl WebSocketChannel for ScriptedWsChannel {
    fn send(
        &mut self,
        frame: WebSocketFrame,
    ) -> opencode_ai::transport::WsBoxFuture<'_, opencode_ai::Result<()>> {
        let WebSocketFrame::Text(text) = frame else {
            panic!("expected text frame");
        };
        let parsed: Value = serde_json::from_str(&text).unwrap();
        self.sent.lock().unwrap().push(parsed);
        let next_batch = self.responses.lock().unwrap().remove(0);
        self.current_queue = next_batch
            .into_iter()
            .map(|v| serde_json::to_string(&v).unwrap())
            .collect();
        Box::pin(async { Ok(()) })
    }

    fn recv(
        &mut self,
    ) -> opencode_ai::transport::WsBoxFuture<'_, opencode_ai::Result<Option<WebSocketFrame>>> {
        let item = self.current_queue.pop_front().map(WebSocketFrame::Text);
        Box::pin(async move { Ok(item) })
    }

    fn close(&mut self) -> opencode_ai::transport::WsBoxFuture<'_, opencode_ai::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn websocket_preserves_compaction_options_and_trigger_clears_continuation_baseline() {
    let checkpoint = json!({ "type": "compaction", "id": "cmp_ws", "encrypted_content": "opaque" });
    let sent = Arc::new(Mutex::new(Vec::new()));
    let connector = Arc::new(ScriptedWsConnector {
        sent: sent.clone(),
        responses: Arc::new(Mutex::new(vec![
            // Call 1: normal generation emitting in-band compaction
            vec![
                json!({ "type": "response.created", "response": { "id": "resp_1" } }),
                json!({ "type": "response.output_item.done", "output_index": 0, "item": checkpoint }),
                json!({ "type": "response.completed", "response": { "id": "resp_1", "output": [checkpoint] } }),
            ],
            // Call 2: trigger compaction (must clear continuation baseline on same socket)
            vec![
                json!({ "type": "response.created", "response": { "id": "resp_2" } }),
                json!({ "type": "response.output_item.done", "output_index": 0, "item": checkpoint }),
                json!({ "type": "response.completed", "response": { "id": "resp_2", "output": [checkpoint] } }),
            ],
            // Call 3: follow-up after trigger must send full input (no previous_response_id)
            vec![
                json!({ "type": "response.created", "response": { "id": "resp_3" } }),
                json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "message", "id": "msg_3" } }),
                json!({ "type": "response.output_text.delta", "item_id": "msg_3", "delta": "done" }),
                json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "message", "id": "msg_3", "content": [{ "type": "output_text", "text": "done" }] } }),
                json!({ "type": "response.completed", "response": { "id": "resp_3" } }),
            ],
        ])),
    });

    let pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(connector)
            .fallback(WebSocketFallback::Never),
    )
    .unwrap();
    let client = Client::builder()
        .websocket_pool_arc(pool.clone())
        .build()
        .unwrap();

    let model = openai::provider().api_key("test").model("gpt-5.3-codex");
    let ws = RunOptions::new().websocket(WebSocketOptions::session("cmp-sess"));
    let opts = OpenAiResponsesOptions::default()
        .context_management(vec![ContextManagementEntry::compaction(Some(100_000))]);

    let first = client
        .generate_with(
            Request::prompt(model.clone(), "hello").native(opts.clone()),
            ws.clone(),
        )
        .await
        .unwrap();
    assert!(matches!(
        first.message.content[0],
        AssistantContentPart::Compaction(_)
    ));

    let trigger_res = client
        .compact_checkpoint_with(
            Request::messages(
                model.clone(),
                [
                    Message::user("hello"),
                    Message::assistant(first.message),
                    Message::user("continue"),
                ],
            )
            .native(opts.clone()),
            ws.clone(),
        )
        .await
        .unwrap();
    assert_eq!(trigger_res.response_id, "resp_2");

    let third = client
        .generate_with(
            Request::messages(
                model,
                [
                    Message::assistant_parts([AssistantContentPart::Compaction(
                        trigger_res.checkpoint,
                    )]),
                    Message::user("after"),
                ],
            )
            .native(opts),
            ws,
        )
        .await
        .unwrap();
    assert_eq!(third.message.text(), "done");

    {
        let frames = sent.lock().unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(
            frames[0]["context_management"],
            json!([{ "type": "compaction", "compact_threshold": 100000 }])
        );
        assert!(frames[0].get("stream").is_none());
        // Call 3 after trigger must NOT carry previous_response_id.
        assert!(frames[2].get("previous_response_id").is_none());
        assert_eq!(frames[2]["input"][0]["type"], "compaction");
    }
    pool.close_all().await;
}

// Unused imports check helper for media/phase symbols used above.
#[test]
fn message_phase_is_strict() {
    assert_eq!(
        serde_json::from_str::<MessagePhase>("\"commentary\"").unwrap(),
        MessagePhase::Commentary
    );
    assert_eq!(
        serde_json::from_str::<MessagePhase>("\"final_answer\"").unwrap(),
        MessagePhase::FinalAnswer
    );
    assert!(serde_json::from_str::<MessagePhase>("\"unknown\"").is_err());

    let _ = (
        MediaPart::new(MediaAsset::url("https://example.com/a.png", "image/png")),
        UserContentPart::Text(TextPart::new("x")),
        ToolResultPart::new("id", "name", ToolResultValue::text("ok")),
    );
}
