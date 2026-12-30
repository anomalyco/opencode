//! In-place cassette replays for tool loops + full port of `packages/ai/test/loop.test.ts`
//! and `packages/ai/test/loop-steps.test.ts`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use opencode_ai::providers::openai_compatible;
use opencode_ai::schema::events::{
    StepStartEvent, TextDeltaEvent, TextEndEvent, TextStartEvent, ToolCallEvent,
    ToolInputErrorEvent,
};
use opencode_ai::schema::events::{UsageCost, UsageCostSource};
use opencode_ai::schema::options::{MaxTokensField, ToolCapabilities};
use opencode_ai::{
    AiError, AiErrorReason, Api, AssistantContentPart, AssistantMessage, Capabilities, Client,
    Compatibility, EventStream, FinishDetails, FinishEvent, FinishReason, LoopOptions, Message,
    Provider, ProviderProblem, StreamEvent, TextRequest, Tool, ToolCallPart, ToolChoice,
    ToolDefinition, ToolFailure, ToolResultContentPart, ToolResultValue, Usage,
};
use opencode_ai_replay::{CassetteTransport, ReplayOptions};
use schemars::JsonSchema as DeriveJsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

// =============================================================================
// Scripted Mock Language API Helper (mirrors TS TestLlm)
// =============================================================================

type StepScript = Vec<std::result::Result<StreamEvent, AiError>>;

#[derive(Clone, Default)]
struct ScriptedModel {
    steps: Arc<Mutex<VecDeque<StepScript>>>,
    always: Arc<Mutex<Option<Vec<StreamEvent>>>>,
    requests: Arc<Mutex<Vec<TextRequest>>>,
}

impl ScriptedModel {
    fn new() -> Self {
        Self::default()
    }

    fn push(&self, events: impl IntoIterator<Item = StreamEvent>) {
        self.steps
            .lock()
            .unwrap()
            .push_back(events.into_iter().map(Ok).collect());
    }

    fn push_raw(&self, items: StepScript) {
        self.steps.lock().unwrap().push_back(items);
    }

    fn set_always(&self, events: impl IntoIterator<Item = StreamEvent>) {
        *self.always.lock().unwrap() = Some(events.into_iter().collect());
    }

    fn requests(&self) -> Vec<TextRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn model(&self) -> opencode_ai::Model {
        let steps = self.steps.clone();
        let always = self.always.clone();
        let requests = self.requests.clone();
        let api = Api::custom_language("scripted", move |req| {
            requests.lock().unwrap().push(req);
            let script = steps
                .lock()
                .unwrap()
                .pop_front()
                .or_else(|| {
                    always
                        .lock()
                        .unwrap()
                        .clone()
                        .map(|v| v.into_iter().map(Ok).collect())
                })
                .expect("scripted step available");
            Ok(EventStream::new(futures_util::stream::iter(script)))
        });
        Provider::builder("fixture")
            .api(api)
            .build()
            .unwrap()
            .try_model("fictional-model")
            .unwrap()
    }
}

fn finish_ev(reason: FinishReason, usage: Option<Usage>) -> StreamEvent {
    StreamEvent::Finish(FinishEvent {
        finish: FinishDetails::new(reason),
        usage,
        message: None,
        native: None,
    })
}

fn text_events(id: &str, text: &str, usage: Option<Usage>) -> Vec<StreamEvent> {
    vec![
        StreamEvent::TextStart(TextStartEvent {
            id: id.into(),
            native: None,
        }),
        StreamEvent::TextDelta(TextDeltaEvent {
            id: id.into(),
            text: text.into(),
            native: None,
        }),
        StreamEvent::TextEnd(TextEndEvent {
            id: id.into(),
            text: None,
            native: None,
        }),
        finish_ev(FinishReason::Stop, usage),
    ]
}

fn tool_call_events(id: &str, name: &str, input: Value) -> Vec<StreamEvent> {
    vec![
        StreamEvent::ToolCall(ToolCallEvent {
            id: id.into(),
            name: name.into(),
            namespace: None,
            input,
            provider_executed: None,
            native: None,
        }),
        finish_ev(FinishReason::ToolCalls, None),
    ]
}

fn replay_client(cassette: &str) -> (Client, CassetteTransport) {
    let transport = CassetteTransport::load(cassette, ReplayOptions::default()).expect("loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    (client, transport)
}

#[derive(Debug, Deserialize, DeriveJsonSchema)]
#[serde(deny_unknown_fields)]
struct WeatherInput {
    city: String,
}

#[derive(Debug, Serialize, DeriveJsonSchema)]
struct WeatherOutput {
    temperature: i32,
    condition: String,
}

#[derive(Debug, Deserialize, DeriveJsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadFileInput {
    path: String,
}

fn read_file_tool() -> Tool {
    Tool::typed::<ReadFileInput>("read_file", "Read a file.").execute(|input, _ctx| async move {
        if input.path == "missing.txt" {
            return Err(ToolFailure::new(format!("No such file: {}", input.path)));
        }
        Ok("hello".to_owned())
    })
}

// =============================================================================
// In-Place TS Cassette Replays (Chat Completions Tool Loops & JSON Objects)
// =============================================================================

#[tokio::test]
async fn replays_deepinfra_tool_loop_end_to_end() {
    let (client, transport) = replay_client("deepinfra-chat/deepinfra-llama-3-3-70b-tool-loop");
    let model = openai_compatible::OpenAiCompatible::with_id(
        "deepinfra",
        "https://api.deepinfra.com/v1/openai",
    )
    .api_key("fixture")
    .model_with(
        "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        opencode_ai::provider::ModelDefinition::default().compatibility(Compatibility {
            max_tokens_field: Some(MaxTokensField::MaxTokens),
            require_reasoning: Some(true),
            ..Compatibility::default()
        }),
    )
    .unwrap();

    let weather = Tool::typed::<WeatherInput>("get_weather", "Get current weather for a city.")
        .output_schema::<WeatherOutput>()
        .execute(|_input, _ctx| async move {
            Ok(WeatherOutput {
                temperature: 22,
                condition: "sunny".into(),
            })
        });

    let req = TextRequest::prompt(model, "What is the weather in Paris?")
        .system("Use the get_weather tool exactly once. After the tool result, reply exactly: Paris is sunny.")
        .tools([weather])
        .max_tokens(80)
        .temperature(0.0);

    let collected = client
        .agent_loop(req)
        .options(LoopOptions::new())
        .await
        .unwrap()
        .collect_loop()
        .await
        .unwrap();

    assert_eq!(collected.steps.len(), 2);
    assert_eq!(collected.finish.reason, FinishReason::Stop);
    assert_eq!(collected.message.text().trim(), "Paris is sunny.");
    assert_eq!(collected.messages.len(), 3); // assistant, tool, assistant
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_cerebras_tool_loop_end_to_end() {
    let (client, transport) = replay_client("cerebras-chat/cerebras-gpt-oss-120b-tool-loop");
    let model =
        openai_compatible::OpenAiCompatible::with_id("cerebras", "https://api.cerebras.ai/v1")
            .api_key("fixture")
            .model("gpt-oss-120b");

    let weather = Tool::typed::<WeatherInput>("get_weather", "Get current weather for a city.")
        .output_schema::<WeatherOutput>()
        .execute(|_input, _ctx| async move {
            Ok(WeatherOutput {
                temperature: 22,
                condition: "sunny".into(),
            })
        });

    let req = TextRequest::prompt(model, "What is the weather in Paris?")
        .system("Use the get_weather tool exactly once. After the tool result, reply exactly: Paris is sunny.")
        .tools([weather])
        .max_tokens(512);

    let collected = client
        .agent_loop(req)
        .options(LoopOptions::new())
        .await
        .unwrap()
        .collect_loop()
        .await
        .unwrap();

    assert_eq!(collected.steps.len(), 2);
    assert_eq!(collected.finish.reason, FinishReason::Stop);
    assert_eq!(collected.message.text().trim(), "Paris is sunny.");
    assert!(
        collected
            .usage
            .as_ref()
            .and_then(|u| u.input_tokens)
            .unwrap_or(0)
            > 0
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_gemini_parallel_tool_signatures_through_ai_loop() {
    let (client, transport) =
        replay_client("openai-compatible-chat/gemini-parallel-tool-signatures");
    let model = openai_compatible::OpenAiCompatible::with_id(
        "google",
        "https://generativelanguage.googleapis.com/v1beta/openai",
    )
    .api_key("fixture")
    .model("gemini-3.8-flash");

    let weather = Tool::typed::<WeatherInput>("get_weather", "Get current weather for a city.")
        .output_schema::<WeatherOutput>()
        .execute(|input, _ctx| async move {
            if input.city == "Paris" {
                Ok(WeatherOutput {
                    temperature: 22,
                    condition: "sunny".into(),
                })
            } else {
                Ok(WeatherOutput {
                    temperature: 0,
                    condition: "unknown".into(),
                })
            }
        });

    let req = TextRequest::prompt(model, "What is the weather in Paris and in Tokyo?")
        .system("Call get_weather for every requested city in parallel, then answer in one short sentence.")
        .tools([weather]);

    let collected = client
        .agent_loop(req)
        .options(LoopOptions::new())
        .collect()
        .await
        .unwrap();

    assert_eq!(collected.steps.len(), 2);
    assert_eq!(collected.finish.reason, FinishReason::Stop);
    assert!(collected.message.text().contains("Paris"));
    assert!(collected.message.text().contains("Tokyo"));
    assert_eq!(collected.messages.len(), 4); // assistant, tool(Paris), tool(Tokyo), assistant
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_groq_parallel_tool_calls_with_native_passthrough() {
    let (client, transport) = replay_client("groq-chat/continues-qwen-parallel-tool-calls");
    let model =
        openai_compatible::OpenAiCompatible::with_id("groq", "https://api.groq.com/openai/v1")
            .api_key("fixture")
            .model_with(
                "qwen/qwen3.6-27b",
                opencode_ai::provider::ModelDefinition::default().capabilities(Capabilities {
                    tools: Some(ToolCapabilities {
                        strict: Some(false),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            )
            .unwrap();

    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string", "enum": ["Paris", "London"] } },
        "required": ["city"],
        "additionalProperties": false
    }))
    .unwrap();
    let lookup = Tool::raw(
        "lookup_weather",
        "Look up the current weather for a city",
        schema,
    );

    let first_req = TextRequest::prompt(
        model.clone(),
        "Look up the current weather in Paris and London. Call lookup_weather once for each city in the same response before answering. After receiving all results, report each city's weather in one short sentence.",
    )
    .tools([lookup.clone()])
    .tool_choice(ToolChoice::required())
    .max_tokens(1536)
    .reasoning(opencode_ai::ReasoningEffort::None)
    .native(opencode_ai::providers::openai::OpenAiChatOptions::new().parallel_tool_calls(true))
    .http(opencode_ai::HttpOptions::default().body(json!({ "reasoning_format": "parsed" })));

    let first = client.generate(first_req).await.unwrap();
    let calls = first.message.tool_calls();
    assert_eq!(calls.len(), 2);

    let mut history = vec![
        Message::user(
            "Look up the current weather in Paris and London. Call lookup_weather once for each city in the same response before answering. After receiving all results, report each city's weather in one short sentence.",
        ),
        Message::assistant(first.message.clone()),
    ];
    for call in calls {
        history.push(Message::tool(opencode_ai::ToolResultPart::new(
            &call.id,
            &call.name,
            ToolResultValue::json(json!({ "condition": "sunny", "temperature": "18C" })),
        )));
    }

    let second = client
        .generate(
            TextRequest::messages(model, history)
                .tools([lookup])
                .tool_choice(ToolChoice::none())
                .max_tokens(1536)
                .reasoning(opencode_ai::ReasoningEffort::None)
                .native(
                    opencode_ai::providers::openai::OpenAiChatOptions::new()
                        .parallel_tool_calls(true),
                )
                .http(
                    opencode_ai::HttpOptions::default()
                        .body(json!({ "reasoning_format": "parsed" })),
                ),
        )
        .await
        .unwrap();
    assert_eq!(second.finish.reason, FinishReason::Stop);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_togetherai_streams_tool_call_with_typed_tool() {
    let (client, transport) = replay_client("openai-compatible-chat/togetherai-streams-tool-call");
    let model =
        openai_compatible::OpenAiCompatible::with_id("togetherai", "https://api.together.xyz/v1")
            .api_key("fixture")
            .model("meta-llama/Llama-3.3-70B-Instruct-Turbo");

    let weather =
        Tool::typed::<WeatherInput>("get_weather", "Get current weather for a city.").build();
    let req = TextRequest::prompt(model, "Call get_weather with city exactly Paris.")
        .system("Call tools exactly as requested.")
        .tools([weather])
        .tool_choice(ToolChoice::tool("get_weather"))
        .max_tokens(80)
        .temperature(0.0);

    let res = client.generate(req).await.unwrap();
    assert_eq!(res.finish.reason, FinishReason::ToolCalls);
    assert_eq!(res.message.tool_calls()[0].input["city"], "Paris");
    transport.assert_exhausted();
}

// =============================================================================
// Port of `packages/ai/test/loop.test.ts`
// =============================================================================

#[tokio::test]
async fn loop_runs_tool_calls_and_sends_full_assistant_turn_back() {
    let script = ScriptedModel::new();
    script.push(vec![
        StreamEvent::TextStart(TextStartEvent {
            id: "text-1".into(),
            native: None,
        }),
        StreamEvent::TextDelta(TextDeltaEvent {
            id: "text-1".into(),
            text: "Reading.".into(),
            native: None,
        }),
        StreamEvent::TextEnd(TextEndEvent {
            id: "text-1".into(),
            text: None,
            native: None,
        }),
        StreamEvent::ToolCall(ToolCallEvent {
            id: "call-1".into(),
            name: "read_file".into(),
            namespace: None,
            input: json!({ "path": "a.txt" }),
            provider_executed: None,
            native: None,
        }),
        finish_ev(FinishReason::ToolCalls, None),
    ]);
    script.push(text_events("text-2", "The file says hello.", None));

    let client = Client::default_http();
    let stream = client
        .agent_loop(TextRequest::prompt(script.model(), "Read the file.").tools([read_file_tool()]))
        .options(LoopOptions::new())
        .await
        .unwrap();

    let events: Vec<StreamEvent> = stream.map(|r| r.unwrap()).collect().await;
    let requests = script.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].tools.len(), 1);
    assert_eq!(requests[0].tools[0].name(), "read_file");
    assert_eq!(requests[1].messages.len(), 3);
    assert!(matches!(requests[1].messages[0], Message::User(_)));
    assert!(matches!(requests[1].messages[1], Message::Assistant(_)));
    assert!(matches!(requests[1].messages[2], Message::Tool(_)));

    let tool_results: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ToolResult(tr) => Some(tr),
            _ => None,
        })
        .collect();
    assert_eq!(tool_results.len(), 1);
    assert_eq!(tool_results[0].id, "call-1");
    assert_eq!(tool_results[0].result, ToolResultValue::text("hello"));

    let step_starts: Vec<usize> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::StepStart(s) => Some(s.index),
            _ => None,
        })
        .collect();
    let step_finishes: Vec<usize> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::StepFinish(s) => Some(s.index),
            _ => None,
        })
        .collect();
    assert_eq!(step_starts, vec![0, 1]);
    assert_eq!(step_finishes, vec![0, 1]);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::Finish(_)))
            .count(),
        1
    );
    assert!(matches!(events.last(), Some(StreamEvent::Finish(_))));
}

#[tokio::test]
async fn loop_ends_with_one_finish_summing_usage_across_steps() {
    let script = ScriptedModel::new();
    script.push(vec![
        StreamEvent::ToolCall(ToolCallEvent {
            id: "call-1".into(),
            name: "read_file".into(),
            namespace: None,
            input: json!({ "path": "a.txt" }),
            provider_executed: None,
            native: None,
        }),
        finish_ev(
            FinishReason::ToolCalls,
            Some(Usage {
                input_tokens: Some(10),
                output_tokens: Some(4),
                context_tokens: Some(10),
                cost: Some(UsageCost {
                    usd: 0.5,
                    source: UsageCostSource::Provider,
                }),
                ..Default::default()
            }),
        ),
    ]);
    script.push(text_events(
        "text-1",
        "Done.",
        Some(Usage {
            input_tokens: Some(20),
            output_tokens: Some(6),
            context_tokens: Some(20),
            ..Default::default()
        }),
    ));

    let client = Client::default_http();
    let events: Vec<StreamEvent> = client
        .agent_loop(TextRequest::prompt(script.model(), "Read the file.").tools([read_file_tool()]))
        .options(LoopOptions::new())
        .await
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
        .await;

    let step_inputs: Vec<Option<u64>> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::StepFinish(sf) => Some(sf.usage.as_ref().and_then(|u| u.input_tokens)),
            _ => None,
        })
        .collect();
    assert_eq!(step_inputs, vec![Some(10), Some(20)]);

    let Some(StreamEvent::Finish(finish)) = events.last() else {
        panic!("expected terminal finish");
    };
    assert_eq!(finish.finish.reason, FinishReason::Stop);
    let usage = finish.usage.as_ref().unwrap();
    assert_eq!(usage.input_tokens, Some(30));
    assert_eq!(usage.output_tokens, Some(10));
    assert_eq!(usage.context_tokens, Some(20));
    assert_eq!(
        usage.cost,
        Some(UsageCost {
            usd: 0.5,
            source: UsageCostSource::Provider
        })
    );
}

#[tokio::test]
async fn loop_sends_failing_tool_back_as_error_result() {
    let script = ScriptedModel::new();
    script.push(tool_call_events(
        "call-1",
        "read_file",
        json!({ "path": "missing.txt" }),
    ));
    script.push(text_events("text-1", "That file does not exist.", None));

    let client = Client::default_http();
    let collected = client
        .agent_loop(
            TextRequest::prompt(script.model(), "Read missing.txt").tools([read_file_tool()]),
        )
        .options(LoopOptions::new())
        .await
        .unwrap()
        .collect_loop()
        .await
        .unwrap();

    assert_eq!(collected.message.text(), "That file does not exist.");
    let requests = script.requests();
    let Message::Tool(tool_msg) = &requests[1].messages[2] else {
        panic!("expected tool message");
    };
    assert_eq!(
        tool_msg.content[0].result,
        ToolResultValue::error("No such file: missing.txt")
    );
}

#[tokio::test]
async fn loop_projects_to_model_output_and_fails_on_invalid_output_schema() {
    #[derive(Clone, Deserialize, DeriveJsonSchema)]
    struct AddInput {
        a: i32,
        b: i32,
    }

    let add = Tool::typed::<AddInput>("add", "Add two numbers.")
        .output_schema::<i32>()
        .execute_with(|input, _ctx| async move { Ok(input.a + input.b) })
        .output_validator(|val| {
            if *val < 0 {
                Err(AiError::invalid_output(
                    "tool-runtime",
                    "must be non-negative",
                    None,
                ))
            } else {
                Ok(())
            }
        })
        .to_model_output(|m| {
            vec![ToolResultContentPart::Text {
                text: format!("sum={}", m.output),
            }]
        })
        .build();

    let script = ScriptedModel::new();
    script.push(tool_call_events("call-1", "add", json!({ "a": 2, "b": 3 })));
    script.push(text_events("text-1", "Done.", None));

    let client = Client::default_http();
    let collected = client
        .agent_loop(TextRequest::prompt(script.model(), "Add.").tools([add.clone()]))
        .options(LoopOptions::new())
        .await
        .unwrap()
        .collect_loop()
        .await
        .unwrap();
    let Message::Tool(tmsg) = &collected.messages[1] else {
        panic!("expected tool message");
    };
    assert_eq!(tmsg.content[0].result, ToolResultValue::text("sum=5"));

    // Now trigger output validator failure -> must fail loop with InvalidOutput (not retryable)
    // and never reach the second model step.
    script.push(tool_call_events(
        "call-2",
        "add",
        json!({ "a": -5, "b": 1 }),
    ));
    script.push(text_events("text-2", "Unreachable", None));
    let err = client
        .agent_loop(TextRequest::prompt(script.model(), "Add.").tools([add]))
        .options(LoopOptions::new())
        .await
        .unwrap()
        .collect_loop()
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    assert!(
        err.message()
            .contains("Tool add returned a value that doesn't match its output schema")
    );
    assert!(!err.is_retryable());
    assert_eq!(script.requests().len(), 3);
}

#[tokio::test]
async fn loop_stops_when_until_returns_true_without_running_tools() {
    let script = ScriptedModel::new();
    script.set_always(tool_call_events(
        "call-1",
        "read_file",
        json!({ "path": "a.txt" }),
    ));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen.clone();

    let client = Client::default_http();
    let events: Vec<StreamEvent> = client
        .agent_loop(TextRequest::prompt(script.model(), "Read.").tools([read_file_tool()]))
        .options(LoopOptions::new().until(move |state| {
            seen_clone.lock().unwrap().push(state.steps.len());
            state.steps.len() >= 2
        }))
        .await
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
        .await;

    assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
    assert_eq!(script.requests().len(), 2);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::ToolResult(_)))
            .count(),
        1
    );
    assert!(matches!(events.last(), Some(StreamEvent::Finish(_))));
}

#[tokio::test]
async fn loop_sends_unparseable_tool_input_back_as_error_and_continues() {
    let script = ScriptedModel::new();
    script.push(vec![
        StreamEvent::ToolInputError(ToolInputErrorEvent {
            id: "call-1".into(),
            name: "read_file".into(),
            namespace: None,
            raw: "{\"path\": \"a.txt\"".into(),
        }),
        finish_ev(FinishReason::ToolCalls, None),
    ]);
    script.push(tool_call_events(
        "call-2",
        "read_file",
        json!({ "path": "a.txt" }),
    ));
    script.push(text_events("text-1", "The file says hello.", None));

    let client = Client::default_http();
    let collected = client
        .agent_loop(TextRequest::prompt(script.model(), "Read.").tools([read_file_tool()]))
        .options(LoopOptions::new())
        .await
        .unwrap()
        .collect_loop()
        .await
        .unwrap();

    let requests = script.requests();
    assert_eq!(requests.len(), 3);
    let expected_err = ToolResultValue::error(
        "Invalid tool arguments: the input is not valid JSON. Received: {\"path\": \"a.txt\"",
    );
    let Message::Assistant(asst) = &requests[1].messages[1] else {
        panic!("expected assistant");
    };
    assert_eq!(asst.tool_calls()[0].id, "call-1");
    assert_eq!(asst.tool_calls()[0].input, json!({}));
    let Message::Tool(tmsg) = &requests[1].messages[2] else {
        panic!("expected tool");
    };
    assert_eq!(tmsg.content[0].result, expected_err);
    // `collect` also preserves the replayed call for invalid input in `messages`.
    assert_eq!(collected.messages[0], requests[1].messages[1]);
    assert_eq!(collected.messages[1], requests[1].messages[2]);
}

#[tokio::test]
async fn loop_stops_at_length_without_running_tool_calls() {
    let script = ScriptedModel::new();
    script.push(vec![
        StreamEvent::ToolCall(ToolCallEvent {
            id: "call-1".into(),
            name: "read_file".into(),
            namespace: None,
            input: json!({ "path": "a.txt" }),
            provider_executed: None,
            native: None,
        }),
        StreamEvent::ToolInputError(ToolInputErrorEvent {
            id: "call-2".into(),
            name: "read_file".into(),
            namespace: None,
            raw: "{\"path\": \"b".into(),
        }),
        finish_ev(FinishReason::Length, None),
    ]);

    let client = Client::default_http();
    let events: Vec<StreamEvent> = client
        .agent_loop(TextRequest::prompt(script.model(), "Read.").tools([read_file_tool()]))
        .options(LoopOptions::new())
        .await
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
        .await;

    assert_eq!(script.requests().len(), 1);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::ToolResult(_)))
            .count(),
        0
    );
    let Some(StreamEvent::Finish(f)) = events.last() else {
        panic!("expected finish");
    };
    assert_eq!(f.finish.reason, FinishReason::Length);
}

#[tokio::test]
async fn loop_stops_at_content_filter_and_unknown_without_running_tool_calls() {
    for reason in [FinishReason::ContentFilter, FinishReason::Unknown] {
        let script = ScriptedModel::new();
        script.push(vec![
            StreamEvent::ToolCall(ToolCallEvent {
                id: "call-1".into(),
                name: "read_file".into(),
                namespace: None,
                input: json!({ "path": "a.txt" }),
                provider_executed: None,
                native: None,
            }),
            finish_ev(reason, None),
        ]);

        let client = Client::default_http();
        let events: Vec<StreamEvent> = client
            .agent_loop(TextRequest::prompt(script.model(), "Read.").tools([read_file_tool()]))
            .options(LoopOptions::new())
            .await
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
            .await;

        assert_eq!(script.requests().len(), 1);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, StreamEvent::ToolResult(_)))
                .count(),
            0
        );
        let Some(StreamEvent::Finish(f)) = events.last() else {
            panic!("expected finish");
        };
        assert_eq!(f.finish.reason, reason);
    }
}

#[tokio::test]
async fn loop_forces_caller_tool_choice_on_first_step_only() {
    let script = ScriptedModel::new();
    script.push(tool_call_events(
        "call-1",
        "read_file",
        json!({ "path": "a.txt" }),
    ));
    script.push(text_events("text-1", "Done.", None));

    let client = Client::default_http();
    let _ = client
        .agent_loop(
            TextRequest::prompt(script.model(), "Read.")
                .tools([read_file_tool()])
                .tool_choice(ToolChoice::required().disable_parallel_tool_use(true)),
        )
        .options(LoopOptions::new())
        .await
        .unwrap()
        .collect_loop()
        .await
        .unwrap();

    let requests = script.requests();
    assert_eq!(
        requests[0].tool_choice,
        Some(ToolChoice::Required {
            disable_parallel_tool_use: Some(true)
        })
    );
    assert_eq!(
        requests[1].tool_choice,
        Some(ToolChoice::Auto {
            disable_parallel_tool_use: Some(true)
        })
    );
}

#[tokio::test]
async fn loop_fails_without_running_tools_when_step_stream_fails() {
    let script = ScriptedModel::new();
    script.push_raw(vec![
        Ok(StreamEvent::StepStart(StepStartEvent { index: 0 })),
        Ok(StreamEvent::ToolCall(ToolCallEvent {
            id: "call-1".into(),
            name: "read_file".into(),
            namespace: None,
            input: json!({ "path": "a.txt" }),
            provider_executed: None,
            native: None,
        })),
        Err(AiError::new(
            AiErrorReason::Provider {
                problem: ProviderProblem::Internal,
                retry_after: None,
            },
            "Overloaded",
        )),
    ]);

    let client = Client::default_http();
    let err = client
        .agent_loop(TextRequest::prompt(script.model(), "Read.").tools([read_file_tool()]))
        .options(LoopOptions::new())
        .await
        .unwrap()
        .collect_loop()
        .await
        .unwrap_err();

    assert_eq!(script.requests().len(), 1);
    assert_eq!(err.message(), "Overloaded");
    assert_eq!(err.partial().map(|p| p.text.as_str()), Some(""));
}

#[tokio::test]
async fn loop_preserves_tool_order_and_rejects_duplicates() {
    let script = ScriptedModel::new();
    script.push(text_events("text-1", "Done.", None));

    let hosted = ToolDefinition::new("hosted", "Hosted.", Map::new());
    let search = Tool::typed::<WeatherInput>("search", "Search.").build();

    let client = Client::default_http();
    let _ = client
        .generate(
            TextRequest::prompt(script.model(), "Hi.")
                .tool(hosted)
                .tool(read_file_tool())
                .tool(search),
        )
        .await
        .unwrap();

    let reqs = script.requests();
    let names: Vec<&str> = reqs[0].tools.iter().map(|t| t.name()).collect();
    assert_eq!(names, vec!["hosted", "read_file", "search"]);

    let dup_err = client
        .agent_loop(
            TextRequest::prompt(script.model(), "Hi.").tools([read_file_tool(), read_file_tool()]),
        )
        .options(LoopOptions::new())
        .await
        .err()
        .expect("duplicate should fail");
    assert!(matches!(
        dup_err.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    assert_eq!(dup_err.message(), "Duplicate tool name: read_file");
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn collect_folds_single_stream_and_rejects_missing_finish() {
    let script = ScriptedModel::new();
    let usage = Some(Usage {
        input_tokens: Some(7),
        ..Default::default()
    });
    script.push(text_events("text-1", "Hello.", usage.clone()));

    let client = Client::default_http();
    let events: Vec<StreamEvent> = client
        .stream(TextRequest::prompt(script.model(), "Say hello."))
        .await
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
        .await;
    let Some(StreamEvent::Finish(f)) = events.last() else {
        panic!("expected finish");
    };
    assert_eq!(f.message.as_ref().unwrap().text(), "Hello.");
    assert_eq!(f.usage.as_ref().unwrap().input_tokens, Some(7));

    script.push(text_events("text-1", "Hello.", usage));
    let collected = client
        .stream(TextRequest::prompt(script.model(), "Say hello."))
        .await
        .unwrap()
        .collect_loop()
        .await
        .unwrap();
    assert_eq!(collected.message.text(), "Hello.");
    assert_eq!(collected.steps.len(), 1);
    assert_eq!(collected.messages.len(), 1);
    assert_eq!(collected.usage.as_ref().unwrap().input_tokens, Some(7));
    assert_eq!(collected.finish.reason, FinishReason::Stop);

    // Stream without finish fails with ProviderProblem::IncompleteStream.
    let no_finish = EventStream::new(futures_util::stream::iter(vec![Ok(
        StreamEvent::StepStart(StepStartEvent { index: 0 }),
    )]));
    let err = no_finish.collect_loop().await.unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
}

#[tokio::test]
async fn openai_chat_encodes_and_streams_freeform_custom_tools() {
    use bytes::Bytes;
    use opencode_ai::Freeform;
    use opencode_ai::schema::options::FreeformFormat;
    use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
    use std::collections::BTreeMap;

    let ff_model =
        openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.test/v1")
            .api_key("test")
            .model_with(
                "gpt-5.4",
                opencode_ai::provider::ModelDefinition::default().capabilities(Capabilities {
                    tools: Some(ToolCapabilities {
                        freeform: Some(vec![
                            FreeformFormat::Text,
                            FreeformFormat::Lark,
                            FreeformFormat::Regex,
                        ]),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            )
            .unwrap();

    #[allow(dead_code)]
    #[derive(Deserialize, DeriveJsonSchema)]
    struct CodeIn {
        code: String,
    }
    let calc = Tool::typed::<CodeIn>("run", "Run code")
        .freeform(Freeform::regex("ZZ[0-9]{3}"))
        .unwrap()
        .build();
    let compiled = Client::default_http()
        .compile_request(
            &TextRequest::prompt(ff_model.clone(), "Run it.")
                .tools([calc.clone()])
                .tool_choice(ToolChoice::tool("run")),
        )
        .unwrap();
    assert_eq!(compiled.body["tools"][0]["type"], "custom");
    assert_eq!(
        compiled.body["tool_choice"],
        json!({ "type": "custom", "custom": { "name": "run" } })
    );

    struct CustomDeltaTransport;
    impl Transport for CustomDeltaTransport {
        fn send(&self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            Box::pin(async {
                let sse = [
                    json!({
                        "id": "c1",
                        "choices": [{ "index": 0, "delta": { "tool_calls": [{ "index": 0, "id": "call_9", "type": "custom", "custom": { "name": "run", "input": "12" } }] } }]
                    }),
                    json!({
                        "id": "c1",
                        "choices": [{ "index": 0, "delta": { "tool_calls": [{ "index": 0, "custom": { "input": "*7" } }] } }]
                    }),
                    json!({
                        "id": "c1",
                        "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }]
                    }),
                ]
                .iter()
                .map(|c| format!("data: {}\n\n", serde_json::to_string(c).unwrap()))
                .collect::<String>()
                    + "data: [DONE]\n\n";
                let mut headers = BTreeMap::new();
                headers.insert("content-type".into(), "text/event-stream".into());
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(futures_util::stream::iter(vec![Ok(Bytes::from(sse))])),
                })
            })
        }
    }
    let mock_client = Client::builder()
        .transport(Arc::new(CustomDeltaTransport))
        .build()
        .unwrap();
    let res = mock_client
        .generate(TextRequest::prompt(ff_model, "Compute").tools([calc]))
        .await
        .unwrap();
    assert_eq!(res.message.tool_calls()[0].input, json!({ "code": "12*7" }));
}

#[test]
fn inline_tool_updates_fold_into_top_level_tools_on_openai_chat() {
    use opencode_ai::{SystemMessage, SystemPart, ToolChanges};

    let chat = openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.test/v1")
        .api_key("test")
        .model("gpt-4.1-mini");
    let read_def = ToolDefinition::new("read", "read", Map::new());
    let write_def = ToolDefinition::new("write", "write", Map::new());
    let compiled = Client::default_http()
        .compile_request(
            &TextRequest::messages(
                chat,
                vec![
                    Message::user("One."),
                    Message::System(SystemMessage {
                        content: vec![SystemPart::new("Note.")],
                        effort: None,
                        tools: Some(ToolChanges::new().add([write_def])),
                    }),
                ],
            )
            .tools([read_def]),
        )
        .unwrap();
    assert_eq!(compiled.body["tools"].as_array().unwrap().len(), 2);
    let rendered = serde_json::to_string(&compiled.body["messages"]).unwrap();
    assert!(rendered.contains("Note."), "expected Note. in {rendered}");
}

#[test]
fn tool_schema_projection_selects_sanitizer_by_model_and_compatibility() {
    use opencode_ai::schema::options::ToolSchemaSanitizer;

    let client = Client::default_http();
    let orig: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "required": ["mode", "missing"],
        "properties": { "mode": { "enum": ["fast", "safe"] } }
    }))
    .unwrap();

    let gemini_model =
        openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.test/v1")
            .api_key("test")
            .model("google/Gemini-3.8-Flash");
    let g_body = client
        .compile_request(
            &TextRequest::prompt(gemini_model, "Go").tools([ToolDefinition::new(
                "lookup",
                "Lookup",
                orig.clone(),
            )]),
        )
        .unwrap();
    assert_eq!(
        g_body.body["tools"][0]["function"]["parameters"]["required"],
        json!(["mode"])
    );

    let kimi_model =
        openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.test/v1")
            .api_key("test")
            .model_with(
                "my-endpoint",
                opencode_ai::provider::ModelDefinition::default().compatibility(Compatibility {
                    sanitizer: Some(ToolSchemaSanitizer::Moonshot),
                    ..Default::default()
                }),
            )
            .unwrap();
    let k_body = client
        .compile_request(
            &TextRequest::prompt(kimi_model, "Go")
                .tools([ToolDefinition::new("lookup", "Lookup", orig)]),
        )
        .unwrap();
    assert_eq!(
        k_body.body["tools"][0]["function"]["parameters"]["properties"]["mode"]["type"],
        "string"
    );
}

#[test]
fn empty_tool_choice_and_file_uri_validation() {
    use opencode_ai::{MediaAsset, MediaPart, UserContentPart};

    let client = Client::default_http();
    let chat = openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.test/v1")
        .api_key("test")
        .model("gpt-4.1-mini");

    let omit = client
        .compile_request(
            &TextRequest::prompt(chat.clone(), "Hi").tool_choice(ToolChoice::required()),
        )
        .unwrap();
    assert!(omit.body.get("tool_choice").is_none());

    let missing_choice = client
        .compile_request(
            &TextRequest::prompt(chat.clone(), "Hi").tool_choice(ToolChoice::tool("missing")),
        )
        .unwrap_err();
    assert!(matches!(
        missing_choice.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    let bad_file = client
        .compile_request(&TextRequest::prompt_parts(
            chat,
            [UserContentPart::Media(MediaPart::new(
                MediaAsset::from_url("file:///etc/passwd").media_type("image/png"),
            ))],
        ))
        .unwrap_err();
    assert!(matches!(
        bad_file.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
}

#[test]
fn historical_tool_inputs_replay_verbatim() {
    use opencode_ai::ToolResultPart;

    let chat = openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.test/v1")
        .api_key("test")
        .model("gpt-4.1-mini");
    let hist = Client::default_http()
        .compile_request(&TextRequest::messages(
            chat,
            vec![
                Message::assistant(AssistantMessage::new(vec![AssistantContentPart::ToolCall(
                    ToolCallPart::new("c1", "lookup", Value::Null),
                )])),
                Message::tool(ToolResultPart::new(
                    "c1",
                    "lookup",
                    ToolResultValue::error("err"),
                )),
            ],
        ))
        .unwrap();
    assert_eq!(
        hist.body["messages"][0]["tool_calls"][0]["function"]["arguments"],
        "null"
    );
}

#[test]
fn duplicate_tools_fail_eagerly_and_allow_tool_and_namespace_sharing_name() {
    use opencode_ai::ToolNamespace;

    let model =
        openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.test/v1")
            .api_key("test")
            .model("gpt-4.1-mini");

    let dup = TextRequest::prompt(model.clone(), "Hi.").tools([read_file_tool(), read_file_tool()]);
    let err = dup.validate().unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert_eq!(err.message(), "Duplicate tool name: read_file");

    let ns_dup = TextRequest::prompt(model.clone(), "Hi.").tools([ToolNamespace::new(
        "crm",
        [
            ToolDefinition::new("lookup", "first", Map::new()),
            ToolDefinition::new("lookup", "second", Map::new()),
        ],
    )]);
    let nested_err = ns_dup.validate().unwrap_err();
    assert!(matches!(
        nested_err.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    assert_eq!(nested_err.message(), "Duplicate tool name: crm.lookup");

    // A top-level tool and a namespace may share a name.
    let shared = TextRequest::prompt(model, "Hi.")
        .tool(ToolDefinition::new("crm", "Top-level CRM tool", Map::new()))
        .tool(ToolNamespace::new(
            "crm",
            [ToolDefinition::new("lookup", "lookup", Map::new())],
        ));
    assert!(shared.validate().is_ok());
    assert_eq!(shared.tools.len(), 2);
}

#[test]
fn provider_builder_rejects_same_kind_and_cross_kind_duplicate_api_names() {
    let same_kind = Provider::builder("dup")
        .api(opencode_ai::apis::chat_completions())
        .api(opencode_ai::apis::chat_completions())
        .build()
        .unwrap_err();
    assert!(matches!(
        same_kind.reason(),
        AiErrorReason::ProviderConfiguration { provider, .. } if provider == "dup"
    ));
    assert_eq!(
        same_kind.message(),
        "dup defines duplicate API name \"chat-completions\""
    );

    // Cross-kind duplicate (Language + Embedding sharing the same API name).
    let embed_api = opencode_ai::apis::openai_embeddings();
    let lang_same_name = Api::custom_language(embed_api.name(), |_req| {
        Ok(EventStream::new(futures_util::stream::empty()))
    });
    let cross_kind = Provider::builder("dup")
        .api(lang_same_name)
        .api(embed_api)
        .build()
        .unwrap_err();
    assert!(matches!(
        cross_kind.reason(),
        AiErrorReason::ProviderConfiguration { provider, .. } if provider == "dup"
    ));
    assert_eq!(
        cross_kind.message(),
        "dup defines duplicate API name \"openai-embeddings\""
    );
}
#[tokio::test]
async fn loop_emits_step_finish_before_executing_step_tools() {
    use tokio::sync::Notify;

    let gate = Arc::new(Notify::new());
    let tool_gate = gate.clone();
    let gated =
        Tool::typed::<WeatherInput>("gated", "Waits for StepFinish.").execute(move |_i, _ctx| {
            let g = tool_gate.clone();
            async move {
                g.notified().await;
                Ok("unblocked".to_owned())
            }
        });

    let script = ScriptedModel::new();
    script.push(tool_call_events(
        "call-1",
        "gated",
        json!({ "city": "Paris" }),
    ));
    script.push(text_events("text-1", "Done.", None));

    let mut stream = Client::default_http()
        .agent_loop(TextRequest::prompt(script.model(), "Go.").tools([gated]))
        .options(LoopOptions::new())
        .await
        .unwrap();

    let mut saw_step_finish = false;
    let mut saw_tool_result = false;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while let Some(item) = stream.next().await {
            match item.unwrap() {
                StreamEvent::StepFinish(sf) if sf.index == 0 => {
                    saw_step_finish = true;
                    // Release the tool only after StepFinish(0) reaches the caller.
                    gate.notify_one();
                }
                StreamEvent::ToolResult(tr) if tr.id == "call-1" => {
                    assert!(saw_step_finish, "StepFinish must precede ToolResult");
                    saw_tool_result = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("StepFinish(0) must be emitted before awaiting tool execution");

    assert!(saw_step_finish);
    assert!(saw_tool_result);
}
