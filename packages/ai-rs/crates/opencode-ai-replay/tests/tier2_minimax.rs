//! Conformance & unit tests for MiniMax (Messages, Chat, Responses).
//!
//! Ports `packages/ai/test/provider/minimax.test.ts` and `minimax.recorded.test.ts`,
//! replaying all 9 MiniMax cassettes in place.

use std::sync::Arc;

use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::minimax;
use opencode_ai::transport::BoxFuture;
use opencode_ai::transport::{HttpRequest, HttpResponse, TransportError};
use opencode_ai::{
    AssistantContentPart, AuthSource, Client, FinishReason, Message, StreamEvent, TextRequest,
    TextResponse, ToolChoice, ToolDefinition, ToolResultPart, ToolResultValue, Transport,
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
// Unit tests (port of packages/ai/test/provider/minimax.test.ts)
// =============================================================================

#[test]
fn minimax_composes_messages_chat_and_responses_with_owned_endpoints() {
    let client = offline_client();
    let provider = minimax::MiniMax::from_env().api_key("fixture-key");
    assert_eq!(provider.model("MiniMax-M3").api().name(), "messages");

    for (model, expected_url, expect_version_header) in [
        (
            provider.model("MiniMax-M3"),
            "https://api.minimax.io/anthropic/v1/messages",
            true,
        ),
        (
            provider.chat("MiniMax-M3"),
            "https://api.minimax.io/v1/chat/completions",
            false,
        ),
        (
            provider.responses("MiniMax-M3"),
            "https://api.minimax.io/v1/responses",
            false,
        ),
    ] {
        assert_eq!(model.provider(), "minimax");
        assert_eq!(model.metadata_key(), "minimax");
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
            Some("Bearer fixture-key")
        );
        assert!(!compiled.http_request.headers.contains_key("x-api-key"));
        if expect_version_header {
            assert_eq!(
                compiled
                    .http_request
                    .headers
                    .get("anthropic-version")
                    .map(String::as_str),
                Some("2023-06-01")
            );
        }
    }
}

#[test]
fn minimax_honors_explicit_auth_and_custom_api_bases() {
    let client = offline_client();
    let model = minimax::MiniMax::from_env()
        .base_url("https://gateway.example/anthropic/v1")
        .auth(AuthSource::header("x-api-key", "gateway-key"))
        .model("custom-model");
    let compiled = client
        .compile_request(&TextRequest::prompt(model.clone(), "Hello"))
        .unwrap();
    assert_eq!(
        model.base_url(),
        Some("https://gateway.example/anthropic/v1")
    );
    assert_eq!(
        compiled.http_request.url,
        "https://gateway.example/anthropic/v1/messages"
    );
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("anthropic-version")
            .map(String::as_str),
        Some("2023-06-01")
    );
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("x-api-key")
            .map(String::as_str),
        Some("gateway-key")
    );
    assert!(!compiled.http_request.headers.contains_key("authorization"));
}

#[test]
fn minimax_keeps_thinking_controls_native_to_selected_api() {
    let client = offline_client();
    let provider = minimax::MiniMax::from_env().api_key("fixture");

    let messages = client
        .compile_request(
            &TextRequest::prompt(provider.model("MiniMax-M3"), "Hello").native(
                opencode_ai::providers::anthropic::AnthropicOptions::new()
                    .thinking(opencode_ai::providers::anthropic::AnthropicThinking::adaptive()),
            ),
        )
        .unwrap();
    assert_eq!(messages.body["thinking"], json!({ "type": "adaptive" }));
    assert!(messages.body.get("output_config").is_none());

    let chat = client
        .compile_request(
            &TextRequest::prompt(provider.chat("MiniMax-M3"), "Hello")
                .max_tokens(128)
                .native(
                    minimax::MiniMaxChatOptions::new()
                        .thinking(json!({ "type": "disabled" }))
                        .reasoning_split(false),
                ),
        )
        .unwrap();
    assert_eq!(chat.body["thinking"], json!({ "type": "disabled" }));
    assert_eq!(chat.body["reasoning_split"], false);
    assert_eq!(chat.body["max_completion_tokens"], 128);
    assert_eq!(
        chat.body["stream_options"],
        json!({ "include_usage": true })
    );
    assert!(chat.body.get("store").is_none());

    let responses = client
        .compile_request(
            &TextRequest::prompt(provider.responses("MiniMax-M3"), "Hello").native(
                opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                    .reasoning_effort(opencode_ai::ReasoningEffort::Minimal),
            ),
        )
        .unwrap();
    assert_eq!(responses.body["reasoning"], json!({ "effort": "minimal" }));
    assert!(responses.body.get("include").is_none());
}

// =============================================================================
// Recorded cassette conformance tests (9 / 9 MiniMax cassettes)
// =============================================================================

#[tokio::test]
async fn replays_all_minimax_text_cassettes() {
    type TextCase<'a> = (&'a str, &'a str, &'a str, Option<&'a str>, bool);
    let cases: &[TextCase<'_>] = &[
        (
            "minimax-messages/m3-streams-text-with-thinking-disabled",
            "messages",
            "MiniMax-M3",
            Some("messages-disabled"),
            false,
        ),
        (
            "minimax-messages/m3-streams-adaptive-thinking",
            "messages",
            "MiniMax-M3",
            Some("adaptive"),
            true,
        ),
        (
            "minimax-messages/m2-7-streams-default-thinking",
            "messages",
            "MiniMax-M2.7",
            None,
            true,
        ),
        (
            "minimax-chat/m3-streams-text-with-thinking-disabled",
            "chat-completions",
            "MiniMax-M3",
            Some("disabled"),
            false,
        ),
        (
            "minimax-responses/m3-streams-text-with-effort-none",
            "responses",
            "MiniMax-M3",
            Some("none"),
            false,
        ),
    ];

    for (slug, api, model_id, opt, expect_reasoning) in cases {
        let (client, transport) = client_for(slug);
        let provider = minimax::MiniMax::from_env().api_key("fixture");
        let mut def = ModelDefinition::api(*api);
        match opt {
            Some("adaptive") => {
                def = def.native(
                    opencode_ai::providers::anthropic::AnthropicOptions::new()
                        .thinking(opencode_ai::providers::anthropic::AnthropicThinking::adaptive()),
                );
            }
            Some("messages-disabled") => {
                def = def.native(
                    opencode_ai::providers::anthropic::AnthropicOptions::new()
                        .thinking(opencode_ai::providers::anthropic::AnthropicThinking::disabled()),
                );
            }
            Some("disabled") => {
                def = def.native(
                    minimax::MiniMaxChatOptions::new().thinking(json!({ "type": "disabled" })),
                );
            }
            Some("none") => {
                def = def.native(
                    opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                        .reasoning_effort(opencode_ai::ReasoningEffort::None),
                );
            }
            _ => {}
        }
        let model = provider.model_with(*model_id, def).unwrap();
        let (res, events) = collect_events(
            &client,
            TextRequest::prompt(
                model,
                "What is 173 multiplied by 219? Reply with only the final integer.",
            )
            .max_tokens(1536),
        )
        .await;
        assert_eq!(
            res.message.text().replace(',', "").trim(),
            "37887",
            "{slug}"
        );
        assert!(!res.message.text().contains("<think>"), "{slug}");
        assert_eq!(
            !res.message.reasoning().is_empty(),
            *expect_reasoning,
            "{slug}"
        );
        assert_eq!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::ReasoningDelta(_))),
            *expect_reasoning,
            "{slug}"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::TextDelta(_)))
        );
        assert_usage(&res);
        transport.assert_exhausted();
    }
}

#[tokio::test]
async fn replays_minimax_messages_named_tool_call() {
    let (client, transport) =
        client_for("minimax-messages/m3-generates-a-named-tool-call-with-default-thinking-off");
    let model = minimax::MiniMax::from_env()
        .api_key("fixture")
        .model("MiniMax-M3");
    let (res, events) = collect_events(
        &client,
        TextRequest::prompt(
            model,
            "Use get_weather to look up the current weather in Paris.",
        )
        .tools([paris_weather_tool()])
        .tool_choice(ToolChoice::tool("get_weather"))
        .max_tokens(512),
    )
    .await;
    assert_eq!(res.finish.reason, FinishReason::ToolCalls);
    assert_eq!(res.message.tool_calls().len(), 1);
    assert_eq!(res.message.tool_calls()[0].name, "get_weather");
    assert_eq!(res.message.tool_calls()[0].input["city"], "Paris");
    assert!(res.message.reasoning().is_empty());
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StreamEvent::ToolInputDelta(_)))
    );
    assert_usage(&res);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_all_minimax_tool_loop_cassettes() {
    let cases: &[(&str, &str, Option<&str>)] = &[
        (
            "minimax-messages/m3-continues-a-tool-loop-with-adaptive-thinking",
            "messages",
            Some("adaptive"),
        ),
        (
            "minimax-chat/m3-continues-a-tool-loop-with-default-thinking",
            "chat-completions",
            None,
        ),
        (
            "minimax-responses/m3-continues-a-tool-loop-with-effort-minimal",
            "responses",
            Some("minimal"),
        ),
    ];

    let prompt = "Look up the current weather in Paris using get_weather before answering. After receiving the result, report the weather in one short sentence.";

    for (slug, api, opt) in cases {
        let (client, transport) = client_for(slug);
        let provider = minimax::MiniMax::from_env().api_key("fixture");
        let mut def = ModelDefinition::api(*api);
        match opt {
            Some("adaptive") => {
                def = def.native(
                    opencode_ai::providers::anthropic::AnthropicOptions::new()
                        .thinking(opencode_ai::providers::anthropic::AnthropicThinking::adaptive()),
                );
            }
            Some("minimal") => {
                def = def.native(
                    opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                        .reasoning_effort(opencode_ai::ReasoningEffort::Minimal),
                );
            }
            _ => {}
        }
        let model = provider.model_with("MiniMax-M3", def).unwrap();

        let (first, first_events) = collect_events(
            &client,
            TextRequest::prompt(model.clone(), prompt)
                .tools([paris_weather_tool()])
                .tool_choice(ToolChoice::auto())
                .max_tokens(1536),
        )
        .await;
        assert_eq!(first.finish.reason, FinishReason::ToolCalls, "{slug}");
        assert_eq!(first.message.tool_calls().len(), 1);
        assert_eq!(first.message.tool_calls()[0].name, "get_weather");
        assert!(!first.message.reasoning().is_empty(), "{slug}");
        assert!(
            first_events
                .iter()
                .any(|e| matches!(e, StreamEvent::ReasoningDelta(_)))
        );
        assert_usage(&first);

        if *api == "chat-completions" {
            let has_details = first.message.content.iter().any(|p| match p {
                AssistantContentPart::Reasoning(r) => r
                    .native
                    .as_ref()
                    .and_then(|m| m.get("minimax"))
                    .and_then(|m| m.get("reasoningDetails"))
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty()),
                _ => false,
            });
            assert!(has_details, "{slug}: expected reasoningDetails in metadata");
        }

        let mut follow_up_msgs = vec![
            Message::user(prompt),
            Message::assistant(first.message.clone()),
        ];
        for call in first.message.tool_calls() {
            follow_up_msgs.push(Message::tool(ToolResultPart::new(
                &call.id,
                &call.name,
                ToolResultValue::json(json!({ "condition": "sunny", "temperature": "18C" })),
            )));
        }

        let (second, _) = collect_events(
            &client,
            TextRequest::messages(model, follow_up_msgs)
                .tools([paris_weather_tool()])
                .tool_choice(ToolChoice::None)
                .max_tokens(1536),
        )
        .await;
        assert_eq!(second.finish.reason, FinishReason::Stop, "{slug}");
        assert!(second.message.tool_calls().is_empty());
        assert!(second.message.text().contains("Paris"), "{slug}");
        assert!(
            second.message.text().to_ascii_lowercase().contains("sunny"),
            "{slug}"
        );
        assert_usage(&second);
        transport.assert_exhausted();
    }
}
