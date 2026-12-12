//! In-place cassette conformance tests for OpenAI Responses (HTTP + WebSocket), async tools,
//! prompt caching, hosted image generation, PDF input/tool-results, and OpenCode Responses.
//!
//! Every cassette in `packages/ai/test/fixtures/recordings/` is replayed in place without copying,
//! editing, or loosening matching rules.

use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use opencode_ai::providers::openai::{self, ImageGenerationOptions};
use opencode_ai::providers::opencode;
use opencode_ai::{
    AiErrorReason, AssistantContentPart, CachePolicy, Client, FinishReason, MediaAsset, MediaPart,
    Message, ModelDefinition, NetworkDelivery, NetworkRecovery, Request, RunOptions, StreamEvent,
    TextPart, ToolCallPart, ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultPart,
    ToolResultValue, UserContentPart, WebSocketConnector, WebSocketFallback, WebSocketFrame,
    WebSocketHandshake, WebSocketOptions, WebSocketPool, WebSocketPoolSettings,
};
use opencode_ai_replay::{
    CassetteTransport, CassetteWebSocketConnector, RedactOptions, ReplayOptions,
};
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

fn restroom_png_base64() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ai/test/fixtures/media/restroom.png");
    let bytes = std::fs::read(&path).expect("restroom.png exists");
    STANDARD.encode(bytes)
}

fn normalize_image_text(value: &str) -> String {
    value
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphabetic() || c.is_ascii_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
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

fn large_cacheable_system() -> String {
    "You are a concise, factual assistant. Answer precisely and avoid filler. Cite numbers when known. "
        .repeat(250)
}

const PDF_CODE: &str = "ORCHID-7391";
const PDF_BASE64: &str = "JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvUmVzb3VyY2VzIDw8IC9Gb250IDw8IC9GMSA1IDAgUiA+PiA+PiAvQ29udGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA3NSA+PgpzdHJlYW0KQlQKL0YxIDE4IFRmCjcyIDcyMCBUZAooUERGIGNhc3NldHRlIHZlcmlmaWNhdGlvbiBjb2RlOiBPUkNISUQtNzM5MSkgVGoKRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzNjUgMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MzUKJSVFT0YK";

// =============================================================================
// openai-responses/* (4/4)
// =============================================================================

#[tokio::test]
async fn replays_openai_responses_gpt_5_5_reasoning() {
    let (client, transport) = client_for("openai-responses/openai-responses-gpt-5-5-reasoning");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-5.5");

    let req = Request::prompt(model, "Think briefly, then reply exactly with: Hello!")
        .system("Show concise reasoning when the provider supports visible reasoning summaries.")
        .cache(CachePolicy::None)
        .max_tokens(120)
        .provider_options(
            opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                .reasoning_effort(opencode_ai::ReasoningEffort::Low)
                .reasoning_summary("auto"),
        );

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(
        res.message.text().trim() == "Hello!" || res.message.text().trim() == "Hello",
        "got {:?}",
        res.message.text()
    );
    assert!(
        res.usage
            .as_ref()
            .and_then(|u| u.reasoning_tokens)
            .unwrap_or(0)
            > 0
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_responses_gpt_5_5_reasoning_continuation() {
    let (client, transport) =
        client_for("openai-responses/openai-responses-gpt-5-5-reasoning-continuation");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-5.5");

    let first_req = Request::prompt(
        model.clone(),
        "Think briefly, then reply exactly with: Hello!",
    )
    .system("Show concise reasoning when the provider supports visible reasoning summaries.")
    .cache(CachePolicy::None)
    .max_tokens(120)
    .provider_options(
        opencode_ai::providers::openai::OpenAiResponsesOptions::default()
            .store(false)
            .include(["reasoning.encrypted_content"])
            .reasoning_effort(opencode_ai::ReasoningEffort::Low)
            .reasoning_summary("auto"),
    );

    let mut stream = client.stream(first_req).await.unwrap();
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.unwrap());
    }
    let reasoning_native = events
        .iter()
        .find_map(|ev| match ev {
            StreamEvent::ReasoningEnd(end) => end
                .native
                .as_ref()
                .filter(|m| m.get("openai").and_then(|o| o.get("itemId")).is_some())
                .cloned(),
            _ => None,
        })
        .expect("encrypted reasoning metadata");
    assert!(
        reasoning_native["openai"]["reasoningEncryptedContent"].is_string(),
        "expected encrypted content string"
    );

    let first = opencode_ai::EventStream::new(Box::pin(futures_util::stream::iter(
        events.into_iter().map(Ok),
    )))
    .collect_response()
    .await
    .unwrap();
    assert_eq!(first.finish.reason, FinishReason::Stop);
    assert!(first.message.text().trim().starts_with("Hello"));

    // Mirror TS golden scenario assistantMessageFromResponse (reasoning with native + plain text).
    let assistant_msg = Message::assistant_parts([
        AssistantContentPart::Reasoning(
            opencode_ai::ReasoningPart::new(first.message.reasoning()).native(reasoning_native),
        ),
        AssistantContentPart::Text(TextPart::new(first.message.text())),
    ]);

    let second_req = Request::messages(
        model,
        [
            Message::user("Think briefly, then reply exactly with: Hello!"),
            assistant_msg,
            Message::user("Now reply exactly with: Done."),
        ],
    )
    .cache(CachePolicy::None)
    .max_tokens(40)
    .provider_options(
        opencode_ai::providers::openai::OpenAiResponsesOptions::default()
            .store(false)
            .include(["reasoning.encrypted_content"])
            .reasoning_effort(opencode_ai::ReasoningEffort::Low)
            .reasoning_summary("auto"),
    );

    let second = client.generate(second_req).await.unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    assert!(
        second.message.text().trim() == "Done." || second.message.text().trim() == "Done",
        "got {:?}",
        second.message.text()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_responses_gpt_5_5_tool_loop() {
    let (client, transport) = client_for("openai-responses/openai-responses-gpt-5-5-tool-loop");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-5.5");
    let system = "Use the get_weather tool exactly once. After the tool result, reply exactly: Paris is sunny.";

    let first_req = Request::prompt(model.clone(), "What is the weather in Paris?")
        .system(system)
        .cache(CachePolicy::None)
        .max_tokens(80)
        .tools([weather_tool()]);

    let first = client.generate(first_req).await.unwrap();
    assert_eq!(first.finish.reason, FinishReason::ToolCalls);
    let calls = first.message.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "get_weather");
    assert_eq!(calls[0].input["city"], "Paris");

    let second_req = Request::messages(
        model,
        [
            Message::user("What is the weather in Paris?"),
            Message::assistant(first.message.clone()),
            Message::tool(ToolResultPart::new(
                &calls[0].id,
                &calls[0].name,
                ToolResultValue::json(json!({ "temperature": 22, "condition": "sunny" })),
            )),
        ],
    )
    .system(system)
    .cache(CachePolicy::None)
    .max_tokens(80)
    .tools([weather_tool()]);

    let second = client.generate(second_req).await.unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    assert!(
        second.message.text().trim().starts_with("Paris is sunny"),
        "got {:?}",
        second.message.text()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_responses_gpt_5_5_image_tool_result() {
    let (client, transport) =
        client_for("openai-responses/openai-responses-gpt-5-5-image-tool-result");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-5.5");
    let image = restroom_png_base64();
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    }))
    .unwrap();
    let screenshot_tool = ToolDefinition::new(
        "read_screenshot",
        "Capture a screenshot of the current screen.",
        schema,
    );

    let req = Request::messages(
        model,
        [
            Message::user("Use the read_screenshot tool, then reply with the words shown."),
            Message::assistant_parts([AssistantContentPart::ToolCall(ToolCallPart::new(
                "call_screenshot_1",
                "read_screenshot",
                json!({}),
            ))]),
            Message::tool(ToolResultPart::new(
                "call_screenshot_1",
                "read_screenshot",
                ToolResultValue::content([
                    ToolResultContentPart::Text {
                        text: "Image read successfully".into(),
                    },
                    ToolResultContentPart::File {
                        uri: Some(format!("data:image/png;base64,{image}")),
                        data: None,
                        mime: "image/png".into(),
                        filename: None,
                    },
                ]),
            )),
        ],
    )
    .system("Read images carefully. Reply only with the visible text, lowercase, no punctuation.")
    .cache(CachePolicy::None)
    .max_tokens(40)
    .tools([screenshot_tool]);

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert_eq!(
        normalize_image_text(&res.message.text()),
        "jiggling restroom prison"
    );
    transport.assert_exhausted();
}

// =============================================================================
// openai-responses-cache/* (2/2)
// =============================================================================

#[tokio::test]
async fn replays_openai_responses_cache_reports_cached_tokens() {
    let (client, transport) =
        client_for("openai-responses-cache/reports-cached-tokens-on-identical-second-call");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-4.1-mini");

    let req = Request::prompt(model, "Say hi.")
        .system(large_cacheable_system())
        .max_tokens(16)
        .temperature(0.0)
        .affinity("recorded-cache-test");

    let first = client.generate(req.clone()).await.unwrap();
    assert!(first.usage.is_some());

    let second = client.generate(req).await.unwrap();
    assert!(
        second
            .usage
            .as_ref()
            .and_then(|u| u.cache_read_input_tokens)
            .unwrap_or(0)
            > 0
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_responses_cache_gpt_6_2_sol() {
    let (client, transport) =
        client_for("openai-responses-cache/caches-the-system-prompt-on-gpt-6-2-sol");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-6.2-sol");

    let req = Request::prompt(model, "Say hi.")
        .system(large_cacheable_system())
        .max_tokens(64)
        .affinity("recorded-cache-test-gpt-6-2")
        .reasoning_effort(opencode_ai::ReasoningEffort::Low);

    let first = client.generate(req.clone()).await.unwrap();
    assert!(
        first
            .usage
            .as_ref()
            .and_then(|u| u.cache_write_input_tokens)
            .unwrap_or(0)
            > 1024
    );

    let second = client.generate(req).await.unwrap();
    assert!(
        second
            .usage
            .as_ref()
            .and_then(|u| u.cache_read_input_tokens)
            .unwrap_or(0)
            > 1024
    );
    transport.assert_exhausted();
}

// =============================================================================
// openai-responses-async-tools/* (4/4)
// =============================================================================

fn async_weather_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string" } },
        "required": ["city"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new(
        "get_weather",
        "Read a weather snapshot for a city. Slow: the result arrives later.",
        schema,
    )
    .is_async(true)
}

const ASYNC_SYSTEM: &str = "Start the weather lookup and answer the independent question without waiting for it. Use the weather result only once it arrives, and never invent it. While a lookup is running and you have nothing else to do, wait for it.";
const ASYNC_PROMPT: &str = "Check the weather for Paris. Meanwhile, list three essentials for any city trip, one line each.";
const ASYNC_RESULT: &str = "Paris: 22°C and clear";

fn async_request(model: opencode_ai::Model, messages: Vec<Message>) -> Request {
    Request::messages(model, messages)
        .system(ASYNC_SYSTEM)
        .tools([async_weather_tool()])
        .max_tokens(2048)
        .reasoning_effort(opencode_ai::ReasoningEffort::Low)
}

#[tokio::test]
async fn replays_async_tools_continues_past_running_call_and_uses_late_result() {
    let (client, transport) = client_for(
        "openai-responses-async-tools/continues-past-a-running-call-and-uses-its-late-result",
    );
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-6-luna");
    assert!(model.capabilities().async_tools());

    let first = client
        .generate(async_request(
            model.clone(),
            vec![Message::user(ASYNC_PROMPT)],
        ))
        .await
        .unwrap();
    let call = first
        .message
        .tool_calls()
        .into_iter()
        .find(|c| c.name == "get_weather")
        .expect("get_weather call")
        .clone();

    let mut history = vec![
        Message::user(ASYNC_PROMPT),
        Message::assistant(first.message.clone()),
        Message::tool(
            ToolResultPart::new(
                &call.id,
                &call.name,
                ToolResultValue::text("Started job 7. The lookup is still running."),
            )
            .running(true),
        ),
    ];

    let second = client
        .generate(async_request(model.clone(), history.clone()))
        .await
        .unwrap();
    assert!(second.message.tool_calls().is_empty());

    history.push(Message::assistant(second.message));
    history.push(Message::tool(ToolResultPart::new(
        &call.id,
        &call.name,
        ToolResultValue::text(ASYNC_RESULT),
    )));

    let final_res = client
        .generate(async_request(model, history))
        .await
        .unwrap();
    assert_eq!(final_res.finish.reason, FinishReason::Stop);
    assert!(final_res.message.text().contains("22"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_async_tools_history_with_running_call() {
    let (client, transport) =
        client_for("openai-responses-async-tools/replays-a-history-with-a-running-call");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-6-luna");

    let first = client
        .generate(async_request(
            model.clone(),
            vec![Message::user(ASYNC_PROMPT)],
        ))
        .await
        .unwrap();
    let call = first.message.tool_calls()[0].clone();
    let history = vec![
        Message::user(ASYNC_PROMPT),
        Message::assistant(first.message.clone()),
        Message::tool(
            ToolResultPart::new(
                &call.id,
                &call.name,
                ToolResultValue::text("Started job 7. The lookup is still running."),
            )
            .running(true),
        ),
    ];

    for _ in 0..2 {
        let res = client
            .generate(async_request(model.clone(), history.clone()))
            .await
            .unwrap();
        assert_ne!(res.finish.reason, FinishReason::Error);
    }

    let compiled = client
        .compile_request(&async_request(model, history))
        .unwrap();
    let input = compiled.body["input"].as_array().unwrap();
    assert!(
        input
            .iter()
            .any(|i| i["type"] == "function_call" && i["async"] == true)
    );
    assert!(!input.iter().any(|i| i["type"] == "function_call_output"));
    assert!(input.iter().any(|i| i["type"] == "additional_tools"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_async_tools_switches_mid_session_to_ordinary_model() {
    let (client, transport) = client_for(
        "openai-responses-async-tools/switches-mid-session-to-a-model-without-async-tools",
    );
    let provider = openai::OpenAi::from_env().api_key("fixture");
    let async_model = provider.model("gpt-6-luna");
    let ordinary = provider.model("gpt-5.6");
    assert!(!ordinary.capabilities().async_tools());

    let first = client
        .generate(async_request(
            async_model.clone(),
            vec![Message::user(ASYNC_PROMPT)],
        ))
        .await
        .unwrap();
    let call = first.message.tool_calls()[0].clone();
    let mut history = vec![
        Message::user(ASYNC_PROMPT),
        Message::assistant(first.message.clone()),
        Message::tool(
            ToolResultPart::new(
                &call.id,
                &call.name,
                ToolResultValue::text("Started job 7. The lookup is still running."),
            )
            .running(true),
        ),
    ];
    let second = client
        .generate(async_request(async_model, history.clone()))
        .await
        .unwrap();
    history.push(Message::assistant(second.message));
    history.push(Message::tool(ToolResultPart::new(
        &call.id,
        &call.name,
        ToolResultValue::text(ASYNC_RESULT),
    )));

    let switched = async_request(ordinary, history);
    let compiled = client.compile_request(&switched).unwrap();
    let body_json = serde_json::to_string(&compiled.body).unwrap();
    assert!(!body_json.contains("\"async\""));

    let final_res = client.generate(switched).await.unwrap();
    assert!(final_res.message.text().contains("22"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_async_tools_awaits_in_loop_like_any_tool() {
    let (client, transport) =
        client_for("openai-responses-async-tools/awaits-an-async-tool-in-ai-loop-like-any-tool");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-6-luna");

    let first_req = Request::prompt(model.clone(), "What's the weather in Paris? Use the tool.")
        .tools([async_weather_tool()])
        .max_tokens(2048)
        .reasoning_effort(opencode_ai::ReasoningEffort::Low);

    let first = client.generate(first_req).await.unwrap();
    let calls = first.message.tool_calls();
    assert!(!calls.is_empty());

    let mut history = vec![
        Message::user("What's the weather in Paris? Use the tool."),
        Message::assistant(first.message.clone()),
    ];
    for call in calls {
        history.push(Message::tool(ToolResultPart::new(
            &call.id,
            &call.name,
            ToolResultValue::text(ASYNC_RESULT),
        )));
    }

    let second = client
        .generate(
            Request::messages(model, history)
                .tools([async_weather_tool()])
                .max_tokens(2048)
                .reasoning_effort(opencode_ai::ReasoningEffort::Low),
        )
        .await
        .unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    assert!(second.message.text().contains("22"));
    transport.assert_exhausted();
}

// =============================================================================
// openai-responses-images/* (1/1)
// =============================================================================

#[tokio::test]
async fn replays_openai_responses_hosted_image_generation_and_edit() {
    let (client, transport) =
        client_for("openai-responses-images/generates-and-edits-an-image-with-the-hosted-tool");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-5-mini");
    let tools = [openai::image_generation(
        ImageGenerationOptions::new()
            .action("auto")
            .quality("low")
            .size("1024x1024")
            .output_format("jpeg")
            .output_compression(10)
            .partial_images(0),
    )];

    let initial = Message::user(
        "Generate a simple flat black triangle centered on a plain white background.",
    );
    let first = client
        .generate(
            Request::messages(model.clone(), [initial.clone()])
                .tools(tools.clone())
                .tool_choice(ToolChoice::tool("image_generation")),
        )
        .await
        .unwrap();

    let tr = first
        .message
        .content
        .iter()
        .find_map(|p| match p {
            AssistantContentPart::ToolResult(tr) => Some(tr),
            _ => None,
        })
        .expect("hosted image tool result");
    assert_eq!(tr.provider_executed, Some(true));
    match &tr.result {
        ToolResultValue::Content { value } => {
            assert_eq!(value.len(), 1);
            match &value[0] {
                ToolResultContentPart::File { uri, mime, .. } => {
                    assert_eq!(mime, "image/jpeg");
                    assert!(
                        uri.as_deref()
                            .is_some_and(|u| u.starts_with("data:image/jpeg;base64,"))
                    );
                }
                other => panic!("expected file content part, got {other:?}"),
            }
        }
        other => panic!("expected content tool result, got {other:?}"),
    }

    let edited = client
        .generate(
            Request::messages(
                model,
                [
                    initial,
                    Message::assistant(first.message),
                    Message::user("Now make the triangle blue."),
                ],
            )
            .tools(tools)
            .tool_choice(ToolChoice::tool("image_generation")),
        )
        .await
        .unwrap();
    assert!(edited.message.content.iter().any(|p| matches!(
        p,
        AssistantContentPart::ToolResult(ToolResultPart {
            result: ToolResultValue::Content { value },
            ..
        }) if matches!(value.first(), Some(ToolResultContentPart::File { .. }))
    )));
    transport.assert_exhausted();
}

// =============================================================================
// openai-responses-video/* (1/1)
// =============================================================================

#[tokio::test]
async fn replays_openai_responses_hosted_video_read_and_follow_up() {
    let (client, transport) = client_for(
        "openai-responses-video/reads-an-uploaded-video-and-replays-the-reads-in-a-follow-up",
    );
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-6.3-astra");
    let video = Message::user_parts([
        UserContentPart::Media(MediaPart::new(
            MediaAsset::from_provider_ref("openai", "file-FDnSyDSpr9NK2RWUs6wz1E")
                .media_type("video/mp4"),
        )),
        UserContentPart::Text(TextPart::new(
            "Which colors appear, and at what time does it change? Answer in one sentence.",
        )),
    ]);
    let first = client
        .generate(
            Request::messages(model.clone(), [video.clone()])
                .tools([openai::video_read()])
                .reasoning_effort(opencode_ai::ReasoningEffort::Low),
        )
        .await
        .unwrap();
    let reads = first
        .message
        .content
        .iter()
        .filter(|part| {
            matches!(part, AssistantContentPart::ToolResult(tr) if tr.name == "video_read" && tr.provider_executed == Some(true))
        })
        .count();
    assert!(reads >= 2);
    let text = first.message.text().to_lowercase();
    assert!(text.contains("red") && text.contains("blue"));

    let second = client
        .generate(
            Request::messages(
                model,
                [
                    video,
                    Message::assistant(first.message),
                    Message::user("What does the audio sound like? Answer in one sentence."),
                ],
            )
            .tools([openai::video_read()])
            .reasoning_effort(opencode_ai::ReasoningEffort::Low),
        )
        .await
        .unwrap();
    assert!(!second.message.text().is_empty());
    transport.assert_exhausted();
}
// =============================================================================
// openai-responses-persistent/* (1/1)
// =============================================================================

#[tokio::test]
async fn replays_openai_responses_persistent_reasoning_tool_call_and_follow_up() {
    let (client, transport) = client_for(
        "openai-responses-persistent/calls-a-function-tool-and-replays-the-timing-items-in-the-follow-up",
    );
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-6.3-astra");
    let get_weather = ToolDefinition::new(
        "get_weather",
        "Get the weather for a city.",
        serde_json::from_value::<Map<String, Value>>(json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"],
            "additionalProperties": false
        }))
        .unwrap(),
    );
    let persistent = || {
        openai::OpenAiResponsesOptions::default()
            .persistent_reasoning(openai::PersistentReasoning::new("24h"))
    };
    let question = Message::user(
        "What's the weather in Paris? Call get_weather, then answer in one short sentence.",
    );
    let first = client
        .generate(
            Request::messages(model.clone(), [question.clone()])
                .tools([get_weather.clone()])
                .provider_options(persistent()),
        )
        .await
        .unwrap();
    let deadline = first.message.content.iter().find_map(|part| match part {
        AssistantContentPart::ToolResult(ToolResultPart {
            name,
            result: ToolResultValue::Json { value },
            provider_executed: Some(true),
            ..
        }) if name == "reasoning_deadline" => Some(value.clone()),
        _ => None,
    });
    assert_eq!(deadline.unwrap()["reason"], "activated");
    let call = first
        .message
        .tool_calls()
        .into_iter()
        .find(|call| call.name == "get_weather")
        .cloned()
        .unwrap();
    assert_eq!(call.input, json!({ "city": "Paris" }));

    let second = client
        .generate(
            Request::messages(
                model,
                [
                    question,
                    Message::assistant(first.message),
                    Message::tool(ToolResultPart::new(
                        &call.id,
                        &call.name,
                        ToolResultValue::text("Sunny, 21C"),
                    )),
                ],
            )
            .tools([get_weather])
            .provider_options(persistent()),
        )
        .await
        .unwrap();
    assert!(second.message.text().contains("21"));
    transport.assert_exhausted();
} // =============================================================================
// openai-responses-websocket/* (3/3)
// =============================================================================

#[tokio::test]
async fn replays_openai_responses_websocket_continues_tool_call_over_one_socket() {
    let ws = CassetteWebSocketConnector::load(
        "openai-responses-websocket/continues-a-tool-call-over-one-socket",
        RedactOptions::default(),
    )
    .unwrap();
    let pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(Arc::new(ws.clone()))
            .fallback(WebSocketFallback::Never),
    )
    .unwrap();
    let client = Client::builder()
        .websocket_pool_arc(pool.clone())
        .build()
        .unwrap();

    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-5.5");
    let system = "Call get_weather once, then reply exactly: Paris is sunny.";
    let ws_opts = RunOptions::new().websocket(WebSocketOptions::session("ws-1"));

    let first_req = Request::prompt(model.clone(), "What is the weather in Paris?")
        .system(system)
        .tools([weather_tool()])
        .max_tokens(50)
        .cache(CachePolicy::None);
    let first = client
        .generate(first_req)
        .run_options(ws_opts.clone())
        .await
        .unwrap();
    let call = first.message.tool_calls()[0].clone();

    let second_req = Request::messages(
        model,
        [
            Message::user("What is the weather in Paris?"),
            Message::assistant(first.message.clone()),
            Message::tool(ToolResultPart::new(
                &call.id,
                &call.name,
                ToolResultValue::json(json!({ "temperature": 22, "condition": "sunny" })),
            )),
        ],
    )
    .system(system)
    .tools([weather_tool()])
    .max_tokens(50)
    .cache(CachePolicy::None);

    let second = client
        .generate(second_req)
        .run_options(ws_opts)
        .await
        .unwrap();
    assert_eq!(second.message.text(), "Paris is sunny.");
    pool.close_all().await;
    ws.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_responses_websocket_reconstructs_full_context_after_reconnect() {
    let ws = CassetteWebSocketConnector::load(
        "openai-responses-websocket/reconstructs-full-context-after-reconnect",
        RedactOptions::default(),
    )
    .unwrap();
    let pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(Arc::new(ws.clone()))
            .fallback(WebSocketFallback::Never),
    )
    .unwrap();
    let client = Client::builder()
        .websocket_pool_arc(pool.clone())
        .build()
        .unwrap();

    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-5.5");
    let system = "Follow the user's exact reply instruction.";
    let ws_opts = RunOptions::new().websocket(WebSocketOptions::session("ws-2"));

    let first = client
        .generate(
            Request::prompt(model.clone(), "Reply exactly: Alpha.")
                .system(system)
                .max_tokens(30)
                .cache(CachePolicy::None),
        )
        .run_options(ws_opts.clone())
        .await
        .unwrap();
    assert_eq!(first.message.text(), "Alpha.");

    pool.close("ws-2").await;

    let second = client
        .generate(
            Request::messages(
                model,
                [
                    Message::user("Reply exactly: Alpha."),
                    Message::assistant(first.message),
                    Message::user("Reply exactly: Beta."),
                ],
            )
            .system(system)
            .max_tokens(30)
            .cache(CachePolicy::None),
        )
        .run_options(ws_opts)
        .await
        .unwrap();
    assert_eq!(second.message.text(), "Beta.");
    pool.close_all().await;
    ws.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_responses_websocket_recovers_from_explicit_continuation_rejection() {
    use opencode_ai::transport::{WebSocketChannel, WsBoxFuture};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct SwapChannel {
        ws: CassetteWebSocketConnector,
        handshake: WebSocketHandshake,
        inner: Option<Box<dyn WebSocketChannel>>,
        swap_next: Arc<AtomicBool>,
        parked: Arc<std::sync::Mutex<Option<Box<dyn WebSocketChannel>>>>,
        park_on_close: bool,
    }

    impl WebSocketChannel for SwapChannel {
        fn send(&mut self, frame: WebSocketFrame) -> WsBoxFuture<'_, opencode_ai::Result<()>> {
            Box::pin(async move {
                if self.swap_next.swap(false, Ordering::SeqCst) {
                    if let Some(mut old) = self.inner.take() {
                        let _ = old.close().await;
                    }
                    self.inner = Some(self.ws.connect("ws-3", self.handshake.clone()).await?);
                    self.park_on_close = true;
                }
                self.inner.as_mut().unwrap().send(frame).await
            })
        }

        fn recv(&mut self) -> WsBoxFuture<'_, opencode_ai::Result<Option<WebSocketFrame>>> {
            self.inner.as_mut().unwrap().recv()
        }

        fn close(&mut self) -> WsBoxFuture<'_, opencode_ai::Result<()>> {
            Box::pin(async move {
                if self.park_on_close {
                    *self.parked.lock().unwrap() = self.inner.take();
                    return Ok(());
                }
                if let Some(mut ch) = self.inner.take() {
                    ch.close().await?;
                }
                Ok(())
            })
        }
    }

    struct SwapConnector {
        ws: CassetteWebSocketConnector,
        swap_next: Arc<AtomicBool>,
        parked: Arc<std::sync::Mutex<Option<Box<dyn WebSocketChannel>>>>,
    }

    impl WebSocketConnector for SwapConnector {
        fn connect(
            &self,
            session: &str,
            handshake: WebSocketHandshake,
        ) -> WsBoxFuture<'_, opencode_ai::Result<Box<dyn WebSocketChannel>>> {
            let ws = self.ws.clone();
            let swap_next = self.swap_next.clone();
            let parked = self.parked.clone();
            let session = session.to_owned();
            Box::pin(async move {
                let existing = parked.lock().unwrap().take();
                let inner = match existing {
                    Some(ch) => ch,
                    None => ws.connect(&session, handshake.clone()).await?,
                };
                Ok(Box::new(SwapChannel {
                    ws,
                    handshake,
                    inner: Some(inner),
                    swap_next,
                    parked,
                    park_on_close: false,
                }) as Box<dyn WebSocketChannel>)
            })
        }
    }

    let ws = CassetteWebSocketConnector::load(
        "openai-responses-websocket/recovers-from-explicit-continuation-rejection",
        RedactOptions::default(),
    )
    .unwrap();
    let swap_next = Arc::new(AtomicBool::new(false));
    let parked = Arc::new(std::sync::Mutex::new(None));
    let pool = WebSocketPool::new(
        WebSocketPoolSettings::new()
            .connector(Arc::new(SwapConnector {
                ws: ws.clone(),
                swap_next: swap_next.clone(),
                parked,
            }))
            .fallback(WebSocketFallback::Never),
    )
    .unwrap();
    let client = Client::builder()
        .websocket_pool_arc(pool.clone())
        .build()
        .unwrap();
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-5.5");
    let system = "Follow the user's exact reply instruction.";
    let ws_opts = RunOptions::new().websocket(WebSocketOptions::session("ws-3"));

    let req1 = Request::prompt(model.clone(), "Reply exactly: Ready.")
        .system(system)
        .max_tokens(30)
        .cache(CachePolicy::None);
    let first = client
        .generate(req1)
        .run_options(ws_opts.clone())
        .await
        .unwrap();
    assert_eq!(first.message.text(), "Ready.");

    // Simulate a server-side reconnect with a stale continuation checkpoint (same as TS `channel.reconnect(true)`).
    swap_next.store(true, Ordering::SeqCst);

    let req2 = Request::messages(
        model,
        [
            Message::user("Reply exactly: Ready."),
            Message::assistant(first.message),
            Message::user("Reply exactly: Recovered."),
        ],
    )
    .system(system)
    .max_tokens(30)
    .cache(CachePolicy::None);
    let rejected = client
        .generate(req2.clone())
        .run_options(ws_opts.clone())
        .await
        .unwrap_err();
    assert!(matches!(
        rejected.reason(),
        AiErrorReason::Network {
            delivery: Some(NetworkDelivery::Rejected),
            recovery: Some(NetworkRecovery::RetryFull),
            ..
        }
    ));

    let res2 = client.generate(req2).run_options(ws_opts).await.unwrap();
    assert_eq!(res2.message.text(), "Recovered.");
    pool.close_all().await;
    ws.assert_exhausted();
}

// =============================================================================
// pdf/openai-* (2/2)
// =============================================================================

#[tokio::test]
async fn replays_pdf_openai_user_input() {
    let (client, transport) = client_for("pdf/openai-user-input");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-4o-mini");

    let req = Request::prompt_parts(
        model,
        [
            UserContentPart::Media(
                MediaPart::new(MediaAsset::from_base64(PDF_BASE64, "application/pdf"))
                    .filename("verification.pdf"),
            ),
            UserContentPart::Text(TextPart::new(
                "Return only the verification code from the PDF.",
            )),
        ],
    )
    .cache(CachePolicy::None)
    .max_tokens(40)
    .temperature(0.0);

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(res.message.text().to_ascii_uppercase().contains(PDF_CODE));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_pdf_openai_tool_result() {
    let (client, transport) = client_for("pdf/openai-tool-result");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-4o-mini");

    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    }))
    .unwrap();
    let read_pdf = ToolDefinition::new("read_pdf", "Read the attached PDF.", schema);

    let req = Request::messages(
        model,
        [
            Message::user("Return only the verification code from the PDF."),
            Message::assistant_parts([AssistantContentPart::ToolCall(ToolCallPart::new(
                "call_pdf_1",
                "read_pdf",
                json!({}),
            ))]),
            Message::tool(ToolResultPart::new(
                "call_pdf_1",
                "read_pdf",
                ToolResultValue::content([
                    ToolResultContentPart::Text {
                        text: "PDF read successfully".into(),
                    },
                    ToolResultContentPart::File {
                        uri: Some(format!("data:application/pdf;base64,{PDF_BASE64}")),
                        data: None,
                        mime: "application/pdf".into(),
                        filename: Some("verification.pdf".into()),
                    },
                ]),
            )),
        ],
    )
    .system("Read the PDF returned by the tool and follow the user's response format exactly.")
    .cache(CachePolicy::None)
    .max_tokens(40)
    .temperature(0.0)
    .tools([read_pdf]);

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(res.message.text().to_ascii_uppercase().contains(PDF_CODE));
    transport.assert_exhausted();
}

// =============================================================================
// opencode/answers-over-responses (1/1)
// =============================================================================

#[tokio::test]
async fn replays_opencode_answers_over_responses() {
    let (client, transport) = client_for("opencode/answers-over-responses");
    let model = opencode::OpenCode::from_env()
        .api_key("fixture")
        .model_with("gpt-5-nano", ModelDefinition::api("responses"))
        .unwrap();

    let text = client
        .text(Request::prompt(model, "Reply with exactly one word: hello").max_tokens(1024))
        .await
        .unwrap();
    assert!(text.to_ascii_lowercase().contains("hello"), "got {text:?}");
    transport.assert_exhausted();
}
