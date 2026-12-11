//! Conformance & unit tests for MiniMax (Messages, Chat, Responses).
//!
//! Ports `packages/ai/test/provider/minimax.test.ts` and `minimax.recorded.test.ts`,
//! replaying all 9 MiniMax cassettes in place.

use std::sync::Arc;

use futures_util::StreamExt;
use opencode_ai::providers::minimax;
use opencode_ai::transport::BoxFuture;
use opencode_ai::{
    AssistantContentPart, AuthSource, Client, FinishReason, HttpRequest, HttpResponse, Message,
    ModelDefinition, Request, StreamEvent, TextResponse, ToolChoice, ToolDefinition,
    ToolResultPart, ToolResultValue, Transport, TransportError,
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

async fn collect_events(client: &Client, req: Request) -> (TextResponse, Vec<StreamEvent>) {
    let mut stream = client.stream(req).await.expect("stream opens");
    let mut events = Vec::new();
    let mut fold = opencode_ai::response::ResponseFold::new();
    while let Some(ev) = stream.next().await {
        let ev = ev.expect("stream event ok");
        fold.push(ev.clone());
        events.push(ev);
    }
    let response = fold.complete().expect("response finished");
    (response, events)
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
    let provider = minimax::provider().api_key("fixture-key");
    assert_eq!(provider.model("MiniMax-M3").api().name(), "messages");

    for (model, expected_url, expect_version_header) in [
        (
            provider.model("MiniMax-M3"),
            "https://api.minimax.io/anthropic/v1/messages",
            true,
        ),
        (
            minimax::chat_model(&provider, "MiniMax-M3"),
            "https://api.minimax.io/v1/chat/completions",
            false,
        ),
        (
            minimax::responses_model(&provider, "MiniMax-M3"),
            "https://api.minimax.io/v1/responses",
            false,
        ),
    ] {
        assert_eq!(model.provider(), "minimax");
        assert_eq!(model.metadata_key(), "minimax");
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
    let model = minimax::provider()
        .base_url("https://gateway.example/anthropic/v1")
        .auth(AuthSource::header("x-api-key", "gateway-key"))
        .model("custom-model");
    let compiled = client
        .compile_request(&Request::prompt(model.clone(), "Hello"))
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
    let provider = minimax::provider().api_key("fixture");

    let messages = client
        .compile_request(
            &Request::prompt(provider.model("MiniMax-M3"), "Hello")
                .native_entry("thinking", json!({ "type": "adaptive" })),
        )
        .unwrap();
    assert_eq!(messages.body["thinking"], json!({ "type": "adaptive" }));
    assert!(messages.body.get("output_config").is_none());

    let chat = client
        .compile_request(
            &Request::prompt(minimax::chat_model(&provider, "MiniMax-M3"), "Hello")
                .max_tokens(128)
                .native_entry("thinking", json!({ "type": "disabled" }))
                .native_entry("reasoningSplit", false),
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
            &Request::prompt(minimax::responses_model(&provider, "MiniMax-M3"), "Hello")
                .native_entry("reasoningEffort", "minimal"),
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
    type TextCase<'a> = (&'a str, &'a str, &'a str, Option<(&'a str, Value)>, bool);
    let cases: &[TextCase<'_>] = &[
        (
            "minimax-messages/m3-streams-text-with-thinking-disabled",
            "messages",
            "MiniMax-M3",
            Some(("thinking", json!({ "type": "disabled" }))),
            false,
        ),
        (
            "minimax-messages/m3-streams-adaptive-thinking",
            "messages",
            "MiniMax-M3",
            Some(("thinking", json!({ "type": "adaptive" }))),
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
            Some(("thinking", json!({ "type": "disabled" }))),
            false,
        ),
        (
            "minimax-responses/m3-streams-text-with-effort-none",
            "responses",
            "MiniMax-M3",
            Some(("reasoningEffort", json!("none"))),
            false,
        ),
    ];

    for (slug, api, model_id, opt, expect_reasoning) in cases {
        let (client, transport) = client_for(slug);
        let mut provider = minimax::provider().api_key("fixture");
        if let Some((k, v)) = opt {
            provider = provider.native_default(*k, v.clone());
        }
        let model = provider
            .model_with(*model_id, ModelDefinition::api(*api))
            .unwrap();
        let (res, events) = collect_events(
            &client,
            Request::prompt(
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
    let model = minimax::provider().api_key("fixture").model("MiniMax-M3");
    let (res, events) = collect_events(
        &client,
        Request::prompt(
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
    type LoopCase<'a> = (&'a str, &'a str, Option<(&'a str, Value)>);
    let cases: &[LoopCase<'_>] = &[
        (
            "minimax-messages/m3-continues-a-tool-loop-with-adaptive-thinking",
            "messages",
            Some(("thinking", json!({ "type": "adaptive" }))),
        ),
        (
            "minimax-chat/m3-continues-a-tool-loop-with-default-thinking",
            "chat-completions",
            None,
        ),
        (
            "minimax-responses/m3-continues-a-tool-loop-with-effort-minimal",
            "responses",
            Some(("reasoningEffort", json!("minimal"))),
        ),
    ];

    let prompt = "Look up the current weather in Paris using get_weather before answering. After receiving the result, report the weather in one short sentence.";

    for (slug, api, opt) in cases {
        let (client, transport) = client_for(slug);
        let mut provider = minimax::provider().api_key("fixture");
        if let Some((k, v)) = opt {
            provider = provider.native_default(*k, v.clone());
        }
        let model = provider
            .model_with("MiniMax-M3", ModelDefinition::api(*api))
            .unwrap();

        let (first, first_events) = collect_events(
            &client,
            Request::prompt(model.clone(), prompt)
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
            Request::messages(model, follow_up_msgs)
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
