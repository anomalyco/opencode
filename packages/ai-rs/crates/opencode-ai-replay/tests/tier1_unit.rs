//! Focused unit & edge-case tests porting the TypeScript unit test files for Tier 1 providers
//! and protocols (one test per case):
//! - groq.test.ts
//! - cohere.test.ts
//! - digitalocean.test.ts
//! - cloudflare.test.ts
//! - openrouter.test.ts
//! - vercel-ai-gateway.test.ts
//! - venice.test.ts
//! - xai-responses.test.ts
//! - mistral-chat.test.ts
//! - openai-compatible-responses.test.ts

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::{
    cerebras, cloudflare_ai_gateway, cloudflare_workers_ai, cohere, deepinfra, deepseek,
    digitalocean, fireworks, groq, mistral, openai_compatible, openrouter, togetherai, venice,
    vercel_ai_gateway, xai,
};
use opencode_ai::schema::options::{CacheMessagesPolicy, ReasoningCapabilities};
use opencode_ai::transport::{HttpRequest, HttpResponse, TransportError};
use opencode_ai::{
    AiErrorReason, AssistantContentPart, AssistantMessage, CacheHint, CacheOptions, CachePolicy,
    Capabilities, Client, FinishReason, HttpOptions, MediaAsset, MediaPart, Message,
    NativeMetadata, ProviderProblem, ReasoningPart, StreamEvent, SystemPart, TextPart, TextRequest,
    TimeoutOptions, ToolCallPart, ToolChoice, ToolDefinition, ToolEntry, ToolNamespace,
    ToolResultContentPart, ToolResultPart, ToolResultValue, Transport, UserContentPart,
};
use serde_json::{Map, Value, json};

type ResponderFn = Arc<dyn Fn(HttpRequest) -> HttpResponse + Send + Sync>;

struct MockTransport {
    responder: ResponderFn,
    captured: Arc<Mutex<Vec<HttpRequest>>>,
}

impl MockTransport {
    fn fixed_sse(events: Vec<Value>, done: bool) -> (Client, Arc<Mutex<Vec<HttpRequest>>>) {
        let mut body = String::new();
        for ev in events {
            if let Some(s) = ev.as_str() {
                body.push_str(&format!("data: {s}\n\n"));
            } else {
                body.push_str(&format!(
                    "data: {}\n\n",
                    serde_json::to_string(&ev).unwrap()
                ));
            }
        }
        if done {
            body.push_str("data: [DONE]\n\n");
        }
        Self::fixed_raw(200, "text/event-stream", body)
    }

    fn fixed_raw(
        status: u16,
        content_type: &str,
        body: String,
    ) -> (Client, Arc<Mutex<Vec<HttpRequest>>>) {
        let ct = content_type.to_owned();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let cap_clone = captured.clone();
        let transport = Self {
            responder: Arc::new(move |_req| {
                let mut headers = BTreeMap::new();
                headers.insert("content-type".into(), ct.clone());
                let bytes = Bytes::from(body.clone());
                HttpResponse {
                    status,
                    headers,
                    body: Box::pin(futures_util::stream::iter(vec![Ok(bytes)])),
                }
            }),
            captured: cap_clone,
        };
        let client = Client::builder()
            .transport(Arc::new(transport))
            .no_retry()
            .build()
            .unwrap();
        (client, captured)
    }
}

impl Transport for MockTransport {
    fn send(
        &self,
        request: HttpRequest,
    ) -> Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<HttpResponse, TransportError>>
                + Send
                + '_,
        >,
    > {
        self.captured.lock().unwrap().push(request.clone());
        let resp = (self.responder)(request);
        Box::pin(async move { Ok(resp) })
    }
}

fn compiler() -> Client {
    MockTransport::fixed_raw(200, "text/event-stream", String::new()).0
}

fn weather_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string" } },
        "required": ["city"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new("get_weather", "Get current weather for a city.", schema)
}

fn lookup_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": {}
    }))
    .unwrap();
    ToolDefinition::new("lookup", "Lookup", schema)
}

fn chat_frame(delta: Value, finish_reason: Option<&str>) -> Value {
    json!({
        "id": "chatcmpl_fixture",
        "choices": [{ "delta": delta, "finish_reason": finish_reason }]
    })
}

// =============================================================================
// 1. Groq (groq.test.ts)
// =============================================================================

#[test]
fn groq_defaults_to_parsed_reasoning_without_strict_tools() {
    let model = groq::Groq::from_env()
        .api_key("fixture")
        .model("llama-3.3-70b-versatile");
    assert_eq!(model.base_url(), Some("https://api.groq.com/openai/v1"));
    let compiled = compiler()
        .compile_request(
            &TextRequest::prompt(model, "Hello")
                .tools([weather_tool()])
                .max_tokens(64),
        )
        .unwrap();
    assert_eq!(compiled.protocol, "groq-chat");
    assert_eq!(compiled.body.get("max_completion_tokens"), Some(&json!(64)));
    assert_eq!(
        compiled.body.get("stream_options"),
        Some(&json!({ "include_usage": true }))
    );
    assert_eq!(
        compiled.body.get("reasoning_format"),
        Some(&json!("parsed"))
    );
    for k in [
        "store",
        "max_tokens",
        "include_reasoning",
        "parallel_tool_calls",
        "service_tier",
        "user",
    ] {
        assert!(!compiled.body.contains_key(k), "unexpected key {k}");
    }
    assert!(
        compiled.body["tools"][0]["function"]
            .get("strict")
            .is_none()
    );
}

#[test]
fn groq_lowers_options_for_custom_endpoint_and_overrides() {
    let mut overlay = Map::new();
    overlay.insert("custom".into(), json!("value"));
    let custom = groq::Groq::from_env()
        .api_key("fixture")
        .base_url("https://gateway.example/v1")
        .header("x-client", "test")
        .model_with(
            "qwen/qwen3.6-27b",
            ModelDefinition::default()
                .http(HttpOptions::default().body(overlay))
                .native(
                    groq::GroqOptions::default()
                        .reasoning_effort("default")
                        .parallel_tool_calls(true)
                        .service_tier("flex")
                        .user("test-user"),
                ),
        )
        .unwrap();
    let compiled = compiler()
        .compile_request(
            &TextRequest::prompt(custom, "Hello")
                .tools([weather_tool()])
                .native(
                    groq::GroqOptions::default()
                        .parallel_tool_calls(false)
                        .include_reasoning(false),
                ),
        )
        .unwrap();
    assert_eq!(
        compiled.http_request.url,
        "https://gateway.example/v1/chat/completions"
    );
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("x-client")
            .map(String::as_str),
        Some("test")
    );
    assert_eq!(compiled.body.get("custom"), Some(&json!("value")));
    assert_eq!(
        compiled.body.get("reasoning_effort"),
        Some(&json!("default"))
    );
    assert_eq!(
        compiled.body.get("reasoning_format"),
        Some(&json!("parsed"))
    );
    assert_eq!(
        compiled.body.get("parallel_tool_calls"),
        Some(&json!(false))
    );
    assert_eq!(compiled.body.get("service_tier"), Some(&json!("flex")));
    assert_eq!(compiled.body.get("user"), Some(&json!("test-user")));
    assert!(!compiled.body.contains_key("include_reasoning"));
}

#[test]
fn groq_sends_parallel_tool_calls_only_with_tools() {
    let oss = groq::Groq::from_env()
        .api_key("fixture")
        .model("openai/gpt-oss-20b");
    let with_tools = compiler()
        .compile_request(
            &TextRequest::prompt(oss.clone(), "Hello")
                .tools([weather_tool()])
                .tool_choice(ToolChoice::Auto {
                    disable_parallel_tool_use: Some(true),
                }),
        )
        .unwrap();
    assert_eq!(
        with_tools.body.get("parallel_tool_calls"),
        Some(&json!(false))
    );
    let without_tools = compiler()
        .compile_request(
            &TextRequest::prompt(oss, "Hello")
                .native(groq::GroqOptions::default().parallel_tool_calls(true)),
        )
        .unwrap();
    assert!(!without_tools.body.contains_key("parallel_tool_calls"));
}

#[test]
fn groq_replays_reasoning_only_when_present_and_omits_format_for_gpt_oss() {
    let oss = groq::Groq::from_env()
        .api_key("fixture")
        .model("openai/gpt-oss-20b");
    let replayed = compiler()
        .compile_request(
            &TextRequest::messages(
                oss,
                [
                    Message::user("Think"),
                    Message::assistant(AssistantMessage::new(vec![
                        AssistantContentPart::Reasoning(ReasoningPart::new("Thinking")),
                        AssistantContentPart::Text(TextPart::new("Answer")),
                    ])),
                    Message::user("Again"),
                    Message::assistant_text("Answer only"),
                    Message::user("Continue"),
                ],
            )
            .reasoning(opencode_ai::ReasoningEffort::Low)
            .native(groq::GroqOptions::default().include_reasoning(false)),
        )
        .unwrap();
    assert_eq!(replayed.body.get("include_reasoning"), Some(&json!(false)));
    assert!(!replayed.body.contains_key("reasoning_format"));
    assert_eq!(replayed.body["messages"][1]["reasoning"], json!("Thinking"));
    assert!(
        replayed.body["messages"][1]
            .get("reasoning_content")
            .is_none()
    );
    assert!(replayed.body["messages"][3].get("reasoning").is_none());

    for id in [
        "openai/gpt-oss-20b",
        "openai/gpt-oss-120b",
        "openai/gpt-oss-safeguard-20b",
    ] {
        let m = groq::Groq::from_env().api_key("fixture").model(id);
        let c = compiler()
            .compile_request(&TextRequest::prompt(m, "Hello"))
            .unwrap();
        assert!(!c.body.contains_key("reasoning_format"));
        assert!(!c.body.contains_key("include_reasoning"));
    }
}

#[test]
fn groq_omits_reasoning_format_for_non_reasoning_models() {
    let provider = groq::Groq::from_env().api_key("fixture");
    for id in [
        "allam-2-7b",
        "meta-llama/llama-prompt-guard-2-22m",
        "meta-llama/llama-prompt-guard-2-86m",
    ] {
        let compiled = compiler()
            .compile_request(&TextRequest::prompt(provider.model(id), "Hello"))
            .unwrap();
        assert!(
            !compiled.body.contains_key("reasoning_format"),
            "unexpected reasoning_format for {id}"
        );
    }

    let unsupported = provider
        .model_with(
            "llama-3.3-70b-versatile",
            ModelDefinition::default().capabilities(Capabilities {
                reasoning: Some(ReasoningCapabilities {
                    supported: Some(false),
                    ..ReasoningCapabilities::default()
                }),
                ..Capabilities::default()
            }),
        )
        .unwrap();
    let compiled = compiler()
        .compile_request(&TextRequest::prompt(unsupported, "Hello"))
        .unwrap();
    assert!(!compiled.body.contains_key("reasoning_format"));

    let supported = provider
        .model_with(
            "allam-2-7b",
            ModelDefinition::default().capabilities(Capabilities {
                reasoning: Some(ReasoningCapabilities {
                    supported: Some(true),
                    ..ReasoningCapabilities::default()
                }),
                ..Capabilities::default()
            }),
        )
        .unwrap();
    let compiled = compiler()
        .compile_request(&TextRequest::prompt(supported, "Hello"))
        .unwrap();
    assert_eq!(
        compiled.body.get("reasoning_format"),
        Some(&json!("parsed"))
    );

    let standalone = compiler()
        .compile_request(&TextRequest::prompt(
            provider.model("qwen/qwen3-32b"),
            "Hello",
        ))
        .unwrap();
    assert_eq!(
        standalone.body.get("reasoning_format"),
        Some(&json!("parsed"))
    );
}

#[test]
fn groq_rejects_invalid_option_types() {
    let bad = compiler()
        .compile_request(
            &TextRequest::prompt(
                groq::Groq::from_env().api_key("fixture").model("qwen"),
                "Hello",
            )
            .native(opencode_ai::providers::anthropic::AnthropicOptions::new()),
        )
        .unwrap_err();
    assert!(matches!(bad.reason(), AiErrorReason::InvalidRequest { .. }));
}

// =============================================================================
// 2. Cohere (cohere.test.ts)
// =============================================================================

#[test]
fn cohere_exposes_native_and_compatible_endpoints() {
    let prov = cohere::Cohere::from_env().api_key("fixture");
    assert_eq!(
        prov.model("command-a-03-2025").base_url(),
        Some("https://api.cohere.com/v2")
    );
    assert_eq!(
        prov.model_with(
            "command-a-03-2025",
            ModelDefinition::api("chat-completions")
        )
        .unwrap()
        .base_url(),
        Some("https://api.cohere.ai/compatibility/v1")
    );
}

#[test]
fn cohere_lowers_native_history_thinking_tools_and_sampling() {
    let prov = cohere::Cohere::from_env().api_key("fixture");
    let compiled = compiler()
        .compile_request(
            &TextRequest::messages(
                prov.model("command-a-reasoning-08-2025"),
                [
                    Message::user("Lookup Paris"),
                    Message::assistant(AssistantMessage::new(vec![
                        AssistantContentPart::ToolCall(ToolCallPart::new(
                            "lookup-1",
                            "lookup",
                            json!({ "city": "Paris" }),
                        )),
                    ])),
                    Message::tool(ToolResultPart::new(
                        "lookup-1",
                        "lookup",
                        ToolResultValue::json(json!({ "sunny": true })),
                    )),
                ],
            )
            .system_parts([
                SystemPart::new("Be concise.\nKeep this newline."),
                SystemPart::new("Second instructions."),
            ])
            .tools([lookup_tool()])
            .tool_choice(ToolChoice::required())
            .native(
                cohere::CohereOptions::new().thinking(cohere::CohereThinking::enabled(Some(128))),
            )
            .max_tokens(2048)
            .top_p(0.9)
            .top_k(10),
        )
        .unwrap();
    assert_eq!(compiled.body["p"], json!(0.9));
    assert_eq!(compiled.body["k"], json!(10));
    assert_eq!(compiled.body["max_tokens"], json!(2048));
    assert_eq!(
        compiled.body["thinking"],
        json!({ "type": "enabled", "token_budget": 128 })
    );
    assert_eq!(compiled.body["tool_choice"], json!("REQUIRED"));
}

#[test]
fn cohere_compatibility_omits_unsupported_openai_fields() {
    let prov = cohere::Cohere::from_env().api_key("fixture");
    let compat = compiler()
        .compile_request(
            &TextRequest::prompt(
                prov.model_with(
                    "command-a-reasoning-08-2025",
                    ModelDefinition::api("chat-completions"),
                )
                .unwrap(),
                "Hello",
            )
            .reasoning(opencode_ai::ReasoningEffort::High)
            .max_tokens(64),
        )
        .unwrap();
    assert_eq!(compat.body["reasoning_effort"], json!("high"));
    assert_eq!(compat.body["max_tokens"], json!(64));
    for k in [
        "store",
        "max_completion_tokens",
        "parallel_tool_calls",
        "prompt_cache_key",
    ] {
        assert!(!compat.body.contains_key(k));
    }
}

#[tokio::test]
async fn cohere_maps_inclusive_usage_and_retains_billed_units() {
    let prov = cohere::Cohere::from_env().api_key("fixture");
    let (mock, _) = MockTransport::fixed_sse(
        vec![
            json!({ "type": "message-start" }),
            json!({ "type": "content-start", "index": 0, "delta": { "message": { "content": { "type": "thinking", "thinking": "" } } } }),
            json!({ "type": "content-delta", "index": 0, "delta": { "message": { "content": { "thinking": "Think" } } } }),
            json!({ "type": "content-end", "index": 0 }),
            json!({ "type": "content-start", "index": 1, "delta": { "message": { "content": { "type": "text", "text": "" } } } }),
            json!({ "type": "content-delta", "index": 1, "delta": { "message": { "content": { "text": "OK" } } } }),
            json!({ "type": "content-end", "index": 1 }),
            json!({
                "type": "message-end",
                "delta": {
                    "finish_reason": "COMPLETE",
                    "usage": {
                        "tokens": { "input_tokens": 100, "output_tokens": 20, "reasoning_tokens": 10 },
                        "billed_units": { "input_tokens": 30, "output_tokens": 15 },
                        "cached_tokens": 60
                    }
                }
            }),
        ],
        false,
    );
    let res = mock
        .generate(TextRequest::prompt(prov.model("command-a-03-2025"), "Hi"))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "OK");
    assert_eq!(res.message.reasoning(), "Think");
    let u = res.usage.unwrap();
    assert_eq!(u.input_tokens, Some(100));
    assert_eq!(u.non_cached_input_tokens, Some(40));
    assert_eq!(u.cache_read_input_tokens, Some(60));
    assert_eq!(u.output_tokens, Some(20));
    assert_eq!(u.reasoning_tokens, Some(10));
    assert_eq!(u.total_tokens, Some(120));
    assert_eq!(
        u.native.unwrap()["cohere"]["billed_units"],
        json!({ "input_tokens": 30, "output_tokens": 15 })
    );
}

#[tokio::test]
async fn cohere_rejects_incomplete_stream() {
    let prov = cohere::Cohere::from_env().api_key("fixture");
    let (mock, _) = MockTransport::fixed_sse(vec![json!({ "type": "message-start" })], false);
    let err = mock
        .generate(TextRequest::prompt(prov.model("command-a-03-2025"), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    assert!(err.is_retryable());
}

#[tokio::test]
async fn cohere_ignores_unknown_events_but_rejects_malformed_known_ones() {
    let prov = cohere::Cohere::from_env().api_key("fixture");
    let (mock, _) = MockTransport::fixed_sse(
        vec![
            json!({ "type": "message-start" }),
            json!({ "type": "debug", "detail": "new event type" }),
            json!({ "type": "content-delta", "index": 0, "delta": { "message": { "content": { "text": "OK" } } } }),
            json!({ "type": "content-end", "index": 0 }),
            json!({ "type": "message-end", "delta": { "finish_reason": "COMPLETE" } }),
        ],
        false,
    );
    let res = mock
        .generate(TextRequest::prompt(prov.model("command-a-03-2025"), "Hi"))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "OK");

    let (bad_mock, _) = MockTransport::fixed_sse(
        vec![
            json!({ "type": "message-start" }),
            json!({ "type": "content-delta", "delta": { "message": { "content": { "text": "OK" } } } }),
            json!({ "type": "message-end", "delta": { "finish_reason": "COMPLETE" } }),
        ],
        false,
    );
    let err = bad_mock
        .generate(TextRequest::prompt(prov.model("command-a-03-2025"), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

#[tokio::test]
async fn cohere_preserves_native_tool_plans_in_continued_history() {
    let prov = cohere::Cohere::from_env().api_key("fixture");
    let (mock, _) = MockTransport::fixed_sse(
        vec![
            json!({ "type": "message-start" }),
            json!({ "type": "tool-plan-delta", "delta": { "message": { "tool_plan": "Look up the weather." } } }),
            json!({ "type": "tool-call-start", "index": 0, "delta": { "message": { "tool_calls": { "id": "lookup-1", "function": { "name": "lookup", "arguments": "" } } } } }),
            json!({ "type": "tool-call-delta", "index": 0, "delta": { "message": { "tool_calls": { "function": { "arguments": "{\"city\":\"Paris\"}" } } } } }),
            json!({ "type": "tool-call-end", "index": 0 }),
            json!({ "type": "message-end", "delta": { "finish_reason": "TOOL_CALL" } }),
        ],
        false,
    );
    let res = mock
        .generate(TextRequest::prompt(prov.model("command-a-03-2025"), "Hi"))
        .await
        .unwrap();
    assert_eq!(
        res.message.tool_calls()[0].input,
        json!({ "city": "Paris" })
    );
    let replayed = compiler()
        .compile_request(&TextRequest::messages(
            prov.model("command-a-03-2025"),
            [
                Message::assistant(res.message),
                Message::tool(ToolResultPart::new(
                    "lookup-1",
                    "lookup",
                    ToolResultValue::json(json!({ "sunny": true })),
                )),
            ],
        ))
        .unwrap();
    assert_eq!(
        replayed.body["messages"][0]["tool_plan"],
        json!("Look up the weather.")
    );
}

#[test]
fn cohere_keeps_images_in_their_original_tool_results() {
    let model = cohere::Cohere::from_env()
        .api_key("fixture")
        .model("command-a-plus-05-2026");
    let file = |uri: &str, mime: &str| ToolResultContentPart::File {
        uri: Some(uri.into()),
        data: None,
        mime: mime.into(),
        filename: None,
    };
    let tool = |id: &str, value| {
        Message::tool(ToolResultPart::new(
            id,
            "read",
            ToolResultValue::Content { value },
        ))
    };
    let url = "https://example.com/second.jpg";
    let compiled = compiler()
        .compile_request(&TextRequest::messages(
            model.clone(),
            [
                tool(
                    "first",
                    vec![
                        ToolResultContentPart::Text {
                            text: "Before".into(),
                        },
                        file("data:image/png;base64,AQID", "image/png"),
                        ToolResultContentPart::Text {
                            text: "After".into(),
                        },
                    ],
                ),
                tool("second", vec![file(url, "image/jpeg")]),
            ],
        ))
        .unwrap();
    assert_eq!(
        compiled.body["messages"],
        json!([
            {"role": "tool", "tool_call_id": "first", "content": [
                {"type": "text", "text": "Before"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AQID"}},
                {"type": "text", "text": "After"}
            ]},
            {"role": "tool", "tool_call_id": "second", "content": [{"type": "image_url", "image_url": {"url": url}}]}
        ])
    );
    let error = compiler()
        .compile_request(&TextRequest::messages(
            model,
            [tool(
                "audio",
                vec![file("data:audio/wav;base64,Zm9v", "audio/wav")],
            )],
        ))
        .unwrap_err();
    assert!(matches!(
        error.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
}

#[test]
fn cohere_validates_media_and_thinking_budget() {
    let prov = cohere::Cohere::from_env().api_key("fixture");
    let bad_media = compiler()
        .compile_request(&TextRequest::messages(
            prov.model("command-a-03-2025"),
            [Message::user_parts([UserContentPart::Media(
                MediaPart::new(MediaAsset::from_base64("Zm9v", "audio/wav")),
            )])],
        ))
        .unwrap_err();
    assert!(matches!(
        bad_media.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    let bad_budget = compiler()
        .compile_request(
            &TextRequest::prompt(prov.model("command-a-reasoning-08-2025"), "Hi").native(
                cohere::CohereOptions::new().thinking(cohere::CohereThinking::enabled(Some(0))),
            ),
        )
        .unwrap_err();
    assert!(matches!(
        bad_budget.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    let fitted = compiler()
        .compile_request(
            &TextRequest::prompt(prov.model("command-a-reasoning-08-2025"), "Hi")
                .native(
                    cohere::CohereOptions::new()
                        .thinking(cohere::CohereThinking::enabled(Some(31_999))),
                )
                .max_tokens(4096),
        )
        .unwrap();
    assert_eq!(
        fitted.body["thinking"],
        json!({ "type": "enabled", "token_budget": 2048 })
    );
}

#[tokio::test]
async fn cohere_maps_http_errors_to_ai_error_reasons() {
    let prov = cohere::Cohere::from_env().api_key("fixture");
    let cases = [
        (
            401,
            None,
            "Incorrect API key provided: ***-123.",
            "auth",
            false,
        ),
        (
            404,
            None,
            "model 'no-such-model-xyz' not found",
            "invalid",
            false,
        ),
        (
            400,
            None,
            "invalid request: temperature must be between 0 and 2.0 inclusive.",
            "invalid",
            false,
        ),
        (
            400,
            Some("TOO_MANY_TOKENS"),
            "too many tokens: size limit exceeded by 168512 tokens. The limit for this model is 132000 tokens.",
            "overflow",
            false,
        ),
        (
            400,
            Some("TOO_MANY_TOKENS"),
            "too many tokens: max tokens must be less than or equal to 4096, the maximum output length for this model - received 1000000.",
            "invalid",
            false,
        ),
        (
            402,
            None,
            "Please add or update your payment method to continue",
            "quota",
            false,
        ),
        (
            429,
            None,
            "You are using a Trial key, which is limited to 40 API calls / minute.",
            "ratelimit",
            true,
        ),
        (500, None, "internal server error", "provider", true),
    ];
    for (status, err_type, msg, kind, retry) in cases {
        let mut payload = json!({ "id": "fixture", "message": msg });
        if let Some(et) = err_type {
            payload["error_type"] = json!(et);
        }
        let (mock, _) = MockTransport::fixed_raw(status, "application/json", payload.to_string());
        let err = mock
            .generate(TextRequest::prompt(prov.model("command-a-03-2025"), "Hi"))
            .await
            .unwrap_err();
        assert_eq!(err.is_retryable(), retry, "retry mismatch for {msg}");
        match kind {
            "auth" => assert!(matches!(err.reason(), AiErrorReason::Authentication)),
            "invalid" => assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. })),
            "overflow" => assert!(matches!(err.reason(), AiErrorReason::ContextOverflow)),
            "quota" => assert!(matches!(err.reason(), AiErrorReason::QuotaExceeded { .. })),
            "ratelimit" => assert!(matches!(err.reason(), AiErrorReason::RateLimit { .. })),
            "provider" => assert!(matches!(err.reason(), AiErrorReason::Provider { .. })),
            _ => unreachable!(),
        }
    }
}

// =============================================================================
// 3. DigitalOcean (digitalocean.test.ts)
// =============================================================================

#[test]
fn digitalocean_lowers_cache_policy_to_cache_control_markers() {
    let model = digitalocean::DigitalOcean::from_env()
        .api_key("test-key")
        .model("anthropic-claude-fable-5.1");
    assert_eq!(model.provider(), "digitalocean");
    assert_eq!(model.api().name(), "chat-completions");
    assert_eq!(model.base_url(), Some("https://inference.do-ai.run/v1"));

    let prepared = compiler()
        .compile_request(
            &TextRequest::prompt(model, "Hello")
                .system_parts([
                    SystemPart::new("Base agent")
                        .cache(CacheHint::ephemeral().ttl(std::time::Duration::from_secs(3600))),
                    SystemPart::new("Project instructions"),
                ])
                .tools([lookup_tool()])
                .cache(CachePolicy::Custom(CacheOptions {
                    tools: Some(true),
                    system: Some(true),
                    messages: Some(CacheMessagesPolicy::Tail(1)),
                    ttl: None,
                })),
        )
        .unwrap();
    assert_eq!(
        prepared.body["tools"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(
        prepared.body["messages"][0]["content"][0]["cache_control"],
        json!({ "type": "ephemeral", "ttl": "1h" })
    );
    assert_eq!(
        prepared.body["messages"][0]["content"][1]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(
        prepared.body["messages"][1]["content"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
}

#[tokio::test]
async fn digitalocean_parses_cache_usage_fields() {
    let model = digitalocean::DigitalOcean::from_env()
        .api_key("test-key")
        .model("anthropic-claude-fable-5.1");
    let (mock, _) = MockTransport::fixed_sse(
        vec![
            chat_frame(json!({ "content": "OK" }), None),
            json!({
                "id": "chatcmpl-1",
                "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
                "usage": {
                    "prompt_tokens": 4491,
                    "completion_tokens": 8,
                    "total_tokens": 4499,
                    "cache_read_input_tokens": 4483,
                    "cache_created_input_tokens": 0
                }
            }),
        ],
        true,
    );
    let res = mock
        .generate(TextRequest::prompt(model, "Say OK"))
        .await
        .unwrap();
    let u = res.usage.unwrap();
    assert_eq!(u.input_tokens, Some(4491));
    assert_eq!(u.output_tokens, Some(8));
    assert_eq!(u.non_cached_input_tokens, Some(8));
    assert_eq!(u.cache_read_input_tokens, Some(4483));
    assert_eq!(u.total_tokens, Some(4499));
}

// =============================================================================
// 4. Cloudflare AI Gateway & Workers AI (cloudflare.test.ts)
// =============================================================================

fn cf_gateway_cfg() -> cloudflare_ai_gateway::CloudflareAiGatewayConfig {
    cloudflare_ai_gateway::CloudflareAiGatewayConfig::account("test-account")
        .gateway_id("test-gateway")
        .gateway_api_key("test-token")
}

#[test]
fn cloudflare_gateway_selects_native_protocols_by_model_id() {
    let client = compiler();
    let r = client
        .compile_request(&TextRequest::prompt(
            cloudflare_ai_gateway::CloudflareAiGateway::from_config(cf_gateway_cfg())
                .model("openai/gpt-5.4"),
            "Say hello.",
        ))
        .unwrap();
    assert_eq!(r.api, "responses");
    assert_eq!(r.protocol, "openai-responses");
    assert_eq!(
        r.http_request.url,
        "https://gateway.ai.cloudflare.com/v1/test-account/test-gateway/openai/responses"
    );
    assert_eq!(r.body["model"], json!("gpt-5.4"));

    let m = client
        .compile_request(&TextRequest::prompt(
            cloudflare_ai_gateway::CloudflareAiGateway::from_config(cf_gateway_cfg())
                .model("anthropic/claude-haiku-4.5"),
            "Say hello.",
        ))
        .unwrap();
    assert_eq!(m.api, "messages");
    assert_eq!(
        m.http_request.url,
        "https://gateway.ai.cloudflare.com/v1/test-account/test-gateway/anthropic/v1/messages"
    );
    assert_eq!(m.body["model"], json!("claude-haiku-4-5"));

    let c = client
        .compile_request(&TextRequest::prompt(
            cloudflare_ai_gateway::CloudflareAiGateway::from_config(cf_gateway_cfg())
                .model("xai/grok-4.6"),
            "Say hello.",
        ))
        .unwrap();
    assert_eq!(c.api, "chat-completions");
    assert_eq!(
        c.http_request.url,
        "https://api.cloudflare.com/client/v4/accounts/test-account/ai/v1/chat/completions"
    );
    assert_eq!(c.body["model"], json!("xai/grok-4.6"));

    let w = client
        .compile_request(&TextRequest::prompt(
            cloudflare_ai_gateway::CloudflareAiGateway::from_config(cf_gateway_cfg())
                .model("workers-ai/@cf/meta/llama-3.3-70b-instruct"),
            "Say hello.",
        ))
        .unwrap();
    assert_eq!(w.body["model"], json!("@cf/meta/llama-3.3-70b-instruct"));
}

#[test]
fn cloudflare_gateway_sends_rest_headers_and_native_passthrough_auth() {
    let client = compiler();
    let full_cfg = cf_gateway_cfg()
        .cache_key("cache-key")
        .cache_ttl(300)
        .collect_log(false)
        .metadata(json!({ "invoked_by": "test" }))
        .skip_cache(true);
    let compiled = client
        .compile_request(&TextRequest::prompt(
            cloudflare_ai_gateway::CloudflareAiGateway::from_config(full_cfg).model("xai/grok-4.6"),
            "Say hello.",
        ))
        .unwrap();
    let h = &compiled.http_request.headers;
    assert_eq!(
        h.get("authorization").map(String::as_str),
        Some("Bearer test-token")
    );
    assert_eq!(
        h.get("cf-aig-gateway-id").map(String::as_str),
        Some("test-gateway")
    );
    assert_eq!(
        h.get("cf-aig-cache-key").map(String::as_str),
        Some("cache-key")
    );
    assert_eq!(h.get("cf-aig-cache-ttl").map(String::as_str), Some("300"));
    assert_eq!(
        h.get("cf-aig-collect-log").map(String::as_str),
        Some("false")
    );
    assert_eq!(
        h.get("cf-aig-metadata").map(String::as_str),
        Some("{\"invoked_by\":\"test\"}")
    );
    assert_eq!(h.get("cf-aig-skip-cache").map(String::as_str), Some("true"));

    let native_cfg = cloudflare_ai_gateway::CloudflareAiGatewayConfig::account("test-account")
        .gateway_api_key("test-token")
        .cache_ttl(300);
    for (id, expected_url) in [
        (
            "anthropic/claude-sonnet-4.6",
            "https://gateway.ai.cloudflare.com/v1/test-account/default/anthropic/v1/messages",
        ),
        (
            "openai/gpt-5-nano",
            "https://gateway.ai.cloudflare.com/v1/test-account/default/openai/responses",
        ),
    ] {
        let comp = client
            .compile_request(&TextRequest::prompt(
                cloudflare_ai_gateway::CloudflareAiGateway::from_config(native_cfg.clone())
                    .model(id),
                "Hi",
            ))
            .unwrap();
        assert_eq!(comp.http_request.url, expected_url);
        assert_eq!(
            comp.http_request
                .headers
                .get("cf-aig-authorization")
                .map(String::as_str),
            Some("Bearer test-token")
        );
        assert!(!comp.http_request.headers.contains_key("authorization"));
        assert!(!comp.http_request.headers.contains_key("cf-aig-gateway-id"));
    }

    let gw_prov = cloudflare_ai_gateway::CloudflareAiGateway::from_config(
        cloudflare_ai_gateway::CloudflareAiGatewayConfig::account("test-account")
            .gateway_api_key("k1"),
    );
    for (id, api_name) in [("gpt-5", "responses"), ("claude-sonnet-4-6", "messages")] {
        let model = gw_prov
            .model_with(id, ModelDefinition::api(api_name))
            .unwrap();
        let comp = client
            .compile_request(&TextRequest::prompt(model, "Hi").api_key("k2"))
            .unwrap();
        assert_eq!(
            comp.http_request
                .headers
                .get("cf-aig-authorization")
                .map(String::as_str),
            Some("Bearer k2")
        );
        assert!(!comp.http_request.headers.contains_key("authorization"));
    }
}

#[tokio::test]
async fn cloudflare_gateway_preserves_reasoning_details_and_base_url_override() {
    let model = cloudflare_ai_gateway::CloudflareAiGateway::from_config(cf_gateway_cfg())
        .model("xai/grok-4.6");
    let (mock, _) = MockTransport::fixed_sse(
        vec![
            chat_frame(
                json!({
                    "reasoning": "Think",
                    "reasoning_details": [{ "type": "reasoning.text", "text": "Think", "format": "anthropic-claude-v1", "index": 0 }]
                }),
                None,
            ),
            chat_frame(
                json!({
                    "reasoning": "ing",
                    "reasoning_details": [{ "type": "reasoning.text", "text": "ing", "format": "anthropic-claude-v1", "index": 0 }]
                }),
                None,
            ),
            chat_frame(
                json!({
                    "reasoning_details": [{ "type": "reasoning.text", "signature": "signed", "format": "anthropic-claude-v1", "index": 0 }]
                }),
                None,
            ),
            chat_frame(json!({ "content": "Hello" }), None),
            chat_frame(json!({}), Some("stop")),
        ],
        true,
    );
    let res = mock
        .generate(TextRequest::prompt(model.clone(), "Say hello."))
        .await
        .unwrap();
    assert_eq!(res.message.reasoning(), "Thinking");
    let replay = compiler()
        .compile_request(&TextRequest::messages(
            model,
            [Message::assistant(res.message)],
        ))
        .unwrap();
    assert_eq!(
        replay.body["messages"][0]["reasoning_details"],
        json!([{
            "type": "reasoning.text",
            "text": "Thinking",
            "signature": "signed",
            "format": "anthropic-claude-v1",
            "index": 0
        }])
    );

    let proxy = cloudflare_ai_gateway::CloudflareAiGateway::from_config(
        cloudflare_ai_gateway::CloudflareAiGatewayConfig::base_url("https://gateway.proxy.test/v1")
            .gateway_api_key("test-token"),
    )
    .model("anthropic/claude-sonnet-4.6");
    let comp = compiler()
        .compile_request(&TextRequest::prompt(proxy, "Hi"))
        .unwrap();
    assert_eq!(
        comp.http_request.url,
        "https://gateway.proxy.test/v1/messages"
    );
    assert_eq!(comp.body["model"], json!("anthropic/claude-sonnet-4.6"));
}

#[test]
fn cloudflare_gateway_post_build_base_url_clears_native_passthrough() {
    let client = compiler();
    let gw = cloudflare_ai_gateway::CloudflareAiGateway::from_config(cf_gateway_cfg())
        .header("x-custom", "1")
        .base_url("https://gateway.proxy.test/v1");

    for (model_id, expected_url) in [
        ("openai/gpt-5.4", "https://gateway.proxy.test/v1/responses"),
        (
            "anthropic/claude-sonnet-4.6",
            "https://gateway.proxy.test/v1/messages",
        ),
    ] {
        let comp = client
            .compile_request(&TextRequest::prompt(gw.model(model_id), "Hi"))
            .unwrap();
        assert_eq!(comp.http_request.url, expected_url);
        assert_eq!(comp.body["model"], json!(model_id));
        assert_eq!(
            comp.http_request
                .headers
                .get("authorization")
                .map(String::as_str),
            Some("Bearer test-token")
        );
        assert!(
            !comp
                .http_request
                .headers
                .contains_key("cf-aig-authorization")
        );
        assert_eq!(
            comp.http_request
                .headers
                .get("cf-aig-gateway-id")
                .map(String::as_str),
            Some("test-gateway")
        );
        assert_eq!(
            comp.http_request
                .headers
                .get("x-custom")
                .map(String::as_str),
            Some("1")
        );
    }

    let no_auth = cloudflare_ai_gateway::CloudflareAiGateway::from_config(cf_gateway_cfg())
        .no_auth()
        .base_url("https://gateway.proxy.test/v1");
    let comp = client
        .compile_request(&TextRequest::prompt(no_auth.model("openai/gpt-5.4"), "Hi"))
        .unwrap();
    assert!(!comp.http_request.headers.contains_key("authorization"));
    assert!(
        !comp
            .http_request
            .headers
            .contains_key("cf-aig-authorization")
    );

    let later_key = cloudflare_ai_gateway::CloudflareAiGateway::account("test-account")
        .gateway_id("test-gateway")
        .build()
        .base_url("https://gateway.proxy.test/v1")
        .api_key("later-token");
    let comp = client
        .compile_request(&TextRequest::prompt(
            later_key.model("openai/gpt-5.4"),
            "Hi",
        ))
        .unwrap();
    assert_eq!(
        comp.http_request
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer later-token")
    );
    assert!(
        !comp
            .http_request
            .headers
            .contains_key("cf-aig-authorization")
    );
}

#[tokio::test]
async fn handle_no_auth_suppresses_per_api_auth_and_preserves_header_format() {
    use opencode_ai::AuthSource;
    use opencode_ai::providers::{amazon_bedrock, azure, google_vertex, opencode};

    let client = compiler();

    // Default-constructed providers with per-API auth keep sending credentials.
    let az = azure::Azure::resource("my-res")
        .api_key("az-key")
        .header("authorization", "Bearer identity-token")
        .build()
        .unwrap();
    let az_default = client
        .compile_request(&TextRequest::prompt(az.responses("gpt-5.4"), "Hi"))
        .unwrap();
    assert_eq!(
        az_default
            .http_request
            .headers
            .get("api-key")
            .map(String::as_str),
        Some("az-key")
    );
    assert!(
        !az_default
            .http_request
            .headers
            .contains_key("authorization")
    );

    // `.no_auth()` sends no Azure key (keeping caller's authorization), while per-request
    // `TextRequest::api_key` and a later handle `.api_key` still use `api-key` / `x-api-key`.
    let az_none = az.clone().no_auth().responses("gpt-5.4");
    let az_none_req = client
        .compile_request(&TextRequest::prompt(az_none.clone(), "Hi"))
        .unwrap();
    assert!(!az_none_req.http_request.headers.contains_key("api-key"));
    assert_eq!(
        az_none_req
            .http_request
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer identity-token")
    );
    let az_override_req = client
        .compile_request(&TextRequest::prompt(az_none, "Hi").api_key("req-key"))
        .unwrap();
    assert_eq!(
        az_override_req
            .http_request
            .headers
            .get("api-key")
            .map(String::as_str),
        Some("req-key")
    );
    assert!(
        !az_override_req
            .http_request
            .headers
            .contains_key("authorization")
    );
    let az_rekeyed = client
        .compile_request(&TextRequest::prompt(
            az.clone().no_auth().api_key("new-key").responses("gpt-5.4"),
            "Hi",
        ))
        .unwrap();
    assert_eq!(
        az_rekeyed
            .http_request
            .headers
            .get("api-key")
            .map(String::as_str),
        Some("new-key")
    );
    let az_msg_none = az.auth(AuthSource::None).messages("claude-sonnet-4-6");
    let az_msg_req = client
        .compile_request(&TextRequest::prompt(az_msg_none.clone(), "Hi"))
        .unwrap();
    assert!(!az_msg_req.http_request.headers.contains_key("x-api-key"));
    let az_msg_override = client
        .compile_request(&TextRequest::prompt(az_msg_none, "Hi").api_key("msg-key"))
        .unwrap();
    assert_eq!(
        az_msg_override
            .http_request
            .headers
            .get("x-api-key")
            .map(String::as_str),
        Some("msg-key")
    );

    // Bedrock suppresses both static bearer and SigV4 when no override key is supplied,
    // and rejects an empty override key instead of falling back to the old credential.
    let br = amazon_bedrock::AmazonBedrock::builder()
        .region("us-east-1")
        .api_key("br-key")
        .build()
        .unwrap();
    let br_default = client
        .compile_request(&TextRequest::prompt(
            br.model("anthropic.claude-sonnet-4-6"),
            "Hi",
        ))
        .unwrap();
    assert_eq!(
        br_default
            .http_request
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer br-key")
    );
    let br_none = br.no_auth().model("anthropic.claude-sonnet-4-6");
    let br_none_req = client
        .compile_request(&TextRequest::prompt(br_none.clone(), "Hi"))
        .unwrap();
    assert!(
        !br_none_req
            .http_request
            .headers
            .contains_key("authorization")
    );
    assert!(!br_none_req.http_request.headers.contains_key("x-amz-date"));
    assert!(
        client
            .compile_request(&TextRequest::prompt(br_none, "Hi").api_key("   "))
            .is_err()
    );

    // Google Vertex suppresses static access tokens and ADC resolution when no override key
    // is given, while preserving `x-goog-api-key` for per-request Express Mode overrides.
    let gv_static = google_vertex::GoogleVertex::builder()
        .project("proj")
        .location("global")
        .access_token("tok")
        .build();
    let gv_static_default = gv_static.model("gemini-2.5-flash").unwrap();
    assert_eq!(
        gv_static_default
            .auth()
            .resolve_async("google-vertex", None)
            .await
            .unwrap(),
        vec![("authorization".to_owned(), "Bearer tok".to_owned())]
    );
    let gv_static_none = gv_static.no_auth().model("gemini-2.5-flash").unwrap();
    assert!(
        gv_static_none
            .auth()
            .resolve_async("google-vertex", None)
            .await
            .unwrap()
            .is_empty()
    );
    let gv_adc_none = google_vertex::GoogleVertex::builder()
        .project("proj")
        .location("global")
        .build()
        .auth(AuthSource::None)
        .model("gemini-2.5-flash")
        .unwrap();
    assert!(
        gv_adc_none
            .auth()
            .resolve_async("google-vertex", None)
            .await
            .unwrap()
            .is_empty()
    );
    let gv_override = client
        .compile_request(&TextRequest::prompt(gv_adc_none, "Hi").api_key("goog-key"))
        .unwrap();
    assert_eq!(
        gv_override
            .http_request
            .headers
            .get("x-goog-api-key")
            .map(String::as_str),
        Some("goog-key")
    );

    // OpenCode: `.no_auth()` suppresses `x-api-key` on `messages` (and yields `AuthSource::None`
    // on standard-bearer `chat`), while preserving `x-api-key` for `TextRequest::api_key` and a
    // subsequent `.api_key("k")`.
    let oc = opencode::OpenCode::from_env().api_key("oc-key").no_auth();
    assert!(matches!(
        oc.chat("deepseek-v4.1-flash").auth(),
        AuthSource::None
    ));
    let oc_none = oc.messages("claude-sonnet-4-6");
    let oc_req = client
        .compile_request(&TextRequest::prompt(oc_none.clone(), "Hi"))
        .unwrap();
    assert!(!oc_req.http_request.headers.contains_key("x-api-key"));
    assert!(!oc_req.http_request.headers.contains_key("authorization"));
    let oc_override = client
        .compile_request(&TextRequest::prompt(oc_none, "Hi").api_key("req-oc"))
        .unwrap();
    assert_eq!(
        oc_override
            .http_request
            .headers
            .get("x-api-key")
            .map(String::as_str),
        Some("req-oc")
    );
    assert!(
        !oc_override
            .http_request
            .headers
            .contains_key("authorization")
    );
    let oc_rekeyed = client
        .compile_request(&TextRequest::prompt(
            opencode::OpenCode::from_env()
                .no_auth()
                .api_key("k")
                .messages("claude-sonnet-4-6"),
            "Hi",
        ))
        .unwrap();
    assert_eq!(
        oc_rekeyed
            .http_request
            .headers
            .get("x-api-key")
            .map(String::as_str),
        Some("k")
    );
    assert!(
        !oc_rekeyed
            .http_request
            .headers
            .contains_key("authorization")
    );

    // Cloudflare AI Gateway native passthrough keeps `cf-aig-authorization` for per-request keys.
    let cf_none = cloudflare_ai_gateway::CloudflareAiGateway::from_config(cf_gateway_cfg())
        .no_auth()
        .responses("gpt-5.4");
    let cf_none_req = client
        .compile_request(&TextRequest::prompt(cf_none.clone(), "Hi"))
        .unwrap();
    assert!(
        !cf_none_req
            .http_request
            .headers
            .contains_key("cf-aig-authorization")
    );
    assert!(
        !cf_none_req
            .http_request
            .headers
            .contains_key("authorization")
    );
    let cf_override = client
        .compile_request(&TextRequest::prompt(cf_none, "Hi").api_key("cf-req"))
        .unwrap();
    assert_eq!(
        cf_override
            .http_request
            .headers
            .get("cf-aig-authorization")
            .map(String::as_str),
        Some("Bearer cf-req")
    );
}

#[test]
fn cloudflare_workers_ai_replays_empty_content_and_ignores_gateway_id() {
    let client = compiler();
    let workers = cloudflare_workers_ai::CloudflareWorkersAi::from_config(
        cloudflare_workers_ai::CloudflareWorkersAiConfig::account("test-account")
            .gateway_id("ignored-gateway"),
    )
    .api_key("test-token");
    let gw_prov = cloudflare_ai_gateway::CloudflareAiGateway::from_config(cf_gateway_cfg());
    let tool_hist = [
        Message::user("Weather?"),
        Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
            ToolCallPart::new("call_1", "weather", json!({})),
        )])),
        Message::tool(ToolResultPart::new(
            "call_1",
            "weather",
            ToolResultValue::text("sunny"),
        )),
    ];
    let w_comp = client
        .compile_request(&TextRequest::messages(
            workers.model("@cf/qwen/qwen3.8-27b"),
            tool_hist.clone(),
        ))
        .unwrap();
    assert_eq!(w_comp.body["messages"][1]["content"], json!(""));
    assert!(
        !w_comp
            .http_request
            .headers
            .contains_key("cf-aig-gateway-id")
    );

    let gw_w = client
        .compile_request(&TextRequest::messages(
            gw_prov.model("workers-ai/@cf/openai/gpt-oss-120b"),
            tool_hist.clone(),
        ))
        .unwrap();
    assert_eq!(gw_w.body["messages"][1]["content"], json!(""));

    let gw_xai = client
        .compile_request(&TextRequest::messages(
            gw_prov.model("xai/grok-4.6"),
            tool_hist,
        ))
        .unwrap();
    assert_eq!(gw_xai.body["messages"][1]["content"], Value::Null);
}

// =============================================================================
// 5. OpenRouter (openrouter.test.ts)
// =============================================================================

#[test]
fn openrouter_places_cache_breakpoints_by_upstream_family() {
    let client = compiler();
    let prov = openrouter::OpenRouter::from_env().api_key("fixture");

    for id in [
        "anthropic/claude-sonnet-4.6",
        "~anthropic/claude-sonnet-latest",
    ] {
        let comp = client
            .compile_request(
                &TextRequest::prompt(prov.model(id), "Hello")
                    .system_parts([
                        SystemPart::new("Sys 1"),
                        SystemPart::new("Sys middle"),
                        SystemPart::new("Sys last"),
                    ])
                    .tools([lookup_tool()]),
            )
            .unwrap();
        assert_eq!(
            comp.body["tools"][0]["cache_control"],
            json!({ "type": "ephemeral" })
        );
        assert_eq!(
            comp.body["messages"][0]["content"][0]["cache_control"],
            json!({ "type": "ephemeral" })
        );
        assert!(
            comp.body["messages"][0]["content"][1]
                .get("cache_control")
                .is_none()
        );
        assert_eq!(
            comp.body["messages"][0]["content"][2]["cache_control"],
            json!({ "type": "ephemeral" })
        );
        assert_eq!(
            comp.body["messages"][1]["content"][0]["cache_control"],
            json!({ "type": "ephemeral" })
        );
        assert_eq!(comp.body["usage"], json!({ "include": true }));
    }

    let qwen = client
        .compile_request(
            &TextRequest::messages(
                prov.model("qwen/qwen3.8-max"),
                [
                    Message::user("Weather?"),
                    Message::assistant(AssistantMessage::new(vec![
                        AssistantContentPart::ToolCall(ToolCallPart::new(
                            "c1",
                            "lookup",
                            json!({}),
                        )),
                    ])),
                    Message::tool(ToolResultPart::new(
                        "c1",
                        "lookup",
                        ToolResultValue::text("sunny"),
                    )),
                ],
            )
            .system("Sys")
            .tools([lookup_tool()]),
        )
        .unwrap();
    assert!(qwen.body["tools"][0].get("cache_control").is_none());
    assert_eq!(
        qwen.body["messages"][0]["content"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(
        qwen.body["messages"][3]["content"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );

    let openai_via_or = client
        .compile_request(&TextRequest::prompt(prov.model("openai/gpt-5.4"), "Hello").system("Sys"))
        .unwrap();
    assert!(
        !serde_json::to_string(&openai_via_or.body)
            .unwrap()
            .contains("cache_control")
    );
}

#[test]
fn openrouter_fits_reasoning_budget_filters_invalid_options_and_omits_scalar_reasoning() {
    let client = compiler();
    let prov = openrouter::OpenRouter::from_env().api_key("fixture");

    let om = client
        .compile_request(&TextRequest::messages(
            prov.model("anthropic/claude-sonnet-4.6"),
            [
                Message::user("Hi"),
                Message::assistant(AssistantMessage::new(vec![
                    AssistantContentPart::Reasoning(ReasoningPart::new("Silent thought")),
                ])),
                Message::user("Continue"),
            ],
        ))
        .unwrap();
    assert_eq!(om.body["messages"].as_array().unwrap().len(), 2);

    let fitted = client
        .compile_request(
            &TextRequest::prompt(prov.model("anthropic/claude-sonnet-4.6"), "Hi")
                .max_tokens(4000)
                .native(
                    openrouter::OpenRouterOptions::new()
                        .usage(json!(false))
                        .reasoning(json!({ "max_tokens": 3500 })),
                )
                .affinity("real-affinity")
                .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(fitted.body["usage"], json!({ "include": false }));
    assert_eq!(fitted.body["reasoning"], json!({ "max_tokens": 2000 }));
    assert!(!fitted.body.contains_key("prompt_cache_key"));
    assert!(!fitted.body.contains_key("promptCacheKey"));

    let or_resp = client
        .compile_request(
            &TextRequest::prompt(
                prov.model_with("openai/gpt-5.4", ModelDefinition::api("responses"))
                    .unwrap(),
                "Hi",
            )
            .native(
                openrouter::OpenRouterOptions::new()
                    .provider(json!({ "order": ["openai"], "zdr": true }))
                    .models(["openai/gpt-5.4", "openai/gpt-5.4-mini"])
                    .user("u-1")
                    .debug(json!("not-an-object")),
            )
            .http(HttpOptions::default().body(json!({ "future_custom_key": { "ok": true } }))),
        )
        .unwrap();
    assert_eq!(
        or_resp.body["provider"],
        json!({ "order": ["openai"], "zdr": true })
    );
    assert_eq!(
        or_resp.body["models"],
        json!(["openai/gpt-5.4", "openai/gpt-5.4-mini"])
    );
    assert_eq!(or_resp.body["user"], json!("u-1"));
    assert!(!or_resp.body.contains_key("debug"));
    assert_eq!(or_resp.body["future_custom_key"], json!({ "ok": true }));

    let no_details = client
        .compile_request(&TextRequest::messages(
            prov.model("anthropic/claude-sonnet-4.6"),
            [Message::assistant(AssistantMessage::new(vec![
                AssistantContentPart::Reasoning(ReasoningPart::new("Plain")),
                AssistantContentPart::Text(TextPart::new("Answer")),
            ]))],
        ))
        .unwrap();
    assert!(no_details.body["messages"][0].get("reasoning").is_none());
    assert!(
        no_details.body["messages"][0]
            .get("reasoning_content")
            .is_none()
    );
}

#[tokio::test]
async fn openrouter_replays_tool_call_details_with_a_scalar_reasoning_field() {
    let model = openrouter::OpenRouter::from_env()
        .api_key("fixture")
        .model_with(
            "deepseek/deepseek-v4-pro",
            ModelDefinition::default().compatibility(opencode_ai::Compatibility {
                reasoning_field: Some("reasoning_content".into()),
                ..Default::default()
            }),
        )
        .unwrap();
    let details = json!([
        { "type": "reasoning.text", "text": "Think", "index": 0 },
        { "type": "reasoning.encrypted", "data": "opaque", "index": 1 }
    ]);
    let call = json!({ "id": "call_1", "type": "function", "function": { "name": "lookup", "arguments": "{}" } });
    let (client, _) = MockTransport::fixed_sse(
        vec![
            chat_frame(
                json!({ "reasoning": "Think", "reasoning_details": details, "reasoning_opaque": "other" }),
                None,
            ),
            chat_frame(json!({ "tool_calls": [call] }), Some("tool_calls")),
        ],
        true,
    );
    let response = client
        .generate(TextRequest::prompt(model.clone(), "Look it up").tool(lookup_tool()))
        .await
        .unwrap();
    let replay = client
        .compile_request(&TextRequest::messages(
            model,
            [
                Message::assistant(AssistantMessage::new(vec![
                    AssistantContentPart::Reasoning(ReasoningPart::new("Plain")),
                    AssistantContentPart::Text(TextPart::new("Answer")),
                ])),
                Message::user("Look it up"),
                Message::assistant(response.message),
                Message::tool(ToolResultPart::new(
                    "call_1",
                    "lookup",
                    ToolResultValue::text("Done"),
                )),
            ],
        ))
        .unwrap();
    assert_eq!(
        replay.body["messages"][0],
        json!({ "role": "assistant", "content": "Answer" })
    );
    assert_eq!(
        replay.body["messages"][2],
        json!({
            "role": "assistant", "content": null, "tool_calls": [call],
            "reasoning": "Think", "reasoning_details": details
        })
    );
}

#[tokio::test]
async fn openrouter_preserves_native_finish_reason_and_classifies_stream_error() {
    let prov = openrouter::OpenRouter::from_env().api_key("fixture");
    let (mock, _) = MockTransport::fixed_sse(
        vec![json!({
            "choices": [{
                "delta": { "content": "Hi" },
                "finish_reason": "stop",
                "native_finish_reason": "end_turn"
            }]
        })],
        true,
    );
    let res = mock
        .generate(TextRequest::prompt(
            prov.model("anthropic/claude-sonnet-4.6"),
            "Hi",
        ))
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert_eq!(res.finish.raw.as_deref(), Some("end_turn"));

    let (err_mock, _) = MockTransport::fixed_sse(
        vec![json!({ "error": { "code": 429, "message": "Rate limit exceeded" } })],
        false,
    );
    let err = err_mock
        .generate(TextRequest::prompt(
            prov.model("anthropic/claude-sonnet-4.6"),
            "Hi",
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::RateLimit { .. }));
}

// =============================================================================
// 6. Vercel AI Gateway (vercel-ai-gateway.test.ts)
// =============================================================================

#[test]
fn vercel_gateway_messages_omits_anthropic_beta_header() {
    let client = compiler();
    let gw = vercel_ai_gateway::VercelAiGateway::from_env().api_key("fixture");
    for id in ["anthropic/claude-sonnet-5.5", "google/gemini-3.8-flash"] {
        let comp = client
            .compile_request(&TextRequest::prompt(gw.messages(id), "Hello"))
            .unwrap();
        assert_eq!(
            comp.http_request
                .headers
                .get("anthropic-version")
                .map(String::as_str),
            Some("2023-06-01")
        );
        assert!(
            !comp.http_request.headers.contains_key("anthropic-beta"),
            "unexpected anthropic-beta header for {id}: {:?}",
            comp.http_request.headers.get("anthropic-beta")
        );
    }
}

#[test]
fn vercel_gateway_selects_api_by_family_and_applies_cache_markers() {
    let client = compiler();
    let gw = vercel_ai_gateway::VercelAiGateway::from_env().api_key("fixture");

    for (id, expected_api) in [
        ("openai/gpt-6.1", "responses"),
        ("meta/muse-spark-1.3", "chat-completions"),
        ("spacexai/grok-4.7", "responses"),
        ("meta/llama-4", "messages"),
        ("openai/gpt-oss-120b", "responses"),
        ("anthropic/claude-sonnet-5.5", "messages"),
        ("google/gemini-3.8-flash", "messages"),
        ("moonshotai/kimi-k3", "messages"),
        ("deepseek/deepseek-v4.1-flash", "messages"),
    ] {
        let m = gw.model(id);
        assert_eq!(m.id(), id);
        assert_eq!(m.provider(), "vercel-ai-gateway");
        assert_eq!(m.api().name(), expected_api);
        let comp = client
            .compile_request(&TextRequest::prompt(m, "Hello"))
            .unwrap();
        assert_eq!(comp.body["model"], json!(id));
        assert!(!comp.body.contains_key("providerOptions"));
    }

    let claude = client
        .compile_request(
            &TextRequest::prompt(
                gw.model_with(
                    "anthropic/claude-sonnet-5.5",
                    ModelDefinition::api("messages"),
                )
                .unwrap(),
                "Hello",
            )
            .system("System prompt")
            .tools([lookup_tool()]),
        )
        .unwrap();
    assert_eq!(
        claude.body["tools"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(
        claude.body["system"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );

    let qwen = client
        .compile_request(
            &TextRequest::prompt(
                gw.model_with("alibaba/qwen3.8-max", ModelDefinition::api("messages"))
                    .unwrap(),
                "Hello",
            )
            .system("System prompt")
            .tools([lookup_tool()]),
        )
        .unwrap();
    assert!(qwen.body["tools"][0].get("cache_control").is_none());
    assert_eq!(
        qwen.body["system"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );

    let gemini = client
        .compile_request(
            &TextRequest::prompt(
                gw.model_with("google/gemini-3.8-flash", ModelDefinition::api("messages"))
                    .unwrap(),
                "Hello",
            )
            .system("System prompt")
            .tools([lookup_tool()]),
        )
        .unwrap();
    assert!(
        !serde_json::to_string(&gemini.body)
            .unwrap()
            .contains("cache_control")
    );
}

#[test]
fn vercel_gateway_lowers_options_effort_and_preserves_explicit_affinity_header() {
    let client = compiler();
    let gw = vercel_ai_gateway::VercelAiGateway::from_env().api_key("fixture");

    let opts_comp = client
        .compile_request(
            &TextRequest::prompt(
                gw.model_with("anthropic/claude-sonnet-5.5", ModelDefinition::api("messages"))
                    .unwrap(),
                "Hello",
            )
            .system_parts([
                SystemPart::new("Stable").cache(CacheHint::ephemeral()),
                SystemPart::new("Project"),
            ])
            .cache(CachePolicy::None)
            .native(
                vercel_ai_gateway::VercelAiGatewayOptions::new()
                    .gateway(json!({ "only": ["anthropic", "bedrock"], "order": ["bedrock"], "zeroDataRetention": true }))
                    .upstream(json!({
                        "anthropic": { "thinking": { "type": "adaptive" } },
                        "bedrock": { "reasoningConfig": { "type": "adaptive" } }
                    })),
            ),
        )
        .unwrap();
    assert_eq!(
        opts_comp.body["providerOptions"],
        json!({
            "gateway": { "only": ["anthropic", "bedrock"], "order": ["bedrock"], "zeroDataRetention": true },
            "anthropic": { "thinking": { "type": "adaptive" } },
            "bedrock": { "reasoningConfig": { "type": "adaptive" } }
        })
    );

    let m_eff = client
        .compile_request(&TextRequest::prompt(
            gw.model_with(
                "anthropic/claude-sonnet-5.5",
                ModelDefinition::api("messages").native(
                    vercel_ai_gateway::VercelAiGatewayOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::High),
                ),
            )
            .unwrap(),
            "Hello",
        ))
        .unwrap();
    assert_eq!(m_eff.body["output_config"], json!({ "effort": "high" }));
    assert_eq!(m_eff.body["thinking"]["type"], json!("adaptive"));

    let r_eff = client
        .compile_request(
            &TextRequest::prompt(
                gw.model_with(
                    "openai/gpt-6-luna",
                    ModelDefinition::api("responses").native(
                        vercel_ai_gateway::VercelAiGatewayOptions::new()
                            .reasoning_effort(opencode_ai::ReasoningEffort::High),
                    ),
                )
                .unwrap(),
                "Hello",
            )
            .affinity("opaque-session")
            .native(
                vercel_ai_gateway::VercelAiGatewayOptions::new()
                    .cache_ttl("1h")
                    .cache_anchor_items(1),
            ),
        )
        .unwrap();
    assert_eq!(r_eff.body["reasoning"], json!({ "effort": "high" }));
    assert_eq!(r_eff.body["prompt_cache_key"], json!("opaque-session"));
    assert_eq!(r_eff.body["cache_ttl"], json!("1h"));
    assert_eq!(r_eff.body["cache_anchor_items"], json!(1));
    assert!(!r_eff.body.contains_key("providerOptions"));
    assert_eq!(
        r_eff
            .http_request
            .headers
            .get("x-session-affinity")
            .map(String::as_str),
        Some("opaque-session")
    );

    // Explicit provider header takes precedence over computed per-request affinity header (TS parity).
    let gw_override = vercel_ai_gateway::VercelAiGateway::from_env()
        .api_key("fixture")
        .header("x-session-affinity", "explicit-affinity");
    let overridden = client
        .compile_request(
            &TextRequest::prompt(
                gw_override
                    .model_with("openai/gpt-6-luna", ModelDefinition::api("responses"))
                    .unwrap(),
                "Hello",
            )
            .affinity("request-affinity"),
        )
        .unwrap();
    assert_eq!(
        overridden
            .http_request
            .headers
            .get("x-session-affinity")
            .map(String::as_str),
        Some("explicit-affinity")
    );

    let c_eff = client
        .compile_request(&TextRequest::prompt(
            gw.model_with(
                "google/gemini-3.8-flash",
                ModelDefinition::api("chat-completions").native(
                    vercel_ai_gateway::VercelAiGatewayOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::High),
                ),
            )
            .unwrap(),
            "Hello",
        ))
        .unwrap();
    assert_eq!(c_eff.body["reasoning_effort"], json!("high"));
}

#[tokio::test]
async fn vercel_gateway_preserves_signatures_gateway_metadata_and_auth_errors() {
    let gw = vercel_ai_gateway::VercelAiGateway::from_env().api_key("fixture");
    let model = gw
        .model_with(
            "anthropic/claude-sonnet-5.5",
            ModelDefinition::api("messages"),
        )
        .unwrap();
    let (mock, _) = MockTransport::fixed_sse(
        vec![
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 10, "cache_read_input_tokens": 20 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "Plan", "signature": "signed-state" } }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "tool_use", "id": "tool_1", "name": "lookup", "input": {} } }),
            json!({ "type": "content_block_stop", "index": 1 }),
            json!({
                "type": "message_delta",
                "delta": { "stop_reason": "tool_use" },
                "usage": { "output_tokens": 5 },
                "provider_metadata": { "gateway": { "cost": "0.001", "routing": { "finalProvider": "bedrock" } } }
            }),
            json!({ "type": "message_stop" }),
        ],
        false,
    );
    let mut stream = mock
        .stream(TextRequest::prompt(model.clone(), "Hello"))
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.unwrap());
    }
    let finish_gw = events.iter().find_map(|e| match e {
        StreamEvent::Finish(f) => f.native.as_ref().and_then(|m| m.get("gateway")),
        _ => None,
    });
    assert_eq!(finish_gw.and_then(|g| g.get("cost")), Some(&json!("0.001")));
    let res = opencode_ai::EventStream::new(Box::pin(futures_util::stream::iter(
        events.into_iter().map(Ok),
    )))
    .collect_response()
    .await
    .unwrap();
    assert_eq!(
        res.usage.as_ref().unwrap().cache_read_input_tokens,
        Some(20)
    );

    let replay = compiler()
        .compile_request(&TextRequest::messages(
            model,
            [
                Message::user("Hello"),
                Message::assistant(res.message),
                Message::tool(ToolResultPart::new(
                    "tool_1",
                    "lookup",
                    ToolResultValue::json(json!({ "found": true })),
                )),
            ],
        ))
        .unwrap();
    assert_eq!(
        replay.body["messages"][1],
        json!({
            "role": "assistant",
            "content": [
                { "type": "thinking", "thinking": "Plan", "signature": "signed-state" },
                { "type": "tool_use", "id": "tool_1", "name": "lookup", "input": {} }
            ]
        })
    );

    for status in [401u16, 403u16] {
        let (err_mock, _) = MockTransport::fixed_raw(
            status,
            "application/json",
            json!({ "error": { "type": "authentication_error", "message": "Denied" } }).to_string(),
        );
        let err = err_mock
            .generate(TextRequest::prompt(
                gw.model_with(
                    "openai/gpt-6-luna",
                    ModelDefinition::api("chat-completions"),
                )
                .unwrap(),
                "Hello",
            ))
            .await
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::Authentication));
        assert_eq!(err.status(), Some(status));
        assert!(!err.is_retryable());
    }
}

// =============================================================================
// 7. Venice (venice.test.ts)
// =============================================================================

#[test]
fn venice_lowers_defaults_query_params_and_typed_options() {
    let client = compiler();
    let custom = venice::Venice::from_env()
        .api_key("fixture")
        .base_url("https://gateway.example/v1")
        .model_with(
            "qwen3-6-27b",
            ModelDefinition::default()
                .http(HttpOptions::default().query_param("deployment", "private")),
        )
        .unwrap();
    let comp = client
        .compile_request(&TextRequest::prompt(custom, "Hello").affinity("session-123"))
        .unwrap();
    assert_eq!(
        comp.http_request.url,
        "https://gateway.example/v1/chat/completions?deployment=private"
    );
    assert_eq!(
        comp.body["venice_parameters"],
        json!({ "include_venice_system_prompt": false })
    );
    assert_eq!(comp.body["prompt_cache_key"], json!("session-123"));

    let model = venice::Venice::from_env()
        .api_key("fixture")
        .model("fixture-model");
    let opts_comp = client
        .compile_request(
            &TextRequest::prompt(model, "Hello")
                .max_tokens(200)
                .top_k(20)
                .native(
                    venice::VeniceOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::from("future-effort"))
                        .reasoning(
                            json!({ "effort": "high", "enabled": true, "summary": "concise" }),
                        )
                        .venice_parameters(json!({
                            "includeVeniceSystemPrompt": true,
                            "enableWebSearch": "auto",
                            "stripThinkingResponse": false
                        }))
                        .parallel_tool_calls(false)
                        .max_completion_tokens(123)
                        .min_p(0.1)
                        .repetition_penalty(1.1)
                        .stop_token_ids(vec![12])
                        .prompt_cache_retention("24h")
                        .logprobs(true)
                        .top_logprobs(2)
                        .min_temp(0.1)
                        .max_temp(1.5)
                        .response_format(json!({ "type": "json_object" }))
                        .user("user-123"),
                ),
        )
        .unwrap();
    assert_eq!(opts_comp.body["max_completion_tokens"], json!(123));
    assert_eq!(opts_comp.body["top_k"], json!(20));
    assert_eq!(
        opts_comp.body["reasoning"],
        json!({ "effort": "future-effort", "enabled": true, "summary": "concise" })
    );
    assert_eq!(
        opts_comp.body["venice_parameters"],
        json!({
            "include_venice_system_prompt": true,
            "enable_web_search": "auto",
            "strip_thinking_response": false
        })
    );
    assert!(!opts_comp.body.contains_key("reasoning_effort"));
}

#[tokio::test]
async fn venice_hides_encrypted_trailer_across_every_marker_split() {
    let model = venice::Venice::from_env()
        .api_key("fixture")
        .model("fixture-model");
    let marker = "__ENCRYPTED_REASONING__";
    for split in 0..=marker.len() {
        let raw = format!("Visible summary\n{marker}id=rs_123\nopaque-payload");
        let (mock, _) = MockTransport::fixed_sse(
            vec![
                chat_frame(
                    json!({ "reasoning_content": format!("Visible summary\n{}", &marker[..split]) }),
                    None,
                ),
                chat_frame(
                    json!({
                        "reasoning_content": format!("{}id=rs_123\nopaque-payload", &marker[split..]),
                        "reasoning_details": [{
                            "type": "reasoning.encrypted",
                            "data": "opaque-payload",
                            "format": "openai-responses-v1",
                            "id": "rs_123",
                            "index": 0
                        }]
                    }),
                    None,
                ),
                chat_frame(json!({ "content": "42" }), Some("stop")),
            ],
            true,
        );
        let res = mock
            .generate(TextRequest::prompt(model.clone(), "Hello"))
            .await
            .unwrap();
        assert_eq!(
            res.message.reasoning(),
            "Visible summary\n",
            "split={split}"
        );
        let replay = compiler()
            .compile_request(&TextRequest::messages(
                model.clone(),
                [Message::user("Hello"), Message::assistant(res.message)],
            ))
            .unwrap();
        assert_eq!(replay.body["messages"][1]["reasoning_content"], json!(raw));
    }
}

#[tokio::test]
async fn venice_preserves_opaque_reasoning_incomplete_prefix_errors_and_cache_usage() {
    let model = venice::Venice::from_env()
        .api_key("fixture")
        .model("fixture-model");
    let marker = "__ENCRYPTED_REASONING__";
    for scalar in [
        "__ENCRYPTED_REASONING__opaque",
        "normal _",
        "normal __ENCRYPTED_",
    ] {
        let (mock, _) = MockTransport::fixed_sse(
            vec![
                chat_frame(json!({ "reasoning_content": scalar }), None),
                chat_frame(json!({ "content": "42" }), Some("stop")),
            ],
            true,
        );
        let res = mock
            .generate(TextRequest::prompt(model.clone(), "Hello"))
            .await
            .unwrap();
        assert_eq!(
            res.message.reasoning(),
            if scalar.starts_with(marker) {
                ""
            } else {
                scalar
            }
        );
        let replay = compiler()
            .compile_request(&TextRequest::messages(
                model.clone(),
                [Message::assistant(res.message)],
            ))
            .unwrap();
        assert_eq!(
            replay.body["messages"][0]["reasoning_content"],
            json!(scalar)
        );
    }

    let (err_mock, _) = MockTransport::fixed_sse(
        vec![json!({
            "error": "Invalid request",
            "issues": [{ "path": ["messages", 0], "message": "must be non-empty" }]
        })],
        false,
    );
    let err = err_mock
        .generate(TextRequest::prompt(model.clone(), "Hello"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Invalid request"));
    assert!(err.to_string().contains("messages.0: must be non-empty"));

    let (usage_mock, _) = MockTransport::fixed_sse(
        vec![
            chat_frame(json!({ "content": "OK" }), Some("stop")),
            json!({
                "choices": [],
                "usage": {
                    "prompt_tokens": 100,
                    "completion_tokens": 10,
                    "prompt_tokens_details": {
                        "cached_tokens": 20,
                        "cache_creation_input_tokens": 30
                    }
                }
            }),
        ],
        true,
    );
    let res = usage_mock
        .generate(TextRequest::prompt(model, "Hi"))
        .await
        .unwrap();
    let u = res.usage.unwrap();
    assert_eq!(u.cache_read_input_tokens, Some(20));
    assert_eq!(u.cache_write_input_tokens, Some(30));
    assert_eq!(u.non_cached_input_tokens, Some(50));
    assert_eq!(
        u.native.unwrap()["venice"]["prompt_tokens_details"]["cache_creation_input_tokens"],
        json!(30)
    );
}

// =============================================================================
// 8. xAI Responses (xai-responses.test.ts)
// =============================================================================

#[test]
fn xai_responses_options_sampling_compaction_and_chat_affinity() {
    let client = compiler();
    let model = xai::Xai::from_env().api_key("test").model("grok-4.6");

    let comp = client
        .compile_request(&TextRequest::prompt(model.clone(), "Hello"))
        .unwrap();
    assert_eq!(comp.api, "responses");
    assert_eq!(comp.protocol, "xai-responses");
    assert_eq!(model.metadata_key(), "xai");
    assert_eq!(comp.body["store"], json!(false));
    assert_eq!(comp.body["include"], json!(["reasoning.encrypted_content"]));

    let opt_out = client
        .compile_request(
            &TextRequest::prompt(model.clone(), "Hello")
                .native(xai::XaiResponsesOptions::new().include(std::iter::empty::<&str>())),
        )
        .unwrap();
    assert!(!opt_out.body.contains_key("include"));

    let sampling = client
        .compile_request(
            &TextRequest::prompt(model.clone(), "Hello")
                .top_k(20)
                .presence_penalty(0.5)
                .frequency_penalty(0.5)
                .native(xai::XaiResponsesOptions::new().min_p(0.1)),
        )
        .unwrap();
    assert_eq!(sampling.body["top_k"], json!(20));
    assert_eq!(sampling.body["min_p"], json!(0.1));
    assert!(!sampling.body.contains_key("presence_penalty"));
    assert!(!sampling.body.contains_key("frequency_penalty"));

    let cm_err = client
        .compile_request(&TextRequest::prompt(model, "Hello").native(
            opencode_ai::providers::openai::OpenAiResponsesOptions::default().context_management(
                vec![
                    opencode_ai::providers::openai::ContextManagementEntry::compaction(Some(
                        50_000,
                    )),
                ],
            ),
        ))
        .unwrap_err();
    assert!(matches!(
        cm_err.reason(),
        AiErrorReason::Unsupported { operation, .. } if operation == "in-band-compaction"
    ));

    let xai_chat = xai::Xai::from_env()
        .api_key("test")
        .model_with("grok-4.6", ModelDefinition::api("chat-completions"))
        .unwrap();
    let chat_comp = client
        .compile_request(&TextRequest::prompt(xai_chat, "Hello").affinity("conv-42"))
        .unwrap();
    assert_eq!(chat_comp.protocol, "openai-chat");
    assert_eq!(
        chat_comp
            .http_request
            .headers
            .get("x-grok-conv-id")
            .map(String::as_str),
        Some("conv-42")
    );
}

#[tokio::test]
async fn xai_responses_routes_reasoning_and_handles_hosted_tools() {
    let model = xai::Xai::from_env().api_key("test").model("grok-4.6");

    let (mock, _) = MockTransport::fixed_sse(
        vec![
            json!({ "type": "response.output_item.added", "output_index": 3, "item": { "type": "reasoning", "id": "reasoning_1" } }),
            json!({ "type": "response.reasoning_summary_text.delta", "output_index": 3, "item_id": "wrong_reasoning", "summary_index": 0, "delta": "Considering." }),
            json!({ "type": "response.output_item.done", "output_index": 3, "item": { "type": "reasoning", "id": "reasoning_1", "encrypted_content": "opaque" } }),
            json!({ "type": "response.completed", "response": { "id": "response_1" } }),
        ],
        false,
    );
    let res = mock
        .generate(TextRequest::prompt(model.clone(), "Think"))
        .await
        .unwrap();
    assert_eq!(res.message.reasoning(), "Considering.");
    let rpart = res
        .message
        .content
        .iter()
        .find_map(|p| match p {
            AssistantContentPart::Reasoning(r) => Some(r),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        rpart.native.as_ref().unwrap()["xai"],
        serde_json::from_value::<Map<String, Value>>(json!({
            "itemId": "reasoning_1",
            "reasoningEncryptedContent": "opaque"
        }))
        .unwrap()
    );

    let mk_hosted = |item: Value| {
        let id = item["id"].as_str().unwrap().to_owned();
        let ty = item["type"].as_str().unwrap().to_owned();
        let mut inner = Map::new();
        inner.insert("itemId".into(), Value::String(id.clone()));
        let mut meta = NativeMetadata::new();
        meta.insert("xai".into(), inner);
        Message::assistant(AssistantMessage::new(vec![
            AssistantContentPart::ToolResult(
                ToolResultPart::new(id, ty, ToolResultValue::json(item))
                    .provider_executed(true)
                    .native(meta),
            ),
        ]))
    };
    let ws = json!({ "type": "web_search_call", "id": "ws_1", "status": "completed" });
    let xs = json!({ "type": "x_search_call", "id": "x_search_1", "status": "completed", "action": { "query": "news" } });
    let ig = json!({ "type": "image_generation_call", "id": "ig_1", "status": "completed", "result": "AQID" });
    let cc = json!({ "type": "computer_call", "id": "computer_1", "status": "completed" });
    let hosted_comp = compiler()
        .compile_request(&TextRequest::messages(
            model.clone(),
            [
                mk_hosted(ws.clone()),
                mk_hosted(xs.clone()),
                mk_hosted(ig.clone()),
                mk_hosted(cc),
            ],
        ))
        .unwrap();
    assert_eq!(hosted_comp.body["input"][0], ws);
    assert_eq!(hosted_comp.body["input"][1], xs);
    assert_eq!(hosted_comp.body["input"][2], ig);
    assert_eq!(hosted_comp.body["input"][3]["role"], json!("user"));

    let (x_mock, _) = MockTransport::fixed_sse(
        vec![
            json!({ "type": "response.output_item.done", "item": xs }),
            json!({ "type": "response.completed", "response": { "id": "response_1" } }),
        ],
        false,
    );
    let x_res = x_mock
        .generate(TextRequest::prompt(model, "Search X"))
        .await
        .unwrap();
    assert_eq!(x_res.message.tool_calls()[0].name, "x_search");
    assert_eq!(x_res.message.tool_calls()[0].provider_executed, Some(true));
    assert_eq!(
        x_res.message.tool_calls()[0].input,
        json!({ "query": "news" })
    );
}

#[tokio::test]
async fn xai_responses_websocket_handshake_hosted_tool_and_untyped_error() {
    use std::collections::VecDeque;

    use opencode_ai::transport::{
        BoxFuture, WebSocketChannel, WebSocketConnector, WebSocketFrame, WebSocketHandshake,
        WebSocketOptions, WsBoxFuture,
    };

    struct FailHttp;
    impl Transport for FailHttp {
        fn send(&self, req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            panic!("unexpected HTTP request to {}", req.url);
        }
    }

    struct StubChannel {
        sent: Arc<Mutex<Vec<String>>>,
        frames: VecDeque<String>,
    }
    impl WebSocketChannel for StubChannel {
        fn send(&mut self, frame: WebSocketFrame) -> WsBoxFuture<'_, opencode_ai::Result<()>> {
            if let WebSocketFrame::Text(text) = frame {
                self.sent.lock().unwrap().push(text);
            }
            Box::pin(async { Ok(()) })
        }
        fn recv(&mut self) -> WsBoxFuture<'_, opencode_ai::Result<Option<WebSocketFrame>>> {
            let next = self.frames.pop_front().map(WebSocketFrame::Text);
            Box::pin(async move { Ok(next) })
        }
        fn close(&mut self) -> WsBoxFuture<'_, opencode_ai::Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    struct CaptureWs {
        handshakes: Mutex<Vec<WebSocketHandshake>>,
        sent: Arc<Mutex<Vec<String>>>,
        script: Mutex<VecDeque<Vec<String>>>,
    }
    impl WebSocketConnector for CaptureWs {
        fn connect(
            &self,
            _session: &str,
            handshake: WebSocketHandshake,
        ) -> WsBoxFuture<'_, opencode_ai::Result<Box<dyn WebSocketChannel>>> {
            self.handshakes.lock().unwrap().push(handshake);
            let frames = self.script.lock().unwrap().pop_front().unwrap_or_default();
            let channel = StubChannel {
                sent: self.sent.clone(),
                frames: VecDeque::from(frames),
            };
            Box::pin(async move { Ok(Box::new(channel) as Box<dyn WebSocketChannel>) })
        }
    }

    let envelope = json!({
        "error": {
            "message": "Request validation error: {\"code\":\"400\",\"error\":\"Argument not supported: instructions and previous_response_id together\"}",
            "type": "api_error",
        }
    })
    .to_string();

    let ws = Arc::new(CaptureWs {
        handshakes: Mutex::new(Vec::new()),
        sent: Arc::new(Mutex::new(Vec::new())),
        script: Mutex::new(VecDeque::from([
            vec![
                json!({ "type": "response.created", "response": { "id": "resp_xai" } }).to_string(),
                json!({
                    "type": "response.output_item.done",
                    "item": { "type": "x_search_call", "id": "xs_1", "status": "completed", "action": { "query": "news" } }
                })
                .to_string(),
                json!({ "type": "response.completed", "response": { "id": "resp_xai" } })
                    .to_string(),
            ],
            vec![envelope.clone()],
        ])),
    });

    let client = Client::builder()
        .transport(Arc::new(FailHttp))
        .websocket_connector(ws.clone())
        .no_retry()
        .build()
        .unwrap();
    let model = xai::Xai::from_env().api_key("test").model("grok-4.6");

    let res = client
        .generate(TextRequest::prompt(model.clone(), "Say hello."))
        .websocket(WebSocketOptions::session("xai-s1"))
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert_eq!(res.message.tool_calls()[0].name, "x_search");
    assert_eq!(res.message.tool_calls()[0].provider_executed, Some(true));

    {
        let handshakes = ws.handshakes.lock().unwrap();
        assert_eq!(handshakes[0].url, "wss://api.x.ai/v1/responses");
        assert_eq!(
            handshakes[0]
                .headers
                .get("authorization")
                .map(String::as_str),
            Some("Bearer test")
        );
        assert!(!handshakes[0].headers.contains_key("openai-beta"));
    }

    let sent: Value = serde_json::from_str(&ws.sent.lock().unwrap()[0]).unwrap();
    assert_eq!(sent["type"], "response.create");
    assert_eq!(sent["model"], "grok-4.6");
    assert_eq!(sent["store"], false);
    assert!(sent.get("stream").is_none());

    let err = client
        .generate(TextRequest::prompt(model, "Hello"))
        .websocket(WebSocketOptions::session("xai-s2"))
        .await
        .unwrap_err();
    assert!(
        matches!(err.reason(), AiErrorReason::Provider { .. }),
        "expected Provider error, got {err:?}"
    );
    assert!(
        err.message()
            .contains("Argument not supported: instructions and previous_response_id together")
    );
    assert_eq!(err.body(), Some(envelope.as_str()));
}

#[tokio::test]
async fn xai_responses_endpoint_compaction_parity() {
    use opencode_ai::{CompactionContent, CompactionMechanism};

    let model = xai::Xai::from_env().api_key("test").model("grok-4.6");
    let chat_model = xai::Xai::from_env().api_key("test").chat("grok-4.6");

    let (client, captured) = MockTransport::fixed_raw(
        200,
        "application/json",
        json!({
            "object": "response.compaction",
            "output": [
                { "type": "message", "role": "developer", "content": "Keep the context" },
                { "type": "compaction", "id": "cmp_1", "encrypted_content": "opaque" }
            ],
            "usage": { "input_tokens": 100, "output_tokens": 20, "total_tokens": 120 }
        })
        .to_string(),
    );

    assert!(client.can_compact(
        &TextRequest::prompt(model.clone(), "hi"),
        CompactionMechanism::Endpoint
    ));
    assert!(!client.can_compact(
        &TextRequest::prompt(model.clone(), "hi"),
        CompactionMechanism::Trigger
    ));
    assert!(!client.can_compact(
        &TextRequest::prompt(chat_model.clone(), "hi"),
        CompactionMechanism::Endpoint
    ));
    assert!(!client.can_compact(
        &TextRequest::prompt(chat_model, "hi"),
        CompactionMechanism::Trigger
    ));

    let trigger_err = client
        .compact_checkpoint(TextRequest::prompt(model.clone(), "hi"))
        .await
        .unwrap_err();
    assert!(matches!(
        trigger_err.reason(),
        AiErrorReason::Unsupported { .. }
    ));
    assert!(captured.lock().unwrap().is_empty());

    let hosted = json!({ "type": "x_search_call", "id": "hosted_1", "status": "completed" });
    let mut inner = Map::new();
    inner.insert("itemId".into(), json!("hosted_1"));
    let mut meta = NativeMetadata::new();
    meta.insert("xai".into(), inner);

    let req = TextRequest::messages(
        model.clone(),
        [Message::assistant_parts([
            AssistantContentPart::ToolResult(ToolResultPart {
                id: "hosted_1".into(),
                name: "x_search_call".into(),
                namespace: None,
                result: ToolResultValue::Json {
                    value: hosted.clone(),
                },
                running: None,
                provider_executed: Some(true),
                cache: None,
                native: Some(meta),
            }),
        ])],
    )
    .system("Keep the context")
    // Unrelated generation-only option is rejected by `generate` but ignored by `/compact`.
    .native(
        opencode_ai::providers::openai::OpenAiResponsesOptions::default().context_management(vec![
            opencode_ai::providers::openai::ContextManagementEntry::compaction(Some(50_000)),
        ]),
    )
    .http(HttpOptions::default().body(json!({ "stream": true, "store": false, "extra": 1 })));

    let compacted = client.compact(req).await.unwrap();
    assert_eq!(compacted.replacement.len(), 1);
    match &compacted.replacement[0] {
        Message::Assistant(msg) => match &msg.content[0] {
            AssistantContentPart::Compaction(part) => {
                assert_eq!(part.provider.as_ref().map(|p| p.as_str()), Some("xai"));
                assert_eq!(part.id.as_deref(), Some("cmp_1"));
                assert_eq!(
                    part.content,
                    CompactionContent::Encrypted("opaque".to_owned())
                );
            }
            other => panic!("expected compaction part, got {other:?}"),
        },
        other => panic!("expected assistant message, got {other:?}"),
    }
    let usage = compacted.usage.expect("expected usage");
    assert_eq!(usage.input_tokens, Some(100));
    assert_eq!(usage.output_tokens, Some(20));
    assert!(usage.native.as_ref().unwrap().contains_key("xai"));

    {
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].url, "https://api.x.ai/v1/responses/compact");
        assert_eq!(
            reqs[0].headers.get("authorization").map(String::as_str),
            Some("Bearer test")
        );
        let body: Value = serde_json::from_slice(reqs[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(
            body,
            json!({
                "model": "grok-4.6",
                "input": [
                    { "type": "message", "role": "developer", "content": "Keep the context" },
                    hosted,
                ],
                "include": ["reasoning.encrypted_content"],
                "extra": 1,
            })
        );
    }

    let bad_tool_err = client
        .compact(
            TextRequest::prompt(model, "hi").tools([ToolDefinition::hosted(
                "unsupported",
                "Generation only",
                "unsupported",
                json!({}),
            )]),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        bad_tool_err.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
}

// =============================================================================
// 9. Mistral Chat (mistral-chat.test.ts)
// =============================================================================

#[test]
fn mistral_tool_ids_prefix_media_and_mutually_exclusive_options() {
    let client = compiler();
    let model = mistral::Mistral::from_env()
        .api_key("fixture")
        .model("mistral-small-latest");

    let pref = client
        .compile_request(&TextRequest::messages(
            model.clone(),
            [Message::user("Hi"), Message::assistant_text("Partial")],
        ))
        .unwrap();
    assert_eq!(pref.body["messages"][1]["prefix"], json!(true));

    let conflict = client
        .compile_request(
            &TextRequest::prompt(model.clone(), "Hi").native(
                mistral::MistralOptions::new()
                    .reasoning_effort(opencode_ai::ReasoningEffort::High)
                    .prompt_mode("reasoning"),
            ),
        )
        .unwrap_err();
    assert!(matches!(
        conflict.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    let media_comp = client
        .compile_request(&TextRequest::messages(
            model,
            [Message::user_parts([
                UserContentPart::Media(MediaPart::new(
                    MediaAsset::from_url("https://example.com/a.png").media_type("image/png"),
                )),
                UserContentPart::Media(MediaPart::new(
                    MediaAsset::from_url("https://example.com/a.pdf").media_type("application/pdf"),
                )),
            ])],
        ))
        .unwrap();
    assert_eq!(
        media_comp.body["messages"][0]["content"][0],
        json!({ "type": "image_url", "image_url": "https://example.com/a.png" })
    );
    assert_eq!(
        media_comp.body["messages"][0]["content"][1],
        json!({ "type": "document_url", "document_url": "https://example.com/a.pdf" })
    );
}

#[tokio::test]
async fn mistral_streams_indexed_tools_clamps_cache_and_rejects_bad_endings() {
    let model = mistral::Mistral::from_env()
        .api_key("fixture")
        .model("mistral-small-latest");
    let (mock, _) = MockTransport::fixed_sse(
        vec![
            json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{ "index": 0, "id": null, "function": { "name": "lookup", "arguments": "{\"city\":" } }]
                    },
                    "finish_reason": null
                }]
            }),
            json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{ "index": 0, "function": { "arguments": "\"Paris\"}" } }]
                    },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 50, "completion_tokens": 10, "num_cached_tokens": 80 }
            }),
        ],
        true,
    );
    let res = mock
        .generate(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::ToolCalls);
    let tool_id = &res.message.tool_calls()[0].id;
    assert_eq!(tool_id.len(), 9);
    assert!(tool_id.bytes().all(|b| b.is_ascii_alphanumeric()));
    let u = res.usage.unwrap();
    assert_eq!(u.cache_read_input_tokens, Some(50));
    assert_eq!(u.non_cached_input_tokens, Some(0));

    let (late_mock, _) = MockTransport::fixed_sse(
        vec![
            json!({ "choices": [{ "delta": { "content": "Hi" }, "finish_reason": "stop" }] }),
            json!({ "choices": [{ "delta": { "content": "Late" }, "finish_reason": null }] }),
        ],
        true,
    );
    let err = late_mock
        .generate(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    let (inc_mock, _) = MockTransport::fixed_sse(
        vec![json!({ "choices": [{ "delta": { "content": "Hi" }, "finish_reason": null }] })],
        true,
    );
    let err = inc_mock
        .generate(TextRequest::prompt(model, "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
}

// =============================================================================
// 10. OpenAI-Compatible Responses (openai-compatible-responses.test.ts)
// =============================================================================

#[test]
fn openai_compatible_responses_baseline_namespaces_and_native_tool_rejection() {
    let client = compiler();
    let prov = openai_compatible::OpenAiCompatible::new("https://responses.example.test/v1")
        .api_key("test-key");
    assert_eq!(prov.model("m").api().name(), "chat-completions");

    let model = prov
        .model_with("example-model", ModelDefinition::api("responses"))
        .unwrap();
    assert_eq!(model.api().name(), "responses");
    let comp = client
        .compile_request(&TextRequest::prompt(model.clone(), "Hello"))
        .unwrap();
    assert_eq!(comp.protocol, "open-responses");
    assert_eq!(
        comp.http_request.url,
        "https://responses.example.test/v1/responses"
    );
    assert_eq!(comp.body["store"], json!(false));
    assert_eq!(comp.body["include"], json!(["reasoning.encrypted_content"]));

    let ns = ToolNamespace {
        name: "math".into(),
        description: Some("Math tools".into()),
        tools: vec![ToolEntry::from(lookup_tool())],
    };
    let ns_comp = client
        .compile_request(
            &TextRequest::messages(
                model.clone(),
                [
                    Message::user("Hi"),
                    Message::system("Switch mode"),
                    Message::user_parts([]),
                ],
            )
            .tools([ToolEntry::Namespace(ns)]),
        )
        .unwrap();
    assert_eq!(ns_comp.body["tools"][0]["name"], json!("math_lookup"));
    assert_eq!(ns_comp.body["input"].as_array().unwrap().len(), 2);
    assert_eq!(ns_comp.body["input"][1]["role"], json!("developer"));

    let native_tool = ToolDefinition::hosted(
        "lookup",
        "Look up",
        "custom",
        json!({ "type": "web_search" }),
    );
    let err = client
        .compile_request(&TextRequest::prompt(model, "Hi").tools([native_tool]))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
}

#[tokio::test]
async fn openai_compatible_responses_handles_copilot_null_frames_filters_and_completion_recovery() {
    let model = openai_compatible::OpenAiCompatible::new("https://responses.example.test/v1")
        .api_key("test-key")
        .model_with("example-model", ModelDefinition::api("responses"))
        .unwrap();

    let (mock, _) = MockTransport::fixed_sse(
        vec![
            json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "message", "id": "msg_1" } }),
            json!("null"),
            json!({ "type": "response.output_text.delta", "output_index": 0, "item_id": "msg_rotated", "delta": "Hello" }),
            json!("null"),
            json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "message", "id": "msg_other" } }),
            json!({
                "type": "response.completed",
                "copilot_usage": { "total_nano_aiu": 250_000_000 },
                "response": {
                    "id": "resp_1",
                    "usage": { "input_tokens": 10, "output_tokens": 5 }
                }
            }),
        ],
        false,
    );
    let res = mock
        .generate(TextRequest::prompt(model.clone(), "Say hello."))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "Hello");
    assert!((res.usage.unwrap().cost.unwrap().usd - 0.0025).abs() < 1e-9);

    let (filter_mock, _) = MockTransport::fixed_sse(
        vec![json!({
            "type": "response.incomplete",
            "response": {
                "id": "resp_2",
                "incomplete_details": { "reason": "content_filter" },
                "content_filters": [{
                    "source_type": "completion",
                    "blocked": true,
                    "content_filter_raw": [{ "action": "BLOCK", "label": "hate", "result": true }]
                }]
            }
        })],
        false,
    );
    let filter_res = filter_mock
        .generate(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap();
    assert_eq!(filter_res.finish.reason, FinishReason::ContentFilter);
    assert_eq!(filter_res.finish.detail.as_deref(), Some("hate"));

    let (bad_id_mock, _) = MockTransport::fixed_sse(
        vec![
            json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "message", "id": "msg_1" } }),
            json!({ "type": "response.output_text.delta", "output_index": 0, "item_id": null, "delta": "Hi" }),
        ],
        false,
    );
    let err = bad_id_mock
        .generate(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    let (recover_mock, _) = MockTransport::fixed_sse(
        vec![
            json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "lookup" } }),
            json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_3",
                    "output": [{ "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "lookup", "arguments": "{\"city\":\"Paris\"}" }]
                }
            }),
        ],
        false,
    );
    let rec_res = recover_mock
        .generate(TextRequest::prompt(model, "Hi"))
        .await
        .unwrap();
    assert_eq!(rec_res.finish.reason, FinishReason::ToolCalls);
    assert_eq!(
        rec_res.message.tool_calls()[0].input,
        json!({ "city": "Paris" })
    );
}

// =============================================================================
// 11. Simple Tier 1 Providers & Unknown Native Pass-Through
// =============================================================================

#[test]
fn simple_tier1_providers_config_and_unknown_native_passthrough() {
    let client = compiler();
    let models = [
        (
            cerebras::Cerebras::from_env().api_key("k").model("m"),
            "https://api.cerebras.ai/v1/chat/completions",
            "max_tokens",
        ),
        (
            deepinfra::DeepInfra::from_env().api_key("k").model("m"),
            "https://api.deepinfra.com/v1/openai/chat/completions",
            "max_tokens",
        ),
        (
            deepinfra::DeepInfra::from_env()
                .base_url("https://proxy.deepinfra.test/v1")
                .api_key("k")
                .model("m"),
            "https://proxy.deepinfra.test/v1/openai/chat/completions",
            "max_tokens",
        ),
        (
            deepseek::DeepSeek::from_env().api_key("k").model("m"),
            "https://api.deepseek.com/v1/chat/completions",
            "max_tokens",
        ),
        (
            togetherai::TogetherAi::from_env().api_key("k").model("m"),
            "https://api.together.xyz/v1/chat/completions",
            "max_tokens",
        ),
        (
            fireworks::Fireworks::from_env().api_key("k").model("m"),
            "https://api.fireworks.ai/inference/v1/chat/completions",
            "max_completion_tokens",
        ),
    ];
    for (model, expected_url, max_key) in models {
        let comp = client
            .compile_request(
                &TextRequest::prompt(model, "Hi").max_tokens(32).http(
                    HttpOptions::default()
                        .body(json!({ "experimental_vendor_flag": { "enabled": true } })),
                ),
            )
            .unwrap();
        assert_eq!(comp.http_request.url, expected_url);
        assert_eq!(comp.body[max_key], json!(32));
        assert_eq!(
            comp.body["experimental_vendor_flag"],
            json!({ "enabled": true })
        );
    }
}

#[tokio::test]
async fn tier1_headers_timeout_and_stream_drop() {
    struct HangingTransport;
    impl Transport for HangingTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> Pin<
            Box<
                dyn std::future::Future<Output = std::result::Result<HttpResponse, TransportError>>
                    + Send
                    + '_,
            >,
        > {
            Box::pin(futures_util::future::pending())
        }
    }

    let client = Client::builder()
        .transport(Arc::new(HangingTransport))
        .no_retry()
        .build()
        .unwrap();
    let model = deepseek::DeepSeek::from_env()
        .api_key("k")
        .model("deepseek-chat");
    let req =
        TextRequest::prompt(model, "Hi").http(HttpOptions::default().timeout(TimeoutOptions {
            headers: Some(Duration::from_millis(5).into()),
            ..TimeoutOptions::default()
        }));
    let err = client.generate(req).await.unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Timeout { .. }));
    assert!(err.is_retryable());

    let (mock, _) = MockTransport::fixed_sse(
        vec![
            chat_frame(json!({ "content": "One" }), None),
            chat_frame(json!({ "content": "Two" }), Some("stop")),
        ],
        true,
    );
    let mut stream = mock
        .stream(TextRequest::prompt(
            fireworks::Fireworks::from_env().api_key("k").model("m"),
            "Hi",
        ))
        .await
        .unwrap();
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        StreamEvent::TextStart(_)
    ));
    drop(stream);
}
