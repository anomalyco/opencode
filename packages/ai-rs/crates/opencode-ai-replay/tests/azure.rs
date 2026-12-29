//! In-place cassette replay conformance tests and unit test port for Azure OpenAI & Foundry.
//!
//! Replays all Azure Chat Completions cassettes in `packages/ai/test/fixtures/recordings/azure/`
//! bit-for-bit, and covers Azure auth (`api-key`, stripping `authorization`, per-request `api_key`),
//! URL routing (`resourceName`, Foundry `/models` proxy URL, `useDeploymentBasedUrls`, `api-version`,
//! `queryParams`), GPT-5 defaults, affinity, unknown `native` pass-through, and configuration errors.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use opencode_ai::error::TimeoutScope;
use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::azure;
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiErrorReason, CachePolicy, CachePolicyObject, Client, FinishReason, HttpOptions, TextRequest,
    Timeout, TimeoutConfig, ToolDefinition,
};
use opencode_ai_replay::{CassetteTransport, ReplayOptions};
use serde_json::{Map, json};

fn client_for(cassette: &str) -> (Client, CassetteTransport) {
    let transport =
        CassetteTransport::load(cassette, ReplayOptions::default()).expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    (client, transport)
}

fn compile_client() -> Client {
    struct NoopTransport;
    impl Transport for NoopTransport {
        fn send(&self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            Box::pin(async move {
                Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: Box::pin(futures_util::stream::empty()),
                })
            })
        }
    }
    Client::builder()
        .transport(Arc::new(NoopTransport))
        .build()
        .unwrap()
}

// =============================================================================
// 1. RECORDED CASSETTE TESTS (Azure Chat Completions in place)
// =============================================================================

#[tokio::test]
async fn replays_azure_chat_streams_text() {
    let (client, transport) = client_for("azure/chat-streams-text");
    let model = azure::Azure::resource("aiden-azury-group")
        .api_key("fixture")
        .build()
        .unwrap()
        .model_with("gpt-5.6-luna", ModelDefinition::api("chat-completions"))
        .unwrap();

    let res = client
        .generate(TextRequest::prompt(
            model,
            "Reply with exactly one word: hello",
        ))
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(
        res.message.text().to_ascii_lowercase().contains("hello"),
        "got {:?}",
        res.message.text()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_azure_chat_streams_text_from_a_foundry_models_url() {
    let (client, transport) = client_for("azure/chat-streams-text-from-a-foundry-models-url");
    let model =
        azure::Azure::from_base_url("https://aiden-azury-group.services.ai.azure.com/models")
            .api_key("fixture")
            .build()
            .unwrap()
            .model_with("Kimi-K2.5", ModelDefinition::api("chat-completions"))
            .unwrap();

    let res = client
        .generate(TextRequest::prompt(
            model,
            "Reply with exactly one word: hello",
        ))
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(
        res.message.text().to_ascii_lowercase().contains("hello"),
        "got {:?}",
        res.message.text()
    );
    transport.assert_exhausted();
}

// =============================================================================
// 2. UNIT TESTS (port of packages/ai/test/provider/azure.test.ts + URL/auth/options)
// =============================================================================

#[test]
fn requires_resource_name_or_base_url() {
    let err = azure::Azure::builder().api_key("k").build().unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::ProviderConfiguration { provider } if provider == "azure"
    ));
    assert_eq!(err.message(), "Azure requires resourceName or baseURL");
}

#[test]
fn sends_api_key_header_strips_stale_authorization_and_honors_per_request_key() {
    let client = compile_client();
    let provider = azure::Azure::resource("fixture")
        .api_key("k1")
        .header("authorization", "Bearer stale")
        .build()
        .unwrap();
    let model = provider
        .model_with("gpt-5", ModelDefinition::api("chat-completions"))
        .unwrap();

    // Default configured key
    let compiled1 = client
        .compile_request(&TextRequest::prompt(model.clone(), "Hi"))
        .unwrap();
    assert_eq!(
        compiled1.http_request.url,
        "https://fixture.openai.azure.com/openai/v1/chat/completions?api-version=v1"
    );
    assert_eq!(
        compiled1
            .http_request
            .headers
            .get("api-key")
            .map(String::as_str),
        Some("k1")
    );
    assert!(!compiled1.http_request.headers.contains_key("authorization"));

    // Per-request api_key replaces api-key and never sends Authorization
    let compiled2 = client
        .compile_request(
            &TextRequest::prompt(model, "Hi")
                .api_key("k2")
                .http(HttpOptions::default().header("authorization", "Bearer per-call-stale")),
        )
        .unwrap();
    assert_eq!(
        compiled2
            .http_request
            .headers
            .get("api-key")
            .map(String::as_str),
        Some("k2")
    );
    assert!(!compiled2.http_request.headers.contains_key("authorization"));
}

#[test]
fn routes_deployment_urls_custom_api_version_query_params_and_proxy_base_url() {
    let client = compile_client();

    // Deployment-based URLs: /deployments/<model>/chat/completions?api-version=...
    let deployment_model = azure::Azure::resource("my-resource")
        .api_key("k")
        .api_version("2025-04-01-preview")
        .query_param("extra", "1")
        .use_deployment_based_urls(true)
        .build()
        .unwrap()
        .model_with(
            "my-gpt-deployment",
            ModelDefinition::api("chat-completions"),
        )
        .unwrap();
    let compiled = client
        .compile_request(&TextRequest::prompt(deployment_model, "Hi"))
        .unwrap();
    assert_eq!(
        compiled.http_request.url,
        "https://my-resource.openai.azure.com/openai/deployments/my-gpt-deployment/chat/completions?api-version=2025-04-01-preview&extra=1"
    );

    // Non-openai.azure.com proxy / Foundry URL omits api-version while forwarding custom query_params
    let foundry_model =
        azure::Azure::from_base_url("https://my-resource.services.ai.azure.com/models/")
            .api_key("k")
            .query_param("tenant", "acme")
            .build()
            .unwrap()
            .model_with("Kimi-K2.5", ModelDefinition::api("chat-completions"))
            .unwrap();
    let compiled_foundry = client
        .compile_request(&TextRequest::prompt(foundry_model, "Hi"))
        .unwrap();
    assert_eq!(
        compiled_foundry.http_request.url,
        "https://my-resource.services.ai.azure.com/models/chat/completions?tenant=acme"
    );

    // Explicit openai.azure.com base_url still appends /v1 and api-version
    let explicit_azure = azure::Azure::from_base_url("https://custom.openai.azure.com/openai/")
        .api_key("k")
        .build()
        .unwrap()
        .model_with("gpt-4.1-mini", ModelDefinition::api("chat-completions"))
        .unwrap();
    let compiled_explicit = client
        .compile_request(&TextRequest::prompt(explicit_azure, "Hi"))
        .unwrap();
    assert_eq!(
        compiled_explicit.http_request.url,
        "https://custom.openai.azure.com/openai/v1/chat/completions?api-version=v1"
    );
}

#[test]
fn applies_openai_defaults_affinity_unknown_native_passthrough_and_http_overlay() {
    let client = compile_client();
    let provider = azure::Azure::resource("fixture")
        .api_key("k")
        .build()
        .unwrap();

    // GPT-5 reasoning model gets store=false + reasoning_effort=medium
    let gpt5 = provider
        .model_with("gpt-5.4", ModelDefinition::api("chat-completions"))
        .unwrap();
    let compiled5 = client
        .compile_request(
            &TextRequest::prompt(gpt5, "Hi")
                .affinity("session-abc")
                .http(HttpOptions::default().body(json!({ "future_azure_param": "enabled" }))),
        )
        .unwrap();
    assert_eq!(compiled5.body["store"], json!(false));
    assert_eq!(compiled5.body["reasoning_effort"], json!("medium"));
    assert_eq!(compiled5.body["prompt_cache_key"], json!("session-abc"));
    assert_eq!(compiled5.body["future_azure_param"], json!("enabled"));

    // gpt-5-chat and non-gpt-5 get store=false without reasoning_effort
    for id in ["gpt-5-chat", "gpt-5-pro", "gpt-4.1-mini"] {
        let m = provider
            .model_with(id, ModelDefinition::api("chat-completions"))
            .unwrap();
        let body = client
            .compile_request(&TextRequest::prompt(m, "Hi"))
            .unwrap()
            .body;
        assert_eq!(body["store"], json!(false));
        assert!(
            body.get("reasoning_effort").is_none(),
            "unexpected reasoning_effort for {id}"
        );
    }

    // http.body overlay wins over defaults
    let mut overlay = Map::new();
    overlay.insert("store".into(), json!(true));
    let compiled_override = client
        .compile_request(
            &TextRequest::prompt(provider.model("gpt-4.1-mini"), "Hi")
                .http(HttpOptions::default().body(overlay)),
        )
        .unwrap();
    assert_eq!(compiled_override.body["store"], json!(true));
}

#[tokio::test(start_paused = true)]
async fn enforces_azure_headers_timeout_deterministically() {
    struct HangingHeadersTransport;
    impl Transport for HangingHeadersTransport {
        fn send(&self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            Box::pin(async move {
                futures_util::future::pending::<()>().await;
                Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: Box::pin(futures_util::stream::iter(vec![Ok(Bytes::new())])),
                })
            })
        }
    }
    let client = Client::builder()
        .transport(Arc::new(HangingHeadersTransport))
        .build()
        .unwrap();
    let model = azure::Azure::resource("fixture")
        .api_key("k")
        .build()
        .unwrap()
        .model("gpt-4.1-mini");
    let err = client
        .generate(
            TextRequest::prompt(model, "Hi").http(HttpOptions::default().timeout(TimeoutConfig {
                headers: Some(Timeout::Duration(Duration::from_millis(1))),
                ..TimeoutConfig::default()
            })),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Headers),
            ..
        }
    ));
    assert!(err.is_retryable());
}

// =============================================================================
// 3. AZURE FOUNDRY ANTHROPIC MESSAGES (2 / 2 recorded cassettes + unit tests)
// =============================================================================

#[tokio::test]
async fn replays_azure_messages_streams_text() {
    let (client, transport) = client_for("azure/messages-streams-text");
    let model = azure::Azure::resource("aiden-azury-group")
        .api_key("fixture")
        .build()
        .unwrap()
        .messages("claude-haiku-4-5");

    let res = client
        .generate(
            TextRequest::prompt(model, "Reply with exactly one word: hola")
                .cache(CachePolicy::None),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(
        res.message.text().to_ascii_lowercase().contains("hola"),
        "got {:?}",
        res.message.text()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_azure_messages_calls_a_tool() {
    let (client, transport) = client_for("azure/messages-calls-a-tool");
    let model = azure::Azure::resource("aiden-azury-group")
        .api_key("fixture")
        .build()
        .unwrap()
        .messages("claude-haiku-4-5");
    let schema: Map<String, serde_json::Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string" } },
        "required": ["city"]
    }))
    .unwrap();
    let lookup_weather = ToolDefinition::new(
        "lookup_weather",
        "Look up the current weather for a city",
        schema,
    );

    let res = client
        .generate(
            TextRequest::prompt(
                model,
                "What is the weather in Paris? Use the lookup_weather tool.",
            )
            .cache(CachePolicy::None)
            .tools([lookup_weather]),
        )
        .await
        .unwrap();
    let call = res
        .message
        .tool_calls()
        .into_iter()
        .find(|c| c.name == "lookup_weather")
        .expect("lookup_weather call");
    assert_eq!(call.input["city"], "Paris");
    transport.assert_exhausted();
}

#[test]
fn azure_messages_uses_foundry_url_x_api_key_custom_base_url_and_provider_api_key() {
    let client = compile_client();

    // Foundry resource URL + x-api-key + anthropic-version
    let provider = azure::Azure::resource("fixture")
        .api_key("k1")
        .header("authorization", "Bearer stale")
        .build()
        .unwrap();
    let msg_model = provider
        .model_with("claude-haiku-4-5", ModelDefinition::api("messages"))
        .unwrap();
    let request = TextRequest::prompt(msg_model.clone(), "Hi").system("Sys");
    let compiled = client.compile_request(&request).unwrap();
    assert_eq!(
        compiled.http_request.url,
        "https://fixture.services.ai.azure.com/anthropic/v1/messages"
    );
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("x-api-key")
            .map(String::as_str),
        Some("k1")
    );
    assert!(!compiled.http_request.headers.contains_key("api-key"));
    assert!(!compiled.http_request.headers.contains_key("authorization"));
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("anthropic-version")
            .map(String::as_str),
        Some("2023-06-01")
    );
    let hour = client
        .compile_request(
            &request
                .clone()
                .cache(CachePolicy::Custom(CachePolicyObject {
                    ttl: Some(Duration::from_secs(3600)),
                    ..Default::default()
                })),
        )
        .unwrap();
    for (body, marker) in [
        (&compiled.body, json!({"type":"ephemeral"})),
        (&hour.body, json!({"type":"ephemeral","ttl":"1h"})),
    ] {
        assert_eq!(body["system"][0]["cache_control"], marker);
        assert_eq!(body["messages"][0]["content"][0]["cache_control"], marker);
    }
    let disabled = client
        .compile_request(&request.cache(CachePolicy::None))
        .unwrap();
    assert!(
        !serde_json::to_string(&disabled.body)
            .unwrap()
            .contains("cache_control")
    );

    // Per-request api_key updates x-api-key and strips authorization
    let compiled_override = client
        .compile_request(&TextRequest::prompt(msg_model, "Hi").api_key("k2"))
        .unwrap();
    assert_eq!(
        compiled_override
            .http_request
            .headers
            .get("x-api-key")
            .map(String::as_str),
        Some("k2")
    );
    assert!(
        !compiled_override
            .http_request
            .headers
            .contains_key("authorization")
    );

    // Custom baseURL used as is
    let custom = azure::Azure::from_base_url("https://gateway.example/anthropic/v1/")
        .api_key("key")
        .build()
        .unwrap()
        .model_with("claude", ModelDefinition::api("messages"))
        .unwrap();
    let compiled_custom = client
        .compile_request(&TextRequest::prompt(custom, "Hi"))
        .unwrap();
    assert_eq!(
        compiled_custom.http_request.url,
        "https://gateway.example/anthropic/v1/messages"
    );

    // Provider::api_key(...) forwards into Azure's custom auth (both api-key and x-api-key!)
    let keyed = azure::Azure::resource("fixture")
        .build()
        .unwrap()
        .api_key("from-provider-method");
    let chat_req = client
        .compile_request(&TextRequest::prompt(
            keyed
                .model_with("gpt-4.1-mini", ModelDefinition::api("chat-completions"))
                .unwrap(),
            "Hi",
        ))
        .unwrap();
    assert_eq!(
        chat_req
            .http_request
            .headers
            .get("api-key")
            .map(String::as_str),
        Some("from-provider-method")
    );
    assert!(!chat_req.http_request.headers.contains_key("authorization"));
    let msg_req = client
        .compile_request(&TextRequest::prompt(
            keyed
                .model_with("claude-haiku-4-5", ModelDefinition::api("messages"))
                .unwrap(),
            "Hi",
        ))
        .unwrap();
    assert_eq!(
        msg_req
            .http_request
            .headers
            .get("x-api-key")
            .map(String::as_str),
        Some("from-provider-method")
    );
    assert!(!msg_req.http_request.headers.contains_key("authorization"));
}
// Mirrors `packages/ai/test/keyless-auth.test.ts`: core sends a company sign-in's token as `authorization`.
#[test]
fn azure_no_auth_keeps_the_callers_authorization_header() {
    let client = compile_client();
    let provider = azure::Azure::resource("fixture")
        .no_auth()
        .header("authorization", "Bearer identity-token")
        .build()
        .unwrap();
    for api in ["responses", "chat-completions", "messages"] {
        let model = provider
            .model_with("gpt-local", ModelDefinition::api(api))
            .unwrap();
        let headers = client
            .compile_request(&TextRequest::prompt(model.clone(), "Hi"))
            .unwrap()
            .http_request
            .headers;
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer identity-token"),
            "{api}"
        );
        assert!(!headers.contains_key("api-key"), "{api}");
        assert!(!headers.contains_key("x-api-key"), "{api}");

        // A per-request key still replaces it.
        let keyed = client
            .compile_request(&TextRequest::prompt(model, "Hi").api_key("azure-key"))
            .unwrap()
            .http_request
            .headers;
        assert!(!keyed.contains_key("authorization"), "{api}");
        let header = if api == "messages" {
            "x-api-key"
        } else {
            "api-key"
        };
        assert_eq!(
            keyed.get(header).map(String::as_str),
            Some("azure-key"),
            "{api}"
        );
    }
}

// =============================================================================
// 4. AZURE OPENAI RESPONSES (3 / 3 recorded cassettes)
// =============================================================================

#[tokio::test]
async fn replays_azure_responses_streams_text() {
    let (client, transport) = client_for("azure/responses-streams-text");
    let model = azure::Azure::resource("aiden-azury-group")
        .api_key("fixture")
        .build()
        .unwrap()
        .model("gpt-5.6-luna");
    assert_eq!(model.api().name(), "responses");

    let res = client
        .generate(TextRequest::prompt(
            model,
            "Reply with exactly one word: bonjour",
        ))
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(
        res.message.text().to_ascii_lowercase().contains("bonjour"),
        "got {:?}",
        res.message.text()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_azure_responses_calls_a_tool() {
    let (client, transport) = client_for("azure/responses-calls-a-tool");
    let model = azure::Azure::resource("aiden-azury-group")
        .api_key("fixture")
        .build()
        .unwrap()
        .responses("gpt-5.6-luna");
    let schema: Map<String, serde_json::Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string" } },
        "required": ["city"]
    }))
    .unwrap();
    let tool = ToolDefinition::new(
        "lookup_weather",
        "Look up the current weather for a city",
        schema,
    );

    let res = client
        .generate(
            TextRequest::prompt(
                model,
                "What is the weather in Paris? Use the lookup_weather tool.",
            )
            .tools([tool]),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::ToolCalls);
    let calls = res.message.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "lookup_weather");
    assert_eq!(calls[0].input["city"], "Paris");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_azure_responses_continues_after_a_tool_result() {
    let (client, transport) = client_for("azure/responses-continues-after-a-tool-result");
    let model = azure::Azure::resource("aiden-azury-group")
        .api_key("fixture")
        .build()
        .unwrap()
        .responses("gpt-5.6-luna");
    let schema: Map<String, serde_json::Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string" } },
        "required": ["city"]
    }))
    .unwrap();
    let tool = ToolDefinition::new(
        "lookup_weather",
        "Look up the current weather for a city",
        schema,
    );

    let res = client
        .generate(
            TextRequest::messages(
                model,
                [
                    opencode_ai::Message::user("What is the weather in Paris?"),
                    opencode_ai::Message::assistant_parts([
                        opencode_ai::AssistantContentPart::ToolCall(
                            opencode_ai::ToolCallPart::new(
                                "call_paris_1",
                                "lookup_weather",
                                json!({ "city": "Paris" }),
                            ),
                        ),
                    ]),
                    opencode_ai::Message::tool(opencode_ai::ToolResultPart::new(
                        "call_paris_1",
                        "lookup_weather",
                        opencode_ai::ToolResultValue::text("18C, light rain"),
                    )),
                ],
            )
            .tools([tool]),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(
        res.message.text().contains("18"),
        "got {:?}",
        res.message.text()
    );
    transport.assert_exhausted();
}

// =============================================================================
// 4. AZURE RESPONSES WEBSOCKET & COMPACTION PARITY
// =============================================================================

#[tokio::test]
async fn azure_responses_websocket_uses_v1_url_without_api_version_or_openai_beta() {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use opencode_ai::transport::{
        WebSocketChannel, WebSocketConnector, WebSocketFrame, WebSocketHandshake, WebSocketOptions,
        WsBoxFuture,
    };

    struct FailHttp;
    impl Transport for FailHttp {
        fn send(&self, req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            panic!("unexpected HTTP request to {}", req.url);
        }
    }

    struct StubChannel {
        sent: Arc<Mutex<Vec<String>>>,
        frames: VecDeque<String>,
    }
    impl WebSocketChannel for StubChannel {
        fn send(&mut self, frame: WebSocketFrame) -> WsBoxFuture<'_, opencode_ai::Result<()>> {
            if let WebSocketFrame::Text(text) = frame {
                self.sent.lock().unwrap().push(text);
            }
            Box::pin(async { Ok(()) })
        }
        fn recv(&mut self) -> WsBoxFuture<'_, opencode_ai::Result<Option<WebSocketFrame>>> {
            let next = self.frames.pop_front().map(WebSocketFrame::Text);
            Box::pin(async move { Ok(next) })
        }
        fn close(&mut self) -> WsBoxFuture<'_, opencode_ai::Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[derive(Default)]
    struct CaptureWs {
        handshakes: Mutex<Vec<WebSocketHandshake>>,
        sent: Arc<Mutex<Vec<String>>>,
    }
    impl WebSocketConnector for CaptureWs {
        fn connect(
            &self,
            _session: &str,
            handshake: WebSocketHandshake,
        ) -> WsBoxFuture<'_, opencode_ai::Result<Box<dyn WebSocketChannel>>> {
            self.handshakes.lock().unwrap().push(handshake);
            let channel = StubChannel {
                sent: self.sent.clone(),
                frames: VecDeque::from([
                    json!({ "type": "response.created", "response": { "id": "resp_azure" } })
                        .to_string(),
                    json!({ "type": "response.completed", "response": { "id": "resp_azure" } })
                        .to_string(),
                ]),
            };
            Box::pin(async move { Ok(Box::new(channel) as Box<dyn WebSocketChannel>) })
        }
    }

    let ws = Arc::new(CaptureWs::default());
    let client = Client::builder()
        .transport(Arc::new(FailHttp))
        .websocket_connector(ws.clone())
        .build()
        .unwrap();

    let keyed = azure::Azure::resource("opencode-test")
        .api_key("azure-key")
        .build()
        .unwrap()
        .responses("deployment");
    let entra = azure::Azure::resource("opencode-test")
        .no_auth()
        .header("authorization", "Bearer entra-token")
        .build()
        .unwrap()
        .responses("deployment");
    let with_query = azure::Azure::resource("opencode-test")
        .api_key("azure-key")
        .query_param("tenant", "acme")
        .build()
        .unwrap()
        .responses("deployment");

    for (idx, model) in [keyed.clone(), entra, with_query].into_iter().enumerate() {
        let res = client
            .generate(TextRequest::prompt(model, "Say hello."))
            .websocket(WebSocketOptions::session(format!("s{idx}")))
            .await
            .unwrap();
        assert_eq!(res.finish.reason, FinishReason::Stop);
    }

    let mut explicit_beta = TextRequest::prompt(keyed, "Say hello.");
    explicit_beta
        .http
        .headers
        .insert("OpenAI-Beta".into(), "custom=1".into());
    client
        .generate(explicit_beta)
        .websocket(WebSocketOptions::session("s3"))
        .await
        .unwrap();

    let handshakes = ws.handshakes.lock().unwrap();
    assert_eq!(handshakes.len(), 4);

    assert_eq!(
        handshakes[0].url,
        "wss://opencode-test.openai.azure.com/openai/v1/responses"
    );
    assert_eq!(
        handshakes[0].headers.get("api-key").map(String::as_str),
        Some("azure-key")
    );
    assert!(!handshakes[0].headers.contains_key("authorization"));
    assert!(!handshakes[0].headers.contains_key("openai-beta"));
    assert!(!handshakes[0].headers.contains_key("content-type"));
    assert!(!handshakes[0].headers.contains_key("content-length"));

    assert_eq!(
        handshakes[1].url,
        "wss://opencode-test.openai.azure.com/openai/v1/responses"
    );
    assert!(!handshakes[1].headers.contains_key("api-key"));
    assert_eq!(
        handshakes[1]
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer entra-token")
    );
    assert!(!handshakes[1].headers.contains_key("openai-beta"));

    assert_eq!(
        handshakes[2].url,
        "wss://opencode-test.openai.azure.com/openai/v1/responses?tenant=acme"
    );
    assert!(!handshakes[2].headers.contains_key("openai-beta"));

    assert_eq!(
        handshakes[3].headers.get("openai-beta").map(String::as_str),
        Some("custom=1")
    );

    let sent = ws.sent.lock().unwrap();
    let first: serde_json::Value = serde_json::from_str(&sent[0]).unwrap();
    assert_eq!(first["type"], "response.create");
    assert_eq!(first["model"], "deployment");
    assert_eq!(first["store"], false);
}

#[tokio::test]
async fn azure_responses_websocket_keeps_unsupported_endpoints_on_http() {
    use std::sync::Mutex;

    use opencode_ai::transport::{
        WebSocketChannel, WebSocketConnector, WebSocketHandshake, WebSocketOptions, WsBoxFuture,
    };

    struct FailWs;
    impl WebSocketConnector for FailWs {
        fn connect(
            &self,
            _session: &str,
            handshake: WebSocketHandshake,
        ) -> WsBoxFuture<'_, opencode_ai::Result<Box<dyn WebSocketChannel>>> {
            panic!("unexpected WebSocket request to {}", handshake.url);
        }
    }

    #[derive(Default)]
    struct CaptureHttp(Mutex<Vec<String>>);
    impl Transport for CaptureHttp {
        fn send(&self, req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            self.0.lock().unwrap().push(req.url);
            let sse = format!(
                "data: {}\n\n",
                json!({ "type": "response.completed", "response": {} })
            );
            let mut headers = BTreeMap::new();
            headers.insert("content-type".into(), "text/event-stream".into());
            Box::pin(async move {
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(futures_util::stream::once(
                        async move { Ok(Bytes::from(sse)) },
                    )),
                })
            })
        }
    }

    let http = Arc::new(CaptureHttp::default());
    let client = Client::builder()
        .transport(http.clone())
        .websocket_connector(Arc::new(FailWs))
        .build()
        .unwrap();

    let cases = [
        (
            azure::Azure::resource("opencode-test")
                .api_key("azure-key")
                .api_version("2025-04-01-preview")
                .build()
                .unwrap()
                .responses("deployment"),
            "https://opencode-test.openai.azure.com/openai/v1/responses?api-version=2025-04-01-preview",
        ),
        (
            azure::Azure::resource("opencode-test")
                .api_key("azure-key")
                .use_deployment_based_urls(true)
                .build()
                .unwrap()
                .responses("deployment"),
            "https://opencode-test.openai.azure.com/openai/deployments/deployment/responses?api-version=v1",
        ),
        (
            azure::Azure::from_base_url("https://gateway.example/azure")
                .api_key("azure-key")
                .build()
                .unwrap()
                .responses("deployment"),
            "https://gateway.example/azure/responses",
        ),
        (
            azure::Azure::from_base_url("http://opencode-test.openai.azure.com/openai")
                .api_key("azure-key")
                .build()
                .unwrap()
                .responses("deployment"),
            "http://opencode-test.openai.azure.com/openai/v1/responses?api-version=v1",
        ),
    ];

    for (idx, (model, _)) in cases.iter().enumerate() {
        let res = client
            .generate(TextRequest::prompt(model.clone(), "Say hello."))
            .websocket(WebSocketOptions::session(format!("http-{idx}")))
            .await
            .unwrap();
        assert_eq!(res.finish.reason, FinishReason::Stop);
    }

    let seen = http.0.lock().unwrap().clone();
    let expected: Vec<String> = cases.into_iter().map(|(_, url)| url.to_owned()).collect();
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn azure_responses_compaction_is_endpoint_only() {
    use opencode_ai::CompactionMechanism;
    use opencode_ai::transport::{
        WebSocketChannel, WebSocketConnector, WebSocketHandshake, WebSocketOptions, WsBoxFuture,
    };

    struct FailHttp;
    impl Transport for FailHttp {
        fn send(&self, req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            panic!("must reject before sending HTTP request to {}", req.url);
        }
    }

    struct FailWs;
    impl WebSocketConnector for FailWs {
        fn connect(
            &self,
            _session: &str,
            handshake: WebSocketHandshake,
        ) -> WsBoxFuture<'_, opencode_ai::Result<Box<dyn WebSocketChannel>>> {
            panic!("must reject before opening WebSocket to {}", handshake.url);
        }
    }

    let client = Client::builder()
        .transport(Arc::new(FailHttp))
        .websocket_connector(Arc::new(FailWs))
        .build()
        .unwrap();
    let model = azure::Azure::resource("fixture")
        .api_key("azure-key")
        .build()
        .unwrap()
        .responses("fixture");
    let request = TextRequest::prompt(model, "Hello");

    assert!(client.can_compact(&request, CompactionMechanism::Endpoint));
    assert!(!client.can_compact(&request, CompactionMechanism::Trigger));

    let err = client
        .compact_checkpoint(request.clone())
        .await
        .unwrap_err();
    assert!(
        matches!(err.reason(), AiErrorReason::Unsupported { .. }),
        "expected Unsupported, got {err:?}"
    );

    let ws_err = client
        .compact_checkpoint(request)
        .websocket(WebSocketOptions::session("cmp"))
        .await
        .unwrap_err();
    assert!(
        matches!(ws_err.reason(), AiErrorReason::Unsupported { .. }),
        "expected Unsupported, got {ws_err:?}"
    );
}
