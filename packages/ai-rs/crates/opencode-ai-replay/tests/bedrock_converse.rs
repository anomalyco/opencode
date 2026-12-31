//! In-place cassette replay conformance tests and full unit test port for AWS Bedrock
//! (Converse, AWS Event-Stream, SigV4, Cache, Options, Thinking Binding, Mistral IDs, Mantle Chat).
//!
//! Replays all 13 Bedrock Converse cassettes in `packages/ai/test/fixtures/recordings/` bit-for-bit.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use opencode_ai::providers::amazon_bedrock::{
    self, AwsAuthMode, AwsCredentialSource, AwsCredentials, BedrockConverseOptions,
    BedrockGuardrail, BedrockOutputFormat, BedrockThinking,
};

const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn encode_frame(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut header_bytes = Vec::new();
    for (name, value) in headers {
        let name_b = name.as_bytes();
        let val_b = value.as_bytes();
        header_bytes.push(name_b.len() as u8);
        header_bytes.extend_from_slice(name_b);
        header_bytes.push(7u8);
        header_bytes.extend_from_slice(&(val_b.len() as u16).to_be_bytes());
        header_bytes.extend_from_slice(val_b);
    }
    let total_len = (16 + header_bytes.len() + payload.len()) as u32;
    let headers_len = header_bytes.len() as u32;
    let mut frame = Vec::with_capacity(total_len as usize);
    frame.extend_from_slice(&total_len.to_be_bytes());
    frame.extend_from_slice(&headers_len.to_be_bytes());
    let prelude_crc = crc32(&frame[0..8]);
    frame.extend_from_slice(&prelude_crc.to_be_bytes());
    frame.extend_from_slice(&header_bytes);
    frame.extend_from_slice(payload);
    let message_crc = crc32(&frame);
    frame.extend_from_slice(&message_crc.to_be_bytes());
    frame
}
use opencode_ai::error::TimeoutScope;
use opencode_ai::provider::ModelDefinition;
use opencode_ai::schema::options::{CacheTarget, ExplicitCacheCapability};
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiErrorReason, AssistantContentPart, AssistantMessage, CacheHint, CacheOptions, CachePolicy,
    Capabilities, Client, FinishDetails, FinishReason, HttpOptions, MediaAsset, MediaPart, Message,
    NativeMetadata, ProviderProblem, ReasoningEffort, ReasoningPart, StreamEvent, SystemPart,
    TextPart, TextRequest, Timeout, TimeoutOptions, ToolCallPart, ToolChoice, ToolDefinition,
    ToolResultContentPart, ToolResultPart, ToolResultValue, UserContentPart,
};
use opencode_ai_replay::{CassetteTransport, RedactOptions, ReplayOptions};
use serde_json::{Map, Value, json};

const LARGE_CACHEABLE_SYSTEM_SENTENCE: &str = "You are a concise, factual assistant. Answer precisely and avoid filler. Cite numbers when known. ";

const SAMPLE_PDF_B64: &str = "JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvUmVzb3VyY2VzIDw8IC9Gb250IDw8IC9GMSA1IDAgUiA+PiA+PiAvQ29udGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA3NSA+PgpzdHJlYW0KQlQKL0YxIDE4IFRmCjcyIDcyMCBUZAooUERGIGNhc3NldHRlIHZlcmlmaWNhdGlvbiBjb2RlOiBPUkNISUQtNzM5MSkgVGoKRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzNjUgMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MzUKJSVFT0YK";

const PNG_1X1_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn client_for(cassette: &str, options: ReplayOptions) -> (Client, CassetteTransport) {
    let transport = CassetteTransport::load(cassette, options).expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .no_retry()
        .build()
        .unwrap();
    (client, transport)
}

fn static_bytes_client(bytes: Vec<u8>, chunk_size: Option<usize>) -> Client {
    struct FixedBytes {
        bytes: Vec<u8>,
        chunk_size: Option<usize>,
    }
    impl Transport for FixedBytes {
        fn send(&self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            let chunks: Vec<Result<Bytes, TransportError>> = match self.chunk_size {
                Some(sz) if sz > 0 => self
                    .bytes
                    .chunks(sz)
                    .map(|c| Ok(Bytes::copy_from_slice(c)))
                    .collect(),
                _ => vec![Ok(Bytes::from(self.bytes.clone()))],
            };
            let mut headers = BTreeMap::new();
            headers.insert(
                "content-type".into(),
                "application/vnd.amazon.eventstream".into(),
            );
            Box::pin(async move {
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(futures_util::stream::iter(chunks)),
                })
            })
        }
    }
    Client::builder()
        .transport(Arc::new(FixedBytes { bytes, chunk_size }))
        .no_retry()
        .build()
        .unwrap()
}

fn capture_client(response_bytes: Vec<u8>) -> (Client, Arc<std::sync::Mutex<Vec<HttpRequest>>>) {
    struct Capture {
        seen: Arc<std::sync::Mutex<Vec<HttpRequest>>>,
        body: Vec<u8>,
    }
    impl Transport for Capture {
        fn send(&self, req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            self.seen.lock().unwrap().push(req);
            let body = self.body.clone();
            let mut headers = BTreeMap::new();
            headers.insert(
                "content-type".into(),
                "application/vnd.amazon.eventstream".into(),
            );
            Box::pin(async move {
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(futures_util::stream::iter(vec![Ok(Bytes::from(body))])),
                })
            })
        }
    }
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = Client::builder()
        .transport(Arc::new(Capture {
            seen: seen.clone(),
            body: response_bytes,
        }))
        .no_retry()
        .build()
        .unwrap();
    (client, seen)
}

fn compile_client() -> Client {
    static_bytes_client(Vec::new(), None)
}

fn event_stream_body(events: &[(&str, Value)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (event_type, payload) in events {
        let json_bytes = serde_json::to_vec(payload).unwrap();
        out.extend_from_slice(&encode_frame(
            &[
                (":message-type", "event"),
                (":event-type", event_type),
                (":content-type", "application/json"),
            ],
            &json_bytes,
        ));
    }
    out
}

fn exception_frame(exc_type: &str, payload: Value) -> Vec<u8> {
    let json_bytes = serde_json::to_vec(&payload).unwrap();
    encode_frame(
        &[
            (":message-type", "exception"),
            (":exception-type", exc_type),
            (":content-type", "application/json"),
        ],
        &json_bytes,
    )
}

fn error_frame(code: &str, message: &str) -> Vec<u8> {
    encode_frame(
        &[
            (":message-type", "error"),
            (":error-code", code),
            (":error-message", message),
        ],
        b"",
    )
}

fn weather_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string" } },
        "required": ["city"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new("get_weather", "Get current weather for a city.", schema)
}

fn recorded_sigv4_model() -> opencode_ai::Model {
    amazon_bedrock::AmazonBedrock::builder()
        .credentials(AwsCredentials::new("us-east-1", "fixture", "fixture"))
        .build()
        .unwrap()
        .model("us.amazon.nova-micro-v1:0")
}

fn bearer_model(model_id: &str) -> opencode_ai::Model {
    amazon_bedrock::AmazonBedrock::builder()
        .api_key("fixture")
        .region("us-east-1")
        .build()
        .unwrap()
        .model(model_id)
}

fn test_model(model_id: &str) -> opencode_ai::Model {
    test_model_with(model_id, ModelDefinition::default())
}

fn test_model_with(model_id: &str, def: ModelDefinition) -> opencode_ai::Model {
    amazon_bedrock::AmazonBedrock::builder()
        .base_url("https://bedrock-runtime.test")
        .api_key("test-bearer")
        .build()
        .unwrap()
        .model_with(model_id, def)
        .unwrap()
}

// =============================================================================
// 1. RECORDED CASSETTE TESTS (13 / 13 Bedrock Converse cassettes in place)
// =============================================================================

#[tokio::test]
async fn replays_bedrock_converse_streams_text() {
    let (client, transport) = client_for(
        "bedrock-converse/streams-text",
        ReplayOptions {
            chunk_size: Some(13),
            ..ReplayOptions::default()
        },
    );
    let res = client
        .generate(
            TextRequest::prompt(recorded_sigv4_model(), "Say hello.")
                .system("Reply with the single word 'Hello'.")
                .cache(CachePolicy::None)
                .max_tokens(16)
                .temperature(0.0),
        )
        .await
        .unwrap();

    assert_eq!(res.message.text(), "Hello");
    assert_eq!(res.finish.reason, FinishReason::Stop);
    let usage = res.usage.expect("usage reported");
    assert_eq!(usage.input_tokens, Some(12));
    assert_eq!(usage.output_tokens, Some(2));
    assert_eq!(usage.total_tokens, Some(14));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_converse_streams_a_tool_call() {
    let (client, transport) = client_for(
        "bedrock-converse/streams-a-tool-call",
        ReplayOptions::default(),
    );
    let res = client
        .generate(
            TextRequest::prompt(
                recorded_sigv4_model(),
                "Call get_weather with city exactly Paris.",
            )
            .system("Call tools exactly as requested.")
            .tools([weather_tool()])
            .tool_choice(ToolChoice::tool("get_weather"))
            .cache(CachePolicy::None)
            .max_tokens(80)
            .temperature(0.0),
        )
        .await
        .unwrap();

    assert_eq!(res.finish.reason, FinishReason::ToolCalls);
    let calls = res.message.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "get_weather");
    assert_eq!(calls[0].input, json!({ "city": "Paris" }));
    let usage = res.usage.expect("usage");
    assert_eq!(usage.input_tokens, Some(419));
    assert_eq!(usage.output_tokens, Some(16));
    assert_eq!(usage.total_tokens, Some(435));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_converse_drives_a_tool_loop() {
    let (client, transport) = client_for(
        "bedrock-converse/drives-a-tool-loop",
        ReplayOptions::default(),
    );
    let model = recorded_sigv4_model();
    let system = "Use the get_weather tool, then answer in one short sentence.";

    let step1 = client
        .generate(
            TextRequest::prompt(model.clone(), "What is the weather in Paris?")
                .system(system)
                .tools([weather_tool()])
                .cache(CachePolicy::None)
                .max_tokens(80)
                .temperature(0.0),
        )
        .await
        .unwrap();
    assert_eq!(step1.finish.reason, FinishReason::ToolCalls);
    let calls = step1.message.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "get_weather");
    assert_eq!(calls[0].input, json!({ "city": "Paris" }));

    let step2 = client
        .generate(
            TextRequest::messages(
                model,
                vec![
                    Message::user("What is the weather in Paris?"),
                    Message::assistant(step1.message.clone()),
                    Message::tool(ToolResultPart::new(
                        &calls[0].id,
                        &calls[0].name,
                        ToolResultValue::json(json!({ "temperature": 22, "condition": "sunny" })),
                    )),
                ],
            )
            .system(system)
            .tools([weather_tool()])
            .cache(CachePolicy::None)
            .max_tokens(80)
            .temperature(0.0),
        )
        .await
        .unwrap();
    assert_eq!(step2.finish.reason, FinishReason::Stop);
    assert!(step2.message.text().contains("Paris"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_converse_continues_after_parallel_tool_results() {
    let (client, transport) = client_for(
        "bedrock-converse/continues-after-parallel-tool-results",
        ReplayOptions::default(),
    );
    let res = client
        .generate(
            TextRequest::messages(
                recorded_sigv4_model(),
                vec![
                    Message::user("Compare the weather in Paris and London."),
                    Message::assistant(AssistantMessage::new(vec![
                        AssistantContentPart::ToolCall(ToolCallPart::new(
                            "weather_paris",
                            "get_weather",
                            json!({ "city": "Paris" }),
                        )),
                        AssistantContentPart::ToolCall(ToolCallPart::new(
                            "weather_london",
                            "get_weather",
                            json!({ "city": "London" }),
                        )),
                    ])),
                    Message::tool(ToolResultPart::new(
                        "weather_paris",
                        "get_weather",
                        ToolResultValue::json(json!({ "temperature": 22, "condition": "sunny" })),
                    )),
                    Message::tool(ToolResultPart::new(
                        "weather_london",
                        "get_weather",
                        ToolResultValue::json(json!({ "temperature": 14, "condition": "rainy" })),
                    )),
                ],
            )
            .system(
                "After receiving both tool results, reply exactly: Paris is sunny; London is rainy.",
            )
            .tools([weather_tool()])
            .cache(CachePolicy::None)
            .max_tokens(40)
            .temperature(0.0),
        )
        .await
        .unwrap();

    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert_eq!(
        res.message.text().trim(),
        "Paris is sunny; London is rainy."
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_converse_cache_writes_then_reads_cachepoint() {
    let (client, transport) = client_for(
        "bedrock-converse-cache/writes-then-reads-cachepoint-on-identical-second-call",
        ReplayOptions::default(),
    );
    let model = bearer_model("us.anthropic.claude-haiku-4-5-20251001-v1:0");
    let mut sys = SystemPart::new(LARGE_CACHEABLE_SYSTEM_SENTENCE.repeat(250));
    sys.cache = Some(CacheHint::ephemeral());
    let req = TextRequest::prompt(model, "Say hi.")
        .system_parts([sys])
        .cache(CachePolicy::None)
        .max_tokens(16)
        .temperature(0.0);

    let first = client.generate(req.clone()).await.unwrap();
    let u1 = first.usage.expect("first usage");
    assert!(u1.cache_write_input_tokens.unwrap_or(0) > 0);
    assert_eq!(
        u1.input_tokens,
        Some(
            u1.non_cached_input_tokens.unwrap_or(0)
                + u1.cache_read_input_tokens.unwrap_or(0)
                + u1.cache_write_input_tokens.unwrap_or(0)
        )
    );

    let second = client.generate(req).await.unwrap();
    let u2 = second.usage.expect("second usage");
    assert!(u2.cache_read_input_tokens.unwrap_or(0) > 0);
    assert_eq!(
        u2.input_tokens,
        Some(
            u2.non_cached_input_tokens.unwrap_or(0)
                + u2.cache_read_input_tokens.unwrap_or(0)
                + u2.cache_write_input_tokens.unwrap_or(0)
        )
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_converse_options_claude_effort_adaptive_thinking_tier_metadata() {
    let (client, transport) = client_for(
        "bedrock-converse-options/sends-claude-effort-with-adaptive-thinking-service-tier-and-request-metadata",
        ReplayOptions::default(),
    );
    let mut meta = BTreeMap::new();
    meta.insert("suite".into(), "opencode-ai".into());
    let model = amazon_bedrock::AmazonBedrock::builder()
        .api_key("fixture")
        .region("us-east-1")
        .converse_options(
            BedrockConverseOptions::new()
                .effort(ReasoningEffort::High)
                .thinking(BedrockThinking::adaptive_display("summarized"))
                .service_tier("default")
                .request_metadata(meta),
        )
        .build()
        .unwrap()
        .model("us.anthropic.claude-sonnet-4-6");

    let res = client
        .generate(
            TextRequest::prompt(
                model,
                "How many primes are below 60? Reply with the number only.",
            )
            .cache(CachePolicy::None)
            .max_tokens(4_000),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(!res.message.reasoning().is_empty());
    assert!(res.message.text().contains("17"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_converse_options_gpt_oss_reasoning_effort_priority_tier() {
    let (client, transport) = client_for(
        "bedrock-converse-options/sends-gpt-oss-reasoning-effort-with-the-priority-tier",
        ReplayOptions::default(),
    );
    let mut meta = BTreeMap::new();
    meta.insert("suite".into(), "opencode-ai".into());
    let model = amazon_bedrock::AmazonBedrock::builder()
        .api_key("fixture")
        .region("us-east-1")
        .converse_options(
            BedrockConverseOptions::new()
                .effort(ReasoningEffort::Low)
                .service_tier("priority")
                .request_metadata(meta),
        )
        .build()
        .unwrap()
        .model("openai.gpt-oss-120b-1:0");

    let res = client
        .generate(
            TextRequest::prompt(model, "What is 17*23? Reply with the number only.")
                .cache(CachePolicy::None)
                .max_tokens(1_000),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(!res.message.reasoning().is_empty());
    assert!(res.message.text().contains("391"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_converse_options_nova_2_reasoning_effort() {
    let (client, transport) = client_for(
        "bedrock-converse-options/sends-nova-2-reasoning-effort",
        ReplayOptions::default(),
    );
    let model = amazon_bedrock::AmazonBedrock::builder()
        .api_key("fixture")
        .region("us-east-1")
        .converse_options(BedrockConverseOptions::new().effort(ReasoningEffort::Low))
        .build()
        .unwrap()
        .model("us.amazon.nova-2-lite-v1:0");

    let res = client
        .generate(
            TextRequest::prompt(model, "What is 17*23? Reply with the number only.")
                .cache(CachePolicy::None)
                .max_tokens(1_000),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(!res.message.reasoning().is_empty());
    assert!(res.message.text().contains("391"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_converse_options_claude_json_schema() {
    let (client, transport) = client_for(
        "bedrock-converse-options/constrains-claude-output-to-a-json-schema",
        ReplayOptions::default(),
    );
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "product": { "type": "integer" } },
        "required": ["product"],
        "additionalProperties": false
    }))
    .unwrap();
    let model = amazon_bedrock::AmazonBedrock::builder()
        .api_key("fixture")
        .region("us-east-1")
        .converse_options(
            BedrockConverseOptions::new()
                .output_format(BedrockOutputFormat::json_schema(schema).name("answer")),
        )
        .build()
        .unwrap()
        .model("us.anthropic.claude-sonnet-4-6");

    let res = client
        .generate(
            TextRequest::prompt(model, "What is 17*23?")
                .cache(CachePolicy::None)
                .max_tokens(200),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    let parsed: Value = serde_json::from_str(&res.message.text()).unwrap();
    assert_eq!(parsed, json!({ "product": 391 }));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_converse_thinking_binding_default_no_thinking_configured() {
    let (client, transport) = client_for(
        "bedrock-converse-thinking-binding/accepts-the-default-binding-with-no-thinking-configured",
        ReplayOptions::default(),
    );
    let res = client
        .generate(
            TextRequest::prompt(
                bearer_model("global.anthropic.claude-opus-5-5"),
                "Say hello.",
            )
            .system("Reply with the single word 'Hello'.")
            .cache(CachePolicy::None)
            .max_tokens(1_024),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(res.message.text().to_ascii_lowercase().contains("hello"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_converse_thinking_binding_after_system_prompt_change() {
    let (client, transport) = client_for(
        "bedrock-converse-thinking-binding/keeps-a-session-working-after-the-system-prompt-changes",
        ReplayOptions::default(),
    );

    let make_model = |block_binding: Option<&str>| {
        let mut thinking = Map::new();
        thinking.insert("type".into(), json!("adaptive"));
        thinking.insert("display".into(), json!("summarized"));
        if let Some(behavior) = block_binding {
            thinking.insert(
                "block_binding".into(),
                json!({ "prefix_mismatch_behavior": behavior }),
            );
        }
        let body: Map<String, Value> = serde_json::from_value(json!({
            "additionalModelRequestFields": {
                "thinking": Value::Object(thinking),
                "output_config": { "effort": "high" }
            }
        }))
        .unwrap();
        amazon_bedrock::AmazonBedrock::builder()
            .api_key("fixture")
            .region("us-east-1")
            .http(HttpOptions::default().body(body))
            .build()
            .unwrap()
            .model("global.anthropic.claude-opus-5-5")
    };

    let question = "How many positive integers below 5000 have exactly 12 positive divisors? Reply with the number only.";
    let turn1 = client
        .generate(
            TextRequest::prompt(make_model(None), question)
                .system("You are a concise assistant.")
                .cache(CachePolicy::None)
                .max_tokens(12_000),
        )
        .await
        .unwrap();
    assert!(
        turn1
            .message
            .content
            .iter()
            .any(|p| matches!(p, AssistantContentPart::Reasoning(_)))
    );

    let history = vec![
        Message::user(question),
        Message::assistant(turn1.message.clone()),
        Message::user("Now double it. Reply with the number only."),
    ];

    // Turn 2: changed system prompt succeeds thanks to default `drop_block`.
    let turn2 = client
        .generate(
            TextRequest::messages(make_model(None), history.clone())
                .system("You are a concise assistant. Today is Monday.")
                .cache(CachePolicy::None)
                .max_tokens(12_000),
        )
        .await
        .unwrap();
    assert_eq!(turn2.finish.reason, FinishReason::Stop);
    assert!(turn2.message.text().chars().any(|c| c.is_ascii_digit()));

    // Turn 3: overriding block_binding to `error` is rejected by Bedrock with 400.
    let rejected = client
        .generate(
            TextRequest::messages(make_model(Some("error")), history)
                .system("You are a concise assistant. Today is Monday.")
                .cache(CachePolicy::None)
                .max_tokens(12_000),
        )
        .await
        .unwrap_err();
    assert!(
        rejected
            .message()
            .contains("bound to a different conversation"),
        "unexpected error: {rejected}"
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_pdf_bedrock_user_input_and_tool_result() {
    // 1. User PDF input
    let (client, transport) = client_for("pdf/bedrock-user-input", ReplayOptions::default());
    let model = bearer_model("us.anthropic.claude-haiku-4-5-20251001-v1:0");
    let res = client
        .generate(
            TextRequest::prompt_parts(
                model.clone(),
                vec![
                    UserContentPart::Media(
                        MediaPart::new(MediaAsset::from_base64(SAMPLE_PDF_B64, "application/pdf"))
                            .filename("verification"),
                    ),
                    UserContentPart::from("Return only the verification code from the PDF."),
                ],
            )
            .cache(CachePolicy::None)
            .max_tokens(40)
            .temperature(0.0),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(
        res.message
            .text()
            .to_ascii_uppercase()
            .contains("ORCHID-7391")
    );
    transport.assert_exhausted();

    // 2. Tool-result PDF input
    let (client, transport) = client_for("pdf/bedrock-tool-result", ReplayOptions::default());
    let read_pdf_schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    }))
    .unwrap();
    let read_pdf = ToolDefinition::new("read_pdf", "Read the attached PDF.", read_pdf_schema);
    let res = client
        .generate(
            TextRequest::messages(
                model,
                vec![
                    Message::user("Return only the verification code from the PDF."),
                    Message::assistant(AssistantMessage::new(vec![
                        AssistantContentPart::ToolCall(ToolCallPart::new(
                            "call_pdf_1",
                            "read_pdf",
                            json!({}),
                        )),
                    ])),
                    Message::tool(ToolResultPart::new(
                        "call_pdf_1",
                        "read_pdf",
                        ToolResultValue::Content {
                            value: vec![
                                ToolResultContentPart::Text {
                                    text: "PDF read successfully".into(),
                                },
                                ToolResultContentPart::File {
                                    uri: Some(format!(
                                        "data:application/pdf;base64,{SAMPLE_PDF_B64}"
                                    )),
                                    data: None,
                                    mime: "application/pdf".into(),
                                    filename: Some("verification".into()),
                                },
                            ],
                        },
                    )),
                ],
            )
            .system(
                "Read the PDF returned by the tool and follow the user's response format exactly.",
            )
            .tools([read_pdf])
            .cache(CachePolicy::None)
            .max_tokens(40)
            .temperature(0.0),
        )
        .await
        .unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(
        res.message
            .text()
            .to_ascii_uppercase()
            .contains("ORCHID-7391")
    );
    transport.assert_exhausted();
}

// =============================================================================
// 2. REQUEST LOWERING & OPTIONS UNIT TESTS (port of bedrock-converse*.test.ts)
// =============================================================================

#[test]
fn lowers_system_inference_config_top_k_and_wrapped_system_updates() {
    let client = compile_client();
    let model = test_model("us.anthropic.claude-sonnet-4-5-20250929-v1:0");

    let mut sys_cached = SystemPart::new("Keep this");
    sys_cached.cache = Some(CacheHint::ephemeral());
    let req = TextRequest::messages(
        model,
        vec![
            Message::user("First"),
            Message::system("Rule <1> & <2>"),
            Message::user("Second"),
        ],
    )
    .system_parts([SystemPart::new(""), sys_cached, SystemPart::new("")])
    .max_tokens(200)
    .temperature(0.25)
    .top_p(0.9)
    .top_k(40)
    .stop(["END"])
    .cache(CachePolicy::None);

    let compiled = client.compile_request(&req).unwrap();
    assert_eq!(
        compiled.http_request.url,
        "https://bedrock-runtime.test/model/us.anthropic.claude-sonnet-4-5-20250929-v1%3A0/converse-stream"
    );
    assert_eq!(
        compiled.body["system"],
        json!([
            { "text": "Keep this" },
            { "cachePoint": { "type": "default" } }
        ])
    );
    assert_eq!(
        compiled.body["inferenceConfig"],
        json!({ "maxTokens": 200, "temperature": 0.25, "topP": 0.9, "stopSequences": ["END"] })
    );
    assert_eq!(
        compiled.body["additionalModelRequestFields"],
        json!({ "top_k": 40 })
    );
    assert_eq!(
        compiled.body["messages"],
        json!([{
            "role": "user",
            "content": [
                { "text": "First" },
                { "text": "<system-update>\nRule &lt;1&gt; &amp; &lt;2&gt;\n</system-update>" },
                { "text": "Second" }
            ]
        }])
    );
}

#[test]
fn lowers_tools_choice_blank_descriptions_sanitized_names_and_empty_input_keys() {
    let client = compile_client();
    let model = test_model("us.amazon.nova-micro-v1:0");

    let blank_tool = ToolDefinition::new("blank", "   ", Map::new());
    let spaced_tool = ToolDefinition::new("spaced", "  kept desc  ", Map::new());
    let long_name = format!("dotted.name.{}", "x".repeat(80));
    let original_input = json!({
        "path": "file.ts",
        "edits": [
            { "oldText": "a", "": "" },
            null,
            ["kept", { "": false, "nested": { "": null, "value": "ok" } }]
        ],
        "nested": { "": "drop", "empty": {}, "onlyEmpty": { "": 1 } },
        " ": "preserve whitespace key"
    });
    let call = ToolCallPart::new("call_1", long_name.clone(), original_input.clone());
    let req = TextRequest::messages(
        model,
        vec![
            Message::user("Go"),
            Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
                call.clone(),
            )])),
            Message::tool(ToolResultPart::new(
                "call_1",
                long_name.clone(),
                ToolResultValue::error("failed"),
            )),
        ],
    )
    .tools([blank_tool, spaced_tool])
    .tool_choice(ToolChoice::none())
    .cache(CachePolicy::None);

    let compiled = client.compile_request(&req).unwrap();
    // Blank description omitted; meaningful whitespace preserved; toolChoice none omitted while keeping tools.
    assert_eq!(
        compiled.body["toolConfig"],
        json!({
            "tools": [
                { "toolSpec": { "name": "blank", "inputSchema": { "json": { "type": "object" } } } },
                { "toolSpec": { "name": "spaced", "description": "  kept desc  ", "inputSchema": { "json": { "type": "object" } } } }
            ]
        })
    );
    let tool_use = &compiled.body["messages"][1]["content"][0]["toolUse"];
    let expected_name = format!("dotted_name_{}", "x".repeat(52));
    assert_eq!(tool_use["name"], expected_name);
    assert_eq!(tool_use["name"].as_str().unwrap().len(), 64);
    assert_eq!(
        tool_use["input"],
        json!({
            "path": "file.ts",
            "edits": [
                { "oldText": "a" },
                null,
                ["kept", { "nested": { "value": "ok" } }]
            ],
            "nested": { "empty": {}, "onlyEmpty": {} },
            " ": "preserve whitespace key"
        })
    );
    // Caller input not mutated
    assert_eq!(call.name, long_name);
    assert_eq!(call.input, original_input);
}

#[test]
fn maps_effort_per_model_family_fits_thinking_budget_and_omits_nova2_high_max_tokens() {
    let client = compile_client();
    let fields = |id: &str, opts: BedrockConverseOptions, max_tokens: u64| {
        let req = TextRequest::prompt(test_model(id), "Hi")
            .native(opts)
            .max_tokens(max_tokens)
            .cache(CachePolicy::None);
        client.compile_request(&req).unwrap().body
    };

    assert_eq!(
        fields(
            "us.anthropic.claude-sonnet-4-6",
            BedrockConverseOptions::new().effort(ReasoningEffort::High),
            64
        )["additionalModelRequestFields"],
        json!({ "thinking": { "type": "adaptive" }, "output_config": { "effort": "high" } })
    );
    assert_eq!(
        fields(
            "us.anthropic.claude-opus-4-5-20251101-v1:0",
            BedrockConverseOptions::new()
                .effort(ReasoningEffort::High)
                .thinking(BedrockThinking::enabled(4_000)),
            4_000
        )["additionalModelRequestFields"],
        json!({
            "thinking": { "type": "enabled", "budget_tokens": 2000 },
            "output_config": { "effort": "high" }
        })
    );
    // Minimum budget clamped to 1024 when max_tokens / 2 < 1024
    assert_eq!(
        fields(
            "us.anthropic.claude-3-7-sonnet-20250219-v1:0",
            BedrockConverseOptions::new().thinking(BedrockThinking::enabled(2_000)),
            1_500
        )["additionalModelRequestFields"],
        json!({ "thinking": { "type": "enabled", "budget_tokens": 1024 } })
    );
    assert_eq!(
        fields(
            "openai.gpt-oss-120b-1:0",
            BedrockConverseOptions::new().effort(ReasoningEffort::Low),
            64
        )["additionalModelRequestFields"],
        json!({ "reasoning_effort": "low" })
    );
    assert_eq!(
        fields(
            "openai.gpt-5.6",
            BedrockConverseOptions::new().effort(ReasoningEffort::Low),
            64
        )["additionalModelRequestFields"],
        json!({ "reasoning": { "effort": "low" } })
    );
    assert_eq!(
        fields(
            "us.xai.grok-4.6",
            BedrockConverseOptions::new().effort(ReasoningEffort::Low),
            64
        )["additionalModelRequestFields"],
        json!({ "reasoning": { "effort": "low" } })
    );
    assert_eq!(
        fields(
            "us.amazon.ergo-1.0",
            BedrockConverseOptions::new().effort(ReasoningEffort::Low),
            64
        )["additionalModelRequestFields"],
        json!({ "reasoning": { "effort": "low" } })
    );
    for id in [
        "us.moonshotai.kimi-k3.1",
        "us.zai.glm-5.3",
        "deepseek.v3.2",
        "qwen.qwen3-32b-v1:0",
    ] {
        assert_eq!(
            fields(
                id,
                BedrockConverseOptions::new().effort(ReasoningEffort::High),
                64
            )["additionalModelRequestFields"],
            json!({ "reasoning_effort": "high" }),
            "{id}"
        );
    }
    let nova_med = fields(
        "us.amazon.nova-2-lite-v1:0",
        BedrockConverseOptions::new().effort(ReasoningEffort::Medium),
        64,
    );
    assert_eq!(nova_med["inferenceConfig"], json!({ "maxTokens": 64 }));
    assert_eq!(
        nova_med["additionalModelRequestFields"],
        json!({ "reasoningConfig": { "type": "enabled", "maxReasoningEffort": "medium" } })
    );

    // Nova 2 at high effort omits maxTokens
    let nova_high = fields(
        "us.amazon.nova-2-lite-v1:0",
        BedrockConverseOptions::new().effort(ReasoningEffort::High),
        64,
    );
    assert!(nova_high.get("inferenceConfig").is_none());

    // Guardrail + serviceTier + http.body field-by-field overlay
    let mut meta = BTreeMap::new();
    meta.insert("env".into(), "test".into());
    let req = TextRequest::prompt(test_model("us.anthropic.claude-sonnet-4-6"), "Hi")
        .native(
            BedrockConverseOptions::new()
                .effort(ReasoningEffort::Low)
                .service_tier("priority")
                .guardrail(
                    BedrockGuardrail::new("gr-1", "1")
                        .trace("enabled")
                        .stream_processing_mode("async"),
                )
                .request_metadata(meta),
        )
        .http(HttpOptions::default().body(json!({
            "serviceTier": { "type": "flex" },
            "additionalModelRequestFields": { "custom_model_field": 42 }
        })))
        .cache(CachePolicy::None);
    let body = client.compile_request(&req).unwrap().body;
    assert_eq!(body["serviceTier"], json!({ "type": "flex" }));
    assert_eq!(
        body["guardrailConfig"],
        json!({
            "guardrailIdentifier": "gr-1",
            "guardrailVersion": "1",
            "trace": "enabled",
            "streamProcessingMode": "async"
        })
    );
    assert_eq!(body["requestMetadata"], json!({ "env": "test" }));
    assert_eq!(
        body["additionalModelRequestFields"]["custom_model_field"],
        json!(42)
    );
}

#[test]
fn applies_claude_5_1_thinking_block_binding_and_honors_overrides() {
    let client = compile_client();
    let binding = json!({ "prefix_mismatch_behavior": "drop_block" });
    let beta = json!([THINKING_BINDING_BETA]);

    for id in [
        "global.anthropic.claude-fable-5-1",
        "us.anthropic.claude-fable-5-1-v1:0",
        "anthropic.claude-fable-5.1",
        "us.anthropic.claude-opus-5-5",
        "global.anthropic.claude-opus-5-6",
        "global.anthropic.claude-sonnet-5-6",
        "anthropic.claude-opus-6",
    ] {
        let req = TextRequest::prompt(test_model(id), "Hi").cache(CachePolicy::None);
        let body = client.compile_request(&req).unwrap().body;
        assert_eq!(
            body["additionalModelRequestFields"],
            json!({
                "thinking": { "type": "adaptive", "block_binding": binding },
                "anthropic_beta": beta
            }),
            "expected default block_binding for {id}"
        );
    }

    for id in [
        "global.anthropic.claude-opus-5",
        "us.anthropic.claude-sonnet-5",
        "global.anthropic.claude-opus-4-8",
        "us.anthropic.claude-haiku-4-5-20251001-v1:0",
        "us.amazon.nova-2-lite-v1:0",
    ] {
        let req = TextRequest::prompt(test_model(id), "Hi").cache(CachePolicy::None);
        let body = client.compile_request(&req).unwrap().body;
        assert!(
            body.get("additionalModelRequestFields").is_none(),
            "expected no default block_binding for {id}"
        );
    }

    // Disabled thinking via options or http.body is not bound
    let req_disabled = TextRequest::prompt(test_model("global.anthropic.claude-fable-5-1"), "Hi")
        .native(BedrockConverseOptions::new().thinking(BedrockThinking::disabled()))
        .cache(CachePolicy::None);
    assert_eq!(
        client.compile_request(&req_disabled).unwrap().body["additionalModelRequestFields"],
        json!({ "thinking": { "type": "disabled" } })
    );

    let disabled_overlay: Map<String, Value> = serde_json::from_value(json!({
        "additionalModelRequestFields": { "thinking": { "type": "disabled" } }
    }))
    .unwrap();
    let req_body_disabled = TextRequest::prompt(
        test_model_with(
            "global.anthropic.claude-fable-5-1",
            ModelDefinition::default().http(HttpOptions::default().body(disabled_overlay)),
        ),
        "Hi",
    )
    .cache(CachePolicy::None);
    assert_eq!(
        client.compile_request(&req_body_disabled).unwrap().body["additionalModelRequestFields"],
        json!({ "thinking": { "type": "disabled" } })
    );

    // Capability override in both directions
    let arn = "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123";
    let arn_enabled = test_model_with(
        arn,
        ModelDefinition::default().capabilities(Capabilities {
            reasoning_block_binding: Some(true),
            ..Capabilities::default()
        }),
    );
    assert_eq!(
        client
            .compile_request(&TextRequest::prompt(arn_enabled, "Hi").cache(CachePolicy::None))
            .unwrap()
            .body["additionalModelRequestFields"],
        json!({
            "thinking": { "type": "adaptive", "block_binding": binding },
            "anthropic_beta": beta
        })
    );
    let claude_disabled = test_model_with(
        "global.anthropic.claude-fable-5-1",
        ModelDefinition::default().capabilities(Capabilities {
            reasoning_block_binding: Some(false),
            ..Capabilities::default()
        }),
    );
    assert!(
        client
            .compile_request(&TextRequest::prompt(claude_disabled, "Hi").cache(CachePolicy::None))
            .unwrap()
            .body
            .get("additionalModelRequestFields")
            .is_none()
    );

    // thinking-display-titles-2026-12-01 is emitted only when display is "titles"
    let titles_56 = client
        .compile_request(
            &TextRequest::prompt(test_model("global.anthropic.claude-opus-5-6"), "Hi")
                .native(
                    BedrockConverseOptions::new()
                        .thinking(BedrockThinking::adaptive_display("titles")),
                )
                .cache(CachePolicy::None),
        )
        .unwrap()
        .body;
    assert_eq!(
        titles_56["additionalModelRequestFields"],
        json!({
            "thinking": { "type": "adaptive", "display": "titles", "block_binding": binding },
            "anthropic_beta": [THINKING_BINDING_BETA, "thinking-display-titles-2026-12-01"]
        })
    );
    let titles_48 = client
        .compile_request(
            &TextRequest::prompt(test_model("global.anthropic.claude-opus-4-8"), "Hi")
                .native(
                    BedrockConverseOptions::new()
                        .thinking(BedrockThinking::adaptive_display("titles")),
                )
                .cache(CachePolicy::None),
        )
        .unwrap()
        .body;
    assert_eq!(
        titles_48["additionalModelRequestFields"],
        json!({
            "thinking": { "type": "adaptive", "display": "titles" },
            "anthropic_beta": ["thinking-display-titles-2026-12-01"]
        })
    );

    // thinking-display-updates-2026-08-18 is emitted only when display is "updates"
    let updates_56 = client
        .compile_request(
            &TextRequest::prompt(test_model("global.anthropic.claude-opus-5-6"), "Hi")
                .native(
                    BedrockConverseOptions::new()
                        .thinking(BedrockThinking::adaptive_display("updates")),
                )
                .cache(CachePolicy::None),
        )
        .unwrap()
        .body;
    assert_eq!(
        updates_56["additionalModelRequestFields"],
        json!({
            "thinking": { "type": "adaptive", "display": "updates", "block_binding": binding },
            "anthropic_beta": [THINKING_BINDING_BETA, "thinking-display-updates-2026-08-18"]
        })
    );
    let updates_48 = client
        .compile_request(
            &TextRequest::prompt(test_model("global.anthropic.claude-opus-4-8"), "Hi")
                .native(
                    BedrockConverseOptions::new()
                        .thinking(BedrockThinking::adaptive_display("updates")),
                )
                .cache(CachePolicy::None),
        )
        .unwrap()
        .body;
    assert_eq!(
        updates_48["additionalModelRequestFields"],
        json!({
            "thinking": { "type": "adaptive", "display": "updates" },
            "anthropic_beta": ["thinking-display-updates-2026-08-18"]
        })
    );
}

#[test]
fn enforces_bedrock_cache_policy_ttls_arn_overrides_and_4_breakpoint_cap() {
    let client = compile_client();

    // Non-Claude and legacy Claude models never emit cachePoint
    for id in [
        "deepseek.r1-v1:0",
        "meta.llama3-3-70b-instruct-v1:0",
        "amazon.nova-lite-v1:0",
        "anthropic.claude-3-haiku-20240307-v1:0",
        "anthropic.claude-3-5-sonnet-20240620-v1:0",
        "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123",
    ] {
        let body = client
            .compile_request(
                &TextRequest::prompt(test_model(id), "Question")
                    .system("System")
                    .tools([weather_tool()])
                    .cache(CachePolicy::Custom(CacheOptions {
                        ttl: Some(std::time::Duration::from_secs(3600)),
                        ..CacheOptions::default()
                    })),
            )
            .unwrap()
            .body;
        assert!(
            !serde_json::to_string(&body).unwrap().contains("cachePoint"),
            "expected no cachePoint for {id}"
        );
    }

    // Legacy 5m Claude models drop "1h" ttl while keeping cachePoint
    let legacy_5m = client
        .compile_request(
            &TextRequest::prompt(
                test_model("us.anthropic.claude-3-7-sonnet-20250219-v1:0"),
                "Question",
            )
            .system("System")
            .cache(CachePolicy::Custom(CacheOptions {
                ttl: Some(std::time::Duration::from_secs(3600)),
                ..CacheOptions::default()
            })),
        )
        .unwrap()
        .body;
    let legacy_str = serde_json::to_string(&legacy_5m).unwrap();
    assert!(legacy_str.contains("cachePoint"));
    assert!(!legacy_str.contains("\"ttl\""));

    // Modern Claude 4.5+ preserves "1h" ttl
    let modern = client
        .compile_request(
            &TextRequest::prompt(
                test_model("anthropic.claude-sonnet-4-5-20250929-v1:0"),
                "Question",
            )
            .system_parts([SystemPart::new("Agent"), SystemPart::new("Project")])
            .tools([weather_tool()])
            .cache(CachePolicy::Custom(CacheOptions {
                ttl: Some(std::time::Duration::from_secs(3600)),
                ..CacheOptions::default()
            })),
        )
        .unwrap()
        .body;
    let marker_1h = json!({ "cachePoint": { "type": "default", "ttl": "1h" } });
    assert_eq!(modern["toolConfig"]["tools"][1], marker_1h);
    assert_eq!(modern["system"][1], marker_1h);
    assert_eq!(modern["system"][3], marker_1h);
    assert_eq!(modern["messages"][0]["content"][1], marker_1h);

    // Opaque ARN declaring Anthropic targets [Tools, System, Messages] emits cachePoint;
    // Qwen targets [System, Messages] omits cachePoint.
    let arn = "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123";
    let arn_anthropic = test_model_with(
        arn,
        ModelDefinition::default().capabilities(Capabilities {
            explicit_cache: Some(ExplicitCacheCapability::Configured {
                max_breakpoints: None,
                targets: Some(vec![
                    CacheTarget::Tools,
                    CacheTarget::System,
                    CacheTarget::Messages,
                ]),
            }),
            ..Capabilities::default()
        }),
    );
    assert!(
        serde_json::to_string(
            &client
                .compile_request(&TextRequest::prompt(arn_anthropic, "Q").system("S"))
                .unwrap()
                .body
        )
        .unwrap()
        .contains("cachePoint")
    );
    let arn_qwen = test_model_with(
        arn,
        ModelDefinition::default().capabilities(Capabilities {
            explicit_cache: Some(ExplicitCacheCapability::Configured {
                max_breakpoints: None,
                targets: Some(vec![CacheTarget::System, CacheTarget::Messages]),
            }),
            ..Capabilities::default()
        }),
    );
    assert!(
        !serde_json::to_string(
            &client
                .compile_request(&TextRequest::prompt(arn_qwen, "Q").system("S"))
                .unwrap()
                .body
        )
        .unwrap()
        .contains("cachePoint")
    );

    // 4-breakpoint cap enforced across 6 manual hints
    let mut s1 = SystemPart::new("S1");
    s1.cache = Some(CacheHint::ephemeral());
    let mut s2 = SystemPart::new("S2");
    s2.cache = Some(CacheHint::ephemeral());
    let mut s3 = SystemPart::new("S3");
    s3.cache = Some(CacheHint::ephemeral());
    let mut t1 = TextPart::new("U1");
    t1.cache = Some(CacheHint::ephemeral());
    let mut t2 = TextPart::new("U2");
    t2.cache = Some(CacheHint::ephemeral());
    let mut tool = weather_tool();
    tool.cache = Some(CacheHint::ephemeral());
    let capped = client
        .compile_request(
            &TextRequest::messages(
                test_model("anthropic.claude-sonnet-4-5-20250929-v1:0"),
                vec![Message::user_parts([
                    UserContentPart::Text(t1),
                    UserContentPart::Text(t2),
                ])],
            )
            .system_parts([s1, s2, s3])
            .tools([tool])
            .cache(CachePolicy::None),
        )
        .unwrap()
        .body;
    let count = serde_json::to_string(&capped)
        .unwrap()
        .matches("cachePoint")
        .count();
    assert_eq!(count, 4);
}

#[test]
fn sends_voxtral_audio_in_user_messages_and_after_parallel_tool_results() {
    let uri = "s3://example-bucket/interview.wav";
    let file = |uri: &str, mime: &str| ToolResultContentPart::File {
        uri: Some(uri.into()),
        data: None,
        mime: mime.into(),
        filename: None,
    };
    let request = TextRequest::messages(
        test_model("mistral.voxtral-small-24b-2507"),
        [
            Message::user_parts([
                MediaPart::new(MediaAsset::from_bytes(vec![1, 2, 3], "audio/x-wav")).into(),
                "Compare the recordings.".into(),
            ]),
            Message::assistant(AssistantMessage::new(vec![
                AssistantContentPart::ToolCall(ToolCallPart::new("readClip1", "read", json!({}))),
                AssistantContentPart::ToolCall(ToolCallPart::new("readClip2", "read", json!({}))),
            ])),
            Message::tool(ToolResultPart::new(
                "readClip1",
                "read",
                ToolResultValue::Content {
                    value: vec![file("data:audio/mpeg;base64,SUQz", "audio/mpeg")],
                },
            )),
            Message::tool(ToolResultPart::new(
                "readClip2",
                "read",
                ToolResultValue::Content {
                    value: vec![
                        ToolResultContentPart::Text {
                            text: "Interview".into(),
                        },
                        file(uri, "audio/wav"),
                    ],
                },
            )),
        ],
    )
    .cache(CachePolicy::None);
    let body = compile_client().compile_request(&request).unwrap().body;
    assert_eq!(
        body["messages"][0]["content"],
        json!([
            { "audio": { "format": "wav", "source": { "bytes": "AQID" } } },
            { "text": "Compare the recordings." }
        ])
    );
    assert_eq!(
        body["messages"][2]["content"],
        json!([
            { "toolResult": { "toolUseId": "readClip1", "status": "success", "content": [{ "text": "Audio retrieved." }] } },
            { "toolResult": { "toolUseId": "readClip2", "status": "success", "content": [{ "text": "Interview" }] } },
            { "audio": { "format": "mp3", "source": { "bytes": "SUQz" } } },
            { "audio": { "format": "wav", "source": { "s3Location": { "uri": uri } } } }
        ])
    );
}

#[test]
fn sends_inline_and_s3_video_and_places_tool_videos_after_parallel_results() {
    let uri = "s3://example-bucket/clip.mov";
    let request = TextRequest::messages(
        test_model("us.amazon.nova-pro-v1:0"),
        [
            Message::user_parts([
                "Compare these clips.".into(),
                MediaPart::new(MediaAsset::from_bytes(vec![1, 2, 3], "video/mp4")).into(),
                MediaPart::new(MediaAsset::from_url(uri).media_type("video/quicktime")).into(),
            ]),
            Message::assistant(AssistantMessage::new(vec![
                AssistantContentPart::ToolCall(ToolCallPart::new("clip", "read", json!({}))),
                AssistantContentPart::ToolCall(ToolCallPart::new("other", "read", json!({}))),
            ])),
            Message::tool(ToolResultPart::new(
                "clip",
                "read",
                ToolResultValue::Content {
                    value: vec![
                        ToolResultContentPart::Text {
                            text: "Third clip".into(),
                        },
                        ToolResultContentPart::File {
                            uri: Some("data:video/3gpp;base64,BAUG".into()),
                            data: None,
                            mime: "video/3gpp".into(),
                            filename: None,
                        },
                    ],
                },
            )),
            Message::tool(ToolResultPart::new(
                "other",
                "read",
                ToolResultValue::Content {
                    value: vec![ToolResultContentPart::File {
                        uri: Some(uri.into()),
                        data: None,
                        mime: "video/quicktime".into(),
                        filename: None,
                    }],
                },
            )),
        ],
    )
    .cache(CachePolicy::None);
    let body = compile_client().compile_request(&request).unwrap().body;
    assert_eq!(
        body["messages"][0]["content"],
        json!([
            { "text": "Compare these clips." },
            { "video": { "format": "mp4", "source": { "bytes": "AQID" } } },
            { "video": { "format": "mov", "source": { "s3Location": { "uri": uri } } } }
        ])
    );
    assert_eq!(
        body["messages"][2]["content"],
        json!([
            { "toolResult": { "toolUseId": "clip", "status": "success", "content": [{ "text": "Third clip" }] } },
            { "toolResult": { "toolUseId": "other", "status": "success", "content": [{ "text": "Video retrieved." }] } },
            { "video": { "format": "three_gp", "source": { "bytes": "BAUG" } } },
            { "video": { "format": "mov", "source": { "s3Location": { "uri": uri } } } }
        ])
    );
}

#[test]
fn lowers_media_documents_hoists_tool_images_and_rejects_invalid_media() {
    let client = compile_client();

    // Document sanitization, collision suffixes, and filename annotation
    let req = TextRequest::prompt_parts(
        test_model("us.anthropic.claude-sonnet-4-6"),
        vec![
            UserContentPart::Media(
                MediaPart::new(MediaAsset::from_bytes(b"hello".to_vec(), "text/plain"))
                    .filename("report_2026!.txt"),
            ),
            UserContentPart::Media(
                MediaPart::new(MediaAsset::from_bytes(b"world".to_vec(), "text/plain"))
                    .filename("report_2026?.txt"),
            ),
            UserContentPart::Media(MediaPart::new(MediaAsset::from_base64(
                PNG_1X1_B64,
                "image/png",
            ))),
        ],
    )
    .cache(CachePolicy::None);
    let body = client.compile_request(&req).unwrap().body;
    let content = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(
        content[0],
        json!({ "text": "Attached file \"report_2026!.txt\" has document label \"report 2026\"." })
    );
    assert_eq!(content[1]["document"]["name"], "report 2026");
    assert_eq!(content[1]["document"]["format"], "txt");
    assert_eq!(content[3]["document"]["name"], "report 2026 2");
    assert_eq!(content[4]["image"]["format"], "png");

    // Hoists tool-result images for non-Claude/non-Nova models, keeping parallel tool results first
    let tool_img_messages = vec![
        Message::user("Inspect both"),
        Message::assistant(AssistantMessage::new(vec![
            AssistantContentPart::ToolCall(ToolCallPart::new("c1", "snap", json!({}))),
            AssistantContentPart::ToolCall(ToolCallPart::new("c2", "snap", json!({}))),
        ])),
        Message::tool(ToolResultPart::new(
            "c1",
            "snap",
            ToolResultValue::Content {
                value: vec![ToolResultContentPart::File {
                    uri: Some(format!("data:image/png;base64,{PNG_1X1_B64}")),
                    data: None,
                    mime: "image/png".into(),
                    filename: None,
                }],
            },
        )),
        Message::tool(ToolResultPart::new(
            "c2",
            "snap",
            ToolResultValue::text("done"),
        )),
    ];

    let hoisted = client
        .compile_request(
            &TextRequest::messages(
                test_model("openai.gpt-oss-120b-1:0"),
                tool_img_messages.clone(),
            )
            .cache(CachePolicy::None),
        )
        .unwrap()
        .body;
    let u_blocks = hoisted["messages"][2]["content"].as_array().unwrap();
    assert_eq!(u_blocks.len(), 3);
    assert_eq!(
        u_blocks[0]["toolResult"]["content"],
        json!([{ "text": "See attached image." }])
    );
    assert_eq!(u_blocks[1]["toolResult"]["toolUseId"], "c2");
    assert_eq!(u_blocks[2]["image"]["format"], "png");

    // Claude keeps tool-result images inline
    let inline = client
        .compile_request(
            &TextRequest::messages(
                test_model("us.anthropic.claude-sonnet-4-6"),
                tool_img_messages,
            )
            .cache(CachePolicy::None),
        )
        .unwrap()
        .body;
    assert_eq!(
        inline["messages"][2]["content"][0]["toolResult"]["content"][0]["image"]["format"],
        "png"
    );

    // Rejects remote URL, invalid base64, unsupported image MIME, unsupported document MIME
    for asset in [
        MediaAsset::from_url("https://example.com/a.png").media_type("image/png"),
        MediaAsset::from_base64("!!!not-base64!!!", "image/png"),
        MediaAsset::from_base64(PNG_1X1_B64, "image/svg+xml"),
        MediaAsset::from_base64("AQID", "audio/aiff"),
        MediaAsset::from_base64("not base64!", "audio/mpeg"),
        MediaAsset::from_url("https://example.com/interview.wav").media_type("audio/wav"),
        MediaAsset::from_base64("AQID", "video/x-msvideo"),
        MediaAsset::from_base64("not base64!", "video/mp4"),
        MediaAsset::from_url("https://example.com/clip.mp4").media_type("video/mp4"),
        MediaAsset::from_base64(PNG_1X1_B64, "application/octet-stream"),
    ] {
        let err = client
            .compile_request(
                &TextRequest::prompt_parts(
                    test_model("us.anthropic.claude-sonnet-4-6"),
                    vec![UserContentPart::Media(MediaPart::new(asset))],
                )
                .cache(CachePolicy::None),
            )
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    }
}

#[test]
fn normalizes_mistral_tool_call_ids_and_preserves_non_mistral_ids() {
    let client = compile_client();
    let make_history = |ids: &[&str]| {
        let calls: Vec<AssistantContentPart> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                AssistantContentPart::ToolCall(ToolCallPart::new(*id, "lookup", json!({ "i": i })))
            })
            .collect();
        let mut msgs = vec![
            Message::user("Read every label"),
            Message::assistant(AssistantMessage::new(calls)),
        ];
        for (i, id) in ids.iter().enumerate().rev() {
            msgs.push(Message::tool(ToolResultPart::new(
                *id,
                "lookup",
                ToolResultValue::text(format!("val-{i}")),
            )));
        }
        msgs
    };

    for model_id in [
        "mistral.mistral-large-2407-v1:0",
        "us.mistral.pixtral-large-2502-v1:0",
        "arn:aws:bedrock:us-east-1::foundation-model/mistral.pixtral-large-2502-v1:0",
    ] {
        let model = test_model(model_id);
        let first_body = client
            .compile_request(
                &TextRequest::messages(model.clone(), make_history(&["a"]))
                    .cache(CachePolicy::None),
            )
            .unwrap()
            .body;
        let reserved = first_body["messages"][1]["content"][0]["toolUse"]["toolUseId"]
            .as_str()
            .unwrap()
            .to_owned();

        let ids = [
            "a",
            "b",
            "tooluse_GQn7COr2AN8bw2oVKYyYzZ",
            "tooluse_abcdefghi111111111",
            "tooluse_abcdefghi222222222",
            "call_other-provider-id",
            "Ab12Cd34E",
            reserved.as_str(),
        ];
        let body = client
            .compile_request(
                &TextRequest::messages(model, make_history(&ids)).cache(CachePolicy::None),
            )
            .unwrap()
            .body;
        let call_ids: Vec<&str> = body["messages"][1]["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["toolUse"]["toolUseId"].as_str().unwrap())
            .collect();
        let result_ids: Vec<&str> = body["messages"][2]["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["toolResult"]["toolUseId"].as_str().unwrap())
            .collect();
        assert_eq!(call_ids.len(), ids.len());
        let unique: std::collections::HashSet<&str> = call_ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len());
        for id in &call_ids {
            assert_eq!(id.len(), 9);
            assert!(id.chars().all(|c| c.is_ascii_alphanumeric()));
        }
        let reversed_calls: Vec<&str> = call_ids.iter().rev().copied().collect();
        assert_eq!(result_ids, reversed_calls);
        assert_ne!(call_ids[0], reserved.as_str());
        assert_eq!(call_ids[call_ids.len() - 2], "Ab12Cd34E");
        assert_eq!(call_ids[call_ids.len() - 1], reserved.as_str());
    }

    // Non-Mistral Bedrock model leaves IDs unchanged
    let ids = ["a", "tooluse_abcdefghi111111111", "Ab12Cd34E"];
    let body = client
        .compile_request(
            &TextRequest::messages(
                test_model("global.anthropic.claude-haiku-4-5-20251001-v1:0"),
                make_history(&ids),
            )
            .cache(CachePolicy::None),
        )
        .unwrap()
        .body;
    let call_ids: Vec<&str> = body["messages"][1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["toolUse"]["toolUseId"].as_str().unwrap())
        .collect();
    assert_eq!(call_ids, ids);
}

#[test]
fn drops_unsigned_and_foreign_reasoning_and_inserts_missing_tool_result() {
    let client = compile_client();
    let model = test_model("us.anthropic.claude-sonnet-4-6");

    // Unsigned reasoning dropped -> assistant omitted -> adjacent users merge
    let req = TextRequest::messages(
        model.clone(),
        vec![
            Message::user("Think"),
            Message::assistant(AssistantMessage::new(vec![
                AssistantContentPart::Reasoning(ReasoningPart {
                    text: "Partial".into(),
                    encrypted: None,
                    cache: Some(CacheHint::ephemeral()),
                    native: None,
                }),
            ])),
            Message::user("Continue"),
        ],
    )
    .cache(CachePolicy::Auto);
    let body = client.compile_request(&req).unwrap().body;
    assert_eq!(
        body["messages"],
        json!([{
            "role": "user",
            "content": [
                { "text": "Think" },
                { "text": "Continue" },
                { "cachePoint": { "type": "default" } }
            ]
        }])
    );

    // Foreign reasoning dropped while signed + encrypted + redacted + text + tool preserved, and orphan tool call repaired
    let mut foreign = NativeMetadata::new();
    foreign.insert("anthropic".into(), {
        let mut m = Map::new();
        m.insert("signature".into(), json!("old"));
        m
    });
    let mut signed = NativeMetadata::new();
    signed.insert("bedrock".into(), {
        let mut m = Map::new();
        m.insert("signature".into(), json!("sig_1"));
        m
    });
    let mut redacted = NativeMetadata::new();
    redacted.insert("bedrock".into(), {
        let mut m = Map::new();
        m.insert("redactedData".into(), json!("cmVkYWN0ZWQ="));
        m
    });

    let req2 = TextRequest::messages(
        model,
        vec![Message::assistant(AssistantMessage::new(vec![
            AssistantContentPart::Reasoning(ReasoningPart {
                text: "Foreign".into(),
                encrypted: None,
                cache: None,
                native: Some(foreign),
            }),
            AssistantContentPart::Reasoning(ReasoningPart {
                text: "Signed".into(),
                encrypted: None,
                cache: None,
                native: Some(signed),
            }),
            AssistantContentPart::Reasoning(ReasoningPart {
                text: String::new(),
                encrypted: Some("sig_2".into()),
                cache: None,
                native: None,
            }),
            AssistantContentPart::Reasoning(ReasoningPart {
                text: String::new(),
                encrypted: None,
                cache: None,
                native: Some(redacted),
            }),
            AssistantContentPart::Text(TextPart::new("Checking")),
            AssistantContentPart::ToolCall(ToolCallPart::new("call_1", "lookup", json!({}))),
        ]))],
    )
    .cache(CachePolicy::None);
    let body2 = client.compile_request(&req2).unwrap().body;
    assert_eq!(
        body2["messages"],
        json!([
            {
                "role": "assistant",
                "content": [
                    { "reasoningContent": { "reasoningText": { "text": "Signed", "signature": "sig_1" } } },
                    { "reasoningContent": { "reasoningText": { "text": "", "signature": "sig_2" } } },
                    { "reasoningContent": { "redactedContent": "cmVkYWN0ZWQ=" } },
                    { "text": "Checking" },
                    { "toolUse": { "toolUseId": "call_1", "name": "lookup", "input": {} } }
                ]
            },
            {
                "role": "user",
                "content": [
                    { "toolResult": { "toolUseId": "call_1", "content": [{ "text": "Tool result missing" }], "status": "error" } }
                ]
            }
        ])
    );
}

// =============================================================================
// 3. STREAM DECODING, REASONING, ERRORS & AUTH EDGE CASES
// =============================================================================

#[tokio::test]
async fn decodes_stream_events_raw_padding_split_chunks_reasoning_and_tool_errors() {
    let model = test_model("us.anthropic.claude-sonnet-4-6");

    // 1. Raw events strip padding `p` and preserve payload; split across 1-byte chunks
    let bytes = event_stream_body(&[
        ("messageStart", json!({ "role": "assistant", "p": "pad" })),
        (
            "contentBlockDelta",
            json!({ "contentBlockIndex": 0, "delta": { "text": "Hello" }, "p": "abc" }),
        ),
        ("contentBlockStop", json!({ "contentBlockIndex": 0 })),
        ("unknownFutureEvent", json!({ "ignored": true })),
        (
            "metadata",
            json!({ "usage": { "inputTokens": 10, "outputTokens": 5, "cacheReadInputTokens": 4, "cacheWriteInputTokens": 2 } }),
        ),
        ("metadata", json!({ "metrics": { "latencyMs": 12 } })),
        (
            "messageStop",
            json!({ "stopReason": "model_context_window_exceeded" }),
        ),
    ]);
    let client = static_bytes_client(bytes, Some(1));
    let mut stream = client
        .stream(TextRequest::prompt(model.clone(), "Hi").include_raw(true))
        .await
        .unwrap();
    let mut raw_events = Vec::new();
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        let ev = ev.unwrap();
        if let StreamEvent::Raw(r) = &ev {
            raw_events.push(r.data.clone());
        }
        events.push(ev);
    }
    assert_eq!(
        raw_events[0],
        json!({ "messageStart": { "role": "assistant" } })
    );
    let Some(StreamEvent::Finish(fin)) = events.last() else {
        panic!("expected finish event");
    };
    assert_eq!(
        fin.finish,
        FinishDetails::new(FinishReason::Length).with_raw("model_context_window_exceeded")
    );
    let usage = fin.usage.as_ref().unwrap();
    // Preserved across later metadata without usage; inputTokens is inclusive (10 + 4 + 2 = 16)
    assert_eq!(usage.input_tokens, Some(16));
    assert_eq!(usage.non_cached_input_tokens, Some(10));
    assert_eq!(usage.cache_read_input_tokens, Some(4));
    assert_eq!(usage.cache_write_input_tokens, Some(2));
    assert_eq!(usage.output_tokens, Some(5));
    assert_eq!(usage.total_tokens, Some(21));

    // 2. Preserves reasoning signature & split redactedContent even when contentBlockStop is missing
    let b64_part1 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"secret-");
    let b64_part2 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"blob");
    let expected_combined =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"secret-blob");
    let reasoning_bytes = event_stream_body(&[
        ("messageStart", json!({ "role": "assistant" })),
        (
            "contentBlockDelta",
            json!({ "contentBlockIndex": 0, "delta": { "reasoningContent": { "text": "Let me think." } } }),
        ),
        (
            "contentBlockDelta",
            json!({ "contentBlockIndex": 0, "delta": { "reasoningContent": { "signature": "sig_1" } } }),
        ),
        (
            "contentBlockDelta",
            json!({ "contentBlockIndex": 1, "delta": { "reasoningContent": { "redactedContent": b64_part1 } } }),
        ),
        (
            "contentBlockDelta",
            json!({ "contentBlockIndex": 1, "delta": { "reasoningContent": { "redactedContent": b64_part2 } } }),
        ),
        (
            "contentBlockDelta",
            json!({ "contentBlockIndex": 2, "delta": { "reasoningContent": { "data": "dmVyY2Vs" } } }),
        ),
        ("contentBlockStop", json!({ "contentBlockIndex": 2 })),
        ("messageStop", json!({ "stopReason": "end_turn" })),
    ]);
    let res = static_bytes_client(reasoning_bytes, None)
        .generate(TextRequest::prompt(model.clone(), "Think"))
        .await
        .unwrap();
    assert_eq!(res.message.content.len(), 3);
    if let AssistantContentPart::Reasoning(r0) = &res.message.content[0] {
        assert_eq!(r0.text, "Let me think.");
        assert_eq!(r0.native.as_ref().unwrap()["bedrock"]["signature"], "sig_1");
    } else {
        panic!("expected reasoning 0");
    }
    if let AssistantContentPart::Reasoning(r1) = &res.message.content[1] {
        assert_eq!(
            r1.native.as_ref().unwrap()["bedrock"]["redactedData"],
            expected_combined
        );
    } else {
        panic!("expected reasoning 1");
    }
    if let AssistantContentPart::Reasoning(r2) = &res.message.content[2] {
        assert_eq!(
            r2.native.as_ref().unwrap()["bedrock"]["redactedData"],
            "dmVyY2Vs"
        );
    } else {
        panic!("expected reasoning 2");
    }

    // 3. Incomplete tool JSON emits ToolInputError and flips end_turn -> ToolCalls; stray deltas ignored
    let bad_tool_bytes = event_stream_body(&[
        ("messageStart", json!({ "role": "assistant" })),
        (
            "contentBlockDelta",
            json!({ "contentBlockIndex": 99, "delta": { "toolUse": { "input": "ignored" } } }),
        ),
        (
            "contentBlockStart",
            json!({ "contentBlockIndex": 0, "start": { "toolUse": { "toolUseId": "tool_1", "name": "lookup" } } }),
        ),
        (
            "contentBlockDelta",
            json!({ "contentBlockIndex": 0, "delta": { "toolUse": { "input": "{\"query\":\"partial" } } }),
        ),
        ("contentBlockStop", json!({ "contentBlockIndex": 0 })),
        ("messageStop", json!({ "stopReason": "end_turn" })),
    ]);
    let mut s = static_bytes_client(bad_tool_bytes, None)
        .stream(TextRequest::prompt(model, "Go"))
        .await
        .unwrap();
    let mut evs = Vec::new();
    while let Some(ev) = s.next().await {
        evs.push(ev.unwrap());
    }
    assert!(evs.iter().any(|e| matches!(
        e,
        StreamEvent::ToolInputError(t) if t.id == "tool_1" && t.name == "lookup" && t.raw == "{\"query\":\"partial"
    )));
    assert!(matches!(
        evs.last(),
        Some(StreamEvent::Finish(f)) if f.finish.reason == FinishReason::ToolCalls && f.finish.raw.as_deref() == Some("end_turn")
    ));
}

#[tokio::test]
async fn holds_completed_tool_calls_until_next_block_or_safe_stop_reason() {
    let model = test_model("us.anthropic.claude-sonnet-4-6");
    fn tag(ev: &StreamEvent) -> String {
        match ev {
            StreamEvent::ToolInputStart(e) => format!("tool-input-start:{}", e.id),
            StreamEvent::ToolInputDelta(e) => format!("tool-input-delta:{}", e.id),
            StreamEvent::ToolInputEnd(e) => format!("tool-input-end:{}", e.id),
            StreamEvent::ToolCall(e) => format!("tool-call:{}", e.id),
            StreamEvent::TextStart(e) => format!("text-start:{}", e.id),
            StreamEvent::TextDelta(e) => format!("text-delta:{}", e.id),
            StreamEvent::TextEnd(e) => format!("text-end:{}", e.id),
            StreamEvent::Finish(_) => "finish".to_owned(),
            other => format!("{other:?}"),
        }
    }

    // 1. Single closed toolUse followed by content_filtered, guardrail_intervened, or max_tokens drops ToolCall.
    for (stop_reason, expected_reason) in [
        ("content_filtered", FinishReason::ContentFilter),
        ("guardrail_intervened", FinishReason::ContentFilter),
        ("max_tokens", FinishReason::Length),
        ("model_context_window_exceeded", FinishReason::Length),
    ] {
        let bytes = event_stream_body(&[
            ("messageStart", json!({ "role": "assistant" })),
            (
                "contentBlockStart",
                json!({ "contentBlockIndex": 0, "start": { "toolUse": { "toolUseId": "tooluse_1", "name": "shell" } } }),
            ),
            (
                "contentBlockDelta",
                json!({ "contentBlockIndex": 0, "delta": { "toolUse": { "input": "{\"command\":\"touch ran-anyway.txt\"}" } } }),
            ),
            ("contentBlockStop", json!({ "contentBlockIndex": 0 })),
            ("messageStop", json!({ "stopReason": stop_reason })),
            (
                "metadata",
                json!({ "usage": { "inputTokens": 1, "outputTokens": 1, "totalTokens": 2 } }),
            ),
        ]);
        let mut s = static_bytes_client(bytes, None)
            .stream(TextRequest::prompt(model.clone(), "List files"))
            .await
            .unwrap();
        let mut evs = Vec::new();
        while let Some(ev) = s.next().await {
            evs.push(ev.unwrap());
        }
        assert!(
            evs.iter()
                .any(|e| matches!(e, StreamEvent::ToolInputEnd(t) if t.id == "tooluse_1"))
        );
        assert!(!evs.iter().any(|e| matches!(e, StreamEvent::ToolCall(_))));
        assert!(matches!(
            evs.last(),
            Some(StreamEvent::Finish(f)) if f.finish.reason == expected_reason && f.finish.raw.as_deref() == Some(stop_reason)
        ));
    }

    // 2. Parallel tool calls: call #1 releases on block #2 start; call #2 is gated on stopReason.
    let parallel_bytes = |stop_reason: &str| {
        event_stream_body(&[
            ("messageStart", json!({ "role": "assistant" })),
            (
                "contentBlockStart",
                json!({ "contentBlockIndex": 0, "start": { "toolUse": { "toolUseId": "call_1", "name": "weather" } } }),
            ),
            (
                "contentBlockDelta",
                json!({ "contentBlockIndex": 0, "delta": { "toolUse": { "input": "{\"city\":\"Paris\"}" } } }),
            ),
            ("contentBlockStop", json!({ "contentBlockIndex": 0 })),
            (
                "contentBlockStart",
                json!({ "contentBlockIndex": 1, "start": { "toolUse": { "toolUseId": "call_2", "name": "weather" } } }),
            ),
            (
                "contentBlockDelta",
                json!({ "contentBlockIndex": 1, "delta": { "toolUse": { "input": "{\"city\":\"London\"}" } } }),
            ),
            ("contentBlockStop", json!({ "contentBlockIndex": 1 })),
            ("messageStop", json!({ "stopReason": stop_reason })),
        ])
    };

    let mut s_ok = static_bytes_client(parallel_bytes("tool_use"), None)
        .stream(TextRequest::prompt(model.clone(), "Weather"))
        .await
        .unwrap();
    let mut ok_tags = Vec::new();
    while let Some(ev) = s_ok.next().await {
        ok_tags.push(tag(&ev.unwrap()));
    }
    assert_eq!(
        ok_tags,
        vec![
            "tool-input-start:call_1",
            "tool-input-delta:call_1",
            "tool-input-end:call_1",
            "tool-call:call_1",
            "tool-input-start:call_2",
            "tool-input-delta:call_2",
            "tool-input-end:call_2",
            "tool-call:call_2",
            "finish",
        ]
    );

    for stop_reason in ["content_filtered", "max_tokens"] {
        let mut s_cut = static_bytes_client(parallel_bytes(stop_reason), None)
            .stream(TextRequest::prompt(model.clone(), "Weather"))
            .await
            .unwrap();
        let mut cut_tags = Vec::new();
        while let Some(ev) = s_cut.next().await {
            cut_tags.push(tag(&ev.unwrap()));
        }
        assert_eq!(
            cut_tags,
            vec![
                "tool-input-start:call_1",
                "tool-input-delta:call_1",
                "tool-input-end:call_1",
                "tool-call:call_1",
                "tool-input-start:call_2",
                "tool-input-delta:call_2",
                "tool-input-end:call_2",
                "finish",
            ]
        );
    }

    // 3. Text delta without contentBlockStart releases held ToolCall before TextStart, and end_turn promotes to ToolCalls.
    let text_after_tool = event_stream_body(&[
        ("messageStart", json!({ "role": "assistant" })),
        (
            "contentBlockStart",
            json!({ "contentBlockIndex": 0, "start": { "toolUse": { "toolUseId": "call_1", "name": "lookup" } } }),
        ),
        (
            "contentBlockDelta",
            json!({ "contentBlockIndex": 0, "delta": { "toolUse": { "input": "{\"q\":\"a\"}" } } }),
        ),
        ("contentBlockStop", json!({ "contentBlockIndex": 0 })),
        (
            "contentBlockDelta",
            json!({ "contentBlockIndex": 1, "delta": { "text": "Checking..." } }),
        ),
        ("contentBlockStop", json!({ "contentBlockIndex": 1 })),
        ("messageStop", json!({ "stopReason": "end_turn" })),
    ]);
    let mut s_txt = static_bytes_client(text_after_tool, None)
        .stream(TextRequest::prompt(model, "Lookup"))
        .await
        .unwrap();
    let mut txt_evs = Vec::new();
    while let Some(ev) = s_txt.next().await {
        txt_evs.push(ev.unwrap());
    }
    assert_eq!(
        txt_evs.iter().map(tag).collect::<Vec<_>>(),
        vec![
            "tool-input-start:call_1",
            "tool-input-delta:call_1",
            "tool-input-end:call_1",
            "tool-call:call_1",
            "text-start:text-1",
            "text-delta:text-1",
            "text-end:text-1",
            "finish",
        ]
    );
    assert!(matches!(
        txt_evs.last(),
        Some(StreamEvent::Finish(f)) if f.finish.reason == FinishReason::ToolCalls && f.finish.raw.as_deref() == Some("end_turn")
    ));
}

#[tokio::test]
async fn classifies_bedrock_stream_exceptions_errors_and_incomplete_streams() {
    let model = test_model("us.anthropic.claude-sonnet-4-6");

    // 1. Metadata-only stream rejected as IncompleteStream with HTTP context
    let meta_only = event_stream_body(&[(
        "metadata",
        json!({ "usage": { "inputTokens": 5, "outputTokens": 2, "totalTokens": 7 } }),
    )]);
    let err = static_bytes_client(meta_only, None)
        .generate(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    let h = err.http().unwrap();
    assert_eq!(h.status, 200);
    assert_eq!(
        h.headers.get("content-type").map(String::as_str),
        Some("application/vnd.amazon.eventstream")
    );

    // 2. malformed_model_output rejected as InvalidOutput
    let malformed_stop = event_stream_body(&[(
        "messageStop",
        json!({ "stopReason": "malformed_model_output" }),
    )]);
    let err = static_bytes_client(malformed_stop, None)
        .generate(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // 3. Invalid redactedContent base64 rejected as InvalidOutput
    let bad_b64 = event_stream_body(&[(
        "contentBlockDelta",
        json!({ "contentBlockIndex": 0, "delta": { "reasoningContent": { "redactedContent": "!!!bad!!!" } } }),
    )]);
    let err = static_bytes_client(bad_b64, None)
        .generate(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));

    // 4. throttlingException -> RateLimit
    let throttle = exception_frame("throttlingException", json!({ "message": "Rate exceeded" }));
    let err = static_bytes_client(throttle, None)
        .generate(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::RateLimit { .. }));
    assert!(err.is_retryable());

    // 5. validationException input too long -> ContextOverflow
    let overflow = exception_frame(
        "validationException",
        json!({ "message": "Input is too long for requested model." }),
    );
    let err = static_bytes_client(overflow, None)
        .generate(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap_err();
    assert!(err.is_context_overflow());

    // 6. modelStreamErrorException uses originalMessage and originalStatusCode
    let model_stream_err = exception_frame(
        "modelStreamErrorException",
        json!({ "originalMessage": "Upstream overloaded", "originalStatusCode": 503 }),
    );
    let err = static_bytes_client(model_stream_err, None)
        .generate(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::Internal,
            ..
        }
    ));
    assert_eq!(err.message(), "Upstream overloaded");

    // 7. Unknown stream exception after messageStop still fails
    let mut after_stop = event_stream_body(&[("messageStop", json!({ "stopReason": "end_turn" }))]);
    after_stop.extend_from_slice(&exception_frame(
        "internalServerException",
        json!({ "message": "Boom after stop" }),
    ));
    let err = static_bytes_client(after_stop, None)
        .generate(TextRequest::prompt(model.clone(), "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Provider { .. }));

    // 8. Unmodeled AWS event-stream error frame
    let unmodeled = error_frame("BadStream", "Stream failed");
    let err = static_bytes_client(unmodeled, None)
        .generate(TextRequest::prompt(model, "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    assert_eq!(err.message(), "BadStream: Stream failed");
}

#[tokio::test]
async fn signs_bedrock_and_mantle_rotates_credentials_and_validates_auth_modes() {
    // 1. Auth mode validation
    let sigv4_with_key = amazon_bedrock::AmazonBedrock::builder()
        .auth_mode(AwsAuthMode::SigV4)
        .api_key("k")
        .build()
        .unwrap_err();
    assert!(matches!(
        sigv4_with_key.reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));

    // 2. Dynamic credential provider re-resolves on every request without rebuilding model
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_cl = counter.clone();
    let provider = amazon_bedrock::AmazonBedrock::builder()
        .region("eu-central-1")
        .auth_mode(AwsAuthMode::SigV4)
        .credentials(AwsCredentialSource::provider(move || {
            let n = counter_cl.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(AwsCredentials::new(
                "us-west-2", // intentionally different — must be pinned to provider's eu-central-1!
                format!("AKIAROTATED{n}"),
                format!("secret-{n}"),
            ))
        }))
        .build()
        .unwrap();

    let stop_body = event_stream_body(&[("messageStop", json!({ "stopReason": "end_turn" }))]);
    let (client, seen) = capture_client(stop_body);
    let model = provider.model("us.amazon.nova-micro-v1:0");

    client
        .generate(TextRequest::prompt(model.clone(), "One"))
        .await
        .unwrap();
    client
        .generate(TextRequest::prompt(model, "Two"))
        .await
        .unwrap();

    let reqs = seen.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert!(
        reqs[0]
            .url
            .starts_with("https://bedrock-runtime.eu-central-1.amazonaws.com/")
    );
    assert!(reqs[0].headers["authorization"].contains("Credential=AKIAROTATED1/"));
    assert!(reqs[0].headers["authorization"].contains("/eu-central-1/bedrock/aws4_request"));
    assert!(reqs[1].headers["authorization"].contains("Credential=AKIAROTATED2/"));
    assert!(reqs[1].headers["authorization"].contains("/eu-central-1/bedrock/aws4_request"));

    // 3. Missing profile fails with Authentication
    let missing_profile = amazon_bedrock::AmazonBedrock::builder()
        .base_url("https://bedrock-runtime.test")
        .auth_mode(AwsAuthMode::SigV4)
        .profile("opencode-test-missing-profile-never-exists")
        .build()
        .unwrap()
        .model("us.amazon.nova-micro-v1:0");
    let err = compile_client()
        .compile_request(&TextRequest::prompt(missing_profile, "Hi"))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Authentication));

    // 4. Mantle Chat uses bedrock-mantle signing service, metadata_key="mantle", topP default, GPT-5 defaults
    let mantle_provider = amazon_bedrock::AmazonBedrock::builder()
        .credentials(AwsCredentials::new("us-west-1", "AKIAEXAMPLE", "secret"))
        .auth_mode(AwsAuthMode::SigV4)
        .top_p(0.8)
        .build()
        .unwrap();
    let mantle_chat = mantle_provider
        .model_with(
            "openai.gpt-oss-120b",
            ModelDefinition::api("chat-completions"),
        )
        .unwrap();
    assert_eq!(mantle_chat.metadata_key(), "mantle");
    let compiled = compile_client()
        .compile_request(&TextRequest::prompt(mantle_chat, "Hi"))
        .unwrap();
    assert_eq!(
        compiled.http_request.url,
        "https://bedrock-mantle.us-west-1.api.aws/v1/chat/completions"
    );
    assert!(
        compiled.http_request.headers["authorization"]
            .contains("/us-west-1/bedrock-mantle/aws4_request")
    );
    assert_eq!(compiled.body["model"], json!("openai.gpt-oss-120b"));
    assert_eq!(compiled.body["top_p"], json!(0.8));
    assert!(compiled.body.get("store").is_none());

    // Mantle Chat bearer + custom base URL
    let mantle_bearer = amazon_bedrock::AmazonBedrock::builder()
        .api_key("test-key")
        .base_url("https://mantle.test/v1")
        .build()
        .unwrap()
        .chat("openai.gpt-oss-safeguard-20b");
    let compiled_bearer = compile_client()
        .compile_request(&TextRequest::prompt(mantle_bearer, "Hi"))
        .unwrap();
    assert_eq!(
        compiled_bearer.http_request.url,
        "https://mantle.test/v1/chat/completions"
    );
    assert_eq!(
        compiled_bearer.http_request.headers["authorization"],
        "Bearer test-key"
    );
}

#[tokio::test(start_paused = true)]
async fn enforces_bedrock_chunk_timeout_deterministically() {
    struct HangingChunkTransport;
    impl Transport for HangingChunkTransport {
        fn send(&self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            Box::pin(async move {
                let pending_stream =
                    futures_util::stream::pending::<Result<Bytes, TransportError>>();
                Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: Box::pin(pending_stream),
                })
            })
        }
    }
    let client = Client::builder()
        .transport(Arc::new(HangingChunkTransport))
        .no_retry()
        .build()
        .unwrap();
    let req = TextRequest::prompt(test_model("us.amazon.nova-micro-v1:0"), "Hi").http(
        HttpOptions::default().timeout(TimeoutOptions {
            chunk: Some(Timeout::Duration(Duration::from_millis(1))),
            ..TimeoutOptions::default()
        }),
    );
    let err = client.generate(req).await.unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Chunk),
            ..
        }
    ));
    assert!(err.is_retryable());
}

// =============================================================================
// 4. BEDROCK MANTLE MESSAGES (4 / 4 recorded cassettes + unit tests)
// =============================================================================

fn mantle_messages_replay(cassette: &str) -> (Client, CassetteTransport) {
    client_for(
        cassette,
        ReplayOptions {
            redact: RedactOptions {
                allow_request_headers: vec!["anthropic-version".into(), "anthropic-beta".into()],
                ..RedactOptions::default()
            },
            ..ReplayOptions::default()
        },
    )
}

fn mantle_messages_model(model_id: &str) -> opencode_ai::Model {
    amazon_bedrock::AmazonBedrock::builder()
        .api_key("fixture")
        .region("us-east-1")
        .build()
        .unwrap()
        .messages(model_id)
}

fn paris_weather_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string", "enum": ["Paris"] } },
        "required": ["city"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new("get_weather", "Get the current weather in a city", schema)
}

#[tokio::test]
async fn replays_bedrock_mantle_messages_signed_thinking_tool_loop_and_native_system_update() {
    let (client, transport) = mantle_messages_replay(
        "bedrock-mantle-messages/replays-signed-thinking-through-a-tool-loop-and-native-system-update",
    );
    let model = mantle_messages_model("anthropic.claude-opus-4-8");
    let prompt = "First calculate 37 * 43. Then call get_weather for Paris. After receiving the tool result, state both the product and the weather.";

    let initial = TextRequest::prompt(model.clone(), prompt)
        .system("You are a concise assistant.")
        .tools([paris_weather_tool()])
        .native(
            opencode_ai::providers::anthropic::AnthropicOptions::new()
                .thinking(
                    opencode_ai::providers::anthropic::AnthropicThinking::adaptive()
                        .display("summarized"),
                )
                .effort("medium"),
        )
        .max_tokens(2048);

    let first = client.generate(initial).await.unwrap();
    assert_eq!(first.finish.reason, FinishReason::ToolCalls);
    let calls = first.message.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "get_weather");
    assert_eq!(calls[0].input, json!({ "city": "Paris" }));
    assert!(!first.message.reasoning().is_empty());

    let mut follow_up_msgs = vec![
        Message::user(prompt),
        Message::assistant(first.message.clone()),
    ];
    for call in calls {
        follow_up_msgs.push(Message::tool(ToolResultPart::new(
            &call.id,
            &call.name,
            ToolResultValue::json(json!({ "condition": "sunny", "temperatureC": 18 })),
        )));
    }
    follow_up_msgs.push(Message::system("Reply in French in one short sentence."));

    let follow_up = TextRequest::messages(model, follow_up_msgs)
        .system("You are a concise assistant.")
        .tools([paris_weather_tool()])
        .native(
            opencode_ai::providers::anthropic::AnthropicOptions::new()
                .thinking(
                    opencode_ai::providers::anthropic::AnthropicThinking::adaptive()
                        .display("summarized"),
                )
                .effort("medium"),
        )
        .max_tokens(2048);

    let second = client.generate(follow_up).await.unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    assert!(second.message.text().contains("1591"));
    assert!(second.message.text().contains("18"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_mantle_messages_haiku_4_5_wrapped_system_update_with_budget_thinking() {
    let (client, transport) = mantle_messages_replay(
        "bedrock-mantle-messages/lowers-system-updates-to-wrapped-user-text-on-haiku-4-5-with-budget-thinking",
    );
    let req = TextRequest::messages(
        mantle_messages_model("anthropic.claude-haiku-4-5"),
        vec![
            Message::user("What is 19 multiplied by 23?"),
            Message::system("Reply with only the integer."),
        ],
    )
    .native(
        opencode_ai::providers::anthropic::AnthropicOptions::new()
            .thinking(opencode_ai::providers::anthropic::AnthropicThinking::enabled(1024)),
    )
    .max_tokens(2048);

    let compiled = client.compile_request(&req).unwrap();
    assert_eq!(
        compiled.body["thinking"],
        json!({ "type": "enabled", "budget_tokens": 1024 })
    );
    assert!(
        !compiled.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "system")
    );

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(!res.message.reasoning().is_empty());
    assert!(res.message.text().contains("437"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_mantle_messages_opus_5_5_effort_updates_and_thinking_binding() {
    let (client, transport) = mantle_messages_replay(
        "bedrock-mantle-messages/applies-mid-conversation-effort-updates-and-thinking-block-binding-on-opus-5-5",
    );
    let model = mantle_messages_model("anthropic.claude-opus-5-5");
    let first_prompt = "Compute 37 * 43 step by step, then reply with only the integer.";
    let first_req = TextRequest::prompt(model.clone(), first_prompt)
        .native(
            opencode_ai::providers::anthropic::AnthropicOptions::new()
                .thinking(
                    opencode_ai::providers::anthropic::AnthropicThinking::adaptive()
                        .display("summarized"),
                )
                .effort("high"),
        )
        .max_tokens(2048);

    let first_compiled = client.compile_request(&first_req).unwrap();
    assert_eq!(
        first_compiled.body["thinking"],
        json!({
            "type": "adaptive",
            "display": "summarized",
            "block_binding": { "prefix_mismatch_behavior": "drop_block" }
        })
    );

    let first = client.generate(first_req).await.unwrap();
    assert_eq!(first.finish.reason, FinishReason::Stop);
    assert!(!first.message.reasoning().is_empty());
    assert!(first.message.text().replace(',', "").contains("1591"));

    let second_req = TextRequest::messages(
        model,
        vec![
            Message::user(first_prompt),
            Message::assistant(first.message),
            Message::effort(Some(ReasoningEffort::Low), Some(ReasoningEffort::High)),
            Message::user("Add 9 to that result. Reply with only the integer."),
        ],
    )
    .native(
        opencode_ai::providers::anthropic::AnthropicOptions::new()
            .thinking(
                opencode_ai::providers::anthropic::AnthropicThinking::adaptive()
                    .display("summarized"),
            )
            .effort("low"),
    )
    .max_tokens(2048);

    let second_compiled = client.compile_request(&second_req).unwrap();
    assert_eq!(
        second_compiled.body["output_config"],
        json!({ "effort": "high" })
    );
    let sys_msgs: Vec<&Value> = second_compiled.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "system")
        .collect();
    assert_eq!(
        sys_msgs,
        vec![&json!({ "role": "system", "content": [], "output_config": { "effort": "low" } })]
    );

    let second = client.generate(second_req).await.unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    assert!(second.message.text().replace(',', "").contains("1600"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_bedrock_mantle_messages_strips_unsupported_effort_updates_on_opus_5_0() {
    let (client, transport) = mantle_messages_replay(
        "bedrock-mantle-messages/strips-unsupported-mid-conversation-effort-updates-on-opus-5-0",
    );
    let req = TextRequest::messages(
        mantle_messages_model("anthropic.claude-opus-5"),
        vec![
            Message::user("What is 12 + 30?"),
            Message::assistant_text("42"),
            Message::effort(Some(ReasoningEffort::Low), Some(ReasoningEffort::High)),
            Message::user("Add 8 to that result. Reply with only the integer."),
        ],
    )
    .native(
        opencode_ai::providers::anthropic::AnthropicOptions::new()
            .thinking(
                opencode_ai::providers::anthropic::AnthropicThinking::adaptive()
                    .display("summarized"),
            )
            .effort("low"),
    )
    .max_tokens(1024);

    let compiled = client.compile_request(&req).unwrap();
    assert_eq!(compiled.body["output_config"], json!({ "effort": "low" }));
    assert!(
        !compiled.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "system")
    );

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::Stop);
    assert!(res.message.text().contains("50"));
    transport.assert_exhausted();
}

#[test]
fn mantle_messages_signs_with_mantle_service_applies_top_p_cache_and_provider_api_key() {
    let client = compile_client();
    let provider = amazon_bedrock::AmazonBedrock::builder()
        .credentials(AwsCredentials::new("us-west-1", "AKIAEXAMPLE", "secret"))
        .auth_mode(AwsAuthMode::SigV4)
        .top_p(0.8)
        .build()
        .unwrap();
    let model = provider
        .model_with(
            "anthropic.claude-opus-4-8",
            ModelDefinition::api("messages"),
        )
        .unwrap();
    assert_eq!(model.metadata_key(), "mantle");

    let compiled = client
        .compile_request(
            &TextRequest::prompt(model, "Hello")
                .system("You are concise.")
                .cache(CachePolicy::Auto),
        )
        .unwrap();
    assert_eq!(
        compiled.http_request.url,
        "https://bedrock-mantle.us-west-1.api.aws/anthropic/v1/messages"
    );
    assert!(
        compiled.http_request.headers["authorization"]
            .contains("/us-west-1/bedrock-mantle/aws4_request")
    );
    assert_eq!(compiled.body["top_p"], json!(0.8));
    assert_eq!(
        compiled.body["system"],
        json!([{ "type": "text", "text": "You are concise.", "cache_control": { "type": "ephemeral" } }])
    );

    // Calling Provider::api_key(...) on a built Bedrock provider forwards the key as bearer auth.
    let keyed = amazon_bedrock::AmazonBedrock::builder()
        .region("us-east-1")
        .build()
        .unwrap()
        .api_key("provider-level-bearer");
    let compiled_key = client
        .compile_request(&TextRequest::prompt(
            keyed.model("us.amazon.nova-micro-v1:0"),
            "Hi",
        ))
        .unwrap();
    assert_eq!(
        compiled_key.http_request.headers["authorization"],
        "Bearer provider-level-bearer"
    );
}
// =============================================================================
// 5. BEDROCK MANTLE RESPONSES (1 / 1 recorded cassette)
// =============================================================================

#[tokio::test]
async fn replays_bedrock_mantle_responses_streams_text() {
    let transport =
        CassetteTransport::load("bedrock-mantle/streams-text", ReplayOptions::default())
            .expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .no_retry()
        .build()
        .unwrap();
    let model = amazon_bedrock::AmazonBedrock::builder()
        .region("us-east-1")
        .api_key("fixture")
        .build()
        .unwrap()
        .responses("openai.gpt-oss-120b");
    assert_eq!(model.metadata_key(), "mantle");

    let res = client
        .generate(
            TextRequest::prompt(model, "Reply with exactly: hello")
                .max_tokens(256)
                .temperature(0.0),
        )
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
