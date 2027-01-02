//! Unit tests for internal tool runtime, history normalization, tool updates, async tools,
//! freeform grammar/streaming, tool schema projection, and loop steps.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::Barrier;

use crate::agent_loop::{add_usage, next_request, pending_calls};
use crate::api::LanguageProtocol;
use crate::async_tools::{apply_async_tools, async_tools_enabled};
use crate::protocols::openai_freeform::{self, CustomToolSpec};
use crate::protocols::prepare::{normalize_tool_history, plan_tool_updates};
use crate::protocols::shared::{
    gemini_json_schema_normalize as normalize_gemini,
    moonshot_json_schema_normalize as normalize_moonshot,
};
use crate::providers::openai_compatible;
use crate::schema::events::{
    StreamEvent, TextResponse, ToolInputErrorEvent, Usage, UsageCost, UsageCostSource,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::messages::{
    AssistantContentPart, AssistantMessage, EffortPart, Message, TextPart, ToolCallPart,
    ToolResultPart,
};
use crate::schema::options::{
    Capabilities, FreeformFormat, NativeMetadata, ReasoningEffort, ToolCapabilities, ToolUpdateKind,
};
use crate::schema::request::TextRequest;
use crate::schema::tools::{
    Freeform, ToolChanges, ToolChoice, ToolDefinition, ToolEntry, ToolNamespace,
    ToolResultContentPart, ToolResultValue,
};
use crate::tool::{
    DispatchResult, PendingCall, Tool, ToolExecuteContext, ToolFailure, ToolRuntime,
};

const ALL_UPDATES: &[ToolUpdateKind] = &[
    ToolUpdateKind::Add,
    ToolUpdateKind::Remove,
    ToolUpdateKind::Replace,
];
const ALL_FORMATS: &[FreeformFormat] = &[
    FreeformFormat::Text,
    FreeformFormat::Lark,
    FreeformFormat::Regex,
];

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EmptyInput {}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WeatherInput {
    city: String,
}

#[derive(Debug, Serialize, JsonSchema)]
struct WeatherOutput {
    temperature: i32,
    condition: String,
}

fn def_tool(name: &str, desc: &str) -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({ "type": "object" })).unwrap();
    ToolDefinition::new(name, desc, schema)
}

fn call_part(id: &str, name: &str) -> ToolCallPart {
    ToolCallPart::new(id, name, json!({}))
}

fn result_msg(id: &str, name: &str, value: ToolResultValue) -> Message {
    Message::tool(ToolResultPart::new(id, name, value))
}

fn code_schema() -> Map<String, Value> {
    serde_json::from_value(json!({
        "type": "object",
        "properties": { "code": { "type": "string" } },
        "required": ["code"],
        "additionalProperties": false
    }))
    .unwrap()
}

fn run_def(freeform: Option<Freeform>) -> ToolDefinition {
    let mut def = ToolDefinition::new("run", "Run code", code_schema());
    def.freeform = freeform;
    def
}

fn model_with_updates(updates: Option<&[ToolUpdateKind]>) -> crate::Model {
    let provider =
        openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.test/v1")
            .api_key("test");
    match updates {
        Some(u) => provider
            .model_with(
                "gpt-4.1-mini",
                crate::provider::ModelDefinition::default().capabilities(Capabilities {
                    tools: Some(ToolCapabilities {
                        updates: Some(u.to_vec()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            )
            .unwrap(),
        None => provider.model("gpt-4.1-mini"),
    }
}

// =============================================================================
// ToolRuntime (`packages/ai/test/tool-runtime.test.ts`)
// =============================================================================

#[tokio::test]
async fn dispatches_namespaced_calls_by_qualified_identity_and_passes_context() {
    let seen_ctx: Arc<Mutex<Option<ToolExecuteContext>>> = Arc::new(Mutex::new(None));
    let seen_clone = seen_ctx.clone();

    let lookup =
        Tool::typed::<EmptyInput>("crm.lookup", "Look up a customer.").execute(move |_i, ctx| {
            let seen_clone = seen_clone.clone();
            async move {
                *seen_clone.lock().unwrap() = Some(ctx);
                Ok("customer".to_owned())
            }
        });
    let unqualified = Tool::typed::<EmptyInput>("lookup", "Unqualified lookup.").build();

    let call = ToolCallPart::new("call_1", "lookup", json!({})).namespace("crm");
    let res = ToolRuntime::dispatch(&[lookup, unqualified], &call)
        .await
        .unwrap();

    assert_eq!(res.result, ToolResultValue::text("customer"));
    assert_eq!(
        *seen_ctx.lock().unwrap(),
        Some(ToolExecuteContext {
            id: "call_1".into(),
            name: "lookup".into(),
            namespace: Some("crm".into()),
        })
    );
    assert!(matches!(
        &res.events[0],
        StreamEvent::ToolResult(ev) if ev.namespace.as_deref() == Some("crm") && ev.name == "lookup"
    ));
}

#[tokio::test]
async fn projects_to_model_output_including_empty_arrays_and_media_content() {
    let single_text = Tool::typed::<WeatherInput>("weather", "Weather")
        .output_schema::<WeatherOutput>()
        .execute_with(|_i, _ctx| async move {
            Ok(WeatherOutput {
                temperature: 22,
                condition: "sunny".into(),
            })
        })
        .to_model_output(|m| {
            vec![ToolResultContentPart::Text {
                text: format!(
                    "{}: {}C ({})",
                    m.input.city, m.output.temperature, m.output.condition
                ),
            }]
        })
        .build();
    let res = ToolRuntime::dispatch(
        &[single_text],
        &ToolCallPart::new("c1", "weather", json!({ "city": "Paris" })),
    )
    .await
    .unwrap();
    assert_eq!(res.result, ToolResultValue::text("Paris: 22C (sunny)"));

    let empty_proj = Tool::typed::<EmptyInput>("quiet", "Quiet")
        .execute_with(|_, _| async move { Ok("secret".to_owned()) })
        .to_model_output(|_| vec![])
        .build();
    let res_empty =
        ToolRuntime::dispatch(&[empty_proj], &ToolCallPart::new("c2", "quiet", json!({})))
            .await
            .unwrap();
    assert_eq!(res_empty.result, ToolResultValue::content(vec![]));

    let media_proj = Tool::typed::<EmptyInput>("screenshot", "Take screenshot")
        .execute_with(|_, _| async move { Ok("https://example.test/shot.png".to_owned()) })
        .to_model_output(|m| {
            vec![
                ToolResultContentPart::Text {
                    text: format!("Captured for {}", m.id),
                },
                ToolResultContentPart::File {
                    uri: Some(m.output),
                    data: None,
                    mime: "image/png".into(),
                    filename: Some("shot.png".into()),
                },
            ]
        })
        .build();
    let res_media = ToolRuntime::dispatch(
        &[media_proj],
        &ToolCallPart::new("c3", "screenshot", json!({})),
    )
    .await
    .unwrap();
    assert_eq!(
        res_media.result,
        ToolResultValue::content(vec![
            ToolResultContentPart::Text {
                text: "Captured for c3".into()
            },
            ToolResultContentPart::File {
                uri: Some("https://example.test/shot.png".into()),
                data: None,
                mime: "image/png".into(),
                filename: Some("shot.png".into()),
            }
        ])
    );
}

#[tokio::test]
async fn preserves_native_metadata_on_dispatched_tool_results() {
    let mut inner = Map::new();
    inner.insert("thoughtSignature".into(), json!("sig_123"));
    let mut native: NativeMetadata = BTreeMap::new();
    native.insert("google".into(), inner);

    let tool = Tool::typed::<EmptyInput>("ping", "Ping")
        .execute(|_i, _ctx| async move { Ok("pong".to_owned()) });
    let call = ToolCallPart::new("c1", "ping", json!({})).native(native.clone());
    let res = ToolRuntime::dispatch(&[tool], &call).await.unwrap();
    let StreamEvent::ToolResult(ev) = &res.events[0] else {
        panic!("expected tool-result event");
    };
    assert_eq!(ev.native, Some(native));
}

#[tokio::test]
async fn raw_tool_preserves_canonical_tool_result_values_and_ignores_malformed_ones() {
    let schema: Map<String, Value> = serde_json::from_value(json!({ "type": "object" })).unwrap();

    let content_tool = Tool::raw("rich", "Rich", schema.clone()).execute(|_, _| async move {
        Ok(json!({
            "type": "content",
            "value": [{ "type": "text", "text": "hello" }]
        }))
    });
    assert_eq!(
        ToolRuntime::dispatch(&[content_tool], &ToolCallPart::new("c1", "rich", json!({})))
            .await
            .unwrap()
            .result,
        ToolResultValue::content(vec![ToolResultContentPart::Text {
            text: "hello".into()
        }])
    );

    let extra_fields = Tool::raw("obj", "Obj", schema.clone())
        .execute(|_, _| async move { Ok(json!({ "type": "text", "value": "hi", "extra": 1 })) });
    assert_eq!(
        ToolRuntime::dispatch(&[extra_fields], &ToolCallPart::new("c2", "obj", json!({})))
            .await
            .unwrap()
            .result,
        ToolResultValue::json(json!({ "type": "text", "value": "hi", "extra": 1 }))
    );

    let malformed = Tool::raw("bad", "Bad", schema.clone())
        .execute(|_, _| async move { Ok(json!({ "type": "content", "value": "not-an-array" })) });
    assert_eq!(
        ToolRuntime::dispatch(&[malformed], &ToolCallPart::new("c3", "bad", json!({})))
            .await
            .unwrap()
            .result,
        ToolResultValue::json(json!({ "type": "content", "value": "not-an-array" }))
    );

    let str_tool =
        Tool::raw("s", "S", schema.clone()).execute(|_, _| async move { Ok(json!("hi")) });
    let num_tool = Tool::raw("n", "N", schema).execute(|_, _| async move { Ok(json!(42)) });
    assert_eq!(
        ToolRuntime::dispatch(&[str_tool], &ToolCallPart::new("c4", "s", json!({})))
            .await
            .unwrap()
            .result,
        ToolResultValue::text("hi")
    );
    assert_eq!(
        ToolRuntime::dispatch(&[num_tool], &ToolCallPart::new("c5", "n", json!({})))
            .await
            .unwrap()
            .result,
        ToolResultValue::json(json!(42))
    );
}

#[tokio::test]
async fn emits_error_results_for_unknown_non_executable_invalid_input_and_tool_failure() {
    let weather = Tool::typed::<WeatherInput>("get_weather", "Weather")
        .output_schema::<WeatherOutput>()
        .execute(|input, _ctx| async move {
            if input.city == "FAIL" {
                return Err(ToolFailure::with_cause(
                    format!("Weather lookup failed for {}", input.city),
                    std::io::Error::other("denied"),
                ));
            }
            Ok(WeatherOutput {
                temperature: 20,
                condition: "clear".into(),
            })
        });
    let decl_only = Tool::typed::<EmptyInput>("decl_only", "No execute").build();
    let tools = [weather, decl_only];

    let unk = ToolRuntime::dispatch(&tools, &ToolCallPart::new("c1", "missing", json!({})))
        .await
        .unwrap();
    assert!(matches!(
        &unk.result,
        ToolResultValue::Error { value: s } if s.contains("No tool named \"missing\"")
    ));

    let no_exec = ToolRuntime::dispatch(&tools, &ToolCallPart::new("c2", "decl_only", json!({})))
        .await
        .unwrap();
    assert_eq!(
        no_exec.result,
        ToolResultValue::error("Tool has no execute handler: decl_only")
    );

    let bad_in = ToolRuntime::dispatch(
        &tools,
        &ToolCallPart::new("c3", "get_weather", json!({ "city": 123 })),
    )
    .await
    .unwrap();
    assert!(matches!(
        &bad_in.result,
        ToolResultValue::Error { value: s } if s.starts_with("Invalid tool input:")
    ));

    let fail = ToolRuntime::dispatch(
        &tools,
        &ToolCallPart::new("c4", "get_weather", json!({ "city": "FAIL" })),
    )
    .await
    .unwrap();
    assert_eq!(
        fail.result,
        ToolResultValue::error("Weather lookup failed for FAIL")
    );
}

#[tokio::test]
async fn dispatches_multiple_tool_calls_in_one_step_concurrently() {
    let barrier = Arc::new(Barrier::new(2));
    let b1 = barrier.clone();
    let tool = Tool::typed::<WeatherInput>("slow", "Barrier tool").execute(move |input, _ctx| {
        let b = b1.clone();
        async move {
            b.wait().await;
            Ok(format!("done:{}", input.city))
        }
    });

    let calls = vec![
        PendingCall {
            call: ToolCallPart::new("c1", "slow", json!({ "city": "Paris" })),
            error: None,
            result: None,
        },
        PendingCall {
            call: ToolCallPart::new("c2", "slow", json!({ "city": "Tokyo" })),
            error: None,
            result: None,
        },
    ];

    let results = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        ToolRuntime::run_tools(&[tool], &calls),
    )
    .await
    .expect("run_tools should execute calls concurrently rather than hanging")
    .unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].result, ToolResultValue::text("done:Paris"));
    assert_eq!(results[1].result, ToolResultValue::text("done:Tokyo"));
}

#[tokio::test]
async fn tool_handler_trait_dispatches_stateful_tool_and_stream_ergonomics_work() {
    struct PrefixHandler {
        prefix: String,
    }

    impl crate::tool::ToolHandler for PrefixHandler {
        type Input = WeatherInput;
        type Output = String;

        fn name(&self) -> &str {
            "prefixed_weather"
        }

        fn description(&self) -> &str {
            "Returns prefixed weather."
        }

        async fn execute(
            &self,
            input: Self::Input,
            _ctx: ToolExecuteContext,
        ) -> std::result::Result<Self::Output, ToolFailure> {
            Ok(format!("{}:{}", self.prefix, input.city))
        }
    }

    let tool = Tool::from_handler(PrefixHandler {
        prefix: "forecast".into(),
    });
    let res = ToolRuntime::dispatch(
        &[tool],
        &ToolCallPart::new("c1", "prefixed_weather", json!({ "city": "Paris" })),
    )
    .await
    .unwrap();
    assert_eq!(res.result, ToolResultValue::text("forecast:Paris"));

    // Inherent EventStream::next and EventStream::collect_text without futures_util::StreamExt.
    let mut stream = crate::EventStream::new(futures_util::stream::iter([
        Ok(StreamEvent::TextDelta(crate::TextDeltaEvent {
            id: "t1".into(),
            text: "Hello ".into(),
            native: None,
        })),
        Ok(StreamEvent::TextDelta(crate::TextDeltaEvent {
            id: "t1".into(),
            text: "world".into(),
            native: None,
        })),
        Ok(StreamEvent::Finish(crate::FinishEvent {
            finish: crate::FinishDetails::new(crate::FinishReason::Stop),
            usage: None,
            message: None,
            native: None,
        })),
    ]));
    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(first.as_text_delta(), Some("Hello "));

    let full = crate::EventStream::new(futures_util::stream::iter([
        Ok(StreamEvent::TextDelta(crate::TextDeltaEvent {
            id: "t1".into(),
            text: "done".into(),
            native: None,
        })),
        Ok(StreamEvent::Finish(crate::FinishEvent {
            finish: crate::FinishDetails::new(crate::FinishReason::Stop),
            usage: None,
            message: None,
            native: None,
        })),
    ]))
    .collect_text()
    .await
    .unwrap();
    assert_eq!(full, "done");

    // AiError predicates & Duration retry_after accessor.
    let rl = crate::AiError::new(
        crate::AiErrorReason::RateLimit {
            retry_after: Some(std::time::Duration::from_secs(2)),
            rate_limit: None,
        },
        "slow down",
    )
    .with_code(Some("rate_limit".into()));
    assert!(rl.is_rate_limit());
    assert!(rl.is_retryable());
    assert!(!rl.is_auth());
    assert!(!rl.is_timeout());
    assert_eq!(rl.retry_after(), Some(std::time::Duration::from_secs(2)));
    assert_eq!(rl.code(), Some("rate_limit"));
}

// =============================================================================
// Loop Steps (`packages/ai/test/loop-steps.test.ts`)
// =============================================================================

#[test]
fn pending_calls_and_next_request_and_add_usage() {
    let read = ToolCallPart::new("call-1", "read_file", json!({ "path": "a.txt" }));
    let hosted = ToolCallPart::new("call-2", "web_search", json!({})).provider_executed(true);
    let invalid = ToolInputErrorEvent {
        id: "call-4".into(),
        name: "read_file".into(),
        namespace: None,
        raw: "{\"path\": \"a".into(),
    };

    let make_step = |parts: Vec<AssistantContentPart>, reason: FinishReason| TextResponse {
        message: AssistantMessage::new(parts),
        usage: None,
        finish: FinishDetails::new(reason),
    };

    let res = make_step(
        vec![
            AssistantContentPart::ToolCall(read.clone()),
            AssistantContentPart::ToolCall(hosted),
        ],
        FinishReason::ToolCalls,
    );
    let pc = pending_calls(&res, &[]);
    assert_eq!(pc.len(), 1);
    assert_eq!(pc[0].call.id, "call-1");

    let res_inv = make_step(vec![], FinishReason::ToolCalls);
    let pc_inv = pending_calls(&res_inv, std::slice::from_ref(&invalid));
    assert_eq!(pc_inv.len(), 1);
    assert_eq!(pc_inv[0].call.id, "call-4");
    assert_eq!(pc_inv[0].call.input, json!({}));
    assert_eq!(
        pc_inv[0].error.as_deref(),
        Some("Invalid tool arguments: the input is not valid JSON. Received: {\"path\": \"a")
    );

    let res_len = make_step(
        vec![AssistantContentPart::ToolCall(read)],
        FinishReason::Length,
    );
    assert!(pending_calls(&res_len, std::slice::from_ref(&invalid)).is_empty());

    let model = model_with_updates(None);
    let req = TextRequest::prompt(model, "Read.").tool_choice(ToolChoice::required());
    let results = vec![DispatchResult {
        result: ToolResultValue::error("bad"),
        events: vec![],
    }];
    let next = next_request(&req, &res_inv, &pc_inv, &results);
    assert_eq!(next.tool_choice, Some(ToolChoice::auto()));
    let Message::Assistant(asst) = &next.messages[1] else {
        panic!("expected assistant");
    };
    assert_eq!(asst.tool_calls()[0].id, "call-4");
    assert_eq!(asst.tool_calls()[0].input, json!({}));

    let u1 = Usage {
        input_tokens: Some(10),
        output_tokens: Some(2),
        context_tokens: Some(12),
        web_searches: Some(1),
        cost: Some(UsageCost {
            usd: 0.1,
            source: UsageCostSource::Provider,
        }),
        ..Default::default()
    };
    let u2 = Usage {
        input_tokens: Some(20),
        context_tokens: Some(34),
        web_searches: Some(2),
        cost: Some(UsageCost {
            usd: 0.2,
            source: UsageCostSource::Estimate,
        }),
        ..Default::default()
    };
    let total = add_usage(Some(&u1), Some(&u2)).unwrap();
    assert_eq!(total.input_tokens, Some(30));
    assert_eq!(total.output_tokens, Some(2));
    assert_eq!(total.context_tokens, Some(34));
    assert_eq!(total.web_searches, Some(3));
    let cost = total.cost.unwrap();
    assert!((cost.usd - 0.3).abs() < 1e-9);
    assert_eq!(cost.source, UsageCostSource::Estimate);
}

// =============================================================================
// Tool History, Tool Updates, Async Tools
// =============================================================================

#[test]
fn strips_nuls_from_replayed_tool_text_and_request_keys() {
    let nested = json!({"outer": [{"k\0ey": "va\0lue"}]});
    let request = TextRequest::messages(
        model_with_updates(None),
        [
            Message::assistant(AssistantMessage::new(vec![
                AssistantContentPart::ToolCall(call_part("c1", "shell")),
                AssistantContentPart::ToolCall(ToolCallPart::new("c2", "lookup", nested.clone())),
                AssistantContentPart::ToolCall(call_part("c3", "read_image")),
                AssistantContentPart::ToolCall(call_part("c4", "shell")),
            ])),
            result_msg("c1", "shell", ToolResultValue::text("HEAD\0multi_ack\0\n")),
            result_msg("c2", "lookup", ToolResultValue::json(nested)),
            result_msg(
                "c3",
                "read_image",
                ToolResultValue::content([ToolResultContentPart::File {
                    uri: Some("https://example.org/im\0age.png".into()),
                    data: None,
                    mime: "im\0age/png".into(),
                    filename: None,
                }]),
            ),
            result_msg("c4", "shell", ToolResultValue::text("\0")),
        ],
    )
    .system("sy\0stem")
    .http(
        crate::HttpOptions::default()
            .header("x-te\0st", "o\0k")
            .query_param("te\0st", "o\0k")
            .body(json!({"meta": {"k\0ey": "\\u0000"}})),
    );
    let compiled = crate::client::compile_request_standalone(&request).unwrap();
    assert_eq!(compiled.http_request.headers["x-test"], "ok");
    assert!(compiled.http_request.url.ends_with("?test=ok"));
    let messages = &compiled.body["messages"];
    let expected = json!({"outer": [{"key": "value"}]}).to_string();
    assert_eq!(
        messages[1]["tool_calls"][1]["function"]["arguments"],
        expected
    );
    assert_eq!(messages[3]["content"], expected);
    assert_eq!(
        messages[6]["content"][0]["image_url"]["url"],
        "https://example.org/image.png"
    );
    assert_eq!(messages[5]["content"], "(no tool output)");
    assert_eq!(messages[2]["content"], "HEADmulti_ack\n");
    assert_eq!(messages[0]["content"], "system");
    assert_eq!(compiled.body["meta"]["key"], "\\u0000");
}

#[test]
fn tool_history_fills_missing_results_and_fixes_names() {
    let normalized = normalize_tool_history(vec![
        Message::assistant(AssistantMessage::new(vec![
            AssistantContentPart::ToolCall(call_part("first", "first")),
            AssistantContentPart::ToolCall(call_part("second", "second")),
        ])),
        result_msg("first", "wrong", ToolResultValue::text("done")),
        Message::user("Continue."),
        Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
            call_part("trailing", "trailing"),
        )])),
    ]);
    assert_eq!(normalized.len(), 6);
    let Message::Tool(t1) = &normalized[1] else {
        panic!("expected tool 1");
    };
    assert_eq!(t1.content[0].name, "first");
    let Message::Tool(t2) = &normalized[2] else {
        panic!("expected tool 2");
    };
    assert_eq!(
        t2.content[0].result,
        ToolResultValue::error("Tool result missing")
    );
}

#[test]
fn tool_history_normalizes_empty_outputs_preserving_whitespace_and_media() {
    let media = ToolResultContentPart::File {
        uri: Some("data:image/png;base64,AQID".into()),
        data: None,
        mime: "image/png".into(),
        filename: None,
    };
    let norm_empty = normalize_tool_history(vec![
        Message::assistant(AssistantMessage::new(vec![
            AssistantContentPart::ToolCall(call_part("text", "text")),
            AssistantContentPart::ToolCall(call_part("content", "content")),
            AssistantContentPart::ToolCall(call_part("error", "error")),
            AssistantContentPart::ToolCall(call_part("mixed", "mixed")),
            AssistantContentPart::ToolCall(call_part("whitespace", "whitespace")),
        ])),
        result_msg("text", "text", ToolResultValue::text("")),
        result_msg("content", "content", ToolResultValue::content(vec![])),
        result_msg("error", "error", ToolResultValue::error("")),
        result_msg(
            "mixed",
            "mixed",
            ToolResultValue::content(vec![
                ToolResultContentPart::Text { text: "".into() },
                media.clone(),
            ]),
        ),
        result_msg("whitespace", "whitespace", ToolResultValue::text("   ")),
    ]);
    let results: Vec<&ToolResultValue> = norm_empty[1..]
        .iter()
        .map(|m| match m {
            Message::Tool(t) => &t.content[0].result,
            _ => panic!("expected tool"),
        })
        .collect();
    assert_eq!(results[0], &ToolResultValue::text("(no tool output)"));
    assert_eq!(results[1], &ToolResultValue::text("(no tool output)"));
    assert_eq!(results[2], &ToolResultValue::error("(no tool output)"));
    assert_eq!(results[3], &ToolResultValue::content(vec![media]));
    assert_eq!(results[4], &ToolResultValue::text("   "));
}

#[test]
fn tool_history_clears_stale_namespace_and_defers_system_updates() {
    let norm_ns = normalize_tool_history(vec![
        Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
            call_part("call_1", "lookup"),
        )])),
        Message::tool(
            ToolResultPart::new("call_1", "wrong", ToolResultValue::text("done"))
                .namespace("stale"),
        ),
    ]);
    let Message::Tool(t) = &norm_ns[1] else {
        panic!("expected tool");
    };
    assert_eq!(t.content[0].name, "lookup");
    assert_eq!(t.content[0].namespace, None);

    let calls = Message::assistant(AssistantMessage::new(vec![
        AssistantContentPart::ToolCall(call_part("first", "first")),
        AssistantContentPart::ToolCall(call_part("second", "second")),
    ]));
    let first = result_msg("first", "first", ToolResultValue::text("one"));
    let second = result_msg("second", "second", ToolResultValue::text("two"));
    let update = Message::system("First update.");
    let user = Message::user("Continue.");
    assert_eq!(
        normalize_tool_history(vec![
            calls.clone(),
            first.clone(),
            update.clone(),
            second.clone(),
            user.clone(),
        ]),
        vec![calls, first, second, update, user]
    );

    let idle = vec![
        Message::user("Start."),
        Message::assistant(AssistantMessage::new(vec![AssistantContentPart::Effort(
            EffortPart {
                effort: Some(ReasoningEffort::Low),
                previous: None,
            },
        )])),
    ];
    assert_eq!(normalize_tool_history(idle.clone()), idle);
}

#[test]
fn plan_tool_updates_all_combinations() {
    let read = def_tool("read", "read tool");
    let edit = def_tool("edit", "edit tool");
    let jira = def_tool("jira", "jira tool");
    let write = def_tool("write", "write tool");
    let read_v2 = def_tool("read", "read v2");

    let history = vec![
        Message::user("One."),
        Message::tools(ToolChanges::new().add([jira.clone()])),
        Message::user("Two."),
        Message::tools(ToolChanges::new().remove(["edit"])),
        Message::user("Three."),
        Message::tools(ToolChanges::new().add([write.clone()])),
        Message::user("Four."),
        Message::tools(ToolChanges::new().add([read_v2])),
    ];

    struct AllUpdatesProto;
    impl LanguageProtocol for AllUpdatesProto {
        fn id(&self) -> &'static str {
            "test"
        }
        fn path(&self) -> &'static str {
            "/test"
        }
        fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
            ALL_UPDATES
        }
        fn encode_request(&self, _: &TextRequest) -> crate::Result<Map<String, Value>> {
            Ok(Map::new())
        }
        fn decode_stream(
            &self,
            _: &TextRequest,
            _: crate::transport::ExecutedResponse,
        ) -> crate::EventStream {
            unreachable!()
        }
    }
    let proto = AllUpdatesProto;
    let run = |kinds: Option<&[ToolUpdateKind]>| {
        let model = model_with_updates(kinds);
        let req = TextRequest::messages(model, history.clone()).tools([read.clone(), edit.clone()]);
        let planned = plan_tool_updates(req, Some(&proto));
        let top: Vec<String> = planned.tools.iter().map(|t| t.name().to_owned()).collect();
        let kept: Vec<ToolChanges> = planned
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::System(s) => s.tools.clone(),
                _ => None,
            })
            .collect();
        (top, kept)
    };

    assert_eq!(run(None).0, vec!["read", "jira", "write"]);
    assert!(run(None).1.is_empty());
    assert_eq!(
        run(Some(&[ToolUpdateKind::Add])).0,
        vec!["read", "jira", "write"]
    );
    assert_eq!(
        run(Some(&[ToolUpdateKind::Add, ToolUpdateKind::Replace]))
            .1
            .len(),
        2
    );
    assert_eq!(
        run(Some(&[ToolUpdateKind::Remove, ToolUpdateKind::Replace]))
            .1
            .len(),
        1
    );
    assert_eq!(run(Some(ALL_UPDATES)).0, vec!["read", "edit"]);
    assert_eq!(run(Some(ALL_UPDATES)).1.len(), 4);
}

#[test]
fn plan_tool_updates_counts_namespace_redefinition_as_remove() {
    struct AllUpdatesProto;
    impl LanguageProtocol for AllUpdatesProto {
        fn id(&self) -> &'static str {
            "test"
        }
        fn path(&self) -> &'static str {
            "/test"
        }
        fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
            ALL_UPDATES
        }
        fn encode_request(&self, _: &TextRequest) -> crate::Result<Map<String, Value>> {
            Ok(Map::new())
        }
        fn decode_stream(
            &self,
            _: &TextRequest,
            _: crate::transport::ExecutedResponse,
        ) -> crate::EventStream {
            unreachable!()
        }
    }
    let proto = AllUpdatesProto;
    let read = def_tool("read", "read tool");
    let edit = def_tool("edit", "edit tool");
    let ns_full = ToolNamespace::new("jira", [read.clone(), edit]);
    let ns_less = ToolNamespace::new("jira", [read]);
    let req_ns_no_rm = TextRequest::messages(
        model_with_updates(Some(&[ToolUpdateKind::Add, ToolUpdateKind::Replace])),
        vec![
            Message::user("One."),
            Message::tools(ToolChanges::new().add([ns_less.clone()])),
        ],
    )
    .tools([ns_full.clone()]);
    assert!(
        plan_tool_updates(req_ns_no_rm, Some(&proto))
            .messages
            .iter()
            .all(|m| !matches!(m, Message::System(_)))
    );
    let req_ns_all = TextRequest::messages(
        model_with_updates(Some(ALL_UPDATES)),
        vec![
            Message::user("One."),
            Message::tools(ToolChanges::new().add([ns_less])),
        ],
    )
    .tools([ns_full]);
    assert!(
        plan_tool_updates(req_ns_all, Some(&proto))
            .messages
            .iter()
            .any(|m| matches!(m, Message::System(s) if s.tools.is_some()))
    );
}

#[test]
fn async_tools_keep_running_on_supporting_route_and_fold_elsewhere() {
    let weather_tool = def_tool("get_weather", "Slow weather lookup.").is_async(true);
    let weather_call = ToolCallPart::new("call_ed2f", "get_weather", json!({ "city": "Paris" }));
    let messages = vec![
        Message::user("Check weather for Paris."),
        Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
            weather_call,
        )])),
        Message::tool(
            ToolResultPart::new(
                "call_ed2f",
                "get_weather",
                ToolResultValue::text("Started."),
            )
            .running(true),
        ),
        Message::user("Also, what should I wear?"),
        Message::assistant_text("Layers. Still running."),
        Message::tool(ToolResultPart::new(
            "call_ed2f",
            "get_weather",
            ToolResultValue::json(json!({ "city": "Paris", "temperature_c": 22 })),
        )),
    ];

    let async_model =
        openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.test/v1")
            .api_key("test")
            .model_with(
                "gpt-6-luna",
                crate::provider::ModelDefinition::default().capabilities(Capabilities {
                    tools: Some(ToolCapabilities {
                        async_tools: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            )
            .unwrap();

    let req =
        TextRequest::messages(async_model.clone(), messages.clone()).tools([weather_tool.clone()]);
    assert!(async_tools_enabled(&req, true));
    let kept = apply_async_tools(&req, true);
    assert_eq!(kept.messages.len(), 6);
    if let ToolEntry::Tool(def) = &kept.tools[0] {
        assert_eq!(def.is_async, Some(true));
    }

    assert!(!async_tools_enabled(&req, false));
    let folded = apply_async_tools(&req, false);
    if let ToolEntry::Tool(def) = &folded.tools[0] {
        assert_eq!(def.is_async, None);
    }
    assert_eq!(folded.messages.len(), 5);
    let Message::Tool(tmsg) = &folded.messages[2] else {
        panic!("expected folded tool message");
    };
    assert_eq!(tmsg.content[0].running, None);
    assert_eq!(
        tmsg.content[0].result,
        ToolResultValue::json(json!({ "city": "Paris", "temperature_c": 22 }))
    );

    // Joins adjacent assistant messages separated by an emptied tool message.
    let join_msgs = vec![
        Message::user("Run."),
        Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
            call_part("c1", "get_weather"),
        )])),
        Message::tool(
            ToolResultPart::new("c1", "get_weather", ToolResultValue::text("Started."))
                .running(true),
        ),
        Message::assistant_text("Working..."),
        Message::tool(ToolResultPart::new(
            "c1",
            "get_weather",
            ToolResultValue::text("22C"),
        )),
        Message::assistant_text("Done!"),
    ];
    let folded_join = apply_async_tools(
        &TextRequest::messages(async_model, join_msgs).tools([weather_tool]),
        false,
    );
    assert_eq!(folded_join.messages.len(), 4);
    let Message::Assistant(joined) = &folded_join.messages[3] else {
        panic!("expected joined assistant message");
    };
    assert_eq!(
        joined.content,
        vec![
            AssistantContentPart::Text(TextPart::new("Working...")),
            AssistantContentPart::Text(TextPart::new("Done!")),
        ]
    );
}

// =============================================================================
// OpenAI Freeform (`packages/ai/test/openai-freeform.test.ts`)
// =============================================================================

#[test]
fn freeform_resolve_parse_and_stream_fragments() {
    let resolved = openai_freeform::resolve(&run_def(Some(Freeform::text())), ALL_FORMATS).unwrap();
    assert_eq!(resolved.field, "code");
    assert!(openai_freeform::resolve(&run_def(None), ALL_FORMATS).is_none());
    assert!(openai_freeform::resolve(&run_def(Some(Freeform::text())), &[]).is_none());

    let custom = CustomToolSpec {
        field: "code".into(),
        format: Freeform::text(),
        options: None,
    };

    for raw in ["say \"hi\"\n\tdone\\", "naïve 😀 \u{2028}", "\u{0000} }{ ]"] {
        let (parsed_input, header) = openai_freeform::parse(Some(&custom), raw);
        assert!(header.is_none());
        let val: Value = serde_json::from_str(&parsed_input).unwrap();
        assert_eq!(val, json!({ "code": raw }));
        assert_eq!(openai_freeform::to_raw(&custom, &val, None), raw);

        let mut fragments = openai_freeform::stream_start(Some(&custom), "");
        for ch in raw.chars() {
            fragments.push_str(&openai_freeform::stream_delta(&ch.to_string()));
        }
        fragments.push_str(openai_freeform::STREAM_END);
        assert_eq!(
            serde_json::from_str::<Value>(&fragments).unwrap(),
            json!({ "code": raw })
        );
    }
}

#[test]
fn freeform_multi_param_options_grammar_and_header_replay() {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": {
            "code": { "type": "string" },
            "timeout": { "type": "integer", "exclusiveMinimum": 0, "description": "How long to wait." },
            "background": { "type": "boolean" }
        },
        "required": ["code"]
    }))
    .unwrap();
    let def =
        ToolDefinition::new("execute", "Run JS", schema).freeform(Freeform::text().field("code"));
    let multi = openai_freeform::resolve(&def, ALL_FORMATS).unwrap();
    let grammar = multi.options.as_ref().unwrap().grammar.as_deref().unwrap();
    assert!(grammar.starts_with("start: ff_line ff_body | ff_plain\n"));
    let raw = "// @options: { \"background\" : true , \"timeout\" : 5000 }\nconsole.log(1)";
    let (parsed_input, header) = openai_freeform::parse(Some(&multi), raw);
    let val: Value = serde_json::from_str(&parsed_input).unwrap();
    assert_eq!(
        val,
        json!({ "background": true, "timeout": 5000, "code": "console.log(1)" })
    );
    assert_eq!(
        openai_freeform::to_raw(&multi, &val, header.as_deref()),
        raw
    );
    assert_eq!(
        openai_freeform::to_raw(&multi, &json!({ "code": "1 + 1" }), None),
        "1 + 1"
    );

    let mut custom_meta: NativeMetadata = BTreeMap::new();
    let mut inner = Map::new();
    inner.insert("itemId".into(), Value::String("ctc_1".into()));
    inner.insert("custom".into(), Value::Bool(true));
    custom_meta.insert("openai".into(), inner);
    assert!(openai_freeform::keeps_item_id(
        Some(&custom_meta),
        "openai",
        true
    ));
    assert!(!openai_freeform::keeps_item_id(
        Some(&custom_meta),
        "openai",
        false
    ));
}
#[test]
fn freeform_field_requires_single_property_without_field_and_allows_duplicate_required() {
    let multi = json!({
        "type": "object",
        "properties": {
            "code": { "type": "string" },
            "timeout": { "type": "integer" }
        },
        "required": ["code"]
    });
    assert_eq!(
        ToolDefinition::new("run", "Run", multi.clone())
            .freeform(Freeform::text())
            .freeform_field(),
        None
    );
    let err = Tool::raw("run", "Run", multi)
        .freeform(Freeform::text())
        .unwrap_err();
    assert_eq!(
        err.message(),
        "A freeform tool needs exactly one parameter, a required string"
    );

    let dup_required = json!({
        "type": "object",
        "properties": { "code": { "type": "string" } },
        "required": ["code", "code"]
    });
    assert_eq!(
        ToolDefinition::new("run", "Run", dup_required)
            .freeform(Freeform::text())
            .freeform_field()
            .as_deref(),
        Some("code")
    );

    let optional = json!({
        "type": "object",
        "properties": { "code": { "type": "string" } }
    });
    assert_eq!(
        ToolDefinition::new("run", "Run", optional)
            .freeform(Freeform::text())
            .freeform_field(),
        None
    );

    let non_string = json!({
        "type": "object",
        "properties": { "count": { "type": "integer" } },
        "required": ["count"]
    });
    assert_eq!(
        ToolDefinition::new("run", "Run", non_string)
            .freeform(Freeform::text())
            .freeform_field(),
        None
    );
}

#[test]
fn freeform_explicit_field_selection_and_serde() {
    let schema = json!({
        "type": "object",
        "properties": {
            "code": { "type": "string" },
            "path": { "type": "string" },
            "cwd": { "type": "string" },
            "timeout": { "type": "integer" }
        },
        "required": ["code", "path", "timeout"]
    });

    assert_eq!(
        ToolDefinition::new("run", "Run", schema.clone())
            .freeform(Freeform::text().field("code"))
            .freeform_field()
            .as_deref(),
        Some("code")
    );
    assert_eq!(
        ToolDefinition::new("run", "Run", schema.clone())
            .freeform(Freeform::regex(".*").field("path"))
            .freeform_field()
            .as_deref(),
        Some("path")
    );

    for bad in ["missing", "cwd", "timeout"] {
        let err = Tool::raw("run", "Run", schema.clone())
            .freeform(Freeform::lark("start: \"a\"").field(bad))
            .unwrap_err();
        assert_eq!(
            err.message(),
            format!("A freeform tool's `{bad}` parameter must be a required string")
        );
    }

    let cases = [
        (Freeform::text(), json!({ "type": "text" })),
        (
            Freeform::text().field("code"),
            json!({ "type": "text", "field": "code" }),
        ),
        (
            Freeform::regex("^a+$"),
            json!({ "type": "regex", "pattern": "^a+$" }),
        ),
        (
            Freeform::regex("^a+$").field("code"),
            json!({ "type": "regex", "pattern": "^a+$", "field": "code" }),
        ),
        (
            Freeform::lark("start: \"a\""),
            json!({ "type": "lark", "grammar": "start: \"a\"" }),
        ),
        (
            Freeform::lark("start: \"a\"").field("code"),
            json!({ "type": "lark", "grammar": "start: \"a\"", "field": "code" }),
        ),
    ];
    for (value, expected) in cases {
        let encoded = serde_json::to_value(&value).unwrap();
        assert_eq!(encoded, expected);
        let decoded: Freeform = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, value);
    }
    assert_eq!(Freeform::text().field_name(), None);
    assert_eq!(Freeform::text().field("code").field_name(), Some("code"));
}

#[test]
fn tool_result_file_part_uses_name_and_ignores_extra_filename() {
    let part = ToolResultContentPart::File {
        uri: Some("file:///tmp/report.pdf".into()),
        data: None,
        mime: "application/pdf".into(),
        filename: Some("report.pdf".into()),
    };
    let encoded = serde_json::to_value(&part).unwrap();
    assert_eq!(
        encoded,
        json!({
            "type": "file",
            "uri": "file:///tmp/report.pdf",
            "mime": "application/pdf",
            "name": "report.pdf"
        })
    );

    let from_name: ToolResultContentPart = serde_json::from_value(encoded).unwrap();
    assert_eq!(from_name, part);

    let with_extra_filename: ToolResultContentPart = serde_json::from_value(json!({
        "type": "file",
        "uri": "file:///tmp/a.pdf",
        "mime": "application/pdf",
        "name": "a.pdf",
        "filename": "b.pdf"
    }))
    .unwrap();
    assert_eq!(
        with_extra_filename,
        ToolResultContentPart::File {
            uri: Some("file:///tmp/a.pdf".into()),
            data: None,
            mime: "application/pdf".into(),
            filename: Some("a.pdf".into()),
        }
    );

    let unnamed = ToolResultContentPart::File {
        uri: Some("file:///tmp/report.pdf".into()),
        data: None,
        mime: "application/pdf".into(),
        filename: None,
    };
    let unnamed_json = serde_json::to_value(&unnamed).unwrap();
    assert!(unnamed_json.get("name").is_none());
    assert!(unnamed_json.get("filename").is_none());
}

#[tokio::test]
async fn tool_to_model_output_applies_to_typed_and_handler_tools() {
    let typed = Tool::typed::<WeatherInput>("weather", "Weather")
        .execute(|input, _ctx| async move { Ok(json!({ "city": input.city, "temp": 21 })) })
        .to_model_output(|id, input, output| {
            vec![ToolResultContentPart::Text {
                text: format!("{id}:{}:{}", input["city"], output["temp"]),
            }]
        });
    let res = ToolRuntime::dispatch(
        &[typed],
        &ToolCallPart::new("c1", "weather", json!({ "city": "Paris" })),
    )
    .await
    .unwrap();
    assert_eq!(res.result, ToolResultValue::text("c1:\"Paris\":21"));

    let overridden = Tool::typed::<WeatherInput>("weather_override", "Weather")
        .execute_with(|input, _ctx| async move { Ok(json!({ "city": input.city, "temp": 19 })) })
        .to_model_output(|_| vec![ToolResultContentPart::Text { text: "old".into() }])
        .build()
        .to_model_output(|_id, _input, output| {
            vec![ToolResultContentPart::Text {
                text: format!("new:{}", output["temp"]),
            }]
        });
    let res = ToolRuntime::dispatch(
        &[overridden],
        &ToolCallPart::new("c2", "weather_override", json!({ "city": "Lyon" })),
    )
    .await
    .unwrap();
    assert_eq!(res.result, ToolResultValue::text("new:19"));

    struct EchoHandler;
    impl crate::tool::ToolHandler for EchoHandler {
        type Input = WeatherInput;
        type Output = String;

        fn name(&self) -> &str {
            "echo_weather"
        }

        fn description(&self) -> &str {
            "Echoes city."
        }

        async fn execute(
            &self,
            input: Self::Input,
            _ctx: ToolExecuteContext,
        ) -> std::result::Result<Self::Output, ToolFailure> {
            if input.city == "fail" {
                return Err(ToolFailure::new("boom"));
            }
            Ok(input.city)
        }
    }

    let handler_tool = Tool::from_handler(EchoHandler).to_model_output(|id, input, output| {
        vec![ToolResultContentPart::Text {
            text: format!(
                "{id}:{}:{}",
                input["city"].as_str().unwrap(),
                output.as_str().unwrap()
            ),
        }]
    });
    let res = ToolRuntime::dispatch(
        std::slice::from_ref(&handler_tool),
        &ToolCallPart::new("c3", "echo_weather", json!({ "city": "Tokyo" })),
    )
    .await
    .unwrap();
    assert_eq!(res.result, ToolResultValue::text("c3:Tokyo:Tokyo"));

    let err_res = ToolRuntime::dispatch(
        &[handler_tool],
        &ToolCallPart::new("c4", "echo_weather", json!({ "city": "fail" })),
    )
    .await
    .unwrap();
    assert_eq!(err_res.result, ToolResultValue::error("boom"));
}

// =============================================================================
// Tool Schema Projection
// =============================================================================

#[test]
fn schema_sanitizers_normalize_gemini_and_moonshot() {
    let ms_in: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": {
            "linked": { "$ref": "#/$defs/Linked", "description": "drop" },
            "tuple": { "type": "array", "items": [{ "type": "string" }, { "type": "number" }] },
            "kind": { "enum": ["a", "b"] }
        }
    }))
    .unwrap();
    let ms = Value::Object(normalize_moonshot(&ms_in));
    assert_eq!(
        ms["properties"]["linked"],
        json!({ "$ref": "#/$defs/Linked" })
    );
    assert_eq!(ms["properties"]["kind"]["type"], "string");
    assert_eq!(
        ms["properties"]["tuple"]["items"],
        json!({ "anyOf": [{ "type": "string" }, { "type": "number" }] })
    );

    let gm_in: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "required": ["mode", "missing"],
        "properties": {
            "mode": { "enum": ["fast", "safe"] },
            "count": { "type": "integer", "minimum": 0, "exclusiveMinimum": true }
        }
    }))
    .unwrap();
    let gm = Value::Object(normalize_gemini(&gm_in));
    assert_eq!(gm["required"], json!(["mode"]));
    assert_eq!(gm["properties"]["count"]["exclusiveMinimum"], 0);
}
