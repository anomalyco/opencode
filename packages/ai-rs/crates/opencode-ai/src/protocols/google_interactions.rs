//! Google Interactions wire protocol (`POST /interactions`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/google-interactions.ts` — shared by Google AI Studio,
//! Vertex AI Interactions, and OpenCode Zen/Go Interactions routes. Supports native `system_input`
//! and in-place tool updates, thought/tool signature replay, server-side `previous_interaction_id`
//! continuation, and multi-hop `requires_continuation` / network-drop resume.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::Arc;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::{Api, CompiledRequest, LanguageProtocol};
use crate::classify::{
    ProviderFailureInput, classify_provider_failure, provider_error_message, reported_code,
};
use crate::client::{RunOptions, apply_request_auth};
use crate::error::{AiError, AiErrorReason, HttpContext, ProviderProblem, Result};
use crate::protocols::gemini::{
    GoogleNativeTool, SKIP_THOUGHT_SIGNATURE_VALIDATOR, SafetySetting, decode_google_native_tool,
    decode_safety_settings,
};
use crate::protocols::prepare::fold_tools;
use crate::protocols::shared::{
    OFFICE_DOCUMENT_MIME_TYPES, flatten_tools, is_gemini_content_filtered, is_http_url,
    json_number_f64, subtract_tokens, sum_tokens, tool_call_from_json_text, tool_file_media,
    tool_result_text, total_tokens, wrap_system_update,
};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent, ToolCallEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, ToolResultEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::media::{MediaAsset, MediaSource};
use crate::schema::messages::{
    AssistantContentPart, Message, SystemMessage, ToolResultPart, UserContentPart,
};
use crate::schema::options::{
    NativeMetadata, NativeOptions, TimeoutConfig, ToolSchemaSanitizer, ToolUpdateKind,
};
use crate::schema::request::Request;
use crate::schema::tools::{
    ToolChoice, ToolDefinition, ToolEntry, ToolResultContentPart, ToolResultValue,
};
use crate::transport::sse::{SseOptions, SseStream};
use crate::transport::{BoxFuture, ExecutedResponse, HttpMiddleware, RequestExecutor};

pub const ADAPTER: &str = "google-interactions";
const CONTINUATION: &str = "requires_continuation";
// Matches Google's GenAI SDKs (Python, JS, and Go).
const MAX_STREAM_RECONNECTS_WITHOUT_PROGRESS: usize = 3;

/// Typed provider-native options for Google Interactions. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleInteractionsOptions {
    #[serde(
        rename = "previousInteractionId",
        skip_serializing_if = "Option::is_none"
    )]
    /// Previous interaction ID.
    pub previous_interaction_id: Option<String>,
    /// Store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Thinking level.
    #[serde(rename = "thinkingLevel", skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// Thinking summaries.
    #[serde(rename = "thinkingSummaries", skip_serializing_if = "Option::is_none")]
    pub thinking_summaries: Option<String>,
    /// Service tier.
    #[serde(rename = "serviceTier", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<crate::schema::options::ServiceTier>,
    /// Safety settings.
    #[serde(rename = "safetySettings", skip_serializing_if = "Option::is_none")]
    pub safety_settings: Option<Vec<SafetySetting>>,
}

impl GoogleInteractionsOptions {
    /// Set previous interaction ID.
    pub fn previous_interaction_id(mut self, id: impl Into<String>) -> Self {
        self.previous_interaction_id = Some(id.into());
        self
    }

    /// Set store.
    pub fn store(mut self, store: bool) -> Self {
        self.store = Some(store);
        self
    }

    /// Set thinking level.
    pub fn thinking_level(mut self, level: impl Into<String>) -> Self {
        self.thinking_level = Some(level.into());
        self
    }

    /// Set thinking summaries.
    pub fn thinking_summaries(mut self, summaries: impl Into<String>) -> Self {
        self.thinking_summaries = Some(summaries.into());
        self
    }

    /// Set Google Interactions service tier.
    pub fn service_tier(mut self, tier: impl Into<crate::schema::options::ServiceTier>) -> Self {
        self.service_tier = Some(tier.into());
        self
    }

    /// Set safety settings.
    pub fn safety_settings(mut self, settings: impl IntoIterator<Item = SafetySetting>) -> Self {
        self.safety_settings = Some(settings.into_iter().collect());
        self
    }
}

impl From<GoogleInteractionsOptions> for NativeOptions {
    fn from(options: GoogleInteractionsOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// Google Interactions protocol implementation.
pub struct GoogleInteractionsProtocol;

/// Construct the canonical `interactions` [`Api`] handle.
pub fn api() -> Api {
    Api::language("interactions", Arc::new(GoogleInteractionsProtocol))
}

impl LanguageProtocol for GoogleInteractionsProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        "/interactions"
    }

    fn sanitizer(&self) -> Option<ToolSchemaSanitizer> {
        Some(ToolSchemaSanitizer::Gemini)
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        &[
            ToolUpdateKind::Add,
            ToolUpdateKind::Remove,
            ToolUpdateKind::Replace,
        ]
    }

    fn tool_update_placeable(&self, request: &Request, _index: usize) -> bool {
        request.model.capabilities().system_updates == Some(true)
    }

    fn tool_update_declarable(&self, tool: &ToolEntry) -> bool {
        flatten_tools(std::slice::from_ref(tool))
            .iter()
            .all(|def| def.native.is_none())
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        encode_interactions_body(request)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        let http = HttpContext {
            url: request.model.base_url().unwrap_or_default().to_owned(),
            status: response.status,
            headers: response.headers.clone(),
        };
        let state = ParserState::new(
            format!(
                "{}/{}",
                request.model.provider(),
                request.model.api().name()
            ),
            request.model.metadata_key().to_owned(),
            http,
        );
        let sse = SseStream::new(response.body, SseOptions::default());
        let include_raw = request.include_raw;
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum StreamPhase {
            Reading,
            Done,
        }

        let stream = futures_util::stream::unfold(
            (
                sse,
                state,
                VecDeque::<StreamEvent>::new(),
                StreamPhase::Reading,
                include_raw,
            ),
            |(mut sse, mut state, mut pending, mut phase, include_raw)| async move {
                loop {
                    if let Some(ev) = pending.pop_front() {
                        return Some((Ok(ev), (sse, state, pending, phase, include_raw)));
                    }
                    if phase == StreamPhase::Done {
                        return None;
                    }
                    match sse.next().await {
                        Some(Ok(frame)) => {
                            let raw_json: Value = match serde_json::from_str(&frame.data) {
                                Ok(v) => v,
                                Err(_) => {
                                    phase = StreamPhase::Done;
                                    return Some((
                                        Err(invalid_stream_event(
                                            &state.route,
                                            Some(frame.data),
                                            Some(state.http.clone()),
                                        )),
                                        (sse, state, pending, phase, include_raw),
                                    ));
                                }
                            };
                            match state.step(&raw_json, &frame.data) {
                                Ok((events, terminal)) => {
                                    if include_raw {
                                        pending.push_back(StreamEvent::Raw(RawEvent {
                                            data: raw_json,
                                        }));
                                    }
                                    pending.extend(events);
                                    if terminal {
                                        sse.drain_in_background();
                                        phase = StreamPhase::Done;
                                    }
                                }
                                Err(err) => {
                                    phase = StreamPhase::Done;
                                    return Some((
                                        Err(err),
                                        (sse, state, pending, phase, include_raw),
                                    ));
                                }
                            }
                        }
                        Some(Err(err)) => {
                            phase = StreamPhase::Done;
                            return Some((Err(err), (sse, state, pending, phase, include_raw)));
                        }
                        None => {
                            phase = StreamPhase::Done;
                            if !state.terminal_emitted {
                                return Some((
                                    Err(incomplete_stream_error(None, Some(state.http.clone()))),
                                    (sse, state, pending, phase, include_raw),
                                ));
                            }
                        }
                    }
                }
            },
        );
        EventStream::new(stream)
    }

    fn execute_stream<'a>(
        &'a self,
        request: &'a Request,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutConfig,
        options: &'a RunOptions,
    ) -> BoxFuture<'a, Result<EventStream>> {
        execute_interactions_stream(
            request.clone(),
            compiled,
            executor.clone(),
            timeouts,
            options.middlewares.clone(),
        )
    }
}

/// Execute a Google Interactions request with transparent multi-hop `requires_continuation` and
/// network-drop checkpoint resume. Reused by Vertex Interactions.
pub(crate) fn execute_interactions_stream(
    request: Request,
    compiled: CompiledRequest,
    executor: RequestExecutor,
    timeouts: TimeoutConfig,
    call_middlewares: Vec<Arc<dyn HttpMiddleware>>,
) -> BoxFuture<'static, Result<EventStream>> {
    Box::pin(async move {
        let route = format!(
            "{}/{}",
            request.model.provider(),
            request.model.api().name()
        );
        let first_url = compiled.http_request.url.clone();
        let first_response = executor
            .execute(compiled.http_request.clone(), timeouts, &call_middlewares)
            .await?;
        let first_http = HttpContext {
            url: first_url,
            status: first_response.status,
            headers: first_response.headers.clone(),
        };
        let state = ParserState::new(route, request.model.metadata_key().to_owned(), first_http);
        let sse = SseStream::new(first_response.body, SseOptions::default());

        #[derive(Clone)]
        struct Resume {
            token: String,
            owner: Option<String>,
            reconnects_without_progress: usize,
            last_error_message: Option<String>,
            last_error_http: Option<HttpContext>,
        }

        struct HopState {
            token: Option<String>,
            owner: Option<String>,
            status: Option<String>,
            content_since_token: bool,
            terminal: bool,
            dropped: Option<AiError>,
            pending_tools: HashSet<i64>,
            resume: Option<Resume>,
        }

        impl HopState {
            fn new(resume: Option<Resume>) -> Self {
                let token = resume.as_ref().map(|r| r.token.clone());
                Self {
                    token,
                    owner: None,
                    status: None,
                    content_since_token: false,
                    terminal: false,
                    dropped: None,
                    pending_tools: HashSet::new(),
                    resume,
                }
            }
        }

        enum DriverPhase {
            Reading,
            Failing(AiError),
            Done,
        }

        struct Driver {
            request: Request,
            compiled: CompiledRequest,
            executor: RequestExecutor,
            timeouts: TimeoutConfig,
            call_middlewares: Vec<Arc<dyn HttpMiddleware>>,
            sse: SseStream<crate::transport::TimedBodyStream>,
            parser: ParserState,
            hop: HopState,
            pending: VecDeque<StreamEvent>,
            phase: DriverPhase,
        }

        let driver = Driver {
            request,
            compiled,
            executor,
            timeouts,
            call_middlewares,
            sse,
            parser: state,
            hop: HopState::new(None),
            pending: VecDeque::new(),
            phase: DriverPhase::Reading,
        };

        let stream = futures_util::stream::unfold(driver, |mut drv| async move {
            loop {
                if let Some(ev) = drv.pending.pop_front() {
                    return Some((Ok(ev), drv));
                }
                match std::mem::replace(&mut drv.phase, DriverPhase::Done) {
                    DriverPhase::Reading => drv.phase = DriverPhase::Reading,
                    DriverPhase::Failing(err) => return Some((Err(err), drv)),
                    DriverPhase::Done => return None,
                }

                match drv.sse.next().await {
                    Some(Ok(frame)) => {
                        let raw_json: Value = match serde_json::from_str(&frame.data) {
                            Ok(v) => v,
                            Err(_) => {
                                drv.phase = DriverPhase::Done;
                                return Some((
                                    Err(invalid_stream_event(
                                        &drv.parser.route,
                                        Some(frame.data),
                                        Some(drv.parser.http.clone()),
                                    )),
                                    drv,
                                ));
                            }
                        };

                        let event = match parse_wire_event(&raw_json) {
                            Ok(ev) => ev,
                            Err(()) => {
                                drv.phase = DriverPhase::Done;
                                return Some((
                                    Err(invalid_stream_event(
                                        &drv.parser.route,
                                        Some(frame.data),
                                        Some(drv.parser.http.clone()),
                                    )),
                                    drv,
                                ));
                            }
                        };

                        // Track continuation checkpoints & content-since-token for this hop.
                        track_hop_event(&mut drv.hop, &event);

                        let is_completed_event =
                            matches!(event, WireEvent::InteractionCompleted(_));

                        match drv.parser.step_event(&event, &raw_json, &frame.data) {
                            Ok((events, terminal)) => {
                                if drv.request.include_raw {
                                    drv.pending
                                        .push_back(StreamEvent::Raw(RawEvent { data: raw_json }));
                                }
                                drv.pending.extend(events);
                                if terminal {
                                    drv.sse.drain_in_background();
                                    drv.phase = DriverPhase::Done;
                                } else if is_completed_event {
                                    drv.sse.drain_in_background();
                                    // `interaction.completed` with `status == "requires_continuation"`:
                                    // mirror TS `Stream.takeUntil(e => e.event_type === "interaction.completed")`
                                    // and trigger end-of-hop continuation, draining queued `Raw` and
                                    // boundary events before any terminal error is yielded.
                                    let res = handle_hop_end(&mut drv).await;
                                    apply_hop_end(&mut drv, res);
                                }
                            }
                            Err(err) => {
                                drv.phase = DriverPhase::Done;
                                return Some((Err(err), drv));
                            }
                        }
                    }
                    Some(Err(err)) => {
                        if matches!(err.reason(), AiErrorReason::Network { .. }) {
                            drv.hop.dropped = Some(err);
                            let res = handle_hop_end(&mut drv).await;
                            apply_hop_end(&mut drv, res);
                            continue;
                        }
                        drv.phase = DriverPhase::Done;
                        return Some((Err(err), drv));
                    }
                    None => {
                        let res = handle_hop_end(&mut drv).await;
                        apply_hop_end(&mut drv, res);
                    }
                }
            }

            fn apply_hop_end(drv: &mut Driver, res: Result<bool>) {
                match res {
                    Ok(true) => {}
                    Ok(false) if !drv.parser.terminal_emitted => {
                        drv.phase = DriverPhase::Failing(incomplete_stream_error(
                            None,
                            Some(drv.parser.http.clone()),
                        ));
                    }
                    Ok(false) => drv.phase = DriverPhase::Done,
                    Err(e) => drv.phase = DriverPhase::Failing(e),
                }
            }

            fn track_hop_event(hop: &mut HopState, event: &WireEvent) {
                match event {
                    WireEvent::InteractionCreated { id } => {
                        hop.owner = id.clone();
                    }
                    WireEvent::InteractionStatusUpdate {
                        interaction_id,
                        status,
                        continuation_token,
                        ..
                    } => {
                        hop.status = Some(status.clone());
                        if let Some(id) = interaction_id {
                            hop.owner = Some(id.clone());
                        }
                        if let Some(tok) = continuation_token
                            && hop.token.as_deref() != Some(tok.as_str())
                        {
                            hop.token = Some(tok.clone());
                            hop.content_since_token = false;
                        }
                    }
                    WireEvent::InteractionCompleted(interaction) => {
                        hop.terminal = true;
                        hop.status = Some(interaction.status.clone());
                        if let Some(id) = &interaction.id {
                            hop.owner = Some(id.clone());
                        }
                        if let Some(tok) = &interaction.continuation_token {
                            hop.token = Some(tok.clone());
                            hop.content_since_token = false;
                        }
                    }
                    WireEvent::StepStart { index, step } => {
                        if step.step_type == "function_call"
                            || hosted_call_name(&step.step_type).is_some()
                            || hosted_result_name(&step.step_type).is_some()
                        {
                            hop.pending_tools.insert(*index);
                        }
                        if hop.pending_tools.contains(index)
                            || !step.content.is_empty()
                            || !step.summary.is_empty()
                            || step.signature.as_deref().is_some_and(|s| !s.is_empty())
                        {
                            hop.content_since_token = true;
                        }
                    }
                    WireEvent::StepDelta { .. } => {
                        hop.content_since_token = true;
                    }
                    WireEvent::StepStop { index } => {
                        if hop.pending_tools.remove(index) {
                            hop.content_since_token = true;
                        }
                    }
                    WireEvent::Error(_) | WireEvent::Unknown => {}
                }
            }

            async fn handle_hop_end(drv: &mut Driver) -> Result<bool> {
                let needs_continuation = drv.hop.status.as_deref() == Some(CONTINUATION);
                let resumable = needs_continuation
                    || (!drv.hop.terminal
                        && matches!(drv.hop.status.as_deref(), None | Some("in_progress")));
                let prev_token = drv.hop.resume.as_ref().map(|r| r.token.as_str());
                let new_token = drv.hop.token.as_deref() != prev_token;

                if let Some(tok) = drv.hop.token.clone()
                    && resumable
                    && !drv.hop.content_since_token
                    && (drv.hop.terminal || drv.hop.pending_tools.is_empty())
                    && (!needs_continuation || new_token)
                {
                    let reconnects_without_progress = if new_token {
                        0
                    } else {
                        drv.hop
                            .resume
                            .as_ref()
                            .map(|r| r.reconnects_without_progress)
                            .unwrap_or(0)
                            + 1
                    };
                    let last_error_message = drv
                        .hop
                        .dropped
                        .as_ref()
                        .map(|e| e.message().to_owned())
                        .or_else(|| {
                            if new_token {
                                None
                            } else {
                                drv.hop
                                    .resume
                                    .as_ref()
                                    .and_then(|r| r.last_error_message.clone())
                            }
                        });
                    let last_error_http = drv
                        .hop
                        .dropped
                        .as_ref()
                        .and_then(|e| e.http().cloned())
                        .or_else(|| {
                            if new_token {
                                None
                            } else {
                                drv.hop
                                    .resume
                                    .as_ref()
                                    .and_then(|r| r.last_error_http.clone())
                            }
                        });

                    if reconnects_without_progress > MAX_STREAM_RECONNECTS_WITHOUT_PROGRESS {
                        if let Some(msg) = last_error_message {
                            let code = reported_code(None, last_error_http.as_ref());
                            return Err(AiError::new(
                                AiErrorReason::Provider {
                                    problem: ProviderProblem::IncompleteStream,
                                    retry_after: None,
                                },
                                msg,
                            )
                            .with_http(last_error_http)
                            .with_code(code));
                        }
                        return Ok(false);
                    }

                    let next_owner = if new_token {
                        drv.hop.owner.clone()
                    } else {
                        drv.hop.resume.as_ref().and_then(|r| r.owner.clone())
                    };
                    let next_resume = Resume {
                        token: tok.clone(),
                        owner: next_owner.clone(),
                        reconnects_without_progress,
                        last_error_message,
                        last_error_http,
                    };

                    // Close open blocks and record per-hop usage before sending the next request.
                    let boundary_events = drv.parser.begin_next_request()?;
                    drv.pending.extend(boundary_events);

                    let mut next_body = drv.compiled.body.clone();
                    next_body.insert("continuation_token".into(), Value::String(tok));
                    if next_body.get("store").and_then(Value::as_bool) == Some(true)
                        && let Some(owner) = next_owner.filter(|s| !s.is_empty())
                    {
                        next_body.remove("input");
                        next_body.insert("previous_interaction_id".into(), Value::String(owner));
                    }
                    let bytes = serde_json::to_vec(&next_body).map_err(|err| {
                        AiError::invalid_request(format!(
                            "Failed to serialize Interactions continuation body: {err}"
                        ))
                    })?;
                    let mut next_http = drv.compiled.http_request.clone();
                    let merged_http = drv.request.model.http().merge(&drv.request.http);
                    next_http.replace_json_body(bytes, merged_http.encoding)?;
                    apply_request_auth(&drv.request, &merged_http, &mut next_http).await?;
                    drv.request
                        .model
                        .auth()
                        .apply_custom(&mut next_http, drv.request.api_key.as_ref())?;
                    let next_url = next_http.url.clone();
                    let next_resp = drv
                        .executor
                        .execute(next_http, drv.timeouts, &drv.call_middlewares)
                        .await?;
                    drv.parser.http = HttpContext {
                        url: next_url,
                        status: next_resp.status,
                        headers: next_resp.headers.clone(),
                    };
                    drv.sse = SseStream::new(next_resp.body, SseOptions::default());
                    drv.hop = HopState::new(Some(next_resume));
                    return Ok(true);
                }

                if let Some(err) = drv.hop.dropped.take() {
                    return Err(err);
                }
                if drv.hop.terminal && needs_continuation && drv.hop.token.is_none() {
                    return Err(AiError::new(
                        AiErrorReason::InvalidOutput {
                            route: Some(drv.parser.route.clone()),
                        },
                        "Google Interactions continued without a token",
                    )
                    .with_http(Some(drv.parser.http.clone())));
                }
                Ok(false)
            }
        });

        Ok(EventStream::new(stream))
    })
}

// =============================================================================
// Request Body Construction
// =============================================================================

pub(crate) fn lower_media_content(asset: &MediaAsset) -> Result<Value> {
    let mime = asset.media_type.as_str();
    let lower_mime = mime.to_ascii_lowercase();
    let media_type_kind = if lower_mime.starts_with("image/") {
        "image"
    } else if lower_mime.starts_with("audio/") {
        "audio"
    } else if lower_mime.starts_with("video/") {
        "video"
    } else if lower_mime == "application/pdf"
        || lower_mime == "text/csv"
        || OFFICE_DOCUMENT_MIME_TYPES.contains(&lower_mime.as_str())
    {
        "document"
    } else {
        return Err(AiError::invalid_request(format!(
            "Google Interactions does not support {mime} document input"
        )));
    };

    let uri = match &asset.source {
        MediaSource::Url { url } if media_type_kind == "video" && is_http_url(url) => {
            Some(url.as_str())
        }
        MediaSource::Ref { provider, id } if provider == "google" => Some(id.as_str()),
        _ => None,
    };
    if let Some(uri) = uri {
        return Ok(json!({
            "type": media_type_kind,
            "uri": uri,
            "mime_type": mime,
        }));
    }
    if let Some(b64) = asset.inline_base64() {
        return Ok(json!({
            "type": media_type_kind,
            "data": b64,
            "mime_type": mime,
        }));
    }
    let source_kind = match &asset.source {
        MediaSource::Url { .. } => "url",
        MediaSource::Ref { .. } => "ref",
        _ => "unknown",
    };
    Err(AiError::invalid_request(format!(
        "Google Interactions requires inline media (bytes or base64); {source_kind} sources must be materialized first"
    )))
}

fn interaction_signature<'a>(metadata: Option<&'a NativeMetadata>, key: &str) -> Option<&'a str> {
    metadata?
        .get(key)?
        .get("interactionSignature")
        .and_then(Value::as_str)
}

fn hosted_call_name(step_type: &str) -> Option<&'static str> {
    match step_type {
        "google_search_call" => Some("google_search"),
        "url_context_call" => Some("url_context"),
        "code_execution_call" => Some("code_execution"),
        _ => None,
    }
}

fn hosted_result_name(step_type: &str) -> Option<&'static str> {
    match step_type {
        "google_search_result" => Some("google_search"),
        "url_context_result" => Some("url_context"),
        "code_execution_result" => Some("code_execution"),
        _ => None,
    }
}

fn is_hosted_tool_name(name: &str) -> bool {
    matches!(name, "google_search" | "url_context" | "code_execution")
}

fn lower_tool(tool: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "name": tool.name,
        "description": tool.description,
        "parameters": tool.input_schema,
    })
}

fn lower_request_tool(tool: &ToolDefinition) -> Result<Value> {
    let Some(native) = &tool.native else {
        return Ok(lower_tool(tool));
    };
    match decode_google_native_tool("Google Interactions", tool, native)? {
        GoogleNativeTool::GoogleSearch { search_types: None } => {
            Ok(json!({ "type": "google_search" }))
        }
        GoogleNativeTool::GoogleSearch {
            search_types: Some(types),
        } => Ok(json!({ "type": "google_search", "search_types": types })),
        GoogleNativeTool::UrlContext => Ok(json!({ "type": "url_context" })),
        GoogleNativeTool::CodeExecution => Ok(json!({ "type": "code_execution" })),
    }
}

fn lower_tool_result(part: &ToolResultPart) -> Result<Value> {
    match &part.result {
        ToolResultValue::Json { value } if value.is_object() => Ok(value.clone()),
        ToolResultValue::Content { value } => {
            let mut out = Vec::with_capacity(value.len());
            for item in value {
                match item {
                    ToolResultContentPart::Text { text } => {
                        out.push(json!({ "type": "text", "text": text }));
                    }
                    ToolResultContentPart::File {
                        uri, data, mime, ..
                    } => {
                        let asset = tool_file_media(uri.as_deref(), data.as_deref(), mime);
                        out.push(lower_media_content(&asset)?);
                    }
                }
            }
            Ok(Value::Array(out))
        }
        _ => Ok(Value::String(tool_result_text(part))),
    }
}

fn place_system_input(steps: &mut Vec<Value>, update: Value) {
    let at = steps
        .iter()
        .rposition(|s| s.get("type").and_then(Value::as_str) != Some("user_input"))
        .map(|i| i + 1)
        .unwrap_or(0);
    let mut to_insert = Vec::new();
    if at > 0 && steps[at - 1].get("type").and_then(Value::as_str) == Some("function_result") {
        to_insert.push(json!({
            "type": "model_output",
            "content": [{ "type": "text", "text": "…" }],
        }));
    }
    to_insert.push(update);
    if at == steps.len() {
        to_insert.push(json!({
            "type": "user_input",
            "content": [{ "type": "text", "text": "Continue." }],
        }));
    }
    steps.splice(at..at, to_insert);
}

fn lower_system_input(
    updates: &[SystemMessage],
    before: &[ToolEntry],
) -> (Vec<ToolEntry>, Option<Value>) {
    let mut content = Vec::new();
    for update in updates {
        for part in &update.content {
            content.push(json!({ "type": "text", "text": part.text }));
        }
    }

    let mut tools = before.to_vec();
    let mut added_names: HashSet<String> = HashSet::new();
    for update in updates {
        if let Some(changes) = &update.tools {
            for added in flatten_tools(&changes.add) {
                added_names.insert(added.name);
            }
            tools = fold_tools(&tools, &changes.add, &changes.remove);
        }
    }

    let flat_after = flatten_tools(&tools);
    let after_names: HashSet<&str> = flat_after.iter().map(|t| t.name.as_str()).collect();
    let removed: Vec<ToolDefinition> = flatten_tools(before)
        .into_iter()
        .filter(|t| added_names.contains(&t.name) || !after_names.contains(t.name.as_str()))
        .collect();
    let additions: Vec<ToolDefinition> = flat_after
        .into_iter()
        .filter(|t| added_names.contains(&t.name))
        .collect();

    if content.is_empty() && removed.is_empty() && additions.is_empty() {
        return (tools, None);
    }

    let mut step = Map::new();
    step.insert("type".into(), Value::String("system_input".into()));
    if !content.is_empty() {
        step.insert("content".into(), Value::Array(content));
    }
    if !removed.is_empty() {
        step.insert(
            "removed_tools".into(),
            Value::Array(
                removed
                    .iter()
                    .map(|t| json!({ "type": "function", "name": t.name }))
                    .collect(),
            ),
        );
    }
    if !additions.is_empty() {
        step.insert(
            "added_tools".into(),
            Value::Array(additions.iter().map(lower_tool).collect()),
        );
    }

    (tools, Some(Value::Object(step)))
}

fn lower_messages(request: &Request) -> Result<Vec<Value>> {
    let mut steps: Vec<Value> = Vec::new();
    let key = request.model.metadata_key();
    let native_system = request.model.capabilities().system_updates == Some(true);
    let mut held: Vec<SystemMessage> = Vec::new();
    let mut current_tools = request.tools.clone();

    let release = |held: &mut Vec<SystemMessage>,
                   current_tools: &mut Vec<ToolEntry>,
                   steps: &mut Vec<Value>| {
        if held.is_empty() {
            return;
        }
        let batch = std::mem::take(held);
        let (next_tools, step) = lower_system_input(&batch, current_tools);
        *current_tools = next_tools;
        if let Some(s) = step {
            place_system_input(steps, s);
        }
    };

    for message in &request.messages {
        match message {
            Message::System(sys) => {
                if native_system {
                    held.push(sys.clone());
                    continue;
                }
                if sys.content.is_empty() {
                    continue;
                }
                let text = wrap_system_update(&sys.content);
                steps.push(json!({
                    "type": "user_input",
                    "content": [{ "type": "text", "text": text }],
                }));
            }
            Message::User(user) => {
                let start = steps.len();
                for part in &user.content {
                    let content = match part {
                        UserContentPart::Text(t) => json!({ "type": "text", "text": t.text }),
                        UserContentPart::Media(m) => lower_media_content(&m.media)?,
                    };
                    append_turn_content(&mut steps, start, "user_input", content);
                }
            }
            Message::Assistant(assistant) => {
                if !assistant.content.is_empty() {
                    release(&mut held, &mut current_tools, &mut steps);
                }
                let start = steps.len();
                let mut has_signed_step = false;
                for part in &assistant.content {
                    match part {
                        AssistantContentPart::Text(t) => {
                            append_turn_content(
                                &mut steps,
                                start,
                                "model_output",
                                json!({ "type": "text", "text": t.text }),
                            );
                        }
                        AssistantContentPart::Media(m) => {
                            append_turn_content(
                                &mut steps,
                                start,
                                "model_output",
                                lower_media_content(&m.media)?,
                            );
                        }
                        AssistantContentPart::Reasoning(r) => {
                            let sig = interaction_signature(r.native.as_ref(), key);
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String("thought".into()));
                            if let Some(s) = sig {
                                obj.insert("signature".into(), Value::String(s.to_owned()));
                                has_signed_step = true;
                            }
                            if !r.text.is_empty() {
                                obj.insert(
                                    "summary".into(),
                                    json!([{ "type": "text", "text": r.text }]),
                                );
                            }
                            steps.push(Value::Object(obj));
                        }
                        AssistantContentPart::ToolCall(call)
                            if call.provider_executed == Some(true) =>
                        {
                            if !is_hosted_tool_name(&call.name) {
                                return Err(AiError::invalid_request(format!(
                                    "Google Interactions does not support replaying provider-executed tool call \"{}\"",
                                    call.name
                                )));
                            }
                            let sig = interaction_signature(call.native.as_ref(), key);
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String(format!("{}_call", call.name)));
                            obj.insert("id".into(), Value::String(call.id.clone()));
                            obj.insert("arguments".into(), call.input.clone());
                            if call.name == "google_search"
                                && let Some(st) = call
                                    .native
                                    .as_ref()
                                    .and_then(|m| m.get(key))
                                    .and_then(|m| m.get("searchType"))
                                    .and_then(Value::as_str)
                            {
                                obj.insert("search_type".into(), Value::String(st.to_owned()));
                            }
                            if let Some(s) = sig {
                                obj.insert("signature".into(), Value::String(s.to_owned()));
                                has_signed_step = true;
                            }
                            steps.push(Value::Object(obj));
                        }
                        AssistantContentPart::ToolCall(call) => {
                            let sig = interaction_signature(call.native.as_ref(), key);
                            let mut obj = Map::new();
                            obj.insert("type".into(), Value::String("function_call".into()));
                            obj.insert("id".into(), Value::String(call.id.clone()));
                            obj.insert("name".into(), Value::String(call.name.clone()));
                            obj.insert("arguments".into(), call.input.clone());
                            if let Some(s) = sig {
                                obj.insert("signature".into(), Value::String(s.to_owned()));
                                has_signed_step = true;
                            } else if !has_signed_step {
                                obj.insert(
                                    "signature".into(),
                                    Value::String(SKIP_THOUGHT_SIGNATURE_VALIDATOR.into()),
                                );
                            }
                            steps.push(Value::Object(obj));
                        }
                        AssistantContentPart::ToolResult(res)
                            if res.provider_executed == Some(true) =>
                        {
                            if !is_hosted_tool_name(&res.name) {
                                return Err(AiError::invalid_request(format!(
                                    "Google Interactions does not support replaying provider-executed tool result \"{}\"",
                                    res.name
                                )));
                            }
                            let sig = interaction_signature(res.native.as_ref(), key);
                            let saved = res
                                .native
                                .as_ref()
                                .and_then(|m| m.get(key))
                                .and_then(|m| m.get("result"))
                                .cloned();
                            let result = match saved {
                                Some(v) => v,
                                None => match &res.result {
                                    ToolResultValue::Json { value } => value.clone(),
                                    ToolResultValue::Text { value }
                                    | ToolResultValue::Error { value } => {
                                        Value::String(value.clone())
                                    }
                                    ToolResultValue::Content { .. } => lower_tool_result(res)?,
                                },
                            };
                            let mut obj = Map::new();
                            obj.insert(
                                "type".into(),
                                Value::String(format!("{}_result", res.name)),
                            );
                            obj.insert("call_id".into(), Value::String(res.id.clone()));
                            obj.insert("result".into(), result);
                            if matches!(res.result, ToolResultValue::Error { .. }) {
                                obj.insert("is_error".into(), Value::Bool(true));
                            }
                            if let Some(s) = sig {
                                obj.insert("signature".into(), Value::String(s.to_owned()));
                                has_signed_step = true;
                            }
                            steps.push(Value::Object(obj));
                        }
                        _ => {
                            return Err(AiError::invalid_request(
                                "google-interactions assistant messages only support text, media, reasoning, and tool-call content for now",
                            ));
                        }
                    }
                }
            }
            Message::Tool(tool_msg) => {
                for part in &tool_msg.content {
                    let mut obj = Map::new();
                    obj.insert("type".into(), Value::String("function_result".into()));
                    obj.insert("call_id".into(), Value::String(part.id.clone()));
                    obj.insert("name".into(), Value::String(part.name.clone()));
                    obj.insert("result".into(), lower_tool_result(part)?);
                    if matches!(part.result, ToolResultValue::Error { .. }) {
                        obj.insert("is_error".into(), Value::Bool(true));
                    }
                    steps.push(Value::Object(obj));
                }
            }
        }
    }

    release(&mut held, &mut current_tools, &mut steps);
    Ok(steps)
}

fn append_turn_content(steps: &mut Vec<Value>, start: usize, step_type: &str, content: Value) {
    let can_merge = steps.len() > start
        && steps
            .last()
            .and_then(|s| s.get("type"))
            .and_then(Value::as_str)
            == Some(step_type);
    if can_merge
        && let Some(arr) = steps
            .last_mut()
            .and_then(|s| s.get_mut("content"))
            .and_then(Value::as_array_mut)
    {
        arr.push(content);
        return;
    }
    steps.push(json!({ "type": step_type, "content": [content] }));
}

pub(crate) fn encode_interactions_body(request: &Request) -> Result<Map<String, Value>> {
    let definitions = flatten_tools(&request.tools);
    let lowered_tools: Vec<Value> = definitions
        .iter()
        .map(lower_request_tool)
        .collect::<Result<_>>()?;
    if request.top_k.is_some()
        || request.frequency_penalty.is_some()
        || request.presence_penalty.is_some()
    {
        return Err(AiError::invalid_request(
            "Google Interactions does not support topK, frequencyPenalty, or presencePenalty",
        ));
    }

    let native = &request.native;
    let store = native
        .get("store")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let previous_interaction_id = native
        .get("previousInteractionId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let thinking_level = native
        .get("thinkingLevel")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let thinking_summaries = native
        .get("thinkingSummaries")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let service_tier = native
        .get("serviceTier")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let safety_settings = native
        .get("safetySettings")
        .and_then(decode_safety_settings);

    let mut generation_config = Map::new();
    if let Some(max_tokens) = request.max_tokens {
        generation_config.insert("max_output_tokens".into(), Value::Number(max_tokens.into()));
    }
    if let Some(temp) = request.temperature.and_then(json_number_f64) {
        generation_config.insert("temperature".into(), temp);
    }
    if let Some(top_p) = request.top_p.and_then(json_number_f64) {
        generation_config.insert("top_p".into(), top_p);
    }
    if let Some(seed) = request.seed {
        generation_config.insert("seed".into(), Value::Number(seed.into()));
    }
    if let Some(stop) = &request.stop {
        generation_config.insert(
            "stop_sequences".into(),
            Value::Array(stop.iter().cloned().map(Value::String).collect()),
        );
    }
    if let Some(level) = thinking_level {
        generation_config.insert("thinking_level".into(), Value::String(level));
    }
    if let Some(summaries) = thinking_summaries {
        generation_config.insert("thinking_summaries".into(), Value::String(summaries));
    }
    if let Some(choice) = &request.tool_choice {
        let lowered = match choice {
            ToolChoice::Auto { .. } => Value::String("auto".into()),
            ToolChoice::None => Value::String("none".into()),
            ToolChoice::Required { .. } => Value::String("any".into()),
            ToolChoice::Tool { name, .. } => json!({
                "allowed_tools": { "mode": "any", "tools": [name] }
            }),
        };
        generation_config.insert("tool_choice".into(), lowered);
    }

    let mut body = Map::new();
    body.insert(
        "model".into(),
        Value::String(request.model.id().as_str().to_owned()),
    );
    body.insert("input".into(), Value::Array(lower_messages(request)?));
    body.insert("stream".into(), Value::Bool(true));
    body.insert("store".into(), Value::Bool(store));
    if let Some(prev) = previous_interaction_id {
        body.insert("previous_interaction_id".into(), Value::String(prev));
    }
    if !request.system.is_empty() {
        let text = request
            .system
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        body.insert("system_instruction".into(), Value::String(text));
    }
    if let Some(tier) = service_tier {
        body.insert("service_tier".into(), Value::String(tier));
    }
    if let Some(settings) = safety_settings {
        let mapped: Vec<Value> = settings
            .into_iter()
            .map(|s| {
                let kind = s
                    .category
                    .strip_prefix("HARM_CATEGORY_")
                    .unwrap_or(&s.category)
                    .to_ascii_lowercase();
                json!({
                    "type": kind,
                    "threshold": s.threshold.to_ascii_lowercase(),
                })
            })
            .collect();
        body.insert("safety_settings".into(), Value::Array(mapped));
    }
    if !lowered_tools.is_empty() {
        body.insert("tools".into(), Value::Array(lowered_tools));
    }
    body.insert("generation_config".into(), Value::Object(generation_config));
    Ok(body)
}

// =============================================================================
// Stream Decoding
// =============================================================================

#[derive(Debug, Clone, Default)]
struct RawInteractionsUsage {
    total_input_tokens: Option<u64>,
    total_cached_tokens: Option<u64>,
    total_output_tokens: Option<u64>,
    total_thought_tokens: Option<u64>,
    total_tokens: Option<u64>,
    raw_prompt_token: Option<u64>,
    web_searches: Option<u64>,
    raw: Map<String, Value>,
}

fn decode_usage(value: &Value) -> Option<RawInteractionsUsage> {
    let obj = value.as_object()?;
    let opt = |k: &str| obj.get(k).and_then(Value::as_u64);
    let web_searches = obj
        .get("grounding_tool_count")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|item| item.get("type").and_then(Value::as_str) == Some("google_search"))
        })
        .and_then(|item| item.get("count"))
        .and_then(Value::as_u64);
    Some(RawInteractionsUsage {
        total_input_tokens: opt("total_input_tokens"),
        total_cached_tokens: opt("total_cached_tokens"),
        total_output_tokens: opt("total_output_tokens"),
        total_thought_tokens: opt("total_thought_tokens"),
        total_tokens: opt("total_tokens"),
        raw_prompt_token: opt("raw_prompt_token"),
        web_searches,
        raw: obj.clone(),
    })
}

fn map_usage(
    usage: Option<&RawInteractionsUsage>,
    key: &str,
    continued: &[Option<RawInteractionsUsage>],
) -> Option<Usage> {
    if usage.is_none() && continued.iter().all(Option::is_none) {
        return None;
    }
    let first = if !continued.is_empty() {
        continued[0].as_ref()
    } else {
        usage
    };
    let mut hops: Vec<Option<&RawInteractionsUsage>> =
        continued.iter().map(Option::as_ref).collect();
    hops.push(usage);

    let sum = |f: fn(&RawInteractionsUsage) -> Option<u64>| -> Option<u64> {
        let mut acc: Option<u64> = None;
        for h in hops.iter().flatten() {
            acc = sum_tokens(acc, f(h));
        }
        acc
    };

    let input = first.and_then(|u| u.total_input_tokens);
    let cached = first.and_then(|u| u.total_cached_tokens);
    let reasoning = sum(|h| h.total_thought_tokens);
    let text = sum(|h| h.total_output_tokens);
    let output = if !continued.is_empty() {
        sum_tokens(text, reasoning)
    } else {
        text.map(|t| t.saturating_add(reasoning.unwrap_or(0)))
    };

    let total = if !continued.is_empty() {
        total_tokens(input, output, None)
    } else {
        usage.and_then(|u| u.total_tokens)
    };

    let raw_meta = if !continued.is_empty() {
        let mut m = Map::new();
        if let Some(v) = sum(|h| h.total_input_tokens) {
            m.insert("total_input_tokens".into(), Value::Number(v.into()));
        }
        if let Some(v) = sum(|h| h.total_cached_tokens) {
            m.insert("total_cached_tokens".into(), Value::Number(v.into()));
        }
        if let Some(v) = text {
            m.insert("total_output_tokens".into(), Value::Number(v.into()));
        }
        if let Some(v) = reasoning {
            m.insert("total_thought_tokens".into(), Value::Number(v.into()));
        }
        if let Some(v) = sum(|h| h.total_tokens) {
            m.insert("total_tokens".into(), Value::Number(v.into()));
        }
        m.insert("requests".into(), Value::Number((hops.len() as u64).into()));
        m
    } else {
        usage.map(|u| u.raw.clone()).unwrap_or_default()
    };

    let mut native = NativeMetadata::new();
    native.insert(key.to_owned(), raw_meta);

    Some(Usage {
        context_tokens: first.and_then(|u| u.raw_prompt_token).or(input),
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: subtract_tokens(input, cached),
        cache_read_input_tokens: cached,
        cache_write_input_tokens: None,
        reasoning_tokens: reasoning,
        total_tokens: total,
        web_searches: sum(|h| h.web_searches),
        cost: None,
        native: Some(native),
        ..Usage::default()
    })
}

#[derive(Debug, Clone)]
struct OutputStep {
    step_type: String,
    id: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    search_type: Option<String>,
    arguments: Option<Map<String, Value>>,
    result: Option<Value>,
    is_error: Option<bool>,
    signature: Option<String>,
    summary: Vec<String>,
    content: Vec<(String, Option<String>)>,
    raw: Value,
}

#[derive(Debug, Clone)]
enum WireDelta {
    Text(String),
    TextAnnotationDelta,
    ArgumentsDelta(String),
    ThoughtSignature(String),
    ThoughtSummary(String),
    HostedCall {
        delta_type: String,
        arguments: Option<Map<String, Value>>,
        signature: Option<String>,
    },
    HostedResult {
        delta_type: String,
        result: Option<Value>,
        is_error: Option<bool>,
        signature: Option<String>,
    },
    Unknown(String),
}

#[derive(Debug, Clone)]
struct InteractionError {
    code: Option<String>,
    message: Option<String>,
    raw: Value,
}

#[derive(Debug, Clone)]
struct WireInteraction {
    id: Option<String>,
    status: String,
    continuation_token: Option<String>,
    usage: Option<RawInteractionsUsage>,
    errors: Vec<InteractionError>,
    raw: Value,
}

#[derive(Debug, Clone)]
enum WireEvent {
    StepStart {
        index: i64,
        step: OutputStep,
    },
    StepDelta {
        index: i64,
        delta: WireDelta,
        raw_delta: Value,
    },
    StepStop {
        index: i64,
    },
    InteractionCreated {
        id: Option<String>,
    },
    InteractionStatusUpdate {
        interaction_id: Option<String>,
        status: String,
        continuation_token: Option<String>,
        usage: Option<RawInteractionsUsage>,
    },
    InteractionCompleted(WireInteraction),
    Error(Option<Value>),
    Unknown,
}

fn parse_wire_event(value: &Value) -> std::result::Result<WireEvent, ()> {
    let obj = value.as_object().ok_or(())?;
    let event_type = obj.get("event_type").and_then(Value::as_str).ok_or(())?;
    match event_type {
        "step.start" => {
            let index = obj.get("index").and_then(Value::as_i64).ok_or(())?;
            let step_val = obj.get("step").ok_or(())?;
            let step = parse_output_step(step_val)?;
            Ok(WireEvent::StepStart { index, step })
        }
        "step.delta" => {
            let index = obj.get("index").and_then(Value::as_i64).ok_or(())?;
            let delta_val = obj.get("delta").ok_or(())?;
            let delta = parse_delta(delta_val)?;
            Ok(WireEvent::StepDelta {
                index,
                delta,
                raw_delta: delta_val.clone(),
            })
        }
        "step.stop" => {
            let index = obj.get("index").and_then(Value::as_i64).ok_or(())?;
            Ok(WireEvent::StepStop { index })
        }
        "interaction.created" => {
            let inter = obj
                .get("interaction")
                .and_then(Value::as_object)
                .ok_or(())?;
            let id = match inter.get("id") {
                None => None,
                Some(Value::String(s)) => Some(s.clone()),
                _ => return Err(()),
            };
            Ok(WireEvent::InteractionCreated { id })
        }
        "interaction.status_update" => {
            let status = obj
                .get("status")
                .and_then(Value::as_str)
                .ok_or(())?
                .to_owned();
            let interaction_id = match obj.get("interaction_id") {
                None => None,
                Some(Value::String(s)) => Some(s.clone()),
                _ => return Err(()),
            };
            let continuation_token = match obj.get("continuation_token") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => (!s.is_empty()).then(|| s.clone()),
                _ => return Err(()),
            };
            let usage = obj.get("usage").and_then(decode_usage);
            Ok(WireEvent::InteractionStatusUpdate {
                interaction_id,
                status,
                continuation_token,
                usage,
            })
        }
        "interaction.completed" => {
            let inter_val = obj.get("interaction").ok_or(())?;
            let inter = inter_val.as_object().ok_or(())?;
            let status = inter
                .get("status")
                .and_then(Value::as_str)
                .ok_or(())?
                .to_owned();
            let id = match inter.get("id") {
                None => None,
                Some(Value::String(s)) => Some(s.clone()),
                _ => return Err(()),
            };
            let continuation_token = match inter.get("continuation_token") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => (!s.is_empty()).then(|| s.clone()),
                _ => return Err(()),
            };
            let usage = inter.get("usage").and_then(decode_usage);
            let mut errors = Vec::new();
            if let Some(err_arr) = inter.get("errors") {
                let arr = err_arr.as_array().ok_or(())?;
                for item in arr {
                    let eobj = item.as_object().ok_or(())?;
                    errors.push(InteractionError {
                        code: eobj.get("code").and_then(Value::as_str).map(str::to_owned),
                        message: eobj
                            .get("message")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        raw: item.clone(),
                    });
                }
            }
            Ok(WireEvent::InteractionCompleted(WireInteraction {
                id,
                status,
                continuation_token,
                usage,
                errors,
                raw: inter_val.clone(),
            }))
        }
        "error" => Ok(WireEvent::Error(obj.get("error").cloned())),
        _ => Ok(WireEvent::Unknown),
    }
}

fn parse_output_step(value: &Value) -> std::result::Result<OutputStep, ()> {
    let obj = value.as_object().ok_or(())?;
    let step_type = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or(())?
        .to_owned();
    let id = match obj.get("id") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Err(()),
    };
    let call_id = match obj.get("call_id") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Err(()),
    };
    let name = match obj.get("name") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Err(()),
    };
    let search_type = match obj.get("search_type") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Err(()),
    };
    let arguments = match obj.get("arguments") {
        None => None,
        Some(Value::Object(m)) => Some(m.clone()),
        _ => return Err(()),
    };
    let result = obj.get("result").cloned();
    let is_error = match obj.get("is_error") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        _ => return Err(()),
    };
    let signature = match obj.get("signature") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Err(()),
    };
    let mut summary = Vec::new();
    if let Some(sum_val) = obj.get("summary") {
        let arr = sum_val.as_array().ok_or(())?;
        for item in arr {
            let s = item.as_object().ok_or(())?;
            if s.get("type").and_then(Value::as_str) != Some("text") {
                return Err(());
            }
            let text = s.get("text").and_then(Value::as_str).ok_or(())?;
            summary.push(text.to_owned());
        }
    }
    let mut content = Vec::new();
    if let Some(c_val) = obj.get("content") {
        let arr = c_val.as_array().ok_or(())?;
        for item in arr {
            let c = item.as_object().ok_or(())?;
            let ty = c.get("type").and_then(Value::as_str).ok_or(())?.to_owned();
            let text = match c.get("text") {
                None => None,
                Some(Value::String(s)) => Some(s.clone()),
                _ => return Err(()),
            };
            content.push((ty, text));
        }
    }
    Ok(OutputStep {
        step_type,
        id,
        call_id,
        name,
        search_type,
        arguments,
        result,
        is_error,
        signature,
        summary,
        content,
        raw: value.clone(),
    })
}

fn parse_delta(value: &Value) -> std::result::Result<WireDelta, ()> {
    let obj = value.as_object().ok_or(())?;
    let ty = obj.get("type").and_then(Value::as_str).ok_or(())?;
    match ty {
        "text" => {
            let text = obj.get("text").and_then(Value::as_str).ok_or(())?;
            Ok(WireDelta::Text(text.to_owned()))
        }
        "text_annotation_delta" => Ok(WireDelta::TextAnnotationDelta),
        "arguments_delta" => {
            let args = obj.get("arguments").and_then(Value::as_str).ok_or(())?;
            Ok(WireDelta::ArgumentsDelta(args.to_owned()))
        }
        "thought_signature" => {
            let sig = obj.get("signature").and_then(Value::as_str).ok_or(())?;
            Ok(WireDelta::ThoughtSignature(sig.to_owned()))
        }
        "thought_summary" => {
            let c = obj.get("content").and_then(Value::as_object).ok_or(())?;
            if c.get("type").and_then(Value::as_str) != Some("text") {
                return Err(());
            }
            let text = c.get("text").and_then(Value::as_str).ok_or(())?;
            Ok(WireDelta::ThoughtSummary(text.to_owned()))
        }
        "google_search_call" | "url_context_call" | "code_execution_call" => {
            let arguments = match obj.get("arguments") {
                None => None,
                Some(Value::Object(m)) => Some(m.clone()),
                _ => return Err(()),
            };
            let signature = match obj.get("signature") {
                None => None,
                Some(Value::String(s)) => Some(s.clone()),
                _ => return Err(()),
            };
            Ok(WireDelta::HostedCall {
                delta_type: ty.to_owned(),
                arguments,
                signature,
            })
        }
        "google_search_result" | "url_context_result" | "code_execution_result" => {
            let result = obj.get("result").cloned();
            let is_error = match obj.get("is_error") {
                None => None,
                Some(Value::Bool(b)) => Some(*b),
                _ => return Err(()),
            };
            let signature = match obj.get("signature") {
                None => None,
                Some(Value::String(s)) => Some(s.clone()),
                _ => return Err(()),
            };
            Ok(WireDelta::HostedResult {
                delta_type: ty.to_owned(),
                result,
                is_error,
                signature,
            })
        }
        other => Ok(WireDelta::Unknown(other.to_owned())),
    }
}

fn invalid_stream_event(route: &str, body: Option<String>, http: Option<HttpContext>) -> AiError {
    let code = reported_code(body.as_deref(), http.as_ref());
    AiError::new(
        AiErrorReason::InvalidOutput {
            route: Some(ADAPTER.to_owned()),
        },
        format!("Invalid {route} stream event"),
    )
    .with_body(body)
    .with_http(http)
    .with_code(code)
}

fn incomplete_stream_error(body: Option<String>, http: Option<HttpContext>) -> AiError {
    let code = reported_code(body.as_deref(), http.as_ref());
    AiError::new(
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            retry_after: None,
        },
        "The provider response ended unexpectedly.",
    )
    .with_body(body)
    .with_http(http)
    .with_code(code)
}

fn failure_error(
    route: &str,
    code_str: Option<&str>,
    message: String,
    data: Option<Value>,
    raw_body: String,
    http: Option<HttpContext>,
) -> AiError {
    let normalized = code_str.map(|c| c.trim().to_ascii_uppercase().replace('-', "_"));
    if let Some(norm) = normalized.as_deref() {
        let reported = reported_code(Some(&raw_body), http.as_ref());
        if matches!(
            norm,
            "MALFORMED_FUNCTION_CALL"
                | "MALFORMED_TOOL_CALL"
                | "UNEXPECTED_TOOL_CALL"
                | "MALFORMED_RESPONSE"
        ) {
            return AiError::new(
                AiErrorReason::Provider {
                    problem: ProviderProblem::IncompleteStream,
                    retry_after: None,
                },
                message,
            )
            .with_code(reported)
            .with_body(Some(raw_body))
            .with_http(http);
        }
        if matches!(
            norm,
            "MISSING_THOUGHT_SIGNATURE" | "TOO_MANY_TOOL_CALLS" | "NO_IMAGE"
        ) {
            return AiError::new(
                AiErrorReason::InvalidOutput {
                    route: Some(route.to_owned()),
                },
                message,
            )
            .with_code(reported)
            .with_body(Some(raw_body))
            .with_http(http);
        }
        if norm == "CONTENT_BLOCKED" || is_gemini_content_filtered(norm) {
            return AiError::new(AiErrorReason::ContentFilter, message)
                .with_code(reported)
                .with_body(Some(raw_body))
                .with_http(http);
        }
    }
    classify_provider_failure(ProviderFailureInput {
        message,
        status: None,
        raw_body: Some(raw_body),
        data,
        http,
        retry_after_ms: None,
        rate_limit: None,
    })
}

fn step_metadata(key: &str, signature: Option<&str>) -> Option<NativeMetadata> {
    let sig = signature?;
    let mut inner = Map::new();
    inner.insert("interactionSignature".into(), Value::String(sig.to_owned()));
    let mut meta = NativeMetadata::new();
    meta.insert(key.to_owned(), inner);
    Some(meta)
}

struct ActiveTool {
    id: String,
    name: String,
    arguments: String,
    native: Option<NativeMetadata>,
}

struct ParserState {
    route: String,
    metadata_key: String,
    http: HttpContext,
    hop: usize,
    has_tool_calls: bool,
    terminal_emitted: bool,
    usage: Option<RawInteractionsUsage>,
    continued_usage: Vec<Option<RawInteractionsUsage>>,
    steps: BTreeMap<i64, OutputStep>,
    open_steps: HashSet<i64>,
    tools: BTreeMap<i64, ActiveTool>,
}

impl ParserState {
    fn new(route: String, metadata_key: String, http: HttpContext) -> Self {
        Self {
            route,
            metadata_key,
            http,
            hop: 0,
            has_tool_calls: false,
            terminal_emitted: false,
            usage: None,
            continued_usage: Vec::new(),
            steps: BTreeMap::new(),
            open_steps: HashSet::new(),
            tools: BTreeMap::new(),
        }
    }

    fn block_id(&self, index: i64) -> String {
        if self.hop == 0 {
            index.to_string()
        } else {
            format!("{}:{index}", self.hop)
        }
    }

    fn begin_next_request(&mut self) -> Result<Vec<StreamEvent>> {
        self.tools.clear();
        let mut events = Vec::new();
        let steps = std::mem::take(&mut self.steps);
        let open = std::mem::take(&mut self.open_steps);
        for (index, step) in steps {
            if !open.contains(&index) {
                continue;
            }
            let id = self.block_id(index);
            if step.step_type == "thought" {
                events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                    id,
                    text: None,
                    native: step_metadata(&self.metadata_key, step.signature.as_deref()),
                }));
            } else if step.step_type == "model_output" {
                events.push(StreamEvent::TextEnd(TextEndEvent {
                    id,
                    text: None,
                    native: None,
                }));
            }
        }
        self.hop += 1;
        let prev = self.usage.take();
        self.continued_usage.push(prev);
        Ok(events)
    }

    fn step(&mut self, raw: &Value, raw_str: &str) -> Result<(Vec<StreamEvent>, bool)> {
        let event = parse_wire_event(raw).map_err(|()| {
            invalid_stream_event(
                &self.route,
                Some(raw_str.to_owned()),
                Some(self.http.clone()),
            )
        })?;
        self.step_event(&event, raw, raw_str)
    }

    fn step_event(
        &mut self,
        event: &WireEvent,
        _raw: &Value,
        raw_str: &str,
    ) -> Result<(Vec<StreamEvent>, bool)> {
        match event {
            WireEvent::StepStart { index, step } => {
                let mut events = Vec::new();
                let id = self.block_id(*index);
                let meta = step_metadata(&self.metadata_key, step.signature.as_deref());
                match step.step_type.as_str() {
                    "thought" => {
                        events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                            id: id.clone(),
                            native: meta,
                        }));
                        for text in &step.summary {
                            events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                                id: id.clone(),
                                text: text.clone(),
                                native: None,
                            }));
                        }
                        self.open_steps.insert(*index);
                    }
                    "model_output" => {
                        events.push(StreamEvent::TextStart(TextStartEvent {
                            id: id.clone(),
                            native: None,
                        }));
                        for (part_type, text) in &step.content {
                            if part_type != "text" {
                                return Err(AiError::invalid_output(
                                    ADAPTER,
                                    format!("Unsupported Interactions output: {part_type}"),
                                    Some(serde_json::to_string(&step.raw).unwrap_or_default()),
                                ));
                            }
                            if let Some(t) = text
                                && !t.is_empty()
                            {
                                events.push(StreamEvent::TextDelta(TextDeltaEvent {
                                    id: id.clone(),
                                    text: t.clone(),
                                    native: None,
                                }));
                            }
                        }
                        self.open_steps.insert(*index);
                    }
                    "function_call" => {
                        let (Some(call_id), Some(name)) = (
                            step.id.as_ref().filter(|s| !s.is_empty()),
                            step.name.as_ref().filter(|s| !s.is_empty()),
                        ) else {
                            return Err(AiError::invalid_output(
                                ADAPTER,
                                "Interactions function call lacks id or name",
                                Some(serde_json::to_string(&step.raw).unwrap_or_default()),
                            ));
                        };
                        let initial_args = step
                            .arguments
                            .as_ref()
                            .filter(|m| !m.is_empty())
                            .map(|m| serde_json::to_string(m).unwrap_or_default())
                            .unwrap_or_default();
                        self.tools.insert(
                            *index,
                            ActiveTool {
                                id: call_id.clone(),
                                name: name.clone(),
                                arguments: initial_args,
                                native: meta.clone(),
                            },
                        );
                        events.push(StreamEvent::ToolInputStart(ToolInputStartEvent {
                            id: call_id.clone(),
                            name: name.clone(),
                            namespace: None,
                            provider_executed: None,
                            native: meta,
                        }));
                    }
                    other if hosted_call_name(other).is_some() => {
                        if step.id.as_deref().is_none_or(str::is_empty) {
                            return Err(AiError::invalid_output(
                                ADAPTER,
                                format!("Interactions {other} lacks id"),
                                Some(serde_json::to_string(&step.raw).unwrap_or_default()),
                            ));
                        }
                    }
                    other if hosted_result_name(other).is_some() => {
                        if step.call_id.as_deref().is_none_or(str::is_empty) {
                            return Err(AiError::invalid_output(
                                ADAPTER,
                                format!("Interactions {other} lacks call_id"),
                                Some(serde_json::to_string(&step.raw).unwrap_or_default()),
                            ));
                        }
                    }
                    other => {
                        return Err(AiError::invalid_output(
                            ADAPTER,
                            format!("Unsupported Interactions step: {other}"),
                            Some(serde_json::to_string(&step.raw).unwrap_or_default()),
                        ));
                    }
                }
                self.steps.insert(*index, step.clone());
                Ok((events, false))
            }
            WireEvent::StepDelta {
                index,
                delta,
                raw_delta,
            } => {
                let Some(step) = self.steps.get_mut(index) else {
                    return Err(AiError::invalid_output(
                        ADAPTER,
                        "Interactions delta without step.start",
                        Some(serde_json::to_string(raw_delta).unwrap_or_default()),
                    ));
                };
                let step_type = step.step_type.clone();
                match (delta, step_type.as_str()) {
                    (WireDelta::Text(text), "model_output") => {
                        let id = self.block_id(*index);
                        Ok((
                            vec![StreamEvent::TextDelta(TextDeltaEvent {
                                id,
                                text: text.clone(),
                                native: None,
                            })],
                            false,
                        ))
                    }
                    (WireDelta::TextAnnotationDelta, "model_output") => Ok((Vec::new(), false)),
                    (WireDelta::ThoughtSummary(text), "thought") => {
                        let id = self.block_id(*index);
                        Ok((
                            vec![StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                                id,
                                text: text.clone(),
                                native: None,
                            })],
                            false,
                        ))
                    }
                    (WireDelta::ThoughtSignature(sig), _) => {
                        step.signature = Some(sig.clone());
                        let meta = step_metadata(&self.metadata_key, Some(sig.as_str()));
                        if let Some(tool) = self.tools.get_mut(index) {
                            tool.native = meta;
                        }
                        Ok((Vec::new(), false))
                    }
                    (WireDelta::ArgumentsDelta(args), "function_call") => {
                        let Some(tool) = self.tools.get_mut(index) else {
                            return Err(AiError::invalid_output(
                                ADAPTER,
                                "Interactions arguments without function call",
                                Some(serde_json::to_string(raw_delta).unwrap_or_default()),
                            ));
                        };
                        if args.is_empty() {
                            return Ok((Vec::new(), false));
                        }
                        tool.arguments.push_str(args);
                        Ok((
                            vec![StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
                                id: tool.id.clone(),
                                name: tool.name.clone(),
                                namespace: None,
                                text: args.clone(),
                            })],
                            false,
                        ))
                    }
                    (
                        WireDelta::HostedCall {
                            delta_type,
                            arguments,
                            signature,
                        },
                        st,
                    ) if delta_type == st => {
                        if let Some(args) = arguments {
                            let target = step.arguments.get_or_insert_with(Map::new);
                            for (k, v) in args {
                                target.insert(k.clone(), v.clone());
                            }
                        }
                        if let Some(sig) = signature {
                            step.signature = Some(sig.clone());
                        }
                        Ok((Vec::new(), false))
                    }
                    (
                        WireDelta::HostedResult {
                            delta_type,
                            result,
                            is_error,
                            signature,
                        },
                        st,
                    ) if delta_type == st => {
                        if let Some(next_res) = result {
                            match (&mut step.result, next_res) {
                                (Some(Value::String(cur)), Value::String(add)) => {
                                    cur.push_str(add);
                                }
                                (Some(Value::Array(cur)), Value::Array(add)) => {
                                    cur.extend(add.iter().cloned());
                                }
                                _ => step.result = Some(next_res.clone()),
                            }
                        }
                        if let Some(err) = is_error {
                            step.is_error = Some(*err);
                        }
                        if let Some(sig) = signature {
                            step.signature = Some(sig.clone());
                        }
                        Ok((Vec::new(), false))
                    }
                    (other, _) => {
                        let kind = match other {
                            WireDelta::Text(_) => "text",
                            WireDelta::TextAnnotationDelta => "text_annotation_delta",
                            WireDelta::ArgumentsDelta(_) => "arguments_delta",
                            WireDelta::ThoughtSignature(_) => "thought_signature",
                            WireDelta::ThoughtSummary(_) => "thought_summary",
                            WireDelta::HostedCall { delta_type, .. }
                            | WireDelta::HostedResult { delta_type, .. } => delta_type.as_str(),
                            WireDelta::Unknown(raw_ty) => raw_ty.as_str(),
                        };
                        Err(AiError::invalid_output(
                            ADAPTER,
                            format!("Unsupported Interactions delta: {kind}"),
                            Some(serde_json::to_string(raw_delta).unwrap_or_default()),
                        ))
                    }
                }
            }
            WireEvent::StepStop { index } => {
                let Some(step) = self.steps.get(index) else {
                    return Err(AiError::invalid_output(
                        ADAPTER,
                        "Interactions step.stop without step.start",
                        None,
                    ));
                };
                self.open_steps.remove(index);
                let id = self.block_id(*index);
                match step.step_type.as_str() {
                    "thought" => Ok((
                        vec![StreamEvent::ReasoningEnd(ReasoningEndEvent {
                            id,
                            text: None,
                            native: step_metadata(&self.metadata_key, step.signature.as_deref()),
                        })],
                        false,
                    )),
                    "model_output" => Ok((
                        vec![StreamEvent::TextEnd(TextEndEvent {
                            id,
                            text: None,
                            native: None,
                        })],
                        false,
                    )),
                    other if hosted_call_name(other).is_some() => {
                        let name = hosted_call_name(other).unwrap_or_default();
                        let Some(call_id) = step.id.as_ref().filter(|s| !s.is_empty()) else {
                            return Ok((Vec::new(), false));
                        };
                        let mut inner = Map::new();
                        if let Some(sig) = step.signature.as_deref().filter(|s| !s.is_empty()) {
                            inner.insert(
                                "interactionSignature".into(),
                                Value::String(sig.to_owned()),
                            );
                        }
                        if let Some(st) = step.search_type.as_deref().filter(|s| !s.is_empty()) {
                            inner.insert("searchType".into(), Value::String(st.to_owned()));
                        }
                        let native = (!inner.is_empty()).then(|| {
                            let mut meta = NativeMetadata::new();
                            meta.insert(self.metadata_key.clone(), inner);
                            meta
                        });
                        Ok((
                            vec![StreamEvent::ToolCall(ToolCallEvent {
                                id: call_id.clone(),
                                name: name.to_owned(),
                                namespace: None,
                                input: Value::Object(step.arguments.clone().unwrap_or_default()),
                                provider_executed: Some(true),
                                native,
                            })],
                            false,
                        ))
                    }
                    other if hosted_result_name(other).is_some() => {
                        let name = hosted_result_name(other).unwrap_or_default();
                        let Some(call_id) = step.call_id.as_ref().filter(|s| !s.is_empty()) else {
                            return Ok((Vec::new(), false));
                        };
                        let raw = step.result.clone().unwrap_or_else(|| {
                            if name == "code_execution" {
                                Value::String(String::new())
                            } else {
                                Value::Array(Vec::new())
                            }
                        });
                        let is_error = step.is_error == Some(true);
                        let mut inner = Map::new();
                        if let Some(sig) = step.signature.as_deref().filter(|s| !s.is_empty()) {
                            inner.insert(
                                "interactionSignature".into(),
                                Value::String(sig.to_owned()),
                            );
                        }
                        if is_error && !raw.is_string() {
                            inner.insert("result".into(), raw.clone());
                        }
                        let native = (!inner.is_empty()).then(|| {
                            let mut meta = NativeMetadata::new();
                            meta.insert(self.metadata_key.clone(), inner);
                            meta
                        });
                        let result = if is_error {
                            ToolResultValue::Error {
                                value: match raw {
                                    Value::String(s) => s,
                                    other => serde_json::to_string(&other).unwrap_or_default(),
                                },
                            }
                        } else {
                            ToolResultValue::Json { value: raw }
                        };
                        Ok((
                            vec![StreamEvent::ToolResult(ToolResultEvent {
                                id: call_id.clone(),
                                name: name.to_owned(),
                                namespace: None,
                                result,
                                provider_executed: Some(true),
                                native,
                            })],
                            false,
                        ))
                    }
                    _ => {
                        let mut events = Vec::new();
                        if let Some(tool) = self.tools.remove(index) {
                            self.has_tool_calls = true;
                            events.push(StreamEvent::ToolInputEnd(ToolInputEndEvent {
                                id: tool.id.clone(),
                                name: tool.name.clone(),
                                namespace: None,
                                native: tool.native.clone(),
                            }));
                            events.push(tool_call_from_json_text(
                                tool.id,
                                tool.name,
                                None,
                                tool.arguments,
                                None,
                                tool.native,
                            ));
                        }
                        Ok((events, false))
                    }
                }
            }
            WireEvent::InteractionStatusUpdate { usage, .. } => {
                if let Some(u) = usage {
                    self.usage = Some(u.clone());
                }
                Ok((Vec::new(), false))
            }
            WireEvent::InteractionCreated { .. } | WireEvent::Unknown => Ok((Vec::new(), false)),
            WireEvent::Error(err_val) => {
                let detail_obj = err_val.as_ref().and_then(Value::as_object);
                let code = detail_obj.and_then(|o| {
                    o.get("code")
                        .and_then(Value::as_str)
                        .or_else(|| o.get("error_type").and_then(Value::as_str))
                });
                let msg = detail_obj
                    .and_then(|o| o.get("message"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| provider_error_message(raw_str))
                    .unwrap_or_else(|| "Google Interactions stream error".to_owned());
                Err(failure_error(
                    &self.route,
                    code,
                    msg,
                    err_val.clone(),
                    raw_str.to_owned(),
                    Some(self.http.clone()),
                ))
            }
            WireEvent::InteractionCompleted(interaction) => {
                if interaction.status == CONTINUATION {
                    if let Some(u) = &interaction.usage {
                        self.usage = Some(u.clone());
                    }
                    return Ok((Vec::new(), false));
                }
                if interaction.status == "failed" || interaction.status == "cancelled" {
                    let messages: Vec<&str> = interaction
                        .errors
                        .iter()
                        .filter_map(|e| {
                            e.message
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        })
                        .collect();
                    let coded = interaction
                        .errors
                        .iter()
                        .find(|e| e.code.as_deref().is_some_and(|c| !c.is_empty()));
                    let msg = if !messages.is_empty() {
                        messages.join("\n")
                    } else {
                        format!("Google Interactions {}", interaction.status)
                    };
                    let data = coded
                        .map(|e| e.raw.clone())
                        .unwrap_or_else(|| interaction.raw.clone());
                    return Err(failure_error(
                        &self.route,
                        coded.and_then(|e| e.code.as_deref()),
                        msg,
                        Some(data),
                        raw_str.to_owned(),
                        Some(self.http.clone()),
                    ));
                }
                if !matches!(
                    interaction.status.as_str(),
                    "completed" | "requires_action" | "incomplete"
                ) {
                    return Err(AiError::invalid_output(
                        ADAPTER,
                        format!(
                            "Unexpected terminal Interactions status: {}",
                            interaction.status
                        ),
                        Some(raw_str.to_owned()),
                    ));
                }

                self.tools.clear();
                let open = std::mem::take(&mut self.open_steps);
                let mut events = Vec::new();
                for (&index, step) in &self.steps {
                    if open.contains(&index) && step.step_type == "thought" {
                        events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                            id: self.block_id(index),
                            text: None,
                            native: None,
                        }));
                    }
                }
                for (&index, step) in &self.steps {
                    if open.contains(&index) && step.step_type == "model_output" {
                        events.push(StreamEvent::TextEnd(TextEndEvent {
                            id: self.block_id(index),
                            text: None,
                            native: None,
                        }));
                    }
                }
                let reason = if interaction.status == "requires_action"
                    || (interaction.status == "completed" && self.has_tool_calls)
                {
                    FinishReason::ToolCalls
                } else if interaction.status == "incomplete" {
                    FinishReason::Length
                } else {
                    FinishReason::Stop
                };
                let usage = map_usage(
                    interaction.usage.as_ref().or(self.usage.as_ref()),
                    &self.metadata_key,
                    &self.continued_usage,
                );
                let native = interaction.id.as_ref().map(|id| {
                    let mut inner = Map::new();
                    inner.insert("interactionId".into(), Value::String(id.clone()));
                    let mut meta = NativeMetadata::new();
                    meta.insert(self.metadata_key.clone(), inner);
                    meta
                });
                events.push(StreamEvent::Finish(FinishEvent {
                    finish: FinishDetails::new(reason).with_raw(&interaction.status),
                    usage,
                    message: None,
                    native,
                }));
                self.terminal_emitted = true;
                Ok((events, true))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use bytes::Bytes;

    use crate::Client;
    use crate::providers::google::Google;
    use crate::schema::events::StreamEvent;
    use crate::schema::request::Request;
    use crate::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};

    struct StaticSseTransport(&'static str);

    impl Transport for StaticSseTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            let body = Bytes::from_static(self.0.as_bytes());
            Box::pin(async move {
                let mut headers = BTreeMap::new();
                headers.insert("content-type".to_owned(), "text/event-stream".to_owned());
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(futures_util::stream::iter(vec![Ok(body)])),
                })
            })
        }
    }

    #[tokio::test]
    async fn execute_stream_drains_raw_before_continuation_error() {
        let sse = "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_1\",\"status\":\"requires_continuation\"}}\n\n";
        let client = Client::builder()
            .transport(Arc::new(StaticSseTransport(sse)))
            .build()
            .unwrap();
        let model = Google::from_env()
            .api_key("test")
            .interactions("gemini-2.5-flash");
        let mut req = Request::prompt(model, "hi");
        req.include_raw = true;

        let mut stream = client.stream(req).await.expect("open stream");
        let first = stream.next().await;
        assert!(
            matches!(first, Some(Ok(StreamEvent::Raw(_)))),
            "expected Raw event before continuation error, got {first:?}"
        );
        let second = stream.next().await;
        assert!(
            matches!(second, Some(Err(_))),
            "expected continuation error after Raw, got {second:?}"
        );
        let third = stream.next().await;
        assert!(
            third.is_none(),
            "expected stream to end after Err, got {third:?}"
        );
    }

    struct SequenceSseTransport {
        responses: std::sync::Mutex<std::collections::VecDeque<&'static str>>,
        requests: std::sync::Mutex<Vec<HttpRequest>>,
    }

    impl SequenceSseTransport {
        fn new(responses: Vec<&'static str>) -> Self {
            Self {
                responses: std::sync::Mutex::new(responses.into()),
                requests: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl Transport for SequenceSseTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            self.requests.lock().unwrap().push(request);
            let sse = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected extra request");
            let body = Bytes::from_static(sse.as_bytes());
            Box::pin(async move {
                let mut headers = BTreeMap::new();
                headers.insert("content-type".to_owned(), "text/event-stream".to_owned());
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(futures_util::stream::iter(vec![Ok(body)])),
                })
            })
        }
    }

    fn test_parser() -> super::ParserState {
        super::ParserState::new(
            "google/interactions".to_owned(),
            "google".to_owned(),
            crate::error::HttpContext {
                url: "https://example.test/v1beta/interactions".to_owned(),
                status: 200,
                headers: BTreeMap::new(),
            },
        )
    }

    #[test]
    fn completed_closes_open_thought_and_text_blocks_before_finish() {
        let mut parser = test_parser();
        let frames = [
            serde_json::json!({"event_type":"step.start","index":0,"step":{"type":"thought","summary":[{"type":"text","text":"hmm"}]}}),
            serde_json::json!({"event_type":"step.start","index":1,"step":{"type":"model_output","content":[{"type":"text","text":"hi"}]}}),
            serde_json::json!({"event_type":"interaction.completed","interaction":{"id":"int_1","status":"completed"}}),
        ];
        let mut last = Vec::new();
        for f in &frames {
            let (events, _) = parser.step(f, &f.to_string()).unwrap();
            last = events;
        }
        assert_eq!(last.len(), 3, "got {last:?}");
        assert!(
            matches!(&last[0], StreamEvent::ReasoningEnd(e) if e.id == "0" && e.native.is_none())
        );
        assert!(matches!(&last[1], StreamEvent::TextEnd(e) if e.id == "1" && e.native.is_none()));
        assert!(matches!(&last[2], StreamEvent::Finish(_)));
    }

    #[test]
    fn error_event_falls_back_to_error_type_when_code_is_null_or_non_string() {
        for code in [serde_json::Value::Null, serde_json::json!(400)] {
            let mut parser = test_parser();
            let frame = serde_json::json!({
                "event_type": "error",
                "error": { "code": code, "error_type": "MISSING_THOUGHT_SIGNATURE", "message": "oops" }
            });
            let err = parser.step(&frame, &frame.to_string()).unwrap_err();
            assert!(
                matches!(
                    err.reason(),
                    crate::error::AiErrorReason::InvalidOutput { .. }
                ),
                "expected InvalidOutput for code={code}, got {err:?}"
            );
        }
    }

    #[test]
    fn failed_interaction_skips_empty_error_code() {
        let mut parser = test_parser();
        let frame = serde_json::json!({
            "event_type": "interaction.completed",
            "interaction": {
                "id": "int_1",
                "status": "failed",
                "errors": [
                    { "code": "", "message": "first" },
                    { "code": "CONTENT_BLOCKED", "message": "second" }
                ]
            }
        });
        let err = parser.step(&frame, &frame.to_string()).unwrap_err();
        assert!(
            matches!(err.reason(), crate::error::AiErrorReason::ContentFilter),
            "expected ContentFilter, got {err:?}"
        );
    }

    #[test]
    fn function_call_rejects_empty_id_or_name_and_skips_empty_arg_delta() {
        for step in [
            serde_json::json!({"type":"function_call","id":"","name":"lookup"}),
            serde_json::json!({"type":"function_call","id":"c1","name":""}),
        ] {
            let mut parser = test_parser();
            let frame = serde_json::json!({"event_type":"step.start","index":0,"step":step});
            let err = parser.step(&frame, &frame.to_string()).unwrap_err();
            assert!(
                matches!(
                    err.reason(),
                    crate::error::AiErrorReason::InvalidOutput { .. }
                ),
                "expected InvalidOutput, got {err:?}"
            );
        }

        let mut parser = test_parser();
        let start = serde_json::json!({"event_type":"step.start","index":0,"step":{"type":"function_call","id":"c1","name":"lookup"}});
        parser.step(&start, &start.to_string()).unwrap();
        let empty_delta = serde_json::json!({"event_type":"step.delta","index":0,"delta":{"type":"arguments_delta","arguments":""}});
        let (events, _) = parser.step(&empty_delta, &empty_delta.to_string()).unwrap();
        assert!(
            events.is_empty(),
            "expected no ToolInputDelta, got {events:?}"
        );
    }

    #[tokio::test]
    async fn empty_continuation_token_owner_and_signature_are_treated_as_absent() {
        // Empty continuation_token on requires_continuation fails with InvalidOutput instead of resuming.
        let sse = "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_1\",\"status\":\"requires_continuation\",\"continuation_token\":\"\"}}\n\n";
        let client = Client::builder()
            .transport(Arc::new(StaticSseTransport(sse)))
            .build()
            .unwrap();
        let model = Google::from_env()
            .api_key("test")
            .interactions("gemini-2.5-flash");
        let mut stream = client.stream(Request::prompt(model, "hi")).await.unwrap();
        let err = stream.next().await.unwrap().unwrap_err();
        assert!(
            matches!(
                err.reason(),
                crate::error::AiErrorReason::InvalidOutput { .. }
            ),
            "expected InvalidOutput for empty continuation_token, got {err:?}"
        );

        // Empty signature does not mark content_since_token, and empty owner does not set previous_interaction_id.
        let hop1 = concat!(
            "data: {\"event_type\":\"interaction.created\",\"interaction\":{\"id\":\"\"}}\n\n",
            "data: {\"event_type\":\"interaction.status_update\",\"status\":\"in_progress\",\"continuation_token\":\"tok_1\"}\n\n",
            "data: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"thought\",\"signature\":\"\"}}\n\n",
        );
        let hop2 = "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_2\",\"status\":\"completed\"}}\n\n";
        let transport = Arc::new(SequenceSseTransport::new(vec![hop1, hop2]));
        let client = Client::builder()
            .transport(transport.clone())
            .build()
            .unwrap();
        let model = Google::from_env()
            .api_key("test")
            .interactions("gemini-2.5-flash");
        let req = Request::prompt(model, "hi")
            .provider_options(super::GoogleInteractionsOptions::default().store(true));
        let mut stream = client.stream(req).await.unwrap();
        while let Some(item) = stream.next().await {
            item.unwrap();
        }
        let reqs = transport.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2, "expected continuation hop");
        let body2: serde_json::Value =
            serde_json::from_slice(reqs[1].body.as_ref().unwrap()).unwrap();
        assert_eq!(
            body2.get("continuation_token").and_then(|v| v.as_str()),
            Some("tok_1")
        );
        assert!(
            body2.get("previous_interaction_id").is_none(),
            "body2={body2}"
        );
        assert!(body2.get("input").is_some(), "body2={body2}");
    }

    #[tokio::test]
    async fn continuation_hop_reapplies_custom_auth_after_body_change() {
        let hop1 = "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_1\",\"status\":\"requires_continuation\",\"continuation_token\":\"tok_1\"}}\n\n";
        let hop2 = "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_2\",\"status\":\"completed\"}}\n\n";
        let transport = Arc::new(SequenceSseTransport::new(vec![hop1, hop2]));
        let client = Client::builder()
            .transport(transport.clone())
            .build()
            .unwrap();
        let provider = crate::provider::Provider::builder("google")
            .base_url("https://example.test/v1beta")
            .auth(crate::provider::AuthSource::custom(|req, _| {
                let len = req.body.as_ref().map_or(0, Bytes::len);
                req.set_header("x-body-len", len.to_string());
                Ok(())
            }))
            .api(super::api())
            .build()
            .unwrap();
        let model = provider.try_model("gemini-2.5-flash").unwrap();
        let mut stream = client.stream(Request::prompt(model, "hi")).await.unwrap();
        while let Some(item) = stream.next().await {
            item.unwrap();
        }
        let reqs = transport.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        for (i, req) in reqs.iter().enumerate() {
            let expected = req.body.as_ref().unwrap().len().to_string();
            assert_eq!(
                req.headers.get("x-body-len").map(String::as_str),
                Some(expected.as_str()),
                "hop {i} signature mismatch"
            );
        }
    }
}
