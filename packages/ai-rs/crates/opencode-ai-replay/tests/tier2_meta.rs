//! Conformance & unit tests for Meta direct Model API (Responses, Chat, Messages, Search).
//!
//! Ports `packages/ai/test/provider/meta.test.ts`, `meta.recorded.test.ts`,
//! `meta-messages.recorded.test.ts`, `meta-search.recorded.test.ts`, and language scenarios
//! from `meta-capabilities.test.ts`, replaying all 21 Meta cassettes in place.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use opencode_ai::providers::meta::{
    self, CodeInterpreterContainer, CodeInterpreterOptions, ImageGenerationOptions, UserLocation,
    WebSearchOptions,
};
use opencode_ai::transport::BoxFuture;
use opencode_ai::{
    AiErrorReason, AssistantContentPart, Client, FinishReason, HttpOptions, HttpRequest,
    HttpResponse, Message, ModelDefinition, Request, StreamEvent, TextResponse, ToolChoice,
    ToolDefinition, ToolResultContentPart, ToolResultPart, ToolResultValue, Transport,
    TransportError,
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

fn lookup_weather_tool(description: &str) -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string", "enum": ["Paris"] } },
        "required": ["city"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new("lookup_weather", description, schema)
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
// Unit tests (port of meta.test.ts and meta-capabilities.test.ts language tests)
// =============================================================================

#[test]
fn meta_composes_baseline_protocols_with_provider_owned_endpoints_and_defaults() {
    let client = offline_client();
    let provider = meta::Meta::from_env().api_key("fixture");
    let responses = provider.model("muse-spark-1.3");
    let chat = provider.chat("muse-spark-1.3");
    let messages = provider.messages("muse-spark-1.3");

    for (model, expected_api) in [
        (&responses, "responses"),
        (&chat, "chat-completions"),
        (&messages, "messages"),
    ] {
        assert_eq!(model.provider(), "meta");
        assert_eq!(model.metadata_key(), "meta");
        assert_eq!(model.api().name(), expected_api);
        assert_eq!(model.base_url(), Some("https://api.meta.ai/v1"));
    }

    let compiled = client
        .compile_request(&Request::prompt(responses, "Hello"))
        .unwrap();
    assert_eq!(compiled.protocol, "meta-responses");
    assert_eq!(
        compiled.http_request.url,
        "https://api.meta.ai/v1/responses"
    );
    assert_eq!(compiled.body["store"], false);
    assert_eq!(
        compiled.body["include"],
        json!(["reasoning.encrypted_content"])
    );
    assert!(compiled.body.get("reasoning").is_none());

    let compiled_chat = client
        .compile_request(&Request::prompt(chat, "Hello"))
        .unwrap();
    assert_eq!(
        compiled_chat.http_request.url,
        "https://api.meta.ai/v1/chat/completions"
    );
}

#[tokio::test]
async fn meta_responses_stays_on_http_with_custom_and_default_base_urls() {
    for base_url in ["https://api.meta.ai/v1", "https://gateway.example/v1"] {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_http\"}}\n\n",
            "event: response.output_item.done\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"msg_http\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello\"}]}}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_http\"}}\n\n"
        );
        let client = Client::builder()
            .transport(Arc::new(DynamicTransport {
                captured: captured.clone(),
                response_body: sse.into(),
            }))
            .build()
            .unwrap();

        let model = meta::Meta::from_env()
            .api_key("fixture")
            .base_url(base_url)
            .model("muse-spark-1.3");
        let res = client
            .generate(Request::prompt(model, "Hello"))
            .await
            .unwrap();
        assert_eq!(res.message.text(), "Hello");
        assert_eq!(res.finish.reason, FinishReason::Stop);

        let sent = captured.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].method, "POST");
        assert_eq!(sent[0].url, format!("{base_url}/responses"));
        assert_eq!(
            sent[0].headers.get("authorization").map(String::as_str),
            Some("Bearer fixture")
        );
        assert!(!sent[0].headers.contains_key("openai-beta"));
    }
}

#[test]
fn meta_selectors_preserve_overrides_and_chat_token_policy_on_custom_endpoints() {
    let client = offline_client();
    let provider = meta::Meta::from_env()
        .api_key("fixture")
        .base_url("https://gateway.example/v1")
        .header("x-client", "test");
    let base_def = ModelDefinition::default()
        .http(HttpOptions::default().body(json!({ "custom": "value" })))
        .provider_options(
            opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                .reasoning_effort(opencode_ai::ReasoningEffort::from("future-effort")),
        );

    let responses = client
        .compile_request(
            &Request::prompt(
                provider
                    .model_with("future-model", base_def.clone())
                    .unwrap(),
                "Hello",
            )
            .max_tokens(64)
            .provider_options(
                opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                    .store(true)
                    .include(std::iter::empty::<&str>()),
            ),
        )
        .unwrap();
    assert_eq!(responses.body["store"], true);
    assert_eq!(responses.body["max_output_tokens"], 64);
    assert_eq!(
        responses.body["reasoning"],
        json!({ "effort": "future-effort" })
    );
    assert_eq!(responses.body["custom"], "value");
    assert!(responses.body.get("include").is_none());
    assert_eq!(
        responses
            .http_request
            .headers
            .get("x-client")
            .map(String::as_str),
        Some("test")
    );

    let mut chat_def = base_def;
    chat_def.api = Some("chat-completions".into());
    let chat = client
        .compile_request(
            &Request::prompt(
                provider.model_with("future-model", chat_def).unwrap(),
                "Hello",
            )
            .max_tokens(64)
            .provider_options(opencode_ai::providers::openai::OpenAiChatOptions::new().store(true)),
        )
        .unwrap();
    assert_eq!(chat.body["max_completion_tokens"], 64);
    assert_eq!(chat.body["reasoning_effort"], "future-effort");
    assert_eq!(chat.body["custom"], "value");
    assert!(chat.body.get("max_tokens").is_none());
    assert!(chat.body.get("store").is_none());
}

#[test]
fn meta_auth_overrides_and_no_auth() {
    let client = offline_client();
    for api in ["responses", "chat-completions", "messages"] {
        let explicit = meta::Meta::from_env()
            .api_key("explicit-key")
            .model_with("muse-spark-1.3", ModelDefinition::api(api))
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
            Some("Bearer explicit-key")
        );

        let no_auth = meta::Meta::from_env()
            .no_auth()
            .model_with("muse-spark-1.3", ModelDefinition::api(api))
            .unwrap();
        let compiled = client
            .compile_request(&Request::prompt(no_auth, "Hello"))
            .unwrap();
        assert!(!compiled.http_request.headers.contains_key("authorization"));
    }
}

#[test]
fn meta_messages_lowers_native_search_alongside_ordinary_functions() {
    let client = offline_client();
    let provider = meta::Meta::from_env()
        .api_key("fixture")
        .base_url("https://gateway.example/v1");
    let model = provider.messages("muse-spark-1.3");
    let lookup = ToolDefinition::new("lookup", "Lookup", json!({ "type": "object" }));
    let compiled = client
        .compile_request(
            &Request::prompt(model, "Search")
                .tools([
                    meta::web_search(WebSearchOptions {
                        search_context_size: None,
                        user_location: Some(UserLocation {
                            country: Some("US".into()),
                            ..UserLocation::default()
                        }),
                    }),
                    lookup,
                ])
                .reasoning(opencode_ai::ReasoningEffort::Low)
                .max_tokens(1024),
        )
        .unwrap();

    assert_eq!(
        compiled.http_request.url,
        "https://gateway.example/v1/messages"
    );
    assert_eq!(compiled.body["max_tokens"], 1024);
    assert_eq!(
        compiled.body["thinking"],
        json!({ "type": "adaptive", "display": "omitted" })
    );
    assert_eq!(compiled.body["output_config"], json!({ "effort": "low" }));
    assert_eq!(
        compiled.body["tools"],
        json!([
            {
                "type": "web_search",
                "name": "web_search",
                "user_location": { "type": "approximate", "country": "US" }
            },
            {
                "name": "lookup",
                "description": "Lookup",
                "input_schema": { "type": "object" },
                "cache_control": { "type": "ephemeral" }
            }
        ])
    );
}

#[test]
fn meta_rejects_unsupported_native_tools() {
    let client = offline_client();
    let provider = meta::Meta::from_env().api_key("fixture");

    let foreign = ToolDefinition::hosted(
        "foreign",
        "Foreign tool",
        "other",
        json!({ "type": "web_search" }),
    );

    let cases = [
        (provider.model("muse-spark-1.3"), foreign),
        (
            provider.messages("muse-spark-1.3"),
            meta::image_generation(ImageGenerationOptions::default()),
        ),
        (
            provider.messages("muse-spark-1.3"),
            meta::web_search(WebSearchOptions {
                search_context_size: Some("low".into()),
                user_location: None,
            }),
        ),
        (
            provider.messages("muse-spark-1.3"),
            meta::code_interpreter(CodeInterpreterOptions {
                container: Some(CodeInterpreterContainer::Auto {
                    file_ids: Some(vec!["file_1".into()]),
                }),
            }),
        ),
    ];

    for (model, tool) in cases {
        let err = client
            .compile_request(&Request::prompt(model, "Hello").tools([tool]))
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    }
}

#[tokio::test]
async fn meta_lowers_decodes_and_replays_hosted_code_interpreter() {
    let offline = offline_client();
    let provider = meta::Meta::from_env().api_key("fixture");
    let responses = provider.model("muse-spark-1.3");
    let messages = provider.messages("muse-spark-1.3");

    let auto = offline
        .compile_request(
            &Request::prompt(responses.clone(), "Run")
                .tools([meta::code_interpreter(CodeInterpreterOptions::default())]),
        )
        .unwrap();
    assert_eq!(
        auto.body["tools"],
        json!([{ "type": "code_interpreter", "container": { "type": "auto" } }])
    );

    let with_files = offline
        .compile_request(&Request::prompt(responses.clone(), "Run").tools([
            meta::code_interpreter(CodeInterpreterOptions {
                container: Some(CodeInterpreterContainer::Auto {
                    file_ids: Some(vec!["file_1".into(), "file_2".into()]),
                }),
            }),
        ]))
        .unwrap();
    assert_eq!(
        with_files.body["tools"],
        json!([{
            "type": "code_interpreter",
            "container": { "type": "auto", "file_ids": ["file_1", "file_2"] }
        }])
    );

    let with_id = offline
        .compile_request(&Request::prompt(responses.clone(), "Run").tools([
            meta::code_interpreter(CodeInterpreterOptions {
                container: Some(CodeInterpreterContainer::Id("cntr_123".into())),
            }),
        ]))
        .unwrap();
    assert_eq!(
        with_id.body["tools"],
        json!([{ "type": "code_interpreter", "container": "cntr_123" }])
    );

    let msg_auto = offline
        .compile_request(
            &Request::prompt(messages.clone(), "Run")
                .tools([meta::code_interpreter(CodeInterpreterOptions::default())]),
        )
        .unwrap();
    assert_eq!(
        msg_auto.body["tools"],
        json!([{ "type": "code_execution_20250522", "name": "code_execution" }])
    );
    assert!(msg_auto.body.get("container").is_none());

    let msg_with_id = offline
        .compile_request(
            &Request::prompt(messages, "Run").tools([meta::code_interpreter(
                CodeInterpreterOptions {
                    container: Some(CodeInterpreterContainer::Id("cntr_123".into())),
                },
            )]),
        )
        .unwrap();
    assert_eq!(
        msg_with_id.body["tools"],
        json!([{ "type": "code_execution_20250522", "name": "code_execution" }])
    );
    assert_eq!(msg_with_id.body["container"], json!("cntr_123"));

    let item = json!({
        "type": "code_interpreter_call",
        "id": "ci_call_1",
        "status": "completed",
        "container_id": "cntr_123",
        "code": "print(17 * 23)",
        "outputs": [{ "type": "logs", "logs": "391\n" }]
    });
    let item_str = item.to_string();
    let sse = format!(
        "event: response.created\ndata: {{\"type\":\"response.created\",\"response\":{{\"id\":\"resp_ci\"}}}}\n\n\
         event: response.code_interpreter_call.in_progress\ndata: {{\"type\":\"response.code_interpreter_call.in_progress\",\"output_index\":0,\"item_id\":\"ci_call_1\"}}\n\n\
         event: response.code_interpreter_call_code.delta\ndata: {{\"type\":\"response.code_interpreter_call_code.delta\",\"output_index\":0,\"item_id\":\"ci_call_1\",\"delta\":\"print(17 * 23)\"}}\n\n\
         event: response.code_interpreter_call.interpreting\ndata: {{\"type\":\"response.code_interpreter_call.interpreting\",\"output_index\":0,\"item_id\":\"ci_call_1\"}}\n\n\
         event: response.code_interpreter_call.completed\ndata: {{\"type\":\"response.code_interpreter_call.completed\",\"output_index\":0,\"item_id\":\"ci_call_1\"}}\n\n\
         event: response.output_item.done\ndata: {{\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{item_str}}}\n\n\
         event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_ci\",\"output\":[{item_str}]}}}}\n\n"
    );
    let client = Client::builder()
        .transport(Arc::new(DynamicTransport {
            captured: Arc::new(Mutex::new(Vec::new())),
            response_body: sse,
        }))
        .build()
        .unwrap();

    let (res, events) = collect_events(
        &client,
        Request::prompt(responses.clone(), "Compute 17 * 23")
            .tools([meta::code_interpreter(CodeInterpreterOptions::default())]),
    )
    .await;
    let calls: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ToolCall(tc) => Some(tc),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "ci_call_1");
    assert_eq!(calls[0].name, "code_interpreter");
    assert_eq!(calls[0].provider_executed, Some(true));
    assert_eq!(
        calls[0].input,
        json!({ "code": "print(17 * 23)", "container_id": "cntr_123" })
    );
    let results: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ToolResult(tr) => Some(tr),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0].result,
        ToolResultValue::Json {
            value: item.clone()
        }
    );

    let replay = client
        .compile_request(
            &Request::messages(
                responses,
                [
                    Message::user("Compute 17 * 23"),
                    Message::assistant(res.message),
                    Message::user("Add 9"),
                ],
            )
            .tools([meta::code_interpreter(CodeInterpreterOptions {
                container: Some(CodeInterpreterContainer::Id("cntr_123".into())),
            })]),
        )
        .unwrap();
    assert!(replay.body["input"].as_array().unwrap().contains(&item));
}

#[tokio::test]
async fn meta_recovers_terminal_image_output_and_replays_signed_handle() {
    for streamed in [false, true] {
        let item = r#"{"type":"image_generation_call","id":"ig_signed","status":"completed","result":"iVBORw0KGgo="}"#;
        let sse = if streamed {
            format!(
                "event: response.created\ndata: {{\"type\":\"response.created\",\"response\":{{\"id\":\"resp_image\"}}}}\n\n\
                 event: response.output_item.added\ndata: {{\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{item}}}\n\n\
                 event: response.output_item.done\ndata: {{\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{item}}}\n\n\
                 event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_image\",\"output\":[{item}]}}}}\n\n"
            )
        } else {
            format!(
                "event: response.created\ndata: {{\"type\":\"response.created\",\"response\":{{\"id\":\"resp_image\"}}}}\n\n\
                 event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_image\",\"output\":[{item}]}}}}\n\n"
            )
        };
        let client = Client::builder()
            .transport(Arc::new(DynamicTransport {
                captured: Arc::new(Mutex::new(Vec::new())),
                response_body: sse,
            }))
            .build()
            .unwrap();

        let model = meta::Meta::from_env()
            .api_key("fixture")
            .model("muse-image-1.0");
        let (res, events) = collect_events(&client, Request::prompt(model.clone(), "Draw")).await;
        let tool_results: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolResult(tr) => Some(tr),
                _ => None,
            })
            .collect();
        assert_eq!(tool_results.len(), 1);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, StreamEvent::Finish(_)))
                .count(),
            1
        );
        assert_eq!(
            tool_results[0].result,
            ToolResultValue::Content {
                value: vec![ToolResultContentPart::File {
                    uri: Some("data:image/png;base64,iVBORw0KGgo=".into()),
                    data: None,
                    mime: "image/png".into(),
                    filename: None,
                }]
            }
        );

        let replay = client
            .compile_request(&Request::messages(
                model,
                [
                    Message::user("Draw"),
                    Message::assistant(res.message),
                    Message::user("Edit"),
                ],
            ))
            .unwrap();
        let input = replay.body["input"].as_array().unwrap();
        assert!(input.contains(&json!({
            "type": "image_generation_call",
            "id": "ig_signed",
            "status": "completed",
            "result": null
        })));
    }
}

#[tokio::test]
async fn meta_rejects_malformed_base64_in_terminal_image_output() {
    let sse = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_invalid\",\"output\":[{\"type\":\"image_generation_call\",\"id\":\"ig_invalid\",\"result\":\"!not-base64!\"}]}}\n\n";
    let client = Client::builder()
        .transport(Arc::new(DynamicTransport {
            captured: Arc::new(Mutex::new(Vec::new())),
            response_body: sse.into(),
        }))
        .build()
        .unwrap();
    let model = meta::Meta::from_env()
        .api_key("fixture")
        .model("muse-image-1.0");
    let err = client
        .generate(Request::prompt(model, "Draw"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

// =============================================================================
// Recorded cassette conformance tests (21 / 21 Meta cassettes)
// =============================================================================

#[tokio::test]
async fn replays_all_meta_responses_and_chat_reasoning_cassettes() {
    let provider = meta::Meta::from_env().api_key("fixture");

    let cases: &[(&str, &str, Option<&str>)] = &[
        (
            "meta-responses/streams-text-with-default-reasoning",
            "responses",
            None,
        ),
        (
            "meta-responses/streams-text-with-minimal-reasoning",
            "responses",
            Some("minimal"),
        ),
        (
            "meta-responses/streams-text-with-low-reasoning",
            "responses",
            Some("low"),
        ),
        (
            "meta-responses/streams-text-with-medium-reasoning",
            "responses",
            Some("medium"),
        ),
        (
            "meta-responses/streams-text-with-high-reasoning",
            "responses",
            Some("high"),
        ),
        (
            "meta-responses/streams-text-with-xhigh-reasoning",
            "responses",
            Some("xhigh"),
        ),
        (
            "meta-responses/streams-text-with-max-reasoning",
            "responses",
            Some("max"),
        ),
        (
            "meta-chat/streams-text-with-default-reasoning",
            "chat-completions",
            None,
        ),
        (
            "meta-chat/streams-text-with-minimal-reasoning",
            "chat-completions",
            Some("minimal"),
        ),
        (
            "meta-chat/streams-text-with-low-reasoning",
            "chat-completions",
            Some("low"),
        ),
        (
            "meta-chat/streams-text-with-medium-reasoning",
            "chat-completions",
            Some("medium"),
        ),
        (
            "meta-chat/streams-text-with-high-reasoning",
            "chat-completions",
            Some("high"),
        ),
        (
            "meta-chat/streams-text-with-xhigh-reasoning",
            "chat-completions",
            Some("xhigh"),
        ),
        (
            "meta-chat/streams-text-with-max-reasoning",
            "chat-completions",
            Some("max"),
        ),
    ];

    for &(slug, api, effort) in cases {
        {
            let (client, transport) = client_for(slug);
            let model = provider
                .model_with("muse-spark-1.3", ModelDefinition::api(api))
                .unwrap();
            let mut req = Request::prompt(
                model,
                "What is 173 multiplied by 219? Reply with only the final integer.",
            )
            .max_tokens(1024);
            if let Some(e) = effort {
                req = req.reasoning(e);
                if api == "responses" && e == "high" {
                    req = req.provider_options(
                        opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                            .reasoning_summary("auto"),
                    );
                }
            }
            let (res, events) = collect_events(&client, req).await;
            assert_eq!(
                res.message.text().replace(',', "").trim(),
                "37887",
                "{slug}"
            );
            assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, StreamEvent::TextDelta(_)))
            );
            assert_usage(&res);
            assert!(
                res.usage
                    .as_ref()
                    .and_then(|u| u.reasoning_tokens)
                    .unwrap_or(0)
                    > 0,
                "{slug}"
            );
            if api == "chat-completions" {
                assert!(res.message.reasoning().is_empty(), "{slug}");
            } else {
                let has_encrypted = res.message.content.iter().any(|p| match p {
                    AssistantContentPart::Reasoning(r) => r
                        .native
                        .as_ref()
                        .and_then(|m| m.get("meta"))
                        .and_then(|m| m.get("reasoningEncryptedContent"))
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty()),
                    _ => false,
                });
                assert!(has_encrypted, "{slug}: expected encrypted reasoning");
            }
            transport.assert_exhausted();
        }
    }
}

#[tokio::test]
async fn replays_meta_responses_and_chat_tool_loop_cassettes() {
    let provider = meta::Meta::from_env().api_key("fixture");
    let weather = lookup_weather_tool("Look up the current weather for a city");
    let prompt = "Look up the current weather in Paris using lookup_weather before answering. After receiving the result, report Paris's weather in one short sentence.";

    for (slug, api) in [
        (
            "meta-responses/replays-encrypted-reasoning-through-a-tool-loop",
            "responses",
        ),
        (
            "meta-chat/continues-a-generated-tool-call",
            "chat-completions",
        ),
    ] {
        let (client, transport) = client_for(slug);
        let model = provider
            .model_with("muse-spark-1.3", ModelDefinition::api(api))
            .unwrap();
        let make_req = |messages: Vec<Message>| {
            Request::messages(model.clone(), messages)
                .tools([weather.clone()])
                .tool_choice(ToolChoice::auto())
                .reasoning(opencode_ai::ReasoningEffort::Low)
                .max_tokens(1024)
        };

        let m0 = vec![Message::user(prompt)];
        let (first, first_events) = collect_events(&client, make_req(m0.clone())).await;
        assert_eq!(first.finish.reason, FinishReason::ToolCalls, "{slug}");
        assert_eq!(first.message.tool_calls().len(), 1);
        assert_eq!(first.message.tool_calls()[0].name, "lookup_weather");
        assert_eq!(first.message.tool_calls()[0].input["city"], "Paris");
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
        let (second, _) = collect_events(&client, make_req(m1)).await;
        assert_eq!(second.finish.reason, FinishReason::Stop, "{slug}");
        assert!(second.message.tool_calls().is_empty());
        assert!(second.message.text().contains("Paris"));
        assert!(second.message.text().to_ascii_lowercase().contains("sunny"));
        assert_usage(&second);
        transport.assert_exhausted();
    }
}

#[tokio::test]
async fn replays_all_meta_messages_cassettes() {
    let provider = meta::Meta::from_env().api_key("fixture");
    let model = provider.messages("muse-spark-1.3");

    use opencode_ai::providers::anthropic::{AnthropicOptions, AnthropicThinking};
    for (slug, thinking) in [
        (
            "meta-messages/streams-text-with-adaptive-thinking",
            AnthropicThinking::adaptive().display("omitted"),
        ),
        (
            "meta-messages/streams-text-with-enabled-thinking",
            AnthropicThinking::enabled(1024).display("omitted"),
        ),
    ] {
        let (client, transport) = client_for(slug);
        let req = Request::prompt(
            model.clone(),
            "What is 173 multiplied by 219? Reply with only the final integer.",
        )
        .max_tokens(2048)
        .provider_options(AnthropicOptions::new().thinking(thinking))
        .reasoning(opencode_ai::ReasoningEffort::Low);

        let (res, events) = collect_events(&client, req).await;
        assert_eq!(
            res.message.text().replace(',', "").trim(),
            "37887",
            "{slug}"
        );
        assert_eq!(res.finish.reason, FinishReason::Stop, "{slug}");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::TextDelta(_)))
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, StreamEvent::Finish(_)))
                .count(),
            1
        );
        let has_redacted = res.message.content.iter().any(|p| match p {
            AssistantContentPart::Reasoning(r) => r
                .native
                .as_ref()
                .and_then(|m| m.get("meta"))
                .and_then(|m| m.get("redactedData"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty()),
            _ => false,
        });
        assert!(has_redacted, "{slug}: expected redactedData");
        assert!(
            res.usage
                .as_ref()
                .and_then(|u| u.reasoning_tokens)
                .unwrap_or(0)
                > 0,
            "{slug}"
        );
        transport.assert_exhausted();
    }

    // Encrypted thinking tool loop
    {
        let (client, transport) =
            client_for("meta-messages/replays-encrypted-thinking-through-a-tool-loop");
        let weather = lookup_weather_tool("Look up current weather");
        let prompt = "Look up the current weather in Paris using lookup_weather. After receiving the result, report Paris's weather in one short sentence.";
        let first_req = Request::prompt(model.clone(), prompt)
            .tools([weather.clone()])
            .tool_choice(ToolChoice::auto())
            .max_tokens(1024)
            .reasoning(opencode_ai::ReasoningEffort::Low);
        let (first, first_events) = collect_events(&client, first_req).await;
        assert_eq!(first.finish.reason, FinishReason::ToolCalls);
        assert_eq!(first.message.tool_calls().len(), 1);
        assert_eq!(first.message.tool_calls()[0].name, "lookup_weather");
        assert!(
            first_events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolInputDelta(_)))
        );

        let mut m1 = vec![
            Message::user(prompt),
            Message::assistant(first.message.clone()),
        ];
        for call in first.message.tool_calls() {
            m1.push(Message::tool(ToolResultPart::new(
                &call.id,
                &call.name,
                ToolResultValue::json(json!({ "condition": "sunny" })),
            )));
        }
        let next_req = Request::messages(model, m1)
            .tools([weather])
            .tool_choice(ToolChoice::None)
            .max_tokens(1024)
            .reasoning(opencode_ai::ReasoningEffort::Low);
        let (second, _) = collect_events(&client, next_req).await;
        assert!(second.message.text().to_ascii_lowercase().contains("sunny"));
        assert!(second.message.tool_calls().is_empty());
        assert_eq!(second.finish.reason, FinishReason::Stop);
        transport.assert_exhausted();
    }
}

#[tokio::test]
async fn replays_meta_search_grounded_responses_and_messages_cassettes() {
    let provider = meta::Meta::from_env().api_key("fixture");
    let prompt = "Use web search to find NASA's page identifying the first person to walk on the Moon. Answer in one sentence with a source citation.";

    for (slug, api) in [
        (
            "meta-search/searches-and-replays-grounded-responses",
            "responses",
        ),
        (
            "meta-search/searches-and-replays-grounded-messages",
            "messages",
        ),
    ] {
        let (client, transport) = client_for(slug);
        let model = provider
            .model_with("muse-spark-1.3", ModelDefinition::api(api))
            .unwrap();
        let make_req = |messages: Vec<Message>, with_search: bool| {
            let mut r = Request::messages(model.clone(), messages).max_tokens(2048);
            if with_search {
                r = r.tools([meta::web_search(WebSearchOptions::default())]);
            }
            if api == "responses" {
                r = r
                    .reasoning(opencode_ai::ReasoningEffort::Low)
                    .provider_options(
                        opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                            .include(["reasoning.encrypted_content", "web_search_call.results"]),
                    );
            } else {
                r = r.reasoning(opencode_ai::ReasoningEffort::Low);
            }
            r
        };

        let (first, first_events) =
            collect_events(&client, make_req(vec![Message::user(prompt)], true)).await;
        assert!(
            first
                .message
                .text()
                .to_ascii_lowercase()
                .contains("armstrong"),
            "{slug}"
        );
        assert!(first_events.iter().any(|e| matches!(
            e,
            StreamEvent::ToolCall(tc) if tc.provider_executed == Some(true) && tc.name == "web_search"
        )));
        assert_eq!(first.finish.reason, FinishReason::Stop, "{slug}");

        if api == "responses" {
            let has_annotations = first.message.content.iter().any(|p| match p {
                AssistantContentPart::Text(t) => t
                    .native
                    .as_ref()
                    .and_then(|m| m.get("meta"))
                    .and_then(|m| m.get("annotations"))
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .any(|a| a.get("type").and_then(Value::as_str) == Some("url_citation"))
                    }),
                _ => false,
            });
            assert!(has_annotations, "{slug}: expected url_citation annotations");
        }

        let (second, _) = collect_events(
            &client,
            make_req(
                vec![
                    Message::user(prompt),
                    Message::assistant(first.message),
                    Message::user(
                        "Using the information already found, reply with just that person's surname.",
                    ),
                ],
                false,
            ),
        )
        .await;
        assert!(
            second
                .message
                .text()
                .to_ascii_lowercase()
                .contains("armstrong"),
            "{slug}"
        );
        assert_eq!(second.finish.reason, FinishReason::Stop, "{slug}");
        transport.assert_exhausted();
    }
}

#[tokio::test]
async fn replays_meta_signed_image_handle_for_responses_edit() {
    let (client, transport) =
        client_for("meta-images/replays-a-signed-image-handle-for-a-responses-edit");
    let model = meta::Meta::from_env()
        .api_key("fixture")
        .model_with("muse-image-1.0", ModelDefinition::api("responses"))
        .unwrap();
    let tool = meta::image_generation(ImageGenerationOptions {
        size: Some("1024x1024".into()),
        output_format: None,
        reasoning_strength: Some("low".into()),
        enable_image_search: Some(false),
        enable_web_search: Some(false),
        enable_shell: Some(false),
    });

    let request = Request::prompt(
        model.clone(),
        "A simple flat black square centered on a plain white background. No text.",
    )
    .tools([tool.clone()])
    .max_tokens(4096);

    let compiled = client.compile_request(&request).unwrap();
    assert_eq!(compiled.body["tools"][0]["type"], json!("image_generation"));
    assert_eq!(compiled.body["tools"][0]["size"], json!("1024x1024"));
    assert_eq!(
        compiled.body["tools"][0]["reasoning_strength"],
        json!("low")
    );
    assert_eq!(compiled.body["tools"][0]["enable_web_search"], json!(false));

    let (first, first_events) = collect_events(&client, request.clone()).await;
    let image = first_events
        .iter()
        .find_map(|ev| match ev {
            StreamEvent::ToolResult(tr) if tr.name == "image_generation" => Some(tr),
            _ => None,
        })
        .expect("expected hosted image_generation tool-result");
    assert_eq!(image.provider_executed, Some(true));
    match &image.result {
        ToolResultValue::Content { value } => {
            assert_eq!(value.len(), 1);
            match &value[0] {
                ToolResultContentPart::File { mime, uri, .. } => {
                    assert_eq!(mime, "image/webp");
                    assert!(
                        uri.as_deref()
                            .is_some_and(|u| u.starts_with("data:image/webp;base64,"))
                    );
                }
                other => panic!("expected file content part, got {other:?}"),
            }
        }
        other => panic!("expected content tool result, got {other:?}"),
    }

    let next = Request::messages(
        model,
        [
            Message::user(
                "A simple flat black square centered on a plain white background. No text.",
            ),
            Message::assistant(first.message),
            Message::user("Change the square to blue. Keep the white background."),
        ],
    )
    .tools([tool])
    .max_tokens(4096);

    let replay = client.compile_request(&next).unwrap();
    let input = replay.body["input"].as_array().unwrap();
    assert!(input.contains(&json!({
        "type": "image_generation_call",
        "id": image.id,
        "status": "completed",
        "result": null
    })));
    assert!(
        !serde_json::to_string(&replay.body["input"])
            .unwrap()
            .contains("data:image")
    );

    let (second, second_events) = collect_events(&client, next).await;
    assert!(second_events.iter().any(|ev| matches!(
        ev,
        StreamEvent::ToolResult(tr)
            if tr.name == "image_generation" && tr.provider_executed == Some(true)
    )));
    assert_eq!(second.finish.reason, FinishReason::Stop);
    transport.assert_exhausted();
}
