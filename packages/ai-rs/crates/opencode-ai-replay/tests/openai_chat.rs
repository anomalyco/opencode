//! Cross-language conformance tests replaying `packages/ai/test/fixtures/recordings/` IN PLACE.
//!
//! If Rust builds a request that diverges from the recorded TypeScript request (URL, method,
//! headers, or canonical JSON body), the cassette replayer fails the test immediately.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use opencode_ai::providers::{openai_compatible, opencode};
use opencode_ai::schema::options::MaxTokensField;
use opencode_ai::{
    AiErrorReason, AssistantContentPart, Client, Compatibility, FinishReason, HttpOptions, Message,
    RunOptions, StreamEvent, TextRequest, ToolCallPart, ToolChoice, ToolDefinition,
    ToolResultContentPart, ToolResultPart, ToolResultValue, middleware_fn,
};
use opencode_ai_replay::{CassetteTransport, ReplayOptions};
use serde_json::{Map, json};

fn client_for(cassette: &str, options: ReplayOptions) -> (Client, CassetteTransport) {
    let transport = CassetteTransport::load(cassette, options).expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    (client, transport)
}

fn weather_tool() -> ToolDefinition {
    let schema: Map<String, serde_json::Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string" } },
        "required": ["city"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new("get_weather", "Get current weather for a city.", schema)
}

#[tokio::test]
async fn replays_togetherai_streams_text() {
    let (client, transport) = client_for(
        "openai-compatible-chat/togetherai-streams-text",
        ReplayOptions::default(),
    );

    let model =
        openai_compatible::OpenAiCompatible::with_id("togetherai", "https://api.together.xyz/v1")
            .api_key("fixture")
            .model("meta-llama/Llama-3.3-70B-Instruct-Turbo");

    let req = TextRequest::prompt(model, "Reply with exactly: Hello!")
        .system("You are concise.")
        .max_tokens(20)
        .temperature(0.0);

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert_eq!(res.message.text().trim(), "Hello!");
    let usage = res.usage.expect("usage reported");
    assert!(usage.input_tokens.unwrap_or(0) > 0);
    assert!(usage.output_tokens.unwrap_or(0) > 0);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_togetherai_streams_tool_call() {
    let (client, transport) = client_for(
        "openai-compatible-chat/togetherai-streams-tool-call",
        ReplayOptions::default(),
    );

    let model =
        openai_compatible::OpenAiCompatible::with_id("togetherai", "https://api.together.xyz/v1")
            .api_key("fixture")
            .model("meta-llama/Llama-3.3-70B-Instruct-Turbo");

    let req = TextRequest::prompt(model, "Call get_weather with city exactly Paris.")
        .system("Call tools exactly as requested.")
        .tools([weather_tool()])
        .tool_choice(ToolChoice::tool("get_weather"))
        .max_tokens(80)
        .temperature(0.0);

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::ToolCalls);
    let calls = res.message.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "get_weather");
    assert_eq!(calls[0].input["city"], "Paris");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_gemini_parallel_tool_signatures_two_step_loop() {
    let (client, transport) = client_for(
        "openai-compatible-chat/gemini-parallel-tool-signatures",
        ReplayOptions::default(),
    );

    let model = openai_compatible::OpenAiCompatible::with_id(
        "google",
        "https://generativelanguage.googleapis.com/v1beta/openai",
    )
    .api_key("fixture")
    .model("gemini-3.8-flash");

    let first_req = TextRequest::prompt(
        model.clone(),
        "What is the weather in Paris and in Tokyo?",
    )
    .system(
        "Call get_weather for every requested city in parallel, then answer in one short sentence.",
    )
    .tools([weather_tool()]);

    let first = client.generate(first_req).await.unwrap();
    let calls = first.message.tool_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].input, json!({ "city": "Paris" }));
    assert_eq!(calls[1].input, json!({ "city": "Tokyo" }));

    // Verify Gemini thought_signature arrived in `native["google"]["extraContent"]`.
    let sig = calls[0]
        .native
        .as_ref()
        .and_then(|m| m.get("google"))
        .and_then(|g| g.get("extraContent"))
        .and_then(|e| e.get("google"))
        .and_then(|g| g.get("thought_signature"))
        .and_then(|s| s.as_str());
    assert!(
        sig.is_some_and(|s| !s.is_empty()),
        "expected thought_signature in native metadata"
    );

    // Step 2: replay the complete assistant message (preserving thought_signature) + tool results.
    let mut history = vec![
        Message::user("What is the weather in Paris and in Tokyo?"),
        Message::assistant(first.message.clone()),
    ];
    for call in calls {
        let result = if call.input["city"] == "Paris" {
            json!({ "temperature": 22, "condition": "sunny" })
        } else {
            json!({ "temperature": 0, "condition": "unknown" })
        };
        history.push(Message::tool(ToolResultPart::new(
            &call.id,
            &call.name,
            ToolResultValue::json(result),
        )));
    }

    let second_req = TextRequest::messages(model, history)
        .system("Call get_weather for every requested city in parallel, then answer in one short sentence.")
        .tools([weather_tool()]);

    let second = client.generate(second_req).await.unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    assert!(second.message.tool_calls().is_empty());
    let answer = second.message.text();
    assert!(answer.contains("Paris"), "expected Paris in {answer:?}");
    assert!(answer.contains("Tokyo"), "expected Tokyo in {answer:?}");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_opencode_answers_over_chat_completions() {
    let (client, transport) = client_for(
        "opencode/answers-over-chat-completions",
        ReplayOptions::default(),
    );

    let model = opencode::OpenCode::from_env()
        .api_key("fixture")
        .model("deepseek-v4.1-flash");
    let text = client
        .text(TextRequest::prompt(model, "Reply with exactly one word: hello").max_tokens(1024))
        .await
        .unwrap();
    assert!(text.to_ascii_lowercase().contains("hello"), "got {text:?}");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_cerebras_and_deepinfra_with_small_sse_chunks() {
    // Cerebras with 7-byte chunk splitting to stress incremental SSE & UTF-8 framing.
    let (client, transport) = client_for(
        "cerebras-chat/cerebras-gpt-oss-120b-text",
        ReplayOptions {
            chunk_size: Some(7),
            ..ReplayOptions::default()
        },
    );
    let model =
        openai_compatible::OpenAiCompatible::with_id("cerebras", "https://api.cerebras.ai/v1")
            .api_key("fixture")
            .model("gpt-oss-120b");
    let res = client
        .generate(
            TextRequest::prompt(model, "Reply exactly with: Hello!")
                .system("You are concise.")
                .max_tokens(256),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(res.message.text().contains("Hello!"));
    transport.assert_exhausted();

    // DeepInfra sets compatibility.max_tokens_field = max_tokens.
    let (client, transport) = client_for(
        "deepinfra-chat/deepinfra-llama-3-3-70b-text",
        ReplayOptions::default(),
    );
    let model = openai_compatible::OpenAiCompatible::with_id(
        "deepinfra",
        "https://api.deepinfra.com/v1/openai",
    )
    .api_key("fixture")
    .model_with(
        "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        opencode_ai::provider::ModelDefinition::default().compatibility(Compatibility {
            max_tokens_field: Some(MaxTokensField::MaxTokens),
            ..Compatibility::default()
        }),
    )
    .unwrap();
    let res = client
        .generate(
            TextRequest::prompt(model, "Reply exactly with: Hello!")
                .system("You are concise.")
                .max_tokens(40)
                .temperature(0.0),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(res.message.text().contains("Hello!"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn passes_unknown_native_options_and_applies_http_body_overlay() {
    let transport = CassetteTransport::load(
        "opencode/answers-over-chat-completions",
        ReplayOptions::default(),
    )
    .unwrap();
    let client = Client::builder()
        .transport(Arc::new(transport))
        .build()
        .unwrap();
    let model = opencode::OpenCode::from_env()
        .api_key("fixture")
        .model("deepseek-v4.1-flash");

    let req = TextRequest::prompt(model, "hi")
        .max_tokens(100)
        .reasoning(opencode_ai::ReasoningEffort::High)
        .http(HttpOptions::default().body(json!({
            "max_completion_tokens": 9999,
            "custom_overlay": { "flag": true },
            "future_wire_param": { "enabled": true }
        })));

    let compiled = client.compile_request(&req).unwrap();
    assert_eq!(compiled.body["reasoning_effort"], "high");
    assert_eq!(
        compiled.body["future_wire_param"],
        json!({ "enabled": true })
    );
    assert_eq!(compiled.body["max_completion_tokens"], 9999);
    assert_eq!(compiled.body["custom_overlay"], json!({ "flag": true }));
    // Typed native key must not leak verbatim under its camelCase name.
    assert!(compiled.body.get("reasoningEffort").is_none());
}

#[tokio::test]
async fn text_rejects_non_stop_finish_with_incomplete_and_partial_and_runs_middleware() {
    use std::collections::BTreeMap;

    use bytes::Bytes;
    use futures_util::future::BoxFuture;
    use opencode_ai::Transport;
    use opencode_ai::transport::{HttpRequest, HttpResponse, TransportError};

    struct LengthTransport;
    impl Transport for LengthTransport {
        fn send(&self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            Box::pin(async {
                let sse = concat!(
                    "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"partial\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
                    "data: [DONE]\n\n",
                );
                let mut headers = BTreeMap::new();
                headers.insert("content-type".into(), "text/event-stream".into());
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(futures_util::stream::iter([Ok(Bytes::from_static(
                        sse.as_bytes(),
                    ))])),
                })
            })
        }
    }

    let client_hits = Arc::new(AtomicUsize::new(0));
    let call_hits = Arc::new(AtomicUsize::new(0));
    let c1 = client_hits.clone();
    let c2 = call_hits.clone();

    let client = Client::builder()
        .transport(Arc::new(LengthTransport))
        .middleware(middleware_fn(move |req, next| {
            let c1 = c1.clone();
            async move {
                c1.fetch_add(1, Ordering::SeqCst);
                next.run(req).await
            }
        }))
        .build()
        .unwrap();

    let model =
        openai_compatible::OpenAiCompatible::with_id("togetherai", "https://api.together.xyz/v1")
            .api_key("fixture")
            .model("meta-llama/Llama-3.3-70B-Instruct-Turbo");

    let req = TextRequest::prompt(model, "Write a long story.")
        .max_tokens(10)
        .temperature(0.0);

    let opts = RunOptions::new().middleware(middleware_fn(move |req, next| {
        let c2 = c2.clone();
        async move {
            c2.fetch_add(1, Ordering::SeqCst);
            next.run(req).await
        }
    }));

    let err = client.text(req).run_options(opts).await.unwrap_err();
    assert_eq!(client_hits.load(Ordering::SeqCst), 1);
    assert_eq!(call_hits.load(Ordering::SeqCst), 1);
    assert!(
        matches!(err.reason(), AiErrorReason::Incomplete { finish, .. } if finish.reason == FinishReason::Length)
    );
    assert!(err.partial().is_some());
}

#[tokio::test]
async fn merges_typed_chat_options_and_rejects_mismatched_native_options() {
    let client = Client::builder().build().unwrap();
    let model = opencode::OpenCode::from_env()
        .api_key("fixture")
        .model("deepseek-v4.1-flash");

    let compiled = client
        .compile_request(
            &TextRequest::prompt(model.clone(), "hi")
                .reasoning(opencode_ai::ReasoningEffort::Low)
                .native(
                    opencode_ai::providers::openai::OpenAiChatOptions::new()
                        .service_tier("priority"),
                )
                .http(HttpOptions::default().body(json!({ "provider_extra": 42 }))),
        )
        .unwrap();
    assert_eq!(compiled.body["reasoning_effort"], "low");
    assert_eq!(compiled.body["service_tier"], "priority");
    assert_eq!(compiled.body["provider_extra"], 42);
    assert!(compiled.body.get("reasoningEffort").is_none());

    // Passing Anthropic options to an OpenAI Chat model is rejected with InvalidRequest.
    let mismatch = client
        .compile_request(
            &TextRequest::prompt(model.clone(), "hi")
                .native(opencode_ai::providers::anthropic::AnthropicOptions::new()),
        )
        .unwrap_err();
    assert!(matches!(
        mismatch.reason(),
        opencode_ai::AiErrorReason::InvalidRequest { .. }
    ));

    // Non-object http.body is rejected with InvalidRequest.
    let bad_body = client
        .compile_request(
            &TextRequest::prompt(model, "hi").http(HttpOptions::default().body(json!([1, 2, 3]))),
        )
        .unwrap_err();
    assert!(matches!(
        bad_body.reason(),
        opencode_ai::AiErrorReason::InvalidRequest { .. }
    ));
}

#[tokio::test]
async fn stream_emits_raw_events_when_include_raw_is_enabled() {
    let (client, transport) = client_for(
        "openai-compatible-chat/togetherai-streams-text",
        ReplayOptions::default(),
    );
    let model =
        openai_compatible::OpenAiCompatible::with_id("togetherai", "https://api.together.xyz/v1")
            .api_key("fixture")
            .model("meta-llama/Llama-3.3-70B-Instruct-Turbo");

    let req = TextRequest::prompt(model, "Reply with exactly: Hello!")
        .system("You are concise.")
        .max_tokens(20)
        .temperature(0.0)
        .include_raw(true);

    let mut stream = client.stream(req).await.unwrap();
    let mut raw_count = 0usize;
    let mut saw_finish = false;
    while let Some(ev) = stream.next().await {
        match ev.unwrap() {
            StreamEvent::Raw(_) => raw_count += 1,
            StreamEvent::Finish(_) => saw_finish = true,
            _ => {}
        }
    }
    assert!(raw_count > 0);
    assert!(saw_finish);
    transport.assert_exhausted();
}

#[test]
fn system_updates_capability_emits_standalone_system_message() {
    let client = Client::default();
    let model = opencode::OpenCode::from_env()
        .api_key("test")
        .model("deepseek-v4.1-flash");
    let step1 = client
        .compile_request(&TextRequest::messages(
            model.clone(),
            vec![Message::user("Before.")],
        ))
        .unwrap();
    let step2 = client
        .compile_request(&TextRequest::messages(
            model,
            vec![
                Message::user("Before."),
                Message::system("New instructions."),
                Message::assistant_text("After."),
            ],
        ))
        .unwrap();
    assert_eq!(step2.body["messages"][0], step1.body["messages"][0]);
    assert_eq!(
        step2.body["messages"],
        json!([
            { "role": "user", "content": "Before." },
            { "role": "system", "content": "New instructions." },
            { "role": "assistant", "content": "After.", "reasoning_content": "" }
        ])
    );
}

fn devstral() -> opencode_ai::Model {
    openai_compatible::OpenAiCompatible::with_id("llama", "http://127.0.0.1:8080/v1")
        .api_key("test")
        .model("devstral-small-2")
}

#[test]
fn bridges_a_system_update_sent_as_a_user_message_after_a_tool_result() {
    let prepared =
        Client::default()
            .compile_request(&TextRequest::messages(
                devstral(),
                vec![
                    Message::user("Edit AGENTS.md."),
                    Message::assistant_parts(vec![AssistantContentPart::ToolCall(
                        ToolCallPart::new("call_edit", "edit", json!({})),
                    )]),
                    Message::tool_results(vec![ToolResultPart::new(
                        "call_edit",
                        "edit",
                        ToolResultValue::text("ok"),
                    )]),
                    Message::system("Instructions updated."),
                ],
            ))
            .unwrap();
    let roles: Vec<_> = prepared.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool", "assistant", "user"]);
    assert_eq!(
        prepared.body["messages"][3],
        json!({ "role": "assistant", "content": "Tool result received." })
    );
}

#[test]
fn bridges_image_tool_results_before_their_synthetic_user_message() {
    let prepared =
        Client::default()
            .compile_request(&TextRequest::messages(
                devstral(),
                vec![
                    Message::assistant_parts(vec![AssistantContentPart::ToolCall(
                        ToolCallPart::new("call_image", "read", json!({})),
                    )]),
                    Message::tool_results(vec![ToolResultPart::new(
                        "call_image",
                        "read",
                        ToolResultValue::content([ToolResultContentPart::File {
                            uri: Some("data:image/png;base64,AAECAw==".into()),
                            data: None,
                            mime: "image/png".into(),
                            filename: Some("pixel.png".into()),
                        }]),
                    )]),
                ],
            ))
            .unwrap();
    let roles: Vec<_> = prepared.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["assistant", "tool", "assistant", "user"]);
    assert_eq!(
        prepared.body["messages"][2],
        json!({ "role": "assistant", "content": "Tool result received." })
    );
}

#[test]
fn merges_consecutive_user_messages_when_the_template_needs_alternating_roles() {
    let prepared = Client::default()
        .compile_request(&TextRequest::messages(
            devstral(),
            vec![
                Message::user("Before."),
                Message::assistant_parts(vec![AssistantContentPart::Reasoning(
                    opencode_ai::ReasoningPart::new("hidden"),
                )]),
                Message::user("Retry."),
            ],
        ))
        .unwrap();
    assert_eq!(
        prepared.body["messages"],
        json!([{ "role": "user", "content": "Before.\nRetry." }])
    );
}

#[test]
fn labels_named_hoisted_tool_media_and_skips_unnamed_empty_and_pdf_attachments() {
    let client = Client::default();
    let model = openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.com/v1")
        .api_key("test")
        .model("gpt-4.1-mini");

    let req = TextRequest::messages(
        model,
        vec![
            Message::assistant_parts(vec![
                AssistantContentPart::ToolCall(ToolCallPart::new(
                    "call_1",
                    "read",
                    json!({ "path": "first.png" }),
                )),
                AssistantContentPart::ToolCall(ToolCallPart::new(
                    "call_2",
                    "read",
                    json!({ "path": "second.jpg" }),
                )),
                AssistantContentPart::ToolCall(ToolCallPart::new(
                    "call_3",
                    "read",
                    json!({ "path": "clip.mp3" }),
                )),
                AssistantContentPart::ToolCall(ToolCallPart::new(
                    "call_4",
                    "read",
                    json!({ "path": "clip.mp4" }),
                )),
                AssistantContentPart::ToolCall(ToolCallPart::new(
                    "call_5",
                    "read",
                    json!({ "path": "report.pdf" }),
                )),
            ]),
            Message::tool_results(vec![
                ToolResultPart::new(
                    "call_1",
                    "read",
                    ToolResultValue::content([
                        ToolResultContentPart::Text {
                            text: "Image read successfully: first.png [image/png]".into(),
                        },
                        ToolResultContentPart::File {
                            uri: Some("data:image/png;base64,AAEC".into()),
                            data: None,
                            mime: "image/png".into(),
                            filename: Some("first.png".into()),
                        },
                        ToolResultContentPart::File {
                            uri: Some("data:image/png;base64,AQID".into()),
                            data: None,
                            mime: "image/png".into(),
                            filename: Some(String::new()),
                        },
                    ]),
                ),
                ToolResultPart::new(
                    "call_2",
                    "read",
                    ToolResultValue::content([
                        ToolResultContentPart::Text {
                            text: "Image read successfully: second.jpg [image/jpeg]".into(),
                        },
                        ToolResultContentPart::File {
                            uri: Some("data:image/jpeg;base64,/9j/".into()),
                            data: None,
                            mime: "image/jpeg".into(),
                            filename: Some("second.jpg".into()),
                        },
                        ToolResultContentPart::File {
                            uri: Some("data:image/webp;base64,UklG".into()),
                            data: None,
                            mime: "image/webp".into(),
                            filename: None,
                        },
                    ]),
                ),
                ToolResultPart::new(
                    "call_3",
                    "read",
                    ToolResultValue::content([ToolResultContentPart::File {
                        uri: Some("data:audio/mpeg;base64,SUQz".into()),
                        data: None,
                        mime: "audio/mpeg".into(),
                        filename: Some("clip.mp3".into()),
                    }]),
                ),
                ToolResultPart::new(
                    "call_4",
                    "read",
                    ToolResultValue::content([ToolResultContentPart::File {
                        uri: Some("https://example.com/clip.mp4".into()),
                        data: None,
                        mime: "video/mp4".into(),
                        filename: Some("clip.mp4".into()),
                    }]),
                ),
                ToolResultPart::new(
                    "call_5",
                    "read",
                    ToolResultValue::content([ToolResultContentPart::File {
                        uri: Some("data:application/pdf;base64,JVBERi0=".into()),
                        data: None,
                        mime: "application/pdf".into(),
                        filename: Some("report.pdf".into()),
                    }]),
                ),
            ]),
        ],
    );

    let compiled = client.compile_request(&req).unwrap();
    let messages = compiled.body["messages"].as_array().unwrap();
    assert_eq!(
        &messages[1..],
        &[
            json!({ "role": "tool", "tool_call_id": "call_1", "content": "Image read successfully: first.png [image/png]" }),
            json!({ "role": "tool", "tool_call_id": "call_2", "content": "Image read successfully: second.jpg [image/jpeg]" }),
            json!({ "role": "tool", "tool_call_id": "call_3", "content": "" }),
            json!({ "role": "tool", "tool_call_id": "call_4", "content": "" }),
            json!({ "role": "tool", "tool_call_id": "call_5", "content": "" }),
            json!({
                "role": "user",
                "content": [
                    { "type": "text", "text": "first.png" },
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAEC" } },
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,AQID" } },
                    { "type": "text", "text": "second.jpg" },
                    { "type": "image_url", "image_url": { "url": "data:image/jpeg;base64,/9j/" } },
                    { "type": "image_url", "image_url": { "url": "data:image/webp;base64,UklG" } },
                    { "type": "text", "text": "clip.mp3" },
                    { "type": "input_audio", "input_audio": { "data": "SUQz", "format": "mp3" } },
                    { "type": "text", "text": "clip.mp4" },
                    { "type": "video_url", "video_url": { "url": "https://example.com/clip.mp4" } },
                    { "type": "file", "file": { "filename": "report.pdf", "file_data": "data:application/pdf;base64,JVBERi0=" } }
                ]
            }),
        ]
    );
}
