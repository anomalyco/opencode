//! Full port of `packages/ai/test/provider/anthropic-threads.test.ts` (PR #69032).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_util::StreamExt;
use opencode_ai::apis;
use opencode_ai::protocols::anthropic_threads;
use opencode_ai::providers::anthropic;
use opencode_ai::{
    AssistantContentPart, AssistantMessage, AuthSource, Capabilities, Client, HttpRequest,
    HttpResponse, MemoryContinuation, Message, Model, Provider, Request, RunOptions, ToolChoice,
    ToolDefinition, ToolResultPart, ToolResultValue, Transport, TransportError,
};
use serde_json::{Map, Value, json};

const BETA: &str = anthropic_threads::BETA;

#[derive(Debug, Clone)]
struct SentRequest {
    beta: String,
    body: Value,
}

#[derive(Debug, Clone)]
struct MockResponse {
    status: u16,
    body: String,
}

struct SequenceTransport {
    sent: Arc<Mutex<Vec<SentRequest>>>,
    responses: Arc<Mutex<Vec<MockResponse>>>,
}

impl SequenceTransport {
    fn new(responses: Vec<MockResponse>) -> (Self, Arc<Mutex<Vec<SentRequest>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                sent: sent.clone(),
                responses: Arc::new(Mutex::new(responses)),
            },
            sent,
        )
    }
}

impl Transport for SequenceTransport {
    fn send(
        &self,
        request: HttpRequest,
    ) -> opencode_ai::transport::BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let sent = self.sent.clone();
        let responses = self.responses.clone();
        Box::pin(async move {
            let beta = request
                .headers
                .get("anthropic-beta")
                .cloned()
                .unwrap_or_default();
            let body_bytes = request.body.unwrap_or_default();
            let body: Value = serde_json::from_slice(&body_bytes).unwrap();
            let idx = {
                let mut guard = sent.lock().unwrap();
                guard.push(SentRequest { beta, body });
                guard.len() - 1
            };
            let resp = responses
                .lock()
                .unwrap()
                .get(idx)
                .cloned()
                .unwrap_or_else(|| MockResponse {
                    status: 500,
                    body: failure_body(500, None, "unexpected"),
                });
            let mut headers = BTreeMap::new();
            headers.insert(
                "content-type".into(),
                if resp.status >= 400 {
                    "application/json".into()
                } else {
                    "text/event-stream".into()
                },
            );
            let stream = futures_util::stream::iter(vec![Ok(Bytes::from(resp.body))]);
            Ok(HttpResponse {
                status: resp.status,
                headers,
                body: Box::pin(stream),
            })
        })
    }
}

fn sse_events(events: &[Value]) -> String {
    let mut out = String::new();
    for ev in events {
        if let Some(t) = ev.get("type").and_then(Value::as_str) {
            out.push_str(&format!("event: {t}\n"));
        }
        out.push_str(&format!("data: {}\n\n", serde_json::to_string(ev).unwrap()));
    }
    out
}

fn ok_reply(id: &str) -> MockResponse {
    let body = sse_events(&[
        json!({
            "type": "message_start",
            "message": { "id": id, "type": "message", "role": "assistant", "content": [], "usage": { "input_tokens": 10 } }
        }),
        json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "thinking", "thinking": "", "signature": "" }
        }),
        json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "thinking_delta", "thinking": "Check the clock." }
        }),
        json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "signature_delta", "signature": format!("sig-{id}") }
        }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({
            "type": "content_block_start",
            "index": 1,
            "content_block": { "type": "text", "text": "" }
        }),
        json!({
            "type": "content_block_delta",
            "index": 1,
            "delta": { "type": "text_delta", "text": "Checking." }
        }),
        json!({ "type": "content_block_stop", "index": 1 }),
        json!({
            "type": "content_block_start",
            "index": 2,
            "content_block": { "type": "tool_use", "id": "toolu_1", "name": "get_time", "input": {} }
        }),
        json!({
            "type": "content_block_delta",
            "index": 2,
            "delta": { "type": "input_json_delta", "partial_json": "{\"zone\":" }
        }),
        json!({
            "type": "content_block_delta",
            "index": 2,
            "delta": { "type": "input_json_delta", "partial_json": "\"UTC\"}" }
        }),
        json!({ "type": "content_block_stop", "index": 2 }),
        json!({
            "type": "message_delta",
            "delta": { "stop_reason": "tool_use" },
            "usage": { "output_tokens": 5 }
        }),
        json!({ "type": "message_stop" }),
    ]);
    MockResponse { status: 200, body }
}

fn failure_body(_status: u16, code: Option<&str>, message: &str) -> String {
    let mut err = Map::new();
    err.insert("type".into(), Value::String("invalid_request_error".into()));
    err.insert("message".into(), Value::String(message.to_owned()));
    if let Some(c) = code {
        err.insert("details".into(), json!({ "error_code": c }));
    }
    serde_json::to_string(&json!({ "type": "error", "error": Value::Object(err) })).unwrap()
}

fn time_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "zone": { "type": "string" } }
    }))
    .unwrap();
    ToolDefinition::new("get_time", "Get the time.", schema)
}

fn test_model(base_url: &str, message_threads: Option<bool>) -> Model {
    Provider::builder("anthropic")
        .base_url(base_url)
        .auth(AuthSource::header("x-api-key", "test"))
        .capabilities(Capabilities {
            message_threads,
            ..Capabilities::default()
        })
        .api(apis::messages())
        .build()
        .unwrap()
        .model("claude-opus-5-5")
}

fn threaded_model() -> Model {
    test_model("https://api.anthropic.test/v1/", Some(true))
}

fn first_req(model: Model) -> Request {
    Request::prompt(model, "What time is it?")
        .system("You are terse.")
        .tools([time_tool()])
        .max_tokens(100)
}

fn next_req(prev: &Request, reply: Message) -> Request {
    let mut messages = prev.messages.clone();
    messages.push(reply);
    messages.push(Message::tool(ToolResultPart::new(
        "toolu_1",
        "get_time",
        ToolResultValue::text("12:00"),
    )));
    Request::messages(prev.model.clone(), messages)
        .system_parts(prev.system.clone())
        .tools([time_tool()])
        .max_tokens(200)
}

#[tokio::test]
async fn creates_a_thread_then_sends_only_the_new_messages() {
    let (transport, sent) = SequenceTransport::new(vec![ok_reply("msg_1"), ok_reply("msg_2")]);
    let client = Client::builder()
        .transport(Arc::new(transport))
        .build()
        .unwrap();

    let continuation = Arc::new(MemoryContinuation::new());
    let req = first_req(threaded_model());
    let resp = client
        .generate_with(
            req.clone(),
            RunOptions::new().continuation(continuation.clone()),
        )
        .await
        .unwrap();

    assert_eq!(
        continuation
            .checkpoint()
            .as_ref()
            .map(|c| c.protocol.as_str()),
        Some(anthropic_threads::PROTOCOL)
    );

    client
        .generate_with(
            next_req(&req, Message::assistant(resp.message)),
            RunOptions::new().continuation(continuation),
        )
        .await
        .unwrap();

    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 2);

    let create = &sent[0];
    assert!(create.beta.split(',').any(|b| b == BETA));
    assert_eq!(create.body["thread"], json!({ "type": "create" }));
    assert!(create.body.get("system").is_some());
    assert_eq!(create.body["tools"].as_array().unwrap().len(), 1);
    assert!(
        create.body["messages"][0]["content"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .get("cache_control")
            .is_some()
    );

    let cont = &sent[1];
    assert!(cont.beta.split(',').any(|b| b == BETA));
    assert_eq!(
        cont.body["thread"],
        json!({ "type": "continue", "previous_message_id": "msg_1" })
    );
    assert!(cont.body.get("system").is_none());
    assert!(cont.body.get("tools").is_none());
    assert_eq!(cont.body["model"], "claude-opus-5-5");
    assert_eq!(cont.body["max_tokens"], 200);
    assert_eq!(cont.body["messages"].as_array().unwrap().len(), 1);
    assert_eq!(cont.body["messages"][0]["role"], "user");
    assert_eq!(
        cont.body["messages"][0]["content"][0]["type"],
        "tool_result"
    );
    assert_eq!(
        cont.body["messages"][0]["content"][0]["tool_use_id"],
        "toolu_1"
    );
}

#[tokio::test]
async fn sends_without_a_thread_when_no_continuation_or_model_disables_threads() {
    let (transport, sent) = SequenceTransport::new(vec![
        ok_reply("msg_1"),
        ok_reply("msg_2"),
        ok_reply("msg_3"),
    ]);
    let client = Client::builder()
        .transport(Arc::new(transport))
        .build()
        .unwrap();

    // 1. No continuation bound
    client.generate(first_req(threaded_model())).await.unwrap();
    // 2. Non-api.anthropic.com host without explicit message_threads capability
    client
        .generate_with(
            first_req(test_model("https://api.anthropic.test/v1/", None)),
            RunOptions::new().continuation(Arc::new(MemoryContinuation::new())),
        )
        .await
        .unwrap();
    // 3. api.anthropic.com host with explicit message_threads = false
    client
        .generate_with(
            first_req(test_model("https://api.anthropic.com/v1/", Some(false))),
            RunOptions::new().continuation(Arc::new(MemoryContinuation::new())),
        )
        .await
        .unwrap();

    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 3);
    for item in sent.iter() {
        assert!(item.body.get("thread").is_none());
        assert!(!item.beta.contains(BETA));
    }
}

#[tokio::test]
async fn uses_threads_on_api_anthropic_com_by_default() {
    let (transport, sent) = SequenceTransport::new(vec![ok_reply("msg_1")]);
    let client = Client::builder()
        .transport(Arc::new(transport))
        .build()
        .unwrap();

    let model = anthropic::provider()
        .api_key("test")
        .model("claude-opus-5-5");
    client
        .generate_with(
            first_req(model),
            RunOptions::new().continuation(Arc::new(MemoryContinuation::new())),
        )
        .await
        .unwrap();

    let sent = sent.lock().unwrap();
    assert_eq!(sent[0].body["thread"], json!({ "type": "create" }));
    assert!(sent[0].beta.split(',').any(|b| b == BETA));
}

#[tokio::test]
async fn starts_a_new_thread_when_a_fixed_field_changes() {
    let other_tool = ToolDefinition::new(
        "other",
        "Other.",
        serde_json::from_value(json!({ "type": "object" })).unwrap(),
    );

    let cases: Vec<Box<dyn Fn(Request) -> Request>> = vec![
        Box::new(|r| r.system("You are verbose.")),
        Box::new(move |r| r.tools([time_tool(), other_tool.clone()])),
        Box::new(|r| {
            r.native_entry(
                "thinking",
                json!({ "type": "enabled", "budgetTokens": 1024 }),
            )
        }),
        Box::new(|r| r.tool_choice(ToolChoice::none())),
    ];

    for mutate in cases {
        let (transport, sent) = SequenceTransport::new(vec![ok_reply("msg_1"), ok_reply("msg_2")]);
        let client = Client::builder()
            .transport(Arc::new(transport))
            .build()
            .unwrap();
        let continuation = Arc::new(MemoryContinuation::new());
        let req = first_req(threaded_model());
        let resp = client
            .generate_with(
                req.clone(),
                RunOptions::new().continuation(continuation.clone()),
            )
            .await
            .unwrap();
        let changed = mutate(next_req(&req, Message::assistant(resp.message)));
        client
            .generate_with(changed, RunOptions::new().continuation(continuation))
            .await
            .unwrap();

        let sent = sent.lock().unwrap();
        assert_eq!(sent[1].body["thread"], json!({ "type": "create" }));
        assert_eq!(sent[1].body["messages"].as_array().unwrap().len(), 3);
    }
}

#[tokio::test]
async fn starts_a_new_thread_when_history_does_not_extend_the_thread() {
    let (transport, sent) = SequenceTransport::new(vec![
        ok_reply("msg_1"),
        ok_reply("msg_2"),
        ok_reply("msg_3"),
    ]);
    let client = Client::builder()
        .transport(Arc::new(transport))
        .build()
        .unwrap();
    let continuation = Arc::new(MemoryContinuation::new());
    let req = first_req(threaded_model());
    let resp = client
        .generate_with(
            req.clone(),
            RunOptions::new().continuation(continuation.clone()),
        )
        .await
        .unwrap();

    // Strip thinking signature so the replayed assistant message differs from the server's reply.
    let unsigned_parts: Vec<AssistantContentPart> = resp
        .message
        .content
        .into_iter()
        .map(|part| match part {
            AssistantContentPart::Reasoning(mut r) => {
                r.native = None;
                r.encrypted = None;
                AssistantContentPart::Reasoning(r)
            }
            other => other,
        })
        .collect();
    let unsigned = Message::assistant(AssistantMessage::new(unsigned_parts));

    client
        .generate_with(
            next_req(&req, unsigned.clone()),
            RunOptions::new().continuation(continuation.clone()),
        )
        .await
        .unwrap();
    // Sending the same request again has nothing new to append.
    client
        .generate_with(
            next_req(&req, unsigned),
            RunOptions::new().continuation(continuation),
        )
        .await
        .unwrap();

    let sent = sent.lock().unwrap();
    let types: Vec<&str> = sent
        .iter()
        .map(|s| s.body["thread"]["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, vec!["create", "create", "create"]);
}

#[tokio::test]
async fn never_continues_a_reply_whose_response_failed_or_was_not_read_to_the_end() {
    let broken = MockResponse {
        status: 200,
        body: sse_events(&[
            json!({
                "type": "message_start",
                "message": { "id": "msg_1", "type": "message", "role": "assistant", "content": [] }
            }),
            json!({
                "type": "error",
                "error": { "type": "overloaded_error", "message": "Overloaded" }
            }),
        ]),
    };
    let (transport, sent) = SequenceTransport::new(vec![
        broken,
        ok_reply("msg_2"),
        ok_reply("msg_3"),
        ok_reply("msg_4"),
    ]);
    let client = Client::builder()
        .transport(Arc::new(transport))
        .build()
        .unwrap();
    let continuation = Arc::new(MemoryContinuation::new());
    let req = first_req(threaded_model());

    assert!(
        client
            .generate_with(
                req.clone(),
                RunOptions::new().continuation(continuation.clone()),
            )
            .await
            .is_err()
    );
    assert!(continuation.checkpoint().is_none());

    let resp = client
        .generate_with(
            req.clone(),
            RunOptions::new().continuation(continuation.clone()),
        )
        .await
        .unwrap();

    // Consumer stops after 1 event and drops the stream without draining to EOF.
    {
        let mut stream = client
            .stream_with(
                next_req(&req, Message::assistant(resp.message.clone())),
                RunOptions::new().continuation(continuation.clone()),
            )
            .await
            .unwrap();
        let _first_ev = stream.next().await;
    }
    assert!(continuation.checkpoint().is_none());

    client
        .generate_with(
            next_req(&req, Message::assistant(resp.message)),
            RunOptions::new().continuation(continuation),
        )
        .await
        .unwrap();

    let sent = sent.lock().unwrap();
    let types: Vec<&str> = sent
        .iter()
        .map(|s| s.body["thread"]["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, vec!["create", "create", "continue", "create"]);
}

#[tokio::test]
async fn starts_a_new_thread_when_continue_is_rejected_with_recreate_codes() {
    for (status, code) in [
        (400_u16, "thread_already_continued"),
        (404, "thread_not_found"),
        (409, "thread_continue_in_flight"),
        (400, "thread_fingerprint_mismatch"),
    ] {
        let (transport, sent) = SequenceTransport::new(vec![
            ok_reply("msg_1"),
            MockResponse {
                status,
                body: failure_body(status, Some(code), "rejected"),
            },
            ok_reply("msg_2"),
        ]);
        let client = Client::builder()
            .transport(Arc::new(transport))
            .build()
            .unwrap();
        let continuation = Arc::new(MemoryContinuation::new());
        let req = first_req(threaded_model());
        let resp = client
            .generate_with(
                req.clone(),
                RunOptions::new().continuation(continuation.clone()),
            )
            .await
            .unwrap();

        let second = client
            .generate_with(
                next_req(&req, Message::assistant(resp.message)),
                RunOptions::new().continuation(continuation),
            )
            .await
            .unwrap();
        assert_eq!(second.message.text(), "Checking.");

        let sent = sent.lock().unwrap();
        let types: Vec<&str> = sent
            .iter()
            .map(|s| s.body["thread"]["type"].as_str().unwrap())
            .collect();
        assert_eq!(types, vec!["create", "continue", "create"]);
        assert_eq!(sent[2].body["messages"].as_array().unwrap().len(), 3);
    }
}

#[tokio::test]
async fn stops_using_threads_after_unsupported_or_codeless_thread_rejection() {
    for rejection in [
        MockResponse {
            status: 400,
            body: failure_body(400, Some("thread_unsupported_request"), "rejected"),
        },
        MockResponse {
            status: 400,
            body: failure_body(400, None, "thread: Extra inputs are not permitted"),
        },
    ] {
        let (transport, sent) =
            SequenceTransport::new(vec![rejection, ok_reply("msg_1"), ok_reply("msg_2")]);
        let client = Client::builder()
            .transport(Arc::new(transport))
            .build()
            .unwrap();
        let continuation = Arc::new(MemoryContinuation::new());
        let req = first_req(threaded_model());

        let resp = client
            .generate_with(
                req.clone(),
                RunOptions::new().continuation(continuation.clone()),
            )
            .await
            .unwrap();
        client
            .generate_with(
                next_req(&req, Message::assistant(resp.message)),
                RunOptions::new().continuation(continuation.clone()),
            )
            .await
            .unwrap();

        assert!(continuation.is_disabled());
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0].body["thread"]["type"], "create");
        assert!(sent[1].body.get("thread").is_none());
        assert!(sent[2].body.get("thread").is_none());
        assert!(!sent[1].beta.contains(BETA));
        assert!(!sent[2].beta.contains(BETA));
    }
}

#[tokio::test]
async fn leaves_other_failures_to_the_caller() {
    let (transport, sent) = SequenceTransport::new(vec![
        ok_reply("msg_1"),
        MockResponse {
            status: 400,
            body: failure_body(400, None, "prompt is too long"),
        },
    ]);
    let client = Client::builder()
        .transport(Arc::new(transport))
        .build()
        .unwrap();
    let continuation = Arc::new(MemoryContinuation::new());
    let req = first_req(threaded_model());
    let resp = client
        .generate_with(
            req.clone(),
            RunOptions::new().continuation(continuation.clone()),
        )
        .await
        .unwrap();

    let err = client
        .generate_with(
            next_req(&req, Message::assistant(resp.message)),
            RunOptions::new().continuation(continuation.clone()),
        )
        .await
        .unwrap_err();
    assert!(err.is_context_overflow());
    assert_eq!(sent.lock().unwrap().len(), 2);
    assert!(continuation.checkpoint().is_none());
    assert!(!continuation.is_disabled());
}

#[tokio::test]
async fn skips_threads_when_context_management_is_present() {
    let (transport, sent) = SequenceTransport::new(vec![ok_reply("msg_1")]);
    let client = Client::builder()
        .transport(Arc::new(transport))
        .build()
        .unwrap();

    let req = first_req(threaded_model()).native_entry(
        "contextManagement",
        json!({ "edits": [{ "type": "compact_20260112" }] }),
    );
    client
        .generate_with(
            req,
            RunOptions::new().continuation(Arc::new(MemoryContinuation::new())),
        )
        .await
        .unwrap();

    let sent = sent.lock().unwrap();
    assert!(sent[0].body.get("thread").is_none());
    assert!(!sent[0].beta.contains(BETA));
}
