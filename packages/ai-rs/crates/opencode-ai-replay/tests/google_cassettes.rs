//! Cross-language conformance tests replaying all 14 Google Gemini, Interactions,
//! Vertex AI, PDF Gemini, and OpenCode Google cassettes from
//! `packages/ai/test/fixtures/recordings/` IN PLACE, byte for byte.

use std::path::PathBuf;
use std::sync::Arc;

use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::{google, google_vertex, opencode};
use opencode_ai::schema::options::ToolUpdateKind;
use opencode_ai::transport::HttpRequest;
use opencode_ai::{
    Capabilities, Client, FinishReason, MediaAsset, MediaPart, Message, StreamEvent, TextRequest,
    ToolCallPart, ToolChanges, ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultPart,
    ToolResultValue, Transport, UserContentPart,
};
use opencode_ai_replay::{CassetteTransport, ReplayOptions};
use serde_json::{Map, Value, json};

const VERIFICATION_CODE: &str = "ORCHID-7391";
const VERIFICATION_PDF_B64: &str = "JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvUmVzb3VyY2VzIDw8IC9Gb250IDw8IC9GMSA1IDAgUiA+PiA+PiAvQ29udGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA3NSA+PgpzdHJlYW0KQlQKL0YxIDE4IFRmCjcyIDcyMCBUZAooUERGIGNhc3NldHRlIHZlcmlmaWNhdGlvbiBjb2RlOiBPUkNISUQtNzM5MSkgVGoKRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzNjUgMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MzUKJSVFT0YK";

fn client_for(cassette: &str) -> (Client, CassetteTransport) {
    let transport =
        CassetteTransport::load(cassette, ReplayOptions::default()).expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    (client, transport)
}

fn schema_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(m) => m,
        _ => panic!("expected JSON object schema"),
    }
}

fn weather_tool() -> ToolDefinition {
    ToolDefinition::new(
        "get_weather",
        "Get current weather for a city.",
        schema_map(json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"],
            "additionalProperties": false
        })),
    )
}

fn forecast_tool() -> ToolDefinition {
    ToolDefinition::new(
        "get_forecast",
        "Get the weather forecast for a city.",
        schema_map(json!({
            "type": "object",
            "properties": { "city": { "type": "string" }, "days": { "type": "integer" } },
            "required": ["city", "days"],
            "additionalProperties": false
        })),
    )
}

fn lookup_weather_tool() -> ToolDefinition {
    ToolDefinition::new(
        "lookup_weather",
        "Look up the current weather for a city",
        schema_map(json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"]
        })),
    )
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
async fn replays_gemini_2_5_flash_image() {
    let (client, transport) = client_for("gemini/gemini-2-5-flash-image");
    let png_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ai/test/fixtures/media/restroom.png");
    let png_bytes = std::fs::read(&png_path).expect("restroom.png fixture exists");

    let model = google::Google::from_env()
        .api_key("fixture")
        .model("gemini-2.5-flash");

    let req = TextRequest::prompt_parts(
        model,
        [
            UserContentPart::from(
                "The image contains exactly three lowercase English words. Read them left to right and reply with only those words.",
            ),
            UserContentPart::Media(MediaPart::new(MediaAsset::from_bytes(png_bytes, "image/png"))),
        ],
    )
    .system("Read images carefully. Reply only with the visible text.")
    .max_tokens(160)
    .temperature(0.0);

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert_eq!(
        normalize_image_text(&res.message.text()),
        "jiggling restroom prison"
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_gemini_cache_reports_cached_content_token_count() {
    let (client, transport) =
        client_for("gemini-cache/reports-cachedcontenttokencount-on-identical-second-call");
    let large_system = "You are a concise, factual assistant. Answer precisely and avoid filler. Cite numbers when known. ".repeat(250);
    let model = google::Google::from_env()
        .api_key("fixture")
        .model("gemini-2.5-flash");

    let req = TextRequest::prompt(model, "Say hi.")
        .system(large_system)
        .max_tokens(16)
        .temperature(0.0);

    let first = client.generate(req.clone()).await.unwrap();
    assert_eq!(first.finish.reason, FinishReason::Stop);
    assert!(first.usage.is_some());

    let second = client.generate(req).await.unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    let second_usage = second.usage.expect("second call usage reported");
    assert!(second_usage.input_tokens.unwrap_or(0) > 0);
    assert!(second_usage.cache_read_input_tokens.is_some());
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_interactions_streams_text_and_reports_usage() {
    let (client, transport) = client_for("google-interactions/streams-text-and-reports-usage");
    let model = google::Google::from_env()
        .api_key("fixture")
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap();

    let req = TextRequest::prompt(model, "Reply with exactly one word: hello")
        .max_tokens(2048)
        .native(google::GoogleInteractionsOptions::default().thinking_level("low"));

    let mut stream = client.stream(req).await.unwrap();
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.unwrap());
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StreamEvent::TextDelta(_)))
    );
    let finishes: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::Finish(f) => Some(f),
            _ => None,
        })
        .collect();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].finish.reason, FinishReason::Stop);

    let usage = finishes[0].usage.as_ref().expect("usage reported");
    assert!(usage.input_tokens.unwrap_or(0) > 0);
    assert!(usage.context_tokens.unwrap_or(0) > 0);
    assert!(
        usage
            .native
            .as_ref()
            .and_then(|m| m.get("google"))
            .and_then(|g| g.get("total_input_tokens"))
            .and_then(Value::as_u64)
            .is_some()
    );

    let text: String = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::TextDelta(d) => Some(d.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text.trim().to_ascii_lowercase(), "hello");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_interactions_streams_reasoning_and_retains_thought_signatures() {
    let (client, transport) =
        client_for("google-interactions/streams-reasoning-and-retains-thought-signatures");
    let model = google::Google::from_env()
        .api_key("fixture")
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap();

    let req = TextRequest::prompt(
        model,
        "Find the smallest positive integer that leaves remainder 1 modulo 7, 2 modulo 9, and 3 modulo 11. Explain briefly.",
    )
    .max_tokens(4096)
    .reasoning(opencode_ai::ReasoningEffort::High)
    .native(
        opencode_ai::providers::google::GoogleInteractionsOptions::default()
            .thinking_summaries("auto"),
    );

    let mut stream = client.stream(req).await.unwrap();
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.unwrap());
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StreamEvent::ReasoningDelta(_)))
    );
    let has_sig = events.iter().any(|e| match e {
        StreamEvent::ReasoningEnd(end) => end
            .native
            .as_ref()
            .and_then(|m| m.get("google"))
            .and_then(|g| g.get("interactionSignature"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()),
        _ => false,
    });
    assert!(has_sig, "expected reasoning-end with interactionSignature");

    let res = opencode_ai::EventStream::new(Box::pin(futures_util::stream::iter(
        events.into_iter().map(Ok),
    )))
    .collect_response()
    .await
    .unwrap();
    assert!(!res.message.reasoning().is_empty());
    assert!(!res.message.text().is_empty());
    assert_eq!(res.finish.reason, FinishReason::Stop);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_interactions_stateless_tool_results_and_signatures() {
    let (client, transport) =
        client_for("google-interactions/replays-native-tool-results-and-signatures-statelessly");
    let model = google::Google::from_env()
        .api_key("fixture")
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap();
    let system =
        "Use get_weather for weather questions. Answer concisely after receiving the result.";

    let first_req = TextRequest::prompt(model.clone(), "What is the weather in Paris?")
        .system(system)
        .tools([weather_tool()])
        .tool_choice(ToolChoice::tool("get_weather"))
        .max_tokens(2048)
        .reasoning(opencode_ai::ReasoningEffort::Low)
        .native(
            opencode_ai::providers::google::GoogleInteractionsOptions::default()
                .thinking_summaries("auto"),
        );

    let first = client.generate(first_req).await.unwrap();
    assert_eq!(first.finish.reason, FinishReason::ToolCalls);
    let calls = first.message.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "get_weather");
    assert_eq!(calls[0].input, json!({ "city": "Paris" }));
    assert!(
        calls[0]
            .native
            .as_ref()
            .and_then(|m| m.get("google"))
            .and_then(|g| g.get("interactionSignature"))
            .and_then(Value::as_str)
            .is_some()
    );

    let second_req = TextRequest::messages(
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
    .tools([weather_tool()])
    .tool_choice(ToolChoice::none())
    .max_tokens(2048)
    .reasoning(opencode_ai::ReasoningEffort::Low)
    .native(
        opencode_ai::providers::google::GoogleInteractionsOptions::default()
            .thinking_summaries("auto"),
    );

    let second = client.generate(second_req).await.unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    assert!(second.message.tool_calls().is_empty());
    let text = second.message.text();
    assert!(text.to_ascii_lowercase().contains("sunny"), "got {text:?}");
    assert!(text.contains("22"), "got {text:?}");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_interactions_continues_with_previous_interaction_id() {
    let (client, transport) =
        client_for("google-interactions/continues-tool-results-with-previous-interaction-id");
    let model = google::Google::from_env()
        .api_key("fixture")
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap();
    let system =
        "Use get_weather for weather questions. Answer concisely after receiving the result.";

    let first_req = TextRequest::prompt(model.clone(), "What is the weather in Paris?")
        .system(system)
        .tools([weather_tool()])
        .tool_choice(ToolChoice::required())
        .max_tokens(2048)
        .native(
            google::GoogleInteractionsOptions::default()
                .thinking_level("low")
                .store(true),
        );

    let stream = client.stream(first_req).await.unwrap();
    let (first, first_events) = opencode_ai_replay::collect_stream_events(stream)
        .await
        .unwrap();
    let finish_native = first_events.iter().find_map(|ev| match ev {
        StreamEvent::Finish(f) => f.native.clone(),
        _ => None,
    });
    let interaction_id = finish_native
        .as_ref()
        .and_then(|m| m.get("google"))
        .and_then(|g| g.get("interactionId"))
        .and_then(Value::as_str)
        .expect("finish carries interactionId")
        .to_owned();
    let calls = first.message.tool_calls();
    assert_eq!(calls.len(), 1);

    let second_req = TextRequest::messages(
        model,
        [Message::tool(ToolResultPart::new(
            &calls[0].id,
            &calls[0].name,
            ToolResultValue::json(json!({ "temperature": 22, "condition": "sunny" })),
        ))],
    )
    .system(system)
    .tools([weather_tool()])
    .tool_choice(ToolChoice::none())
    .max_tokens(2048)
    .native(
        google::GoogleInteractionsOptions::default()
            .thinking_level("low")
            .previous_interaction_id(interaction_id.clone())
            .store(false),
    );

    let second = client.generate(second_req).await.unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    let text = second.message.text();
    assert!(text.to_ascii_lowercase().contains("sunny"), "got {text:?}");
    assert!(text.contains("22"), "got {text:?}");

    // Match the recorded cleanup DELETE request from TS.
    let mut delete_req = HttpRequest::new(
        "DELETE",
        format!("https://generativelanguage.googleapis.com/v1beta/interactions/{interaction_id}"),
    );
    delete_req.set_header("x-goog-api-key", "fixture");
    let _ = transport.send(delete_req).await.unwrap();

    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_interactions_system_and_tool_updates() {
    let (client, transport) = client_for(
        "google-interactions/sends-system-and-tool-updates-mid-tool-loop-and-at-the-next-user-turn",
    );
    let model = google::Google::from_env()
        .api_key("fixture")
        .model_with(
            "gemini-4-neon",
            ModelDefinition::api("interactions").capabilities(Capabilities {
                system_updates: Some(true),
                tool_updates: Some(vec![
                    ToolUpdateKind::Add,
                    ToolUpdateKind::Remove,
                    ToolUpdateKind::Replace,
                ]),
                ..Capabilities::default()
            }),
        )
        .unwrap();
    let system =
        "Use the weather tools for weather questions. Answer concisely after receiving a result.";

    let first_req = TextRequest::prompt(model.clone(), "What is the weather in Paris?")
        .system(system)
        .tools([weather_tool()])
        .tool_choice(ToolChoice::tool("get_weather"))
        .max_tokens(2048)
        .native(google::GoogleInteractionsOptions::default().thinking_level("low"));

    let first = client.generate(first_req).await.unwrap();
    let call = first.message.tool_calls()[0].clone();

    let loop_messages = vec![
        Message::user("What is the weather in Paris?"),
        Message::assistant(first.message.clone()),
        Message::tool(ToolResultPart::new(
            &call.id,
            &call.name,
            ToolResultValue::json(json!({ "temperature": 22, "condition": "sunny" })),
        )),
        Message::system("Reply only in French."),
        Message::tools(ToolChanges {
            add: vec![forecast_tool().into()],
            remove: vec!["get_weather".into()],
        }),
    ];
    let loop_req = TextRequest::messages(model.clone(), loop_messages.clone())
        .system(system)
        .tools([weather_tool()])
        .max_tokens(2048)
        .native(google::GoogleInteractionsOptions::default().thinking_level("low"));

    let compiled = client.compile_request(&loop_req).unwrap();
    let top_tools: Vec<&str> = compiled.body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(top_tools, vec!["get_weather"]);

    let second = client.generate(loop_req).await.unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    let second_text = second.message.text();
    assert!(second_text.contains("22"), "got {second_text:?}");
    let lower = second_text.to_ascii_lowercase();
    assert!(
        lower.contains("soleil") || lower.contains("ensoleill"),
        "expected French weather text, got {second_text:?}"
    );

    let mut third_messages = loop_messages;
    third_messages.push(Message::assistant(second.message));
    third_messages.push(Message::system("End every reply with ZEBRA-42."));
    third_messages.push(Message::user("And the forecast for the next 3 days?"));

    let third_req = TextRequest::messages(model, third_messages)
        .system(system)
        .tools([weather_tool()])
        .max_tokens(2048)
        .native(google::GoogleInteractionsOptions::default().thinking_level("low"));

    let third = client.generate(third_req).await.unwrap();
    let third_calls: Vec<&str> = third
        .message
        .tool_calls()
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(third_calls, vec!["get_forecast"]);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_vertex_streams_text() {
    let (client, transport) = client_for("google-vertex/streams-text");
    let model = google_vertex::GoogleVertex::builder()
        .api_key("fixture")
        .build()
        .gemini("gemini-3.5-flash")
        .unwrap();

    let res = client
        .generate(TextRequest::prompt(
            model,
            "Reply with exactly one word: hello",
        ))
        .await
        .unwrap();
    assert!(
        res.message.text().to_ascii_lowercase().contains("hello"),
        "got {:?}",
        res.message.text()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_vertex_calls_a_tool() {
    let (client, transport) = client_for("google-vertex/calls-a-tool");
    let model = google_vertex::GoogleVertex::builder()
        .api_key("fixture")
        .build()
        .gemini("gemini-3.5-flash")
        .unwrap();

    let res = client
        .generate(
            TextRequest::prompt(
                model,
                "What is the weather in Paris? Use the lookup_weather tool.",
            )
            .tools([lookup_weather_tool()]),
        )
        .await
        .unwrap();
    let calls = res.message.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "lookup_weather");
    assert_eq!(calls[0].input["city"], "Paris");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_vertex_continues_after_a_tool_result() {
    let (client, transport) = client_for("google-vertex/continues-after-a-tool-result");
    let model = google_vertex::GoogleVertex::builder()
        .api_key("fixture")
        .build()
        .gemini("gemini-3.5-flash")
        .unwrap();

    let res = client
        .generate(
            TextRequest::messages(
                model,
                [
                    Message::user("What is the weather in Paris?"),
                    Message::assistant(opencode_ai::AssistantMessage::new(vec![
                        opencode_ai::AssistantContentPart::ToolCall(ToolCallPart::new(
                            "call_paris_1",
                            "lookup_weather",
                            json!({ "city": "Paris" }),
                        )),
                    ])),
                    Message::tool(ToolResultPart::new(
                        "call_paris_1",
                        "lookup_weather",
                        ToolResultValue::text("18C, light rain"),
                    )),
                ],
            )
            .tools([lookup_weather_tool()]),
        )
        .await
        .unwrap();
    assert!(!res.message.text().is_empty());
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_pdf_gemini_user_input() {
    let (client, transport) = client_for("pdf/gemini-user-input");
    let model = google::Google::from_env()
        .api_key("fixture")
        .gemini("gemini-3.5-flash");

    let req = TextRequest::prompt_parts(
        model,
        [
            UserContentPart::Media(
                MediaPart::new(MediaAsset::from_base64(
                    VERIFICATION_PDF_B64,
                    "application/pdf",
                ))
                .filename("verification.pdf"),
            ),
            UserContentPart::from("Return only the verification code from the PDF."),
        ],
    )
    .max_tokens(256)
    .temperature(0.0);

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(
        res.message
            .text()
            .to_ascii_uppercase()
            .contains(VERIFICATION_CODE)
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_pdf_gemini_tool_result() {
    let (client, transport) = client_for("pdf/gemini-tool-result");
    let model = google::Google::from_env()
        .api_key("fixture")
        .gemini("gemini-3.5-flash");
    let read_pdf = ToolDefinition::new(
        "read_pdf",
        "Read the attached PDF.",
        schema_map(json!({
            "type": "object",
            "properties": { "path": { "type": "string" } },
            "required": ["path"],
            "additionalProperties": false
        })),
    );
    let system = "Call read_pdf exactly once with path verification.pdf, then reply only with the verification code from its PDF.";
    let prompt = "Use read_pdf with path verification.pdf and return the verification code.";

    let first = client
        .generate(
            TextRequest::prompt(model.clone(), prompt)
                .system(system)
                .tools([read_pdf.clone()])
                .max_tokens(256)
                .temperature(0.0),
        )
        .await
        .unwrap();
    let call = first.message.tool_calls()[0].clone();
    assert_eq!(call.name, "read_pdf");

    let second = client
        .generate(
            TextRequest::messages(
                model,
                [
                    Message::user(prompt),
                    Message::assistant(first.message.clone()),
                    Message::tool(ToolResultPart::new(
                        &call.id,
                        &call.name,
                        ToolResultValue::Content {
                            value: vec![
                                ToolResultContentPart::Text {
                                    text: "PDF read successfully".into(),
                                },
                                ToolResultContentPart::File {
                                    uri: Some(format!(
                                        "data:application/pdf;base64,{VERIFICATION_PDF_B64}"
                                    )),
                                    data: None,
                                    mime: "application/pdf".into(),
                                    filename: Some("verification.pdf".into()),
                                },
                            ],
                        },
                    )),
                ],
            )
            .system(system)
            .tools([read_pdf])
            .max_tokens(256)
            .temperature(0.0),
        )
        .await
        .unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    assert!(
        second
            .message
            .text()
            .to_ascii_uppercase()
            .contains(VERIFICATION_CODE)
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_opencode_answers_over_generate_content() {
    let (client, transport) = client_for("opencode/answers-over-generate-content");
    let model = opencode::OpenCode::from_env()
        .api_key("fixture")
        .model_with(
            "gemini-3.5-flash-lite",
            ModelDefinition::api("generate-content"),
        )
        .unwrap();

    let text = client
        .text(TextRequest::prompt(model, "Reply with exactly one word: hello").max_tokens(1024))
        .await
        .unwrap();
    assert!(text.to_ascii_lowercase().contains("hello"), "got {text:?}");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_opencode_answers_over_interactions() {
    let (client, transport) = client_for("opencode/answers-over-interactions");
    let model = opencode::OpenCode::from_env()
        .api_key("fixture")
        .model_with(
            "gemini-3.5-flash-lite",
            ModelDefinition::api("interactions"),
        )
        .unwrap();

    let text = client
        .text(TextRequest::prompt(model, "Reply with exactly one word: hello").max_tokens(1024))
        .await
        .unwrap();
    assert!(text.to_ascii_lowercase().contains("hello"), "got {text:?}");
    transport.assert_exhausted();
}
