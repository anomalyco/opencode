//! Edge-case, error, timeout (fake clock), abort, strict decoder, sanitizer, auth,
//! and native pass-through tests for the Tier 2 regional multi-API provider fleet.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::{
    alibaba, google_vertex, meta, minimax, mistral, moonshot, openai, opencode, openrouter, zai,
    zai_coding_plan,
};
use opencode_ai::transport::BoxFuture;
use opencode_ai::transport::{HttpRequest, HttpResponse, TransportError};
use opencode_ai::{
    AiErrorReason, AssistantContentPart, AssistantMessage, AuthSource, Client, FinishReason,
    HttpOptions, MediaAsset, MediaPart, Message, StreamEvent, TextPart, TextRequest, Timeout,
    TimeoutOptions, ToolCallPart, ToolDefinition, ToolResultContentPart, ToolResultPart,
    ToolResultValue, Transport,
};
use opencode_ai_replay::{CassetteTransport, ReplayOptions};
use serde_json::{Map, Value, json};

struct FixedSseTransport {
    body: String,
}

impl Transport for FixedSseTransport {
    fn send<'a>(
        &'a self,
        _request: HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, TransportError>> {
        let body = self.body.clone();
        Box::pin(async move {
            let mut headers = BTreeMap::new();
            headers.insert("content-type".into(), "text/event-stream".into());
            let stream = futures_util::stream::iter(vec![Ok(Bytes::from(body))]);
            Ok(HttpResponse {
                status: 200,
                headers,
                body: Box::pin(stream),
            })
        })
    }
}

fn client_with_sse(body: &str) -> Client {
    Client::builder()
        .transport(Arc::new(FixedSseTransport {
            body: body.to_owned(),
        }))
        .no_retry()
        .build()
        .unwrap()
}

fn offline_client() -> Client {
    struct Unused;
    impl Transport for Unused {
        fn send<'a>(
            &'a self,
            _request: HttpRequest,
        ) -> BoxFuture<'a, Result<HttpResponse, TransportError>> {
            Box::pin(async { Err(TransportError::new("Unexpected HTTP call")) })
        }
    }
    Client::builder()
        .transport(Arc::new(Unused))
        .build()
        .unwrap()
}

// =============================================================================
// 1. Stream decode errors & unknown event tolerance across Chat/Messages/Responses
// =============================================================================

#[tokio::test]
async fn messages_stream_handles_malformed_json_missing_ids_and_error_events() {
    let provider = alibaba::Alibaba::region(alibaba::REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture");
    let model = provider.messages("qwen3.8-max");

    // Malformed JSON -> InvalidOutput
    let err = client_with_sse("event: message_start\ndata: {not-json\n\n")
        .generate(TextRequest::prompt(model.clone(), "hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // Missing tool_use id -> InvalidOutput
    let err = client_with_sse(
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"name\":\"f\"}}\n\n",
    )
    .generate(TextRequest::prompt(model.clone(), "hi"))
    .await
    .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // Mid-stream error event -> classified provider error (overloaded -> retryable!)
    let err = client_with_sse(
        "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n",
    )
    .generate(TextRequest::prompt(model.clone(), "hi"))
    .await
    .unwrap_err();
    assert!(err.is_retryable());

    // Unknown SSE event types & untyped keep-alive frames are tolerated
    let sse = concat!(
        "data: {\"keepalive\":true}\n\n",
        "event: future_event\ndata: {\"type\":\"future_event\",\"x\":1}\n\n",
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"content\":[],\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"future_delta\",\"foo\":1}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let res = client_with_sse(sse)
        .generate(TextRequest::prompt(model, "hi"))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "ok");
    assert_eq!(res.finish.reason, FinishReason::Stop);
}

#[tokio::test]
async fn responses_stream_handles_errors_missing_item_id_and_unknown_events() {
    let provider = alibaba::Alibaba::region(alibaba::REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture");
    let model = provider.responses("qwen3.8-max");

    // Malformed JSON -> InvalidOutput
    let err = client_with_sse("data: {broken\n\n")
        .generate(TextRequest::prompt(model.clone(), "hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // Missing item_id on text delta -> InvalidOutput
    let err =
        client_with_sse("data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\n")
            .generate(TextRequest::prompt(model.clone(), "hi"))
            .await
            .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // Invalid web_extractor_call (non-string urls) -> InvalidOutput
    let err = client_with_sse(
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"web_extractor_call\",\"id\":\"e1\",\"urls\":[123]}}\n\n",
    )
    .generate(TextRequest::prompt(model.clone(), "hi"))
    .await
    .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // response.failed with rate limit -> retryable
    let err = client_with_sse(
        "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"Slow down\"}}}\n\n",
    )
    .generate(TextRequest::prompt(model.clone(), "hi"))
    .await
    .unwrap_err();
    assert!(err.is_retryable());

    // Unknown events & untyped keep-alive tolerated
    let sse = concat!(
        "data: {\"keepalive\":true}\n\n",
        "data: {\"type\":\"response.future_event\",\"value\":42}\n\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\"}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"item_id\":\"msg_1\",\"delta\":\"hello\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello\"}]}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\"}}\n\n"
    );
    let res = client_with_sse(sse)
        .generate(TextRequest::prompt(model, "hi"))
        .await
        .unwrap();
    assert_eq!(res.message.text(), "hello");
    assert_eq!(res.finish.reason, FinishReason::Stop);
}

#[tokio::test]
async fn chat_stream_classifies_inline_error_object() {
    let model = moonshot::Moonshot::from_env()
        .api_key("fixture")
        .model("kimi-k3");
    let err =
        client_with_sse("data: {\"error\":{\"message\":\"Rate limit exceeded\",\"code\":429}}\n\n")
            .generate(TextRequest::prompt(model, "hi"))
            .await
            .unwrap_err();
    assert!(err.is_retryable());
}

#[tokio::test]
async fn meta_responses_rejects_malformed_annotations_and_empty_image_data() {
    let model = meta::Meta::from_env()
        .api_key("fixture")
        .model("muse-spark-1.3");

    // Malformed annotations (not an array) -> InvalidOutput
    let err = client_with_sse(
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hi\",\"annotations\":\"bad\"}]}}\n\n",
    )
    .generate(TextRequest::prompt(model.clone(), "hi"))
    .await
    .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // Missing/non-array content, non-object content part, and null annotations -> InvalidOutput
    for item in [
        r#"{"id":"msg_1","type":"message","role":"assistant"}"#,
        r#"{"id":"msg_1","type":"message","role":"assistant","content":"bad"}"#,
        r#"{"id":"msg_1","type":"message","role":"assistant","content":["bad"]}"#,
        r#"{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"output_text","text":"hi","annotations":null}]}"#,
    ] {
        let sse = format!(
            "data: {{\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{item}}}\n\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"r1\"}}}}\n\n"
        );
        let err = client_with_sse(&sse)
            .generate(TextRequest::prompt(model.clone(), "hi"))
            .await
            .unwrap_err();
        assert!(
            matches!(err.reason(), AiErrorReason::InvalidOutput { .. }),
            "expected InvalidOutput for {item}, got {err:?}"
        );
        assert_eq!(err.message(), "Meta returned invalid message annotations");
    }

    // Image generation item with null/missing result -> InvalidOutput
    let err = client_with_sse(
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"ig_1\",\"type\":\"image_generation_call\",\"result\":null}}\n\n",
    )
    .generate(TextRequest::prompt(model, "draw"))
    .await
    .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

#[tokio::test]
async fn meta_and_alibaba_responses_web_search_null_action_and_meta_assistant_native() {
    let sse = concat!(
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"ws_1\",\"type\":\"web_search_call\",\"status\":\"completed\",\"action\":null}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\"}}\n\n",
    );
    let meta_model = meta::Meta::from_env()
        .api_key("fixture")
        .model("muse-spark-1.3");
    let alibaba_model = alibaba::Alibaba::region(alibaba::REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture")
        .responses("qwen-plus");

    for model in [meta_model.clone(), alibaba_model] {
        let resp = client_with_sse(sse)
            .generate(TextRequest::prompt(model, "search"))
            .await
            .unwrap();
        let call = resp
            .message
            .content
            .iter()
            .find_map(|p| match p {
                AssistantContentPart::ToolCall(tc) if tc.name == "web_search" => Some(tc),
                _ => None,
            })
            .expect("expected web_search tool call");
        assert_eq!(call.input, json!({}));
    }

    // Meta Responses preserves AssistantMessage.native when rewriting messages.
    let mut inner = Map::new();
    inner.insert("itemId".into(), json!("msg_a1"));
    inner.insert("phase".into(), json!("final_answer"));
    let mut native = BTreeMap::new();
    native.insert("meta".into(), inner);
    let assistant = AssistantMessage::new(vec![AssistantContentPart::Text(TextPart::new("done"))])
        .native(native);
    let compiled = Client::default()
        .compile_request(&TextRequest::messages(
            meta_model,
            [Message::Assistant(assistant)],
        ))
        .unwrap();
    assert_eq!(compiled.body["input"][0]["id"], "msg_a1");
    assert_eq!(compiled.body["input"][0]["phase"], "final_answer");
}

// =============================================================================
// 2. Fake-clock timeouts (headers & chunk) and abort/drop cancellation
// =============================================================================

#[tokio::test(start_paused = true)]
async fn enforces_headers_and_chunk_timeouts_with_fake_clock() {
    struct HangingHeaders;
    impl Transport for HangingHeaders {
        fn send<'a>(
            &'a self,
            _request: HttpRequest,
        ) -> BoxFuture<'a, Result<HttpResponse, TransportError>> {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Err(TransportError::new("never reached"))
            })
        }
    }

    let client = Client::builder()
        .transport(Arc::new(HangingHeaders))
        .no_retry()
        .build()
        .unwrap();
    let model = zai::Zai::from_env().api_key("fixture").model("glm-5.3");
    let req =
        TextRequest::prompt(model, "hi").http(HttpOptions::default().timeout(TimeoutOptions {
            headers: Some(Timeout::Duration(Duration::from_secs(2))),
            chunk: None,
            total: None,
        }));
    let err = client.generate(req).await.unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Timeout { .. }));
    assert!(err.is_retryable());

    struct HangingChunk;
    impl Transport for HangingChunk {
        fn send<'a>(
            &'a self,
            _request: HttpRequest,
        ) -> BoxFuture<'a, Result<HttpResponse, TransportError>> {
            Box::pin(async {
                let mut headers = BTreeMap::new();
                headers.insert("content-type".into(), "text/event-stream".into());
                let stream = futures_util::stream::unfold(0u8, |step| async move {
                    if step == 0 {
                        Some((
                            Ok(Bytes::from(
                                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"content\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
                            )),
                            1,
                        ))
                    } else {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        None
                    }
                });
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(stream),
                })
            })
        }
    }

    let client = Client::builder()
        .transport(Arc::new(HangingChunk))
        .no_retry()
        .build()
        .unwrap();
    let model = minimax::MiniMax::from_env()
        .api_key("fixture")
        .model("MiniMax-M3");
    let req =
        TextRequest::prompt(model, "hi").http(HttpOptions::default().timeout(TimeoutOptions {
            headers: Some(Timeout::Duration(Duration::from_secs(5))),
            chunk: Some(Timeout::Duration(Duration::from_secs(3))),
            total: None,
        }));
    let err = client.generate(req).await.unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Timeout { .. }));
}

#[tokio::test]
async fn dropping_stream_cancels_underlying_body_stream() {
    let dropped = Arc::new(AtomicBool::new(false));
    struct DropGuard(Arc<AtomicBool>);
    impl Drop for DropGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct InfiniteSse {
        dropped: Arc<AtomicBool>,
    }
    impl Transport for InfiniteSse {
        fn send<'a>(
            &'a self,
            _request: HttpRequest,
        ) -> BoxFuture<'a, Result<HttpResponse, TransportError>> {
            let guard = DropGuard(self.dropped.clone());
            Box::pin(async move {
                let mut headers = BTreeMap::new();
                headers.insert("content-type".into(), "text/event-stream".into());
                let stream = futures_util::stream::unfold(guard, |g| async move {
                    Some((
                        Ok(Bytes::from(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n",
                        )),
                        g,
                    ))
                });
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(stream),
                })
            })
        }
    }

    let client = Client::builder()
        .transport(Arc::new(InfiniteSse {
            dropped: dropped.clone(),
        }))
        .build()
        .unwrap();
    let model = zai::Zai::from_env().api_key("fixture").model("glm-5.3");
    let mut stream = client
        .stream(TextRequest::prompt(model, "hi"))
        .await
        .unwrap();
    let first = stream.next().await.unwrap().unwrap();
    assert!(matches!(first, StreamEvent::TextStart(_)));
    drop(stream);
    assert!(dropped.load(Ordering::SeqCst));
}

// =============================================================================
// 3. Unknown native pass-through & http.body overlay across all Tier 2 providers
// =============================================================================

#[test]
fn unknown_native_options_pass_through_and_http_body_wins_across_tier2_providers() {
    let client = offline_client();
    let ali = alibaba::Alibaba::region(alibaba::REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("k");
    let meta_p = meta::Meta::from_env().api_key("k");
    let moon_p = moonshot::Moonshot::from_env().api_key("k");
    let mini_p = minimax::MiniMax::from_env().api_key("k");
    let zai_plan = zai_coding_plan::ZaiCodingPlan::from_env().api_key("k");
    let models = [
        ali.model("qwen3.8-max"),
        ali.messages("qwen3.8-max"),
        ali.responses("qwen3.8-max"),
        meta_p.model("muse-spark-1.3"),
        meta_p.chat("muse-spark-1.3"),
        meta_p.messages("muse-spark-1.3"),
        moon_p.model("kimi-k3"),
        moon_p.messages("kimi-k3"),
        moon_p.responses("kimi-k3"),
        mini_p.model("MiniMax-M3"),
        mini_p.chat("MiniMax-M3"),
        mini_p.responses("MiniMax-M3"),
        zai::Zai::from_env().api_key("k").model("glm-5.3"),
        zai_plan.model("glm-5.3"),
        zai_plan.messages("glm-5.3"),
        zai_plan.responses("glm-5.3"),
    ];

    for model in models {
        let compiled = client
            .compile_request(
                &TextRequest::prompt(model.clone(), "hi").http(
                    HttpOptions::default()
                        .body(json!({
                            "future_flag": "from_first",
                            "nested_extra": { "nested": true }
                        }))
                        .body(json!({
                            "future_flag": "from_overlay",
                            "overlay_only": 123
                        })),
                ),
            )
            .unwrap();

        assert_eq!(
            compiled.body["nested_extra"],
            json!({ "nested": true }),
            "{}/{}",
            model.provider(),
            model.api().name()
        );
        assert_eq!(compiled.body["future_flag"], "from_overlay");
        assert_eq!(compiled.body["overlay_only"], 123);
    }
}

// =============================================================================
// 4. Media inputs and tool results
// =============================================================================

#[test]
fn chat_audio_uses_each_protocols_format_and_tool_placement() {
    let client = offline_client();
    let messages = [
        Message::user_parts([MediaPart::new(MediaAsset::from_bytes(
            Bytes::from_static(b"RIFF"),
            "audio/x-wav",
        ))
        .into()]),
        Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
            ToolCallPart::new("Ab12Cd34E", "read", json!({})),
        )])),
        Message::tool(ToolResultPart::new(
            "Ab12Cd34E",
            "read",
            ToolResultValue::Content {
                value: vec![ToolResultContentPart::File {
                    uri: Some("data:audio/mpeg;base64,SUQz".into()),
                    data: None,
                    mime: "audio/mpeg".into(),
                    filename: None,
                }],
            },
        )),
    ];
    let compile = |model| {
        client
            .compile_request(&TextRequest::messages(model, messages.clone()))
            .unwrap()
            .body
    };
    let openai = openai::OpenAi::from_env()
        .api_key("fixture")
        .chat("gpt-audio");
    let alibaba = alibaba::Alibaba::region(alibaba::REGION_AP_SOUTHEAST_1)
        .unwrap()
        .api_key("fixture")
        .model("qwen-omni-turbo");
    for (model, wav, mp3) in [
        (openai, "UklGRg==", "SUQz"),
        (
            alibaba,
            "data:audio/x-wav;base64,UklGRg==",
            "data:audio/mpeg;base64,SUQz",
        ),
    ] {
        let body = compile(model);
        let parts = &body["messages"];
        assert_eq!(
            parts[0]["content"][0],
            json!({"type":"input_audio","input_audio":{"format":"wav","data":wav}})
        );
        assert_eq!(parts[2]["role"], "tool");
        assert_eq!(parts[3]["role"], "user");
        assert_eq!(
            parts[3]["content"][0],
            json!({"type":"input_audio","input_audio":{"format":"mp3","data":mp3}})
        );
    }
    let mistral = mistral::Mistral::from_env()
        .api_key("fixture")
        .model("voxtral-small-latest");
    let vertex = google_vertex::GoogleVertex::builder()
        .access_token("fixture")
        .location("us-central1")
        .project("test")
        .build()
        .model_with("voxtral-small-latest", ModelDefinition::api("mistral-chat"))
        .unwrap();
    for model in [mistral, vertex] {
        let body = compile(model);
        let parts = &body["messages"];
        assert_eq!(
            parts[0]["content"][0],
            json!({"type":"input_audio","input_audio":"UklGRg=="})
        );
        assert_eq!(parts[2]["role"], "tool");
        assert_eq!(
            parts[2]["content"][0],
            json!({"type":"input_audio","input_audio":"SUQz"})
        );
    }
    let meta = compile(
        meta::Meta::from_env()
            .api_key("fixture")
            .model("muse-spark-1.3"),
    );
    assert_eq!(
        meta["input"][0]["content"][0],
        json!({"type":"input_audio","audio_url":"data:audio/x-wav;base64,UklGRg=="})
    );
}

#[test]
fn meta_lifts_tool_result_audio_but_not_images_on_meta_and_gateways() {
    let client = offline_client();
    let file = |uri: &str, mime: &str| ToolResultContentPart::File {
        uri: Some(uri.into()),
        data: None,
        mime: mime.into(),
        filename: None,
    };
    let request = |model| {
        TextRequest::messages(
            model,
            [
                Message::assistant(AssistantMessage::new(vec![
                    AssistantContentPart::ToolCall(ToolCallPart::new("c1", "read", json!({}))),
                    AssistantContentPart::ToolCall(ToolCallPart::new("c2", "read", json!({}))),
                ])),
                Message::tool(ToolResultPart::new(
                    "c1",
                    "read",
                    ToolResultValue::Content {
                        value: vec![
                            ToolResultContentPart::Text {
                                text: "clip.wav".into(),
                            },
                            file("data:audio/wav;base64,UklGRg==", "audio/wav"),
                            file("data:image/png;base64,AAECAw==", "image/png"),
                        ],
                    },
                )),
                Message::tool(ToolResultPart::new(
                    "c2",
                    "read",
                    ToolResultValue::Content {
                        value: vec![file("data:audio/mpeg;base64,SUQz", "audio/mpeg")],
                    },
                )),
            ],
        )
    };

    // A gateway's Muse model (OpenCode Zen, on the OpenAI Responses protocol) gets the Meta workaround.
    let zen = opencode::OpenCode::from_env()
        .api_key("fixture")
        .model("muse-wonder-1.0");
    let input = client.compile_request(&request(zen)).unwrap().body["input"].clone();
    let input = input.as_array().unwrap();
    assert_eq!(
        input[2]["output"],
        json!([
            { "type": "input_text", "text": "clip.wav" },
            { "type": "input_image", "image_url": "data:image/png;base64,AAECAw==", "detail": "auto" }
        ])
    );
    assert_eq!(
        input[3]["output"],
        json!("Audio attached in the following user message.")
    );
    assert_eq!(
        input[4],
        json!({
            "type": "message",
            "role": "user",
            "content": [
                { "type": "input_audio", "audio_url": "data:audio/wav;base64,UklGRg==" },
                { "type": "input_audio", "audio_url": "data:audio/mpeg;base64,SUQz" }
            ]
        })
    );

    // Meta's own API moves native audio parts.
    let meta_model = meta::Meta::from_env()
        .api_key("fixture")
        .model("muse-spark-1.3");
    let input = client.compile_request(&request(meta_model)).unwrap().body["input"].clone();
    let last = input.as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["role"], "user");
    assert_eq!(
        last["content"],
        json!([
            { "type": "input_audio", "audio_url": "data:audio/wav;base64,UklGRg==" },
            { "type": "input_audio", "audio_url": "data:audio/mpeg;base64,SUQz" }
        ])
    );

    // A gateway on the generic Responses route moves it too.
    let gateway = openrouter::OpenRouter::from_env()
        .api_key("fixture")
        .model_with("meta/muse-spark-1.3", ModelDefinition::api("responses"))
        .unwrap();
    let input = client.compile_request(&request(gateway)).unwrap().body["input"].clone();
    let last = input.as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["role"], "user");
    assert_eq!(
        last["content"][0]["file_data"],
        "data:audio/wav;base64,UklGRg=="
    );

    // Other models keep audio in the tool output.
    let gpt = openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-6.3-astra");
    let input = client.compile_request(&request(gpt)).unwrap().body["input"].clone();
    let last = input.as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["type"], "function_call_output");
    assert_eq!(
        last["output"],
        json!([{ "type": "input_audio", "audio_url": "data:audio/mpeg;base64,SUQz" }])
    );
}

#[test]
fn meta_lifts_videos_from_tool_results_and_strips_pending_commentary_phase() {
    let client = offline_client();
    let provider = meta::Meta::from_env().api_key("fixture");

    // Meta Responses: video lifted out of function_call_output into trailing user message
    let resp_model = provider.model("muse-spark-1.3");
    let compiled = client
        .compile_request(&TextRequest::messages(
            resp_model.clone(),
            [
                Message::user("Watch the clip"),
                Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
                    ToolCallPart::new("c1", "fetch_video", json!({})),
                )])),
                Message::tool(ToolResultPart::new(
                    "c1",
                    "fetch_video",
                    ToolResultValue::Content {
                        value: vec![ToolResultContentPart::File {
                            uri: Some("https://example.com/clip.mp4".into()),
                            data: None,
                            mime: "video/mp4".into(),
                            filename: None,
                        }],
                    },
                )),
            ],
        ))
        .unwrap();
    let input = compiled.body["input"].as_array().unwrap();
    assert_eq!(
        input[2],
        json!({
            "type": "function_call_output",
            "call_id": "c1",
            "output": "Video attached in the following user message."
        })
    );
    assert_eq!(
        input[3],
        json!({
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_video", "video_url": "https://example.com/clip.mp4" }]
        })
    );

    // Meta Messages: video lifted out of tool_result into enclosing user message content
    let msg_model = provider.messages("muse-spark-1.3");
    let compiled_msg = client
        .compile_request(&TextRequest::messages(
            msg_model,
            [
                Message::user("Watch the clip"),
                Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
                    ToolCallPart::new("c1", "fetch_video", json!({})),
                )])),
                Message::tool(ToolResultPart::new(
                    "c1",
                    "fetch_video",
                    ToolResultValue::Content {
                        value: vec![
                            ToolResultContentPart::Text {
                                text: "Clip attached".into(),
                            },
                            ToolResultContentPart::File {
                                uri: Some("https://example.com/clip.mp4".into()),
                                data: None,
                                mime: "video/mp4".into(),
                                filename: None,
                            },
                        ],
                    },
                )),
            ],
        ))
        .unwrap();
    let last_msg = compiled_msg.body["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    let content = last_msg["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], "tool_result");
    assert_eq!(
        content[0]["content"],
        json!([{ "type": "text", "text": "Clip attached" }])
    );
    assert_eq!(content[1]["type"], "video");

    // Meta pending commentary phase stripped after tool call, preserved before tool call
    let mut before_text = TextPart::new("Checking...");
    let mut m1 = Map::new();
    m1.insert("phase".into(), json!("commentary"));
    let mut n1 = BTreeMap::new();
    n1.insert("meta".into(), m1);
    before_text.native = Some(n1);

    let mut after_text = TextPart::new("Waiting...");
    let mut m2 = Map::new();
    m2.insert("phase".into(), json!("commentary"));
    let mut n2 = BTreeMap::new();
    n2.insert("meta".into(), m2);
    after_text.native = Some(n2);

    let compiled_phase = client
        .compile_request(&TextRequest::messages(
            resp_model,
            [
                Message::user("Hi"),
                Message::assistant(AssistantMessage::new(vec![
                    AssistantContentPart::Text(before_text),
                    AssistantContentPart::ToolCall(ToolCallPart::new("c1", "f", json!({}))),
                    AssistantContentPart::Text(after_text),
                ])),
            ],
        ))
        .unwrap();
    let items = compiled_phase.body["input"].as_array().unwrap();
    assert_eq!(items[1]["phase"], "commentary");
    assert!(items[3].get("phase").is_none());
}

// =============================================================================
// 5. Moonshot tool schema sanitizer edge cases & auth resolution edge cases
// =============================================================================

#[test]
fn moonshot_tool_schema_sanitizer_handles_enum_null_ref_tuples_and_empty_root() {
    let client = offline_client();
    let model = moonshot::Moonshot::from_env()
        .api_key("fixture")
        .model("kimi-k3");
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "not": { "type": "null" },
        "properties": {
            "status": { "enum": ["open", "closed"] },
            "nullable": { "enum": ["a", null] },
            "tuple": { "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "number" }, "unevaluatedItems": false },
            "ref_field": { "$ref": "#/$defs/Item", "description": "dropped on $ref" }
        }
    }))
    .unwrap();
    let compiled = client
        .compile_request(
            &TextRequest::prompt(model, "hi").tools([ToolDefinition::new("t", "desc", schema)]),
        )
        .unwrap();
    let params = &compiled.body["tools"][0]["function"]["parameters"];
    assert_eq!(params["type"], "object");
    assert!(params.get("not").is_none());
    assert_eq!(params["properties"]["status"]["type"], "string");
    assert_eq!(
        params["properties"]["nullable"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(
        params["properties"]["tuple"]["items"],
        json!({ "anyOf": [{ "type": "string" }, { "type": "number" }] })
    );
    assert!(params["properties"]["tuple"].get("prefixItems").is_none());
    assert!(
        params["properties"]["tuple"]
            .get("unevaluatedItems")
            .is_none()
    );
    assert_eq!(
        params["properties"]["ref_field"],
        json!({ "$ref": "#/$defs/Item" })
    );
}

#[test]
fn missing_env_auth_reports_typed_authentication_error_and_per_request_key_overrides() {
    let client = offline_client();
    let model = moonshot::Moonshot::from_env()
        .auth(AuthSource::bearer_env([
            "__OPENCODE_NONEXISTENT_TEST_KEY__",
        ]))
        .model("kimi-k3");

    let err = client
        .compile_request(&TextRequest::prompt(model.clone(), "hi"))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Authentication));
    assert_eq!(err.code(), Some("missing_moonshotai_api_key"));

    let compiled = client
        .compile_request(&TextRequest::prompt(model, "hi").api_key("per-request-key"))
        .unwrap();
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer per-request-key")
    );
}

// =============================================================================
// 6. Small 7-byte chunk SSE framing stress across Chat, Messages & Responses
// =============================================================================

#[tokio::test]
async fn small_sse_chunks_replay_cleanly_across_all_three_wire_protocols() {
    let chunked = ReplayOptions {
        chunk_size: Some(7),
        ..ReplayOptions::default()
    };

    // Alibaba Messages (7-byte chunks)
    {
        let transport = CassetteTransport::load(
            "alibaba-messages/qwen-3-8-max-streams-low-effort",
            chunked.clone(),
        )
        .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let provider = alibaba::Alibaba::region(alibaba::REGION_AP_SOUTHEAST_1)
            .unwrap()
            .api_key("fixture");
        let res = client
            .generate(
                TextRequest::prompt(
                    provider.messages("qwen3.8-max"),
                    "What is 173 multiplied by 219? Reply with only the final integer.",
                )
                .reasoning(opencode_ai::ReasoningEffort::Low)
                .max_tokens(4096),
            )
            .await
            .unwrap();
        assert!(res.message.text().replace(',', "").contains("37887"));
        transport.assert_exhausted();
    }

    // Meta Responses (7-byte chunks)
    {
        let transport = CassetteTransport::load(
            "meta-responses/streams-text-with-low-reasoning",
            chunked.clone(),
        )
        .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let model = meta::Meta::from_env()
            .api_key("fixture")
            .model("muse-spark-1.3");
        let res = client
            .generate(
                TextRequest::prompt(
                    model,
                    "What is 173 multiplied by 219? Reply with only the final integer.",
                )
                .native(
                    openai::OpenAiResponsesOptions::default()
                        .reasoning_effort(opencode_ai::ReasoningEffort::Low),
                )
                .max_tokens(1024),
            )
            .await
            .unwrap();
        assert_eq!(res.message.text().replace(',', "").trim(), "37887");
        transport.assert_exhausted();
    }

    // MiniMax Chat (7-byte chunks)
    {
        let transport = CassetteTransport::load(
            "minimax-chat/m3-streams-text-with-thinking-disabled",
            chunked,
        )
        .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let model = minimax::MiniMax::from_env()
            .api_key("fixture")
            .model_with(
                "MiniMax-M3",
                ModelDefinition::api("chat-completions").native(
                    opencode_ai::providers::minimax::MiniMaxChatOptions::new()
                        .thinking(json!({ "type": "disabled" })),
                ),
            )
            .unwrap();
        let res = client
            .generate(
                TextRequest::prompt(
                    model,
                    "What is 173 multiplied by 219? Reply with only the final integer.",
                )
                .max_tokens(1536),
            )
            .await
            .unwrap();
        assert_eq!(res.message.text().replace(',', "").trim(), "37887");
        transport.assert_exhausted();
    }
}
