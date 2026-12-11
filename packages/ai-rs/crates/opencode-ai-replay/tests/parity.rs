//! Parity tests for `TestLLM`, `TestAI`, `Client::dispose` / `Drop`,
//! `Client::loop_stream_with`, `providers::google_vertex_messages`, and unified multi-modality
//! primary providers.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use opencode_ai::providers::{google_vertex, openai, xai};
use opencode_ai::schema::events::{TextDeltaEvent, TextEndEvent, TextStartEvent};
use opencode_ai::testing::{
    TestAI, TestImageOps, TestLLM, TestLlmOptions, TestResponse, compile_request,
};
use opencode_ai::transport::{
    BoxFuture, HttpRequest, HttpResponse, Transport, TransportError, WebSocketChannel,
    WebSocketConnector, WebSocketFrame, WebSocketHandshake, WebSocketOptions, WebSocketPool,
    WebSocketPoolSettings, WsBoxFuture, middleware_fn,
};
use opencode_ai::{
    AiError, AiErrorReason, Client, CompactionCheckpointResponse, CompactionPart,
    CompactionResponse, FinishDetails, FinishReason, ImageRequest, ImageResponse, JsonSchema,
    MediaAsset, Message, Model, ProviderProblem, Request, StreamEvent, Tool,
};
use serde::Deserialize;
use serde_json::json;

fn fixture_model() -> Model {
    openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-4.1-mini")
}

fn fixture_request() -> Request {
    Request::prompt(fixture_model(), "Say hello")
}

// =============================================================================
// 1. TestLLM (port of packages/ai/test/testing.test.ts)
// =============================================================================

#[tokio::test]
async fn test_llm_queue_always_serve_and_transform_request() {
    let llm = TestLLM::with_options(
        TestLlmOptions::new().transform_request(|req| req.affinity("observed")),
    );
    let client = llm.client();

    llm.always(TestLLM::text("old fallback", "old"));
    llm.push_many([
        TestLLM::text("first", "first"),
        TestLLM::text("second", "second"),
    ]);
    llm.serve(|req| TestLLM::text(req.affinity.as_deref().unwrap_or("default"), "served"));

    assert_eq!(client.text(fixture_request()).await.unwrap(), "first");
    assert_eq!(client.text(fixture_request()).await.unwrap(), "second");
    assert_eq!(
        client
            .text(fixture_request().affinity("selected"))
            .await
            .unwrap(),
        "selected"
    );
    assert_eq!(client.text(fixture_request()).await.unwrap(), "default");

    llm.push(TestLLM::text("queued again", "q"));
    llm.always(TestLLM::text_with_usage("constant", "c", 12));
    assert_eq!(
        client.text(fixture_request()).await.unwrap(),
        "queued again"
    );
    let res = client.generate(fixture_request()).await.unwrap();
    assert_eq!(res.message.text(), "constant");
    assert_eq!(res.usage.as_ref().and_then(|u| u.input_tokens), Some(12));

    let observed = llm.requests();
    assert_eq!(observed.len(), 6);
    assert!(
        observed
            .iter()
            .all(|r| r.affinity.as_deref() == Some("observed"))
    );
}

#[tokio::test]
async fn test_llm_compaction_and_wrong_operation_errors() {
    let llm = TestLLM::new();
    let client = llm.client();
    let checkpoint = CompactionCheckpointResponse {
        checkpoint: CompactionPart::encrypted("openai", None, "opaque"),
        response_id: "resp_fixture".into(),
        usage: None,
    };
    let endpoint = CompactionResponse {
        replacement: vec![Message::user("retained")],
        usage: None,
    };
    llm.push_many([
        TestResponse::from(checkpoint.clone()),
        TestResponse::from(endpoint.clone()),
        TestResponse::from(checkpoint.clone()),
        TestResponse::from(endpoint.clone()),
    ]);

    assert_eq!(
        client.compact_checkpoint(fixture_request()).await.unwrap(),
        checkpoint
    );
    assert_eq!(client.compact(fixture_request()).await.unwrap(), endpoint);

    let err1 = client.compact(fixture_request()).await.unwrap_err();
    assert!(err1.message().contains("CompactionResponse"));

    let err2 = client.generate(fixture_request()).await.unwrap_err();
    assert!(err2.message().contains("event response"));

    // Unexpected request fails deterministically without hanging.
    let err3 = client.generate(fixture_request()).await.unwrap_err();
    assert_eq!(err3.message(), "TestLLM has no response for request 5");
}

#[tokio::test]
async fn test_llm_wait_and_scoped_gates() {
    let llm = TestLLM::new();
    llm.push_many([
        TestLLM::text("first", "1"),
        TestLLM::text("second", "2"),
        TestLLM::text("third", "3"),
    ]);

    let w1 = {
        let llm = llm.clone();
        tokio::spawn(async move { llm.wait(2).await })
    };
    let w2 = {
        let llm = llm.clone();
        tokio::spawn(async move { llm.wait(2).await })
    };

    // Concurrent starts on one gate, then replacement gate isolation & Drop release.
    let first_task = {
        let gate1 = llm.gate();
        let client = llm.client();
        let t1 = tokio::spawn(async move { client.text(fixture_request()).await.unwrap() });
        gate1.started().await;

        let client2 = llm.client();
        let t2 = tokio::spawn(async move { client2.text(fixture_request()).await.unwrap() });
        gate1.started().await;

        w1.await.unwrap();
        w2.await.unwrap();
        llm.wait(2).await;

        // Installing a replacement gate and releasing gate1 must not clear gate2.
        let gate2 = llm.gate();
        gate1.release();
        assert_eq!(t1.await.unwrap(), "first");
        assert_eq!(t2.await.unwrap(), "second");

        let client3 = llm.client();
        let t3 = tokio::spawn(async move { client3.text(fixture_request()).await.unwrap() });
        gate2.started().await;
        // Dropping gate2 here releases t3 automatically.
        t3
    };
    assert_eq!(first_task.await.unwrap(), "third");
}

#[tokio::test]
async fn test_llm_fail_after_hang_after_and_tool_loop() {
    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct City {
        city: String,
    }

    let llm = TestLLM::new();
    let client = llm.client();

    let failure = AiError::new(AiErrorReason::Provider {
        message: "Overloaded".into(),
        body: None,
        http: None,
        code: None,
        problem: ProviderProblem::Internal,
        retry_after_ms: None,
    });
    llm.push(TestLLM::fail_after(
        failure,
        [StreamEvent::TextDelta(TextDeltaEvent {
            id: "t1".into(),
            text: "Partial".into(),
            native: None,
        })],
    ));
    let err = client.generate(fixture_request()).await.unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Provider { .. }));
    assert_eq!(err.partial().map(|p| p.text.as_str()), Some("Partial"));

    // hang_after yields initial events then pends indefinitely.
    llm.push(TestLLM::hang_after([StreamEvent::TextDelta(
        TextDeltaEvent {
            id: "t2".into(),
            text: "Thinking".into(),
            native: None,
        },
    )]));
    let mut stream = client.stream(fixture_request()).await.unwrap();
    let first = stream.next().await.unwrap().unwrap();
    assert!(matches!(first, StreamEvent::TextDelta(_)));
    assert!(
        tokio::time::timeout(Duration::from_millis(20), stream.next())
            .await
            .is_err()
    );

    // Scripted tool call + real tool execution via loop_stream.
    let weather = Tool::typed::<City, _, _, _>("weather", "Get weather", |input, _| async move {
        Ok(format!("{}: 18C", input.city))
    });
    llm.push_many([
        TestLLM::tool_call("call-1", "weather", json!({ "city": "Paris" })),
        TestLLM::complete(
            FinishDetails::new(FinishReason::Stop),
            None,
            None,
            [
                StreamEvent::TextStart(TextStartEvent {
                    id: "t3".into(),
                    native: None,
                }),
                StreamEvent::TextDelta(TextDeltaEvent {
                    id: "t3".into(),
                    text: "It's 18C.".into(),
                    native: None,
                }),
                StreamEvent::TextEnd(TextEndEvent {
                    id: "t3".into(),
                    text: None,
                    native: None,
                }),
            ],
        ),
    ]);
    let collected = client
        .agent_loop(Request::prompt(fixture_model(), "Weather in Paris?").tools([weather]))
        .collect()
        .await
        .unwrap();
    assert_eq!(collected.steps.len(), 2);
    assert_eq!(collected.message.text(), "It's 18C.");
}

// =============================================================================
// 2. TestAI & compile_request
// =============================================================================

#[tokio::test]
async fn test_ai_serves_stubbed_ops_and_rejects_unstubbed_as_unsupported() {
    let client = TestAI::builder()
        .stream(|_req| async {
            Ok(opencode_ai::EventStream::new(Box::pin(
                futures_util::stream::iter([
                    Ok(StreamEvent::TextStart(TextStartEvent {
                        id: "t1".into(),
                        native: None,
                    })),
                    Ok(StreamEvent::TextDelta(TextDeltaEvent {
                        id: "t1".into(),
                        text: "mocked".into(),
                        native: None,
                    })),
                    Ok(StreamEvent::TextEnd(TextEndEvent {
                        id: "t1".into(),
                        text: None,
                        native: None,
                    })),
                    Ok(StreamEvent::Finish(opencode_ai::FinishEvent {
                        finish: FinishDetails::new(FinishReason::Stop),
                        usage: None,
                        message: None,
                        native: None,
                    })),
                ]),
            )))
        })
        .image(TestImageOps::new().generate(|_req| async {
            Ok(ImageResponse {
                images: vec![MediaAsset::bytes(vec![1, 2, 3], "image/png")],
                warnings: None,
                usage: None,
                native: None,
            })
        }))
        .build();

    // Stubbed stream backs stream, generate, text, and loop_stream.
    assert_eq!(client.text(fixture_request()).await.unwrap(), "mocked");
    assert_eq!(
        client
            .generate(fixture_request())
            .await
            .unwrap()
            .message
            .text(),
        "mocked"
    );

    let img = client
        .image()
        .generate(ImageRequest::new(
            openai::OpenAi::from_env().api_key("k").image("gpt-image-2"),
            "A dot",
        ))
        .await
        .unwrap();
    assert_eq!(img.images.len(), 1);

    // Unstubbed operations fail with Unsupported.
    let err = client
        .video()
        .status(
            &xai::Xai::from_env()
                .api_key("k")
                .video("grok-imagine-video-1.5"),
            "vid-1",
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Unsupported { operation, .. } if operation == "video.status"
    ));
    assert!(
        err.message()
            .contains("AI.video.status is not implemented in this test")
    );

    // Standalone compile_request works without a Client.
    let compiled = compile_request(&fixture_request()).unwrap();
    assert_eq!(compiled.body["model"], "gpt-4.1-mini");
}

// =============================================================================
// 3. Client::dispose, Drop cleanup, and Client::loop_stream_with
// =============================================================================

#[tokio::test]
async fn client_dispose_is_idempotent_rejects_future_calls_and_closes_owned_pool() {
    struct CountingTransport {
        calls: Arc<AtomicUsize>,
    }
    impl Transport for CountingTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let sse = concat!(
                r#"data: {"id":"c1","choices":[{"index":0,"delta":{"content":"Hello"}}]}"#,
                "\n\n",
                r#"data: {"id":"c1","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
                "\n\n",
                "data: [DONE]\n\n"
            );
            Box::pin(async move {
                Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::from([("content-type".into(), "text/event-stream".into())]),
                    body: Box::pin(futures_util::stream::iter([Ok(Bytes::from_static(
                        sse.as_bytes(),
                    ))])),
                })
            })
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let client = Client::builder()
        .transport(Arc::new(CountingTransport {
            calls: calls.clone(),
        }))
        .build()
        .unwrap();
    let model = openai::OpenAi::from_env()
        .api_key("k")
        .model_with(
            "gpt-4o-mini",
            opencode_ai::ModelDefinition::api("chat-completions"),
        )
        .unwrap();

    // Verify loop_stream_with merges RunOptions middleware cleanly.
    let mw_hits = Arc::new(AtomicUsize::new(0));
    let mw_hits_clone = mw_hits.clone();
    let mw = middleware_fn(move |req, next| {
        let hits = mw_hits_clone.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            next.run(req).await
        }
    });
    let collected = client
        .agent_loop(Request::prompt(model.clone(), "Hi"))
        .middleware(mw)
        .collect()
        .await
        .unwrap();
    assert_eq!(collected.message.text(), "Hello");
    assert_eq!(mw_hits.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Close consumes the handle, is idempotent across clones, and blocks subsequent calls.
    let client_clone = client.clone();
    let client_check = client.clone();
    client.close().await;
    client_clone.close().await;

    let err = client_check
        .text(Request::prompt(model.clone(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert_eq!(err.message(), "client is closed");

    let stream_err = client_check
        .stream(Request::prompt(model.clone(), "Hi"))
        .await
        .err()
        .unwrap();
    assert_eq!(stream_err.message(), "client is closed");

    let write_err = client_check
        .write(
            &MediaAsset::bytes(vec![1, 2], "image/png"),
            std::env::temp_dir().join("should-not-exist-ai-rs.png"),
        )
        .await
        .unwrap_err();
    assert_eq!(write_err.message(), "client is closed");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn client_dispose_and_drop_close_owned_websocket_pool_only() {
    struct StatefulChannel {
        frames: std::collections::VecDeque<String>,
        closes: Arc<AtomicUsize>,
    }
    impl WebSocketChannel for StatefulChannel {
        fn send(&mut self, _frame: WebSocketFrame) -> WsBoxFuture<'_, opencode_ai::Result<()>> {
            self.frames.push_back(
                json!({ "type": "response.created", "response": { "id": "resp_1" } }).to_string(),
            );
            self.frames.push_back(
                json!({
                    "type": "response.output_item.done",
                    "output_index": 0,
                    "item": {
                        "id": "msg_1",
                        "type": "message",
                        "role": "assistant",
                        "content": [{ "type": "output_text", "text": "Hi" }]
                    }
                })
                .to_string(),
            );
            self.frames.push_back(
                json!({ "type": "response.completed", "response": { "id": "resp_1" } }).to_string(),
            );
            Box::pin(async { Ok(()) })
        }
        fn recv(&mut self) -> WsBoxFuture<'_, opencode_ai::Result<Option<WebSocketFrame>>> {
            let next = self.frames.pop_front().map(WebSocketFrame::Text);
            Box::pin(async move { Ok(next) })
        }
        fn close(&mut self) -> WsBoxFuture<'_, opencode_ai::Result<()>> {
            self.closes.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    struct CountingConnector {
        closes: Arc<AtomicUsize>,
    }
    impl WebSocketConnector for CountingConnector {
        fn connect(
            &self,
            _session: &str,
            _handshake: WebSocketHandshake,
        ) -> WsBoxFuture<'_, opencode_ai::Result<Box<dyn WebSocketChannel>>> {
            let closes = self.closes.clone();
            Box::pin(async move {
                Ok(Box::new(StatefulChannel {
                    frames: std::collections::VecDeque::new(),
                    closes,
                }) as Box<dyn WebSocketChannel>)
            })
        }
    }

    // 1. Owned pool closes on dispose()
    let closes1 = Arc::new(AtomicUsize::new(0));
    let owned = Client::builder()
        .websocket_pool_with(
            WebSocketPoolSettings::new().connector(Arc::new(CountingConnector {
                closes: closes1.clone(),
            })),
        )
        .build()
        .unwrap();
    let model = openai::OpenAi::from_env().api_key("k").model("gpt-5.4");
    assert_eq!(
        owned
            .text(Request::prompt(model.clone(), "Hi"))
            .websocket(WebSocketOptions::session("s1"))
            .await
            .unwrap(),
        "Hi"
    );
    assert_eq!(closes1.load(Ordering::SeqCst), 0);
    owned.close().await;
    assert_eq!(closes1.load(Ordering::SeqCst), 1);

    // 2. Owned pool closes automatically when the last Client clone drops
    let closes2 = Arc::new(AtomicUsize::new(0));
    {
        let drop_client = Client::builder()
            .websocket_pool_with(WebSocketPoolSettings::new().connector(Arc::new(
                CountingConnector {
                    closes: closes2.clone(),
                },
            )))
            .build()
            .unwrap();
        assert_eq!(
            drop_client
                .text(Request::prompt(model.clone(), "Hi"))
                .websocket(WebSocketOptions::session("s2"))
                .await
                .unwrap(),
            "Hi"
        );
        assert_eq!(closes2.load(Ordering::SeqCst), 0);
    }
    tokio::task::yield_now().await;
    assert_eq!(closes2.load(Ordering::SeqCst), 1);

    // 3. Shared pool passed via websocket_pool_arc is NOT closed by client.dispose()
    let closes3 = Arc::new(AtomicUsize::new(0));
    let shared_pool = WebSocketPool::new(WebSocketPoolSettings::new().connector(Arc::new(
        CountingConnector {
            closes: closes3.clone(),
        },
    )))
    .unwrap();
    let shared_client = Client::builder()
        .websocket_pool_arc(shared_pool.clone())
        .build()
        .unwrap();
    assert_eq!(
        shared_client
            .text(Request::prompt(model, "Hi"))
            .websocket(WebSocketOptions::session("s3"))
            .await
            .unwrap(),
        "Hi"
    );
    shared_client.close().await;
    assert_eq!(closes3.load(Ordering::SeqCst), 0);
    shared_pool.close_all().await;
    assert_eq!(closes3.load(Ordering::SeqCst), 1);
}

// =============================================================================
// 4. google_vertex_messages subpath alias
// =============================================================================

#[test]
fn dynamic_provider_try_methods_return_err_instead_of_panicking() {
    let custom = opencode_ai::Provider::builder("language-only")
        .base_url("https://example.test/v1")
        .api(opencode_ai::apis::chat_completions())
        .build()
        .unwrap();
    let model = custom.try_model("gpt-4.1-mini").unwrap();
    assert_eq!(model.id(), "gpt-4.1-mini");

    let img_err = custom.try_image("dall-e-3").unwrap_err();
    assert!(matches!(
        img_err.reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));

    let speech_err = custom.try_speech("tts-1").unwrap_err();
    assert!(matches!(
        speech_err.reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));

    // Client::default() builds the default HTTP client cleanly.
    let _default_client = Client::default();
}

#[test]
fn google_vertex_messages_selects_messages_api() {
    let model = google_vertex::GoogleVertex::builder()
        .project("demo-project")
        .location("us-east5")
        .access_token("vertex-token")
        .build()
        .messages("claude-sonnet-4-6")
        .unwrap();
    assert_eq!(model.provider(), "google-vertex");
    assert_eq!(model.api().name(), "messages");
    let compiled = compile_request(&Request::prompt(model, "Hi")).unwrap();
    assert_eq!(
        compiled.http_request.url,
        "https://us-east5-aiplatform.googleapis.com/v1/projects/demo-project/locations/us-east5/publishers/anthropic/models/claude-sonnet-4-6:streamRawPredict"
    );
}
