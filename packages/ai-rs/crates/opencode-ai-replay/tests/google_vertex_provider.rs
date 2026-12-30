//! Focused Vertex AI provider tests porting scenarios from
//! `packages/ai/test/provider/google-vertex.test.ts` and
//! `packages/ai/test/provider/google-vertex-interactions.test.ts` (one test per scenario),
//! plus Vertex Mistral `:streamRawPredict` and Vertex Claude prompt caching via shared
//! `AnthropicMessagesProtocol`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use opencode_ai::provider::{AuthResolver, ModelDefinition};
use opencode_ai::providers::google_vertex;
use opencode_ai::schema::options::ToolSchemaSanitizer;
use opencode_ai::transport::{HttpRequest, HttpResponse, TransportError};
use opencode_ai::{
    AiErrorReason, AssistantContentPart, AssistantMessage, AuthSource, Client, Compatibility,
    FinishDetails, FinishReason, Message, ReasoningPart, Secret, StreamEvent, TextPart,
    TextRequest, ToolCallPart, ToolDefinition, ToolResultPart, ToolResultValue, Transport,
};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

fn schema_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(m) => m,
        _ => panic!("expected object schema"),
    }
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

#[derive(Clone)]
struct CapturedRequest {
    method: String,
    url: String,
    headers: BTreeMap<String, String>,
    body_text: String,
}

type ScriptedHttpResponse = (u16, BTreeMap<String, String>, String);

struct CaptureTransport {
    responses: Mutex<Vec<ScriptedHttpResponse>>,
    captured: Mutex<Vec<CapturedRequest>>,
    hits: AtomicUsize,
}

impl CaptureTransport {
    fn new(responses: Vec<(u16, String)>) -> Arc<Self> {
        let mut h = BTreeMap::new();
        h.insert("content-type".into(), "text/event-stream".into());
        let wrapped = responses
            .into_iter()
            .map(|(status, body)| (status, h.clone(), body))
            .collect();
        Arc::new(Self {
            responses: Mutex::new(wrapped),
            captured: Mutex::new(Vec::new()),
            hits: AtomicUsize::new(0),
        })
    }

    fn fixed_sse(body: String) -> Arc<Self> {
        Self::new(vec![(200, body)])
    }

    async fn captured(&self) -> Vec<CapturedRequest> {
        self.captured.lock().await.clone()
    }
}

impl Transport for CaptureTransport {
    fn send(
        &self,
        request: HttpRequest,
    ) -> opencode_ai::transport::BoxFuture<'_, std::result::Result<HttpResponse, TransportError>>
    {
        Box::pin(async move {
            let idx = self.hits.fetch_add(1, Ordering::SeqCst);
            let body_text = request
                .body
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            self.captured.lock().await.push(CapturedRequest {
                method: request.method.clone(),
                url: request.url.clone(),
                headers: request.headers.clone(),
                body_text,
            });
            let guard = self.responses.lock().await;
            let (status, headers, body) = guard
                .get(idx)
                .or_else(|| guard.last())
                .cloned()
                .unwrap_or_else(|| (200, BTreeMap::new(), String::new()));
            drop(guard);
            Ok(HttpResponse {
                status,
                headers,
                body: Box::pin(futures_util::stream::once(
                    async move { Ok(Bytes::from(body)) },
                )),
            })
        })
    }
}

fn client_with(transport: Arc<dyn Transport>) -> Client {
    Client::builder()
        .transport(transport)
        .no_retry()
        .build()
        .unwrap()
}

fn offline_client() -> Client {
    client_with(CaptureTransport::new(Vec::new()))
}

// =============================================================================
// Vertex Gemini
// =============================================================================

#[tokio::test]
async fn sends_vertex_gemini_global_with_labels_and_service_tier_header() {
    let transport = CaptureTransport::fixed_sse(sse_events(&[json!({
        "candidates": [{ "content": { "role": "model", "parts": [{ "text": "Hello." }] }, "finishReason": "STOP" }]
    })]));
    let model = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .location("global")
        .project("vertex-project")
        .labels([("component", "opencode"), ("environment", "test")])
        .service_tier("flex")
        .build()
        .gemini("gemini-3.5-flash")
        .unwrap();

    let res = client_with(transport.clone())
        .generate(TextRequest::prompt(model, "Say hello."))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "Hello.");
    let req = &transport.captured().await[0];
    assert_eq!(
        req.url,
        "https://aiplatform.googleapis.com/v1beta1/projects/vertex-project/locations/global/publishers/google/models/gemini-3.5-flash:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        req.headers.get("authorization").map(String::as_str),
        Some("Bearer vertex-token")
    );
    assert_eq!(
        req.headers
            .get("x-vertex-ai-llm-shared-request-type")
            .map(String::as_str),
        Some("flex")
    );
    let body: Value = serde_json::from_str(&req.body_text).unwrap();
    assert_eq!(
        body["labels"],
        json!({ "component": "opencode", "environment": "test" })
    );
    assert!(body.get("serviceTier").is_none());
}

#[tokio::test]
async fn routes_tuned_gemini_models_and_rejects_express_mode() {
    let t = CaptureTransport::fixed_sse(sse_events(&[json!({
        "candidates": [{ "content": { "role": "model", "parts": [{ "text": "Hello." }] }, "finishReason": "STOP" }]
    })]));
    let tuned = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .location("us-central1")
        .project("vertex-project")
        .build()
        .model("endpoints/1234567890")
        .unwrap();
    client_with(t.clone())
        .generate(TextRequest::prompt(tuned, "Say hello."))
        .await
        .unwrap();
    assert_eq!(
        t.captured().await[0].url,
        "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/vertex-project/locations/us-central1/endpoints/1234567890:streamGenerateContent?alt=sse"
    );

    let err = google_vertex::GoogleVertex::builder()
        .api_key("fixture")
        .build()
        .model_with("endpoints/1234567890", ModelDefinition::default())
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));
    assert_eq!(
        err.message(),
        "Google Vertex tuned models do not support Express Mode API keys"
    );
}

#[tokio::test]
async fn round_trips_vertex_gemini_metadata() {
    let model = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .project("vertex-project")
        .build()
        .gemini("gemini-3.5-flash")
        .unwrap();
    let body = sse_events(&[json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [
                    { "text": "Thinking.", "thought": true, "thoughtSignature": "reasoning_sig" },
                    { "text": "Checking.", "thoughtSignature": "text_sig" },
                    { "functionCall": { "id": "provider_call_1", "name": "lookup", "args": { "query": "weather" } }, "thoughtSignature": "tool_sig" }
                ]
            },
            "finishReason": "STOP"
        }],
        "promptFeedback": { "blockReasonMessage": "Reviewed" },
        "usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 2, "thoughtsTokenCount": 1 }
    })]);
    let client = client_with(CaptureTransport::fixed_sse(body));
    let stream = client
        .stream(TextRequest::prompt(model.clone(), "Check the weather."))
        .await
        .unwrap();
    let (res, events) = opencode_ai_replay::collect_stream_events(stream)
        .await
        .unwrap();

    let reasoning_end = events
        .iter()
        .find_map(|e| match e {
            StreamEvent::ReasoningEnd(r) => Some(r),
            _ => None,
        })
        .unwrap();
    let finish_ev = events
        .iter()
        .find_map(|e| match e {
            StreamEvent::Finish(f) => Some(f),
            _ => None,
        })
        .unwrap();
    let call = res.message.tool_calls()[0];
    assert_eq!(
        reasoning_end.native.as_ref().unwrap()["vertex"]["thoughtSignature"],
        "reasoning_sig"
    );
    assert_eq!(
        call.native.as_ref().unwrap()["vertex"]["thoughtSignature"],
        "tool_sig"
    );
    assert_eq!(
        finish_ev.native.as_ref().unwrap()["vertex"]["promptFeedback"]["blockReasonMessage"],
        "Reviewed"
    );

    let compiled = client
        .compile_request(&TextRequest::messages(
            model,
            [
                Message::assistant(AssistantMessage::new(vec![
                    AssistantContentPart::Reasoning(ReasoningPart {
                        text: "Thinking.".into(),
                        encrypted: None,
                        cache: None,
                        native: reasoning_end.native.clone(),
                    }),
                    AssistantContentPart::Text(TextPart {
                        text: "Checking.".into(),
                        cache: None,
                        native: match &res.message.content[1] {
                            AssistantContentPart::Text(t) => t.native.clone(),
                            _ => None,
                        },
                    }),
                    AssistantContentPart::ToolCall(call.clone()),
                ])),
                Message::tool(ToolResultPart::new(
                    &call.id,
                    &call.name,
                    ToolResultValue::text("sunny"),
                )),
            ],
        ))
        .unwrap();
    assert_eq!(
        compiled.body["contents"][0]["parts"][2]["thoughtSignature"],
        "tool_sig"
    );
}

#[tokio::test]
async fn sends_per_request_api_key_in_x_goog_api_key_on_express_capable_apis() {
    let cap = CaptureTransport::new(vec![(400, "{}".into()), (400, "{}".into())]);
    let client = client_with(cap.clone());
    let express = google_vertex::GoogleVertex::builder()
        .api_key("k1")
        .build()
        .model("gemini-2.5-flash")
        .unwrap();
    let oauth = google_vertex::GoogleVertex::builder()
        .access_token("t1")
        .project("p")
        .location("us-central1")
        .build()
        .model("gemini-2.5-flash")
        .unwrap();
    let _ = client
        .generate(TextRequest::prompt(express, "Hi").api_key("k2"))
        .await;
    let _ = client
        .generate(TextRequest::prompt(oauth, "Hi").api_key("k2"))
        .await;
    for req in cap.captured().await {
        assert_eq!(
            req.headers.get("x-goog-api-key").map(String::as_str),
            Some("k2")
        );
        assert!(!req.headers.contains_key("authorization"));
    }
}

// =============================================================================
// Vertex Partner APIs: Anthropic Messages, Chat, Responses, Mistral
// =============================================================================

#[tokio::test]
async fn projects_anthropic_messages_with_cache_control_onto_vertex() {
    let msg_t = CaptureTransport::fixed_sse(sse_events(&[
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "Hello." } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 2 } }),
        json!({ "type": "message_stop" }),
    ]));
    let claude = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .location("eu")
        .project("vertex-project")
        .build()
        .model_with("claude-sonnet-4-6", ModelDefinition::api("messages"))
        .unwrap();
    let res = client_with(msg_t.clone())
        .generate(TextRequest::prompt(claude.clone(), "Say hello."))
        .await
        .unwrap();
    assert_eq!(claude.provider(), "google-vertex");
    assert_eq!(res.message.text(), "Hello.");
    assert!(
        res.usage
            .as_ref()
            .unwrap()
            .native
            .as_ref()
            .unwrap()
            .contains_key("vertex")
    );
    let req = &msg_t.captured().await[0];
    assert_eq!(
        req.url,
        "https://aiplatform.eu.rep.googleapis.com/v1/projects/vertex-project/locations/eu/publishers/anthropic/models/claude-sonnet-4-6:streamRawPredict"
    );
    assert_eq!(
        req.headers.get("anthropic-version").map(String::as_str),
        Some("2023-06-01")
    );
    let body: Value = serde_json::from_str(&req.body_text).unwrap();
    assert_eq!(body["anthropic_version"], "vertex-2023-10-16");
    assert!(body.get("model").is_none());
    // Inherited from shared AnthropicMessagesProtocol: automatic prompt caching applies.
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
}

#[tokio::test]
async fn sends_maas_chat_completions_and_ignores_data_keepalives() {
    let chat_sse = format!(
        "data: : keepalive\n\ndata: : keepalive\n\n{}",
        sse_events(&[
            json!({ "choices": [{ "delta": { "role": "assistant", "content": "Hello." } }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] }),
        ])
    );
    let chat_t = CaptureTransport::fixed_sse(chat_sse);
    let maas = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .location("global")
        .project("vertex-project")
        .build()
        .model_with(
            "deepseek-ai/deepseek-v3.2-maas",
            ModelDefinition::api("chat-completions"),
        )
        .unwrap();
    let res = client_with(chat_t.clone())
        .generate(TextRequest::prompt(maas, "Say hello."))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "Hello.");
    assert_eq!(
        res.finish,
        FinishDetails::new(FinishReason::Stop).with_raw("stop")
    );
    assert_eq!(
        chat_t.captured().await[0].url,
        "https://aiplatform.googleapis.com/v1/projects/vertex-project/locations/global/endpoints/openapi/chat/completions"
    );
}

#[tokio::test]
async fn sends_grok_requests_through_vertex_responses() {
    let resp_t = CaptureTransport::fixed_sse(sse_events(&[
        json!({ "type": "response.output_item.added", "item": { "type": "message", "id": "msg_1" } }),
        json!({ "type": "response.output_text.delta", "item_id": "msg_1", "delta": "Hello." }),
        json!({ "type": "response.completed", "response": { "id": "resp_1" } }),
    ]));
    let grok = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .location("global")
        .project("vertex-project")
        .build()
        .model_with("xai/grok-4.20-reasoning", ModelDefinition::api("responses"))
        .unwrap();
    let res = client_with(resp_t.clone())
        .generate(
            TextRequest::prompt(grok, "Say hello.")
                .reasoning(opencode_ai::ReasoningEffort::High)
                .affinity("session-1"),
        )
        .await
        .unwrap();
    assert_eq!(res.message.text(), "Hello.");
    let req = &resp_t.captured().await[0];
    assert_eq!(
        req.url,
        "https://aiplatform.googleapis.com/v1/projects/vertex-project/locations/global/endpoints/openapi/responses"
    );
    let body: Value = serde_json::from_str(&req.body_text).unwrap();
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(body["reasoning"]["effort"], "high");
    assert_eq!(body["prompt_cache_key"], "session-1");
}

#[tokio::test]
async fn sends_mistral_requests_through_vertex_stream_raw_predict_without_cache_key() {
    let mis_t = CaptureTransport::fixed_sse(format!(
        "{}data: [DONE]\n\n",
        sse_events(&[
            json!({ "choices": [{ "delta": { "content": "Bonjour." } }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] }),
        ])
    ));
    let mistral = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .location("us-central1")
        .project("vertex-project")
        .build()
        .model_with("mistral-large-2411", ModelDefinition::api("mistral-chat"))
        .unwrap();
    let res = client_with(mis_t.clone())
        .generate(TextRequest::prompt(mistral, "Say hello.").affinity("cache-key-ignored"))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "Bonjour.");
    let req = &mis_t.captured().await[0];
    assert_eq!(
        req.url,
        "https://us-central1-aiplatform.googleapis.com/v1/projects/vertex-project/locations/us-central1/publishers/mistralai/models/mistral-large-2411:streamRawPredict"
    );
    let body: Value = serde_json::from_str(&req.body_text).unwrap();
    assert_eq!(body["model"], "mistral-large-2411");
    assert!(body.get("prompt_cache_key").is_none());

    // Delegated MistralChatProtocol suppresses truncated tool calls instead of coercing them to {}.
    let truncated_t = CaptureTransport::fixed_sse(format!(
        "{}data: [DONE]\n\n",
        sse_events(&[
            json!({
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "abc123456",
                            "function": { "name": "lookup", "arguments": "{\"q\":\"par" }
                        }]
                    }
                }]
            }),
            json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "length" }] }),
        ])
    ));
    let truncated_res = client_with(truncated_t)
        .generate(TextRequest::prompt(
            google_vertex::GoogleVertex::builder()
                .access_token("vertex-token")
                .location("us-central1")
                .project("vertex-project")
                .build()
                .model_with("mistral-large-2411", ModelDefinition::api("mistral-chat"))
                .unwrap(),
            "Call lookup.",
        ))
        .await
        .unwrap();
    assert!(truncated_res.message.tool_calls().is_empty());
    assert_eq!(truncated_res.finish.reason, FinishReason::Length);
}

#[test]
fn rejects_api_keys_on_oauth_only_vertex_apis() {
    for (api, label) in [
        ("chat-completions", "Chat"),
        ("responses", "Responses"),
        ("messages", "Messages"),
        ("mistral-chat", "Mistral"),
    ] {
        let err = google_vertex::GoogleVertex::builder()
            .api_key("k")
            .build()
            .model_with("some-model", ModelDefinition::api(api))
            .unwrap_err();
        assert_eq!(
            err.message(),
            format!("Google Vertex {label} does not support API keys")
        );
    }
}

#[test]
fn applies_gemini_schema_rules_to_gemini_api_and_gemini_models_unless_opted_out() {
    let client = offline_client();
    let input_schema = schema_map(json!({
        "type": "object",
        "required": ["query", "missing"],
        "properties": { "query": { "type": "string" } }
    }));
    let normalized = json!({
        "type": "object",
        "required": ["query"],
        "properties": { "query": { "type": "string" } }
    });
    let raw = Value::Object(input_schema.clone());
    let tool = ToolDefinition::new("lookup", "Lookup.", input_schema);

    let vertex = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .location("us-central1")
        .project("vertex-project")
        .build();

    let tuned = vertex.model("endpoints/1234567890").unwrap();
    assert_eq!(
        client
            .compile_request(&TextRequest::prompt(tuned.clone(), "Use tool.").tools([tool.clone()]))
            .unwrap()
            .body["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"],
        normalized
    );

    let opted_out = vertex
        .model_with(
            "endpoints/1234567890",
            ModelDefinition::default().compatibility(Compatibility {
                sanitizer: Some(ToolSchemaSanitizer::None),
                ..Compatibility::default()
            }),
        )
        .unwrap();
    assert_eq!(
        client
            .compile_request(&TextRequest::prompt(opted_out, "Use tool.").tools([tool.clone()]))
            .unwrap()
            .body["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"],
        raw
    );

    let gemini_chat = vertex
        .model_with(
            "google/gemini-3.8-flash",
            ModelDefinition::api("chat-completions"),
        )
        .unwrap();
    assert_eq!(
        client
            .compile_request(&TextRequest::prompt(gemini_chat, "Use tool.").tools([tool.clone()]))
            .unwrap()
            .body["tools"][0]["function"]["parameters"],
        normalized
    );

    let deepseek_chat = vertex
        .model_with(
            "deepseek-ai/deepseek-v3.2-maas",
            ModelDefinition::api("chat-completions"),
        )
        .unwrap();
    assert_eq!(
        client
            .compile_request(&TextRequest::prompt(deepseek_chat, "Use tool.").tools([tool.clone()]))
            .unwrap()
            .body["tools"][0]["function"]["parameters"],
        raw
    );

    let grok_resp = vertex
        .model_with("xai/grok-4.20-reasoning", ModelDefinition::api("responses"))
        .unwrap();
    assert_eq!(
        client
            .compile_request(&TextRequest::prompt(grok_resp, "Use tool.").tools([tool.clone()]))
            .unwrap()
            .body["tools"][0]["parameters"],
        raw
    );

    let claude_msg = vertex
        .model_with("claude-sonnet-4-6", ModelDefinition::api("messages"))
        .unwrap();
    assert_eq!(
        client
            .compile_request(&TextRequest::prompt(claude_msg, "Use tool.").tools([tool]))
            .unwrap()
            .body["tools"][0]["input_schema"],
        raw
    );
}

// =============================================================================
// Vertex Interactions (9 focused tests)
// =============================================================================

#[tokio::test]
async fn vertex_interactions_streams_global_oauth_with_service_tier() {
    let t = CaptureTransport::fixed_sse(format!(
        "{}event: done\ndata: {{}}\n\n",
        sse_events(&[
            json!({ "event_type": "interaction.created", "interaction": { "id": "interaction_1" } }),
            json!({ "event_type": "interaction.status_update", "interaction_id": "interaction_1", "status": "in_progress" }),
            json!({ "event_type": "step.start", "index": 0, "step": { "type": "model_output", "content": [] } }),
            json!({ "event_type": "step.delta", "index": 0, "delta": { "type": "text", "text": "Hello." } }),
            json!({ "event_type": "step.stop", "index": 0 }),
            json!({
                "event_type": "interaction.completed",
                "interaction": {
                    "id": "interaction_1",
                    "status": "completed",
                    "usage": { "total_input_tokens": 10, "total_cached_tokens": 4, "total_output_tokens": 2 }
                }
            }),
        ])
    ));
    let model = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .location("global")
        .project("vertex-project")
        .build()
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap();
    let stream = client_with(t.clone())
        .stream(
            TextRequest::prompt(model, "Say hello.")
                .system("Be concise.")
                .native(
                    opencode_ai::providers::google::GoogleInteractionsOptions::default()
                        .service_tier("flex")
                        .thinking_level("low"),
                ),
        )
        .await
        .unwrap();
    let (res, events) = opencode_ai_replay::collect_stream_events(stream)
        .await
        .unwrap();
    let finish_native = events.iter().find_map(|ev| match ev {
        StreamEvent::Finish(f) => f.native.clone(),
        _ => None,
    });
    assert_eq!(res.message.text(), "Hello.");
    assert_eq!(res.usage.as_ref().unwrap().cache_read_input_tokens, Some(4));
    assert_eq!(
        finish_native.as_ref().unwrap()["vertex"]["interactionId"],
        "interaction_1"
    );
    let req = &t.captured().await[0];
    assert_eq!(req.method, "POST");
    assert_eq!(
        req.url,
        "https://aiplatform.googleapis.com/v1beta1/projects/vertex-project/locations/global/interactions?alt=sse"
    );
    assert_eq!(
        req.headers
            .get("x-vertex-ai-llm-shared-request-type")
            .map(String::as_str),
        Some("flex")
    );
    assert!(!req.headers.contains_key("x-goog-api-key"));
}

#[tokio::test]
async fn vertex_interactions_uses_project_free_express_endpoint_with_api_key() {
    let exp_t = CaptureTransport::fixed_sse(sse_events(&[json!({
        "event_type": "interaction.completed",
        "interaction": { "status": "completed" }
    })]));
    let exp_model = google_vertex::GoogleVertex::builder()
        .api_key("vertex-key")
        .build()
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap();
    client_with(exp_t.clone())
        .generate(TextRequest::prompt(exp_model, "Say hello."))
        .await
        .unwrap();
    let exp_req = &exp_t.captured().await[0];
    assert_eq!(
        exp_req.url,
        "https://aiplatform.googleapis.com/v1beta1/locations/global/interactions?alt=sse"
    );
    assert_eq!(
        exp_req.headers.get("x-goog-api-key").map(String::as_str),
        Some("vertex-key")
    );
    assert!(!exp_req.headers.contains_key("authorization"));
    assert!(
        !exp_req
            .headers
            .contains_key("x-vertex-ai-llm-shared-request-type")
    );
}

#[tokio::test]
async fn vertex_interactions_resolves_rotating_auth_on_every_request() {
    struct RotatingAuth(Mutex<Vec<String>>);
    impl AuthResolver for RotatingAuth {
        fn resolve<'a>(
            &'a self,
            _provider: &'a str,
            _override_key: Option<&'a Secret>,
        ) -> opencode_ai::transport::BoxFuture<'a, opencode_ai::Result<Vec<(String, String)>>>
        {
            Box::pin(async move {
                let mut g = self.0.lock().await;
                let tok = if g.is_empty() {
                    "unexpected".into()
                } else {
                    g.remove(0)
                };
                Ok(vec![("authorization".into(), format!("Bearer {tok}"))])
            })
        }
    }
    let t = CaptureTransport::new(vec![
        (
            200,
            sse_events(&[
                json!({ "event_type": "interaction.completed", "interaction": { "status": "completed" } }),
            ]),
        ),
        (
            200,
            sse_events(&[
                json!({ "event_type": "interaction.completed", "interaction": { "status": "completed" } }),
            ]),
        ),
    ]);
    let model = google_vertex::GoogleVertex::builder()
        .base_url("https://vertex.test/v1beta1/locations/global")
        .auth(AuthSource::async_resolver(Arc::new(RotatingAuth(
            Mutex::new(vec!["first-token".into(), "refreshed-token".into()]),
        ))))
        .build()
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap();
    let client = client_with(t.clone());
    client
        .generate(TextRequest::prompt(model.clone(), "First."))
        .await
        .unwrap();
    client
        .generate(TextRequest::prompt(model, "Second."))
        .await
        .unwrap();
    let seen = t.captured().await;
    assert_eq!(
        seen[0].headers.get("authorization").map(String::as_str),
        Some("Bearer first-token")
    );
    assert_eq!(
        seen[1].headers.get("authorization").map(String::as_str),
        Some("Bearer refreshed-token")
    );
}

#[test]
fn vertex_interactions_uses_jurisdictional_host_and_rejects_invalid_config() {
    let eu = google_vertex::GoogleVertex::builder()
        .project("vertex-project")
        .location("eu")
        .build()
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap();
    assert_eq!(
        eu.base_url(),
        Some(
            "https://aiplatform.eu.rep.googleapis.com/v1beta1/projects/vertex-project/locations/eu"
        )
    );

    let conflict = google_vertex::GoogleVertex::builder()
        .api_key("key")
        .access_token("token")
        .build()
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap_err();
    assert_eq!(
        conflict.message(),
        "Google Vertex apiKey cannot be combined with accessToken or auth"
    );

    let missing_proj = google_vertex::GoogleVertex::builder()
        .project("")
        .access_token("token")
        .build()
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap_err();
    assert_eq!(
        missing_proj.message(),
        "Google Vertex requires a project when baseURL is not configured"
    );
}

#[tokio::test]
async fn vertex_interactions_ignores_unknown_events_and_rejects_malformed_known_ones() {
    let model = google_vertex::GoogleVertex::builder()
        .api_key("vertex-key")
        .build()
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap();
    let ok = client_with(CaptureTransport::fixed_sse(sse_events(&[
        json!({ "event_type": "step.start", "index": 0, "step": { "type": "model_output" } }),
        json!({ "event_type": "interaction.heartbeat" }),
        json!({ "event_type": "step.delta", "index": 0, "delta": { "type": "text", "text": "OK" } }),
        json!({ "event_type": "step.stop", "index": 0 }),
        json!({ "event_type": "interaction.completed", "interaction": { "status": "completed" } }),
    ])))
    .generate(TextRequest::prompt(model.clone(), "Hi"))
    .await
    .unwrap();
    assert_eq!(ok.message.text(), "OK");

    let err = client_with(CaptureTransport::fixed_sse(sse_events(&[
        json!({ "event_type": "step.delta", "delta": { "type": "text", "text": "OK" } }),
        json!({ "event_type": "interaction.completed", "interaction": { "status": "completed" } }),
    ])))
    .generate(TextRequest::prompt(model, "Hi"))
    .await
    .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

#[tokio::test]
async fn vertex_interactions_classifies_failed_interactions_by_reported_errors() {
    let model = google_vertex::GoogleVertex::builder()
        .api_key("vertex-key")
        .build()
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap();
    for (errors, expected_tag, expected_msg) in [
        (
            json!([{ "code": "permission_denied", "message": "Access denied" }]),
            "Authentication",
            "Access denied",
        ),
        (
            json!([{ "message": "Out of credits" }, { "code": "insufficient_quota", "message": "Add billing" }]),
            "QuotaExceeded",
            "Out of credits\nAdd billing",
        ),
        (json!([]), "Provider", "Google Interactions failed"),
    ] {
        let ev = json!({ "event_type": "interaction.completed", "interaction": { "status": "failed", "errors": errors } });
        let err = client_with(CaptureTransport::fixed_sse(sse_events(&[ev])))
            .generate(TextRequest::prompt(model.clone(), "Hi"))
            .await
            .unwrap_err();
        let tag = match err.reason() {
            AiErrorReason::Authentication => "Authentication",
            AiErrorReason::QuotaExceeded { .. } => "QuotaExceeded",
            AiErrorReason::Provider { .. } => "Provider",
            other => panic!("unexpected reason {other:?}"),
        };
        assert_eq!(tag, expected_tag);
        assert_eq!(err.message(), expected_msg);
    }
}

#[tokio::test]
async fn vertex_interactions_round_trips_tool_signatures_and_sentinel() {
    let model = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .project("vertex-project")
        .build()
        .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
        .unwrap();
    let res = client_with(CaptureTransport::fixed_sse(sse_events(&[
        json!({ "event_type": "step.start", "index": 0, "step": { "type": "function_call", "id": "call_1", "name": "lookup", "arguments": { "city": "Paris" } } }),
        json!({ "event_type": "step.delta", "index": 0, "delta": { "type": "thought_signature", "signature": "tool_sig" } }),
        json!({ "event_type": "step.stop", "index": 0 }),
        json!({ "event_type": "interaction.completed", "interaction": { "id": "interaction_1", "status": "requires_action" } }),
    ])))
    .generate(TextRequest::prompt(model.clone(), "Check weather."))
    .await
    .unwrap();
    let call = res.message.tool_calls()[0];
    assert_eq!(
        call.native.as_ref().unwrap()["vertex"]["interactionSignature"],
        "tool_sig"
    );

    let compiled = offline_client()
        .compile_request(&TextRequest::messages(
            model.clone(),
            [
                Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
                    call.clone(),
                )])),
                Message::tool(ToolResultPart::new(
                    &call.id,
                    &call.name,
                    ToolResultValue::json(json!({ "weather": "sunny" })),
                )),
            ],
        ))
        .unwrap();
    assert_eq!(compiled.body["store"], false);
    assert_eq!(compiled.body["input"][0]["signature"], "tool_sig");

    // Unsigned foreign call gets sentinel; signed parallel batch omits sentinel on sibling
    let mut signed_inner = Map::new();
    signed_inner.insert("interactionSignature".into(), Value::String("sig_1".into()));
    let mut signed_meta = BTreeMap::new();
    signed_meta.insert("vertex".into(), signed_inner);
    let mut signed_call = ToolCallPart::new("call_signed", "lookup", json!({ "city": "Lyon" }));
    signed_call.native = Some(signed_meta);

    let unsigned = offline_client()
        .compile_request(&TextRequest::messages(
            model,
            [
                Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
                    ToolCallPart::new("call_foreign", "lookup", json!({ "city": "Paris" })),
                )])),
                Message::tool(ToolResultPart::new(
                    "call_foreign",
                    "lookup",
                    ToolResultValue::json(json!({ "weather": "sunny" })),
                )),
                Message::assistant(AssistantMessage::new(vec![
                    AssistantContentPart::ToolCall(signed_call),
                    AssistantContentPart::ToolCall(ToolCallPart::new(
                        "call_sibling",
                        "lookup",
                        json!({ "city": "Nice" }),
                    )),
                ])),
                Message::tool(ToolResultPart::new(
                    "call_signed",
                    "lookup",
                    ToolResultValue::json(json!({ "weather": "cloudy" })),
                )),
                Message::tool(ToolResultPart::new(
                    "call_sibling",
                    "lookup",
                    ToolResultValue::json(json!({ "weather": "warm" })),
                )),
            ],
        ))
        .unwrap();
    assert_eq!(
        unsigned.body["input"][0]["signature"],
        "skip_thought_signature_validator"
    );
    assert_eq!(unsigned.body["input"][2]["signature"], "sig_1");
    assert!(unsigned.body["input"][3].get("signature").is_none());
}
