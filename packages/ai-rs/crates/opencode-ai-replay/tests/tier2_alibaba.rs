//! Conformance & unit tests for Alibaba Cloud Model Studio (Chat, Messages, Responses).
//!
//! Ports `packages/ai/test/provider/alibaba.test.ts`, `alibaba.recorded.test.ts`,
//! and `alibaba-capabilities.recorded.test.ts`, replaying all 32 Alibaba cassettes in place.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use opencode_ai::providers::alibaba::{
    self, AlibabaConfig, REGION_AP_NORTHEAST_1, REGION_AP_SOUTHEAST_1, REGION_CN_BEIJING,
    REGION_CN_HONGKONG, REGION_EU_CENTRAL_1, REGION_US_EAST_1,
};
use opencode_ai::transport::BoxFuture;
use opencode_ai::{
    AiErrorReason, AuthSource, Client, FinishReason, HttpOptions, HttpRequest, HttpResponse,
    MediaAsset, MediaPart, Message, ModelDefinition, ReasoningPart, Request, StreamEvent,
    TextResponse, ToolChoice, ToolDefinition, ToolResultPart, ToolResultValue, Transport,
    TransportError, UserContentPart,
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

fn named_weather_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string", "enum": ["Paris"] } },
        "required": ["city"]
    }))
    .unwrap();
    ToolDefinition::new("get_weather", "Get weather in a city", schema)
}

fn lookup_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "key": { "type": "string" } }
    }))
    .unwrap();
    ToolDefinition::new("lookup", "Look up a value", schema)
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
    assert!(u.input_tokens.unwrap_or(0) > 0, "expected input_tokens > 0");
    assert!(
        u.output_tokens.unwrap_or(0) > 0,
        "expected output_tokens > 0"
    );
}

// =============================================================================
// Unit tests (port of packages/ai/test/provider/alibaba.test.ts)
// =============================================================================

#[test]
fn alibaba_owns_regional_shared_and_workspace_endpoints() {
    let client = offline_client();
    let apis = [
        ("chat-completions", "/compatible-mode/v1"),
        ("messages", "/apps/anthropic/v1"),
        ("responses", "/compatible-mode/v1"),
    ];

    for region in [
        REGION_AP_SOUTHEAST_1,
        REGION_CN_BEIJING,
        REGION_CN_HONGKONG,
        REGION_US_EAST_1,
        REGION_EU_CENTRAL_1,
        REGION_AP_NORTHEAST_1,
    ] {
        let provider = alibaba::Alibaba::workspace(region, "llm-fixture").api_key("fixture");
        assert_eq!(
            provider.model("qwen-plus-us").api().name(),
            "chat-completions"
        );
        for (api, base_suffix) in apis {
            let model = provider
                .model_with("qwen-plus-us", ModelDefinition::api(api))
                .unwrap();
            let compiled = client
                .compile_request(&Request::prompt(model.clone(), "Hello"))
                .unwrap();
            assert_eq!(
                model.base_url(),
                Some(
                    format!("https://llm-fixture.{region}.maas.aliyuncs.com{base_suffix}").as_str()
                )
            );
            assert_eq!(model.provider(), "alibaba");
            assert_eq!(model.api().name(), api);
            assert_eq!(compiled.body["model"], "qwen-plus-us");
            for field in [
                "thinking",
                "enable_thinking",
                "thinking_budget",
                "preserve_thinking",
                "reasoning_effort",
                "reasoning",
                "output_config",
                "store",
                "tool_stream",
            ] {
                assert!(
                    compiled.body.get(field).is_none(),
                    "unexpected default field {field} on {api}"
                );
            }
        }
    }

    for (region, host) in [
        (REGION_AP_SOUTHEAST_1, "dashscope-intl.aliyuncs.com"),
        (REGION_CN_BEIJING, "dashscope.aliyuncs.com"),
        (REGION_CN_HONGKONG, "cn-hongkong.dashscope.aliyuncs.com"),
        (REGION_US_EAST_1, "dashscope-us.aliyuncs.com"),
    ] {
        let provider = alibaba::Alibaba::region(region).unwrap().api_key("fixture");
        for (api, base_suffix) in apis {
            let model = provider
                .model_with("qwen3.8-max", ModelDefinition::api(api))
                .unwrap();
            client
                .compile_request(&Request::prompt(model.clone(), "Hello"))
                .unwrap();
            assert_eq!(
                model.base_url(),
                Some(format!("https://{host}{base_suffix}").as_str())
            );
        }
    }
}

#[test]
fn alibaba_requires_explicit_placement_and_supports_base_url_override() {
    let err = alibaba::Alibaba::from_config(AlibabaConfig::default()).unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::ProviderConfiguration { provider } if provider == "alibaba"
    ));
    assert!(err.message().contains("requires region or baseURL"));

    for region in [REGION_EU_CENTRAL_1, REGION_AP_NORTHEAST_1, "future-region"] {
        let err = alibaba::Alibaba::region(region).unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::ProviderConfiguration { provider } if provider == "alibaba"
        ));
        assert_eq!(
            err.message(),
            format!("Alibaba region {region} requires workspaceID or baseURL")
        );
    }

    for config in [
        AlibabaConfig::base_url("https://gateway.example/prefix"),
        AlibabaConfig::region("future-region")
            .workspace_id("ignored")
            .with_base_url("https://gateway.example/prefix"),
    ] {
        let provider = alibaba::Alibaba::from_config(config).unwrap();
        for api in ["chat-completions", "messages", "responses"] {
            let model = provider
                .model_with("unchanged-id", ModelDefinition::api(api))
                .unwrap();
            assert_eq!(model.base_url(), Some("https://gateway.example/prefix"));
        }
    }

    let ws_model = alibaba::Alibaba::workspace("future-region", "llm-fixture")
        .model_with("new-model", ModelDefinition::api("chat-completions"))
        .unwrap();
    assert_eq!(
        ws_model.base_url(),
        Some("https://llm-fixture.future-region.maas.aliyuncs.com/compatible-mode/v1")
    );
}

#[test]
fn alibaba_resolves_explicit_auth_and_api_keys() {
    let client = offline_client();
    for api in ["chat-completions", "messages", "responses"] {
        let explicit = alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)
            .unwrap()
            .api_key("explicit")
            .model_with("qwen3.8-max", ModelDefinition::api(api))
            .unwrap();
        let compiled = client
            .compile_request(&Request::prompt(explicit, "Hello"))
            .unwrap();
        assert_eq!(
            compiled
                .http_request
                .headers
                .get("authorization")
                .map(String::as_str),
            Some("Bearer explicit")
        );

        let custom_header = alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)
            .unwrap()
            .auth(AuthSource::header("x-custom-key", "custom"))
            .model_with("qwen3.8-max", ModelDefinition::api(api))
            .unwrap();
        let compiled = client
            .compile_request(&Request::prompt(custom_header, "Hello"))
            .unwrap();
        assert_eq!(
            compiled
                .http_request
                .headers
                .get("x-custom-key")
                .map(String::as_str),
            Some("custom")
        );
        assert!(!compiled.http_request.headers.contains_key("authorization"));
    }
}

#[test]
fn alibaba_keeps_native_reasoning_controls_and_future_efforts_on_selected_api() {
    let client = offline_client();
    let provider = alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture");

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
        let chat = client
            .compile_request(
                &Request::prompt(provider.chat("qwen3.8-max"), "Hello")
                    .provider_options(alibaba::AlibabaChatOptions::new().reasoning_effort(effort)),
            )
            .unwrap();
        let messages = client
            .compile_request(
                &Request::prompt(provider.messages("qwen3.8-max"), "Hello").provider_options(
                    opencode_ai::providers::anthropic::AnthropicOptions::new().effort(effort),
                ),
            )
            .unwrap();
        let responses = client
            .compile_request(
                &Request::prompt(provider.responses("qwen3.8-max"), "Hello").provider_options(
                    alibaba::AlibabaResponsesOptions::new().reasoning_effort(effort),
                ),
            )
            .unwrap();

        assert_eq!(chat.body["reasoning_effort"], effort);
        assert_eq!(messages.body["output_config"], json!({ "effort": effort }));
        assert_eq!(responses.body["reasoning"], json!({ "effort": effort }));
        for res in [&chat, &messages, &responses] {
            assert!(res.body.get("thinking").is_none());
            assert!(res.body.get("enable_thinking").is_none());
        }
    }

    for enable_thinking in [true, false] {
        let chat = client
            .compile_request(
                &Request::prompt(provider.chat("qwen3.7-plus"), "Hello")
                    .tools([lookup_tool()])
                    .max_tokens(1234)
                    .top_k(20)
                    .provider_options(
                        alibaba::AlibabaChatOptions::new()
                            .enable_thinking(enable_thinking)
                            .thinking_budget(512)
                            .preserve_thinking(false)
                            .clear_thinking(false)
                            .tool_stream(false)
                            .parallel_tool_calls(false)
                            .repetition_penalty(1.1)
                            .response_format(json!({ "type": "json_object" }))
                            .enable_search(true)
                            .search_options(json!({
                                "forced_search": true,
                                "search_strategy": "future-strategy",
                                "enable_search_extension": false
                            })),
                    ),
            )
            .unwrap();
        assert_eq!(chat.body["enable_thinking"], enable_thinking);
        assert_eq!(chat.body["thinking_budget"], 512);
        assert_eq!(chat.body["preserve_thinking"], false);
        assert_eq!(chat.body["clear_thinking"], false);
        assert_eq!(chat.body["tool_stream"], false);
        assert_eq!(chat.body["parallel_tool_calls"], false);
        assert_eq!(chat.body["repetition_penalty"], 1.1);
        assert_eq!(chat.body["max_completion_tokens"], 1234);
        assert_eq!(chat.body["top_k"], 20);
        assert_eq!(
            chat.body["response_format"],
            json!({ "type": "json_object" })
        );
        assert_eq!(chat.body["enable_search"], true);
        assert_eq!(
            chat.body["search_options"],
            json!({
                "forced_search": true,
                "search_strategy": "future-strategy",
                "enable_search_extension": false
            })
        );
        assert!(chat.body.get("max_tokens").is_none());
        assert!(chat.body["tools"][0]["function"].get("strict").is_none());

        let responses = client
            .compile_request(
                &Request::prompt(provider.responses("qwen3.7-plus"), "Hello").provider_options(
                    alibaba::AlibabaResponsesOptions::new()
                        .enable_thinking(enable_thinking)
                        .store(false)
                        .previous_response_id("resp_previous"),
                ),
            )
            .unwrap();
        assert_eq!(responses.body["enable_thinking"], enable_thinking);
        assert_eq!(responses.body["store"], false);
        assert_eq!(responses.body["previous_response_id"], "resp_previous");
    }

    use opencode_ai::providers::anthropic::{AnthropicOptions, AnthropicThinking};
    for (thinking_in, expected_out) in [
        (
            AnthropicThinking::enabled_without_budget(),
            json!({ "type": "enabled" }),
        ),
        (AnthropicThinking::disabled(), json!({ "type": "disabled" })),
        (
            AnthropicThinking::enabled(512),
            json!({ "type": "enabled", "budget_tokens": 512 }),
        ),
    ] {
        let messages = client
            .compile_request(
                &Request::prompt(provider.messages("qwen3.7-plus"), "Hello")
                    .provider_options(AnthropicOptions::new().thinking(thinking_in)),
            )
            .unwrap();
        assert_eq!(messages.body["thinking"], expected_out);
    }
}

#[test]
fn alibaba_fits_explicit_thinking_budgets_to_half_output_limit() {
    let client = offline_client();
    let provider = alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture");

    let chat_with_limit = client
        .compile_request(
            &Request::prompt(provider.chat("qwen3.7-plus"), "hi")
                .max_tokens(32_000)
                .provider_options(
                    alibaba::AlibabaChatOptions::new()
                        .enable_thinking(true)
                        .thinking_budget(131_071),
                ),
        )
        .unwrap();
    assert_eq!(chat_with_limit.body["thinking_budget"], 16_000);

    let chat_no_limit = client
        .compile_request(
            &Request::prompt(provider.chat("qwen3.7-plus"), "hi").provider_options(
                alibaba::AlibabaChatOptions::new()
                    .enable_thinking(true)
                    .thinking_budget(131_071),
            ),
        )
        .unwrap();
    assert_eq!(chat_no_limit.body["thinking_budget"], 131_071);

    let messages = client
        .compile_request(
            &Request::prompt(provider.messages("qwen3.7-plus"), "hi")
                .max_tokens(32_000)
                .provider_options(
                    opencode_ai::providers::anthropic::AnthropicOptions::new().thinking(
                        opencode_ai::providers::anthropic::AnthropicThinking::enabled(131_071),
                    ),
                ),
        )
        .unwrap();
    assert_eq!(
        messages.body["thinking"],
        json!({ "type": "enabled", "budget_tokens": 16_000 })
    );
}

#[test]
fn alibaba_rejects_mismatched_provider_options_before_execution() {
    let client = offline_client();
    let provider = alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture");

    let err_chat = client
        .compile_request(
            &Request::prompt(provider.chat("qwen3.8-max"), "Hello")
                .provider_options(alibaba::AlibabaResponsesOptions::new().enable_thinking(false)),
        )
        .unwrap_err();
    assert!(matches!(
        err_chat.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    let err_responses = client
        .compile_request(
            &Request::prompt(provider.responses("qwen3.8-max"), "Hello")
                .provider_options(alibaba::AlibabaChatOptions::new().preserve_thinking(false)),
        )
        .unwrap_err();
    assert!(matches!(
        err_responses.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    let err_messages = client
        .compile_request(
            &Request::prompt(provider.messages("qwen3.8-max"), "Hello")
                .provider_options(alibaba::AlibabaChatOptions::new().enable_thinking(true)),
        )
        .unwrap_err();
    assert!(matches!(
        err_messages.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
}

#[test]
fn alibaba_preserves_unsigned_and_signed_messages_thinking_without_budget() {
    let client = offline_client();
    let provider = alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture");
    let model = provider.messages("qwen3.8-max");

    let mut signed = ReasoningPart::new("signed");
    let mut inner = Map::new();
    inner.insert("signature".into(), Value::String("opaque".into()));
    let mut meta = BTreeMap::new();
    meta.insert("alibaba".into(), inner);
    signed.native = Some(meta);

    let compiled = client
        .compile_request(
            &Request::messages(
                model,
                [
                    Message::user("Hello"),
                    Message::assistant(opencode_ai::AssistantMessage::new(vec![
                        opencode_ai::AssistantContentPart::Reasoning(ReasoningPart::new(
                            "unsigned",
                        )),
                        opencode_ai::AssistantContentPart::Reasoning(signed),
                    ])),
                ],
            )
            .provider_options(
                opencode_ai::providers::anthropic::AnthropicOptions::new()
                    .thinking(opencode_ai::providers::anthropic::AnthropicThinking::enabled_without_budget())
                    .effort("low"),
            ),
        )
        .unwrap();

    assert_eq!(compiled.body["thinking"], json!({ "type": "enabled" }));
    assert_eq!(
        compiled.body["messages"][1]["content"],
        json!([
            { "type": "thinking", "thinking": "unsigned", "signature": "" },
            { "type": "thinking", "thinking": "signed", "signature": "opaque" }
        ])
    );
}

#[tokio::test]
async fn alibaba_serializes_messages_config_request_controls_and_http_overlay() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_fixture\",\"content\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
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

    let provider = alibaba::Alibaba::from_base_url("https://gateway.example/v1").api_key("fixture");

    let mut overlay = Map::new();
    overlay.insert("output_config".into(), json!({ "effort": "medium" }));
    overlay.insert("extension".into(), json!(true));

    let model = provider.messages("qwen3.8-max");
    client
        .generate(
            Request::prompt(model, "Hello")
                .provider_options(
                    opencode_ai::providers::anthropic::AnthropicOptions::new()
                        .thinking(
                            opencode_ai::providers::anthropic::AnthropicThinking::enabled(512),
                        )
                        .effort("low"),
                )
                .http(HttpOptions::default().body(Value::Object(overlay))),
        )
        .await
        .unwrap();

    let sent = captured.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://gateway.example/v1/messages");
    assert_eq!(
        sent[0].headers.get("authorization").map(String::as_str),
        Some("Bearer fixture")
    );
    assert_eq!(
        sent[0].headers.get("anthropic-version").map(String::as_str),
        Some("2023-06-01")
    );
    let body: Value = serde_json::from_slice(sent[0].body.as_ref().unwrap()).unwrap();
    assert_eq!(
        body["thinking"],
        json!({ "type": "enabled", "budget_tokens": 512 })
    );
    assert_eq!(body["output_config"], json!({ "effort": "medium" }));
    assert_eq!(body["extension"], true);
}

#[tokio::test]
async fn alibaba_responses_lowers_hosted_tools_named_choice_and_replays_web_extractor() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sse = concat!(
        "event: response.output_item.done\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"web_extractor_call\",\"id\":\"extract_1\",\"status\":\"completed\",\"urls\":[\"https://example.com\"],\"goal\":\"Read the page\",\"result\":{\"text\":\"fixture\"}}}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{}}\n\n"
    );
    let client = Client::builder()
        .transport(Arc::new(DynamicTransport {
            captured: captured.clone(),
            response_body: sse.into(),
        }))
        .build()
        .unwrap();

    let provider = alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture");
    let model = provider.responses("qwen3.8-max");
    let req = Request::prompt(model.clone(), "Hello").tools([
        alibaba::web_search(),
        alibaba::web_extractor(),
        alibaba::code_interpreter(),
        lookup_tool(),
    ]);

    let compiled = client.compile_request(&req).unwrap();
    assert_eq!(compiled.body["tools"][0]["type"], "web_search");
    assert_eq!(compiled.body["tools"][1]["type"], "web_extractor");
    assert_eq!(compiled.body["tools"][2]["type"], "code_interpreter");
    assert_eq!(compiled.body["tools"][3]["type"], "function");
    assert_eq!(compiled.body["tools"][3]["name"], "lookup");

    let named = client
        .compile_request(
            &Request::prompt(model.clone(), "Hello")
                .tools([lookup_tool()])
                .tool_choice(ToolChoice::tool("lookup")),
        )
        .unwrap();
    assert_eq!(
        named.body["tool_choice"],
        json!({
            "type": "allowed_tools",
            "mode": "required",
            "tools": [{ "type": "function", "name": "lookup" }]
        })
    );

    let res = client.generate(req).await.unwrap();
    let calls = res.message.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "web_extractor");
    assert_eq!(calls[0].provider_executed, Some(true));
    assert_eq!(
        calls[0].input,
        json!({ "urls": ["https://example.com"], "goal": "Read the page" })
    );

    let replay = client
        .compile_request(&Request::messages(
            model,
            [
                Message::user("Hello"),
                Message::assistant(res.message),
                Message::user("Continue"),
            ],
        ))
        .unwrap();
    let input = replay.body["input"].as_array().unwrap();
    assert!(input.iter().any(|item| {
        item["type"] == "web_extractor_call"
            && item["id"] == "extract_1"
            && item["urls"] == json!(["https://example.com"])
            && item["goal"] == "Read the page"
            && item["result"] == json!({ "text": "fixture" })
    }));
}

// =============================================================================
// Recorded cassette conformance tests (32 / 32 Alibaba cassettes)
// =============================================================================

#[tokio::test]
async fn replays_all_alibaba_effort_cassettes() {
    let provider = alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture");

    let cases: &[(&str, &str, Option<&str>)] = &[
        (
            "alibaba-chat/qwen-3-8-max-streams-default-effort",
            "chat-completions",
            None,
        ),
        (
            "alibaba-chat/qwen-3-8-max-streams-low-effort",
            "chat-completions",
            Some("low"),
        ),
        (
            "alibaba-chat/qwen-3-8-max-streams-high-effort",
            "chat-completions",
            Some("high"),
        ),
        (
            "alibaba-chat/qwen-3-8-max-streams-max-effort",
            "chat-completions",
            Some("max"),
        ),
        (
            "alibaba-messages/qwen-3-8-max-streams-default-effort",
            "messages",
            None,
        ),
        (
            "alibaba-messages/qwen-3-8-max-streams-low-effort",
            "messages",
            Some("low"),
        ),
        (
            "alibaba-messages/qwen-3-8-max-streams-high-effort",
            "messages",
            Some("high"),
        ),
        (
            "alibaba-messages/qwen-3-8-max-streams-max-effort",
            "messages",
            Some("max"),
        ),
        (
            "alibaba-responses/qwen-3-8-max-streams-default-effort",
            "responses",
            None,
        ),
        (
            "alibaba-responses/qwen-3-8-max-streams-low-effort",
            "responses",
            Some("low"),
        ),
        (
            "alibaba-responses/qwen-3-8-max-streams-high-effort",
            "responses",
            Some("high"),
        ),
        (
            "alibaba-responses/qwen-3-8-max-streams-max-effort",
            "responses",
            Some("max"),
        ),
    ];

    for &(slug, api, effort) in cases {
        {
            let (client, transport) = client_for(slug);
            let model = provider
                .model_with("qwen3.8-max", ModelDefinition::api(api))
                .unwrap();
            let mut req = Request::prompt(
                model,
                "What is 173 multiplied by 219? Reply with only the final integer.",
            )
            .max_tokens(4096);
            if let Some(e) = effort {
                req = match api {
                    "messages" => req.provider_options(
                        opencode_ai::providers::anthropic::AnthropicOptions::new().effort(e),
                    ),
                    "chat-completions" => {
                        req.provider_options(alibaba::AlibabaChatOptions::new().reasoning_effort(e))
                    }
                    _ => req.provider_options(
                        alibaba::AlibabaResponsesOptions::new().reasoning_effort(e),
                    ),
                };
            }
            let (res, _) = collect_events(&client, req).await;
            assert!(
                res.message.text().replace(',', "").contains("37887"),
                "{slug}: got {:?}",
                res.message.text()
            );
            assert!(
                !res.message.reasoning().is_empty(),
                "{slug}: expected reasoning"
            );
            assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
            assert_usage(&res);
            transport.assert_exhausted();
        }
    }
}

#[tokio::test]
async fn replays_all_alibaba_tool_loop_and_follow_up_cassettes() {
    let provider = alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture");

    for (slug, api) in [
        (
            "alibaba-chat/qwen-3-8-max-replays-reasoning-through-a-tool-loop-and-follow-up",
            "chat-completions",
        ),
        (
            "alibaba-messages/qwen-3-8-max-replays-reasoning-through-a-tool-loop-and-follow-up",
            "messages",
        ),
        (
            "alibaba-responses/qwen-3-8-max-replays-reasoning-through-a-tool-loop-and-follow-up",
            "responses",
        ),
    ] {
        let (client, transport) = client_for(slug);
        let model = provider
            .model_with("qwen3.8-max", ModelDefinition::api(api))
            .unwrap();
        let prompt = "We have a budget of 38000 dollars for 219 trips costing 173 dollars each. Calculate whether that is affordable. If it is, use get_weather to look up the current weather in Paris. After receiving the result, report the weather in one short sentence.";

        let make_req = |messages: Vec<Message>| {
            let mut r = Request::messages(model.clone(), messages)
                .tools([paris_weather_tool()])
                .max_tokens(4096);
            match api {
                "messages" => r = r.reasoning(opencode_ai::ReasoningEffort::Medium),
                "chat-completions" => {
                    r = r.provider_options(
                        alibaba::AlibabaChatOptions::new()
                            .reasoning_effort(opencode_ai::ReasoningEffort::Medium)
                            .preserve_thinking(true)
                            .tool_stream(true),
                    );
                }
                _ => {
                    r = r.provider_options(
                        alibaba::AlibabaResponsesOptions::new()
                            .reasoning_effort(opencode_ai::ReasoningEffort::Medium)
                            .store(false),
                    );
                }
            }
            r
        };

        let m0 = vec![Message::user(prompt)];
        let (first, first_events) = collect_events(&client, make_req(m0.clone())).await;
        assert_eq!(first.finish.reason, FinishReason::ToolCalls, "{slug}");
        assert_eq!(first.message.tool_calls().len(), 1, "{slug}");
        assert_eq!(first.message.tool_calls()[0].name, "get_weather");
        assert_eq!(first.message.tool_calls()[0].input["city"], "Paris");
        assert!(!first.message.reasoning().is_empty(), "{slug}");
        assert!(
            first_events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolInputDelta(_))),
            "{slug}"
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
        assert!(
            second.message.text().to_ascii_lowercase().contains("sunny"),
            "{slug}: {:?}",
            second.message.text()
        );
        assert!(second.message.tool_calls().is_empty(), "{slug}");
        assert_eq!(second.finish.reason, FinishReason::Stop, "{slug}");
        assert_usage(&second);

        let mut m2 = m1;
        m2.push(Message::assistant(second.message));
        m2.push(Message::user(
            "What temperature did the tool report? Reply with only the temperature.",
        ));
        let (third, _) = collect_events(&client, make_req(m2)).await;
        assert!(third.message.text().contains("18"), "{slug}");
        assert!(third.message.tool_calls().is_empty(), "{slug}");
        assert_eq!(third.finish.reason, FinishReason::Stop, "{slug}");
        assert_usage(&third);

        transport.assert_exhausted();
    }
}

#[tokio::test]
async fn replays_all_alibaba_thinking_toggle_image_and_named_tool_cassettes() {
    let provider = alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture");
    let png = restroom_png();

    let apis = [
        (
            "chat-completions",
            "alibaba-chat/qwen-3-7-plus-streams-thinking-disabled",
            "alibaba-chat/qwen-3-7-plus-streams-thinking-enabled",
            "alibaba-chat/qwen-3-8-flash-reads-image-bytes",
            "alibaba-chat/qwen-3-8-max-obeys-named-tool-choice",
        ),
        (
            "messages",
            "alibaba-messages/qwen-3-7-plus-streams-thinking-disabled",
            "alibaba-messages/qwen-3-7-plus-streams-thinking-enabled",
            "alibaba-messages/qwen-3-8-flash-reads-image-bytes",
            "alibaba-messages/qwen-3-8-max-obeys-named-tool-choice",
        ),
        (
            "responses",
            "alibaba-responses/qwen-3-7-plus-streams-thinking-disabled",
            "alibaba-responses/qwen-3-7-plus-streams-thinking-enabled",
            "alibaba-responses/qwen-3-8-flash-reads-image-bytes",
            "alibaba-responses/qwen-3-8-max-obeys-named-tool-choice",
        ),
    ];

    for (api, thinking_off_slug, thinking_on_slug, image_slug, named_slug) in apis {
        // Thinking enabled & disabled (6 cassettes)
        for (enabled, slug) in [(false, thinking_off_slug), (true, thinking_on_slug)] {
            let (client, transport) = client_for(slug);
            let model = provider
                .model_with("qwen3.7-plus", ModelDefinition::api(api))
                .unwrap();
            let mut req = Request::prompt(
                model,
                "What is 173 multiplied by 219? Reply with only the final integer.",
            )
            .max_tokens(4096);
            match api {
                "messages" => {
                    let thinking = if enabled {
                        opencode_ai::providers::anthropic::AnthropicThinking::enabled(1024)
                    } else {
                        opencode_ai::providers::anthropic::AnthropicThinking::disabled()
                    };
                    req = req.provider_options(
                        opencode_ai::providers::anthropic::AnthropicOptions::new()
                            .thinking(thinking),
                    );
                }
                "chat-completions" => {
                    let mut opts = alibaba::AlibabaChatOptions::new().enable_thinking(enabled);
                    if enabled {
                        opts = opts.thinking_budget(1024);
                    }
                    req = req.provider_options(opts);
                }
                _ => {
                    req = req.provider_options(
                        alibaba::AlibabaResponsesOptions::new().enable_thinking(enabled),
                    );
                }
            }
            let (res, _) = collect_events(&client, req).await;
            assert!(
                res.message.text().replace(',', "").contains("37887"),
                "{slug}"
            );
            assert_eq!(!res.message.reasoning().is_empty(), enabled, "{slug}");
            assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
            assert_usage(&res);
            transport.assert_exhausted();
        }

        // Image bytes (3 cassettes)
        {
            let slug = image_slug;
            let (client, transport) = client_for(slug);
            let model = provider
                .model_with("qwen3.8-flash", ModelDefinition::api(api))
                .unwrap();
            let mut req = Request::prompt_parts(
                model,
                [
                    UserContentPart::from(
                        "Read the three words in this image. Reply with only the words in order.",
                    ),
                    UserContentPart::Media(MediaPart::new(MediaAsset::from_bytes(
                        png.clone(),
                        "image/png",
                    ))),
                ],
            )
            .max_tokens(4096);
            if api == "messages" {
                req = req.provider_options(
                    opencode_ai::providers::anthropic::AnthropicOptions::new()
                        .thinking(opencode_ai::providers::anthropic::AnthropicThinking::disabled()),
                );
            } else if api == "chat-completions" {
                req =
                    req.provider_options(alibaba::AlibabaChatOptions::new().enable_thinking(false));
            } else {
                req = req.provider_options(
                    alibaba::AlibabaResponsesOptions::new().enable_thinking(false),
                );
            }
            let (res, _) = collect_events(&client, req).await;
            assert!(
                res.message
                    .text()
                    .to_ascii_lowercase()
                    .contains("jiggling restroom prison"),
                "{slug}: {:?}",
                res.message.text()
            );
            assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
            transport.assert_exhausted();
        }

        // Named tool choice (3 cassettes)
        {
            let slug = named_slug;
            let (client, transport) = client_for(slug);
            let model = provider
                .model_with("qwen3.8-max", ModelDefinition::api(api))
                .unwrap();
            let mut req = Request::prompt(model, "Find the current weather in Paris.")
                .tools([named_weather_tool()])
                .tool_choice(ToolChoice::tool("get_weather"))
                .max_tokens(4096);
            if api == "messages" {
                req = req.provider_options(
                    opencode_ai::providers::anthropic::AnthropicOptions::new()
                        .thinking(opencode_ai::providers::anthropic::AnthropicThinking::disabled()),
                );
            } else if api == "chat-completions" {
                req = req.provider_options(
                    alibaba::AlibabaChatOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::None),
                );
            } else {
                req = req.provider_options(
                    alibaba::AlibabaResponsesOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::None),
                );
            }
            let (res, _) = collect_events(&client, req).await;
            let calls = res.message.tool_calls();
            assert_eq!(calls.len(), 1, "{slug}");
            assert_eq!(calls[0].name, "get_weather");
            assert_eq!(calls[0].input["city"], "Paris");
            let expected_finish = if api == "messages" {
                FinishReason::Stop
            } else {
                FinishReason::ToolCalls
            };
            assert_eq!(res.finish.reason, expected_finish, "{slug}");
            if api == "messages" {
                assert_eq!(res.finish.raw.as_deref(), Some("end_turn"));
            }
            transport.assert_exhausted();
        }
    }
}

#[tokio::test]
async fn replays_alibaba_structured_output_stored_response_and_hosted_tools() {
    let provider = alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture");

    // Chat JSON object
    {
        let (client, transport) = client_for("alibaba-chat/qwen-3-8-max-returns-a-json-object");
        let req = Request::prompt(
            provider.chat("qwen3.8-max"),
            "Return a JSON object with one key \"city\" set to the capital city of France.",
        )
        .provider_options(
            alibaba::AlibabaChatOptions::new()
                .reasoning_effort(opencode_ai::ReasoningEffort::None)
                .response_format(json!({ "type": "json_object" })),
        )
        .max_tokens(1024);
        let (res, _) = collect_events(&client, req).await;
        let parsed: Value = serde_json::from_str(&res.message.text()).unwrap();
        assert_eq!(parsed, json!({ "city": "Paris" }));
        assert_eq!(res.finish.reason, FinishReason::Stop);
        transport.assert_exhausted();
    }

    // Messages JSON schema
    {
        let (client, transport) = client_for("alibaba-messages/qwen-3-8-max-follows-a-json-schema");
        let req = Request::prompt(
            provider.messages("qwen3.8-max"),
            "Return a JSON object with one key \"city\" set to the capital city of France.",
        )
        .provider_options(
            opencode_ai::providers::anthropic::AnthropicOptions::new()
                .thinking(opencode_ai::providers::anthropic::AnthropicThinking::disabled())
                .output_config(opencode_ai::providers::anthropic::OutputConfig {
                    effort: None,
                    format: Some(
                        opencode_ai::providers::anthropic::JsonOutputFormat::json_schema(json!({
                            "type": "object",
                            "properties": { "city": { "type": "string" } },
                            "required": ["city"],
                            "additionalProperties": false
                        })),
                    ),
                }),
        )
        .max_tokens(1024);
        let (res, _) = collect_events(&client, req).await;
        let parsed: Value = serde_json::from_str(&res.message.text()).unwrap();
        assert_eq!(parsed, json!({ "city": "Paris" }));
        assert_eq!(res.finish.reason, FinishReason::Stop);
        transport.assert_exhausted();
    }

    // Responses stored continuation
    {
        let (client, transport) =
            client_for("alibaba-responses/qwen-3-8-max-continues-a-stored-response");
        let model = provider.responses("qwen3.8-max");
        let (_, events) = collect_events(
            &client,
            Request::prompt(
                model.clone(),
                "Remember the password word apricot. Reply OK.",
            )
            .provider_options(
                alibaba::AlibabaResponsesOptions::new()
                    .store(true)
                    .reasoning_effort(opencode_ai::ReasoningEffort::None),
            )
            .max_tokens(1024),
        )
        .await;
        let response_id = events
            .iter()
            .find_map(|e| match e {
                StreamEvent::Finish(f) => f
                    .native
                    .as_ref()?
                    .get("alibaba")?
                    .get("responseId")?
                    .as_str()
                    .map(str::to_owned),
                _ => None,
            })
            .expect("Alibaba responseId on finish");

        let (second, _) = collect_events(
            &client,
            Request::prompt(
                model,
                "What word did I ask you to remember? Reply with only the word.",
            )
            .provider_options(
                alibaba::AlibabaResponsesOptions::new()
                    .previous_response_id(response_id)
                    .store(true)
                    .reasoning_effort(opencode_ai::ReasoningEffort::None),
            )
            .max_tokens(1024),
        )
        .await;
        assert!(
            second
                .message
                .text()
                .to_ascii_lowercase()
                .contains("apricot")
        );
        assert_eq!(second.finish.reason, FinishReason::Stop);
        transport.assert_exhausted();
    }

    // Responses hosted web search & web extractor
    {
        let (client, transport) =
            client_for("alibaba-responses/qwen-3-8-max-uses-hosted-web-search-and-extraction");
        let model = provider.responses("qwen3.8-max");
        let prompt = "Use web search to find Alibaba Cloud Model Studio's official documentation, then use web_extractor to read the page. Give a brief summary with the source URL.";
        let (res, events) = collect_events(
            &client,
            Request::prompt(model.clone(), prompt)
                .tools([alibaba::web_search(), alibaba::web_extractor()])
                .provider_options(
                    alibaba::AlibabaResponsesOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::Low)
                        .store(false),
                )
                .max_tokens(4096),
        )
        .await;
        let calls = res.message.tool_calls();
        assert!(
            calls
                .iter()
                .any(|c| c.name == "web_search" && c.provider_executed == Some(true))
        );
        assert!(
            calls
                .iter()
                .any(|c| c.name == "web_extractor" && c.provider_executed == Some(true))
        );
        assert!(res.message.text().to_ascii_lowercase().contains("alibaba"));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolResult(_)))
        );

        let replay = client
            .compile_request(
                &Request::messages(
                    model,
                    [
                        Message::user(prompt),
                        Message::assistant(res.message),
                        Message::user("Summarize in one sentence."),
                    ],
                )
                .tools([alibaba::web_search(), alibaba::web_extractor()])
                .provider_options(
                    alibaba::AlibabaResponsesOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::Low)
                        .store(false),
                )
                .max_tokens(4096),
            )
            .unwrap();
        let input = replay.body["input"].as_array().unwrap();
        assert!(input.iter().any(|i| i["type"] == "web_search_call"));
        assert!(input.iter().any(|i| i["type"] == "web_extractor_call"));
        transport.assert_exhausted();
    }

    // Responses hosted code interpreter
    {
        let (client, transport) =
            client_for("alibaba-responses/qwen-3-8-max-uses-hosted-code-interpreter");
        let model = provider.responses("qwen3.8-max");
        let (res, events) = collect_events(
            &client,
            Request::prompt(
                model,
                "Use the code interpreter to compute the SHA-256 hash of the UTF-8 string hello (no newline). Reply with only the hash.",
            )
            .tools([alibaba::code_interpreter()])
            .reasoning(opencode_ai::ReasoningEffort::Low)
            .max_tokens(4096),
        )
        .await;
        assert!(
            res.message
                .tool_calls()
                .iter()
                .any(|c| c.name == "code_interpreter" && c.provider_executed == Some(true))
        );
        assert!(
            res.message
                .text()
                .contains("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolResult(_)))
        );
        transport.assert_exhausted();
    }
}
