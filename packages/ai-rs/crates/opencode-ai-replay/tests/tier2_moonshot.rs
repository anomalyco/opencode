//! Conformance & unit tests for Moonshot Open Platform (Chat, Messages, Responses).
//!
//! Ports `packages/ai/test/provider/moonshot.test.ts`, `moonshot.recorded.test.ts`,
//! and `moonshot-capabilities.recorded.test.ts`, replaying all 35 Moonshot cassettes in place.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::moonshot;
use opencode_ai::transport::BoxFuture;
use opencode_ai::transport::{HttpRequest, HttpResponse, TransportError};
use opencode_ai::{
    AiErrorReason, AuthSource, Client, FinishReason, HttpOptions, MediaAsset, MediaPart, Message,
    ReasoningPart, StreamEvent, TextRequest, TextResponse, ToolChoice, ToolDefinition,
    ToolResultPart, ToolResultValue, Transport, UserContentPart,
};
use opencode_ai_replay::{CassetteTransport, ReplayOptions};
use serde_json::{Map, Value, json};

fn client_for(cassette: &str) -> (Client, CassetteTransport) {
    let transport =
        CassetteTransport::load(cassette, ReplayOptions::default()).expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    (client, transport)
}

fn offline_client() -> Client {
    struct UnusedTransport;
    impl Transport for UnusedTransport {
        fn send<'a>(
            &'a self,
            _request: HttpRequest,
        ) -> BoxFuture<'a, Result<HttpResponse, TransportError>> {
            Box::pin(async { Err(TransportError::new("Unexpected HTTP call")) })
        }
    }
    Client::builder()
        .transport(Arc::new(UnusedTransport))
        .build()
        .unwrap()
}

struct DynamicTransport {
    captured: Arc<Mutex<Vec<HttpRequest>>>,
    response_body: String,
}

impl Transport for DynamicTransport {
    fn send<'a>(
        &'a self,
        request: HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, TransportError>> {
        let captured = self.captured.clone();
        let body = self.response_body.clone();
        Box::pin(async move {
            captured.lock().unwrap().push(request);
            let mut headers = BTreeMap::new();
            headers.insert("content-type".into(), "text/event-stream".into());
            let stream = futures_util::stream::iter(vec![Ok(Bytes::from(body))]);
            Ok(HttpResponse {
                status: 200,
                headers,
                body: Box::pin(stream),
            })
        })
    }
}

fn paris_weather_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string", "enum": ["Paris"] } },
        "required": ["city"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new("get_weather", "Get the current weather in a city", schema)
}

fn restroom_png() -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ai/test/fixtures/media/restroom.png");
    std::fs::read(&path).expect("restroom.png fixture exists")
}

async fn collect_events(client: &Client, req: TextRequest) -> (TextResponse, Vec<StreamEvent>) {
    let stream = client.stream(req).await.expect("stream opens");
    opencode_ai_replay::collect_stream_events(stream)
        .await
        .expect("response finished")
}

fn assert_usage(res: &TextResponse) {
    let u = res.usage.as_ref().expect("usage reported");
    assert!(u.input_tokens.unwrap_or(0) > 0);
    assert!(u.output_tokens.unwrap_or(0) > 0);
}

// =============================================================================
// Unit tests (port of packages/ai/test/provider/moonshot.test.ts)
// =============================================================================

#[test]
fn moonshot_composes_shared_protocols_with_explicit_endpoints_and_bearer_auth() {
    let client = offline_client();
    let provider = moonshot::Moonshot::from_env().api_key("primary");
    assert_eq!(provider.model("kimi-k3").api().name(), "chat-completions");

    for (model, expected_url) in [
        (
            provider.model("kimi-k3"),
            "https://api.moonshot.ai/v1/chat/completions",
        ),
        (
            provider.messages("kimi-k3"),
            "https://api.moonshot.ai/anthropic/v1/messages",
        ),
        (
            provider.responses("kimi-k3"),
            "https://api.moonshot.ai/v1/responses",
        ),
    ] {
        assert_eq!(model.provider(), "moonshotai");
        assert_eq!(model.metadata_key(), "moonshot");
        let compiled = client
            .compile_request(&TextRequest::prompt(model, "Hello"))
            .unwrap();
        assert_eq!(compiled.http_request.url, expected_url);
        assert_eq!(
            compiled
                .http_request
                .headers
                .get("authorization")
                .map(String::as_str),
            Some("Bearer primary")
        );
        // Moonshot Messages explicitly does NOT set anthropic-version.
        assert!(
            !compiled
                .http_request
                .headers
                .contains_key("anthropic-version")
        );
    }
}

#[test]
fn moonshot_preserves_default_reasoning_across_model_ids_on_custom_endpoints() {
    let client = offline_client();
    let provider = moonshot::Moonshot::from_env()
        .base_url("https://gateway.example/v1")
        .auth(AuthSource::header("x-api-key", "fixture"));

    for id in [
        "kimi-k2.6",
        "kimi-k2.7-code",
        "kimi-k2.7-code-highspeed",
        "kimi-k3",
        "future-model",
    ] {
        let model = provider.model(id);
        let compiled = client
            .compile_request(&TextRequest::prompt(model.clone(), "Hello").max_tokens(100))
            .unwrap();
        assert_eq!(compiled.body["model"], id);
        assert_eq!(compiled.body["max_tokens"], 100);
        assert_eq!(compiled.body["stream"], true);
        assert!(compiled.body.get("max_completion_tokens").is_none());
        assert!(compiled.body.get("store").is_none());
        assert!(compiled.body.get("thinking").is_none());
        assert!(compiled.body.get("reasoning_effort").is_none());
        assert_eq!(model.base_url(), Some("https://gateway.example/v1"));
        assert_eq!(
            compiled
                .http_request
                .headers
                .get("x-api-key")
                .map(String::as_str),
            Some("fixture")
        );
        assert!(!compiled.http_request.headers.contains_key("authorization"));
    }
}

#[tokio::test]
async fn moonshot_honors_overlays_and_http_responses_execution() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sse =
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{}}\n\n";
    let client = Client::builder()
        .transport(Arc::new(DynamicTransport {
            captured: captured.clone(),
            response_body: sse.into(),
        }))
        .build()
        .unwrap();

    let model = moonshot::Moonshot::from_env()
        .api_key("fallback")
        .model_with(
            "kimi-k3",
            ModelDefinition::api("responses").native(
                opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                    .reasoning_effort(opencode_ai::ReasoningEffort::High),
            ),
        )
        .unwrap();
    client
        .generate(
            TextRequest::prompt(model, "Hello")
                .native(
                    opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                        .reasoning_effort(opencode_ai::ReasoningEffort::Low),
                )
                .http(HttpOptions::default().body(json!({
                    "reasoning": { "effort": "max" },
                    "future_option": true
                }))),
        )
        .await
        .unwrap();

    let sent = captured.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://api.moonshot.ai/v1/responses");
    assert_eq!(
        sent[0].headers.get("authorization").map(String::as_str),
        Some("Bearer fallback")
    );
    let body: Value = serde_json::from_slice(sent[0].body.as_ref().unwrap()).unwrap();
    assert_eq!(body["reasoning"], json!({ "effort": "max" }));
    assert_eq!(body["future_option"], true);
}

#[test]
fn moonshot_lowers_api_specific_reasoning_options() {
    let client = offline_client();
    let provider = moonshot::Moonshot::from_env().api_key("fixture");

    for thinking in [
        json!({ "type": "disabled" }),
        json!({ "type": "enabled", "keep": "all" }),
        json!({ "type": "enabled", "keep": null }),
    ] {
        let compiled = client
            .compile_request(
                &TextRequest::prompt(provider.model("kimi-k2.6"), "Hello")
                    .native(moonshot::MoonshotChatOptions::new().thinking(thinking.clone())),
            )
            .unwrap();
        assert_eq!(compiled.body["thinking"], thinking);
        assert!(compiled.body.get("reasoning_effort").is_none());
    }

    for effort in ["low", "high", "max", "future-effort"] {
        let chat = client
            .compile_request(
                &TextRequest::prompt(provider.model("kimi-k3"), "Hello").reasoning(effort),
            )
            .unwrap();
        let messages = client
            .compile_request(
                &TextRequest::prompt(provider.messages("kimi-k3"), "Hello").native(
                    opencode_ai::providers::anthropic::AnthropicOptions::default().effort(effort),
                ),
            )
            .unwrap();
        let responses = client
            .compile_request(
                &TextRequest::prompt(provider.responses("kimi-k3"), "Hello").native(
                    opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                        .reasoning_effort(effort),
                ),
            )
            .unwrap();
        assert_eq!(chat.body["reasoning_effort"], effort);
        assert_eq!(messages.body["output_config"], json!({ "effort": effort }));
        assert_eq!(responses.body["reasoning"], json!({ "effort": effort }));
        for c in [&chat, &messages, &responses] {
            assert!(c.body.get("thinking").is_none());
        }
        assert!(responses.body.get("store").is_none());
        assert!(responses.body.get("include").is_none());
    }
}

#[test]
fn moonshot_validates_native_chat_thinking_options() {
    let client = offline_client();
    let model = moonshot::Moonshot::from_env()
        .api_key("fixture")
        .model_with(
            "kimi-k2.6",
            ModelDefinition::default().native(
                moonshot::MoonshotChatOptions::new()
                    .thinking(json!({ "type": "enabled", "keep": 42 })),
            ),
        )
        .unwrap();
    let err = client
        .compile_request(&TextRequest::prompt(model, "Hello"))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert!(err.message().contains("keep"));
}

#[test]
fn moonshot_retains_unsigned_and_signed_messages_reasoning_and_projects_tool_schemas() {
    let client = offline_client();
    let provider = moonshot::Moonshot::from_env().api_key("fixture");
    let model = provider.messages("kimi-k3");

    let mut signed = ReasoningPart::new("Signed");
    let mut inner = Map::new();
    inner.insert("signature".into(), Value::String("opaque-signature".into()));
    let mut meta = BTreeMap::new();
    meta.insert("moonshot".into(), inner);
    signed.native = Some(meta);

    let tool_schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": {
            "pair": { "type": "array", "prefixItems": [{ "type": "string" }, { "type": "number" }] }
        }
    }))
    .unwrap();
    let compiled = client
        .compile_request(
            &TextRequest::messages(
                model,
                [
                    Message::user("Hello"),
                    Message::assistant(opencode_ai::AssistantMessage::new(vec![
                        opencode_ai::AssistantContentPart::Reasoning(ReasoningPart::new(
                            "Unsigned",
                        )),
                        opencode_ai::AssistantContentPart::Reasoning(signed),
                    ])),
                ],
            )
            .tools([ToolDefinition::new("lookup", "Look up a pair", tool_schema)]),
        )
        .unwrap();

    assert_eq!(
        compiled.body["messages"][1]["content"],
        json!([
            { "type": "thinking", "thinking": "Unsigned", "signature": "" },
            { "type": "thinking", "thinking": "Signed", "signature": "opaque-signature" }
        ])
    );
    assert_eq!(
        compiled.body["tools"][0]["input_schema"],
        json!({
            "type": "object",
            "properties": {
                "pair": {
                    "type": "array",
                    "items": { "anyOf": [{ "type": "string" }, { "type": "number" }] }
                }
            }
        })
    );
}

// =============================================================================
// Recorded cassette conformance tests (35 / 35 Moonshot cassettes)
// =============================================================================

#[tokio::test]
async fn replays_all_moonshot_k3_effort_cassettes() {
    let cases: &[(&str, &str, Option<&str>)] = &[
        (
            "moonshot-chat/k3-streams-text-with-default-effort",
            "chat-completions",
            None,
        ),
        (
            "moonshot-chat/k3-streams-text-with-low-effort",
            "chat-completions",
            Some("low"),
        ),
        (
            "moonshot-chat/k3-streams-text-with-high-effort",
            "chat-completions",
            Some("high"),
        ),
        (
            "moonshot-chat/k3-streams-text-with-max-effort",
            "chat-completions",
            Some("max"),
        ),
        (
            "moonshot-messages/k3-streams-text-with-default-effort",
            "messages",
            None,
        ),
        (
            "moonshot-messages/k3-streams-text-with-low-effort",
            "messages",
            Some("low"),
        ),
        (
            "moonshot-messages/k3-streams-text-with-high-effort",
            "messages",
            Some("high"),
        ),
        (
            "moonshot-messages/k3-streams-text-with-max-effort",
            "messages",
            Some("max"),
        ),
        (
            "moonshot-responses/k3-streams-text-with-default-effort",
            "responses",
            None,
        ),
        (
            "moonshot-responses/k3-streams-text-with-low-effort",
            "responses",
            Some("low"),
        ),
        (
            "moonshot-responses/k3-streams-text-with-high-effort",
            "responses",
            Some("high"),
        ),
        (
            "moonshot-responses/k3-streams-text-with-max-effort",
            "responses",
            Some("max"),
        ),
    ];

    for &(slug, api, effort) in cases {
        {
            let (client, transport) = client_for(slug);
            let provider = moonshot::Moonshot::from_env().api_key("fixture");
            let model = provider
                .model_with("kimi-k3", ModelDefinition::api(api))
                .unwrap();
            let mut req = TextRequest::prompt(
                model,
                "What is 173 multiplied by 219? Reply with only the final integer.",
            )
            .max_tokens(4096);
            if let Some(e) = effort {
                req = match api {
                    "messages" => req.native(
                        opencode_ai::providers::anthropic::AnthropicOptions::default().effort(e),
                    ),
                    "responses" => req.native(
                        opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                            .reasoning_effort(e),
                    ),
                    _ => req.reasoning(e),
                };
            }
            let (res, events) = collect_events(&client, req).await;
            assert!(
                res.message.text().replace(',', "").contains("37887"),
                "{slug}"
            );
            assert!(!res.message.reasoning().is_empty(), "{slug}");
            assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, StreamEvent::ReasoningDelta(_)))
            );
            assert_usage(&res);
            transport.assert_exhausted();
        }
    }
}

#[tokio::test]
async fn replays_all_moonshot_k2_chat_thinking_cassettes() {
    let cases: &[(&str, &str, Option<Value>, bool)] = &[
        (
            "moonshot-chat/kimi-k2-6-streams-text-with-default-thinking",
            "kimi-k2.6",
            None,
            true,
        ),
        (
            "moonshot-chat/kimi-k2-6-streams-text-with-disabled-thinking",
            "kimi-k2.6",
            Some(json!({ "type": "disabled" })),
            false,
        ),
        (
            "moonshot-chat/kimi-k2-6-streams-text-with-enabled-thinking",
            "kimi-k2.6",
            Some(json!({ "type": "enabled", "keep": null })),
            true,
        ),
        (
            "moonshot-chat/kimi-k2-7-code-streams-text-with-default-thinking",
            "kimi-k2.7-code",
            None,
            true,
        ),
        (
            "moonshot-chat/kimi-k2-7-code-highspeed-streams-text-with-default-thinking",
            "kimi-k2.7-code-highspeed",
            None,
            true,
        ),
    ];

    for (slug, model_id, thinking, expect_reasoning) in cases {
        let (client, transport) = client_for(slug);
        let provider = moonshot::Moonshot::from_env().api_key("fixture");
        let mut def = ModelDefinition::api("chat-completions");
        if let Some(t) = thinking {
            def = def.native(moonshot::MoonshotChatOptions::new().thinking(t.clone()));
        }
        let model = provider.model_with(*model_id, def).unwrap();
        let (res, _) = collect_events(
            &client,
            TextRequest::prompt(
                model,
                "What is 173 multiplied by 219? Reply with only the final integer.",
            )
            .max_tokens(4096),
        )
        .await;
        assert!(
            res.message.text().replace(',', "").contains("37887"),
            "{slug}"
        );
        assert_eq!(
            !res.message.reasoning().is_empty(),
            *expect_reasoning,
            "{slug}"
        );
        assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
        assert_usage(&res);
        transport.assert_exhausted();
    }
}

#[tokio::test]
async fn replays_all_moonshot_tool_loop_and_follow_up_cassettes() {
    type LoopCase<'a> = (&'a str, &'a str, &'a str, Option<(&'a str, Value)>);
    let cases: &[LoopCase<'_>] = &[
        (
            "moonshot-chat/kimi-k3-preserves-reasoning-through-a-tool-loop-and-follow-up",
            "chat-completions",
            "kimi-k3",
            Some(("reasoningEffort", json!("low"))),
        ),
        (
            "moonshot-messages/kimi-k3-preserves-reasoning-through-a-tool-loop-and-follow-up",
            "messages",
            "kimi-k3",
            Some(("effort", json!("low"))),
        ),
        (
            "moonshot-responses/kimi-k3-preserves-reasoning-through-a-tool-loop-and-follow-up",
            "responses",
            "kimi-k3",
            Some(("reasoningEffort", json!("low"))),
        ),
        (
            "moonshot-chat/kimi-k2-6-preserves-reasoning-through-a-tool-loop-and-follow-up",
            "chat-completions",
            "kimi-k2.6",
            Some(("thinking", json!({ "type": "enabled", "keep": "all" }))),
        ),
        (
            "moonshot-chat/kimi-k2-7-code-preserves-reasoning-through-a-tool-loop-and-follow-up",
            "chat-completions",
            "kimi-k2.7-code",
            None,
        ),
        (
            "moonshot-chat/kimi-k2-7-code-highspeed-preserves-reasoning-through-a-tool-loop-and-follow-up",
            "chat-completions",
            "kimi-k2.7-code-highspeed",
            None,
        ),
    ];

    let prompt = "Use get_weather to look up the current weather in Paris. After receiving the result, report the weather in one short sentence.";

    for (slug, api, model_id, opt) in cases {
        let (client, transport) = client_for(slug);
        let provider = moonshot::Moonshot::from_env().api_key("fixture");
        let mut def = ModelDefinition::api(*api);
        if let Some((k, v)) = opt {
            match *k {
                "thinking" => {
                    def = def.native(moonshot::MoonshotChatOptions::new().thinking(v.clone()));
                }
                "effort" => {
                    def = def.native(
                        opencode_ai::providers::anthropic::AnthropicOptions::new()
                            .effort(v.as_str().unwrap()),
                    );
                }
                "reasoningEffort" if *api == "responses" => {
                    def = def.native(
                        opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                            .reasoning_effort(opencode_ai::ReasoningEffort::from(
                                v.as_str().unwrap(),
                            )),
                    );
                }
                "reasoningEffort" => {
                    def =
                        def.native(moonshot::MoonshotChatOptions::new().reasoning_effort(
                            opencode_ai::ReasoningEffort::from(v.as_str().unwrap()),
                        ));
                }
                other => panic!("unexpected key {other}"),
            }
        }
        let model = provider.model_with(*model_id, def).unwrap();
        let make_req = |messages: Vec<Message>| {
            TextRequest::messages(model.clone(), messages)
                .tools([paris_weather_tool()])
                .max_tokens(4096)
        };

        let m0 = vec![Message::user(prompt)];
        let (first, _) = collect_events(&client, make_req(m0.clone())).await;
        assert_eq!(first.finish.reason, FinishReason::ToolCalls, "{slug}");
        assert_eq!(first.message.tool_calls().len(), 1, "{slug}");
        assert_eq!(first.message.tool_calls()[0].name, "get_weather");
        assert!(!first.message.reasoning().is_empty(), "{slug}");
        assert_usage(&first);

        let mut m1 = m0;
        m1.push(Message::assistant(first.message.clone()));
        for call in first.message.tool_calls() {
            m1.push(Message::tool(ToolResultPart::new(
                &call.id,
                &call.name,
                ToolResultValue::json(json!({ "condition": "sunny", "temperature": "18C" })),
            )));
        }
        let (second, _) = collect_events(&client, make_req(m1.clone())).await;
        assert!(second.message.text().contains("Paris"), "{slug}");
        assert!(
            second.message.text().to_ascii_lowercase().contains("sunny"),
            "{slug}"
        );
        assert!(second.message.tool_calls().is_empty());
        assert_eq!(second.finish.reason, FinishReason::Stop);
        assert_usage(&second);

        let mut m2 = m1;
        m2.push(Message::assistant(second.message));
        m2.push(Message::user(
            "What temperature did the tool report? Reply with only the temperature.",
        ));
        let (third, _) = collect_events(&client, make_req(m2)).await;
        assert!(third.message.text().contains("18"), "{slug}");
        assert!(third.message.tool_calls().is_empty());
        assert_eq!(third.finish.reason, FinishReason::Stop);
        assert_usage(&third);
        transport.assert_exhausted();
    }
}

#[tokio::test]
async fn replays_all_moonshot_k3_capability_cassettes() {
    let png = restroom_png();
    let schema = json!({
        "type": "object",
        "properties": { "city": { "type": "string", "enum": ["Paris"] } },
        "required": ["city"],
        "additionalProperties": false
    });

    let apis = [
        (
            "chat-completions",
            "moonshot-chat/k3-respects-tool-choice-required",
            "moonshot-chat/k3-respects-tool-choice-none",
            "moonshot-chat/k3-reads-image-bytes",
            "moonshot-chat/k3-returns-native-structured-output",
        ),
        (
            "messages",
            "moonshot-messages/k3-respects-tool-choice-required",
            "moonshot-messages/k3-respects-tool-choice-none",
            "moonshot-messages/k3-reads-image-bytes",
            "moonshot-messages/k3-returns-native-structured-output",
        ),
        (
            "responses",
            "moonshot-responses/k3-rejects-unsupported-tool-choice-required",
            "moonshot-responses/k3-rejects-unsupported-tool-choice-none",
            "moonshot-responses/k3-reads-image-bytes",
            "moonshot-responses/k3-returns-native-structured-output",
        ),
    ];

    for (api, req_slug, none_slug, img_slug, struct_slug) in apis {
        let provider = moonshot::Moonshot::from_env().api_key("fixture");
        let def = if api == "messages" {
            ModelDefinition::api(api)
                .native(opencode_ai::providers::anthropic::AnthropicOptions::new().effort("low"))
        } else if api == "responses" {
            ModelDefinition::api(api).native(
                opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                    .reasoning_effort(opencode_ai::ReasoningEffort::Low),
            )
        } else {
            ModelDefinition::api(api).native(
                moonshot::MoonshotChatOptions::new()
                    .reasoning_effort(opencode_ai::ReasoningEffort::Low),
            )
        };
        let model = provider.model_with("kimi-k3", def).unwrap();

        // Tool choice required & none (6 cassettes, including 2 HTTP 400 error cassettes on responses!)
        for (choice_name, choice, slug) in [
            ("required", ToolChoice::required(), req_slug),
            ("none", ToolChoice::None, none_slug),
        ] {
            let (client, transport) = client_for(slug);
            let req = TextRequest::prompt(
                model.clone(),
                "Use get_weather to look up the current weather in Paris.",
            )
            .tools([paris_weather_tool()])
            .tool_choice(choice)
            .max_tokens(4096);

            if api == "responses" {
                let err = client.generate(req).await.unwrap_err();
                assert!(
                    matches!(err.reason(), AiErrorReason::InvalidRequest { .. }),
                    "{slug}: got {:?}",
                    err.reason()
                );
                assert_eq!(err.status(), Some(400), "{slug}");
                assert!(
                    err.to_string()
                        .contains(&format!("unsupported tool_choice value: \"{choice_name}\"")),
                    "{slug}: {}",
                    err
                );
            } else {
                let (res, _) = collect_events(&client, req).await;
                if choice_name == "required" {
                    assert_eq!(res.message.tool_calls().len(), 1, "{slug}");
                    assert_eq!(res.message.tool_calls()[0].name, "get_weather");
                    assert_eq!(res.finish.reason, FinishReason::ToolCalls, "{slug}");
                } else {
                    assert!(res.message.tool_calls().is_empty(), "{slug}");
                    assert!(!res.message.text().is_empty(), "{slug}");
                    assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
                }
                assert_usage(&res);
            }
            transport.assert_exhausted();
        }

        // Image bytes (3 cassettes)
        {
            let slug = img_slug;
            let (client, transport) = client_for(slug);
            let req = TextRequest::prompt_parts(
                model.clone(),
                [
                    UserContentPart::from(
                        "Read the three words in this image. Reply only with those words in order.",
                    ),
                    UserContentPart::Media(MediaPart::new(MediaAsset::from_bytes(
                        png.clone(),
                        "image/png",
                    ))),
                ],
            )
            .max_tokens(4096);
            let (res, events) = collect_events(&client, req).await;
            assert!(
                res.message
                    .text()
                    .to_ascii_lowercase()
                    .contains("jiggling restroom prison"),
                "{slug}"
            );
            assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e, StreamEvent::Finish(_)))
                    .count(),
                1
            );
            transport.assert_exhausted();
        }

        // Native structured output via http.body overlay (3 cassettes)
        {
            let slug = struct_slug;
            let (client, transport) = client_for(slug);
            let mut overlay = Map::new();
            match api {
                "chat-completions" => {
                    overlay.insert(
                        "response_format".into(),
                        json!({
                            "type": "json_schema",
                            "json_schema": { "name": "location", "schema": schema, "strict": true }
                        }),
                    );
                }
                "messages" => {
                    overlay.insert(
                        "output_config".into(),
                        json!({ "format": { "type": "json_schema", "schema": schema } }),
                    );
                }
                _ => {
                    overlay.insert(
                        "text".into(),
                        json!({
                            "format": { "type": "json_schema", "name": "location", "schema": schema, "strict": true }
                        }),
                    );
                }
            }
            let req = TextRequest::prompt(
                model.clone(),
                "Return a JSON object containing the capital city of France.",
            )
            .max_tokens(4096)
            .http(HttpOptions::default().body(overlay));
            let (res, _) = collect_events(&client, req).await;
            let parsed: Value = serde_json::from_str(&res.message.text()).unwrap();
            assert_eq!(parsed, json!({ "city": "Paris" }), "{slug}");
            assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
            assert_usage(&res);
            transport.assert_exhausted();
        }
    }
}
