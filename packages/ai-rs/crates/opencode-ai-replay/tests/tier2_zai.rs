//! Conformance & unit tests for Z.AI and Z.AI Coding Plan (Chat, Messages, Responses).
//!
//! Ports `packages/ai/test/provider/zai.test.ts`, `zai.recorded.test.ts`,
//! and `zai-capabilities.recorded.test.ts`, replaying all 20 Z.AI cassettes in place.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use opencode_ai::providers::{zai, zai_coding_plan};
use opencode_ai::transport::BoxFuture;
use opencode_ai::{
    AiErrorReason, AssistantContentPart, AssistantMessage, AuthSource, Client, FinishReason,
    HttpOptions, HttpRequest, HttpResponse, MediaAsset, MediaPart, Message, ModelDefinition,
    ReasoningPart, Request, StreamEvent, TextResponse, ToolCallPart, ToolDefinition,
    ToolResultContentPart, ToolResultPart, ToolResultValue, Transport, TransportError,
    UserContentPart,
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

fn lookup_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "key": { "type": "string" } }
    }))
    .unwrap();
    ToolDefinition::new("lookup", "Look up a value", schema)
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

async fn collect_events(client: &Client, req: Request) -> (TextResponse, Vec<StreamEvent>) {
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
// Unit tests (port of packages/ai/test/provider/zai.test.ts)
// =============================================================================

#[test]
fn zai_owns_standard_and_coding_plan_endpoints_and_bearer_credentials() {
    let client = offline_client();
    let std_provider = zai::Zai::from_env().api_key("fixture");
    let coding_provider = zai_coding_plan::ZaiCodingPlan::from_env().api_key("fixture");

    let cases = [
        (
            std_provider.model("glm-5.3"),
            "https://api.z.ai/api/paas/v4",
            "https://api.z.ai/api/paas/v4/chat/completions",
            "zai",
        ),
        (
            coding_provider.model("glm-5.3"),
            "https://api.z.ai/api/coding/paas/v4",
            "https://api.z.ai/api/coding/paas/v4/chat/completions",
            "zai-coding-plan",
        ),
        (
            coding_provider.messages("glm-5.3"),
            "https://api.z.ai/api/anthropic/v1",
            "https://api.z.ai/api/anthropic/v1/messages",
            "zai-coding-plan",
        ),
        (
            coding_provider.responses("glm-5.3"),
            "https://api.z.ai/api/v1",
            "https://api.z.ai/api/v1/responses",
            "zai-coding-plan",
        ),
    ];

    for (model, expected_base, expected_url, expected_provider) in cases {
        assert_eq!(model.base_url(), Some(expected_base));
        assert_eq!(model.provider(), expected_provider);
        assert_eq!(model.metadata_key(), "zai");
        let compiled = client
            .compile_request(&Request::prompt(model, "Hello"))
            .unwrap();
        assert_eq!(compiled.http_request.url, expected_url);
        assert_eq!(
            compiled
                .http_request
                .headers
                .get("authorization")
                .map(String::as_str),
            Some("Bearer fixture")
        );
        for field in ["thinking", "reasoning_effort", "reasoning", "output_config"] {
            assert!(compiled.body.get(field).is_none());
        }
    }
}

#[test]
fn zai_chat_retains_native_thinking_and_scopes_tool_streaming_to_supported_models() {
    let client = offline_client();
    let model_matrix: &[(&str, bool)] = &[
        ("glm-3.9", false),
        ("glm-4", false),
        ("glm-4.5", false),
        ("glm-4.5-air", false),
        ("glm-4.5-x", false),
        ("glm-4.6", true),
        ("glm-4.7-flash", true),
        ("glm-4.8", true),
        ("glm-4.10", true),
        ("glm-5", true),
        ("glm-5.3", true),
        ("glm-5.3-flash", true),
        ("glm-6", true),
        ("glm-10.1-new-family", true),
        ("zai/glm-6.1", true),
        ("GLM-4.6", true),
        ("not-glm-6", false),
        ("glm-4.60foo", false),
        ("glm-6.x", false),
        ("future-model", false),
    ];

    for provider in [
        zai::Zai::from_env()
            .base_url("https://gateway.example/custom")
            .auth(AuthSource::header("x-test-key", "fixture"))
            .into_provider(),
        zai_coding_plan::ZaiCodingPlan::from_env()
            .base_url("https://gateway.example/custom")
            .auth(AuthSource::header("x-test-key", "fixture"))
            .into_provider(),
    ] {
        for (model_id, supported) in model_matrix {
            let compiled = client
                .compile_request(
                    &Request::prompt(provider.try_model(*model_id).unwrap(), "Hello")
                        .max_tokens(123)
                        .tools([lookup_tool()])
                        .provider_options(
                            zai::ZaiChatOptions::new()
                                .thinking(json!({ "type": "enabled", "clear_thinking": false })),
                        ),
                )
                .unwrap();
            assert_eq!(compiled.body["model"], *model_id);
            assert_eq!(compiled.body["max_tokens"], 123);
            assert_eq!(
                compiled.body["thinking"],
                json!({ "type": "enabled", "clear_thinking": false })
            );
            assert_eq!(
                compiled.body.get("tool_stream").and_then(Value::as_bool),
                supported.then_some(true),
                "model {model_id}"
            );
            assert!(compiled.body.get("max_completion_tokens").is_none());
            assert!(compiled.body.get("store").is_none());
            assert!(
                compiled.body["tools"][0]["function"]
                    .get("strict")
                    .is_none()
            );
        }

        for thinking in [
            None,
            Some(json!({ "type": "disabled" })),
            Some(json!({ "clear_thinking": false })),
            Some(json!({ "type": "enabled", "clear_thinking": true })),
        ] {
            let mut opts = zai::ZaiChatOptions::new()
                .tool_stream(false)
                .do_sample(false)
                .response_format(json!({ "type": "json_object" }))
                .request_id("request-1")
                .user_id("user-1");
            if let Some(t) = thinking.clone() {
                opts = opts.thinking(t);
            }
            let req = Request::prompt(provider.try_model("glm-5.2").unwrap(), "Hello")
                .tools([lookup_tool()])
                .provider_options(opts);
            let compiled = client.compile_request(&req).unwrap();
            assert_eq!(compiled.body.get("thinking").cloned(), thinking);
            assert_eq!(compiled.body["tool_stream"], false);
            assert_eq!(compiled.body["do_sample"], false);
            assert_eq!(
                compiled.body["response_format"],
                json!({ "type": "json_object" })
            );
            assert_eq!(compiled.body["request_id"], "request-1");
            assert_eq!(compiled.body["user_id"], "user-1");
        }
    }
}

#[test]
fn zai_tool_streaming_defaults_require_tools_and_preserve_overrides() {
    let client = offline_client();
    for provider in [
        zai::Zai::from_env().api_key("fixture").into_provider(),
        zai_coding_plan::ZaiCodingPlan::from_env()
            .api_key("fixture")
            .into_provider(),
    ] {
        for (model_id, with_tools, override_val, expected) in [
            ("glm-6.1", false, None, None),
            ("glm-4.5", true, Some(true), Some(true)),
            ("glm-6.1", true, Some(false), Some(false)),
            ("future-model", true, Some(true), Some(true)),
        ] {
            let mut req = Request::prompt(provider.try_model(model_id).unwrap(), "Hello");
            if with_tools {
                req = req.tools([lookup_tool()]);
            }
            if let Some(v) = override_val {
                req = req.provider_options(zai::ZaiChatOptions::new().tool_stream(v));
            }
            let compiled = client.compile_request(&req).unwrap();
            assert_eq!(
                compiled.body.get("tool_stream").and_then(Value::as_bool),
                expected
            );
        }
    }
}

#[test]
fn zai_lowers_effort_using_selected_api_without_inventing_thinking() {
    let client = offline_client();
    let std_provider = zai::Zai::from_env().api_key("fixture");
    let coding = zai_coding_plan::ZaiCodingPlan::from_env().api_key("fixture");

    for effort in [
        "none",
        "minimal",
        "low",
        "medium",
        "high",
        "xhigh",
        "max",
        "future-effort",
    ] {
        let std_chat = client
            .compile_request(
                &Request::prompt(std_provider.model("glm-5.3"), "Hello")
                    .provider_options(zai::ZaiChatOptions::new().reasoning_effort(effort)),
            )
            .unwrap();
        let chat = client
            .compile_request(
                &Request::prompt(coding.model("glm-5.3"), "Hello")
                    .provider_options(zai::ZaiChatOptions::new().reasoning_effort(effort)),
            )
            .unwrap();
        let messages = client
            .compile_request(
                &Request::prompt(coding.messages("glm-5.3"), "Hello").provider_options(
                    opencode_ai::providers::anthropic::AnthropicOptions::new().effort(effort),
                ),
            )
            .unwrap();
        let responses = client
            .compile_request(
                &Request::prompt(coding.responses("glm-5.3"), "Hello").provider_options(
                    opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                        .reasoning_effort(effort),
                ),
            )
            .unwrap();
        assert_eq!(std_chat.body["reasoning_effort"], effort);
        assert_eq!(chat.body["reasoning_effort"], effort);
        assert_eq!(messages.body["output_config"], json!({ "effort": effort }));
        assert_eq!(responses.body["reasoning"], json!({ "effort": effort }));
        for r in [&std_chat, &chat, &messages, &responses] {
            assert!(r.body.get("thinking").is_none());
        }
    }

    use opencode_ai::providers::anthropic::{AnthropicOptions, AnthropicThinking};
    for (thinking, expected) in [
        (
            AnthropicThinking::enabled_without_budget(),
            json!({ "type": "enabled" }),
        ),
        (AnthropicThinking::adaptive(), json!({ "type": "adaptive" })),
        (AnthropicThinking::disabled(), json!({ "type": "disabled" })),
    ] {
        let model = zai_coding_plan::ZaiCodingPlan::from_env()
            .api_key("fixture")
            .model_with(
                "glm-5.3",
                ModelDefinition::api("messages")
                    .provider_options(AnthropicOptions::new().thinking(thinking)),
            )
            .unwrap();
        let compiled = client
            .compile_request(&Request::prompt(model, "Hello"))
            .unwrap();
        assert_eq!(compiled.body["thinking"], expected);
    }
}

#[test]
fn zai_coding_chat_sends_pdfs_from_tool_results_as_file_parts() {
    let client = offline_client();
    let model = zai_coding_plan::ZaiCodingPlan::from_env()
        .api_key("fixture")
        .model("glm-5.3-flash");
    let compiled = client
        .compile_request(&Request::messages(
            model,
            [
                Message::user("Read the report."),
                Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
                    ToolCallPart::new("call_pdf", "read", json!({})),
                )])),
                Message::tool(ToolResultPart::new(
                    "call_pdf",
                    "read",
                    ToolResultValue::Content {
                        value: vec![ToolResultContentPart::File {
                            uri: Some("data:application/pdf;base64,JVBERi0=".into()),
                            data: None,
                            mime: "application/pdf".into(),
                            filename: Some("report.pdf".into()),
                        }],
                    },
                )),
            ],
        ))
        .unwrap();

    let last = compiled.body["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(
        last,
        &json!({
            "role": "user",
            "content": [{
                "type": "file",
                "file": {
                    "filename": "report.pdf",
                    "file_data": "data:application/pdf;base64,JVBERi0="
                }
            }]
        })
    );
}

#[test]
fn zai_rejects_invalid_typed_thinking_options_and_preserves_messages_reasoning() {
    let client = offline_client();
    let model = zai::Zai::from_env()
        .api_key("fixture")
        .model_with(
            "glm-5.3",
            ModelDefinition::default().provider_options(
                zai::ZaiChatOptions::new().thinking(json!({ "clear_thinking": "false" })),
            ),
        )
        .unwrap();
    let err = client
        .compile_request(&Request::prompt(model, "Hello"))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert!(err.message().contains("clear_thinking"));

    let coding = zai_coding_plan::ZaiCodingPlan::from_env().api_key("fixture");
    let msg_model = coding.messages("glm-5.3");
    let mut signed = ReasoningPart::new("signed");
    let mut inner = Map::new();
    inner.insert("signature".into(), Value::String("opaque".into()));
    let mut meta = BTreeMap::new();
    meta.insert("zai".into(), inner);
    signed.native = Some(meta);

    let compiled = client
        .compile_request(&Request::messages(
            msg_model,
            [
                Message::user("Hello"),
                Message::assistant(AssistantMessage::new(vec![
                    AssistantContentPart::Reasoning(ReasoningPart::new("unsigned")),
                    AssistantContentPart::Reasoning(signed),
                ])),
            ],
        ))
        .unwrap();
    assert_eq!(
        compiled.body["messages"][1]["content"],
        json!([
            { "type": "thinking", "thinking": "unsigned", "signature": "" },
            { "type": "thinking", "thinking": "signed", "signature": "opaque" }
        ])
    );
}

#[tokio::test]
async fn zai_applies_configured_request_and_overlay_order_and_coding_plan_http_routes() {
    // 1. ZAI Chat precedence: provider defaults < request native < http.body overlay
    {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let client = Client::builder()
            .transport(Arc::new(DynamicTransport {
                captured: captured.clone(),
                response_body: sse.into(),
            }))
            .build()
            .unwrap();

        let mut overlay = Map::new();
        overlay.insert("reasoning_effort".into(), json!("max"));
        overlay.insert("extension".into(), json!(true));

        let model = zai::Zai::from_env()
            .api_key("fixture")
            .base_url("https://gateway.example/custom")
            .model_with(
                "glm-5.3",
                ModelDefinition::default().provider_options(
                    zai::ZaiChatOptions::new()
                        .thinking(json!({ "type": "enabled", "clear_thinking": true }))
                        .reasoning_effort(opencode_ai::ReasoningEffort::High),
                ),
            )
            .unwrap();

        client
            .generate(
                Request::prompt(model, "Hello")
                    .provider_options(
                        zai::ZaiChatOptions::new()
                            .thinking(json!({ "clear_thinking": false }))
                            .reasoning_effort(opencode_ai::ReasoningEffort::Low),
                    )
                    .http(HttpOptions::default().body(Value::Object(overlay))),
            )
            .await
            .unwrap();

        let sent = captured.lock().unwrap();
        assert_eq!(
            sent[0].url,
            "https://gateway.example/custom/chat/completions"
        );
        let body: Value = serde_json::from_slice(sent[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(
            body["thinking"],
            json!({ "type": "enabled", "clear_thinking": false })
        );
        assert_eq!(body["reasoning_effort"], "max");
        assert_eq!(body["extension"], true);
    }

    // 2. ZAI Coding Plan Responses HTTP execution
    {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sse = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{}}\n\n";
        let client = Client::builder()
            .transport(Arc::new(DynamicTransport {
                captured: captured.clone(),
                response_body: sse.into(),
            }))
            .build()
            .unwrap();
        let coding = zai_coding_plan::ZaiCodingPlan::from_env().api_key("fixture");
        let model = coding.responses("glm-5.3");
        client
            .generate(Request::prompt(model, "Hello"))
            .await
            .unwrap();
        assert_eq!(
            captured.lock().unwrap()[0].url,
            "https://api.z.ai/api/v1/responses"
        );
    }

    // 3. ZAI Coding Plan Messages enabled thinking without budget
    {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_fixture\",\"role\":\"assistant\",\"model\":\"glm-5.3\",\"content\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        let client = Client::builder()
            .transport(Arc::new(DynamicTransport {
                captured: captured.clone(),
                response_body: sse.into(),
            }))
            .build()
            .unwrap();
        let model = zai_coding_plan::ZaiCodingPlan::from_env()
            .api_key("fixture")
            .base_url("https://gateway.example/messages/v1")
            .messages("glm-5.3");
        client
            .generate(
                Request::prompt(model, "Hello").provider_options(
                    opencode_ai::providers::anthropic::AnthropicOptions::new()
                        .thinking(
                            opencode_ai::providers::anthropic::AnthropicThinking::enabled_without_budget(),
                        )
                        .effort("high"),
                ),
            )
            .await
            .unwrap();
        let sent = captured.lock().unwrap();
        assert_eq!(sent[0].url, "https://gateway.example/messages/v1/messages");
        assert_eq!(
            sent[0].headers.get("anthropic-version").map(String::as_str),
            Some("2023-06-01")
        );
        let body: Value = serde_json::from_slice(sent[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(body["thinking"], json!({ "type": "enabled" }));
        assert_eq!(body["output_config"], json!({ "effort": "high" }));
    }
}

// =============================================================================
// Recorded cassette conformance tests (20 / 20 Z.AI cassettes)
// =============================================================================

#[tokio::test]
async fn replays_all_zai_glm_5_3_effort_and_tool_loop_cassettes() {
    // GLM 5.3 efforts (4 cassettes)
    for (slug, effort) in [
        ("zai-chat/glm-5-3-streams-default-effort", None),
        ("zai-chat/glm-5-3-streams-low-effort", Some("low")),
        ("zai-chat/glm-5-3-streams-high-effort", Some("high")),
        ("zai-chat/glm-5-3-streams-max-effort", Some("max")),
    ] {
        let (client, transport) = client_for(slug);
        let provider = zai::Zai::from_env().api_key("fixture");
        let mut def = ModelDefinition::default();
        if let Some(e) = effort {
            def = def.provider_options(
                zai::ZaiChatOptions::new().reasoning_effort(opencode_ai::ReasoningEffort::from(e)),
            );
        }
        let (res, _) = collect_events(
            &client,
            Request::prompt(
                provider.model_with("glm-5.3", def).unwrap(),
                "What is 173 multiplied by 219? Reply with only the final integer.",
            )
            .max_tokens(4096),
        )
        .await;
        assert!(
            res.message.text().replace(',', "").contains("37887"),
            "{slug}"
        );
        assert!(!res.message.reasoning().is_empty(), "{slug}");
        assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
        assert_usage(&res);
        transport.assert_exhausted();
    }

    // GLM 5.3 tool loop + follow-up (1 cassette, 3 interactions)
    {
        let slug = "zai-chat/glm-5-3-preserves-reasoning-through-a-tool-loop-and-follow-up";
        let (client, transport) = client_for(slug);
        let model = zai::Zai::from_env()
            .api_key("fixture")
            .model_with(
                "glm-5.3",
                ModelDefinition::api("chat-completions").provider_options(
                    zai::ZaiChatOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::High)
                        .thinking(json!({ "type": "enabled", "clear_thinking": false })),
                ),
            )
            .unwrap();
        let prompt = "We have a budget of 38000 dollars for 219 trips costing 173 dollars each. Calculate whether that is affordable. If it is, use get_weather to look up the current weather in Paris. After receiving the result, report the weather in one short sentence.";
        let make_req = |messages: Vec<Message>| {
            Request::messages(model.clone(), messages)
                .tools([paris_weather_tool()])
                .max_tokens(4096)
        };

        let m0 = vec![Message::user(prompt)];
        let (first, first_events) = collect_events(&client, make_req(m0.clone())).await;
        assert_eq!(first.finish.reason, FinishReason::ToolCalls);
        assert_eq!(first.message.tool_calls().len(), 1);
        assert_eq!(first.message.tool_calls()[0].name, "get_weather");
        assert!(!first.message.reasoning().is_empty());
        assert!(
            first_events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolInputDelta(_)))
        );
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
        assert!(second.message.text().to_ascii_lowercase().contains("sunny"));
        assert!(second.message.tool_calls().is_empty());
        assert_eq!(second.finish.reason, FinishReason::Stop);
        assert_usage(&second);

        let mut m2 = m1;
        m2.push(Message::assistant(second.message));
        m2.push(Message::user(
            "What temperature did the tool report? Reply with only the temperature.",
        ));
        let (third, _) = collect_events(&client, make_req(m2)).await;
        assert!(third.message.text().contains("18"));
        assert!(third.message.tool_calls().is_empty());
        assert_eq!(third.finish.reason, FinishReason::Stop);
        assert_usage(&third);
        transport.assert_exhausted();
    }
}

#[tokio::test]
async fn replays_all_zai_capability_cassettes() {
    // 1. GLM 5.3 rejects disabled thinking (HTTP 400 base64 body)
    {
        let (client, transport) = client_for("zai-chat/glm-5-3-rejects-disabled-thinking");
        let model = zai::Zai::from_env()
            .api_key("fixture")
            .model_with(
                "glm-5.3",
                ModelDefinition::default().provider_options(
                    zai::ZaiChatOptions::new().thinking(json!({ "type": "disabled" })),
                ),
            )
            .unwrap();
        let err = client
            .generate(
                Request::prompt(
                    model,
                    "What is 173 multiplied by 219? Reply with only the final integer.",
                )
                .max_tokens(4096),
            )
            .await
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
        assert_eq!(err.status(), Some(400));
        assert!(
            err.to_string()
                .contains("always engages in thinking and cannot be disabled")
        );
        transport.assert_exhausted();
    }

    // 2. GLM 4.7 and GLM 5.2 thinking enabled/disabled (4 cassettes)
    for (slug, model_id, ty) in [
        (
            "zai-chat/glm-4-7-streams-thinking-enabled",
            "glm-4.7",
            "enabled",
        ),
        (
            "zai-chat/glm-4-7-streams-thinking-disabled",
            "glm-4.7",
            "disabled",
        ),
        (
            "zai-chat/glm-5-2-streams-thinking-enabled",
            "glm-5.2",
            "enabled",
        ),
        (
            "zai-chat/glm-5-2-streams-thinking-disabled",
            "glm-5.2",
            "disabled",
        ),
    ] {
        {
            let (client, transport) = client_for(slug);
            let model = zai::Zai::from_env()
                .api_key("fixture")
                .model_with(
                    model_id,
                    ModelDefinition::default().provider_options(
                        zai::ZaiChatOptions::new()
                            .thinking(json!({ "type": ty, "clear_thinking": true })),
                    ),
                )
                .unwrap();
            let (res, _) = collect_events(
                &client,
                Request::prompt(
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
                ty == "enabled",
                "{slug}"
            );
            assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
            assert_usage(&res);
            transport.assert_exhausted();
        }
    }

    // 3. GLM 5.2 efforts (7 cassettes)
    for (slug, effort) in [
        ("zai-chat/glm-5-2-streams-none-effort", "none"),
        ("zai-chat/glm-5-2-streams-minimal-effort", "minimal"),
        ("zai-chat/glm-5-2-streams-low-effort", "low"),
        ("zai-chat/glm-5-2-streams-medium-effort", "medium"),
        ("zai-chat/glm-5-2-streams-high-effort", "high"),
        ("zai-chat/glm-5-2-streams-xhigh-effort", "xhigh"),
        ("zai-chat/glm-5-2-streams-max-effort", "max"),
    ] {
        let (client, transport) = client_for(slug);
        let model = zai::Zai::from_env()
            .api_key("fixture")
            .model_with(
                "glm-5.2",
                ModelDefinition::default().provider_options(
                    zai::ZaiChatOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::from(effort)),
                ),
            )
            .unwrap();
        let (res, _) = collect_events(
            &client,
            Request::prompt(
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
        assert!(!res.message.reasoning().is_empty(), "{slug}");
        assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
        assert_usage(&res);
        transport.assert_exhausted();
    }

    // 4. GLM 5.3 Flash reads image bytes (1 cassette)
    {
        let (client, transport) = client_for("zai-chat/glm-5-3-flash-reads-image-bytes");
        let model = zai::Zai::from_env()
            .api_key("fixture")
            .model_with(
                "glm-5.3-flash",
                ModelDefinition::default().provider_options(
                    zai::ZaiChatOptions::new().reasoning_effort(opencode_ai::ReasoningEffort::Low),
                ),
            )
            .unwrap();
        let (res, events) = collect_events(
            &client,
            Request::prompt_parts(
                model,
                [
                    UserContentPart::from(
                        "Read the three words in this image. Reply with only the words in order.",
                    ),
                    UserContentPart::Media(MediaPart::new(MediaAsset::from_bytes(
                        restroom_png(),
                        "image/png",
                    ))),
                ],
            )
            .max_tokens(4096),
        )
        .await;
        assert!(
            res.message
                .text()
                .to_ascii_lowercase()
                .contains("jiggling restroom prison")
        );
        assert_eq!(res.finish.reason, FinishReason::Stop);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, StreamEvent::Finish(_)))
                .count(),
            1
        );
        transport.assert_exhausted();
    }

    // 5. GLM 5.3 returns a JSON object (1 cassette)
    {
        let (client, transport) = client_for("zai-chat/glm-5-3-returns-a-json-object");
        let model = zai::Zai::from_env()
            .api_key("fixture")
            .model_with(
                "glm-5.3",
                ModelDefinition::default().provider_options(
                    zai::ZaiChatOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::Low)
                        .response_format(json!({ "type": "json_object" })),
                ),
            )
            .unwrap();
        let (res, _) = collect_events(
            &client,
            Request::prompt(
                model,
                "Return a JSON object with one key \"city\" set to the capital city of France.",
            )
            .max_tokens(4096),
        )
        .await;
        let parsed: Value = serde_json::from_str(&res.message.text()).unwrap();
        assert_eq!(parsed, json!({ "city": "Paris" }));
        assert_eq!(res.finish.reason, FinishReason::Stop);
        transport.assert_exhausted();
    }

    // 6. GLM 4.5 calls a tool without streaming arguments (1 cassette)
    {
        let (client, transport) =
            client_for("zai-chat/glm-4-5-calls-a-tool-without-streaming-arguments");
        let model = zai::Zai::from_env().api_key("fixture").model("glm-4.5");
        let schema: Map<String, Value> = serde_json::from_value(json!({
            "type": "object",
            "properties": { "city": { "type": "string", "enum": ["Paris"] } },
            "required": ["city"]
        }))
        .unwrap();
        let tool = ToolDefinition::new("get_weather", "Get weather in a city", schema);
        let (res, _) = collect_events(
            &client,
            Request::prompt(
                model,
                "Use get_weather to look up the current weather in Paris.",
            )
            .tools([tool])
            .max_tokens(4096),
        )
        .await;
        assert_eq!(res.finish.reason, FinishReason::ToolCalls);
        assert_eq!(res.message.tool_calls().len(), 1);
        assert_eq!(res.message.tool_calls()[0].name, "get_weather");
        assert_eq!(res.message.tool_calls()[0].input["city"], "Paris");
        transport.assert_exhausted();
    }
}
