//! Parity tests for `Client::dispose` / `Drop`, `Client::loop_stream_with`,
//! `providers::google_vertex_messages`, and unified multi-modality primary providers.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use opencode_ai::providers::{google_vertex, openai};
use opencode_ai::transport::{
    BoxFuture, HttpRequest, HttpResponse, Transport, TransportError, WebSocketChannel,
    WebSocketConnector, WebSocketFrame, WebSocketHandshake, WebSocketOptions, WebSocketPool,
    WebSocketPoolSettings, WsBoxFuture, middleware_fn,
};
use opencode_ai::{AiErrorReason, Client, MediaAsset, TextRequest};
use serde_json::json;

// =============================================================================
// 1. Client::dispose, Drop cleanup, and Client::loop_stream_with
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
            opencode_ai::provider::ModelDefinition::api("chat-completions"),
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
        .agent_loop(TextRequest::prompt(model.clone(), "Hi"))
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
        .text(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert_eq!(err.message(), "client is closed");

    let stream_err = client_check
        .stream(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .err()
        .unwrap();
    assert_eq!(stream_err.message(), "client is closed");

    let write_err = client_check
        .media()
        .write(
            &MediaAsset::from_bytes(vec![1, 2], "image/png"),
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
            .text(TextRequest::prompt(model.clone(), "Hi"))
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
                .text(TextRequest::prompt(model.clone(), "Hi"))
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
            .text(TextRequest::prompt(model, "Hi"))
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
// 2. google_vertex_messages subpath alias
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
    let compiled = Client::default()
        .compile_request(&TextRequest::prompt(model, "Hi"))
        .unwrap();
    assert_eq!(
        compiled.http_request.url,
        "https://us-east5-aiplatform.googleapis.com/v1/projects/demo-project/locations/us-east5/publishers/anthropic/models/claude-sonnet-4-6:streamRawPredict"
    );
}
