//! Unit/protocol tests porting all 28 scenarios from
//! `packages/ai/test/provider/google-interactions.test.ts` (one focused test per scenario),
//! plus unknown `native` pass-through.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use opencode_ai::providers::google::{self, GoogleInteractionsOptions, SafetySetting};
use opencode_ai::{
    AiErrorReason, AssistantContentPart, AssistantMessage, Capabilities, Client, FinishDetails,
    FinishReason, HttpRequest, HttpResponse, MediaAsset, MediaPart, Message, Model,
    ModelDefinition, ProviderProblem, Request, StreamEvent, ToolCallPart, ToolChanges,
    ToolDefinition, ToolResultPart, ToolResultValue, ToolUpdateKind, Transport, TransportError,
    UserContentPart,
};
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, Notify};

fn schema_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(m) => m,
        _ => panic!("expected object schema"),
    }
}

fn interactions_model() -> Model {
    google::Google::from_env()
        .base_url("https://generativelanguage.test/v1beta")
        .api_key("test")
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap()
}

fn updating_model() -> Model {
    google::Google::from_env()
        .base_url("https://generativelanguage.test/v1beta")
        .api_key("test")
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
        .unwrap()
}

fn define_tool(name: &str, desc: &str) -> ToolDefinition {
    ToolDefinition::new(name, desc, schema_map(json!({ "type": "object" })))
}

fn tool_changes(add: Vec<ToolDefinition>, remove: Vec<&str>) -> ToolChanges {
    ToolChanges {
        add: add.into_iter().map(Into::into).collect(),
        remove: remove.into_iter().map(str::to_owned).collect(),
    }
}

fn fn_json(t: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "name": t.name,
        "description": t.description,
        "parameters": t.input_schema
    })
}

fn ui(t: &str) -> Value {
    json!({ "type": "user_input", "content": [{ "type": "text", "text": t }] })
}

fn mo(t: &str) -> Value {
    json!({ "type": "model_output", "content": [{ "type": "text", "text": t }] })
}

fn read_call_msg() -> Message {
    Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
        ToolCallPart::new("call_1", "read", json!({ "path": "a.txt" })),
    )]))
}

fn read_result_msg() -> Message {
    Message::tool(ToolResultPart::new(
        "call_1",
        "read",
        ToolResultValue::json(json!({ "text": "contents" })),
    ))
}

fn sse_events(events: &[Value]) -> String {
    let mut out = String::new();
    for ev in events {
        out.push_str("data: ");
        out.push_str(&serde_json::to_string(ev).unwrap());
        out.push_str("\n\n");
    }
    out
}

fn start_text(idx: i64) -> Value {
    json!({ "event_type": "step.start", "index": idx, "step": { "type": "model_output" } })
}

fn text_delta(idx: i64, v: &str) -> Value {
    json!({ "event_type": "step.delta", "index": idx, "delta": { "type": "text", "text": v } })
}

fn checkpoint(tok: &str, usage: Option<Value>) -> Value {
    let mut m = json!({ "event_type": "interaction.status_update", "status": "in_progress", "continuation_token": tok });
    if let Some(u) = usage {
        m["usage"] = u;
    }
    m
}

fn completed(extra: Value) -> Value {
    let mut inter = json!({ "status": "completed" });
    if let (Some(dst), Some(src)) = (inter.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    json!({ "event_type": "interaction.completed", "interaction": inter })
}

fn continue_with(tok: &str) -> String {
    sse_events(&[completed(
        json!({ "status": "requires_continuation", "continuation_token": tok }),
    )])
}

fn continuation_request() -> Request {
    Request::prompt(interactions_model(), "Count.")
        .max_tokens(66000)
        .tools([define_tool("lookup", "Lookup")])
}

enum ScriptedResponse {
    Sse(String),
    Dropped { frames: String, message: String },
    HttpError { status: u16, body: String },
    HoldAfter { first: String, notify: Arc<Notify> },
}

struct ScriptedTransport {
    responses: Mutex<Vec<ScriptedResponse>>,
    bodies: Mutex<Vec<Value>>,
    hits: AtomicUsize,
}

impl ScriptedTransport {
    fn new(responses: Vec<ScriptedResponse>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses),
            bodies: Mutex::new(Vec::new()),
            hits: AtomicUsize::new(0),
        })
    }

    fn fixed_sse(body: String) -> Arc<Self> {
        Self::new(vec![ScriptedResponse::Sse(body)])
    }

    async fn bodies(&self) -> Vec<Value> {
        self.bodies.lock().await.clone()
    }
}

impl Transport for ScriptedTransport {
    fn send(
        &self,
        request: HttpRequest,
    ) -> opencode_ai::transport::BoxFuture<'_, std::result::Result<HttpResponse, TransportError>>
    {
        Box::pin(async move {
            let idx = self.hits.fetch_add(1, Ordering::SeqCst);
            if let Some(b) = &request.body
                && let Ok(val) = serde_json::from_slice::<Value>(b)
            {
                self.bodies.lock().await.push(val);
            }
            let mut guard = self.responses.lock().await;
            let resp = if idx < guard.len() {
                std::mem::replace(&mut guard[idx], ScriptedResponse::Sse(String::new()))
            } else {
                ScriptedResponse::Sse(String::new())
            };
            drop(guard);

            match resp {
                ScriptedResponse::HttpError { status, body } => {
                    let mut headers = BTreeMap::new();
                    headers.insert("content-type".into(), "application/json".into());
                    Ok(HttpResponse {
                        status,
                        headers,
                        body: Box::pin(futures_util::stream::once(
                            async move { Ok(Bytes::from(body)) },
                        )),
                    })
                }
                ScriptedResponse::Sse(text) => {
                    let mut headers = BTreeMap::new();
                    headers.insert("content-type".into(), "text/event-stream".into());
                    Ok(HttpResponse {
                        status: 200,
                        headers,
                        body: Box::pin(futures_util::stream::once(
                            async move { Ok(Bytes::from(text)) },
                        )),
                    })
                }
                ScriptedResponse::Dropped { frames, message } => {
                    let mut headers = BTreeMap::new();
                    headers.insert("content-type".into(), "text/event-stream".into());
                    Ok(HttpResponse {
                        status: 200,
                        headers,
                        body: Box::pin(futures_util::stream::iter(vec![
                            Ok(Bytes::from(frames)),
                            Err(TransportError::new(message)),
                        ])),
                    })
                }
                ScriptedResponse::HoldAfter { first, notify } => {
                    let mut headers = BTreeMap::new();
                    headers.insert("content-type".into(), "text/event-stream".into());
                    let s = futures_util::stream::unfold(
                        (Some(first), notify),
                        |(first, notify)| async move {
                            if let Some(chunk) = first {
                                return Some((Ok(Bytes::from(chunk)), (None, notify)));
                            }
                            notify.notify_waiters();
                            futures_util::future::pending::<()>().await;
                            None
                        },
                    );
                    Ok(HttpResponse {
                        status: 200,
                        headers,
                        body: Box::pin(s),
                    })
                }
            }
        })
    }
}

fn client_with(transport: Arc<dyn Transport>) -> Client {
    Client::builder().transport(transport).build().unwrap()
}

fn offline_client() -> Client {
    client_with(ScriptedTransport::new(Vec::new()))
}

// =============================================================================
// Request Encoding & Stream Decoding
// =============================================================================

#[tokio::test]
async fn sends_safety_settings_and_unknown_native_passthrough() {
    let transport = ScriptedTransport::fixed_sse(sse_events(&[completed(json!({}))]));
    let model = google::Google::from_env()
        .base_url("https://generativelanguage.test/v1beta")
        .api_key("test")
        .interactions("gemini-3.8-flash");

    client_with(transport.clone())
        .generate(
            Request::prompt(model, "Hi")
                .provider_options(GoogleInteractionsOptions::default().safety_settings([
                    SafetySetting::new("HARM_CATEGORY_HARASSMENT", "BLOCK_LOW_AND_ABOVE"),
                    SafetySetting::new("HARM_CATEGORY_HATE_SPEECH", "BLOCK_ONLY_HIGH"),
                ]))
                .http(opencode_ai::HttpOptions::default().body(json!({ "future_option": true }))),
        )
        .await
        .unwrap();
    let bodies = transport.bodies().await;
    assert_eq!(
        bodies[0]["safety_settings"],
        json!([
            { "type": "harassment", "threshold": "block_low_and_above" },
            { "type": "hate_speech", "threshold": "block_only_high" }
        ])
    );
    assert!(bodies[0].get("safetySettings").is_none());
    assert_eq!(bodies[0]["future_option"], true);
}

#[test]
fn lowers_docx_and_rejects_undocumented_office_mime() {
    let client = offline_client();
    let model = interactions_model();
    let docx = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
    let docm = "application/vnd.ms-word.document.macroenabled.12";

    let compiled = client
        .compile_request(&Request::prompt_parts(
            model.clone(),
            [UserContentPart::Media(MediaPart::new(
                MediaAsset::from_base64("UEsDBA==", docx),
            ))],
        ))
        .unwrap();
    assert_eq!(
        compiled.body["input"],
        json!([{ "type": "user_input", "content": [{ "type": "document", "mime_type": docx, "data": "UEsDBA==" }] }])
    );

    let err = client
        .compile_request(&Request::prompt_parts(
            model,
            [UserContentPart::Media(MediaPart::new(
                MediaAsset::from_base64("UEsDBA==", docm),
            ))],
        ))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert_eq!(
        err.message(),
        format!("Google Interactions does not support {docm} document input")
    );
}

#[test]
fn rejects_unsupported_sampling_parameters() {
    let err = offline_client()
        .compile_request(&Request::prompt(interactions_model(), "Hi").top_k(5))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
}

#[tokio::test]
async fn classifies_premature_eof_as_retryable_incomplete_stream() {
    let eof = sse_events(&[
        json!({ "event_type": "interaction.created", "interaction": { "id": "int_1" } }),
        start_text(0),
        text_delta(0, "Partial"),
    ]);
    let err = client_with(ScriptedTransport::fixed_sse(eof))
        .generate(Request::prompt(interactions_model(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    assert_eq!(err.message(), "The provider response ended unexpectedly.");
    assert_eq!(err.partial().unwrap().text, "Partial");
    assert!(err.is_retryable());
}

#[tokio::test]
async fn normalizes_completed_interaction_with_function_call_to_tool_calls() {
    let with_tool = sse_events(&[
        json!({ "event_type": "step.start", "index": 0, "step": { "type": "function_call", "id": "call_1", "name": "lookup", "arguments": { "query": "weather" } } }),
        json!({ "event_type": "step.stop", "index": 0 }),
        completed(json!({ "id": "int_1" })),
    ]);
    let res = client_with(ScriptedTransport::fixed_sse(with_tool))
        .generate(Request::prompt(interactions_model(), "Hi"))
        .await
        .unwrap();
    assert_eq!(
        res.finish,
        FinishDetails::new(FinishReason::ToolCalls).with_raw("completed")
    );
    assert_eq!(
        res.message.tool_calls()[0].input,
        json!({ "query": "weather" })
    );
}

#[tokio::test]
async fn discards_unclosed_tool_calls_at_interaction_completed() {
    let body = sse_events(&[
        json!({ "event_type": "step.start", "index": 0, "step": { "type": "function_call", "id": "call_1", "name": "lookup", "arguments": {} } }),
        json!({ "event_type": "step.delta", "index": 0, "delta": { "type": "arguments_delta", "arguments": "{\"query\":\"wea" } }),
        completed(json!({ "id": "int_1", "status": "incomplete" })),
    ]);
    let client = client_with(ScriptedTransport::fixed_sse(body));
    let mut stream = client
        .stream(Request::prompt(interactions_model(), "Hi"))
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.unwrap());
    }
    assert!(!events.iter().any(|e| matches!(
        e,
        StreamEvent::ToolInputEnd(_) | StreamEvent::ToolCall(_) | StreamEvent::ToolInputError(_)
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StreamEvent::Finish(f)
            if f.finish.reason == FinishReason::Length
                && f.finish.raw.as_deref() == Some("incomplete")
    )));
}

#[tokio::test]
async fn marks_malformed_and_unexpected_tool_failures_as_retryable_incomplete_streams() {
    for code in [
        "malformed_function_call",
        "malformed_tool_call",
        "unexpected_tool_call",
        "malformed_response",
    ] {
        let completed_ev = json!({
            "event_type": "interaction.completed",
            "interaction": { "status": "failed", "errors": [{ "code": code, "message": format!("Stopped: {code}") }] }
        });
        let err = client_with(ScriptedTransport::fixed_sse(sse_events(&[
            json!({ "event_type": "step.start", "index": 0, "step": { "type": "thought", "signature": "sig_1" } }),
            json!({ "event_type": "step.delta", "index": 0, "delta": { "type": "thought_summary", "content": { "type": "text", "text": "Planning" } } }),
            json!({ "event_type": "step.stop", "index": 0 }),
            completed_ev,
        ])))
        .generate(Request::prompt(interactions_model(), "Hi"))
        .await
        .unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::Provider {
                problem: ProviderProblem::IncompleteStream,
                ..
            }
        ));
        assert_eq!(err.partial().unwrap().text, "");
        assert!(err.is_retryable());
    }
}

#[tokio::test]
async fn keeps_deterministic_tool_and_image_rejections_non_retryable() {
    for code in [
        "missing_thought_signature",
        "too_many_tool_calls",
        "no_image",
    ] {
        let ev = json!({
            "event_type": "interaction.completed",
            "interaction": { "status": "failed", "errors": [{ "code": code, "message": format!("Rejected: {code}") }] }
        });
        let err = client_with(ScriptedTransport::fixed_sse(sse_events(&[ev])))
            .generate(Request::prompt(interactions_model(), "Hi"))
            .await
            .unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::InvalidOutput { route: Some(r), .. } if r == "google/interactions"
        ));
        assert!(!err.is_retryable());
    }
}

#[tokio::test]
async fn classifies_plain_string_and_bare_stream_errors() {
    let rl = client_with(ScriptedTransport::fixed_sse(sse_events(&[json!({
        "event_type": "error",
        "error": "Rate limit exceeded, too many requests"
    })])))
    .generate(Request::prompt(interactions_model(), "Hi"))
    .await
    .unwrap_err();
    assert!(matches!(rl.reason(), AiErrorReason::RateLimit { .. }));

    let ov = client_with(ScriptedTransport::fixed_sse(sse_events(&[json!({
        "event_type": "error",
        "error": "prompt is too long"
    })])))
    .generate(Request::prompt(interactions_model(), "Hi"))
    .await
    .unwrap_err();
    assert!(ov.is_context_overflow());

    let bare = client_with(ScriptedTransport::fixed_sse(sse_events(&[json!({
        "event_type": "error"
    })])))
    .generate(Request::prompt(interactions_model(), "Hi"))
    .await
    .unwrap_err();
    assert!(matches!(bare.reason(), AiErrorReason::Provider { .. }));
    assert_eq!(bare.message(), "Google Interactions stream error");
}

#[tokio::test]
async fn classifies_blocked_generations_as_non_retryable_content_filter() {
    for code in [
        "safety",
        "recitation",
        "prohibited_content",
        "spii",
        "blocklist",
        "image_safety",
        "image_prohibited_content",
        "image_recitation",
        "content_blocked",
    ] {
        let ev = json!({
            "event_type": "interaction.completed",
            "interaction": { "status": "failed", "errors": [{ "code": code, "message": format!("Blocked: {code}") }] }
        });
        let err = client_with(ScriptedTransport::fixed_sse(sse_events(&[ev])))
            .generate(Request::prompt(interactions_model(), "Hi"))
            .await
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::ContentFilter));
        assert!(!err.is_retryable());
    }
}

#[tokio::test]
async fn ignores_text_annotation_delta_and_rejects_unknown_delta_modalities() {
    let ann = sse_events(&[
        start_text(0),
        text_delta(0, "Hello "),
        json!({ "event_type": "step.delta", "index": 0, "delta": { "type": "text_annotation_delta", "annotations": [] } }),
        text_delta(0, "world."),
        json!({ "event_type": "step.stop", "index": 0 }),
        completed(json!({ "id": "int_ann" })),
    ]);
    let res = client_with(ScriptedTransport::fixed_sse(ann))
        .generate(Request::prompt(interactions_model(), "Hi"))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "Hello world.");

    let unknown_delta = sse_events(&[
        start_text(0),
        json!({ "event_type": "step.delta", "index": 0, "delta": { "type": "image", "mime_type": "image/png", "data": "AA==" } }),
    ]);
    let err = client_with(ScriptedTransport::fixed_sse(unknown_delta))
        .generate(Request::prompt(interactions_model(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    assert_eq!(err.message(), "Unsupported Interactions delta: image");
}

// =============================================================================
// System and Tool Updates (9 focused tests)
// =============================================================================

#[test]
fn sends_system_update_before_next_user_turn_as_system_input() {
    let client = offline_client();
    let before = client
        .compile_request(
            &Request::messages(
                updating_model(),
                [
                    Message::user("One."),
                    Message::assistant_text("Done."),
                    Message::system("Reply in French."),
                    Message::user("Two."),
                ],
            )
            .system("Be helpful."),
        )
        .unwrap();
    let after = client
        .compile_request(
            &Request::messages(
                updating_model(),
                [
                    Message::user("One."),
                    Message::assistant_text("Done."),
                    Message::user("Two."),
                    Message::system("Reply in French."),
                ],
            )
            .system("Be helpful."),
        )
        .unwrap();
    assert_eq!(before.body["system_instruction"], "Be helpful.");
    assert_eq!(
        before.body["input"],
        json!([
            ui("One."),
            mo("Done."),
            { "type": "system_input", "content": [{ "type": "text", "text": "Reply in French." }] },
            ui("Two.")
        ])
    );
    assert_eq!(after.body["input"], before.body["input"]);
}

#[test]
fn wraps_system_updates_and_folds_tools_without_capability() {
    let read = define_tool("read", "read tool");
    let edit = define_tool("edit", "edit tool");
    let write = define_tool("write", "write tool");
    let body = offline_client()
        .compile_request(
            &Request::messages(
                interactions_model(),
                [
                    Message::user("One."),
                    Message::assistant_text("Done."),
                    Message::system("Reply in French."),
                    Message::tools(tool_changes(vec![write.clone()], vec!["edit"])),
                    Message::user("Two."),
                ],
            )
            .tools([read.clone(), edit]),
        )
        .unwrap()
        .body;
    assert_eq!(
        body["input"],
        json!([
            ui("One."),
            mo("Done."),
            ui("<system-update>\nReply in French.\n</system-update>"),
            ui("Two.")
        ])
    );
    assert_eq!(body["tools"], json!([fn_json(&read), fn_json(&write)]));
}

#[test]
fn continues_tool_loop_after_placeholder_model_step_and_replays_identically() {
    let read = define_tool("read", "read tool");
    let history = vec![
        Message::user("Read a.txt."),
        read_call_msg(),
        read_result_msg(),
        Message::system("Reply in French."),
    ];
    let first = offline_client()
        .compile_request(
            &Request::messages(updating_model(), history.clone()).tools([read.clone()]),
        )
        .unwrap()
        .body;
    let mut expected = first["input"].as_array().unwrap().clone();
    assert_eq!(expected[3], mo("…"));
    assert_eq!(expected[5], ui("Continue."));

    let mut next_history = history;
    next_history.push(Message::assistant_text("Fini."));
    let replay = offline_client()
        .compile_request(&Request::messages(updating_model(), next_history).tools([read]))
        .unwrap()
        .body;
    expected.push(mo("Fini."));
    assert_eq!(replay["input"], Value::Array(expected));
}

#[test]
fn defers_update_between_tool_call_and_result_until_after_result() {
    let read = define_tool("read", "read tool");
    let body = offline_client()
        .compile_request(
            &Request::messages(
                updating_model(),
                [
                    Message::user("Read a.txt."),
                    read_call_msg(),
                    Message::system("Reply in French."),
                    read_result_msg(),
                ],
            )
            .tools([read]),
        )
        .unwrap()
        .body;
    assert_eq!(body["input"][2]["type"], "function_result");
    assert_eq!(body["input"][3], mo("…"));
    assert_eq!(body["input"][4]["type"], "system_input");
    assert_eq!(body["input"][5], ui("Continue."));
}

#[test]
fn merges_text_and_tool_updates_of_one_boundary_into_one_step() {
    let read = define_tool("read", "read tool");
    let edit = define_tool("edit", "edit tool");
    let write = define_tool("write", "write tool");
    let body = offline_client()
        .compile_request(
            &Request::messages(
                updating_model(),
                [
                    Message::user("One."),
                    read_call_msg(),
                    read_result_msg(),
                    Message::system("Reply in French."),
                    Message::tools(tool_changes(vec![write.clone()], vec!["edit"])),
                    Message::system("Be brief."),
                ],
            )
            .system("Be helpful.")
            .tools([read.clone(), edit.clone()]),
        )
        .unwrap()
        .body;
    assert_eq!(body["tools"], json!([fn_json(&read), fn_json(&edit)]));
    assert_eq!(
        body["input"][4],
        json!({
            "type": "system_input",
            "content": [{ "type": "text", "text": "Reply in French." }, { "type": "text", "text": "Be brief." }],
            "removed_tools": [{ "type": "function", "name": "edit" }],
            "added_tools": [fn_json(&write)]
        })
    );
}

#[test]
fn adds_removes_and_redefines_function_tools_while_top_level_tools_stay_frozen() {
    let read = define_tool("read", "read tool");
    let edit = define_tool("edit", "edit tool");
    let edit_v2 = define_tool("edit", "edit v2");
    let write = define_tool("write", "write tool");
    let body = offline_client()
        .compile_request(
            &Request::messages(
                updating_model(),
                [
                    Message::user("One."),
                    Message::assistant_text("A."),
                    Message::tools(tool_changes(vec![write.clone()], vec![])),
                    Message::user("Two."),
                    Message::assistant_text("B."),
                    Message::tools(tool_changes(vec![edit_v2.clone()], vec![])),
                    Message::tools(tool_changes(vec![], vec!["write"])),
                    Message::user("Three."),
                    Message::assistant_text("C."),
                    Message::tools(tool_changes(vec![read.clone()], vec!["read"])),
                    Message::tools(tool_changes(vec![], vec!["read"])),
                    Message::user("Four."),
                ],
            )
            .tools([read.clone(), edit.clone()]),
        )
        .unwrap()
        .body;
    assert_eq!(body["tools"], json!([fn_json(&read), fn_json(&edit)]));
    assert_eq!(
        body["input"][2],
        json!({ "type": "system_input", "added_tools": [fn_json(&write)] })
    );
    assert_eq!(
        body["input"][5],
        json!({
            "type": "system_input",
            "removed_tools": [{ "type": "function", "name": "edit" }, { "type": "function", "name": "write" }],
            "added_tools": [fn_json(&edit_v2)]
        })
    );
    assert_eq!(
        body["input"][8],
        json!({ "type": "system_input", "removed_tools": [{ "type": "function", "name": "read" }] })
    );
}

#[test]
fn readds_removed_tool_without_removing_it_again() {
    let read = define_tool("read", "read tool");
    let edit = define_tool("edit", "edit tool");
    let body = offline_client()
        .compile_request(
            &Request::messages(
                updating_model(),
                [
                    Message::user("One."),
                    Message::assistant_text("A."),
                    Message::tools(tool_changes(vec![], vec!["edit"])),
                    Message::user("Two."),
                    Message::assistant_text("B."),
                    Message::tools(tool_changes(vec![edit.clone()], vec![])),
                    Message::user("Three."),
                ],
            )
            .tools([read, edit.clone()]),
        )
        .unwrap()
        .body;
    assert_eq!(
        body["input"][5],
        json!({ "type": "system_input", "added_tools": [fn_json(&edit)] })
    );
}

#[test]
fn folds_tool_updates_without_system_updates_and_rejects_hosted_tools() {
    let read = define_tool("read", "read tool");
    let write = define_tool("write", "write tool");
    let tools_only = google::Google::from_env()
        .base_url("https://generativelanguage.test/v1beta")
        .api_key("test")
        .model_with(
            "gemini-4-neon",
            ModelDefinition::api("interactions").capabilities(Capabilities {
                tool_updates: Some(vec![
                    ToolUpdateKind::Add,
                    ToolUpdateKind::Remove,
                    ToolUpdateKind::Replace,
                ]),
                ..Capabilities::default()
            }),
        )
        .unwrap();
    let folded = offline_client()
        .compile_request(
            &Request::messages(
                tools_only,
                [
                    Message::user("One."),
                    Message::assistant_text("A."),
                    Message::tools(tool_changes(vec![write], vec![])),
                    Message::user("Two."),
                ],
            )
            .tools([read.clone()]),
        )
        .unwrap()
        .body;
    assert_eq!(folded["tools"].as_array().unwrap().len(), 2);

    let hosted = google::google_search(google::GoogleSearchOptions::default());
    let with_hosted = offline_client()
        .compile_request(
            &Request::messages(
                updating_model(),
                [
                    Message::user("One."),
                    Message::assistant_text("A."),
                    Message::tools(tool_changes(vec![hosted], vec![])),
                    Message::user("Two."),
                ],
            )
            .tools([read]),
        )
        .unwrap()
        .body;
    assert_eq!(with_hosted["tools"][1], json!({ "type": "google_search" }));
    assert_eq!(with_hosted["input"].as_array().unwrap().len(), 3);
}

#[test]
fn starts_previous_interaction_id_continuation_with_system_update() {
    let read = define_tool("read", "read tool");
    let body = offline_client()
        .compile_request(
            &Request::messages(
                updating_model(),
                [read_result_msg(), Message::system("Reply in French.")],
            )
            .tools([read])
            .provider_options(
                GoogleInteractionsOptions::default().previous_interaction_id("int_1"),
            ),
        )
        .unwrap()
        .body;
    assert_eq!(body["previous_interaction_id"], "int_1");
    assert_eq!(body["input"][1], mo("…"));
    assert_eq!(body["input"][2]["type"], "system_input");
    assert_eq!(body["input"][3], ui("Continue."));
}

// =============================================================================
// Multi-Hop Continuation & Reconnect (10 focused tests)
// =============================================================================

#[tokio::test]
async fn joins_two_hops_with_signatures_tool_calls_and_combined_usage() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(sse_events(&[
            json!({ "event_type": "step.start", "index": 0, "step": { "type": "thought", "summary": [{ "type": "text", "text": "Plan." }], "signature": "signed-thought" } }),
            json!({ "event_type": "step.stop", "index": 0 }),
            start_text(1),
            text_delta(1, "One"),
            checkpoint(
                "older-checkpoint",
                Some(json!({ "total_input_tokens": 7, "total_output_tokens": 1 })),
            ),
            text_delta(1, ", two"),
            completed(json!({
                "status": "requires_continuation",
                "continuation_token": "next-hop",
                "usage": { "total_input_tokens": 10, "total_cached_tokens": 3, "total_output_tokens": 3, "total_thought_tokens": 4, "total_tokens": 17 }
            })),
        ])),
        ScriptedResponse::Sse(sse_events(&[
            start_text(1),
            text_delta(1, ", three."),
            json!({ "event_type": "step.stop", "index": 1 }),
            json!({ "event_type": "step.start", "index": 2, "step": { "type": "function_call", "id": "call_1", "name": "lookup", "arguments": { "count": 3 } } }),
            json!({ "event_type": "step.delta", "index": 2, "delta": { "type": "thought_signature", "signature": "signed-tool" } }),
            json!({ "event_type": "step.stop", "index": 2 }),
            completed(json!({
                "id": "final-hop",
                "usage": { "total_input_tokens": 17, "total_cached_tokens": 10, "total_output_tokens": 4, "total_thought_tokens": 2, "total_tokens": 23 }
            })),
        ])),
    ]);
    let stream = client_with(transport.clone())
        .stream(continuation_request())
        .await
        .unwrap();
    let (res, events) = opencode_ai_replay::collect_stream_events(stream)
        .await
        .unwrap();
    let finish_native = events.iter().find_map(|ev| match ev {
        StreamEvent::Finish(f) => f.native.clone(),
        _ => None,
    });
    assert_eq!(res.message.text(), "One, two, three.");
    assert_eq!(res.message.reasoning(), "Plan.");
    assert_eq!(
        finish_native.as_ref().unwrap()["google"]["interactionId"],
        "final-hop"
    );
    let u = res.usage.unwrap();
    assert_eq!(u.input_tokens, Some(10));
    assert_eq!(u.output_tokens, Some(13));
    assert_eq!(u.reasoning_tokens, Some(6));
    assert_eq!(u.total_tokens, Some(23));
    assert_eq!(u.native.as_ref().unwrap()["google"]["requests"], 2);
    assert_eq!(
        transport.bodies().await[1]["continuation_token"],
        "next-hop"
    );
}

#[tokio::test]
async fn resumes_broken_connection_at_checkpoint_with_no_later_output() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Dropped {
            frames: sse_events(&[
                start_text(0),
                text_delta(0, "One"),
                checkpoint(
                    "resume",
                    Some(json!({ "total_input_tokens": 10, "total_output_tokens": 1 })),
                ),
                json!({ "event_type": "step.stop", "index": 0 }),
            ]),
            message: "connection reset".into(),
        },
        ScriptedResponse::Sse(sse_events(&[
            start_text(0),
            text_delta(0, ", two."),
            completed(json!({ "usage": { "total_input_tokens": 11, "total_output_tokens": 2 } })),
        ])),
    ]);
    let res = client_with(transport)
        .generate(continuation_request())
        .await
        .unwrap();
    assert_eq!(res.message.text(), "One, two.");
    assert_eq!(res.usage.unwrap().output_tokens, Some(3));
}

#[tokio::test]
async fn does_not_replay_visible_output_emitted_after_checkpoint() {
    let transport = ScriptedTransport::new(vec![ScriptedResponse::Sse(sse_events(&[
        start_text(0),
        text_delta(0, "One"),
        checkpoint("stale", None),
        text_delta(0, ", two"),
        checkpoint("stale", None),
    ]))]);
    let err = client_with(transport.clone())
        .generate(continuation_request())
        .await
        .unwrap_err();
    assert_eq!(transport.bodies().await.len(), 1);
    assert_eq!(err.partial().unwrap().text, "One, two");
    assert!(err.is_retryable());
}

#[tokio::test]
async fn does_not_resume_pending_tool_call_with_post_checkpoint_arguments() {
    let transport = ScriptedTransport::new(vec![ScriptedResponse::Sse(sse_events(&[
        json!({ "event_type": "step.start", "index": 0, "step": { "type": "function_call", "id": "call_1", "name": "lookup", "arguments": {} } }),
        checkpoint("stale", None),
        json!({ "event_type": "step.delta", "index": 0, "delta": { "type": "arguments_delta", "arguments": "{}" } }),
    ]))]);
    let err = client_with(transport.clone())
        .generate(continuation_request())
        .await
        .unwrap_err();
    assert_eq!(transport.bodies().await.len(), 1);
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
}

#[tokio::test]
async fn continues_from_stored_interaction_status_update() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(sse_events(&[
            json!({ "event_type": "interaction.status_update", "interaction_id": "hop-owner", "status": "requires_continuation", "continuation_token": "stored-token" }),
            completed(json!({ "status": "requires_continuation" })),
        ])),
        ScriptedResponse::Sse(sse_events(&[completed(json!({}))])),
    ]);
    client_with(transport.clone())
        .generate(
            continuation_request()
                .provider_options(GoogleInteractionsOptions::default().store(true)),
        )
        .await
        .unwrap();
    let bodies = transport.bodies().await;
    assert_eq!(bodies.len(), 2);
    assert!(bodies[1].get("input").is_none());
    assert_eq!(bodies[1]["previous_interaction_id"], "hop-owner");
    assert_eq!(bodies[1]["continuation_token"], "stored-token");
}

#[tokio::test]
async fn cancels_continued_response_without_reconnecting() {
    let notify = Arc::new(Notify::new());
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(continue_with("next-hop")),
        ScriptedResponse::HoldAfter {
            first: sse_events(&[checkpoint("resume", None)]),
            notify,
        },
    ]);
    let mut stream = client_with(transport.clone())
        .stream(continuation_request().include_raw(true))
        .await
        .unwrap();
    while let Some(ev) = stream.next().await {
        if let Ok(StreamEvent::Raw(r)) = ev
            && r.data["continuation_token"] == "resume"
        {
            break;
        }
    }
    drop(stream);
    assert_eq!(transport.bodies().await.len(), 2);
}

#[tokio::test]
async fn stops_when_completed_hop_returns_same_start_token() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(continue_with("repeat")),
        ScriptedResponse::Sse(continue_with("repeat")),
        ScriptedResponse::Sse(sse_events(&[completed(json!({}))])),
    ]);
    let err = client_with(transport.clone())
        .generate(continuation_request())
        .await
        .unwrap_err();
    assert_eq!(transport.bodies().await.len(), 2);
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
}

#[tokio::test]
async fn reconnects_three_times_without_progress_and_surfaces_last_disconnect() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(continue_with("repeat")),
        ScriptedResponse::Dropped {
            frames: String::new(),
            message: "first connection reset".into(),
        },
        ScriptedResponse::Sse(String::new()),
        ScriptedResponse::Dropped {
            frames: String::new(),
            message: "last connection reset".into(),
        },
        ScriptedResponse::Sse(String::new()),
        ScriptedResponse::Sse(sse_events(&[completed(json!({}))])),
    ]);
    let err = client_with(transport.clone())
        .generate(continuation_request())
        .await
        .unwrap_err();
    assert_eq!(transport.bodies().await.len(), 5);
    assert!(err.message().contains("last connection reset"));
    assert!(err.is_retryable());
}

#[tokio::test]
async fn resets_reconnect_budget_after_new_checkpoint() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(continue_with("first")),
        ScriptedResponse::Sse(String::new()),
        ScriptedResponse::Sse(String::new()),
        ScriptedResponse::Sse(String::new()),
        ScriptedResponse::Sse(sse_events(&[checkpoint("new", None)])),
        ScriptedResponse::Sse(String::new()),
        ScriptedResponse::Sse(String::new()),
        ScriptedResponse::Sse(String::new()),
        ScriptedResponse::Sse(sse_events(&[completed(json!({}))])),
    ]);
    let res = client_with(transport.clone())
        .generate(continuation_request())
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert_eq!(transport.bodies().await.len(), 9);
}

#[tokio::test]
async fn does_not_resume_when_continuation_gets_http_error() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(continue_with("next-hop")),
        ScriptedResponse::HttpError {
            status: 429,
            body: r#"{"error":{"message":"Too many requests"}}"#.into(),
        },
        ScriptedResponse::Sse(sse_events(&[completed(json!({}))])),
    ]);
    let err = client_with(transport.clone())
        .generate(continuation_request())
        .await
        .unwrap_err();
    assert_eq!(transport.bodies().await.len(), 2);
    assert!(matches!(err.reason(), AiErrorReason::RateLimit { .. }));
    assert_eq!(err.status(), Some(429));
}

#[test]
fn encodes_google_hosted_tools_and_rejects_unknown_native_tools() {
    let read = define_tool("read", "read tool");
    let body = offline_client()
        .compile_request(&Request::prompt(interactions_model(), "Hi").tools([
            read,
            google::google_search(google::GoogleSearchOptions::default()),
            google::url_context(),
            google::code_execution(),
        ]))
        .unwrap()
        .body;
    assert_eq!(
        body["tools"],
        json!([
            { "type": "function", "name": "read", "description": "read tool", "parameters": { "type": "object" } },
            { "type": "google_search" },
            { "type": "url_context" },
            { "type": "code_execution" },
        ])
    );

    let typed = offline_client()
        .compile_request(
            &Request::prompt(interactions_model(), "Hi").tools([google::google_search(
                google::GoogleSearchOptions::default()
                    .search_types(["web_search", "enterprise_web_search"]),
            )]),
        )
        .unwrap()
        .body;
    assert_eq!(
        typed["tools"],
        json!([{ "type": "google_search", "search_types": ["web_search", "enterprise_web_search"] }])
    );

    let unknown = ToolDefinition::hosted(
        "file_search",
        "Unknown.",
        "google",
        json!({ "type": "file_search" }),
    );
    let err = offline_client()
        .compile_request(&Request::prompt(interactions_model(), "Hi").tools([unknown]))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
}

#[tokio::test]
async fn decodes_and_replays_hosted_tool_steps_and_web_searches() {
    let transport = ScriptedTransport::new(vec![ScriptedResponse::Sse(sse_events(&[
        json!({ "event_type": "step.start", "index": 0, "step": { "type": "google_search_call", "id": "s1", "search_type": "web_search" } }),
        json!({ "event_type": "step.delta", "index": 0, "delta": { "type": "google_search_call", "arguments": { "queries": ["bun"] }, "signature": "sig_sc" } }),
        json!({ "event_type": "step.stop", "index": 0 }),
        json!({ "event_type": "step.start", "index": 1, "step": { "type": "google_search_result", "call_id": "s1" } }),
        json!({ "event_type": "step.delta", "index": 1, "delta": { "type": "google_search_result", "result": [{ "search_suggestions": "ok" }], "signature": "sig_sr" } }),
        json!({ "event_type": "step.stop", "index": 1 }),
        json!({ "event_type": "step.start", "index": 2, "step": { "type": "url_context_call", "id": "u1" } }),
        json!({ "event_type": "step.delta", "index": 2, "delta": { "type": "url_context_call", "arguments": { "urls": ["https://example.com"] } } }),
        json!({ "event_type": "step.stop", "index": 2 }),
        json!({ "event_type": "step.start", "index": 3, "step": { "type": "url_context_result", "call_id": "u1" } }),
        json!({ "event_type": "step.delta", "index": 3, "delta": { "type": "url_context_result", "is_error": true, "result": [{ "url": "https://example.com", "status": "error" }] } }),
        json!({ "event_type": "step.stop", "index": 3 }),
        json!({ "event_type": "step.start", "index": 4, "step": { "type": "code_execution_call", "id": "c1" } }),
        json!({ "event_type": "step.delta", "index": 4, "delta": { "type": "code_execution_call", "arguments": { "language": "python", "code": "print(4)" } } }),
        json!({ "event_type": "step.stop", "index": 4 }),
        json!({ "event_type": "step.start", "index": 5, "step": { "type": "code_execution_result", "call_id": "c1" } }),
        json!({ "event_type": "step.delta", "index": 5, "delta": { "type": "code_execution_result", "result": "4\n" } }),
        json!({ "event_type": "step.stop", "index": 5 }),
        json!({ "event_type": "step.start", "index": 6, "step": { "type": "model_output" } }),
        json!({ "event_type": "step.delta", "index": 6, "delta": { "type": "text", "text": "Done." } }),
        json!({ "event_type": "step.stop", "index": 6 }),
        json!({
            "event_type": "interaction.completed",
            "interaction": {
                "id": "int_1",
                "status": "completed",
                "usage": {
                    "total_input_tokens": 10,
                    "total_output_tokens": 5,
                    "total_tokens": 15,
                    "grounding_tool_count": [{ "type": "google_search", "count": 2 }]
                }
            }
        }),
    ]))]);

    let res = client_with(transport)
        .generate(Request::prompt(interactions_model(), "Go").tools([
            google::google_search(google::GoogleSearchOptions::default()),
            google::url_context(),
            google::code_execution(),
        ]))
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert_eq!(res.usage.as_ref().and_then(|u| u.web_searches), Some(2));

    let replay = offline_client()
        .compile_request(&Request::messages(
            interactions_model(),
            [
                Message::user("Go"),
                Message::Assistant(res.message),
                Message::user("Again"),
            ],
        ))
        .unwrap()
        .body;
    assert_eq!(
        replay["input"],
        json!([
            { "type": "user_input", "content": [{ "type": "text", "text": "Go" }] },
            { "type": "google_search_call", "id": "s1", "arguments": { "queries": ["bun"] }, "search_type": "web_search", "signature": "sig_sc" },
            { "type": "google_search_result", "call_id": "s1", "result": [{ "search_suggestions": "ok" }], "signature": "sig_sr" },
            { "type": "url_context_call", "id": "u1", "arguments": { "urls": ["https://example.com"] } },
            { "type": "url_context_result", "call_id": "u1", "result": [{ "url": "https://example.com", "status": "error" }], "is_error": true },
            { "type": "code_execution_call", "id": "c1", "arguments": { "language": "python", "code": "print(4)" } },
            { "type": "code_execution_result", "call_id": "c1", "result": "4\n" },
            { "type": "model_output", "content": [{ "type": "text", "text": "Done." }] },
            { "type": "user_input", "content": [{ "type": "text", "text": "Again" }] },
        ])
    );
}
