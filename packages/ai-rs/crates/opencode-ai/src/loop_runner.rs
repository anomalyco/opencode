//! Multi-step agent tool loop (`ai::agent_loop`) and stream collector (`EventStream::collect_loop`).
//!
//! Port of `packages/ai/src/loop.ts` and the loop/step orchestration in `packages/ai/src/text.ts`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::client::{Client, RunOptions};
use crate::error::{AiError, AiErrorReason, ProviderProblem, Result};
use crate::protocols::prepare::{fold_tools, tools_update};
use crate::protocols::shared::can_finalize_tools;
use crate::response::ResponseFold;
use crate::schema::events::{
    AudioMeter, EventStream, ExperimentalUsage, FinishEvent, ImageMeter, StepFinishEvent,
    StepStartEvent, StreamEvent, TextResponse, ToolInputErrorEvent, Usage, UsageCost,
    UsageCostSource, UsageFlow, VideoMeter,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::messages::{
    AssistantContentPart, AssistantMessage, Message, ToolCallPart, ToolResultPart,
};
use crate::schema::request::Request;
use crate::schema::tools::{ToolChoice, ToolEntry};
use crate::tool::{DispatchResult, PendingCall, Tool, ToolRuntime};
use crate::transport::HttpMiddleware;

/// State passed to [`LoopOptions::until`] after each step that produced tool calls.
pub struct LoopState<'a> {
    /// Completed step responses in execution order.
    pub steps: &'a [TextResponse],
}

type UntilPredicate = Arc<dyn Fn(&LoopState<'_>) -> bool + Send + Sync>;

/// Options controlling [`Client::agent_loop`].
#[derive(Clone, Default)]
pub struct LoopOptions {
    pub(crate) until: Option<UntilPredicate>,
    pub(crate) extra_tools: Vec<Tool>,
    pub(crate) run_options: RunOptions,
}

impl LoopOptions {
    /// Create a new `LoopOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Predicate checked after each step that has tool calls; returning `true` ends the loop
    /// without executing those tool calls.
    pub fn until(
        mut self,
        predicate: impl Fn(&LoopState<'_>) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.until = Some(Arc::new(predicate));
        self
    }

    /// Register an additional executable [`Tool`] (e.g. a tool added mid-conversation via `Message::tools`).
    pub fn tool(mut self, tool: Tool) -> Self {
        self.extra_tools.push(tool);
        self
    }

    /// Register additional executable [`Tool`]s.
    pub fn tools(mut self, tools: impl IntoIterator<Item = Tool>) -> Self {
        self.extra_tools.extend(tools);
        self
    }

    /// Set per-call [`RunOptions`] (middleware, WebSocket options) forwarded to each step.
    pub fn run_options(mut self, options: RunOptions) -> Self {
        self.run_options = options;
        self
    }

    /// Convenience helper attaching per-call HTTP middleware to each step in the loop.
    pub fn middleware(mut self, middleware: Arc<dyn HttpMiddleware>) -> Self {
        self.run_options = self.run_options.middleware(middleware);
        self
    }
}

/// Folded result of [`crate::EventStream::collect_loop`] / [`crate::client::LoopCall::collect`]: every step
/// of a `stream` or `agent_loop` folded into one plain value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Collected {
    /// The final step's assistant message (same one the terminal `finish` carries).
    pub message: AssistantMessage,
    /// One response per model call, in order.
    pub steps: Vec<TextResponse>,
    /// Each step's assistant message followed by its tool results, ready to append to history.
    pub messages: Vec<Message>,
    /// Usage from the terminal `finish`, summed across steps for a loop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Finish reason and provider-reported stop details.
    pub finish: FinishDetails,
}

/// Client tool calls to answer after a step.
///
/// - Returns empty unless the finish reason confirms tool calls (`Stop` or `ToolCalls`).
/// - Skips provider-executed calls (`provider_executed == Some(true)`).
/// - Malformed JSON inputs (`ToolInputError`) get an error result and empty-object replayed call.
pub(crate) fn pending_calls(
    response: &TextResponse,
    invalid: &[ToolInputErrorEvent],
) -> Vec<PendingCall> {
    if !can_finalize_tools(response.finish.reason) {
        return Vec::new();
    }
    let valid_calls = response
        .message
        .tool_calls()
        .into_iter()
        .filter(|call| call.provider_executed != Some(true))
        .map(|call| PendingCall {
            call: call.clone(),
            error: None,
            result: None,
        });
    let invalid_calls = invalid.iter().map(|event| PendingCall {
        call: invalid_call(event),
        error: Some(format!(
            "Invalid tool arguments: the input is not valid JSON. Received: {}",
            event.raw
        )),
        result: None,
    });
    valid_calls.chain(invalid_calls).collect()
}

fn invalid_call(event: &ToolInputErrorEvent) -> ToolCallPart {
    ToolCallPart {
        id: event.id.clone(),
        name: event.name.clone(),
        namespace: event.namespace.clone(),
        input: Value::Object(Map::new()),
        provider_executed: None,
        cache: None,
        native: None,
    }
}

fn with_invalid_calls(message: &AssistantMessage, calls: &[ToolCallPart]) -> AssistantMessage {
    if calls.is_empty() {
        return message.clone();
    }
    let content = message
        .content
        .iter()
        .cloned()
        .chain(calls.iter().cloned().map(AssistantContentPart::ToolCall))
        .collect();
    AssistantMessage {
        content,
        native: message.native.clone(),
    }
}

/// The step's assistant message, appending empty-input replayed calls for malformed tool inputs.
pub(crate) fn step_assistant(response: &TextResponse, calls: &[PendingCall]) -> AssistantMessage {
    let invalid: Vec<ToolCallPart> = calls
        .iter()
        .filter(|item| item.error.is_some())
        .map(|item| item.call.clone())
        .collect();
    with_invalid_calls(&response.message, &invalid)
}

/// The step's assistant message followed by one tool message per pending call, in call order.
pub(crate) fn step_messages(
    response: &TextResponse,
    calls: &[PendingCall],
    results: &[DispatchResult],
) -> Vec<Message> {
    std::iter::once(Message::Assistant(step_assistant(response, calls)))
        .chain(calls.iter().zip(results.iter()).map(|(item, dispatch)| {
            Message::tool(ToolResultPart {
                id: item.call.id.clone(),
                name: item.call.name.clone(),
                namespace: item.call.namespace.clone(),
                result: dispatch.result.clone(),
                running: None,
                provider_executed: None,
                cache: None,
                native: item.call.native.clone(),
            })
        }))
        .collect()
}

/// Build the request for the next step after `response`, appending its messages and tool results.
///
/// A caller's forced `tool_choice` (`Required` or `Tool`) resets to `Auto` (preserving
/// `disable_parallel_tool_use`) after the first step.
#[cfg(test)]
pub(crate) fn next_request(
    request: &Request,
    response: &TextResponse,
    calls: &[PendingCall],
    results: &[DispatchResult],
) -> Request {
    advance_request(request.clone(), response, calls, results)
}

fn advance_request(
    mut request: Request,
    response: &TextResponse,
    calls: &[PendingCall],
    results: &[DispatchResult],
) -> Request {
    request.tool_choice = match request.tool_choice {
        Some(ToolChoice::Required {
            disable_parallel_tool_use,
        })
        | Some(ToolChoice::Tool {
            disable_parallel_tool_use,
            ..
        }) => Some(ToolChoice::Auto {
            disable_parallel_tool_use,
        }),
        other => other,
    };
    request
        .messages
        .extend(step_messages(response, calls, results));
    request
}

/// Sum usage across steps. `context_tokens` keeps the latest step's value; costs are `Provider`
/// only when both steps report `Provider`.
pub(crate) fn add_usage(total: Option<&Usage>, step: Option<&Usage>) -> Option<Usage> {
    match (total, step) {
        (None, None) => None,
        (Some(t), None) => Some(t.clone()),
        (None, Some(s)) => Some(s.clone()),
        (Some(t), Some(s)) => Some(Usage {
            context_tokens: s.context_tokens.or(t.context_tokens),
            input_tokens: add_count(t.input_tokens, s.input_tokens),
            output_tokens: add_count(t.output_tokens, s.output_tokens),
            non_cached_input_tokens: add_count(
                t.non_cached_input_tokens,
                s.non_cached_input_tokens,
            ),
            cache_read_input_tokens: add_count(
                t.cache_read_input_tokens,
                s.cache_read_input_tokens,
            ),
            cache_write_input_tokens: add_count(
                t.cache_write_input_tokens,
                s.cache_write_input_tokens,
            ),
            reasoning_tokens: add_count(t.reasoning_tokens, s.reasoning_tokens),
            total_tokens: add_count(t.total_tokens, s.total_tokens),
            web_searches: add_count(t.web_searches, s.web_searches),
            image: add_flow(t.image.as_ref(), s.image.as_ref(), add_image_meter),
            audio: add_flow(t.audio.as_ref(), s.audio.as_ref(), add_audio_meter),
            video: add_flow(t.video.as_ref(), s.video.as_ref(), add_video_meter),
            experimental: add_experimental(t.experimental.as_ref(), s.experimental.as_ref()),
            cost: add_cost(t.cost.as_ref(), s.cost.as_ref()),
            native: None,
        }),
    }
}

fn add_count(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
    }
}

fn add_f64(left: Option<f64>, right: Option<f64>) -> Option<f64> {
    match (left, right) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
    }
}

fn add_flow<T: Clone>(
    left: Option<&UsageFlow<T>>,
    right: Option<&UsageFlow<T>>,
    combine: fn(&T, &T) -> T,
) -> Option<UsageFlow<T>> {
    match (left, right) {
        (None, None) => None,
        (Some(l), None) => Some(l.clone()),
        (None, Some(r)) => Some(r.clone()),
        (Some(l), Some(r)) => Some(UsageFlow {
            input: add_opt(l.input.as_ref(), r.input.as_ref(), combine),
            output: add_opt(l.output.as_ref(), r.output.as_ref(), combine),
        }),
    }
}

fn add_opt<T: Clone>(left: Option<&T>, right: Option<&T>, combine: fn(&T, &T) -> T) -> Option<T> {
    match (left, right) {
        (None, None) => None,
        (Some(l), None) => Some(l.clone()),
        (None, Some(r)) => Some(r.clone()),
        (Some(l), Some(r)) => Some(combine(l, r)),
    }
}

fn add_image_meter(left: &ImageMeter, right: &ImageMeter) -> ImageMeter {
    ImageMeter {
        tokens: add_count(left.tokens, right.tokens),
        images: add_count(left.images, right.images),
        megapixels: add_f64(left.megapixels, right.megapixels),
    }
}

fn add_audio_meter(left: &AudioMeter, right: &AudioMeter) -> AudioMeter {
    AudioMeter {
        tokens: add_count(left.tokens, right.tokens),
        seconds: add_f64(left.seconds, right.seconds),
    }
}

fn add_experimental(
    left: Option<&ExperimentalUsage>,
    right: Option<&ExperimentalUsage>,
) -> Option<ExperimentalUsage> {
    match (left, right) {
        (None, None) => None,
        (Some(l), None) => Some(l.clone()),
        (None, Some(r)) => Some(r.clone()),
        (Some(l), Some(r)) => Some(ExperimentalUsage {
            input_characters: add_count(l.input_characters, r.input_characters),
            plan_credits: add_f64(l.plan_credits, r.plan_credits),
        }),
    }
}

fn add_video_meter(left: &VideoMeter, right: &VideoMeter) -> VideoMeter {
    VideoMeter {
        tokens: add_count(left.tokens, right.tokens),
        seconds: add_f64(left.seconds, right.seconds),
    }
}

fn add_cost(left: Option<&UsageCost>, right: Option<&UsageCost>) -> Option<UsageCost> {
    match (left, right) {
        (None, None) => None,
        (Some(l), None) => Some(l.clone()),
        (None, Some(r)) => Some(r.clone()),
        (Some(l), Some(r)) => Some(UsageCost {
            usd: l.usd + r.usd,
            source: if l.source == UsageCostSource::Provider
                && r.source == UsageCostSource::Provider
            {
                UsageCostSource::Provider
            } else {
                UsageCostSource::Estimate
            },
        }),
    }
}

/// Resolve the active executable tools for a loop, folding `request.tools` and any
/// `Message::tools` markers in message order so tools removed mid-conversation aren't dispatched
/// and tools added mid-conversation are available when registered on `options`.
pub(crate) fn runnable_tools(request: &Request, extra: &[Tool]) -> Vec<Tool> {
    let mut replaced_or_removed = std::collections::HashSet::new();
    let active_entries = request.messages.iter().filter_map(tools_update).fold(
        request.tools.clone(),
        |current, changes| {
            let mut path = Vec::new();
            for name in &changes.remove {
                replaced_or_removed.insert(name.clone());
                if let Some(existing) = current.iter().find(|e| e.name() == name) {
                    collect_qualified_names(
                        std::slice::from_ref(existing),
                        &mut path,
                        &mut replaced_or_removed,
                    );
                }
            }
            for entry in &changes.add {
                if let Some(existing) = current.iter().find(|e| e.name() == entry.name()) {
                    collect_qualified_names(
                        std::slice::from_ref(existing),
                        &mut path,
                        &mut replaced_or_removed,
                    );
                }
            }
            collect_qualified_names(&changes.add, &mut path, &mut replaced_or_removed);
            fold_tools(&current, &changes.add, &changes.remove)
        },
    );

    let mut qualified_names = std::collections::HashSet::new();
    let mut path = Vec::new();
    collect_qualified_names(&active_entries, &mut path, &mut qualified_names);

    request
        .tool_handlers()
        .iter()
        .filter(|tool| !replaced_or_removed.contains(tool.name()))
        .chain(extra.iter())
        .filter(|tool| qualified_names.contains(tool.name()))
        .fold(BTreeMap::new(), |mut handlers, tool| {
            handlers.insert(tool.name().to_owned(), tool.clone());
            handlers
        })
        .into_values()
        .collect()
}

fn collect_qualified_names<'a>(
    entries: &'a [ToolEntry],
    path: &mut Vec<&'a str>,
    out: &mut std::collections::HashSet<String>,
) {
    for entry in entries {
        match entry {
            ToolEntry::Tool(def) => {
                if path.is_empty() {
                    out.insert(def.name.clone());
                } else {
                    let prefix_dot = path.join(".");
                    let prefix_underscore = path.join("_");
                    out.insert(format!("{prefix_dot}.{}", def.name));
                    out.insert(format!("{prefix_underscore}_{}", def.name));
                }
            }
            ToolEntry::Namespace(ns) => {
                path.push(&ns.name);
                collect_qualified_names(&ns.tools, path, out);
                path.pop();
            }
        }
    }
}

/// Explicit lifecycle state of [`collect_stream`].
enum CollectPhase {
    InStep(Box<ResponseFold>),
    BetweenSteps {
        assistant_idx: usize,
        invalid: Vec<ToolCallPart>,
    },
}

/// Fold a stream from `stream` or `agent_loop` into [`Collected`].
pub(crate) async fn collect_stream(mut stream: EventStream) -> Result<Collected> {
    let mut steps: Vec<TextResponse> = Vec::new();
    let mut messages: Vec<Message> = Vec::new();
    let mut phase = CollectPhase::InStep(Box::new(ResponseFold::new()));
    let mut finish_event: Option<FinishEvent> = None;

    while let Some(item) = stream.next().await {
        let event = match item {
            Ok(ev) => ev,
            Err(err) => {
                let partial = match &phase {
                    CollectPhase::InStep(fold) => fold.partial(),
                    CollectPhase::BetweenSteps { .. } => None,
                };
                return Err(err.with_partial(partial));
            }
        };

        phase = match (phase, event) {
            (CollectPhase::InStep(fold), StreamEvent::Finish(ev)) => {
                let (assistant_idx, invalid) = close_collected_step(
                    *fold,
                    ev.finish.clone(),
                    ev.usage.clone(),
                    &mut steps,
                    &mut messages,
                );
                finish_event = Some(ev);
                CollectPhase::BetweenSteps {
                    assistant_idx,
                    invalid,
                }
            }
            (
                CollectPhase::BetweenSteps {
                    assistant_idx,
                    invalid,
                },
                StreamEvent::Finish(ev),
            ) => {
                finish_event = Some(ev);
                CollectPhase::BetweenSteps {
                    assistant_idx,
                    invalid,
                }
            }
            (
                CollectPhase::BetweenSteps {
                    assistant_idx,
                    invalid,
                },
                StreamEvent::ToolResult(ev),
            ) => {
                if let Some(call) = invalid.iter().find(|c| c.id == ev.id)
                    && let Some(Message::Assistant(prev)) = messages.get_mut(assistant_idx)
                {
                    *prev = with_invalid_calls(prev, std::slice::from_ref(call));
                }
                messages.push(Message::tool(ToolResultPart {
                    id: ev.id,
                    name: ev.name,
                    namespace: ev.namespace,
                    result: ev.result,
                    running: None,
                    provider_executed: None,
                    cache: None,
                    native: ev.native,
                }));
                CollectPhase::BetweenSteps {
                    assistant_idx,
                    invalid,
                }
            }
            (CollectPhase::BetweenSteps { .. }, StreamEvent::StepStart(ev)) => {
                let mut fold = Box::new(ResponseFold::new());
                fold.push(StreamEvent::StepStart(ev));
                CollectPhase::InStep(fold)
            }
            (CollectPhase::InStep(mut fold), StreamEvent::StepFinish(ev)) => {
                let finish = ev.finish.clone();
                let usage = ev.usage.clone();
                fold.push(StreamEvent::StepFinish(ev));
                let (assistant_idx, invalid) =
                    close_collected_step(*fold, finish, usage, &mut steps, &mut messages);
                CollectPhase::BetweenSteps {
                    assistant_idx,
                    invalid,
                }
            }
            (CollectPhase::InStep(mut fold), other) => {
                fold.push(other);
                CollectPhase::InStep(fold)
            }
            (phase @ CollectPhase::BetweenSteps { .. }, _) => phase,
        };
    }

    let Some(finish) = finish_event else {
        let partial = match &phase {
            CollectPhase::InStep(fold) => fold.partial(),
            CollectPhase::BetweenSteps { .. } => None,
        };
        return Err(incomplete_stream_error(
            "The stream ended without a finish event.",
            partial,
        ));
    };

    let final_message = steps
        .last()
        .map(|s| s.message.clone())
        .or(finish.message)
        .unwrap_or_default();
    Ok(Collected {
        message: final_message,
        steps,
        messages,
        usage: finish.usage,
        finish: finish.finish,
    })
}

fn close_collected_step(
    fold: ResponseFold,
    finish: FinishDetails,
    usage: Option<Usage>,
    steps: &mut Vec<TextResponse>,
    messages: &mut Vec<Message>,
) -> (usize, Vec<ToolCallPart>) {
    let msg = fold.assistant_message();
    let resolved_usage = usage.or_else(|| fold.usage().cloned());
    let (_, bad) = fold.into_parts();
    steps.push(TextResponse {
        message: msg.clone(),
        usage: resolved_usage,
        finish,
    });
    messages.push(Message::Assistant(msg));
    let assistant_idx = messages.len() - 1;
    let invalid = bad.iter().map(invalid_call).collect();
    (assistant_idx, invalid)
}

fn incomplete_stream_error(
    message: impl Into<String>,
    partial: Option<crate::PartialResponse>,
) -> AiError {
    AiError::new(
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            retry_after: None,
        },
        message.into(),
    )
    .with_partial(partial)
}

/// Build an [`AiErrorReason::Incomplete`] error when `response.finish.reason != Stop`,
/// matching TS `incompleteAnswer` messages and attaching `partial`.
pub(crate) fn incomplete_answer_error(response: &TextResponse) -> Option<AiError> {
    let finish = &response.finish;
    if finish.reason == FinishReason::Stop {
        return None;
    }
    let detail = finish
        .detail
        .as_deref()
        .map(|d| format!(": {d}"))
        .unwrap_or_default();
    let raw_suffix = finish
        .raw
        .as_deref()
        .map(|r| format!(" ({r})"))
        .unwrap_or_default();
    let message = match finish.reason {
        FinishReason::Stop => unreachable!(),
        FinishReason::Length => "The model stopped at its output limit before finishing".to_owned(),
        FinishReason::ContentFilter => {
            if finish.raw.as_deref() == Some("refusal") {
                format!("The model refused{detail}")
            } else {
                format!("A content filter stopped the model before it finished{detail}")
            }
        }
        FinishReason::ToolCalls => "The model called a tool instead of answering".to_owned(),
        FinishReason::Error => format!("The provider stopped with an error{raw_suffix}"),
        FinishReason::Unknown => format!("The model stopped without saying why{raw_suffix}"),
    };
    Some(
        AiError::new(
            AiErrorReason::Incomplete {
                finish: finish.clone(),
            },
            message,
        )
        .with_partial(Some(ResponseFold::partial_of(&response.message))),
    )
}

/// Explicit lifecycle state machine for single-call `Client::stream`.
enum SingleStepPhase {
    Streaming {
        raw: EventStream,
        fold: Box<ResponseFold>,
    },
    AfterFinish {
        raw: EventStream,
        fold: Box<ResponseFold>,
        finish: Box<FinishEvent>,
    },
    Done,
}

/// Wrap a single model call's raw stream: attaches `message` to the terminal `FinishEvent`,
/// enforces terminal-event presence, and attaches `partial` on mid-stream error.
pub(crate) fn single_step_stream(raw_stream: EventStream) -> EventStream {
    let initial = SingleStepPhase::Streaming {
        raw: raw_stream,
        fold: Box::new(ResponseFold::new()),
    };

    let stream = futures_util::stream::unfold(initial, |mut phase| async move {
        loop {
            match phase {
                SingleStepPhase::Done => return None,
                SingleStepPhase::Streaming { mut raw, mut fold } => match raw.next().await {
                    Some(Ok(StreamEvent::Finish(finish))) => {
                        fold.push(StreamEvent::Finish(finish.clone()));
                        phase = SingleStepPhase::AfterFinish {
                            raw,
                            fold,
                            finish: Box::new(finish),
                        };
                    }
                    Some(Ok(event)) => {
                        fold.push_ref(&event);
                        return Some((Ok(event), SingleStepPhase::Streaming { raw, fold }));
                    }
                    Some(Err(err)) => {
                        let partial = fold.partial();
                        return Some((Err(err.with_partial(partial)), SingleStepPhase::Done));
                    }
                    None => {
                        let partial = fold.partial();
                        return Some((
                            Err(incomplete_stream_error(
                                "The provider response ended unexpectedly.",
                                partial,
                            )),
                            SingleStepPhase::Done,
                        ));
                    }
                },
                SingleStepPhase::AfterFinish {
                    mut raw,
                    fold,
                    mut finish,
                } => match raw.next().await {
                    Some(Ok(event @ StreamEvent::Raw(_))) => {
                        return Some((
                            Ok(event),
                            SingleStepPhase::AfterFinish { raw, fold, finish },
                        ));
                    }
                    Some(Ok(_)) => {
                        let err = AiError::invalid_output(
                            "stream",
                            "Provider emitted event after the terminal finish event",
                            None,
                        )
                        .with_partial(fold.partial());
                        return Some((Err(err), SingleStepPhase::Done));
                    }
                    Some(Err(err)) => {
                        let partial = fold.partial();
                        return Some((Err(err.with_partial(partial)), SingleStepPhase::Done));
                    }
                    None => {
                        let partial = fold.partial();
                        let (response, _) = fold.into_parts();
                        let Some(response) = response else {
                            return Some((
                                Err(incomplete_stream_error(
                                    "The provider response ended unexpectedly.",
                                    partial,
                                )),
                                SingleStepPhase::Done,
                            ));
                        };
                        finish.message = Some(response.message);
                        finish.usage = finish.usage.or(response.usage);
                        return Some((Ok(StreamEvent::Finish(*finish)), SingleStepPhase::Done));
                    }
                },
            }
        }
    });
    EventStream::new(stream)
}

enum StepStreamPhase {
    AwaitingFirstEvent,
    Emitting,
    Finished {
        step_started: bool,
        finish: Box<FinishEvent>,
    },
}

/// Explicit lifecycle state machine for `Client::agent_loop`.
struct ActiveStep {
    request: Request,
    stream: EventStream,
    fold: ResponseFold,
    phase: StepStreamPhase,
}

struct RunToolsStep {
    request: Request,
    response: TextResponse,
    calls: Vec<PendingCall>,
}

enum LoopPhase {
    /// Start the next model call for `request`.
    StartStep(Box<Request>),
    /// Actively reading events from a step's model stream.
    StreamingStep(Box<ActiveStep>),
    /// Execute the completed step's pending tool calls after `StepFinish` has been emitted.
    RunTools(Box<RunToolsStep>),
    /// Terminal state after emitting the final `Finish` or error.
    Done,
}

struct LoopDriver {
    client: Client,
    tools: Vec<Tool>,
    until: Option<UntilPredicate>,
    run_options: RunOptions,
    steps: Vec<TextResponse>,
    total_usage: Option<Usage>,
    pending: VecDeque<StreamEvent>,
    phase: LoopPhase,
}

/// Drive a multi-step tool loop, emitting `StepStart`, step events, `StepFinish`, `ToolResult`s,
/// and a single terminal `Finish` event carrying summed usage.
pub(crate) fn drive_loop(
    client: Client,
    initial_request: Request,
    options: LoopOptions,
) -> EventStream {
    let tools = runnable_tools(&initial_request, &options.extra_tools);
    let driver = LoopDriver {
        client,
        tools,
        until: options.until,
        run_options: options.run_options,
        steps: Vec::new(),
        total_usage: None,
        pending: VecDeque::new(),
        phase: LoopPhase::StartStep(Box::new(initial_request)),
    };

    let stream = futures_util::stream::unfold(driver, |mut drv| async move {
        loop {
            if let Some(ev) = drv.pending.pop_front() {
                return Some((Ok(ev), drv));
            }

            let current_phase = std::mem::replace(&mut drv.phase, LoopPhase::Done);
            match current_phase {
                LoopPhase::Done => return None,
                LoopPhase::StartStep(request) => {
                    match drv
                        .client
                        .raw_stream_with(&request, drv.run_options.clone())
                        .await
                    {
                        Ok(stream) => {
                            drv.phase = LoopPhase::StreamingStep(Box::new(ActiveStep {
                                request: *request,
                                stream,
                                fold: ResponseFold::new(),
                                phase: StepStreamPhase::AwaitingFirstEvent,
                            }));
                        }
                        Err(err) => {
                            drv.phase = LoopPhase::Done;
                            return Some((Err(err), drv));
                        }
                    }
                }
                LoopPhase::StreamingStep(mut step) => {
                    let step_index = drv.steps.len();
                    match step.stream.next().await {
                        Some(Ok(StreamEvent::Finish(f))) => {
                            step.fold.push(StreamEvent::Finish(f.clone()));
                            let step_started = matches!(
                                step.phase,
                                StepStreamPhase::Emitting
                                    | StepStreamPhase::Finished {
                                        step_started: true,
                                        ..
                                    }
                            );
                            step.phase = StepStreamPhase::Finished {
                                step_started,
                                finish: Box::new(f),
                            };
                            drv.phase = LoopPhase::StreamingStep(step);
                        }
                        Some(Ok(event)) => {
                            step.fold.push_ref(&event);
                            match &mut step.phase {
                                StepStreamPhase::AwaitingFirstEvent => {
                                    step.phase = StepStreamPhase::Emitting;
                                    drv.pending
                                        .push_back(StreamEvent::StepStart(StepStartEvent {
                                            index: step_index,
                                        }));
                                }
                                StepStreamPhase::Finished { step_started, .. }
                                    if !*step_started =>
                                {
                                    *step_started = true;
                                    drv.pending
                                        .push_back(StreamEvent::StepStart(StepStartEvent {
                                            index: step_index,
                                        }));
                                }
                                StepStreamPhase::Emitting | StepStreamPhase::Finished { .. } => {}
                            }
                            drv.pending.push_back(event);
                            drv.phase = LoopPhase::StreamingStep(step);
                        }
                        Some(Err(err)) => {
                            let partial = step.fold.partial();
                            drv.phase = LoopPhase::Done;
                            return Some((Err(err.with_partial(partial)), drv));
                        }
                        None => {
                            let partial = step.fold.partial();
                            let (response, invalid) = step.fold.into_parts();
                            let (
                                Some(response),
                                StepStreamPhase::Finished {
                                    step_started,
                                    finish,
                                },
                            ) = (response, step.phase)
                            else {
                                drv.phase = LoopPhase::Done;
                                return Some((
                                    Err(incomplete_stream_error(
                                        "The provider response ended unexpectedly.",
                                        partial,
                                    )),
                                    drv,
                                ));
                            };
                            let finish_ev = *finish;
                            let request = step.request;

                            if !step_started {
                                drv.pending
                                    .push_back(StreamEvent::StepStart(StepStartEvent {
                                        index: step_index,
                                    }));
                            }
                            drv.pending
                                .push_back(StreamEvent::StepFinish(StepFinishEvent {
                                    index: step_index,
                                    finish: finish_ev.finish.clone(),
                                    usage: finish_ev
                                        .usage
                                        .clone()
                                        .or_else(|| response.usage.clone()),
                                    native: finish_ev.native.clone(),
                                }));

                            let total =
                                add_usage(drv.total_usage.as_ref(), response.usage.as_ref());
                            drv.total_usage = total.clone();
                            let calls = pending_calls(&response, &invalid);
                            drv.steps.push(response.clone());

                            let stop_by_until = !calls.is_empty()
                                && drv
                                    .until
                                    .as_ref()
                                    .is_some_and(|pred| pred(&LoopState { steps: &drv.steps }));

                            if calls.is_empty() || stop_by_until {
                                drv.pending.push_back(StreamEvent::Finish(FinishEvent {
                                    finish: finish_ev.finish,
                                    usage: total,
                                    message: Some(response.message),
                                    native: finish_ev.native,
                                }));
                                drv.phase = LoopPhase::Done;
                                continue;
                            }

                            drv.phase = LoopPhase::RunTools(Box::new(RunToolsStep {
                                request,
                                response,
                                calls,
                            }));
                        }
                    }
                }
                LoopPhase::RunTools(step) => {
                    let mut results = match ToolRuntime::run_tools(&drv.tools, &step.calls).await {
                        Ok(r) => r,
                        Err(err) => {
                            drv.phase = LoopPhase::Done;
                            return Some((Err(err), drv));
                        }
                    };
                    for res in &mut results {
                        drv.pending.extend(res.events.drain(..));
                    }
                    drv.phase = LoopPhase::StartStep(Box::new(advance_request(
                        step.request,
                        &step.response,
                        &step.calls,
                        &results,
                    )));
                }
            }
        }
    });

    EventStream::new(stream)
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use crate::api::Api;
    use crate::provider::Provider;
    use crate::schema::events::{RawEvent, StepFinishEvent, ToolResultEvent};
    use crate::schema::tools::{ToolChanges, ToolDefinition, ToolResultValue};

    fn stub_model() -> crate::provider::Model {
        let api = Api::custom_language("stub", |_| {
            Ok(EventStream::new(futures_util::stream::empty()))
        });
        Provider::builder("stub")
            .api(api)
            .build()
            .unwrap()
            .try_model("m")
            .unwrap()
    }

    #[tokio::test]
    async fn collect_stream_stays_between_steps_on_raw() {
        let events = vec![
            StreamEvent::StepStart(StepStartEvent { index: 0 }),
            StreamEvent::StepFinish(StepFinishEvent {
                index: 0,
                finish: FinishDetails::new(FinishReason::ToolCalls),
                usage: None,
                native: None,
            }),
            StreamEvent::Raw(RawEvent {
                data: serde_json::json!({"keepalive": true}),
            }),
            StreamEvent::ToolResult(ToolResultEvent {
                id: "c1".into(),
                name: "ping".into(),
                namespace: None,
                result: ToolResultValue::text("pong"),
                provider_executed: None,
                native: None,
            }),
            StreamEvent::Raw(RawEvent {
                data: serde_json::json!("[DONE]"),
            }),
            StreamEvent::Finish(FinishEvent {
                finish: FinishDetails::new(FinishReason::Stop),
                usage: None,
                message: None,
                native: None,
            }),
        ];
        let collected = collect_stream(EventStream::new(futures_util::stream::iter(
            events.into_iter().map(Ok),
        )))
        .await
        .expect("collect_stream should succeed");
        assert_eq!(collected.steps.len(), 1);
        assert_eq!(collected.messages.len(), 2);
        assert!(matches!(collected.messages[1], Message::Tool(_)));
    }

    #[test]
    fn runnable_tools_drops_stale_handler_replaced_by_wire_only_definition() {
        let schema = serde_json::json!({"type": "object"});
        let read_v1 = Tool::raw("read", "v1", schema.clone())
            .execute(|_, _| async { Ok(Value::String("v1".into())) });
        let keep = Tool::raw("keep", "k", schema.clone())
            .execute(|_, _| async { Ok(Value::String("k".into())) });
        let read_v2_def = ToolDefinition::new("read", "v2", schema.clone());

        let req = Request::messages(
            stub_model(),
            vec![
                Message::user("hi"),
                Message::tools(ToolChanges::new().add([read_v2_def])),
            ],
        )
        .tools([read_v1, keep]);

        let active = runnable_tools(&req, &[]);
        let names: Vec<&str> = active.iter().map(Tool::name).collect();
        assert_eq!(names, vec!["keep"]);

        // An explicit replacement registered via LoopOptions::tool remains runnable.
        let read_v2 = Tool::raw("read", "v2", schema)
            .execute(|_, _| async { Ok(Value::String("v2".into())) });
        let active_with_extra = runnable_tools(&req, &[read_v2]);
        let names: Vec<&str> = active_with_extra.iter().map(Tool::name).collect();
        assert_eq!(names, vec!["keep", "read"]);
    }

    #[test]
    fn with_invalid_calls_preserves_assistant_native() {
        let mut inner = Map::new();
        inner.insert("thought_sig".into(), Value::String("sig-1".into()));
        let mut native = BTreeMap::new();
        native.insert("google".into(), inner);

        let msg = AssistantMessage::new(Vec::new()).native(native.clone());
        let call = ToolCallPart {
            id: "c1".into(),
            name: "ping".into(),
            namespace: None,
            input: Value::Object(Map::new()),
            provider_executed: None,
            cache: None,
            native: None,
        };
        let updated = with_invalid_calls(&msg, &[call]);
        assert_eq!(updated.native, Some(native));
        assert_eq!(updated.content.len(), 1);
    }
}
