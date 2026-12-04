//! Round-trips JSON the TypeScript package encoded through the Rust types.

use std::fs;
use std::path::{Path, PathBuf};

use opencode_ai::*;
use pretty_assertions::assert_eq;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ts").join(name);
    serde_json::from_str(&fs::read_to_string(&path).unwrap())
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn items(name: &str) -> Vec<Value> {
    match fixture(name) {
        Value::Array(items) => items,
        other => panic!("{name} is not an array: {other}"),
    }
}

/// Decodes `value` as `T` and checks it encodes back to the same JSON.
fn round_trip<T: Serialize + DeserializeOwned>(value: &Value) -> T {
    let decoded: T = serde_json::from_value(value.clone()).unwrap_or_else(|error| panic!("{error}: {value:#}"));
    assert_eq!(&serde_json::to_value(&decoded).unwrap(), value);
    decoded
}

fn streams() -> Vec<(PathBuf, Value)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ts/streams");
    let mut paths: Vec<_> = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    assert!(!paths.is_empty());
    paths
        .into_iter()
        .map(|path| {
            let value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            (path, value)
        })
        .collect()
}

#[test]
fn messages_round_trip() {
    let messages: Vec<Message> = items("messages.json").iter().map(round_trip).collect();
    assert!(matches!(messages.as_slice(), [Message::User(_), Message::Assistant(_), Message::Tool(_), ..]));
    for message in items("messages-extra.json") {
        round_trip::<Message>(&message);
    }
}

/// The TS JSON codec writes unset optional fields as `null`; they decode as unset.
#[test]
fn null_fields_decode_as_unset() {
    for (codec, plain) in items("messages.codec.json").iter().zip(items("messages.json")) {
        let codec: Message = serde_json::from_value(codec.clone()).unwrap();
        assert_eq!(serde_json::to_value(codec).unwrap(), plain);
    }
}

#[test]
fn content_parts_round_trip() {
    let parts: Vec<ContentPart> = items("parts.json").iter().map(round_trip).collect();
    let ContentPart::Compaction(failed) = &parts[2] else { panic!("expected a compaction part") };
    assert_eq!(failed.text, Some(None));
}

#[test]
fn tools_round_trip() {
    for tool in items("tools.json") {
        round_trip::<ToolEntry>(&tool);
    }
}

#[test]
fn errors_round_trip() {
    for reason in items("errors.json") {
        let reason: ErrorReason = round_trip(&reason);
        assert!(!AiError::from(reason).to_string().is_empty());
    }
}

#[test]
fn stream_events_round_trip() {
    for (path, stream) in streams() {
        let events: Vec<StreamEvent> = round_trip(&stream["events"]);
        assert!(
            matches!(events.last(), Some(StreamEvent::Finish { .. })),
            "{}: last event is not a finish",
            path.display()
        );
        let response: TextResponse = round_trip(&stream["result"]);
        assert_eq!(stream["result"]["message"]["role"], "assistant");
        assert!(!response.message.content.is_empty(), "{}", path.display());
    }
}

#[test]
fn standalone_parts_carry_their_tag() {
    let message =
        Message::tool(ToolResultPart::new("call_1", "get_weather", ToolResultValue::Json(json!({ "ok": true }))));
    assert_eq!(
        serde_json::to_value(&message).unwrap(),
        json!({
            "role": "tool",
            "content": [{ "type": "tool-result", "id": "call_1", "name": "get_weather", "result": { "type": "json", "value": { "ok": true } } }],
        })
    );

    let finish = StreamEvent::Finish {
        finish: FinishReason::Stop.into(),
        usage: Some(Usage { input_tokens: Some(3), cost: Some(0.0), ..Usage::default() }),
        message: Some(AssistantMessage::new(vec![AssistantContent::Text(TextPart::new("hi"))])),
        provider_metadata: None,
    };
    let encoded = serde_json::to_value(&finish).unwrap();
    assert_eq!(
        encoded,
        json!({
            "type": "finish",
            "reason": "stop",
            "usage": { "inputTokens": 3, "cost": 0 },
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "hi" }] },
        })
    );
    assert_eq!(serde_json::from_value::<StreamEvent>(encoded).unwrap(), finish);
    assert!(
        serde_json::from_value::<TextResponse>(
            json!({ "message": { "role": "user", "content": [] }, "finish": { "reason": "stop" } })
        )
        .is_err()
    );
}

#[test]
fn helpers_read_message_content() {
    let message = AssistantMessage::new(vec![
        AssistantContent::Reasoning(ReasoningPart::new("think")),
        AssistantContent::Text(TextPart::new("Hello, ")),
        AssistantContent::ToolCall(ToolCallPart::new("call_1", "get_weather", json!({ "city": "Paris" }))),
        AssistantContent::Text(TextPart::new("world")),
    ]);
    assert_eq!(message.text(), "Hello, world");
    assert_eq!(message.reasoning(), "think");
    assert_eq!(message.tool_calls().map(|call| call.name.as_str()).collect::<Vec<_>>(), ["get_weather"]);
    assert_eq!(Message::user("hi").text(), "hi");
    assert_eq!(
        Usage { output_tokens: Some(5), reasoning_tokens: Some(9), ..Usage::default() }.visible_output_tokens(),
        0
    );
    assert_eq!(serde_json::to_value(ReasoningEffort::HIGH).unwrap(), json!("high"));
}
