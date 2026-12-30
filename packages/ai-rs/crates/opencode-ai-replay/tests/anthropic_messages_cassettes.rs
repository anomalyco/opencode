//! In-place cassette conformance tests for Anthropic Messages, Anthropic-compatible,
//! Anthropic PDF, Anthropic prompt caching, and OpenCode Messages routes.
//!
//! Every test replays the exact TypeScript recording from `packages/ai/test/fixtures/recordings/`
//! byte for byte. Any wire divergence (URL, method, headers, or canonical JSON body) fails
//! immediately.

use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::{anthropic, anthropic_compatible, opencode};
use opencode_ai::{
    CacheHint, CachePolicy, Client, FinishReason, MediaAsset, MediaPart, Message, SystemPart,
    TextRequest, ToolCallPart, ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultPart,
    ToolResultValue,
};
use opencode_ai_replay::{CassetteTransport, RedactOptions, ReplayOptions};
use serde_json::{Map, json};

const LARGE_CACHEABLE_SENTENCE: &str = "You are a concise, factual assistant. Answer precisely and avoid filler. Cite numbers when known. ";

const PDF_CODE: &str = "ORCHID-7391";
const PDF_BASE64: &str = "JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvUmVzb3VyY2VzIDw8IC9Gb250IDw8IC9GMSA1IDAgUiA+PiA+PiAvQ29udGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA3NSA+PgpzdHJlYW0KQlQKL0YxIDE4IFRmCjcyIDcyMCBUZAooUERGIGNhc3NldHRlIHZlcmlmaWNhdGlvbiBjb2RlOiBPUkNISUQtNzM5MSkgVGoKRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzNjUgMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MzUKJSVFT0YK";

fn large_cacheable_system() -> String {
    LARGE_CACHEABLE_SENTENCE.repeat(250)
}

fn anthropic_version_replay_options() -> ReplayOptions {
    ReplayOptions {
        redact: RedactOptions {
            allow_request_headers: vec!["anthropic-version".into()],
            ..RedactOptions::default()
        },
        ..ReplayOptions::default()
    }
}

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

fn restroom_png_base64() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ai/test/fixtures/media/restroom.png");
    let bytes = std::fs::read(&path).expect("restroom.png fixture exists");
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

#[tokio::test]
async fn replays_anthropic_opus_4_7_image_tool_result() {
    let (client, transport) = client_for(
        "anthropic-messages/anthropic-opus-4-7-image-tool-result",
        anthropic_version_replay_options(),
    );
    let model = anthropic::Anthropic::from_env()
        .api_key("fixture")
        .model("claude-opus-4-7");

    let image = restroom_png_base64();
    let schema: Map<String, serde_json::Value> = serde_json::from_value(json!({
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

    let req = TextRequest::messages(
        model,
        [
            Message::user("Use the read_screenshot tool, then reply with the words shown."),
            Message::assistant(opencode_ai::AssistantMessage::new(vec![
                opencode_ai::AssistantContentPart::ToolCall(ToolCallPart::new(
                    "call_screenshot_1",
                    "read_screenshot",
                    json!({}),
                )),
            ])),
            Message::tool(ToolResultPart::new(
                "call_screenshot_1",
                "read_screenshot",
                ToolResultValue::Content {
                    value: vec![
                        ToolResultContentPart::Text {
                            text: "Image read successfully".into(),
                        },
                        ToolResultContentPart::File {
                            uri: Some(format!("data:image/png;base64,{image}")),
                            data: None,
                            mime: "image/png".into(),
                            filename: None,
                        },
                    ],
                },
            )),
        ],
    )
    .system("Read images carefully. Reply only with the visible text, lowercase, no punctuation.")
    .tools([screenshot_tool])
    .cache(CachePolicy::None)
    .max_tokens(40);

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert_eq!(
        normalize_image_text(&res.message.text()),
        "jiggling restroom prison"
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_anthropic_cache_writes_then_reads_on_identical_second_call() {
    let (client, transport) = client_for(
        "anthropic-messages-cache/writes-then-reads-cache-control-on-identical-second-call",
        anthropic_version_replay_options(),
    );
    let model = anthropic::Anthropic::from_env()
        .api_key("fixture")
        .model("claude-haiku-4-5-20251001");

    let req = TextRequest::prompt(model, "Say hi.")
        .system_parts([SystemPart::new(large_cacheable_system()).cache(CacheHint::ephemeral())])
        .cache(CachePolicy::None)
        .max_tokens(16)
        .temperature(0.0);

    let first = client.generate(req.clone()).await.unwrap();
    assert_eq!(first.finish.reason, FinishReason::Stop);
    let second = client.generate(req).await.unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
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
async fn replays_anthropic_cache_keeps_long_tool_turn_inside_lookback() {
    let (client, transport) = client_for(
        "anthropic-messages-cache/keeps-a-long-tool-turn-inside-the-cache-lookback",
        anthropic_version_replay_options(),
    );
    let model = anthropic::Anthropic::from_env()
        .api_key("fixture")
        .model("claude-haiku-4-5-20251001");

    let schema: Map<String, serde_json::Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "index": { "type": "number" } },
        "required": ["index"],
        "additionalProperties": false
    }))
    .unwrap();
    let lookup = ToolDefinition::new("lookup", "Look up a fixture value.", schema);

    let mut long_tool_turn = vec![Message::user("Run the fixture lookups.")];
    for index in 0..11 {
        let id = format!("lookup_{index}");
        long_tool_turn.push(Message::assistant(opencode_ai::AssistantMessage::new(
            vec![opencode_ai::AssistantContentPart::ToolCall(
                ToolCallPart::new(&id, "lookup", json!({ "index": index })),
            )],
        )));
        long_tool_turn.push(Message::tool(ToolResultPart::new(
            &id,
            "lookup",
            ToolResultValue::text(format!("Fixture result {index}. ").repeat(80)),
        )));
    }

    let first_req = TextRequest::messages(model.clone(), long_tool_turn.clone())
        .system(large_cacheable_system())
        .tools([lookup.clone()])
        .max_tokens(16)
        .temperature(0.0);

    let first = client.generate(first_req).await.unwrap();
    let first_usage = first.usage.expect("usage");
    let first_cached = first_usage.cache_read_input_tokens.unwrap_or(0)
        + first_usage.cache_write_input_tokens.unwrap_or(0);
    assert!(first_cached > 0);

    let mut second_messages = long_tool_turn;
    second_messages.push(Message::assistant_text("The fixture lookups are complete."));
    second_messages.push(Message::user("Reply exactly: OK"));

    let second_req = TextRequest::messages(model, second_messages)
        .system(large_cacheable_system())
        .tools([lookup])
        .max_tokens(16)
        .temperature(0.0);

    let second = client.generate(second_req).await.unwrap();
    let second_usage = second.usage.expect("usage");
    assert!(second_usage.cache_read_input_tokens.unwrap_or(0) >= first_cached);
    assert!(second_usage.cache_write_input_tokens.unwrap_or(0) < first_cached);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_minimax_m3_anthropic_compatible_text_with_small_chunks() {
    let mut opts = anthropic_version_replay_options();
    opts.chunk_size = Some(7);
    let (client, transport) = client_for(
        "anthropic-compatible-messages/minimax-m3-anthropic-compatible-text",
        opts,
    );
    let model = anthropic_compatible::AnthropicCompatible::with_id(
        "minimax",
        "https://api.minimax.io/anthropic/v1",
    )
    .api_key("fixture")
    .model("MiniMax-M3");

    let req = TextRequest::prompt(model, "Reply exactly with: Hello!")
        .system("You are concise.")
        .cache(CachePolicy::None)
        .max_tokens(40)
        .temperature(0.0);

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert_eq!(res.message.text().trim(), "Hello!");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_minimax_m3_anthropic_compatible_tool_call() {
    let (client, transport) = client_for(
        "anthropic-compatible-messages/minimax-m3-anthropic-compatible-tool-call",
        anthropic_version_replay_options(),
    );
    let model = anthropic_compatible::AnthropicCompatible::with_id(
        "minimax",
        "https://api.minimax.io/anthropic/v1",
    )
    .api_key("fixture")
    .model("MiniMax-M3");

    let req = TextRequest::prompt(model, "Call get_weather with city exactly Paris.")
        .system("Call tools exactly as requested.")
        .tools([weather_tool()])
        .tool_choice(ToolChoice::tool("get_weather"))
        .cache(CachePolicy::None)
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
async fn replays_minimax_m3_anthropic_compatible_tool_loop() {
    let (client, transport) = client_for(
        "anthropic-compatible-messages/minimax-m3-anthropic-compatible-tool-loop",
        anthropic_version_replay_options(),
    );
    let model = anthropic_compatible::AnthropicCompatible::with_id(
        "minimax",
        "https://api.minimax.io/anthropic/v1",
    )
    .api_key("fixture")
    .model("MiniMax-M3");

    let sys = "Use the get_weather tool exactly once. After the tool result, reply exactly: Paris is sunny.";
    let first_req = TextRequest::prompt(model.clone(), "What is the weather in Paris?")
        .system(sys)
        .tools([weather_tool()])
        .cache(CachePolicy::None)
        .max_tokens(80)
        .temperature(0.0);

    let first = client.generate(first_req).await.unwrap();
    assert_eq!(first.finish.reason, FinishReason::ToolCalls);
    let calls = first.message.tool_calls();
    assert_eq!(calls.len(), 1);
    let call = calls[0];

    let second_req = TextRequest::messages(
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
    .system(sys)
    .tools([weather_tool()])
    .cache(CachePolicy::None)
    .max_tokens(80)
    .temperature(0.0);

    let second = client.generate(second_req).await.unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    assert!(second.message.text().contains("Paris is sunny"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_pdf_anthropic_user_input() {
    let (client, transport) = client_for("pdf/anthropic-user-input", ReplayOptions::default());
    let model = anthropic::Anthropic::from_env()
        .api_key("fixture")
        .model("claude-haiku-4-5-20251001");

    let req = TextRequest::messages(
        model,
        [Message::user_parts([
            MediaPart::new(MediaAsset::from_base64(PDF_BASE64, "application/pdf"))
                .filename("verification.pdf")
                .into(),
            "Return only the verification code from the PDF.".into(),
        ])],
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
async fn replays_pdf_anthropic_tool_result() {
    let (client, transport) = client_for("pdf/anthropic-tool-result", ReplayOptions::default());
    let model = anthropic::Anthropic::from_env()
        .api_key("fixture")
        .model("claude-haiku-4-5-20251001");

    let schema: Map<String, serde_json::Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    }))
    .unwrap();
    let read_pdf = ToolDefinition::new("read_pdf", "Read the attached PDF.", schema);

    let req = TextRequest::messages(
        model,
        [
            Message::user("Return only the verification code from the PDF."),
            Message::assistant(opencode_ai::AssistantMessage::new(vec![
                opencode_ai::AssistantContentPart::ToolCall(ToolCallPart::new(
                    "call_pdf_1",
                    "read_pdf",
                    json!({}),
                )),
            ])),
            Message::tool(ToolResultPart::new(
                "call_pdf_1",
                "read_pdf",
                ToolResultValue::Content {
                    value: vec![
                        ToolResultContentPart::Text {
                            text: "PDF read successfully".into(),
                        },
                        ToolResultContentPart::File {
                            uri: Some(format!("data:application/pdf;base64,{PDF_BASE64}")),
                            data: None,
                            mime: "application/pdf".into(),
                            filename: Some("verification.pdf".into()),
                        },
                    ],
                },
            )),
        ],
    )
    .system("Read the PDF returned by the tool and follow the user's response format exactly.")
    .tools([read_pdf])
    .cache(CachePolicy::None)
    .max_tokens(40)
    .temperature(0.0);

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(res.message.text().to_ascii_uppercase().contains(PDF_CODE));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_opencode_answers_over_messages() {
    let (client, transport) =
        client_for("opencode/answers-over-messages", ReplayOptions::default());
    let model = opencode::OpenCode::from_env()
        .api_key("fixture")
        .model_with("claude-haiku-5-5", ModelDefinition::api("messages"))
        .unwrap();

    let text = client
        .text(TextRequest::prompt(model, "Reply with exactly one word: hello").max_tokens(1024))
        .await
        .unwrap();
    assert!(text.to_ascii_lowercase().contains("hello"), "got {text:?}");
    transport.assert_exhausted();
}
