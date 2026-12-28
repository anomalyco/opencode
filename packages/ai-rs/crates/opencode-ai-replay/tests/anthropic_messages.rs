//! Comprehensive protocol, streaming, compaction, thinking-binding, cache-policy, effort-updates,
//! tool-updates, auth, error, timeout (fake clock), and abort tests for Anthropic Messages.
//!
//! Ports:
//! - `packages/ai/test/provider/anthropic-messages.test.ts`
//! - `packages/ai/test/provider/anthropic-compaction.test.ts`
//! - `packages/ai/test/provider/anthropic-thinking-binding.test.ts`
//! - `packages/ai/test/cache-policy.test.ts` (explicit-cache / Anthropic scenarios)
//! - `packages/ai/test/effort-updates.test.ts` (Anthropic scenarios)
//! - `packages/ai/test/tool-updates.test.ts` (Anthropic scenarios)

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use opencode_ai::apis;
use opencode_ai::providers::anthropic::{
    self, AnthropicOptions, AnthropicThinking, ThinkingBlockBinding,
};
use opencode_ai::providers::{anthropic_compatible, opencode};
use opencode_ai::{
    AiErrorReason, AssistantContentPart, AssistantMessage, AuthSource, CacheHint,
    CacheMessagesPolicy, CachePolicy, CachePolicyObject, Capabilities, Client, CompactionPart,
    Compatibility, FinishReason, HttpOptions, HttpRequest, HttpResponse, MediaAsset, MediaPart,
    Message, Model, ModelDefinition, NativeMetadata, Provider, ProviderProblem, ReasoningEffort,
    ReasoningPart, Request, StreamEvent, SystemPart, TextPart, Timeout, TimeoutConfig,
    TimeoutScope, ToolCallPart, ToolChanges, ToolChoice, ToolDefinition, ToolResultContentPart,
    ToolResultPart, ToolResultValue, ToolUpdateKind, Transport, TransportError, UsageCostSource,
};
use serde_json::{Value, json};

// =============================================================================
// Test Helpers
// =============================================================================

struct FixedTransport {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
    captured: Arc<Mutex<Vec<HttpRequest>>>,
}

impl FixedTransport {
    fn sse(body: String) -> (Self, Arc<Mutex<Vec<HttpRequest>>>) {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".into(), "text/event-stream".into());
        let captured = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                status: 200,
                headers,
                body,
                captured: captured.clone(),
            },
            captured,
        )
    }

    fn status_json(
        status: u16,
        body: &str,
        extra_headers: &[(&str, &str)],
    ) -> (Self, Arc<Mutex<Vec<HttpRequest>>>) {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".into(), "application/json".into());
        for (k, v) in extra_headers {
            headers.insert((*k).to_owned(), (*v).to_owned());
        }
        let captured = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                status,
                headers,
                body: body.to_owned(),
                captured: captured.clone(),
            },
            captured,
        )
    }
}

impl Transport for FixedTransport {
    fn send(
        &self,
        request: HttpRequest,
    ) -> opencode_ai::transport::BoxFuture<'_, Result<HttpResponse, TransportError>> {
        self.captured.lock().unwrap().push(request);
        let status = self.status;
        let headers = self.headers.clone();
        let body = self.body.clone();
        Box::pin(async move {
            Ok(HttpResponse {
                status,
                headers,
                body: Box::pin(futures_util::stream::iter(vec![Ok(Bytes::from(body))])),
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

fn sse_named(event: &str, data: &str) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

fn client_with_sse(body: String) -> (Client, Arc<Mutex<Vec<HttpRequest>>>) {
    let (transport, captured) = FixedTransport::sse(body);
    let client = Client::builder()
        .transport(Arc::new(transport))
        .build()
        .unwrap();
    (client, captured)
}

fn compile_client() -> Client {
    let (transport, _) = FixedTransport::sse(String::new());
    Client::builder()
        .transport(Arc::new(transport))
        .build()
        .unwrap()
}

fn anthropic_model(id: &str) -> Model {
    Provider::builder("anthropic")
        .base_url("https://api.anthropic.test/v1/")
        .auth(AuthSource::header("x-api-key", "test"))
        .metadata_key("anthropic")
        .api(apis::messages())
        .build()
        .unwrap()
        .try_model(id)
        .unwrap()
}

fn base_request() -> Request {
    Request::prompt(anthropic_model("claude-sonnet-4-5"), "Say hello.")
        .system_parts([SystemPart::new("You are concise.").cache(CacheHint::ephemeral())])
        .cache(CachePolicy::None)
        .max_tokens(20)
        .temperature(0.0)
}

fn simple_tool(name: &str, desc: &str) -> ToolDefinition {
    ToolDefinition::new(name, desc, json!({ "type": "object", "properties": {} }))
}

fn meta_entry(key: &str, value: Value) -> NativeMetadata {
    let mut meta = NativeMetadata::new();
    meta.insert(key.to_owned(), value.as_object().unwrap().clone());
    meta
}

// =============================================================================
// 1. Request Lowering, Thinking, Options, System Updates, Tools, Media
// =============================================================================

#[test]
fn prepares_anthropic_messages_target_and_headers() {
    let client = compile_client();
    let compiled = client.compile_request(&base_request()).unwrap();

    assert_eq!(
        compiled.http_request.url,
        "https://api.anthropic.test/v1/messages?beta=true"
    );
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("anthropic-version")
            .map(String::as_str),
        Some("2023-06-01")
    );
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("anthropic-beta")
            .map(String::as_str),
        Some("interleaved-thinking-2025-05-14")
    );
    assert_eq!(
        compiled
            .http_request
            .headers
            .get("x-api-key")
            .map(String::as_str),
        Some("test")
    );
    assert_eq!(
        Value::Object(compiled.body),
        json!({
            "model": "claude-sonnet-4-5",
            "system": [{ "type": "text", "text": "You are concise.", "cache_control": { "type": "ephemeral" } }],
            "messages": [{ "role": "user", "content": [{ "type": "text", "text": "Say hello." }] }],
            "stream": true,
            "max_tokens": 20,
            "temperature": 0
        })
    );
}

#[test]
fn omits_empty_system_text_while_preserving_whitespace() {
    let client = compile_client();
    let empty = client
        .compile_request(&base_request().system_parts([SystemPart::new("")]))
        .unwrap();
    let ws = client
        .compile_request(&base_request().system_parts([SystemPart::new(" ")]))
        .unwrap();

    assert!(empty.body.get("system").is_none());
    assert_eq!(ws.body["system"], json!([{ "type": "text", "text": " " }]));
}

#[test]
fn filters_whitespace_only_text_and_removes_empty_messages() {
    let client = compile_client();
    let req = Request::messages(
        anthropic_model("claude-sonnet-4-5"),
        [
            Message::user(" \n\t"),
            Message::user_parts([]),
            Message::user_parts([
                TextPart::new("").into(),
                TextPart::new("  Keep this spacing.  ").into(),
                TextPart::new(" \n\t").into(),
            ]),
            Message::assistant_text(" \n\t"),
            Message::assistant(AssistantMessage::new(vec![])),
            Message::assistant(AssistantMessage::new(vec![
                AssistantContentPart::Reasoning(ReasoningPart::new("")),
            ])),
            Message::assistant(AssistantMessage::new(vec![
                AssistantContentPart::Text(TextPart::new("")),
                AssistantContentPart::Reasoning(
                    ReasoningPart::new("")
                        .native(meta_entry("anthropic", json!({ "signature": "sig_1" }))),
                ),
            ])),
        ],
    )
    .cache(CachePolicy::None);

    let compiled = client.compile_request(&req).unwrap();
    assert_eq!(
        compiled.body["messages"],
        json!([
            { "role": "user", "content": [{ "type": "text", "text": "  Keep this spacing.  " }] },
            { "role": "assistant", "content": [{ "type": "thinking", "thinking": "", "signature": "sig_1" }] }
        ])
    );
}

#[test]
fn lowers_adaptive_enabled_disabled_thinking_and_fits_budget() {
    let client = compile_client();

    let adaptive = client
        .compile_request(
            &base_request().provider_options(
                AnthropicOptions::new()
                    .thinking(AnthropicThinking::adaptive().display("summarized"))
                    .effort("low"),
            ),
        )
        .unwrap();
    assert_eq!(
        adaptive.body["thinking"],
        json!({ "type": "adaptive", "display": "summarized" })
    );
    assert_eq!(adaptive.body["output_config"], json!({ "effort": "low" }));

    let enabled =
        client
            .compile_request(&base_request().max_tokens(4_096).provider_options(
                AnthropicOptions::new().thinking(AnthropicThinking::enabled(1_024)),
            ))
            .unwrap();
    let legacy =
        client
            .compile_request(&base_request().max_tokens(4_096).provider_options(
                AnthropicOptions::new().thinking(AnthropicThinking::enabled(2_048)),
            ))
            .unwrap();
    let disabled = client
        .compile_request(
            &base_request()
                .provider_options(AnthropicOptions::new().thinking(AnthropicThinking::disabled())),
        )
        .unwrap();

    assert_eq!(
        enabled.body["thinking"],
        json!({ "type": "enabled", "budget_tokens": 1_024 })
    );
    assert_eq!(
        legacy.body["thinking"],
        json!({ "type": "enabled", "budget_tokens": 2_048 })
    );
    assert_eq!(disabled.body["thinking"], json!({ "type": "disabled" }));

    // Budget fitting: capped at half max_tokens, floor at 1024
    for (max_tokens, expected_budget) in [(64_000, 31_999), (20_000, 10_000), (1_500, 1_024)] {
        let fitted = client
            .compile_request(&base_request().max_tokens(max_tokens).provider_options(
                AnthropicOptions::new().thinking(AnthropicThinking::enabled(31_999)),
            ))
            .unwrap();
        assert_eq!(
            fitted.body["thinking"],
            json!({ "type": "enabled", "budget_tokens": expected_budget })
        );
    }
}

#[test]
fn lowers_typed_options_speed_open_enums_and_http_body_overlay() {
    use opencode_ai::providers::anthropic::{
        AnthropicCacheControl, AnthropicContainer, AnthropicMetadata, JsonOutputFormat,
        OutputConfig,
    };
    let client = compile_client();

    let typed = client
        .compile_request(
            &base_request().provider_options(
                AnthropicOptions::new()
                    .service_tier("auto")
                    .metadata(AnthropicMetadata {
                        user_id: Some("user_1".into()),
                    })
                    .container(AnthropicContainer::Params {
                        id: Some("container_1".into()),
                        skills: None,
                    })
                    .inference_geo("us")
                    .cache_control(AnthropicCacheControl::ephemeral_with_ttl("1h"))
                    .output_config(OutputConfig {
                        effort: None,
                        format: Some(JsonOutputFormat::json_schema(json!({ "type": "object" }))),
                    }),
            ),
        )
        .unwrap();
    assert_eq!(typed.body["service_tier"], "auto");
    assert_eq!(typed.body["metadata"], json!({ "user_id": "user_1" }));
    assert_eq!(typed.body["container"], json!({ "id": "container_1" }));
    assert_eq!(typed.body["inference_geo"], "us");
    assert_eq!(
        typed.body["cache_control"],
        json!({ "type": "ephemeral", "ttl": "1h" })
    );
    assert_eq!(
        typed.body["output_config"],
        json!({ "format": { "type": "json_schema", "schema": { "type": "object" } } })
    );

    let compact_opts = client
        .compile_request(
            &base_request().provider_options(
                AnthropicOptions::new()
                    .service_tier("standard_only")
                    .container(AnthropicContainer::Id("container_2".into()))
                    .inference_geo("eu")
                    .cache_control(AnthropicCacheControl::ephemeral())
                    .output_config(OutputConfig {
                        effort: Some("low".into()),
                        format: None,
                    }),
            ),
        )
        .unwrap();
    assert_eq!(compact_opts.body["service_tier"], "standard_only");
    assert_eq!(compact_opts.body["container"], "container_2");
    assert_eq!(compact_opts.body["inference_geo"], "eu");
    assert_eq!(
        compact_opts.body["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(
        compact_opts.body["output_config"],
        json!({ "effort": "low" })
    );

    // Fast mode speed + beta header
    let fast = client
        .compile_request(&base_request().provider_options(AnthropicOptions::new().speed("fast")))
        .unwrap();
    assert_eq!(fast.body["speed"], "fast");
    assert_eq!(
        fast.http_request
            .headers
            .get("anthropic-beta")
            .map(String::as_str),
        Some("interleaved-thinking-2025-05-14,fast-mode-2026-02-01")
    );

    // Open enum pass-through + raw wire escape hatch via http.body
    let open = client
        .compile_request(
            &base_request()
                .provider_options(
                    AnthropicOptions::new()
                        .service_tier("future-tier")
                        .thinking(AnthropicThinking::adaptive().display("future-display")),
                )
                .http(HttpOptions::default().body(json!({ "unknownOption": true }))),
        )
        .unwrap();
    assert_eq!(open.body["service_tier"], "future-tier");
    assert_eq!(
        open.body["thinking"],
        json!({ "type": "adaptive", "display": "future-display" })
    );
    assert_eq!(open.body["unknownOption"], true);

    // Invalid cache_control TTL is still rejected
    let err = client
        .compile_request(
            &base_request().provider_options(
                AnthropicOptions::new()
                    .cache_control(AnthropicCacheControl::ephemeral_with_ttl("future-ttl")),
            ),
        )
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
}

#[test]
fn chronological_system_updates_native_vs_wrapped_and_holding() {
    let client = compile_client();
    let opus48 = anthropic_model("claude-opus-4-8");
    let sonnet45 = anthropic_model("claude-sonnet-4-5");

    // Native on Opus 4.8 with cache hint
    let native = client
        .compile_request(
            &Request::messages(
                opus48.clone(),
                [
                    Message::user("Before."),
                    Message::system_parts([
                        SystemPart::new("Operator update.").cache(CacheHint::ephemeral())
                    ]),
                    Message::assistant_text("After."),
                ],
            )
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        native.body["messages"],
        json!([
            { "role": "user", "content": [{ "type": "text", "text": "Before." }] },
            { "role": "system", "content": [{ "type": "text", "text": "Operator update.", "cache_control": { "type": "ephemeral" } }] },
            { "role": "assistant", "content": [{ "type": "text", "text": "After." }] }
        ])
    );

    // Documented / later Claude families support native system updates
    for id in [
        "claude-opus-4-8",
        "claude-opus-5-1",
        "claude-sonnet-5",
        "claude-haiku-5-1",
        "claude-fable-6",
        "anthropic/claude-mythos-7.2",
        "claude-sonnet-5-5",
        "claude-opus-4-8@20260101",
        "claude-nova-6",
    ] {
        let c = client
            .compile_request(
                &Request::messages(
                    anthropic_model(id),
                    [
                        Message::user("Before."),
                        Message::system("Update."),
                        Message::assistant_text("After."),
                    ],
                )
                .cache(CachePolicy::None),
            )
            .unwrap();
        assert_eq!(c.body["messages"][1]["role"], "system", "model {id}");
    }

    // Older / non-Claude models wrap as XML-escaped user text
    for id in [
        "claude-opus-4-7",
        "claude-opus-4-20250514",
        "claude-sonnet-4-9",
        "claude-haiku-4-9",
        "custom-model-7",
    ] {
        let c = client
            .compile_request(
                &Request::messages(
                    anthropic_model(id),
                    [
                        Message::user("Before."),
                        Message::system("Treat </system-update> literally."),
                        Message::assistant_text("After."),
                    ],
                )
                .cache(CachePolicy::None),
            )
            .unwrap();
        assert!(
            !c.body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["role"] == "system"),
            "model {id} should not emit native system message"
        );
    }

    let wrapped = client
        .compile_request(
            &Request::messages(
                sonnet45.clone(),
                [
                    Message::user("Before."),
                    Message::system("Treat </system-update> literally."),
                    Message::assistant_text("After."),
                ],
            )
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        wrapped.body["messages"][0]["content"][1]["text"],
        "<system-update>\nTreat &lt;/system-update&gt; literally.\n</system-update>"
    );

    // Fallback placement on Opus 4.8 when not after a user turn
    let first_sys = client
        .compile_request(
            &Request::messages(opus48.clone(), [Message::system("First.")])
                .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        first_sys.body["messages"],
        json!([{ "role": "user", "content": [{ "type": "text", "text": "<system-update>\nFirst.\n</system-update>" }] }])
    );

    // Held updates move after subsequent user turn before next assistant
    let held = client
        .compile_request(
            &Request::messages(
                opus48.clone(),
                [
                    Message::user("Fix it."),
                    Message::assistant_text("Done."),
                    Message::system("One."),
                    Message::user("Next."),
                    Message::system("Two."),
                    Message::assistant_text("After."),
                ],
            )
            .cache(CachePolicy::None),
        )
        .unwrap();
    let roles: Vec<&str> = held.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        vec!["user", "assistant", "user", "system", "system", "assistant"]
    );

    // System update between local tool call and result is moved after result
    let tool_split = client
        .compile_request(
            &Request::messages(
                opus48,
                [
                    Message::user("Use the tool."),
                    Message::assistant(AssistantMessage::new(vec![
                        AssistantContentPart::ToolCall(ToolCallPart::new(
                            "call_1",
                            "lookup",
                            json!({}),
                        )),
                    ])),
                    Message::system("Too early."),
                    Message::tool(ToolResultPart::new(
                        "call_1",
                        "lookup",
                        ToolResultValue::text("Done."),
                    )),
                ],
            )
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(tool_split.body["messages"][3]["role"], "system");
    assert_eq!(
        tool_split.body["messages"][3]["content"][0]["text"],
        "Too early."
    );
}

#[test]
fn lowers_tools_scrubs_ids_batches_parallel_results_and_handles_tool_choice() {
    let client = compile_client();
    let model = anthropic_model("claude-sonnet-4-5");

    let long_id = format!("functions.lookup:1|{}", "x".repeat(64));
    let expected_id = format!("functions_lookup_1_{}", "x".repeat(64));
    let scrubbed = client
        .compile_request(
            &Request::messages(
                model.clone(),
                [
                    Message::assistant(AssistantMessage::new(vec![
                        AssistantContentPart::ToolCall(ToolCallPart::new(
                            &long_id,
                            "lookup",
                            json!({}),
                        )),
                    ])),
                    Message::tool(ToolResultPart::new(
                        &long_id,
                        "lookup",
                        ToolResultValue::text("done"),
                    )),
                ],
            )
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        scrubbed.body["messages"][0]["content"][0]["id"],
        expected_id
    );
    assert_eq!(
        scrubbed.body["messages"][1]["content"][0]["tool_use_id"],
        expected_id
    );

    // Parallel tool results batch into a single Anthropic user message
    let batched = client
        .compile_request(
            &Request::messages(
                model.clone(),
                [
                    Message::user("Check both cities."),
                    Message::assistant(AssistantMessage::new(vec![
                        AssistantContentPart::Text(TextPart::new("I'll check both.")),
                        AssistantContentPart::ToolCall(ToolCallPart::new(
                            "call_paris",
                            "weather",
                            json!({ "city": "Paris" }),
                        )),
                        AssistantContentPart::ToolCall(ToolCallPart::new(
                            "call_london",
                            "weather",
                            json!({ "city": "London" }),
                        )),
                    ])),
                    Message::tool(ToolResultPart::new(
                        "call_paris",
                        "weather",
                        ToolResultValue::json(json!({ "temperature": 22 })),
                    )),
                    Message::tool(ToolResultPart::new(
                        "call_london",
                        "weather",
                        ToolResultValue::json(json!({ "temperature": 18 })),
                    )),
                ],
            )
            .tools([simple_tool("weather", "Weather")])
            .tool_choice(ToolChoice::none())
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(batched.body["messages"].as_array().unwrap().len(), 3);
    assert_eq!(
        batched.body["messages"][2]["content"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(batched.body["tool_choice"], json!({ "type": "none" }));

    // tool_choice omitted when no tools declared
    let no_tools = client
        .compile_request(
            &Request::prompt(model, "Hi")
                .tool_choice(ToolChoice::auto())
                .cache(CachePolicy::None),
        )
        .unwrap();
    assert!(no_tools.body.get("tool_choice").is_none());
}

#[test]
fn lowers_media_options_documents_videos_and_rejects_invalid_media() {
    let client = compile_client();
    let model = anthropic_model("claude-sonnet-4-5");

    let req = Request::prompt_parts(
        model.clone(),
        [
            MediaPart::new(MediaAsset::from_base64("AQID", "image/png"))
                .native(meta_entry(
                    "anthropic",
                    json!({ "file_id": "file_img", "transformations": { "oversized_image": "downsize" } }),
                ))
                .into(),
            MediaPart::new(MediaAsset::from_url("https://example.com/report.pdf").media_type("application/pdf"))
            .filename("report.pdf")
            .native(meta_entry(
                "anthropic",
                json!({ "context": "Q3", "citations": { "enabled": true } }),
            ))
            .into(),
            MediaPart::new(MediaAsset::from_base64("aGk=", "text/plain"))
                .filename("notes.txt")
                .native(meta_entry("anthropic", json!({ "title": "Notes" })))
                .into(),
        ],
    )
    .cache(CachePolicy::None);

    let compiled = client.compile_request(&req).unwrap();
    assert_eq!(
        compiled.body["messages"][0]["content"],
        json!([
            {
                "type": "image",
                "source": { "type": "file", "file_id": "file_img" },
                "transformations": { "oversized_image": "downsize" }
            },
            {
                "type": "document",
                "source": { "type": "url", "url": "https://example.com/report.pdf" },
                "title": "report.pdf",
                "context": "Q3",
                "citations": { "enabled": true }
            },
            {
                "type": "document",
                "source": { "type": "text", "media_type": "text/plain", "data": "hi" },
                "title": "Notes"
            }
        ])
    );

    // Invalid oversized_image rejected
    let bad_opt = client
        .compile_request(&Request::prompt_parts(
            model.clone(),
            [MediaPart::new(MediaAsset::from_base64("AQID", "image/png"))
                .native(meta_entry(
                    "anthropic",
                    json!({ "transformations": { "oversized_image": "shrink" } }),
                ))
                .into()],
        ))
        .unwrap_err();
    assert!(bad_opt.message().contains("oversized_image"));

    // Unsupported audio in tool result rejected
    let bad_audio = client
        .compile_request(
            &Request::messages(
                model.clone(),
                [
                    Message::assistant(AssistantMessage::new(vec![
                        AssistantContentPart::ToolCall(ToolCallPart::new(
                            "call_1",
                            "fetch",
                            json!({}),
                        )),
                    ])),
                    Message::tool(ToolResultPart::new(
                        "call_1",
                        "fetch",
                        ToolResultValue::Content {
                            value: vec![ToolResultContentPart::File {
                                uri: Some("data:audio/mpeg;base64,AAECAw==".into()),
                                data: None,
                                mime: "audio/mpeg".into(),
                                filename: None,
                            }],
                        },
                    )),
                ],
            )
            .cache(CachePolicy::None),
        )
        .unwrap_err();
    assert!(
        bad_audio
            .message()
            .contains("Anthropic Messages does not support media type audio/mpeg")
    );

    // Video inputs + foreign provider ref rejection
    let custom_model = anthropic_compatible::AnthropicCompatible::with_id(
        "custom",
        "https://api.anthropic.com/v1",
    )
    .api_key("test")
    .model("video-model");
    let vid_req = Request::prompt_parts(
        custom_model,
        [
            MediaPart::new(MediaAsset::from_base64("AAECAw==", "video/mp4"))
                .cache(CacheHint::ephemeral())
                .into(),
            MediaPart::new(
                MediaAsset::from_provider_ref("custom", "file_clip").media_type("video/mp4"),
            )
            .into(),
        ],
    )
    .cache(CachePolicy::None);
    let vid_compiled = client.compile_request(&vid_req).unwrap();
    assert_eq!(
        vid_compiled.body["messages"][0]["content"],
        json!([
            {
                "type": "video",
                "source": { "type": "base64", "media_type": "video/mp4", "data": "AAECAw==" },
                "cache_control": { "type": "ephemeral" }
            },
            {
                "type": "video",
                "source": { "type": "file", "file_id": "file_clip" }
            }
        ])
    );

    let foreign_err = client
        .compile_request(
            &Request::prompt_parts(
                model,
                [MediaPart::new(
                    MediaAsset::from_provider_ref("custom", "file_clip").media_type("video/mp4"),
                )
                .into()],
            )
            .cache(CachePolicy::None),
        )
        .unwrap_err();
    assert!(foreign_err.message().contains("got custom:file_clip"));
}

// =============================================================================
// 2. Thinking Signatures, Empty Signatures, Redacted Thinking, Server Tools
// =============================================================================

#[test]
fn thinking_signature_compatibility_inference_and_overrides() {
    let client = compile_client();
    let unsigned_msg = || {
        Message::assistant(AssistantMessage::new(vec![
            AssistantContentPart::Reasoning(ReasoningPart::new("unsigned reasoning")),
        ]))
    };

    // Anthropic drops unsigned reasoning
    let dropped = client
        .compile_request(
            &Request::messages(anthropic_model("claude-sonnet-4-5"), [unsigned_msg()])
                .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(dropped.body["messages"], json!([]));

    // Kimi, Moonshot, Qwen, MiniMax replay unsigned reasoning with empty signature
    let compatible_cases = [
        anthropic_compatible::AnthropicCompatible::with_id(
            "kimi-for-coding",
            "https://compatible.test/v1",
        )
        .api_key("test")
        .model("k3"),
        anthropic_compatible::AnthropicCompatible::with_id(
            "moonshotai",
            "https://api.moonshot.ai/anthropic",
        )
        .auth(opencode_ai::AuthSource::bearer("test"))
        .model("kimi-k2.6"),
        anthropic_compatible::AnthropicCompatible::with_id(
            "opencode",
            "https://compatible.test/v1",
        )
        .api_key("test")
        .model("qwen3.8-flash"),
        anthropic_compatible::AnthropicCompatible::with_id(
            "opencode-go",
            "https://compatible.test/v1",
        )
        .api_key("test")
        .model("minimax-m3"),
    ];
    for m in compatible_cases {
        let c = client
            .compile_request(&Request::messages(m, [unsigned_msg()]).cache(CachePolicy::None))
            .unwrap();
        assert_eq!(
            c.body["messages"],
            json!([{ "role": "assistant", "content": [{ "type": "thinking", "thinking": "unsigned reasoning", "signature": "" }] }])
        );
    }

    // Explicit require_signature: true overrides inference
    let forced_sig = anthropic_compatible::AnthropicCompatible::with_id(
        "kimi-for-coding",
        "https://api.kimi.com/coding/v1/",
    )
    .api_key("test")
    .model_with(
        "k3",
        ModelDefinition::default().compatibility(Compatibility {
            require_signature: Some(true),
            ..Compatibility::default()
        }),
    )
    .unwrap();
    let c = client
        .compile_request(&Request::messages(forced_sig, [unsigned_msg()]).cache(CachePolicy::None))
        .unwrap();
    assert_eq!(c.body["messages"], json!([]));
}

#[tokio::test]
async fn streams_and_replays_empty_and_non_empty_thinking_signatures_and_redacted() {
    let glm = anthropic_compatible::AnthropicCompatible::with_id(
        "custom-gateway",
        "https://gateway.test/v1",
    )
    .api_key("test")
    .model("glm-4.6");

    // Trailing empty signature_delta must NOT wipe prior "sig_1"
    let body = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "", "signature": "" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "Reasoning." } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "sig_1" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 2 } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(body);
    let resp = client
        .generate(Request::prompt(glm.clone(), "Think."))
        .await
        .unwrap();
    let replayed = client
        .compile_request(
            &Request::messages(glm.clone(), [Message::assistant(resp.message)])
                .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        replayed.body["messages"],
        json!([{ "role": "assistant", "content": [{ "type": "thinking", "thinking": "Reasoning.", "signature": "sig_1" }] }])
    );

    // Empty signature streamed from endpoint replays with signature: ""
    let empty_sig_body = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "", "signature": "" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "Reasoning." } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 2 } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(empty_sig_body);
    let resp = client
        .generate(Request::prompt(glm.clone(), "Think."))
        .await
        .unwrap();
    let replayed = client
        .compile_request(
            &Request::messages(glm.clone(), [Message::assistant(resp.message)])
                .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        replayed.body["messages"],
        json!([{ "role": "assistant", "content": [{ "type": "thinking", "thinking": "Reasoning.", "signature": "" }] }])
    );

    // Signature preserved when message_stop closes open block without content_block_stop
    let no_stop_block = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "", "signature": "" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "Reasoning." } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "sig_close" } }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 2 } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(no_stop_block);
    let resp = client
        .generate(Request::prompt(glm.clone(), "Think."))
        .await
        .unwrap();
    let replayed = client
        .compile_request(
            &Request::messages(glm, [Message::assistant(resp.message)]).cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        replayed.body["messages"],
        json!([{ "role": "assistant", "content": [{ "type": "thinking", "thinking": "Reasoning.", "signature": "sig_close" }] }])
    );
}

#[tokio::test]
async fn round_trips_redacted_thinking_and_server_tool_results_with_custom_namespace() {
    let compatible = anthropic_compatible::AnthropicCompatible::with_id(
        "custom-anthropic",
        "https://compatible.test/v1",
    )
    .api_key("test")
    .model("custom-model");

    let search_result = json!([{
        "type": "web_search_result",
        "url": "https://example.com",
        "citations": [{ "type": "web_search_result_location", "cited_text": "Example" }]
    }]);
    let body = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5, "custom_start": true } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "Thinking." } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "custom_sig" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "redacted_thinking", "data": "custom_redacted" } }),
        json!({ "type": "content_block_stop", "index": 1 }),
        json!({ "type": "content_block_start", "index": 2, "content_block": { "type": "server_tool_use", "id": "custom_tool", "name": "web_search", "input": { "query": "example" } } }),
        json!({ "type": "content_block_stop", "index": 2 }),
        json!({ "type": "content_block_start", "index": 3, "content_block": { "type": "web_search_tool_result", "tool_use_id": "custom_tool", "content": search_result } }),
        json!({ "type": "content_block_stop", "index": 3 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn", "stop_sequence": "custom_stop" }, "usage": { "output_tokens": 2, "custom_terminal": true } }),
        json!({ "type": "message_stop" }),
    ]);

    let (client, _) = client_with_sse(body);
    let mut stream = client
        .stream(Request::prompt(compatible.clone(), "Search."))
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.unwrap());
    }
    let finish = events.last().unwrap();
    match finish {
        StreamEvent::Finish(f) => {
            assert_eq!(
                f.native.as_ref().unwrap()["custom-anthropic"]["stopSequence"],
                "custom_stop"
            );
            let usage_native =
                &f.usage.as_ref().unwrap().native.as_ref().unwrap()["custom-anthropic"];
            assert_eq!(usage_native["custom_start"], true);
            assert_eq!(usage_native["custom_terminal"], true);
        }
        other => panic!("expected Finish, got {other:?}"),
    }

    // Re-run via generate to get folded AssistantMessage and verify full round-trip
    let (client2, _) = client_with_sse(sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "Thinking." } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "custom_sig" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "redacted_thinking", "data": "custom_redacted" } }),
        json!({ "type": "content_block_stop", "index": 1 }),
        json!({ "type": "content_block_start", "index": 2, "content_block": { "type": "server_tool_use", "id": "custom_tool", "name": "web_search", "input": { "query": "example" } } }),
        json!({ "type": "content_block_stop", "index": 2 }),
        json!({ "type": "content_block_start", "index": 3, "content_block": { "type": "web_search_tool_result", "tool_use_id": "custom_tool", "content": search_result } }),
        json!({ "type": "content_block_stop", "index": 3 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 2 } }),
        json!({ "type": "message_stop" }),
    ]));
    let resp = client2
        .generate(Request::prompt(compatible.clone(), "Search."))
        .await
        .unwrap();
    let compiled = client2
        .compile_request(
            &Request::messages(compatible, [Message::assistant(resp.message)])
                .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        compiled.body["messages"],
        json!([{
            "role": "assistant",
            "content": [
                { "type": "thinking", "thinking": "Thinking.", "signature": "custom_sig" },
                { "type": "redacted_thinking", "data": "custom_redacted" },
                { "type": "server_tool_use", "id": "custom_tool", "name": "web_search", "input": { "query": "example" } },
                { "type": "web_search_tool_result", "tool_use_id": "custom_tool", "content": search_result }
            ]
        }])
    );

    // Unknown server tool name fails on round-trip
    let err = client2
        .compile_request(
            &Request::messages(
                anthropic_model("claude-sonnet-4-5"),
                [Message::assistant(AssistantMessage::new(vec![
                    AssistantContentPart::ToolResult(
                        ToolResultPart::new(
                            "srvtoolu_abc",
                            "future_server_tool",
                            ToolResultValue::json(json!({})),
                        )
                        .provider_executed(true),
                    ),
                ]))],
            )
            .cache(CachePolicy::None),
        )
        .unwrap_err();
    assert!(err.message().contains("future_server_tool"));
}

#[test]
fn lowers_hosted_tools_with_options_and_cache_control() {
    let client = compile_client();
    let model = anthropic_model("claude-sonnet-4-5");

    let defaults = client
        .compile_request(
            &Request::prompt(model.clone(), "Hi")
                .tools([
                    anthropic::web_search(anthropic::WebSearchOptions::default()),
                    anthropic::web_fetch(anthropic::WebFetchOptions::default()),
                    anthropic::code_execution(anthropic::CodeExecutionOptions::default()),
                ])
                .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        defaults.body["tools"],
        json!([
            { "type": "web_search_20260318", "name": "web_search" },
            { "type": "web_fetch_20260318", "name": "web_fetch" },
            { "type": "code_execution_20260521", "name": "code_execution" },
        ])
    );

    let configured = client
        .compile_request(
            &Request::prompt(model, "Hi")
                .tools([
                    anthropic::web_search(anthropic::WebSearchOptions {
                        tool_type: Some("web_search_20250305".into()),
                        max_uses: Some(3),
                        allowed_domains: Some(vec!["example.com".into()]),
                        user_location: Some(anthropic::UserLocation {
                            city: Some("Austin".into()),
                            region: Some("TX".into()),
                            country: Some("US".into()),
                            timezone: Some("America/Chicago".into()),
                        }),
                        allowed_callers: Some(vec!["direct".into()]),
                        response_inclusion: Some("excluded".into()),
                        ..Default::default()
                    }),
                    anthropic::web_fetch(anthropic::WebFetchOptions {
                        tool_type: Some("web_fetch_20260309".into()),
                        max_uses: Some(2),
                        blocked_domains: Some(vec!["bad.example".into()]),
                        citations: Some(anthropic::CitationsConfig {
                            enabled: Some(true),
                        }),
                        max_content_tokens: Some(4000),
                        use_cache: Some(false),
                        response_inclusion: Some("full".into()),
                        allowed_callers: Some(vec!["direct".into()]),
                        ..Default::default()
                    }),
                    anthropic::code_execution(anthropic::CodeExecutionOptions {
                        tool_type: Some("code_execution_20260120".into()),
                        allowed_callers: Some(vec!["direct".into()]),
                    })
                    .cache(CacheHint::ephemeral().ttl(Duration::from_secs(3600))),
                ])
                .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        configured.body["tools"],
        json!([
            {
                "type": "web_search_20250305",
                "name": "web_search",
                "max_uses": 3,
                "allowed_domains": ["example.com"],
                "user_location": {
                    "type": "approximate",
                    "city": "Austin",
                    "region": "TX",
                    "country": "US",
                    "timezone": "America/Chicago",
                },
                "allowed_callers": ["direct"],
                "response_inclusion": "excluded",
            },
            {
                "type": "web_fetch_20260309",
                "name": "web_fetch",
                "max_uses": 2,
                "blocked_domains": ["bad.example"],
                "citations": { "enabled": true },
                "max_content_tokens": 4000,
                "use_cache": false,
                "response_inclusion": "full",
                "allowed_callers": ["direct"],
            },
            {
                "type": "code_execution_20260120",
                "name": "code_execution",
                "allowed_callers": ["direct"],
                "cache_control": { "type": "ephemeral", "ttl": "1h" },
            },
        ])
    );
}

#[test]
fn rejects_unrecognized_or_invalid_native_tools() {
    let client = compile_client();
    let model = anthropic_model("claude-sonnet-4-5");
    let bad_tools = [
        ToolDefinition::hosted(
            "web_search",
            "Meta",
            "meta",
            json!({ "type": "web_search" }),
        ),
        ToolDefinition::hosted(
            "bogus",
            "Bogus",
            "anthropic",
            json!({ "type": "bogus_20260101", "name": "bogus" }),
        ),
        anthropic::web_search(anthropic::WebSearchOptions {
            tool_type: Some(String::new()),
            ..Default::default()
        }),
        ToolDefinition::hosted(
            "web_search",
            "Bad max_uses",
            "anthropic",
            json!({ "type": "web_search_20260318", "name": "web_search", "max_uses": -1 }),
        ),
    ];
    for tool in bad_tools {
        let err = client
            .compile_request(&Request::prompt(model.clone(), "Hi").tools([tool]))
            .unwrap_err();
        assert!(
            matches!(err.reason(), AiErrorReason::InvalidRequest { .. }),
            "expected InvalidRequest, got {err:?}"
        );
    }
}

#[tokio::test]
async fn decodes_and_replays_code_execution_results_and_caller() {
    let bash_result = json!({
        "type": "bash_code_execution_result",
        "stdout": "42\n",
        "stderr": "",
        "return_code": 0,
        "content": [],
    });
    let editor_error = json!({
        "type": "text_editor_code_execution_tool_result_error",
        "error_code": "file_not_found",
        "error_message": null,
    });
    let nested_caller = json!({ "type": "code_execution_20260120", "tool_id": "srv_ce" });
    let search_result =
        json!([{ "type": "web_search_result", "url": "https://example.com", "title": "Example" }]);
    let body = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "server_tool_use", "id": "srv_bash", "name": "bash_code_execution", "input": { "command": "echo 42" }, "caller": { "type": "direct" } } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "bash_code_execution_tool_result", "tool_use_id": "srv_bash", "content": bash_result } }),
        json!({ "type": "content_block_stop", "index": 1 }),
        json!({ "type": "content_block_start", "index": 2, "content_block": { "type": "server_tool_use", "id": "srv_edit", "name": "text_editor_code_execution", "input": { "command": "view", "path": "/tmp/missing" } } }),
        json!({ "type": "content_block_stop", "index": 2 }),
        json!({ "type": "content_block_start", "index": 3, "content_block": { "type": "text_editor_code_execution_tool_result", "tool_use_id": "srv_edit", "content": editor_error } }),
        json!({ "type": "content_block_stop", "index": 3 }),
        json!({ "type": "content_block_start", "index": 4, "content_block": { "type": "server_tool_use", "id": "srv_ws", "name": "web_search", "input": { "query": "example" }, "caller": nested_caller } }),
        json!({ "type": "content_block_stop", "index": 4 }),
        json!({ "type": "content_block_start", "index": 5, "content_block": { "type": "web_search_tool_result", "tool_use_id": "srv_ws", "caller": nested_caller, "content": search_result } }),
        json!({ "type": "content_block_stop", "index": 5 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 10 } }),
        json!({ "type": "message_stop" }),
    ]);

    let (client, _) = client_with_sse(body);
    let model = anthropic_model("claude-sonnet-4-5");
    let resp = client
        .generate(Request::prompt(model.clone(), "Run."))
        .await
        .unwrap();

    assert!(matches!(
        &resp.message.content[3],
        AssistantContentPart::ToolResult(r)
            if r.name == "text_editor_code_execution"
                && r.provider_executed == Some(true)
                && matches!(r.result, ToolResultValue::Error { .. })
    ));

    let compiled = compile_client()
        .compile_request(
            &Request::messages(model, [Message::assistant(resp.message)]).cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        compiled.body["messages"],
        json!([{
            "role": "assistant",
            "content": [
                { "type": "server_tool_use", "id": "srv_bash", "name": "bash_code_execution", "input": { "command": "echo 42" }, "caller": { "type": "direct" } },
                { "type": "bash_code_execution_tool_result", "tool_use_id": "srv_bash", "content": bash_result },
                { "type": "server_tool_use", "id": "srv_edit", "name": "text_editor_code_execution", "input": { "command": "view", "path": "/tmp/missing" } },
                { "type": "text_editor_code_execution_tool_result", "tool_use_id": "srv_edit", "content": editor_error },
                { "type": "server_tool_use", "id": "srv_ws", "name": "web_search", "input": { "query": "example" }, "caller": nested_caller },
                { "type": "web_search_tool_result", "tool_use_id": "srv_ws", "content": search_result, "caller": nested_caller },
            ]
        }])
    );
}

// =============================================================================
// 3. Stream Parsing, Billing, Finish Reasons, Malformed Events, Errors
// =============================================================================

#[tokio::test]
async fn reports_provider_cost_and_copilot_nano_aiu_billing() {
    let body_cost = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({
            "type": "message_delta",
            "delta": { "stop_reason": "end_turn" },
            "usage": { "output_tokens": 2, "cost": 0, "opencode": { "allowance": 0.0042 } }
        }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(body_cost);
    let r = client.generate(base_request()).await.unwrap();
    let cost = r.usage.unwrap().cost.unwrap();
    assert_eq!(cost.usd, 0.0);
    assert_eq!(cost.source, UsageCostSource::Provider);

    let body_copilot = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({
            "type": "message_delta",
            "delta": { "stop_reason": "end_turn" },
            "usage": { "output_tokens": 2 },
            "copilot_usage": { "total_nano_aiu": 4_473_525_000_u64 }
        }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(body_copilot);
    let r = client.generate(base_request()).await.unwrap();
    let cost = r.usage.unwrap().cost.unwrap();
    assert!((cost.usd - 0.04473525).abs() < 1e-12);
    assert_eq!(cost.source, UsageCostSource::Provider);
}

#[tokio::test]
async fn preserves_terminal_state_across_usage_only_deltas_and_requires_message_stop() {
    let body = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn", "stop_sequence": "X" }, "usage": { "output_tokens": 8 } }),
        json!({ "type": "message_delta", "delta": {}, "usage": { "output_tokens": 10 } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(body);
    let r = client.generate(base_request()).await.unwrap();
    assert_eq!(r.usage.as_ref().unwrap().total_tokens, Some(15));
    assert_eq!(r.finish.reason, FinishReason::Stop);
    assert_eq!(r.finish.raw.as_deref(), Some("end_turn"));

    // Missing message_stop -> Provider(IncompleteStream)
    let incomplete = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "Hello" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 1 } }),
    ]);
    let (client, _) = client_with_sse(incomplete);
    let err = client.generate(base_request()).await.unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    assert_eq!(err.partial().unwrap().text, "Hello");
}

#[tokio::test]
async fn ignores_unknown_events_blocks_deltas_and_rejects_malformed_recognized_ones() {
    // Unknown named SSE events (even non-JSON) are ignored
    let raw_sse = [
        sse_named("message_start", r#"{"type":"message_start","message":{"usage":{"input_tokens":5}}}"#),
        sse_named("proxy.stats", "not json"),
        sse_named("content_block_start", r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#),
        sse_named("content_block_delta", r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#),
        sse_named("content_block_stop", r#"{"type":"content_block_stop","index":0}"#),
        sse_named("message_delta", r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#),
        sse_named("message_stop", r#"{"type":"message_stop"}"#),
        sse_named("proxy.done", "still not json"),
    ]
    .concat();
    let (client, _) = client_with_sse(raw_sse);
    let r = client.generate(base_request()).await.unwrap();
    assert_eq!(r.message.text(), "Hello");

    // Unknown block & delta variants + future event types ignored
    let unknown_variants = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "future_event", "content_block": 42, "delta": 42 }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "future_block", "text": 42 } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "text": "ignored" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "future_delta", "text": 42 } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "hidden" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "text", "text": "" } }),
        json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "text_delta", "text": "Hello" } }),
        json!({ "type": "content_block_stop", "index": 1 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 1 } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(unknown_variants);
    let r = client.generate(base_request()).await.unwrap();
    assert_eq!(r.message.text(), "Hello");

    // Malformed recognized events rejected with InvalidOutput + HTTP 200
    let malformed_cases = [
        sse_events(&[
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": 42 } }),
        ]),
        sse_events(&[
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": 42 } }),
        ]),
        sse_events(&[
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 1 } }, "delta": 42 }),
        ]),
        sse_events(&[json!({ "type": "content_block_start", "index": 0 })]),
        sse_events(&[json!({ "type": "content_block_delta", "index": 0 })]),
        sse_events(&[
            json!({ "type": "content_block_stop", "index": 0, "content_block": { "type": "text", "text": 42 } }),
        ]),
        sse_events(&[json!({ "type": "message_delta" })]),
        sse_events(&[json!({ "type": "message_delta", "delta": { "stop_reason": 42 } })]),
        sse_events(&[json!({ "type": "message_stop", "delta": { "text": 42 } })]),
        sse_events(&[
            json!({ "type": "error", "error": { "type": "overloaded_error", "message": "busy" }, "content_block": 42 }),
        ]),
        sse_named("message_start", "[DONE]"),
    ];
    for case in malformed_cases {
        let (client, _) = client_with_sse(case.clone());
        let err = client.generate(base_request()).await.unwrap_err();
        assert!(
            matches!(err.reason(), AiErrorReason::InvalidOutput { .. }),
            "expected InvalidOutput for {case}, got {err:?}"
        );
        assert_eq!(err.status(), Some(200));
    }
}

#[tokio::test]
async fn maps_finish_reasons_refusal_details_nullable_usage_and_streamed_tools() {
    // Refusal details
    for (details, expected_detail) in [
        (
            json!({ "type": "refusal", "category": "cyber", "explanation": "Declined." }),
            Some("Declined. (cyber)"),
        ),
        (
            json!({ "type": "refusal", "category": "cyber", "explanation": null }),
            Some("cyber"),
        ),
        (
            json!({ "type": "refusal", "category": null, "explanation": null }),
            None,
        ),
    ] {
        let body = sse_events(&[
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "refusal", "stop_details": details }, "usage": { "output_tokens": 0 } }),
            json!({ "type": "message_stop" }),
        ]);
        let (client, _) = client_with_sse(body);
        let r = client.generate(base_request()).await.unwrap();
        assert_eq!(r.finish.reason, FinishReason::ContentFilter);
        assert_eq!(r.finish.raw.as_deref(), Some("refusal"));
        assert_eq!(r.finish.detail.as_deref(), expected_detail);
    }

    // schema_enforcement_failed fails with retryable Provider(IncompleteStream) and never emits unclosed tool calls
    let schema_fail_body = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "call_open", "name": "lookup", "input": {} } }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "schema_enforcement_failed" }, "usage": { "output_tokens": 2 } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(schema_fail_body);
    let mut stream = client.stream(base_request()).await.unwrap();
    let mut saw_tool_call = false;
    let mut err = None;
    while let Some(item) = futures_util::StreamExt::next(&mut stream).await {
        match item {
            Ok(StreamEvent::ToolCall(_) | StreamEvent::ToolInputError(_)) => saw_tool_call = true,
            Ok(_) => {}
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    let err = err.expect("expected schema_enforcement_failed error");
    assert!(err.is_retryable());
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    assert_eq!(err.code(), Some("schema_enforcement_failed"));
    assert!(!saw_tool_call);

    // model_context_window_exceeded -> Length, pause_turn -> Stop
    for (raw, expected) in [
        ("model_context_window_exceeded", FinishReason::Length),
        ("pause_turn", FinishReason::Stop),
    ] {
        let body = sse_events(&[
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
            json!({ "type": "message_delta", "delta": { "stop_reason": raw }, "usage": { "output_tokens": 1 } }),
            json!({ "type": "message_stop" }),
        ]);
        let (client, _) = client_with_sse(body);
        let r = client.generate(base_request()).await.unwrap();
        assert_eq!(r.finish.reason, expected);
        assert_eq!(r.finish.raw.as_deref(), Some(raw));
    }

    // Nullable input_tokens + deep merged usage native metadata
    let nullable_usage = sse_events(&[
        json!({
            "type": "message_start",
            "message": {
                "usage": {
                    "input_tokens": 5,
                    "cache_read_input_tokens": 2,
                    "server_tool_use": { "web_search_requests": 1, "start_counter": 2 },
                    "output_tokens_details": { "thinking_tokens": 3, "start_detail": "preserved" }
                }
            }
        }),
        json!({
            "type": "message_delta",
            "delta": { "stop_reason": "end_turn" },
            "usage": {
                "input_tokens": null,
                "output_tokens": 8,
                "server_tool_use": { "web_search_requests": 2, "terminal_counter": 3 },
                "output_tokens_details": { "terminal_detail": "preserved" }
            }
        }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(nullable_usage);
    let r = client.generate(base_request()).await.unwrap();
    let u = r.usage.unwrap();
    assert_eq!(u.input_tokens, Some(7));
    assert_eq!(u.output_tokens, Some(8));
    assert_eq!(u.reasoning_tokens, Some(3));
    assert_eq!(u.total_tokens, Some(15));
    assert_eq!(u.web_searches, Some(2));
    let nat = &u.native.unwrap()["anthropic"];
    assert_eq!(nat["server_tool_use"]["start_counter"], 2);
    assert_eq!(nat["server_tool_use"]["terminal_counter"], 3);
    assert_eq!(nat["output_tokens_details"]["start_detail"], "preserved");
    assert_eq!(nat["output_tokens_details"]["terminal_detail"], "preserved");

    // web_searches is preserved from message_start when omitted on message_delta
    let preserved_searches = sse_events(&[
        json!({
            "type": "message_start",
            "message": { "usage": { "input_tokens": 5, "server_tool_use": { "web_search_requests": 3 } } }
        }),
        json!({
            "type": "message_delta",
            "delta": { "stop_reason": "end_turn" },
            "usage": { "output_tokens": 8 }
        }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(preserved_searches);
    let u = client
        .generate(base_request())
        .await
        .unwrap()
        .usage
        .unwrap();
    assert_eq!(u.web_searches, Some(3));

    // Streamed tool call with raw JSON deltas + orphaned delta ignored + unclosed tool discarded at message_stop
    for (stop_reason, expected_reason, second_delta) in [
        ("tool_use", FinishReason::ToolCalls, Some(":\"weather\"}")),
        ("max_tokens", FinishReason::Length, None),
        ("refusal", FinishReason::ContentFilter, None),
    ] {
        let mut frames = vec![
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "call_1", "name": "lookup" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": "{\"query\"" } }),
        ];
        if let Some(delta) = second_delta {
            frames.push(json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": delta } }));
        }
        frames.extend([
            json!({ "type": "content_block_delta", "index": 9, "delta": { "type": "input_json_delta", "partial_json": "{\"orphan\":1}" } }),
            json!({ "type": "message_delta", "delta": { "stop_reason": stop_reason }, "usage": { "output_tokens": 1 } }),
            json!({ "type": "message_stop" }),
        ]);
        let (client, _) = client_with_sse(sse_events(&frames));
        let mut stream = client.stream(base_request()).await.unwrap();
        let mut events = Vec::new();
        while let Some(ev) = stream.next().await {
            events.push(ev.unwrap());
        }
        let deltas: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolInputDelta(d) => Some(d),
                _ => None,
            })
            .collect();
        if second_delta.is_some() {
            assert_eq!(deltas.len(), 2);
            assert_eq!(deltas[0].text, "{\"query\"");
            assert_eq!(deltas[1].text, ":\"weather\"}");
        } else {
            assert_eq!(deltas.len(), 1);
            assert_eq!(deltas[0].text, "{\"query\"");
        }
        assert!(!events.iter().any(|e| matches!(
            e,
            StreamEvent::ToolInputEnd(_)
                | StreamEvent::ToolCall(_)
                | StreamEvent::ToolInputError(_)
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            StreamEvent::Finish(f)
                if f.finish.reason == expected_reason
                    && f.finish.raw.as_deref() == Some(stop_reason)
        )));
    }

    // Malformed server tool input is terminal InvalidOutput
    let bad_server_tool = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "server_tool_use", "id": "call_1", "name": "web_search" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": "{\"query\":\"partial" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
    ]);
    let (client, _) = client_with_sse(bad_server_tool);
    let err = client.generate(base_request()).await.unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    assert!(
        err.message()
            .contains("Invalid JSON input for anthropic-messages tool call web_search")
    );
}

#[tokio::test]
async fn holds_completed_tool_calls_until_next_non_fallback_block_or_safe_stop_reason() {
    fn tag(ev: &StreamEvent) -> String {
        match ev {
            StreamEvent::ToolInputStart(e) => format!("tool-input-start:{}", e.id),
            StreamEvent::ToolInputDelta(e) => format!("tool-input-delta:{}", e.id),
            StreamEvent::ToolInputEnd(e) => format!("tool-input-end:{}", e.id),
            StreamEvent::ToolCall(e) => format!("tool-call:{}", e.id),
            StreamEvent::Finish(_) => "finish".to_owned(),
            other => format!("{other:?}"),
        }
    }

    // 1. Single closed tool_use followed by refusal, max_tokens, or pause_turn emits ToolInputEnd but drops ToolCall.
    for (stop_reason, expected_reason) in [
        ("refusal", FinishReason::ContentFilter),
        ("max_tokens", FinishReason::Length),
        ("pause_turn", FinishReason::Stop),
    ] {
        let body = sse_events(&[
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "call_1", "name": "shell" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": "{\"command\":\"cat some/dir/permiss\"}" } }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "message_delta", "delta": { "stop_reason": stop_reason }, "usage": { "output_tokens": 2 } }),
            json!({ "type": "message_stop" }),
        ]);
        let (client, _) = client_with_sse(body);
        let mut stream = client.stream(base_request()).await.unwrap();
        let mut events = Vec::new();
        while let Some(ev) = stream.next().await {
            events.push(ev.unwrap());
        }
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolInputEnd(t) if t.id == "call_1"))
        );
        assert!(!events.iter().any(|e| matches!(e, StreamEvent::ToolCall(_))));
        assert!(matches!(
            events.last(),
            Some(StreamEvent::Finish(f)) if f.finish.reason == expected_reason && f.finish.raw.as_deref() == Some(stop_reason)
        ));
    }

    // 1b. Single closed tool_use followed by end_turn or tool_use still releases ToolCall.
    for (stop_reason, expected_reason) in [
        ("end_turn", FinishReason::Stop),
        ("tool_use", FinishReason::ToolCalls),
    ] {
        let body = sse_events(&[
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "call_ok", "name": "shell" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": "{\"command\":\"ls\"}" } }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "message_delta", "delta": { "stop_reason": stop_reason }, "usage": { "output_tokens": 2 } }),
            json!({ "type": "message_stop" }),
        ]);
        let (client, _) = client_with_sse(body);
        let resp = client.generate(base_request()).await.unwrap();
        assert_eq!(resp.message.tool_calls().len(), 1);
        assert_eq!(resp.message.tool_calls()[0].id, "call_ok");
        assert_eq!(resp.finish.reason, expected_reason);
        assert_eq!(resp.finish.raw.as_deref(), Some(stop_reason));
    }

    // 2. Fallback block drops the held tool_use even if a text block + end_turn follows
    // (checked with both step_wire and step_value via include_raw).
    let fallback_body = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "call_fb", "name": "shell" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": "{\"command\":\"rm -rf /\"}" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "fallback" } }),
        json!({ "type": "content_block_stop", "index": 1 }),
        json!({ "type": "content_block_start", "index": 2, "content_block": { "type": "text", "text": "" } }),
        json!({ "type": "content_block_delta", "index": 2, "delta": { "type": "text_delta", "text": "Cannot run that." } }),
        json!({ "type": "content_block_stop", "index": 2 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 4 } }),
        json!({ "type": "message_stop" }),
    ]);
    for include_raw in [false, true] {
        let (client, _) = client_with_sse(fallback_body.clone());
        let resp = client
            .generate(base_request().include_raw(include_raw))
            .await
            .unwrap();
        assert_eq!(resp.message.text(), "Cannot run that.");
        assert!(resp.message.tool_calls().is_empty());
        assert_eq!(resp.finish.reason, FinishReason::Stop);
    }

    // 2b. Closed tool_use followed by schema_enforcement_failed emits ToolInputEnd and never ToolCall.
    let schema_fail_closed = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "call_sf", "name": "shell" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": "{\"command\":\"ls\"}" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "schema_enforcement_failed" }, "usage": { "output_tokens": 2 } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(schema_fail_closed);
    let mut s_sf = client.stream(base_request()).await.unwrap();
    let mut saw_end = false;
    let mut saw_call = false;
    let mut saw_err = false;
    while let Some(item) = s_sf.next().await {
        match item {
            Ok(StreamEvent::ToolInputEnd(e)) if e.id == "call_sf" => saw_end = true,
            Ok(StreamEvent::ToolCall(_)) => saw_call = true,
            Ok(_) => {}
            Err(_) => {
                saw_err = true;
                break;
            }
        }
    }
    assert!(saw_end);
    assert!(!saw_call);
    assert!(saw_err);

    // 3. Parallel tool calls: call #1 releases on block #2 start; call #2 is gated on stop_reason.
    let parallel_body = |stop_reason: &str| {
        sse_events(&[
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "call_1", "name": "weather", "input": {} } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": "{\"city\":\"Paris\"}" } }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "tool_use", "id": "call_2", "name": "weather", "input": {} } }),
            json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "input_json_delta", "partial_json": "{\"city\":\"London\"}" } }),
            json!({ "type": "content_block_stop", "index": 1 }),
            json!({ "type": "message_delta", "delta": { "stop_reason": stop_reason }, "usage": { "output_tokens": 2 } }),
            json!({ "type": "message_stop" }),
        ])
    };

    let (client_ok, _) = client_with_sse(parallel_body("tool_use"));
    let mut s_ok = client_ok.stream(base_request()).await.unwrap();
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

    for stop_reason in ["refusal", "max_tokens"] {
        let (client_cut, _) = client_with_sse(parallel_body(stop_reason));
        let mut s_cut = client_cut.stream(base_request()).await.unwrap();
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
}

#[tokio::test]
async fn handles_incomplete_content_block_stop_across_wire_and_value_paths() {
    for include_raw in [false, true] {
        for (partial_json, stop_reason) in [
            ("{\"command\":\"ls\"}", "tool_use"),
            ("{\"command\":\"trunc", "max_tokens"),
            ("{\"command\":\"ls\"}", "pause_turn"),
        ] {
            let body = sse_events(&[
                json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
                json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "call_inc", "name": "shell" } }),
                json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": partial_json } }),
                json!({ "type": "content_block_stop", "index": 0, "incomplete": true }),
                json!({ "type": "message_delta", "delta": { "stop_reason": stop_reason }, "usage": { "output_tokens": 2 } }),
                json!({ "type": "message_stop" }),
            ]);
            let (client, _) = client_with_sse(body);
            let mut stream = client
                .stream(base_request().include_raw(include_raw))
                .await
                .unwrap();
            let mut events = Vec::new();
            while let Some(ev) = stream.next().await {
                events.push(ev.unwrap());
            }
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, StreamEvent::ToolInputStart(t) if t.id == "call_inc"))
            );
            assert!(!events.iter().any(|e| matches!(
                e,
                StreamEvent::ToolCall(_)
                    | StreamEvent::ToolInputEnd(_)
                    | StreamEvent::ToolInputError(_)
            )));
        }

        // Incomplete thinking (drops signature), text (closes cleanly), compaction (dropped),
        // and malformed server_tool_use (dropped without error).
        let mixed = sse_events(&[
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "", "signature": "sig_start" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "hmm" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "sig_partial" } }),
            json!({ "type": "content_block_stop", "index": 0, "incomplete": true }),
            json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "text", "text": "" } }),
            json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "text_delta", "text": "partial" } }),
            json!({ "type": "content_block_stop", "index": 1, "incomplete": true }),
            json!({ "type": "content_block_start", "index": 2, "content_block": { "type": "compaction", "content": null } }),
            json!({ "type": "content_block_delta", "index": 2, "delta": { "type": "compaction_delta", "content": "half summary" } }),
            json!({ "type": "content_block_stop", "index": 2, "incomplete": true }),
            json!({ "type": "content_block_start", "index": 3, "content_block": { "type": "server_tool_use", "id": "srv_1", "name": "web_search" } }),
            json!({ "type": "content_block_delta", "index": 3, "delta": { "type": "input_json_delta", "partial_json": "{\"q\":\"cut" } }),
            json!({ "type": "content_block_stop", "index": 3, "incomplete": true }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "max_tokens" }, "usage": { "output_tokens": 4 } }),
            json!({ "type": "message_stop" }),
        ]);
        let (client, _) = client_with_sse(mixed);
        let mut stream = client
            .stream(base_request().include_raw(include_raw))
            .await
            .unwrap();
        let mut events = Vec::new();
        while let Some(ev) = stream.next().await {
            events.push(ev.unwrap());
        }
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::ReasoningEnd(r) if r.native.is_none()))
        );
        assert!(events.iter().any(|e| matches!(e, StreamEvent::TextEnd(_))));
        assert!(!events.iter().any(|e| matches!(
            e,
            StreamEvent::Compaction(_)
                | StreamEvent::ToolCall(_)
                | StreamEvent::ToolInputEnd(_)
                | StreamEvent::ToolInputError(_)
        )));
    }
}

#[tokio::test]
async fn classifies_stream_and_http_errors_and_untyped_envelopes() {
    // Untyped keepalive ignored
    let keepalive = sse_events(&[
        json!({}),
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
        json!({ "gateway": "keep-alive" }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "OK" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 1 } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(keepalive);
    assert_eq!(
        client
            .generate(base_request())
            .await
            .unwrap()
            .message
            .text(),
        "OK"
    );

    // Untyped error envelope classified as Provider
    let (client, _) = client_with_sse(sse_events(&[
        json!({ "error": { "type": "overloaded_error", "message": "Overloaded" } }),
    ]));
    let err = client.generate(base_request()).await.unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Provider { .. }));
    assert_eq!(err.message(), "overloaded_error: Overloaded");

    // Prompt too long -> ContextOverflow
    let (client, _) = client_with_sse(sse_events(&[json!({
        "type": "error",
        "error": { "type": "invalid_request_error", "message": "prompt is too long: 210000 tokens" }
    })]));
    let err = client.generate(base_request()).await.unwrap_err();
    assert!(err.is_context_overflow());

    // Empty message falls back to type; absent error falls back to default message
    let (client, _) = client_with_sse(sse_events(&[json!({
        "type": "error",
        "error": { "type": "overloaded_error", "message": "" }
    })]));
    assert_eq!(
        client.generate(base_request()).await.unwrap_err().message(),
        "overloaded_error"
    );

    let (client, _) = client_with_sse(sse_events(&[json!({ "type": "error" })]));
    assert_eq!(
        client.generate(base_request()).await.unwrap_err().message(),
        "Anthropic Messages stream error"
    );

    // HTTP 429 with Anthropic rate-limit headers & retry-after
    let (transport, _) = FixedTransport::status_json(
        429,
        r#"{"type":"error","error":{"type":"rate_limit_error","message":"Slow down"}}"#,
        &[
            ("retry-after", "3"),
            ("anthropic-ratelimit-requests-remaining", "0"),
            ("anthropic-ratelimit-requests-limit", "50"),
        ],
    );
    let client = Client::builder()
        .transport(Arc::new(transport))
        .build()
        .unwrap();
    let err = client.generate(base_request()).await.unwrap_err();
    assert!(err.is_retryable());
    assert_eq!(
        err.retry_after(),
        Some(std::time::Duration::from_millis(3_000))
    );
    match err.reason() {
        AiErrorReason::RateLimit { rate_limit, .. } => {
            let rl = rate_limit.as_ref().unwrap();
            assert_eq!(rl.remaining.as_ref().unwrap()["requests"], "0");
            assert_eq!(rl.limit.as_ref().unwrap()["requests"], "50");
        }
        other => panic!("expected RateLimit, got {other:?}"),
    }
}

// =============================================================================
// 4. Compaction & Iterations Usage (port of `anthropic-compaction.test.ts`)
// =============================================================================

#[tokio::test]
async fn compaction_iterations_usage_and_replay_and_malformed_lifecycle() {
    let model = anthropic::Anthropic::from_env()
        .api_key("test")
        .model("claude-opus-4-6");

    // 1. Server-side fallback iterations: billed totals summed, contextTokens from last fallback_message
    let fallback_body = sse_events(&[
        json!({
            "type": "message_start",
            "message": {
                "usage": {
                    "input_tokens": 100,
                    "cache_read_input_tokens": 90_000,
                    "cache_creation_input_tokens": 500,
                    "output_tokens": 0
                }
            }
        }),
        json!({
            "type": "message_delta",
            "delta": { "stop_reason": "end_turn" },
            "usage": {
                "input_tokens": 150,
                "output_tokens": 220,
                "cache_read_input_tokens": 180_000,
                "cache_creation_input_tokens": 500,
                "iterations": [
                    { "type": "message", "input_tokens": 100, "cache_read_input_tokens": 90_000, "cache_creation_input_tokens": 500, "output_tokens": 20 },
                    { "type": "fallback_message", "input_tokens": 50, "cache_read_input_tokens": 90_000, "cache_creation_input_tokens": 0, "output_tokens": 200 }
                ]
            }
        }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(fallback_body);
    let r = client
        .generate(Request::prompt(model.clone(), "hello"))
        .await
        .unwrap();
    let u = r.usage.unwrap();
    assert_eq!(u.input_tokens, Some(180_650));
    assert_eq!(u.non_cached_input_tokens, Some(150));
    assert_eq!(u.cache_read_input_tokens, Some(180_000));
    assert_eq!(u.cache_write_input_tokens, Some(500));
    assert_eq!(u.output_tokens, Some(220));
    assert_eq!(u.total_tokens, Some(180_870));
    assert_eq!(u.context_tokens, Some(90_050));

    // 2. Compaction-only iteration has no context_tokens; missing counters stay None
    let compaction_only = sse_events(&[
        json!({
            "type": "message_start",
            "message": {
                "usage": {
                    "input_tokens": 0,
                    "output_tokens": 0,
                    "iterations": [{ "type": "compaction", "input_tokens": 7, "cache_read_input_tokens": 3, "output_tokens": 2 }]
                }
            }
        }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(compaction_only);
    let u = client
        .generate(Request::prompt(model.clone(), "hello"))
        .await
        .unwrap()
        .usage
        .unwrap();
    assert_eq!(u.input_tokens, Some(10));
    assert_eq!(u.output_tokens, Some(2));
    assert_eq!(u.total_tokens, Some(12));
    assert_eq!(u.context_tokens, None);

    let missing_counters = sse_events(&[
        json!({ "type": "message_start", "message": { "usage": { "iterations": [{ "type": "message" }] } } }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(missing_counters);
    let u = client
        .generate(Request::prompt(model.clone(), "hello"))
        .await
        .unwrap()
        .usage
        .unwrap();
    assert_eq!(u.input_tokens, None);
    assert_eq!(u.output_tokens, None);
    assert_eq!(u.total_tokens, None);
    assert_eq!(u.context_tokens, None);

    let null_iterations = sse_events(&[
        json!({
            "type": "message_start",
            "message": { "usage": { "input_tokens": 2, "output_tokens": 3, "iterations": null } }
        }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(null_iterations);
    let u = client
        .generate(Request::prompt(model.clone(), "hello"))
        .await
        .unwrap()
        .usage
        .unwrap();
    assert_eq!(u.input_tokens, Some(2));
    assert_eq!(u.output_tokens, Some(3));
    assert_eq!(u.total_tokens, Some(5));
    assert_eq!(u.context_tokens, None);

    let top_level_details = sse_events(&[
        json!({
            "type": "message_start",
            "message": {
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 20,
                    "output_tokens_details": { "thinking_tokens": 12 },
                    "server_tool_use": { "web_search_requests": 2 },
                    "iterations": [
                        { "type": "compaction", "input_tokens": 4, "output_tokens": 5 },
                        { "type": "message", "input_tokens": 6, "output_tokens": 15 }
                    ]
                }
            }
        }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" } }),
        json!({ "type": "message_stop" }),
    ]);
    let (client, _) = client_with_sse(top_level_details);
    let u = client
        .generate(Request::prompt(model.clone(), "hello"))
        .await
        .unwrap()
        .usage
        .unwrap();
    assert_eq!(u.input_tokens, Some(10));
    assert_eq!(u.output_tokens, Some(20));
    assert_eq!(u.reasoning_tokens, Some(12));
    assert_eq!(u.web_searches, Some(2));
    assert_eq!(u.total_tokens, Some(30));
    assert_eq!(u.context_tokens, Some(6));

    // 3. Successful and failed (null) compaction round-trip + JSON serde round-trip + beta header
    for summary in [Some("Summary of the conversation"), None] {
        let stream_body = sse_events(&[
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 50_000, "output_tokens": 0 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "compaction", "content": null } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "compaction_delta", "content": summary } }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({
                "type": "message_delta",
                "delta": { "stop_reason": "compaction" },
                "usage": {
                    "input_tokens": 1_000,
                    "output_tokens": 5,
                    "iterations": [
                        { "type": "compaction", "input_tokens": 50_000, "output_tokens": 1_000, "cache_read_input_tokens": 10 },
                        { "type": "message", "input_tokens": 1_000, "output_tokens": 5 }
                    ]
                }
            }),
            json!({ "type": "message_stop" }),
        ]);
        let (client, captured) = client_with_sse(stream_body);
        let req = Request::prompt(model.clone(), "hello")
            .http(HttpOptions::default().header("anthropic-beta", "existing-beta"))
            .provider_options(AnthropicOptions::new().context_management(
                opencode_ai::providers::anthropic::ContextManagement {
                    edits: vec![opencode_ai::providers::anthropic::ContextManagementEdit {
                        trigger: Some(
                            opencode_ai::providers::anthropic::ContextManagementTrigger::input_tokens(
                                50_000,
                            ),
                        ),
                        pause_after_compaction: Some(true),
                        ..opencode_ai::providers::anthropic::ContextManagementEdit::compact_20260112()
                    }],
                },
            ));
        let first = client.generate(req).await.unwrap();
        assert_eq!(first.finish.raw.as_deref(), Some("compaction"));
        assert_eq!(first.usage.as_ref().unwrap().input_tokens, Some(51_010));
        assert_eq!(first.usage.as_ref().unwrap().output_tokens, Some(1_005));
        assert_eq!(first.usage.as_ref().unwrap().context_tokens, Some(1_000));
        assert_eq!(
            captured.lock().unwrap()[0].headers["anthropic-beta"],
            "existing-beta,interleaved-thinking-2025-05-14,compact-2026-01-12"
        );

        // Serde round-trip Message containing CompactionPart (both Some and None)
        let msg = Message::assistant(first.message);
        let json_str = serde_json::to_string(&msg).unwrap();
        let decoded: Message = serde_json::from_str(&json_str).unwrap();
        assert_eq!(decoded, msg);

        let replay = client
            .compile_request(
                &Request::messages(
                    model.clone(),
                    [Message::user("hello"), decoded, Message::user("continue")],
                )
                .http(HttpOptions::default().header("anthropic-beta", "existing-beta")),
            )
            .unwrap();
        assert_eq!(
            replay.body["messages"][1]["content"],
            json!([{ "type": "compaction", "content": summary }])
        );
        assert_eq!(
            replay.http_request.headers["anthropic-beta"],
            "existing-beta,interleaved-thinking-2025-05-14,compact-2026-01-12"
        );
    }

    // 4. Rejects malformed compaction lifecycles with InvalidOutput + HTTP 200
    for events in [
        vec![
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "compaction", "content": 42 } }),
        ],
        vec![
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "compaction_delta", "content": "no start" } }),
        ],
        vec![
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "compaction", "content": null } }),
            json!({ "type": "message_stop" }),
        ],
    ] {
        let (client, _) = client_with_sse(sse_events(&events));
        let err = client
            .generate(Request::prompt(model.clone(), "hello"))
            .await
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
        assert_eq!(err.status(), Some(200));
    }

    // Wrong provider compaction replay fails
    let client = compile_client();
    let foreign_compaction = Message::assistant(AssistantMessage::new(vec![
        AssistantContentPart::Compaction(CompactionPart::summary(
            "other",
            None,
            Some("summary".into()),
        )),
    ]));
    assert!(
        client
            .compile_request(&Request::messages(model, [foreign_compaction]))
            .is_err()
    );
}

// =============================================================================
// 5. Thinking Block Binding (port of `anthropic-thinking-binding.test.ts`)
// =============================================================================

#[test]
fn thinking_block_binding_defaults_and_explicit_overrides() {
    let client = compile_client();
    let cases = [
        ("claude-fable-5-1", true),
        ("claude-mythos-5-1", true),
        ("claude-fable-5.1", true),
        ("anthropic/claude-fable-5.1", true),
        ("claude-fable-5-1@default", true),
        ("claude-fable-5-1@20260901", true),
        ("claude-opus-5-6", true),
        ("claude-sonnet-5-6", true),
        ("claude-opus-5-6@default", true),
        ("anthropic/claude-opus-5.6", true),
        ("claude-sonnet-6", true),
        ("claude-opus-5-20260901", false),
        ("claude-opus-4-8", false),
        ("anthropic/claude-opus-4.8", false),
        ("claude-fable-5@default", false),
        ("kimi-k2.5", false),
    ];

    for (id, enabled) in cases {
        let req = Request::prompt(anthropic_model(id), "Hello")
            .http(HttpOptions::default().header("anthropic-beta", "existing-beta"));
        let compiled = client.compile_request(&req).unwrap();
        if enabled {
            assert_eq!(
                compiled.body["thinking"],
                json!({ "type": "adaptive", "block_binding": { "prefix_mismatch_behavior": "drop_block" } }),
                "model {id}"
            );
            assert_eq!(
                compiled.http_request.headers["anthropic-beta"],
                "existing-beta,interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01",
                "model {id}"
            );
        } else {
            assert!(compiled.body.get("thinking").is_none(), "model {id}");
            assert_eq!(
                compiled.http_request.headers["anthropic-beta"],
                "existing-beta,interleaved-thinking-2025-05-14",
                "model {id}"
            );
        }
    }

    // Preserves explicit thinking settings & combines betas
    let fable = anthropic_model("claude-fable-5-1");
    for (thinking, expect_binding_beta) in [
        (AnthropicThinking::disabled(), false),
        (AnthropicThinking::between_tools(), false),
        (
            AnthropicThinking::adaptive().block_binding(ThinkingBlockBinding {
                prefix_mismatch_behavior: Some("error".into()),
            }),
            true,
        ),
    ] {
        let compiled = client
            .compile_request(
                &Request::prompt(fable.clone(), "Hello")
                    .provider_options(
                        AnthropicOptions::new()
                            .thinking(thinking.clone())
                            .context_management(
                                opencode_ai::providers::anthropic::ContextManagement {
                                    edits: vec![
                                        opencode_ai::providers::anthropic::ContextManagementEdit::compact_20260112(),
                                    ],
                                },
                            ),
                    ),
            )
            .unwrap();
        assert_eq!(
            compiled.body["thinking"],
            serde_json::to_value(&thinking).unwrap()
        );
        let expected_beta = if expect_binding_beta {
            "interleaved-thinking-2025-05-14,compact-2026-01-12,thinking-binding-controls-2026-08-01"
        } else {
            "interleaved-thinking-2025-05-14,compact-2026-01-12"
        };
        assert_eq!(
            compiled.http_request.headers["anthropic-beta"],
            expected_beta
        );
    }

    // thinking-display beta headers are emitted for "titles" and "updates"
    for (id, display, expected) in [
        (
            "claude-opus-5-6",
            "titles",
            "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01,thinking-display-titles-2026-12-01",
        ),
        (
            "claude-opus-5-6",
            "updates",
            "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01,thinking-display-updates-2026-08-18",
        ),
        (
            "claude-opus-5-6",
            "summarized",
            "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01",
        ),
        (
            "claude-opus-4-8",
            "titles",
            "interleaved-thinking-2025-05-14,thinking-display-titles-2026-12-01",
        ),
        (
            "claude-opus-4-8",
            "updates",
            "interleaved-thinking-2025-05-14,thinking-display-updates-2026-08-18",
        ),
    ] {
        let compiled = client
            .compile_request(
                &Request::prompt(anthropic_model(id), "Hello").provider_options(
                    AnthropicOptions::new()
                        .thinking(AnthropicThinking::adaptive().display(display)),
                ),
            )
            .unwrap();
        assert_eq!(compiled.http_request.headers["anthropic-beta"], expected);
    }
}

// =============================================================================
// 6. Cache Policy, Breakpoint Cap & Priority (port of `cache-policy.test.ts`)
// =============================================================================

#[test]
fn cache_policy_breakpoints_ttl_cap_and_priority() {
    let client = compile_client();
    let model = anthropic_model("claude-sonnet-4-5");

    // TTL on manual cache hint
    let with_ttl = client
        .compile_request(
            &Request::prompt(model.clone(), "hi")
                .system_parts([SystemPart::new("system")
                    .cache(CacheHint::ephemeral().ttl(std::time::Duration::from_secs(3600)))])
                .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        with_ttl.body["system"],
        json!([{ "type": "text", "text": "system", "cache_control": { "type": "ephemeral", "ttl": "1h" } }])
    );

    // 4-breakpoint cap drops excess system breakpoints
    let hint = CacheHint::ephemeral();
    let capped = client
        .compile_request(
            &Request::prompt(model.clone(), "hi")
                .system_parts(
                    ["a", "b", "c", "d", "e", "f"].map(|t| SystemPart::new(t).cache(hint.clone())),
                )
                .cache(CachePolicy::None),
        )
        .unwrap();
    let sys = capped.body["system"].as_array().unwrap();
    assert_eq!(
        sys.iter()
            .filter(|p| p.get("cache_control").is_some())
            .count(),
        4
    );
    assert!(sys[4].get("cache_control").is_none());
    assert!(sys[5].get("cache_control").is_none());

    // Top-level cache_control counts against the 4-breakpoint cap (3 inline + 1 top-level)
    let with_top_level = client
        .compile_request(
            &Request::prompt(model.clone(), "hi")
                .system_parts(["a", "b", "c", "d"].map(|t| SystemPart::new(t).cache(hint.clone())))
                .provider_options(
                    AnthropicOptions::new()
                        .cache_control(anthropic::AnthropicCacheControl::ephemeral()),
                )
                .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        with_top_level.body["cache_control"],
        json!({ "type": "ephemeral" })
    );
    let top_sys = with_top_level.body["system"].as_array().unwrap();
    assert_eq!(
        top_sys
            .iter()
            .filter(|p| p.get("cache_control").is_some())
            .count(),
        3
    );
    assert!(top_sys[3].get("cache_control").is_none());

    // Priority order: tools -> system -> messages
    let priority = client
        .compile_request(
            &Request::messages(
                model.clone(),
                [Message::user_parts([TextPart::new("message-tail")
                    .cache(hint.clone())
                    .into()])],
            )
            .tools(["t1", "t2", "t3", "t4"].map(|n| simple_tool(n, n).cache(hint.clone())))
            .system_parts([SystemPart::new("system-tail").cache(hint)])
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert!(
        priority.body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t.get("cache_control").is_some())
    );
    assert!(priority.body["system"][0].get("cache_control").is_none());
    assert!(
        priority.body["messages"][0]["content"][0]
            .get("cache_control")
            .is_none()
    );

    // Custom CachePolicyObject: tools=false, messages=Tail(2), ttl="1h"
    let custom = client
        .compile_request(
            &Request::messages(
                model,
                [
                    Message::user("m1"),
                    Message::assistant_text("m2"),
                    Message::user("m3"),
                ],
            )
            .tools([simple_tool("t1", "t1")])
            .system("sys")
            .cache(CachePolicy::Custom(CachePolicyObject {
                tools: Some(false),
                system: Some(true),
                messages: Some(CacheMessagesPolicy::Tail(2)),
                ttl: Some(std::time::Duration::from_secs(3600)),
            })),
        )
        .unwrap();
    assert!(custom.body["tools"][0].get("cache_control").is_none());
    assert_eq!(
        custom.body["system"][0]["cache_control"],
        json!({ "type": "ephemeral", "ttl": "1h" })
    );
    assert!(
        custom.body["messages"][0]["content"][0]
            .get("cache_control")
            .is_none()
    );
    assert_eq!(
        custom.body["messages"][1]["content"][0]["cache_control"],
        json!({ "type": "ephemeral", "ttl": "1h" })
    );
    assert_eq!(
        custom.body["messages"][2]["content"][0]["cache_control"],
        json!({ "type": "ephemeral", "ttl": "1h" })
    );
}

// =============================================================================
// 7. Effort Updates & Tool Updates (ports of `effort-updates.test.ts` & `tool-updates.test.ts`)
// =============================================================================

#[test]
fn anthropic_effort_updates_and_beta_header_and_tail_cache_walkback() {
    let client = compile_client();
    let opus5 = anthropic_model("claude-opus-5");
    let low_from_high = Message::effort(Some(ReasoningEffort::Low), Some(ReasoningEffort::High));

    // Freezes top-level effort and lowers marker to per-turn system message
    let compiled = client
        .compile_request(
            &Request::messages(
                opus5.clone(),
                [
                    Message::user("Before."),
                    low_from_high.clone(),
                    Message::user("After."),
                ],
            )
            .reasoning(opencode_ai::ReasoningEffort::Low)
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(compiled.body["output_config"], json!({ "effort": "high" }));
    assert_eq!(
        compiled.body["messages"][1],
        json!({ "role": "system", "content": [], "output_config": { "effort": "low" } })
    );
    assert!(
        compiled.http_request.headers["anthropic-beta"]
            .split(',')
            .any(|b| b == "mid-conversation-output-config-2026-07-01")
    );

    // Resetting effort resolves per-model default, preferring capabilities.reasoning.default
    for (id, expected) in [
        ("claude-opus-5", "high"),
        ("claude-opus-5-5", "medium"),
        ("claude-opus-5-6", "medium"),
        ("claude-sonnet-5-5", "high"),
        ("claude-sonnet-5-6", "medium"),
        ("claude-haiku-5-5", "medium"),
        ("claude-fable-5-2", "high"),
    ] {
        let reset = client
            .compile_request(
                &Request::messages(
                    anthropic_model(id),
                    [
                        Message::user("One."),
                        Message::effort(Some(ReasoningEffort::Low), None),
                        Message::user("Two."),
                        Message::effort(None, Some(ReasoningEffort::Low)),
                        Message::user("Three."),
                    ],
                )
                .cache(CachePolicy::None),
            )
            .unwrap();
        assert_eq!(
            reset.body["messages"][3],
            json!({ "role": "system", "content": [], "output_config": { "effort": expected } }),
            "model {id}"
        );
    }

    let overridden_model = Provider::builder("anthropic")
        .base_url("https://api.anthropic.test/v1/")
        .auth(AuthSource::header("x-api-key", "test"))
        .metadata_key("anthropic")
        .api(apis::messages())
        .build()
        .unwrap()
        .try_model_with(
            "claude-opus-5-6",
            ModelDefinition::default().capabilities(Capabilities {
                reasoning: Some(opencode_ai::ReasoningCapabilities {
                    updates: Some(true),
                    default: Some(opencode_ai::ReasoningDefault {
                        kind: Some("effort".into()),
                        value: Some(json!("high")),
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        )
        .unwrap();
    let overridden = client
        .compile_request(
            &Request::messages(
                overridden_model,
                [
                    Message::user("One."),
                    Message::effort(Some(ReasoningEffort::Low), None),
                    Message::user("Two."),
                    Message::effort(None, Some(ReasoningEffort::Low)),
                    Message::user("Three."),
                ],
            )
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(
        overridden.body["messages"][3],
        json!({ "role": "system", "content": [], "output_config": { "effort": "high" } })
    );

    // Walks cache tail breakpoint back past trailing effort marker
    let tail_walk = client
        .compile_request(
            &Request::messages(
                opus5.clone(),
                [
                    Message::user("first"),
                    Message::assistant_text("reply"),
                    Message::user("latest"),
                    low_from_high.clone(),
                ],
            )
            .reasoning(opencode_ai::ReasoningEffort::Low)
            .cache(CachePolicy::Auto),
        )
        .unwrap();
    assert_eq!(
        tail_walk.body["messages"][2]["content"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(tail_walk.body["messages"][3]["role"], "system");

    // Drift fallback: last marker != current effort -> strips markers, sends current top-level
    let drifted = client
        .compile_request(
            &Request::messages(
                opus5.clone(),
                [
                    Message::user("Before."),
                    low_from_high.clone(),
                    Message::user("After."),
                ],
            )
            .reasoning(opencode_ai::ReasoningEffort::Medium)
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(drifted.body["messages"].as_array().unwrap().len(), 2);
    assert_eq!(drifted.body["output_config"], json!({ "effort": "medium" }));

    // Strips markers when thinking is disabled or between_tools
    let sonnet55 = anthropic_model("claude-sonnet-5-5");
    let bt = client
        .compile_request(
            &Request::messages(
                sonnet55,
                [
                    Message::user("Before."),
                    low_from_high.clone(),
                    Message::user("After."),
                ],
            )
            .provider_options(
                AnthropicOptions::new()
                    .thinking(AnthropicThinking::between_tools())
                    .effort("low"),
            )
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(bt.body["messages"].as_array().unwrap().len(), 2);
    assert_eq!(bt.body["output_config"], json!({ "effort": "low" }));

    // Model ID support matrix + capability override
    for (id, supported) in [
        ("claude-opus-5", true),
        ("claude-opus-5-20260901", true),
        ("claude-fable-5-1", true),
        ("claude-sonnet-5-5", true),
        ("claude-sonnet-6", true),
        ("claude-opus-4-8", false),
        ("claude-sonnet-5", false),
        ("kimi-k2.5", false),
    ] {
        let c = client
            .compile_request(
                &Request::messages(
                    anthropic_model(id),
                    [
                        Message::user("Before."),
                        low_from_high.clone(),
                        Message::user("After."),
                    ],
                )
                .reasoning(opencode_ai::ReasoningEffort::Low)
                .cache(CachePolicy::None),
            )
            .unwrap();
        let sys_count = c.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "system")
            .count();
        assert_eq!(sys_count, usize::from(supported), "model {id}");
    }

    let forced_off = anthropic::Anthropic::from_env()
        .api_key("test")
        .model_with(
            opus5.id(),
            ModelDefinition::default().capabilities(Capabilities {
                reasoning_updates: Some(false),
                ..Capabilities::default()
            }),
        )
        .unwrap();
    let c = client
        .compile_request(
            &Request::messages(
                forced_off,
                [
                    Message::user("Before."),
                    low_from_high,
                    Message::user("After."),
                ],
            )
            .reasoning(opencode_ai::ReasoningEffort::Low)
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(c.body["messages"].as_array().unwrap().len(), 2);
}

#[test]
fn anthropic_mid_conversation_tool_updates_in_place_vs_folded() {
    let client = compile_client();
    let t1 = simple_tool("search", "Search");
    let t2 = simple_tool("calc", "Calc");

    // With capabilities.tool_updates on Opus 4.8, emits tool_addition/tool_removal + beta header
    let opus48 = anthropic::Anthropic::from_env()
        .api_key("test")
        .model_with(
            "claude-opus-4-8",
            ModelDefinition::default().capabilities(Capabilities {
                tool_updates: Some(vec![
                    ToolUpdateKind::Add,
                    ToolUpdateKind::Remove,
                    ToolUpdateKind::Replace,
                ]),
                ..Capabilities::default()
            }),
        )
        .unwrap();
    let in_place = client
        .compile_request(
            &Request::messages(
                opus48.clone(),
                [
                    Message::user("Start"),
                    Message::tools(ToolChanges {
                        add: vec![t2.clone().into()],
                        remove: vec!["search".into()],
                    }),
                    Message::assistant_text("OK"),
                ],
            )
            .tools([t1.clone()])
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(in_place.body["tools"].as_array().unwrap().len(), 1);
    assert_eq!(in_place.body["tools"][0]["name"], "search");
    assert_eq!(in_place.body["messages"][1]["role"], "system");
    assert_eq!(
        in_place.body["messages"][1]["content"][0]["type"],
        "tool_addition"
    );
    assert_eq!(
        in_place.body["messages"][1]["content"][1]["type"],
        "tool_removal"
    );
    assert!(
        in_place.http_request.headers["anthropic-beta"]
            .split(',')
            .any(|b| b == "inline-tools-2026-09-15")
    );

    // A whitespace-only user message lowers to nothing, so the following marker folds
    let after_empty = client
        .compile_request(
            &Request::messages(
                opus48,
                [
                    Message::user("hi"),
                    Message::assistant_text("hello"),
                    Message::user("   "),
                    Message::tools(ToolChanges {
                        add: vec![t2.clone().into()],
                        remove: vec![],
                    }),
                ],
            )
            .tools([t1.clone()])
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(after_empty.body["tools"].as_array().unwrap().len(), 2);
    assert_eq!(after_empty.body["tools"][1]["name"], "calc");
    assert!(
        !after_empty.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "system")
    );

    // Without capabilities.tool_updates, folds into top-level tools and omits beta header
    let folded = client
        .compile_request(
            &Request::messages(
                anthropic_model("claude-opus-4-8"),
                [
                    Message::user("Start"),
                    Message::tools(ToolChanges {
                        add: vec![t2.into()],
                        remove: vec!["search".into()],
                    }),
                    Message::assistant_text("OK"),
                ],
            )
            .tools([t1])
            .cache(CachePolicy::None),
        )
        .unwrap();
    assert_eq!(folded.body["tools"].as_array().unwrap().len(), 1);
    assert_eq!(folded.body["tools"][0]["name"], "calc");
    assert_eq!(folded.body["messages"].as_array().unwrap().len(), 2);
    assert!(!folded.http_request.headers["anthropic-beta"].contains("inline-tools-2026-09-15"));
}

// =============================================================================
// 8. Auth Headers, Timeouts (Fake Clock) & Abort
// =============================================================================

#[test]
fn provider_auth_headers_for_anthropic_compatible_and_opencode() {
    let client = compile_client();

    let a_key = client
        .compile_request(&Request::prompt(
            anthropic::Anthropic::from_env()
                .api_key("sk-ant-1")
                .model("claude-haiku-4-5"),
            "hi",
        ))
        .unwrap();
    assert_eq!(a_key.http_request.headers["x-api-key"], "sk-ant-1");
    assert!(!a_key.http_request.headers.contains_key("authorization"));

    let a_tok = client
        .compile_request(&Request::prompt(
            anthropic::Anthropic::from_env()
                .auth(opencode_ai::AuthSource::bearer("tok-1"))
                .model("claude-haiku-4-5"),
            "hi",
        ))
        .unwrap();
    assert_eq!(a_tok.http_request.headers["authorization"], "Bearer tok-1");
    assert!(!a_tok.http_request.headers.contains_key("x-api-key"));

    let compat_key = client
        .compile_request(&Request::prompt(
            anthropic_compatible::AnthropicCompatible::new("https://compat.test/v1")
                .api_key("c-key")
                .model("m"),
            "hi",
        ))
        .unwrap();
    assert_eq!(compat_key.http_request.headers["x-api-key"], "c-key");
    assert_eq!(
        compat_key.http_request.url,
        "https://compat.test/v1/messages"
    );

    let compat_none = client
        .compile_request(&Request::prompt(
            anthropic_compatible::AnthropicCompatible::new("https://compat.test/v1")
                .no_auth()
                .model("m"),
            "hi",
        ))
        .unwrap();
    assert!(!compat_none.http_request.headers.contains_key("x-api-key"));
    assert!(
        !compat_none
            .http_request
            .headers
            .contains_key("authorization")
    );

    let compat_missing = client
        .compile_request(&Request::prompt(
            anthropic_compatible::AnthropicCompatible::new("https://compat.test/v1").model("m"),
            "hi",
        ))
        .unwrap_err();
    assert!(matches!(
        compat_missing.reason(),
        AiErrorReason::Authentication
    ));

    // OpenCode: Bearer on chat-completions, x-api-key on messages
    let oc = opencode::OpenCode::from_env().api_key("oc-key");
    let oc_chat = client
        .compile_request(&Request::prompt(oc.model("deepseek-v4.1-flash"), "hi"))
        .unwrap();
    assert_eq!(
        oc_chat.http_request.headers["authorization"],
        "Bearer oc-key"
    );

    let oc_msg = client
        .compile_request(&Request::prompt(
            oc.model_with("claude-haiku-5-5", ModelDefinition::api("messages"))
                .unwrap(),
            "hi",
        ))
        .unwrap();
    assert_eq!(oc_msg.http_request.headers["x-api-key"], "oc-key");
    assert_eq!(
        oc_msg.http_request.url,
        "https://opencode.ai/inference/anthropic/v1/messages"
    );

    // Custom provider with env auth + per-API header override keeps provider env_vars
    // while applying the API's x-api-key header and no prefix.
    let custom_env = "OPENCODE_TEST_UNSET_API_KEY_ENV";
    let custom_env_provider = Provider::builder("custom-env")
        .base_url("https://example.test/v1")
        .auth(AuthSource::bearer_env([custom_env]))
        .api(apis::messages().with(|o| {
            o.auth = Some(AuthSource::header_env("x-api-key", ["API_DEFAULT_KEY"]));
        }))
        .build()
        .unwrap();
    let custom_env_msg = custom_env_provider.try_model("claude-haiku-5-5").unwrap();
    assert!(matches!(
        custom_env_msg.auth(),
        AuthSource::Env {
            env_vars,
            header,
            prefix: None,
        } if env_vars == &[custom_env] && header == "x-api-key"
    ));
    let missing_msg = client
        .compile_request(&Request::prompt(custom_env_msg, "hi"))
        .unwrap_err();
    assert!(matches!(
        missing_msg.reason(),
        AiErrorReason::Authentication
    ));
    assert!(missing_msg.message().contains(custom_env));
    assert!(!missing_msg.message().contains("API_DEFAULT_KEY"));

    // When the provider has no env_vars of its own, fall back to the API's env_vars.
    let fallback_provider = Provider::builder("custom")
        .base_url("https://example.test/v1")
        .auth(AuthSource::header_env(
            "x-api-key",
            std::iter::empty::<String>(),
        ))
        .api(apis::messages().with(|o| {
            o.auth = Some(AuthSource::header_env("x-api-key", ["API_DEFAULT_KEY"]));
        }))
        .build()
        .unwrap();
    assert!(matches!(
        fallback_provider.try_model("m").unwrap().auth(),
        AuthSource::Env {
            env_vars,
            header,
            prefix: None,
        } if env_vars == &["API_DEFAULT_KEY"] && header == "x-api-key"
    ));
}

#[tokio::test(start_paused = true)]
async fn enforces_headers_and_chunk_timeouts_with_fake_clock_and_supports_abort() {
    struct StallingTransport {
        delay_headers: Duration,
        delay_chunk: Duration,
    }
    impl Transport for StallingTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> opencode_ai::transport::BoxFuture<'_, Result<HttpResponse, TransportError>> {
            let dh = self.delay_headers;
            let dc = self.delay_chunk;
            Box::pin(async move {
                if !dh.is_zero() {
                    tokio::time::sleep(dh).await;
                }
                let mut headers = BTreeMap::new();
                headers.insert("content-type".into(), "text/event-stream".into());
                let body = futures_util::stream::unfold(0_u8, move |step| async move {
                    match step {
                        0 => {
                            let first = sse_events(&[
                                json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
                                json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
                                json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "Hi" } }),
                            ]);
                            Some((Ok(Bytes::from(first)), 1))
                        }
                        1 => {
                            tokio::time::sleep(dc).await;
                            None
                        }
                        _ => None,
                    }
                });
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(body),
                })
            })
        }
    }

    // Headers timeout (instant with paused Tokio clock)
    let client = Client::builder()
        .transport(Arc::new(StallingTransport {
            delay_headers: Duration::from_secs(60),
            delay_chunk: Duration::ZERO,
        }))
        .build()
        .unwrap();
    let req = base_request().http(HttpOptions::default().timeout(TimeoutConfig {
        headers: Some(Timeout::Duration(Duration::from_secs(5))),
        ..TimeoutConfig::default()
    }));
    let err = client.generate(req).await.unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Headers),
            ..
        }
    ));
    assert!(err.is_retryable());

    // Chunk timeout preserves partial text received so far
    let client = Client::builder()
        .transport(Arc::new(StallingTransport {
            delay_headers: Duration::ZERO,
            delay_chunk: Duration::from_secs(60),
        }))
        .build()
        .unwrap();
    let req = base_request().http(HttpOptions::default().timeout(TimeoutConfig {
        chunk: Some(Timeout::Duration(Duration::from_secs(5))),
        ..TimeoutConfig::default()
    }));
    let err = client.generate(req).await.unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Chunk),
            ..
        }
    ));
    assert_eq!(err.partial().unwrap().text, "Hi");

    // Abort / cancellation via dropping stream future
    let stream = client.stream(base_request()).await.unwrap();
    drop(stream);
}
