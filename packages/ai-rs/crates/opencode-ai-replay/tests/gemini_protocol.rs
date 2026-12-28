//! Focused unit/protocol test suite porting scenarios from
//! `packages/ai/test/provider/gemini.test.ts` (one focused test per scenario),
//! plus strict response `role` decoding and unknown `native` pass-through.
//!
//! Uses only in-memory transports and paused Tokio virtual time — zero network, zero real sleeps.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use opencode_ai::providers::google::{self, GeminiOptions, GeminiThinkingConfig, SafetySetting};
use opencode_ai::providers::google_vertex;
use opencode_ai::{
    AiErrorReason, AssistantContentPart, AssistantMessage, Client, FinishDetails, FinishReason,
    HttpOptions, HttpRequest, HttpResponse, MediaAsset, MediaPart, Message, Model, ModelDefinition,
    ProviderProblem, ReasoningPart, Request, StreamEvent, TextPart, Timeout, TimeoutConfig,
    ToolCallPart, ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultPart,
    ToolResultValue, Transport, TransportError, Usage, UsageCost, UsageCostSource, UserContentPart,
};
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, Notify};

fn schema_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(m) => m,
        _ => panic!("expected object schema"),
    }
}

fn gemini_model(id: &str) -> Model {
    google::Google::from_env()
        .base_url("https://generativelanguage.test/v1beta/")
        .api_key("test")
        .gemini(id)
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

fn text_chunk(v: &str, extra: Value) -> Value {
    let mut c = json!({ "content": { "role": "model", "parts": [{ "text": v }] } });
    if let (Some(dst), Some(src)) = (c.as_object_mut(), extra.as_object()) {
        for (k, val) in src {
            dst.insert(k.clone(), val.clone());
        }
    }
    json!({ "candidates": [c] })
}

fn cont_chunk(tok: &str) -> Value {
    json!({
        "candidates": [{
            "content": { "role": "model", "parts": [{ "text": "" }] },
            "finishReason": "CONTINUATION",
            "continuationToken": tok
        }]
    })
}

enum ScriptedResponse {
    Sse(String),
    Dropped(String),
    StallAfter { first: String, notify: Arc<Notify> },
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

            let mut headers = BTreeMap::new();
            headers.insert("content-type".into(), "text/event-stream".into());
            headers.insert("x-request-id".into(), format!("req-{idx}"));

            let body: opencode_ai::transport::BodyStream =
                match resp {
                    ScriptedResponse::Sse(text) => Box::pin(futures_util::stream::once(
                        async move { Ok(Bytes::from(text)) },
                    )),
                    ScriptedResponse::Dropped(text) => Box::pin(futures_util::stream::iter(vec![
                        Ok(Bytes::from(text)),
                        Err(TransportError::new("connection reset")),
                    ])),
                    ScriptedResponse::StallAfter { first, notify } => {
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
                        Box::pin(s)
                    }
                };
            Ok(HttpResponse {
                status: 200,
                headers,
                body,
            })
        })
    }
}

fn client_with(transport: Arc<dyn Transport>) -> Client {
    Client::builder().transport(transport).build().unwrap()
}

fn offline_client() -> Client {
    client_with(ScriptedTransport::new(Vec::new()))
}

async fn collect_events_and_response(
    client: &Client,
    request: Request,
) -> (Vec<StreamEvent>, opencode_ai::TextResponse) {
    let stream = client.stream(request).await.unwrap();
    let (res, events) = opencode_ai_replay::collect_stream_events(stream)
        .await
        .expect("finish event emitted");
    (events, res)
}

fn lookup_tool() -> ToolDefinition {
    ToolDefinition::new(
        "lookup",
        "Lookup data",
        schema_map(json!({ "type": "object" })),
    )
}

fn continued_request() -> Request {
    Request::prompt(gemini_model("gemini-test"), "Count.").tools([lookup_tool()])
}

// =============================================================================
// Request Encoding
// =============================================================================

#[test]
fn prepares_gemini_target_and_unknown_native_passthrough() {
    let client = offline_client();
    let model = gemini_model("gemini-2.5-flash");
    let compiled = client
        .compile_request(
            &Request::prompt(model.clone(), "Say hello.")
                .system("You are concise.")
                .max_tokens(20)
                .temperature(0.0),
        )
        .unwrap();
    assert_eq!(
        compiled.http_request.url,
        "https://generativelanguage.test/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("x-goog-api-key")
            .map(String::as_str),
        Some("test")
    );
    assert_eq!(
        Value::Object(compiled.body),
        json!({
            "contents": [{ "role": "user", "parts": [{ "text": "Say hello." }] }],
            "systemInstruction": { "parts": [{ "text": "You are concise." }] },
            "generationConfig": { "maxOutputTokens": 20, "temperature": 0 }
        })
    );

    let passthrough = client
        .compile_request(
            &Request::prompt(model, "Hi")
                .provider_options(GeminiOptions::default().service_tier("priority"))
                .http(HttpOptions::default().body(json!({
                    "generationConfig": { "futureKnob": { "enabled": true } }
                }))),
        )
        .unwrap();
    assert_eq!(passthrough.body["serviceTier"], "priority");
    assert_eq!(
        passthrough.body["generationConfig"]["futureKnob"],
        json!({ "enabled": true })
    );
    assert!(passthrough.body.get("futureKnob").is_none());
}

#[test]
fn normalizes_gemini_thinking_options_and_fits_budget() {
    let client = offline_client();
    let model = gemini_model("gemini-2.5-flash");

    let prepared = client
        .compile_request(
            &Request::prompt(model.clone(), "Say hello.")
                .max_tokens(20)
                .provider_options(
                    GeminiOptions::default()
                        .cached_content("cachedContents/example")
                        .safety_settings([SafetySetting::new(
                            "HARM_CATEGORY_HATE_SPEECH",
                            "BLOCK_ONLY_HIGH",
                        )])
                        .service_tier("priority")
                        .thinking_config(
                            GeminiThinkingConfig::default()
                                .budget(0)
                                .include_thoughts(false)
                                .level("high"),
                        ),
                ),
        )
        .unwrap();
    assert_eq!(
        prepared.body["generationConfig"]["thinkingConfig"],
        json!({ "thinkingBudget": 0, "includeThoughts": false, "thinkingLevel": "high" })
    );
    assert_eq!(prepared.body["cachedContent"], "cachedContents/example");
    assert_eq!(prepared.body["serviceTier"], "priority");

    let defaulted = client
        .compile_request(&Request::prompt(model.clone(), "Hi").provider_options(
            GeminiOptions::default().thinking_config(GeminiThinkingConfig::default().level("high")),
        ))
        .unwrap();
    assert_eq!(
        defaulted.body["generationConfig"]["thinkingConfig"],
        json!({ "includeThoughts": true, "thinkingLevel": "high" })
    );

    let fit = |budget: i64, max_tokens: u64| {
        client
            .compile_request(
                &Request::prompt(model.clone(), "Hi")
                    .max_tokens(max_tokens)
                    .provider_options(
                        GeminiOptions::default()
                            .thinking_config(GeminiThinkingConfig::default().budget(budget)),
                    ),
            )
            .unwrap()
            .body["generationConfig"]["thinkingConfig"]["thinkingBudget"]
            .as_i64()
            .unwrap()
    };
    assert_eq!(fit(32_768, 32_000), 16_000);
    assert_eq!(fit(8_000, 32_000), 8_000);
    assert_eq!(fit(-1, 32_000), -1);
    assert_eq!(fit(8_192, 1_000), 512);
}

#[test]
fn forwards_standard_generation_options() {
    let prepared = offline_client()
        .compile_request(
            &Request::prompt(gemini_model("gemini-2.5-flash"), "Say hello.")
                .max_tokens(40)
                .temperature(0.2)
                .top_p(0.8)
                .top_k(12)
                .frequency_penalty(0.3)
                .presence_penalty(0.4)
                .seed(42)
                .stop(["done"]),
        )
        .unwrap();
    assert_eq!(
        prepared.body["generationConfig"],
        json!({
            "maxOutputTokens": 40,
            "temperature": 0.2,
            "topP": 0.8,
            "topK": 12,
            "frequencyPenalty": 0.3,
            "presencePenalty": 0.4,
            "seed": 42,
            "stopSequences": ["done"]
        })
    );
}

#[test]
fn lowers_system_updates_merging_into_user_but_not_function_responses() {
    let client = offline_client();
    let model = gemini_model("gemini-2.5-flash");

    let merged = client
        .compile_request(&Request::messages(
            model.clone(),
            [
                Message::user("Before."),
                Message::system("Update."),
                Message::assistant_text("After."),
            ],
        ))
        .unwrap();
    assert_eq!(
        merged.body["contents"][0]["parts"],
        json!([{ "text": "Before." }, { "text": "<system-update>\nUpdate.\n</system-update>" }])
    );

    let sep = client
        .compile_request(&Request::messages(
            model,
            [
                Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
                    ToolCallPart::new("call_1", "lookup", json!({ "query": "weather" })),
                )])),
                Message::tool(ToolResultPart::new(
                    "call_1",
                    "lookup",
                    ToolResultValue::text("done"),
                )),
                Message::system("Update."),
                Message::system("Later update."),
            ],
        ))
        .unwrap();
    assert_eq!(
        sep.body["contents"][2],
        json!({
            "role": "user",
            "parts": [
                { "text": "<system-update>\nUpdate.\n</system-update>" },
                { "text": "<system-update>\nLater update.\n</system-update>" }
            ]
        })
    );
}

#[test]
fn merges_parallel_tool_results_and_gates_call_ids_by_model_generation() {
    let client = offline_client();
    let msgs = [
        Message::assistant(AssistantMessage::new(vec![
            AssistantContentPart::ToolCall(ToolCallPart::new(
                "call_1",
                "lookup",
                json!({ "query": "weather" }),
            )),
            AssistantContentPart::ToolCall(ToolCallPart::new(
                "call_2",
                "lookup",
                json!({ "query": "time" }),
            )),
        ])),
        Message::tool(ToolResultPart::new(
            "call_1",
            "lookup",
            ToolResultValue::text("sunny"),
        )),
        Message::tool(ToolResultPart::new(
            "call_2",
            "lookup",
            ToolResultValue::text("noon"),
        )),
    ];

    let g25 = client
        .compile_request(&Request::messages(
            gemini_model("gemini-2.5-flash"),
            msgs.clone(),
        ))
        .unwrap();
    assert_eq!(g25.body["contents"].as_array().unwrap().len(), 2);
    assert_eq!(
        g25.body["contents"][1]["parts"].as_array().unwrap().len(),
        2
    );
    assert!(
        !serde_json::to_string(&g25.body["contents"])
            .unwrap()
            .contains("\"id\"")
    );

    let g3 = client
        .compile_request(&Request::messages(
            gemini_model("gemini-3-flash-preview"),
            msgs.clone(),
        ))
        .unwrap();
    assert_eq!(
        g3.body["contents"][0]["parts"][0]["functionCall"]["id"],
        "call_1"
    );
    assert_eq!(
        g3.body["contents"][1]["parts"][0]["functionResponse"]["id"],
        "call_1"
    );

    let gemma = client
        .compile_request(&Request::messages(gemini_model("gemma-3-27b-it"), msgs))
        .unwrap();
    assert_eq!(
        gemma.body["contents"][0]["parts"][0]["functionCall"]["id"],
        "call_1"
    );
}

#[test]
fn routes_tool_result_media_by_model_generation() {
    let client = offline_client();
    let msgs = [
        Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
            ToolCallPart::new("call_image", "read", json!({ "path": "pixel.png" })),
        )])),
        Message::tool(ToolResultPart::new(
            "call_image",
            "read",
            ToolResultValue::Content {
                value: vec![
                    ToolResultContentPart::Text {
                        text: "Image read successfully".into(),
                    },
                    ToolResultContentPart::File {
                        uri: Some("data:image/png;base64,AAECAw==".into()),
                        data: None,
                        mime: "image/png".into(),
                        filename: Some("pixel.png".into()),
                    },
                ],
            },
        )),
    ];

    let g25 = client
        .compile_request(&Request::messages(
            gemini_model("gemini-2.5-flash"),
            msgs.clone(),
        ))
        .unwrap();
    assert_eq!(
        g25.body["contents"][2],
        json!({
            "role": "user",
            "parts": [
                { "text": "Attached media from tool result:" },
                { "inlineData": { "mimeType": "image/png", "data": "AAECAw==" } }
            ]
        })
    );

    let g3 = client
        .compile_request(&Request::messages(
            gemini_model("gemini-3-flash-preview"),
            msgs,
        ))
        .unwrap();
    assert_eq!(
        g3.body["contents"][1]["parts"][0]["functionResponse"]["parts"],
        json!([{ "inlineData": { "mimeType": "image/png", "data": "AAECAw==" } }])
    );
}

#[test]
fn forwards_video_urls_rejects_image_urls_and_replays_assistant_media() {
    let client = offline_client();
    let model_3 = gemini_model("gemini-3-flash-preview");
    let uri = "https://example.test/clip.mp4";
    let video_msgs = [
        Message::user_parts([UserContentPart::Media(MediaPart::new(
            MediaAsset::from_url(uri).media_type("video/mp4"),
        ))]),
        Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
            ToolCallPart::new("call_video", "read", json!({})),
        )])),
        Message::tool(ToolResultPart::new(
            "call_video",
            "read",
            ToolResultValue::Content {
                value: vec![ToolResultContentPart::File {
                    uri: Some(uri.into()),
                    data: None,
                    mime: "video/mp4".into(),
                    filename: None,
                }],
            },
        )),
    ];

    let vid = client
        .compile_request(&Request::messages(model_3.clone(), video_msgs.clone()))
        .unwrap();
    assert_eq!(
        vid.body["contents"][0]["parts"][0],
        json!({ "fileData": { "mimeType": "video/mp4", "fileUri": uri } })
    );
    assert_eq!(
        vid.body["contents"][3]["parts"][1],
        json!({ "fileData": { "mimeType": "video/mp4", "fileUri": uri } })
    );

    let inter_vid = client
        .compile_request(&Request::messages(
            google::Google::from_env()
                .api_key("test")
                .model_with(
                    "gemini-3-flash-preview",
                    ModelDefinition::api("interactions"),
                )
                .unwrap(),
            video_msgs,
        ))
        .unwrap();
    assert_eq!(
        inter_vid.body["input"][0],
        json!({ "type": "user_input", "content": [{ "type": "video", "uri": uri, "mime_type": "video/mp4" }] })
    );

    let img_err = client
        .compile_request(&Request::prompt_parts(
            model_3,
            [UserContentPart::Media(MediaPart::new(
                MediaAsset::from_url("https://example.test/image.png").media_type("image/png"),
            ))],
        ))
        .unwrap_err();
    assert!(matches!(
        img_err.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    let mut sig_inner = Map::new();
    sig_inner.insert("thoughtSignature".into(), Value::String("sig_1".into()));
    let mut sig_meta = BTreeMap::new();
    sig_meta.insert("google".into(), sig_inner);
    let media_part =
        MediaPart::new(MediaAsset::from_base64("AAECAw==", "image/png")).native(sig_meta);
    let replay = client
        .compile_request(&Request::messages(
            gemini_model("gemini-2.5-flash"),
            [
                Message::user("Draw a cat"),
                Message::assistant(AssistantMessage::new(vec![
                    AssistantContentPart::Text(TextPart::new("Here you go.")),
                    AssistantContentPart::Media(media_part),
                ])),
                Message::user("Now make it orange"),
            ],
        ))
        .unwrap();
    assert_eq!(
        replay.body["contents"][1]["parts"][1],
        json!({ "inlineData": { "mimeType": "image/png", "data": "AAECAw==" }, "thoughtSignature": "sig_1" })
    );
}

#[test]
fn keeps_tools_with_tool_choice_none() {
    let compiled = offline_client()
        .compile_request(
            &Request::prompt(gemini_model("gemini-2.5-flash"), "Say hello.")
                .tools([lookup_tool()])
                .tool_choice(ToolChoice::none()),
        )
        .unwrap();
    assert_eq!(
        compiled.body["toolConfig"],
        json!({ "functionCallingConfig": { "mode": "NONE" } })
    );
}

#[test]
fn normalizes_gemini_json_schema_and_preserves_standard_shapes() {
    let client = offline_client();
    let model = gemini_model("gemini-2.5-flash");

    let tricky = ToolDefinition::new(
        "lookup",
        "Lookup data",
        schema_map(json!({
            "type": "object",
            "required": ["ttl", "items", "parent", "missing"],
            "properties": {
                "ttl": { "type": "number", "minimum": 0, "exclusiveMinimum": true, "maximum": 60, "exclusiveMaximum": false },
                "pair": { "type": "array", "items": [{ "type": "string" }, { "type": "integer" }], "additionalItems": false },
                "items": { "type": "array", "items": { "type": "string" } },
                "params": { "$ref": "#/$defs/Json" },
                "self": { "$ref": "#" },
                "parent": { "$ref": "#" }
            },
            "$defs": {
                "Json": {
                    "anyOf": [
                        { "type": "string" },
                        { "type": "array", "items": { "$ref": "#/$defs/Json" } },
                        { "type": "object", "additionalProperties": { "$ref": "#/$defs/Json" } }
                    ]
                }
            }
        })),
    );
    let schema = &client
        .compile_request(&Request::prompt(model, "Use the tool.").tools([tricky]))
        .unwrap()
        .body["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"];
    assert_eq!(schema["required"], json!(["ttl", "items", "parent"]));
    assert_eq!(
        schema["properties"]["ttl"],
        json!({ "type": "number", "exclusiveMinimum": 0, "maximum": 60 })
    );
    assert_eq!(
        schema["properties"]["pair"],
        json!({ "type": "array", "prefixItems": [{ "type": "string" }, { "type": "integer" }], "items": false })
    );
    assert_eq!(schema["properties"]["self"], json!({ "$ref": "#" }));
    assert_eq!(schema["properties"]["parent"], json!({}));
}

#[test]
fn replays_signed_and_unsigned_parallel_tool_calls() {
    let client = offline_client();
    let model = gemini_model("gemini-3-flash-preview");

    let mut sig_inner = Map::new();
    sig_inner.insert(
        "thoughtSignature".into(),
        Value::String("parallel_signature".into()),
    );
    let mut sig_meta = BTreeMap::new();
    sig_meta.insert("google".into(), sig_inner);
    let signed =
        ToolCallPart::new("tool_0", "lookup", json!({ "query": "weather" })).native(sig_meta);
    let sibling_1 = ToolCallPart::new("tool_1", "lookup", json!({ "query": "news" }));
    let sibling_2 = ToolCallPart::new("tool_2", "lookup", json!({ "query": "sports" }));

    let compiled = client
        .compile_request(&Request::messages(
            model.clone(),
            [Message::assistant(AssistantMessage::new(vec![
                AssistantContentPart::ToolCall(signed),
                AssistantContentPart::ToolCall(sibling_1.clone()),
                AssistantContentPart::ToolCall(sibling_2.clone()),
            ]))],
        ))
        .unwrap();
    assert_eq!(
        compiled.body["contents"][0]["parts"][0]["thoughtSignature"],
        "parallel_signature"
    );
    assert!(
        compiled.body["contents"][0]["parts"][1]
            .get("thoughtSignature")
            .is_none()
    );

    let unsigned = client
        .compile_request(&Request::messages(
            model,
            [Message::assistant(AssistantMessage::new(vec![
                AssistantContentPart::ToolCall(sibling_1),
                AssistantContentPart::ToolCall(sibling_2),
            ]))],
        ))
        .unwrap();
    assert_eq!(
        unsigned.body["contents"][0]["parts"][0]["thoughtSignature"],
        "skip_thought_signature_validator"
    );
    assert_eq!(
        unsigned.body["contents"][0]["parts"][1]["thoughtSignature"],
        "skip_thought_signature_validator"
    );
}

// =============================================================================
// Stream Decoding & Strict Role
// =============================================================================

#[tokio::test]
async fn strict_response_role_rejects_unexpected_roles() {
    let bad_role = sse_events(&[json!({
        "candidates": [{
            "content": { "role": "assistant", "parts": [{ "text": "Hello" }] },
            "finishReason": "STOP"
        }]
    })]);
    let err = client_with(ScriptedTransport::fixed_sse(bad_role))
        .generate(Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    for role in [json!("model"), json!("user"), Value::Null] {
        let ok = sse_events(&[json!({
            "candidates": [{
                "content": { "role": role, "parts": [{ "text": "OK" }] },
                "finishReason": "STOP"
            }]
        })]);
        let res = client_with(ScriptedTransport::fixed_sse(ok))
            .generate(Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"))
            .await
            .unwrap();
        assert_eq!(res.message.text(), "OK");
    }
}

#[tokio::test]
async fn parses_text_reasoning_usage_and_cost() {
    let body = sse_events(&[
        json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "thinking", "thought": true }] } }] }),
        json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "Hello" }] } }] }),
        json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "!" }] }, "finishReason": "STOP" }] }),
        json!({ "usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 2, "totalTokenCount": 7, "thoughtsTokenCount": 1, "cachedContentTokenCount": 1, "cost": 0 } }),
    ]);
    let (_, res) = collect_events_and_response(
        &client_with(ScriptedTransport::fixed_sse(body)),
        Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"),
    )
    .await;
    assert_eq!(res.message.text(), "Hello!");
    assert_eq!(res.message.reasoning(), "thinking");
    let u = res.usage.unwrap();
    assert_eq!(u.input_tokens, Some(5));
    assert_eq!(u.output_tokens, Some(3));
    assert_eq!(u.non_cached_input_tokens, Some(4));
    assert_eq!(u.cache_read_input_tokens, Some(1));
    assert_eq!(u.reasoning_tokens, Some(1));
    assert_eq!(u.total_tokens, Some(7));
    assert_eq!(
        u.cost,
        Some(UsageCost {
            usd: 0.0,
            source: UsageCostSource::Provider,
        })
    );
}

#[tokio::test]
async fn counts_cumulative_tool_use_prompts_once_and_assigns_unique_block_ids() {
    let body = sse_events(&[
        json!({
            "candidates": [{ "content": { "role": "model", "parts": [{ "text": "A", "thought": true, "thoughtSignature": "rsig_a" }] } }],
            "usageMetadata": { "promptTokenCount": 271, "cachedContentTokenCount": 100, "toolUsePromptTokenCount": 200 }
        }),
        json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "X", "thoughtSignature": "tsig_x" }] } }] }),
        json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "B", "thought": true, "thoughtSignature": "rsig_b" }] } }] }),
        json!({
            "candidates": [{ "content": { "role": "model", "parts": [{ "text": "Y", "thoughtSignature": "tsig_y" }] }, "finishReason": "STOP" }],
            "usageMetadata": { "promptTokenCount": 271, "cachedContentTokenCount": 100, "toolUsePromptTokenCount": 480, "candidatesTokenCount": 130, "thoughtsTokenCount": 158 }
        }),
    ]);
    let (events, res) = collect_events_and_response(
        &client_with(ScriptedTransport::fixed_sse(body)),
        Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"),
    )
    .await;
    let r_ids: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ReasoningStart(s) => Some(s.id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(r_ids, vec!["reasoning-0", "reasoning-1"]);
    let u = res.usage.unwrap();
    assert_eq!(u.input_tokens, Some(751));
    assert_eq!(u.output_tokens, Some(288));
}

#[tokio::test]
async fn ignores_unknown_parts_and_rejects_malformed_parts_and_json() {
    let unknown_ok = sse_events(&[json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [
                    { "text": "Hello " },
                    { "executableCode": { "language": "PYTHON", "code": "print('ignored')" } },
                    { "text": "world" }
                ]
            },
            "finishReason": "STOP"
        }]
    })]);
    let res = client_with(ScriptedTransport::fixed_sse(unknown_ok))
        .generate(Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "Hello world");

    let bad_part = sse_events(&[json!({
        "candidates": [{ "content": { "role": "model", "parts": [{ "text": 42 }] } }]
    })]);
    let err = client_with(ScriptedTransport::fixed_sse(bad_part))
        .generate(Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    assert!(
        err.message()
            .contains("Invalid google/generate-content stream event")
    );

    let bad_json = client_with(ScriptedTransport::fixed_sse("data: {not json}\n\n".into()))
        .generate(Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(
        bad_json.reason(),
        AiErrorReason::InvalidOutput { .. }
    ));
}

#[tokio::test]
async fn survives_explicit_null_fields_and_partial_usage() {
    let nulls = sse_events(&[
        json!({ "candidates": null }),
        json!({ "candidates": [{ "content": { "role": "model", "parts": null } }] }),
        json!({ "candidates": [{ "content": null, "finishReason": null }] }),
        json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "Visible", "thought": null }] }, "finishReason": "STOP" }] }),
        json!({ "usageMetadata": { "promptTokenCount": null, "toolUsePromptTokenCount": null, "candidatesTokenCount": 5 } }),
    ]);
    let (events, res) = collect_events_and_response(
        &client_with(ScriptedTransport::fixed_sse(nulls)),
        Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"),
    )
    .await;
    assert_eq!(res.message.text(), "Visible");
    assert!(
        events
            .iter()
            .all(|e| !matches!(e, StreamEvent::ReasoningStart(_)))
    );
    assert_eq!(res.usage.as_ref().unwrap().total_tokens, Some(5));

    let only_thoughts = sse_events(&[json!({ "usageMetadata": { "thoughtsTokenCount": 1 } })]);
    let res = client_with(ScriptedTransport::fixed_sse(only_thoughts))
        .generate(Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"))
        .await
        .unwrap();
    assert_eq!(res.usage.as_ref().unwrap().reasoning_tokens, Some(1));
    assert_eq!(res.usage.as_ref().unwrap().total_tokens, None);
}

#[tokio::test]
async fn flushes_trailing_signed_text_and_handles_duplicate_tool_ids() {
    let tail_sig = sse_events(&[json!({
        "candidates": [{
            "content": { "role": "model", "parts": [{ "text": "Working." }, { "text": "", "thoughtSignature": "tail_sig" }] },
            "finishReason": "STOP"
        }]
    })]);
    let (events, _) = collect_events_and_response(
        &client_with(ScriptedTransport::fixed_sse(tail_sig)),
        Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"),
    )
    .await;
    let end = events
        .iter()
        .find_map(|e| match e {
            StreamEvent::TextEnd(te) => Some(te),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        end.native.as_ref().unwrap()["google"]["thoughtSignature"],
        "tail_sig"
    );

    let multi = sse_events(&[json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [
                    { "text": "before" },
                    { "functionCall": { "id": "dup_call", "name": "lookup" } },
                    { "functionCall": { "id": "dup_call", "name": "lookup", "args": { "q": "news" } } },
                    { "text": "after" }
                ]
            },
            "finishReason": "STOP"
        }]
    })]);
    let (_, res) = collect_events_and_response(
        &client_with(ScriptedTransport::fixed_sse(multi)),
        Request::prompt(gemini_model("gemini-2.5-flash"), "Hi").tools([lookup_tool()]),
    )
    .await;
    let calls = res.message.tool_calls();
    assert_eq!(calls[0].id, "dup_call");
    assert_eq!(calls[0].input, json!({}));
    assert!(calls[1].id.starts_with("tool_"));
    assert_ne!(calls[0].id, calls[1].id);
}

#[tokio::test]
async fn preserves_candidate_less_prompt_blocks_and_maps_finish_and_error_reasons() {
    let blocked = sse_events(&[json!({
        "promptFeedback": {
            "blockReason": "FUTURE_SAFETY_REASON",
            "blockReasonMessage": "Prompt blocked"
        }
    })]);
    let (events, res) = collect_events_and_response(
        &client_with(ScriptedTransport::fixed_sse(blocked)),
        Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"),
    )
    .await;
    assert_eq!(
        res.finish,
        FinishDetails::new(FinishReason::ContentFilter).with_raw("FUTURE_SAFETY_REASON")
    );
    let finish_ev = events
        .iter()
        .find_map(|e| match e {
            StreamEvent::Finish(f) => Some(f),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        finish_ev.native.as_ref().unwrap()["google"]["promptFeedback"]["blockReason"],
        "FUTURE_SAFETY_REASON"
    );

    for (raw, recoverable) in [
        ("MALFORMED_FUNCTION_CALL", true),
        ("UNEXPECTED_TOOL_CALL", true),
        ("MALFORMED_RESPONSE", true),
        ("NO_IMAGE", false),
        ("TOO_MANY_TOOL_CALLS", false),
        ("MISSING_THOUGHT_SIGNATURE", false),
    ] {
        let ev = json!({ "candidates": [{ "finishReason": raw }], "responseId": "failure" });
        let err = client_with(ScriptedTransport::fixed_sse(sse_events(&[ev])))
            .generate(Request::prompt(gemini_model("gemini-2.5-flash"), "Hi"))
            .await
            .unwrap_err();
        assert_eq!(err.is_retryable(), recoverable);
        assert_eq!(err.status(), Some(200));
        if recoverable {
            assert!(matches!(
                err.reason(),
                AiErrorReason::Provider {
                    problem: ProviderProblem::IncompleteStream,
                    ..
                }
            ));
        } else {
            assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
        }
    }
}

// =============================================================================
// Continuation & Network Drop Resume (focused per-scenario tests)
// =============================================================================

#[tokio::test]
async fn stitches_text_split_across_three_continuation_requests() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(sse_events(&[
            json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "plan", "thought": true, "thoughtSignature": "sig_1" }] } }] }),
            text_chunk("THIRTEEN THOUSAND TWO", json!({})),
            cont_chunk("token-1"),
        ])),
        ScriptedResponse::Sse(sse_events(&[
            text_chunk(" HUNDRED SEVEN", json!({})),
            text_chunk("TY-TWO", json!({ "continuationToken": "checkpoint" })),
            cont_chunk("token-2"),
        ])),
        ScriptedResponse::Sse(sse_events(&[text_chunk(
            " DONE",
            json!({ "finishReason": "STOP" }),
        )])),
    ]);
    let (events, res) =
        collect_events_and_response(&client_with(transport.clone()), continued_request()).await;
    assert_eq!(
        res.message.text(),
        "THIRTEEN THOUSAND TWO HUNDRED SEVENTY-TWO DONE"
    );
    assert_eq!(res.message.reasoning(), "plan");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::TextStart(_)))
            .count(),
        1
    );
    let bodies = transport.bodies().await;
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[1]["continuationToken"], "token-1");
    assert_eq!(bodies[2]["continuationToken"], "token-2");
}

#[tokio::test]
async fn resumes_dropped_stream_from_checkpoint_and_counts_usage() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Dropped(sse_events(&[
            json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "THIRTEEN" }] } }], "usageMetadata": { "promptTokenCount": 120, "candidatesTokenCount": 5 } }),
            json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": " THOUSAND" }] }, "continuationToken": "checkpoint-1" }], "usageMetadata": { "promptTokenCount": 142, "candidatesTokenCount": 32768, "totalTokenCount": 32910 } }),
        ])),
        ScriptedResponse::Sse(sse_events(&[
            json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": " TWO" }] }, "finishReason": "STOP" }], "usageMetadata": { "promptTokenCount": 32910, "candidatesTokenCount": 100, "totalTokenCount": 33010 } }),
        ])),
    ]);
    let res = client_with(transport)
        .generate(continued_request())
        .await
        .unwrap();
    assert_eq!(res.message.text(), "THIRTEEN THOUSAND TWO");
    let u = res.usage.unwrap();
    assert_eq!(u.input_tokens, Some(142));
    assert_eq!(u.output_tokens, Some(32868));
    assert_eq!(u.total_tokens, Some(33010));
    assert_eq!(u.native.as_ref().unwrap()["google"]["requests"], 2);
}

#[tokio::test]
async fn forgets_prompt_block_once_resumed_request_finishes() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(sse_events(&[
            text_chunk("THIRTEEN", json!({ "continuationToken": "checkpoint-1" })),
            json!({ "promptFeedback": { "blockReason": "OTHER" } }),
        ])),
        ScriptedResponse::Sse(sse_events(&[text_chunk(
            " THOUSAND",
            json!({ "finishReason": "STOP" }),
        )])),
    ]);
    let (events, res) =
        collect_events_and_response(&client_with(transport), continued_request()).await;
    assert_eq!(res.message.text(), "THIRTEEN THOUSAND");
    assert_eq!(
        res.finish,
        FinishDetails::new(FinishReason::Stop).with_raw("STOP")
    );
    let finish_ev = events
        .iter()
        .find_map(|e| match e {
            StreamEvent::Finish(f) => Some(f),
            _ => None,
        })
        .unwrap();
    assert!(finish_ev.native.is_none());
}

#[tokio::test]
async fn fails_early_drop_and_missing_continuation_token_and_stops_on_max_tokens() {
    let early = ScriptedTransport::new(vec![ScriptedResponse::Dropped(sse_events(&[text_chunk(
        "Partial",
        json!({}),
    )]))]);
    let err = client_with(early.clone())
        .generate(continued_request())
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Network { .. }));
    assert_eq!(early.bodies().await.len(), 1);

    let no_tok = ScriptedTransport::new(vec![ScriptedResponse::Sse(sse_events(&[
        text_chunk("Partial", json!({})),
        json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "" }] }, "finishReason": "CONTINUATION" }] }),
    ]))]);
    let err = client_with(no_tok)
        .generate(continued_request())
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    assert_eq!(
        err.message(),
        "Gemini continued the response without a token"
    );

    let max_tok = ScriptedTransport::new(vec![ScriptedResponse::Sse(sse_events(&[text_chunk(
        "Partial",
        json!({ "finishReason": "MAX_TOKENS", "continuationToken": "token-1" }),
    )]))]);
    let res = client_with(max_tok.clone())
        .generate(continued_request())
        .await
        .unwrap();
    assert_eq!(
        res.finish,
        FinishDetails::new(FinishReason::Length).with_raw("MAX_TOKENS")
    );
    assert_eq!(max_tok.bodies().await.len(), 1);
}

#[tokio::test]
async fn ignores_empty_continuation_token() {
    let empty_cont = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(sse_events(&[
            text_chunk("Partial", json!({})),
            cont_chunk(""),
        ])),
        ScriptedResponse::Sse(sse_events(&[text_chunk(
            " DONE",
            json!({ "finishReason": "STOP" }),
        )])),
    ]);
    let err = client_with(empty_cont.clone())
        .generate(continued_request())
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    assert_eq!(
        err.message(),
        "Gemini continued the response without a token"
    );
    assert_eq!(empty_cont.bodies().await.len(), 1);

    let empty_drop = ScriptedTransport::new(vec![
        ScriptedResponse::Dropped(sse_events(&[text_chunk(
            "Partial",
            json!({ "continuationToken": "" }),
        )])),
        ScriptedResponse::Sse(sse_events(&[text_chunk(
            " DONE",
            json!({ "finishReason": "STOP" }),
        )])),
    ]);
    let err = client_with(empty_drop.clone())
        .generate(continued_request())
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Network { .. }));
    assert_eq!(empty_drop.bodies().await.len(), 1);
}

#[tokio::test]
async fn stops_when_continuation_hop_repeats_start_token() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(sse_events(&[
            text_chunk("A", json!({})),
            cont_chunk("repeat"),
        ])),
        ScriptedResponse::Sse(sse_events(&[cont_chunk("repeat")])),
        ScriptedResponse::Sse(sse_events(&[text_chunk(
            "B",
            json!({ "finishReason": "STOP" }),
        )])),
    ]);
    let err = client_with(transport.clone())
        .generate(continued_request())
        .await
        .unwrap_err();
    let tokens: Vec<Option<String>> = transport
        .bodies()
        .await
        .iter()
        .map(|b| {
            b.get("continuationToken")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(tokens, vec![None, Some("repeat".into())]);
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    assert_eq!(
        err.message(),
        "Gemini continued the response with a repeated token"
    );
    assert!(err.is_retryable());
}

#[tokio::test]
async fn reconnects_three_times_without_progress_and_surfaces_last_disconnect() {
    let stalled = sse_events(&[text_chunk("", json!({ "continuationToken": "repeat" }))]);
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(sse_events(&[cont_chunk("repeat")])),
        ScriptedResponse::Dropped(stalled.clone()),
        ScriptedResponse::Sse(stalled.clone()),
        ScriptedResponse::Dropped(stalled.clone()),
        ScriptedResponse::Sse(stalled),
        ScriptedResponse::Sse(sse_events(&[text_chunk(
            "DONE",
            json!({ "finishReason": "STOP" }),
        )])),
    ]);
    let err = client_with(transport.clone())
        .generate(continued_request())
        .await
        .unwrap_err();
    let tokens: Vec<Option<String>> = transport
        .bodies()
        .await
        .iter()
        .map(|b| {
            b.get("continuationToken")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(
        tokens,
        vec![
            None,
            Some("repeat".into()),
            Some("repeat".into()),
            Some("repeat".into()),
            Some("repeat".into()),
        ]
    );
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    assert!(err.message().contains("connection reset"));
    let http = err.http().expect("dropped hop HTTP context");
    assert_eq!(
        http.headers.get("x-request-id").map(String::as_str),
        Some("req-3")
    );
    assert!(err.is_retryable());
}

#[tokio::test]
async fn stops_after_three_eof_reconnects_without_advancing_token() {
    let stalled = sse_events(&[text_chunk("", json!({ "continuationToken": "repeat" }))]);
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(sse_events(&[cont_chunk("repeat")])),
        ScriptedResponse::Sse(stalled.clone()),
        ScriptedResponse::Sse(stalled.clone()),
        ScriptedResponse::Sse(stalled.clone()),
        ScriptedResponse::Sse(stalled),
        ScriptedResponse::Sse(sse_events(&[text_chunk(
            "DONE",
            json!({ "finishReason": "STOP" }),
        )])),
    ]);
    let err = client_with(transport.clone())
        .generate(continued_request())
        .await
        .unwrap_err();
    assert_eq!(transport.bodies().await.len(), 5);
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    assert_eq!(
        err.message(),
        "Gemini stream ended without advancing its continuation token"
    );
    assert!(err.is_retryable());
}

#[tokio::test]
async fn resets_reconnect_budget_after_new_checkpoint() {
    let stall = |tok: &str| sse_events(&[text_chunk("", json!({ "continuationToken": tok }))]);
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(sse_events(&[cont_chunk("t1")])),
        ScriptedResponse::Sse(stall("t1")),
        ScriptedResponse::Dropped(stall("t1")),
        ScriptedResponse::Sse(stall("t1")),
        ScriptedResponse::Sse(sse_events(&[text_chunk(
            "A",
            json!({ "continuationToken": "t2" }),
        )])),
        ScriptedResponse::Sse(stall("t2")),
        ScriptedResponse::Sse(stall("t2")),
        ScriptedResponse::Sse(stall("t2")),
        ScriptedResponse::Sse(sse_events(&[text_chunk(
            "B",
            json!({ "finishReason": "STOP" }),
        )])),
    ]);
    let res = client_with(transport.clone())
        .generate(continued_request())
        .await
        .unwrap();
    let tokens: Vec<Option<String>> = transport
        .bodies()
        .await
        .iter()
        .map(|b| {
            b.get("continuationToken")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(
        tokens,
        vec![
            None,
            Some("t1".into()),
            Some("t1".into()),
            Some("t1".into()),
            Some("t1".into()),
            Some("t2".into()),
            Some("t2".into()),
            Some("t2".into()),
            Some("t2".into()),
        ]
    );
    assert_eq!(res.message.text(), "AB");
    assert_eq!(
        res.finish,
        FinishDetails::new(FinishReason::Stop).with_raw("STOP")
    );
}

#[tokio::test]
async fn reports_first_request_input_with_all_four_hop_outputs() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(sse_events(&[
            json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "" }] }, "finishReason": "CONTINUATION", "continuationToken": "token-1" }], "usageMetadata": { "promptTokenCount": 142, "toolUsePromptTokenCount": 5, "candidatesTokenCount": 32768, "totalTokenCount": 32915 } }),
        ])),
        ScriptedResponse::Sse(sse_events(&[
            json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "" }] }, "finishReason": "CONTINUATION", "continuationToken": "token-2" }], "usageMetadata": { "promptTokenCount": 32910, "candidatesTokenCount": 32768, "totalTokenCount": 65678 } }),
        ])),
        ScriptedResponse::Sse(sse_events(&[
            json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "" }] }, "finishReason": "CONTINUATION", "continuationToken": "token-3" }], "usageMetadata": { "promptTokenCount": 65678, "cachedContentTokenCount": 32911, "candidatesTokenCount": 32768, "totalTokenCount": 98446 } }),
        ])),
        ScriptedResponse::Sse(sse_events(&[
            json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "b" }] }, "finishReason": "STOP" }], "usageMetadata": { "promptTokenCount": 98446, "cachedContentTokenCount": 65679, "toolUsePromptTokenCount": 7, "candidatesTokenCount": 7257, "totalTokenCount": 105710 } }),
        ])),
    ]);
    let res = client_with(transport)
        .generate(continued_request())
        .await
        .unwrap();
    let u = res.usage.unwrap();
    assert_eq!(u.input_tokens, Some(147));
    assert_eq!(u.output_tokens, Some(105561));
    assert_eq!(u.total_tokens, Some(105708));
    assert_eq!(u.native.as_ref().unwrap()["google"]["requests"], 4);
}

#[tokio::test(start_paused = true)]
async fn does_not_resume_response_cut_off_by_its_own_timeout() {
    let stalled = Arc::new(Notify::new());
    let first_chunk = sse_events(&[text_chunk(
        "THIRTEEN",
        json!({ "continuationToken": "checkpoint-1" }),
    )]);
    let transport = ScriptedTransport::new(vec![ScriptedResponse::StallAfter {
        first: first_chunk,
        notify: stalled.clone(),
    }]);
    let client = client_with(transport.clone());

    let req = continued_request().http(HttpOptions::default().timeout(TimeoutConfig {
        total: Some(Timeout::Duration(Duration::from_secs(1))),
        headers: None,
        chunk: None,
    }));

    let handle = tokio::spawn(async move { client.generate(req).await });
    stalled.notified().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    let err = handle.await.unwrap().unwrap_err();

    assert!(matches!(err.reason(), AiErrorReason::Timeout { .. }));
    assert_eq!(transport.bodies().await.len(), 1);
}

#[tokio::test]
async fn continues_split_gemini_responses_with_vertex_body() {
    let transport = ScriptedTransport::new(vec![
        ScriptedResponse::Sse(sse_events(&[text_chunk(
            "Hel",
            json!({ "finishReason": "CONTINUATION", "continuationToken": "token-1" }),
        )])),
        ScriptedResponse::Sse(sse_events(&[text_chunk(
            "lo.",
            json!({ "finishReason": "STOP" }),
        )])),
    ]);
    let model = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .project("vertex-project")
        .labels([("component", "opencode")])
        .service_tier("flex")
        .build()
        .model("gemini-test")
        .unwrap();

    let (events, res) = collect_events_and_response(
        &client_with(transport.clone()),
        Request::prompt(model, "Say hello."),
    )
    .await;
    assert_eq!(res.message.text(), "Hello.");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::TextStart(_)))
            .count(),
        1
    );
    let bodies = transport.bodies().await;
    assert_eq!(bodies[0]["labels"], json!({ "component": "opencode" }));
    assert!(bodies[0].get("serviceTier").is_none());
    let mut expected = bodies[0].clone();
    expected["continuationToken"] = json!("token-1");
    assert_eq!(bodies[1], expected);
}

#[test]
fn usage_visible_output_and_reasoning_part() {
    let u = Usage {
        input_tokens: Some(5),
        output_tokens: Some(3),
        reasoning_tokens: Some(1),
        ..Usage::default()
    };
    assert_eq!(u.visible_output_tokens(), 2);
    assert_eq!(ReasoningPart::new("think").text, "think");
}

#[test]
fn encodes_google_hosted_tools_and_rejects_unknown_native_tools() {
    let model = gemini_model("gemini-2.5-flash");
    let read = ToolDefinition::new("read", "Read.", schema_map(json!({ "type": "object" })));
    let body = offline_client()
        .compile_request(
            &Request::prompt(model.clone(), "Hi")
                .tools([
                    read,
                    google::google_search(google::GoogleSearchOptions::default()),
                    google::url_context(),
                    google::code_execution(),
                ])
                .tool_choice(ToolChoice::auto()),
        )
        .unwrap()
        .body;
    assert_eq!(
        body["tools"],
        json!([
            { "functionDeclarations": [{ "name": "read", "description": "Read.", "parametersJsonSchema": { "type": "object" } }] },
            { "googleSearch": {} },
            { "urlContext": {} },
            { "codeExecution": {} },
        ])
    );
    assert_eq!(
        body["toolConfig"],
        json!({ "functionCallingConfig": { "mode": "AUTO" } })
    );

    let hosted_only = offline_client()
        .compile_request(
            &Request::prompt(model.clone(), "Hi")
                .tools([google::google_search(
                    google::GoogleSearchOptions::default()
                        .search_types(["web_search", "image_search"]),
                )])
                .tool_choice(ToolChoice::auto()),
        )
        .unwrap()
        .body;
    assert_eq!(
        hosted_only["tools"],
        json!([{ "googleSearch": { "searchTypes": { "webSearch": {}, "imageSearch": {} } } }])
    );
    assert!(hosted_only.get("toolConfig").is_none());

    for bad in [
        ToolDefinition::hosted(
            "file_search",
            "Bad.",
            "google",
            json!({ "type": "file_search" }),
        ),
        ToolDefinition::hosted(
            "web_search",
            "Foreign.",
            "meta",
            json!({ "type": "web_search" }),
        ),
        google::google_search(
            google::GoogleSearchOptions::default().search_types(["enterprise_web_search"]),
        ),
    ] {
        let err = offline_client()
            .compile_request(&Request::prompt(model.clone(), "Hi").tools([bad]))
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    }
}

#[tokio::test]
async fn decodes_and_replays_code_execution_parts() {
    let model = gemini_model("gemini-2.5-flash");
    let transport = ScriptedTransport::new(vec![ScriptedResponse::Sse(sse_events(&[
        json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "executableCode": { "id": "call_1", "language": "PYTHON", "code": "print(2 + 2)\n" },
                        "thoughtSignature": "sig_1"
                    }]
                }
            }]
        }),
        json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "codeExecutionResult": { "id": "call_1", "outcome": "OUTCOME_OK", "output": "4\n" }
                    }]
                }
            }]
        }),
        json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "executableCode": { "language": "PYTHON", "code": "x = 1" } },
                        { "codeExecutionResult": { "outcome": "OUTCOME_OK" } },
                        { "text": "4" }
                    ]
                },
                "finishReason": "STOP"
            }]
        }),
    ]))]);

    let res = client_with(transport)
        .generate(Request::prompt(model.clone(), "Compute").tools([google::code_execution()]))
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    match (&res.message.content[2], &res.message.content[3]) {
        (AssistantContentPart::ToolCall(c), AssistantContentPart::ToolResult(r)) => {
            assert_eq!(c.provider_executed, Some(true));
            assert_eq!(r.provider_executed, Some(true));
            assert_eq!(c.id, r.id);
        }
        other => panic!("expected paired code_execution call/result, got {other:?}"),
    }

    let replay = offline_client()
        .compile_request(
            &Request::messages(
                model,
                [
                    Message::user("Compute"),
                    Message::Assistant(res.message),
                    Message::user("Next"),
                ],
            )
            .tools([google::code_execution()]),
        )
        .unwrap()
        .body;
    assert_eq!(
        replay["contents"][1],
        json!({
            "role": "model",
            "parts": [
                { "executableCode": { "language": "PYTHON", "code": "print(2 + 2)\n" }, "thoughtSignature": "sig_1" },
                { "codeExecutionResult": { "outcome": "OUTCOME_OK", "output": "4\n" } },
                { "executableCode": { "language": "PYTHON", "code": "x = 1" } },
                { "codeExecutionResult": { "outcome": "OUTCOME_OK" } },
                { "text": "4" },
            ]
        })
    );
}
