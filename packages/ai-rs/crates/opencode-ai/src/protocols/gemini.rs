//! Google Gemini GenerateContent wire protocol (`POST /models/{id}:streamGenerateContent?alt=sse`).
//!
//! Port of `packages/ai/src/protocols/gemini.ts` — shared by Google AI Studio, Vertex AI Gemini,
//! and OpenCode Zen/Go Gemini routes. Includes strict response `role` decoding (`"user" | "model"`),
//! Gemini JSON Schema normalization, thought signature round-tripping, and transparent multi-request
//! `CONTINUATION` / network-drop resume.

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use futures_util::StreamExt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::{Api, CompiledRequest, LanguageProtocol};
use crate::classify::{ProviderFailureInput, classify_provider_failure, reported_code};
use crate::client::{RunOptions, apply_request_auth};
use crate::error::{AiError, AiErrorReason, HttpContext, ProviderProblem, Result};
use crate::protocols::shared::{
    fit_thinking_budget, flatten_tools, generate_tool_call_id, is_gemini_content_filtered,
    is_http_url, json_number_f64, subtract_tokens, sum_tokens, tool_file_media, tool_result_text,
    total_tokens, wrap_system_update,
};
use crate::schema::events::{
    EventStream, FinishEvent, MediaEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent, ToolCallEvent,
    Usage, UsageCost, UsageCostSource,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::media::{MediaAsset, MediaSource};
use crate::schema::messages::{AssistantContentPart, Message, ToolCallPart, UserContentPart};
use crate::schema::options::{
    CachePolicy, NativeMap, NativeMetadata, TimeoutOptions, ToolSchemaSanitizer,
};
use crate::schema::request::TextRequest;
use crate::schema::tools::{ToolChoice, ToolDefinition, ToolResultContentPart, ToolResultValue};
use crate::transport::sse::{SseOptions, SseStream};
use crate::transport::{BoxFuture, ExecutedResponse, HttpMiddleware, RequestExecutor};

pub const ADAPTER: &str = "gemini";
pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
const CONTINUATION: &str = "CONTINUATION";
// Matches Google's GenAI SDKs (Python, JS, and Go).
const MAX_STREAM_RECONNECTS_WITHOUT_PROGRESS: usize = 3;
// Google documents this sentinel for replaying function calls after their original signature was lost.
pub const SKIP_THOUGHT_SIGNATURE_VALIDATOR: &str = "skip_thought_signature_validator";
// Gemini 2.5 rejects a budget under the model's minimum: 512 on Flash-Lite, the highest, and 128 on Pro.
const MIN_THINKING_BUDGET: i64 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolCallIdMode {
    Keep,
    Omit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamPhase {
    Reading,
    Done,
}

fn routes_legacy_tool_media(model_id: &str) -> bool {
    let bytes = model_id.as_bytes();
    if bytes.len() < 10 {
        return false;
    }
    for i in 0..=bytes.len() - 10 {
        if bytes[i..i + 8].eq_ignore_ascii_case(b"gemini-2")
            && matches!(bytes[i + 8], b'.' | b'-')
            && bytes[i + 9] == b'5'
            && bytes.get(i + 10).is_none_or(|b| matches!(b, b'.' | b'-'))
        {
            return true;
        }
    }
    false
}

fn tool_call_id_mode(model_id: &str) -> ToolCallIdMode {
    let bytes = model_id.as_bytes();
    let rest = if bytes.len() >= 12 && bytes[..12].eq_ignore_ascii_case(b"gemini-live-") {
        &model_id[12..]
    } else if bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"gemini-") {
        &model_id[7..]
    } else {
        return ToolCallIdMode::Keep;
    };
    let digits_end = rest
        .as_bytes()
        .iter()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(rest.len());
    if digits_end == 0 {
        return ToolCallIdMode::Keep;
    }
    match rest[..digits_end].parse::<u32>() {
        Ok(major) if major < 3 => ToolCallIdMode::Omit,
        _ => ToolCallIdMode::Keep,
    }
}

/// Safety setting shared by Gemini GenerateContent and Google Interactions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetySetting {
    /// Category.
    pub category: String,
    /// Threshold.
    pub threshold: String,
}

impl SafetySetting {
    /// Create a new `SafetySetting`.
    pub fn new(category: impl Into<String>, threshold: impl Into<String>) -> Self {
        Self {
            category: category.into(),
            threshold: threshold.into(),
        }
    }
}

/// Typed `thinkingConfig` for Gemini GenerateContent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeminiThinkingConfig {
    /// Thinking budget.
    #[serde(rename = "thinkingBudget", skip_serializing_if = "Option::is_none")]
    pub thinking_budget: Option<i64>,
    /// Include thoughts.
    #[serde(rename = "includeThoughts", skip_serializing_if = "Option::is_none")]
    pub include_thoughts: Option<bool>,
    /// Thinking level.
    #[serde(rename = "thinkingLevel", skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
}

impl GeminiThinkingConfig {
    /// Set budget.
    pub fn budget(mut self, budget: i64) -> Self {
        self.thinking_budget = Some(budget);
        self
    }

    /// Set include thoughts.
    pub fn include_thoughts(mut self, include: bool) -> Self {
        self.include_thoughts = Some(include);
        self
    }

    /// Set level.
    pub fn level(mut self, level: impl Into<String>) -> Self {
        self.thinking_level = Some(level.into());
        self
    }
}

/// Typed provider-native options for Gemini GenerateContent. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GeminiOptions {
    /// Cached content.
    #[serde(rename = "cachedContent", skip_serializing_if = "Option::is_none")]
    pub cached_content: Option<String>,
    /// Safety settings.
    #[serde(rename = "safetySettings", skip_serializing_if = "Option::is_none")]
    pub safety_settings: Option<Vec<SafetySetting>>,
    /// Service tier.
    #[serde(rename = "serviceTier", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<crate::schema::options::ServiceTier>,
    /// Thinking config.
    #[serde(rename = "thinkingConfig", skip_serializing_if = "Option::is_none")]
    pub thinking_config: Option<GeminiThinkingConfig>,
}

impl GeminiOptions {
    /// Set cached content.
    pub fn cached_content(mut self, cached_content: impl Into<String>) -> Self {
        self.cached_content = Some(cached_content.into());
        self
    }

    /// Set safety settings.
    pub fn safety_settings(mut self, settings: impl IntoIterator<Item = SafetySetting>) -> Self {
        self.safety_settings = Some(settings.into_iter().collect());
        self
    }

    /// Set Gemini service tier.
    pub fn service_tier(mut self, tier: impl Into<crate::schema::options::ServiceTier>) -> Self {
        self.service_tier = Some(tier.into());
        self
    }

    /// Set thinking config.
    pub fn thinking_config(mut self, config: GeminiThinkingConfig) -> Self {
        self.thinking_config = Some(config);
        self
    }
}

impl From<GeminiOptions> for NativeMap {
    fn from(options: GeminiOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// Google Gemini GenerateContent protocol implementation.
pub struct GeminiProtocol;

/// Construct the canonical `generate-content` [`Api`] handle.
pub fn api() -> Api {
    Api::language("generate-content", Arc::new(GeminiProtocol))
}

impl LanguageProtocol for GeminiProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn media_support(&self) -> Option<crate::MediaSupport> {
        Some(crate::MediaSupport::ALL)
    }

    fn path(&self) -> &'static str {
        "/models/{model}:streamGenerateContent?alt=sse"
    }

    fn path_for(&self, request: &TextRequest) -> Cow<'static, str> {
        Cow::Owned(format!(
            "/models/{}:streamGenerateContent?alt=sse",
            request.model.id()
        ))
    }

    fn sanitizer(&self) -> Option<ToolSchemaSanitizer> {
        Some(ToolSchemaSanitizer::Gemini)
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        encode_gemini_body(request)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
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
                                Ok(events) => {
                                    if include_raw {
                                        pending.push_back(StreamEvent::Raw(RawEvent {
                                            data: raw_json,
                                        }));
                                    }
                                    pending.extend(events);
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
                            pending.extend(state.finish());
                        }
                    }
                }
            },
        );
        EventStream::new(stream)
    }

    fn execute_stream<'a>(
        &'a self,
        request: &'a TextRequest,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutOptions,
        options: &'a RunOptions,
    ) -> BoxFuture<'a, Result<EventStream>> {
        execute_gemini_stream(
            request.clone(),
            compiled,
            executor.clone(),
            timeouts,
            options.middlewares.clone(),
        )
    }
}

/// Execute a Gemini request with transparent multi-request `CONTINUATION` and network-drop resume.
///
/// Reused by Vertex AI Gemini so both hosts share one continuation engine.
pub(crate) fn execute_gemini_stream(
    request: TextRequest,
    compiled: CompiledRequest,
    executor: RequestExecutor,
    timeouts: TimeoutOptions,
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
        let state = ParserState::new(
            route.clone(),
            request.model.metadata_key().to_owned(),
            first_http.clone(),
        );
        let sse = SseStream::new(first_response.body, SseOptions::default());

        struct Resume {
            token: String,
            reconnects_without_progress: usize,
            last_error: Option<(String, HttpContext)>,
        }

        struct ContinuationDriver {
            request: TextRequest,
            compiled: CompiledRequest,
            executor: RequestExecutor,
            timeouts: TimeoutOptions,
            call_middlewares: Vec<Arc<dyn HttpMiddleware>>,
            sse: SseStream<crate::transport::TimedBodyStream>,
            parser: ParserState,
            pending: VecDeque<StreamEvent>,
            resume: Option<Resume>,
            hop_token: Option<String>,
            hop_finish: Option<String>,
            hop_dropped: Option<AiError>,
            finished: bool,
        }

        let driver = ContinuationDriver {
            request,
            compiled,
            executor,
            timeouts,
            call_middlewares,
            sse,
            parser: state,
            pending: VecDeque::new(),
            resume: None,
            hop_token: None,
            hop_finish: None,
            hop_dropped: None,
            finished: false,
        };

        let stream = futures_util::stream::unfold(driver, |mut drv| async move {
            loop {
                if let Some(ev) = drv.pending.pop_front() {
                    return Some((Ok(ev), drv));
                }
                if drv.finished {
                    return None;
                }

                match drv.sse.next().await {
                    Some(Ok(frame)) => {
                        let raw_json: Value = match serde_json::from_str(&frame.data) {
                            Ok(v) => v,
                            Err(_) => {
                                drv.finished = true;
                                let err = invalid_stream_event(
                                    &drv.parser.route,
                                    Some(frame.data),
                                    Some(drv.parser.http.clone()),
                                );
                                return Some((Err(err), drv));
                            }
                        };

                        // Track continuation checkpoints and candidate finish reason for this hop.
                        if let Some(candidate) = raw_json
                            .get("candidates")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_object)
                        {
                            let candidate_finish = terminal_finish_reason(
                                candidate.get("finishReason").and_then(Value::as_str),
                            );
                            let candidate_token = candidate
                                .get("continuationToken")
                                .and_then(Value::as_str)
                                .filter(|tok| !tok.is_empty())
                                .map(str::to_owned);
                            if let Some(tok) = candidate_token {
                                drv.hop_token = Some(tok);
                            } else if candidate_finish.is_some() {
                                drv.hop_token = None;
                            }
                            if let Some(reason) = candidate_finish {
                                drv.hop_finish = Some(reason.to_owned());
                            }
                        }

                        match drv.parser.step(&raw_json, &frame.data) {
                            Ok(events) => {
                                if drv.request.include_raw {
                                    drv.pending
                                        .push_back(StreamEvent::Raw(RawEvent { data: raw_json }));
                                }
                                drv.pending.extend(events);
                            }
                            Err(err) => {
                                drv.finished = true;
                                return Some((Err(err), drv));
                            }
                        }
                    }
                    Some(Err(err)) => {
                        if matches!(err.reason(), AiErrorReason::Network { .. }) {
                            drv.hop_dropped = Some(err);
                            // Fall through to end-of-hop check below.
                            match handle_hop_end(&mut drv).await {
                                Ok(true) => continue,
                                Ok(false) => {
                                    drv.finished = true;
                                    drv.pending.extend(drv.parser.finish());
                                    continue;
                                }
                                Err(e) => {
                                    drv.finished = true;
                                    return Some((Err(e), drv));
                                }
                            }
                        }
                        // Timeouts and other non-Network errors terminate immediately without resuming.
                        drv.finished = true;
                        return Some((Err(err), drv));
                    }
                    None => match handle_hop_end(&mut drv).await {
                        Ok(true) => continue,
                        Ok(false) => {
                            drv.finished = true;
                            drv.pending.extend(drv.parser.finish());
                            continue;
                        }
                        Err(e) => {
                            drv.finished = true;
                            return Some((Err(e), drv));
                        }
                    },
                }
            }

            async fn handle_hop_end(drv: &mut ContinuationDriver) -> Result<bool> {
                let token = drv.hop_token.take();
                let finish_reason = drv.hop_finish.take();
                let dropped = drv.hop_dropped.take();
                let needs_continuation = finish_reason.as_deref() == Some(CONTINUATION);
                let resumable = finish_reason.is_none() || needs_continuation;
                let prev_token = drv.resume.as_ref().map(|r| r.token.as_str());
                let new_token = token.as_deref() != prev_token;

                if let Some(tok) = token.as_ref()
                    && resumable
                    && (!needs_continuation || new_token)
                {
                    let reconnects_without_progress = if new_token {
                        0
                    } else {
                        drv.resume
                            .as_ref()
                            .map_or(0, |r| r.reconnects_without_progress)
                            + 1
                    };
                    let last_error = dropped
                        .as_ref()
                        .map(|e| {
                            (
                                e.message().to_owned(),
                                e.http().cloned().unwrap_or_else(|| drv.parser.http.clone()),
                            )
                        })
                        .or_else(|| {
                            if new_token {
                                None
                            } else {
                                drv.resume.as_ref().and_then(|r| r.last_error.clone())
                            }
                        });

                    if reconnects_without_progress > MAX_STREAM_RECONNECTS_WITHOUT_PROGRESS {
                        let (message, http) = last_error.unwrap_or_else(|| {
                            (
                                "Gemini stream ended without advancing its continuation token"
                                    .to_owned(),
                                drv.parser.http.clone(),
                            )
                        });
                        let code = reported_code(None, Some(&http));
                        return Err(AiError::new(
                            AiErrorReason::Provider {
                                problem: ProviderProblem::IncompleteStream,
                                retry_after: None,
                            },
                            message,
                        )
                        .with_http(Some(http))
                        .with_code(code));
                    }

                    let tok = tok.clone();
                    drv.resume = Some(Resume {
                        token: tok.clone(),
                        reconnects_without_progress,
                        last_error,
                    });
                    drv.parser.begin_next_request();
                    let mut next_body = drv.compiled.body.clone();
                    next_body.insert("continuationToken".into(), Value::String(tok));
                    let bytes = serde_json::to_vec(&next_body).map_err(|err| {
                        AiError::invalid_request(format!(
                            "Failed to serialize continuation body: {err}"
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
                    return Ok(true);
                }

                if let Some(err) = dropped {
                    return Err(err);
                }
                if needs_continuation {
                    if token.is_none() {
                        return Err(AiError::new(
                            AiErrorReason::InvalidOutput {
                                route: Some(drv.parser.route.clone()),
                            },
                            "Gemini continued the response without a token",
                        )
                        .with_http(Some(drv.parser.http.clone())));
                    }
                    // Fail explicitly because `finish()` emits a terminal event once `finish_reason` or `continued_usage` is set.
                    let http = Some(drv.parser.http.clone());
                    let code = reported_code(None, http.as_ref());
                    return Err(AiError::new(
                        AiErrorReason::Provider {
                            problem: ProviderProblem::IncompleteStream,
                            retry_after: None,
                        },
                        "Gemini continued the response with a repeated token",
                    )
                    .with_http(http)
                    .with_code(code));
                }
                Ok(false)
            }
        });

        Ok(EventStream::new(stream))
    })
}

// =============================================================================
// Request Lowering
// =============================================================================

pub(crate) fn decode_safety_settings(value: &Value) -> Option<Vec<SafetySetting>> {
    let arr = value.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object()?;
        let category = obj.get("category")?.as_str()?;
        let threshold = obj.get("threshold")?.as_str()?;
        out.push(SafetySetting {
            category: category.to_owned(),
            threshold: threshold.to_owned(),
        });
    }
    Some(out)
}

fn decode_thinking_config(value: &Value, max_tokens: Option<u64>) -> Option<Map<String, Value>> {
    let obj = value.as_object()?;
    let mut out = Map::new();
    if let Some(budget) = obj
        .get("thinkingBudget")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
    {
        let fitted = fit_thinking_budget(budget as i64, max_tokens, MIN_THINKING_BUDGET);
        out.insert("thinkingBudget".into(), Value::Number(fitted.into()));
    }
    let include = obj
        .get("includeThoughts")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    out.insert("includeThoughts".into(), Value::Bool(include));
    if let Some(level) = obj.get("thinkingLevel").and_then(Value::as_str) {
        out.insert("thinkingLevel".into(), Value::String(level.to_owned()));
    }
    Some(out)
}

/// Encode a canonical [`TextRequest`] into a Gemini `GenerateContent` JSON body.
pub(crate) fn encode_gemini_body(request: &TextRequest) -> Result<Map<String, Value>> {
    let definitions = flatten_tools(&request.tools);
    let has_tools = !definitions.is_empty();
    let native = &request.native_raw;

    let cached_content = native
        .get("cachedContent")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let safety_settings = native
        .get("safetySettings")
        .and_then(decode_safety_settings);
    let service_tier = native
        .get("serviceTier")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let thinking_config = native
        .get("thinkingConfig")
        .and_then(|v| decode_thinking_config(v, request.max_tokens));

    let mut generation_config = Map::new();
    if let Some(max_tokens) = request.max_tokens {
        generation_config.insert("maxOutputTokens".into(), Value::Number(max_tokens.into()));
    }
    if let Some(temp) = request.temperature.and_then(json_number_f64) {
        generation_config.insert("temperature".into(), temp);
    }
    if let Some(top_p) = request.top_p.and_then(json_number_f64) {
        generation_config.insert("topP".into(), top_p);
    }
    if let Some(top_k) = request.top_k {
        generation_config.insert("topK".into(), Value::Number(top_k.into()));
    }
    if let Some(fp) = request.frequency_penalty.and_then(json_number_f64) {
        generation_config.insert("frequencyPenalty".into(), fp);
    }
    if let Some(pp) = request.presence_penalty.and_then(json_number_f64) {
        generation_config.insert("presencePenalty".into(), pp);
    }
    if let Some(seed) = request.seed {
        generation_config.insert("seed".into(), Value::Number(seed.into()));
    }
    if let Some(stop) = &request.stop {
        generation_config.insert(
            "stopSequences".into(),
            Value::Array(stop.iter().cloned().map(Value::String).collect()),
        );
    }
    if let Some(tc) = thinking_config {
        generation_config.insert("thinkingConfig".into(), Value::Object(tc));
    }

    let mut body = Map::new();
    // Gemini Developer API only; Vertex AI (and gateways that may route to it) reject cacheControl.
    if matches!(request.cache, Some(CachePolicy::None)) && request.model.provider() == "google" {
        body.insert("cacheControl".into(), json!({ "mode": "OFF" }));
    }
    if let Some(cc) = cached_content {
        body.insert("cachedContent".into(), Value::String(cc));
    }
    body.insert("contents".into(), Value::Array(lower_messages(request)?));
    if let Some(settings) = safety_settings {
        body.insert(
            "safetySettings".into(),
            Value::Array(
                settings
                    .into_iter()
                    .map(|s| json!({ "category": s.category, "threshold": s.threshold }))
                    .collect(),
            ),
        );
    }
    if let Some(tier) = service_tier {
        body.insert("serviceTier".into(), Value::String(tier));
    }
    if !request.system.is_empty() {
        let parts: Vec<Value> = request
            .system
            .iter()
            .map(|p| json!({ "text": p.text }))
            .collect();
        body.insert("systemInstruction".into(), json!({ "parts": parts }));
    }
    if has_tools {
        let decls: Vec<Value> = definitions.iter().map(lower_tool).collect();
        body.insert(
            "tools".into(),
            Value::Array(vec![json!({ "functionDeclarations": decls })]),
        );
    }
    if has_tools && let Some(choice) = &request.tool_choice {
        body.insert("toolConfig".into(), lower_tool_config(choice));
    }
    if !generation_config.is_empty() {
        body.insert("generationConfig".into(), Value::Object(generation_config));
    }

    Ok(body)
}

fn lower_tool(tool: &ToolDefinition) -> Value {
    json!({
        "name": tool.name,
        "description": tool.description,
        "parametersJsonSchema": tool.input_schema,
    })
}

fn lower_tool_config(choice: &ToolChoice) -> Value {
    match choice {
        ToolChoice::Auto { .. } => json!({ "functionCallingConfig": { "mode": "AUTO" } }),
        ToolChoice::None => json!({ "functionCallingConfig": { "mode": "NONE" } }),
        ToolChoice::Required { .. } => json!({ "functionCallingConfig": { "mode": "ANY" } }),
        ToolChoice::Tool { name, .. } => json!({
            "functionCallingConfig": {
                "mode": "ANY",
                "allowedFunctionNames": [name],
            }
        }),
    }
}

fn thought_signature<'a>(metadata: Option<&'a NativeMetadata>, key: &str) -> Option<&'a str> {
    metadata?
        .get(key)?
        .get("thoughtSignature")
        .and_then(Value::as_str)
}

pub(crate) fn lower_gemini_media(route: &str, asset: &MediaAsset) -> Result<Map<String, Value>> {
    let file_uri = match &asset.source {
        MediaSource::Url { url }
            if asset.media_type.to_ascii_lowercase().starts_with("video/") && is_http_url(url) =>
        {
            Some(url.as_str())
        }
        MediaSource::Ref { provider, id } if provider == "google" => Some(id.as_str()),
        _ => None,
    };
    if let Some(uri) = file_uri {
        let mut obj = Map::new();
        obj.insert(
            "fileData".into(),
            json!({ "mimeType": asset.media_type, "fileUri": uri }),
        );
        return Ok(obj);
    }
    if let Some(b64) = asset.inline_base64() {
        let mut obj = Map::new();
        obj.insert(
            "inlineData".into(),
            json!({ "mimeType": asset.media_type, "data": b64 }),
        );
        return Ok(obj);
    }
    let source_kind = match &asset.source {
        MediaSource::Url { .. } => "url",
        MediaSource::Ref { .. } => "ref",
        _ => "unknown",
    };
    Err(AiError::invalid_request(format!(
        "{route} requires inline media (bytes or base64); {source_kind} sources must be materialized first"
    )))
}

fn lower_tool_call(call: &ToolCallPart, id_mode: ToolCallIdMode, signature: Option<&str>) -> Value {
    let mut fc = Map::new();
    if id_mode == ToolCallIdMode::Keep {
        fc.insert("id".into(), Value::String(call.id.clone()));
    }
    fc.insert("name".into(), Value::String(call.name.clone()));
    fc.insert("args".into(), call.input.clone());

    let mut part = Map::new();
    part.insert("functionCall".into(), Value::Object(fc));
    if let Some(sig) = signature {
        part.insert("thoughtSignature".into(), Value::String(sig.to_owned()));
    }
    Value::Object(part)
}

fn has_function_response(turn: &Value) -> bool {
    turn.get("parts")
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts.iter().any(|p| {
                p.as_object()
                    .is_some_and(|o| o.contains_key("functionResponse"))
            })
        })
}

fn lower_messages(request: &TextRequest) -> Result<Vec<Value>> {
    let mut contents: Vec<Value> = Vec::new();
    let metadata_key = request.model.metadata_key();
    let id_mode = tool_call_id_mode(request.model.id());
    let legacy_tool_media = routes_legacy_tool_media(request.model.id());
    let mut pending_media: Vec<Value> = Vec::new();

    let flush_media = |contents: &mut Vec<Value>, pending_media: &mut Vec<Value>| {
        if pending_media.is_empty() {
            return;
        }
        let mut parts = Vec::with_capacity(pending_media.len() + 1);
        parts.push(json!({ "text": "Attached media from tool result:" }));
        parts.append(pending_media);
        contents.push(json!({ "role": "user", "parts": parts }));
    };

    for message in &request.messages {
        if !matches!(message, Message::Tool(_)) {
            flush_media(&mut contents, &mut pending_media);
        }

        match message {
            Message::System(sys) => {
                if sys.content.is_empty() {
                    continue;
                }
                let text = wrap_system_update(&sys.content);
                let merge_prev = contents.last().is_some_and(|prev| {
                    prev.get("role").and_then(Value::as_str) == Some("user")
                        && !has_function_response(prev)
                });
                if merge_prev {
                    if let Some(parts) = contents
                        .last_mut()
                        .and_then(|v| v.get_mut("parts"))
                        .and_then(Value::as_array_mut)
                    {
                        parts.push(json!({ "text": text }));
                    }
                } else {
                    contents.push(json!({ "role": "user", "parts": [{ "text": text }] }));
                }
            }
            Message::User(user) => {
                let mut parts = Vec::with_capacity(user.content.len());
                for part in &user.content {
                    match part {
                        UserContentPart::Text(t) => parts.push(json!({ "text": t.text })),
                        UserContentPart::Media(m) => {
                            parts.push(Value::Object(lower_gemini_media("Gemini", &m.media)?));
                        }
                    }
                }
                contents.push(json!({ "role": "user", "parts": parts }));
            }
            Message::Assistant(assistant) => {
                let mut parts = Vec::with_capacity(assistant.content.len());
                let mut has_signed_tool_call = false;
                for part in &assistant.content {
                    match part {
                        AssistantContentPart::Text(t) => {
                            let mut obj = Map::new();
                            obj.insert("text".into(), Value::String(t.text.clone()));
                            if let Some(sig) = thought_signature(t.native.as_ref(), metadata_key) {
                                obj.insert(
                                    "thoughtSignature".into(),
                                    Value::String(sig.to_owned()),
                                );
                            }
                            parts.push(Value::Object(obj));
                        }
                        AssistantContentPart::Media(m) => {
                            let mut obj = lower_gemini_media("Gemini", &m.media)?;
                            if let Some(sig) = thought_signature(m.native.as_ref(), metadata_key) {
                                obj.insert(
                                    "thoughtSignature".into(),
                                    Value::String(sig.to_owned()),
                                );
                            }
                            parts.push(Value::Object(obj));
                        }
                        AssistantContentPart::Reasoning(r) => {
                            let mut obj = Map::new();
                            obj.insert("text".into(), Value::String(r.text.clone()));
                            obj.insert("thought".into(), Value::Bool(true));
                            if let Some(sig) = thought_signature(r.native.as_ref(), metadata_key) {
                                obj.insert(
                                    "thoughtSignature".into(),
                                    Value::String(sig.to_owned()),
                                );
                            }
                            parts.push(Value::Object(obj));
                        }
                        AssistantContentPart::ToolCall(call) => {
                            let sig = thought_signature(call.native.as_ref(), metadata_key);
                            let effective_sig = sig
                                .or((!has_signed_tool_call)
                                    .then_some(SKIP_THOUGHT_SIGNATURE_VALIDATOR));
                            parts.push(lower_tool_call(call, id_mode, effective_sig));
                            if sig.is_some() {
                                has_signed_tool_call = true;
                            }
                        }
                        _ => {
                            return Err(AiError::invalid_request(
                                "Gemini assistant messages only support text, reasoning, tool-call, and media content for now",
                            ));
                        }
                    }
                }
                contents.push(json!({ "role": "model", "parts": parts }));
            }
            Message::Tool(tool_msg) => {
                let mut parts = Vec::with_capacity(tool_msg.content.len());
                for part in &tool_msg.content {
                    match &part.result {
                        ToolResultValue::Content { value } => {
                            let mut texts = Vec::new();
                            let mut nested_media = Vec::new();
                            for item in value {
                                match item {
                                    ToolResultContentPart::Text { text } => {
                                        texts.push(text.as_str())
                                    }
                                    ToolResultContentPart::File {
                                        uri, data, mime, ..
                                    } => {
                                        let asset =
                                            tool_file_media(uri.as_deref(), data.as_deref(), mime);
                                        let lowered = lower_gemini_media("Gemini", &asset)?;
                                        if legacy_tool_media || lowered.contains_key("fileData") {
                                            pending_media.push(Value::Object(lowered));
                                        } else {
                                            nested_media.push(Value::Object(lowered));
                                        }
                                    }
                                }
                            }
                            let mut fr = Map::new();
                            if id_mode == ToolCallIdMode::Keep {
                                fr.insert("id".into(), Value::String(part.id.clone()));
                            }
                            fr.insert("name".into(), Value::String(part.name.clone()));
                            fr.insert(
                                "response".into(),
                                json!({ "name": part.name, "content": texts.join("\n") }),
                            );
                            if !nested_media.is_empty() {
                                fr.insert("parts".into(), Value::Array(nested_media));
                            }
                            parts.push(json!({ "functionResponse": fr }));
                        }
                        _ => {
                            let mut fr = Map::new();
                            if id_mode == ToolCallIdMode::Keep {
                                fr.insert("id".into(), Value::String(part.id.clone()));
                            }
                            fr.insert("name".into(), Value::String(part.name.clone()));
                            fr.insert(
                                "response".into(),
                                json!({ "name": part.name, "content": tool_result_text(part) }),
                            );
                            parts.push(json!({ "functionResponse": fr }));
                        }
                    }
                }
                let merge_prev = contents.last().is_some_and(|prev| {
                    prev.get("role").and_then(Value::as_str) == Some("user")
                        && has_function_response(prev)
                });
                if merge_prev {
                    if let Some(prev_parts) = contents
                        .last_mut()
                        .and_then(|v| v.get_mut("parts"))
                        .and_then(Value::as_array_mut)
                    {
                        prev_parts.extend(parts);
                    }
                } else {
                    contents.push(json!({ "role": "user", "parts": parts }));
                }
            }
        }
    }

    flush_media(&mut contents, &mut pending_media);
    Ok(contents)
}

// =============================================================================
// Stream Parsing
// =============================================================================

#[derive(Debug, Clone, Default)]
struct RawGeminiUsage {
    cached_content_token_count: Option<u64>,
    thoughts_token_count: Option<u64>,
    prompt_token_count: Option<u64>,
    tool_use_prompt_token_count: Option<u64>,
    candidates_token_count: Option<u64>,
    total_token_count: Option<u64>,
    cost: Option<f64>,
    raw: Map<String, Value>,
}

fn decode_usage(value: &Value) -> Option<RawGeminiUsage> {
    let obj = value.as_object()?;
    let opt_u64 = |k: &str| obj.get(k).and_then(Value::as_u64);
    let cost = obj
        .get("cost")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0);
    Some(RawGeminiUsage {
        cached_content_token_count: opt_u64("cachedContentTokenCount"),
        thoughts_token_count: opt_u64("thoughtsTokenCount"),
        prompt_token_count: opt_u64("promptTokenCount"),
        tool_use_prompt_token_count: opt_u64("toolUsePromptTokenCount"),
        candidates_token_count: opt_u64("candidatesTokenCount"),
        total_token_count: opt_u64("totalTokenCount"),
        cost,
        raw: obj.clone(),
    })
}

fn map_usage(usage: Option<&RawGeminiUsage>, metadata_key: &str) -> Option<Usage> {
    let u = usage?;
    map_usage_with_metadata(u, metadata_key, u.raw.clone())
}

fn map_usage_with_metadata(
    u: &RawGeminiUsage,
    metadata_key: &str,
    metadata: Map<String, Value>,
) -> Option<Usage> {
    let prompt_tokens = sum_tokens(u.prompt_token_count, u.tool_use_prompt_token_count);
    let cached = u.cached_content_token_count;
    let thoughts = u.thoughts_token_count;
    let visible = u.candidates_token_count;
    let non_cached = subtract_tokens(prompt_tokens, cached);
    let output_tokens = visible.map(|v| v.saturating_add(thoughts.unwrap_or(0)));
    let total = total_tokens(prompt_tokens, output_tokens, u.total_token_count);
    let mut native = NativeMetadata::new();
    native.insert(metadata_key.to_owned(), metadata);
    Some(Usage {
        context_tokens: None,
        input_tokens: prompt_tokens,
        output_tokens,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cached,
        cache_write_input_tokens: None,
        reasoning_tokens: thoughts,
        total_tokens: total,
        web_searches: None,
        cost: u.cost.map(|usd| UsageCost {
            usd,
            source: UsageCostSource::Provider,
        }),
        native: Some(native),
        ..Usage::default()
    })
}

fn map_continued_usage(hops: &[RawGeminiUsage], metadata_key: &str) -> Option<Usage> {
    let first = hops.first()?;
    let sum_u64 = |f: fn(&RawGeminiUsage) -> Option<u64>| -> Option<u64> {
        let mut acc: Option<u64> = None;
        for h in hops {
            acc = sum_tokens(acc, f(h));
        }
        acc
    };
    let sum_cost = || -> Option<f64> {
        let mut any = false;
        let mut total = 0.0;
        for h in hops {
            if let Some(c) = h.cost {
                any = true;
                total += c;
            }
        }
        any.then_some(total)
    };
    let summed_prompt = sum_u64(|h| h.prompt_token_count);
    let summed_tool_prompt = sum_u64(|h| h.tool_use_prompt_token_count);
    let summed_cached = sum_u64(|h| h.cached_content_token_count);
    let summed_candidates = sum_u64(|h| h.candidates_token_count);
    let summed_thoughts = sum_u64(|h| h.thoughts_token_count);
    let summed_total = sum_u64(|h| h.total_token_count);

    let combined = RawGeminiUsage {
        prompt_token_count: first.prompt_token_count,
        tool_use_prompt_token_count: first.tool_use_prompt_token_count,
        cached_content_token_count: first.cached_content_token_count,
        candidates_token_count: summed_candidates,
        thoughts_token_count: summed_thoughts,
        total_token_count: None,
        cost: sum_cost(),
        raw: Map::new(),
    };

    let mut meta = Map::new();
    if let Some(v) = summed_prompt {
        meta.insert("promptTokenCount".into(), Value::Number(v.into()));
    }
    if let Some(v) = summed_tool_prompt {
        meta.insert("toolUsePromptTokenCount".into(), Value::Number(v.into()));
    }
    if let Some(v) = summed_cached {
        meta.insert("cachedContentTokenCount".into(), Value::Number(v.into()));
    }
    if let Some(v) = summed_candidates {
        meta.insert("candidatesTokenCount".into(), Value::Number(v.into()));
    }
    if let Some(v) = summed_thoughts {
        meta.insert("thoughtsTokenCount".into(), Value::Number(v.into()));
    }
    if let Some(v) = summed_total {
        meta.insert("totalTokenCount".into(), Value::Number(v.into()));
    }
    meta.insert("requests".into(), Value::Number((hops.len() as u64).into()));

    map_usage_with_metadata(&combined, metadata_key, meta)
}

fn terminal_finish_reason(reason: Option<&str>) -> Option<&str> {
    reason.filter(|r| !r.is_empty() && *r != "FINISH_REASON_UNSPECIFIED")
}

fn is_recoverable_finish_reason(reason: &str) -> bool {
    matches!(
        reason,
        "MALFORMED_RESPONSE" | "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL"
    )
}

fn map_finish_reason(finish_reason: Option<&str>, has_tool_calls: bool) -> FinishReason {
    match finish_reason {
        None => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Unknown
            }
        }
        Some("STOP") => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
        Some("MAX_TOKENS") => FinishReason::Length,
        Some(r) if is_gemini_content_filtered(r) => FinishReason::ContentFilter,
        Some(
            "MALFORMED_FUNCTION_CALL"
            | "UNEXPECTED_TOOL_CALL"
            | "NO_IMAGE"
            | "TOO_MANY_TOOL_CALLS"
            | "MISSING_THOUGHT_SIGNATURE"
            | "MALFORMED_RESPONSE",
        ) => FinishReason::Error,
        Some(_) => FinishReason::Unknown,
    }
}

fn signature_metadata(key: &str, signature: Option<&str>) -> Option<NativeMetadata> {
    let sig = signature?;
    let mut inner = Map::new();
    inner.insert("thoughtSignature".into(), Value::String(sig.to_owned()));
    let mut meta = NativeMetadata::new();
    meta.insert(key.to_owned(), inner);
    Some(meta)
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

/// Intentionally strict Gemini response `role` decoder (`"user"` | `"model"` only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GeminiResponseRole {
    User,
    Model,
}

impl GeminiResponseRole {
    fn parse_optional(value: Option<&Value>) -> std::result::Result<Option<Self>, ()> {
        match value {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if s == "user" => Ok(Some(Self::User)),
            Some(Value::String(s)) if s == "model" => Ok(Some(Self::Model)),
            _ => Err(()),
        }
    }
}

enum DecodedPart<'a> {
    Text {
        text: &'a str,
        thought: bool,
        signature: Option<&'a str>,
    },
    InlineData {
        mime_type: &'a str,
        data: &'a str,
        signature: Option<&'a str>,
    },
    FunctionCall {
        id: Option<&'a str>,
        name: &'a str,
        args: Value,
        signature: Option<&'a str>,
    },
    Ignored,
}

fn decode_response_part<'a>(value: &'a Value) -> std::result::Result<DecodedPart<'a>, ()> {
    let obj = value.as_object().ok_or(())?;
    let is_known = obj.contains_key("text")
        || obj.contains_key("inlineData")
        || obj.contains_key("functionCall")
        || obj.contains_key("functionResponse");
    if !is_known {
        return Ok(DecodedPart::Ignored);
    }

    let signature = match obj.get("thoughtSignature") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()).filter(|s| !s.is_empty()),
        _ => return Err(()),
    };

    if let Some(text_val) = obj.get("text").filter(|v| !v.is_null()) {
        let text = text_val.as_str().ok_or(())?;
        let thought = match obj.get("thought") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            _ => return Err(()),
        };
        return Ok(DecodedPart::Text {
            text,
            thought,
            signature,
        });
    }

    if let Some(inline_val) = obj.get("inlineData").filter(|v| !v.is_null()) {
        let inline = inline_val.as_object().ok_or(())?;
        let mime_type = inline.get("mimeType").and_then(Value::as_str).ok_or(())?;
        let data = inline.get("data").and_then(Value::as_str).ok_or(())?;
        return Ok(DecodedPart::InlineData {
            mime_type,
            data,
            signature,
        });
    }

    if let Some(fc_val) = obj.get("functionCall").filter(|v| !v.is_null()) {
        let fc = fc_val.as_object().ok_or(())?;
        let name = fc.get("name").and_then(Value::as_str).ok_or(())?;
        let id = match fc.get("id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            _ => return Err(()),
        };
        let args = match fc.get("args") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(v) => v.clone(),
        };
        return Ok(DecodedPart::FunctionCall {
            id,
            name,
            args,
            signature,
        });
    }

    // Recognized `functionResponse` in model output is validated for shape and ignored as output.
    if let Some(fr_val) = obj.get("functionResponse").filter(|v| !v.is_null()) {
        let fr = fr_val.as_object().ok_or(())?;
        let _name = fr.get("name").and_then(Value::as_str).ok_or(())?;
        return Ok(DecodedPart::Ignored);
    }

    Err(())
}

struct ParserState {
    route: String,
    metadata_key: String,
    http: HttpContext,
    finish_reason: Option<String>,
    finish_message: Option<String>,
    has_tool_calls: bool,
    prompt_feedback: Option<Map<String, Value>>,
    usage: Option<RawGeminiUsage>,
    continued_usage: Option<Vec<RawGeminiUsage>>,
    reasoning_signature: Option<String>,
    text_signature: Option<String>,
    reasoning_id: Option<String>,
    text_id: Option<String>,
    next_reasoning_id: usize,
    next_text_id: usize,
    seen_call_ids: HashSet<String>,
}

impl ParserState {
    fn new(route: String, metadata_key: String, http: HttpContext) -> Self {
        Self {
            route,
            metadata_key,
            http,
            finish_reason: None,
            finish_message: None,
            has_tool_calls: false,
            prompt_feedback: None,
            usage: None,
            continued_usage: None,
            reasoning_signature: None,
            text_signature: None,
            reasoning_id: None,
            text_id: None,
            next_reasoning_id: 0,
            next_text_id: 0,
            seen_call_ids: HashSet::new(),
        }
    }

    fn begin_next_request(&mut self) {
        let prev_usage = self.usage.take().unwrap_or_default();
        self.continued_usage
            .get_or_insert_with(Vec::new)
            .push(prev_usage);
        self.finish_reason = None;
        self.finish_message = None;
        self.prompt_feedback = None;
    }

    fn end_reasoning(&mut self, events: &mut Vec<StreamEvent>) {
        if let Some(id) = self.reasoning_id.take() {
            let sig = self.reasoning_signature.take();
            events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
                id,
                text: None,
                native: signature_metadata(&self.metadata_key, sig.as_deref()),
            }));
        }
    }

    fn end_text(&mut self, events: &mut Vec<StreamEvent>) {
        if let Some(id) = self.text_id.take() {
            let sig = self.text_signature.take();
            events.push(StreamEvent::TextEnd(TextEndEvent {
                id,
                text: None,
                native: signature_metadata(&self.metadata_key, sig.as_deref()),
            }));
        }
    }

    fn step(&mut self, raw: &Value, raw_str: &str) -> Result<Vec<StreamEvent>> {
        let obj = raw.as_object().ok_or_else(|| {
            invalid_stream_event(
                &self.route,
                Some(raw_str.to_owned()),
                Some(self.http.clone()),
            )
        })?;

        if let Some(err_obj) = obj.get("error").and_then(Value::as_object) {
            let status = err_obj
                .get("code")
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok());
            let message = err_obj
                .get("message")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    err_obj
                        .get("status")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("Gemini provider error")
                .to_owned();
            return Err(classify_provider_failure(ProviderFailureInput {
                message,
                status,
                raw_body: Some(raw_str.to_owned()),
                data: Some(raw.clone()),
                http: Some(self.http.clone()),
                retry_after_ms: None,
                rate_limit: None,
            }));
        }

        if let Some(pf) = obj.get("promptFeedback").and_then(Value::as_object) {
            self.prompt_feedback = Some(pf.clone());
        }
        if let Some(u) = obj.get("usageMetadata").and_then(decode_usage) {
            self.usage = Some(u);
        }

        let candidate = match obj.get("candidates") {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(Value::Array(arr)) => match arr.first() {
                None => return Ok(Vec::new()),
                Some(Value::Object(c)) => c,
                _ => {
                    return Err(invalid_stream_event(
                        &self.route,
                        Some(raw_str.to_owned()),
                        Some(self.http.clone()),
                    ));
                }
            },
            _ => {
                return Err(invalid_stream_event(
                    &self.route,
                    Some(raw_str.to_owned()),
                    Some(self.http.clone()),
                ));
            }
        };

        let finish_reason = match candidate.get("finishReason") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => terminal_finish_reason(Some(s.as_str())),
            _ => {
                return Err(invalid_stream_event(
                    &self.route,
                    Some(raw_str.to_owned()),
                    Some(self.http.clone()),
                ));
            }
        };
        if let Some(r) = finish_reason {
            self.finish_reason = Some(r.to_owned());
        }
        match candidate.get("finishMessage") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => {
                if !s.is_empty() {
                    self.finish_message = Some(s.clone());
                }
            }
            _ => {
                return Err(invalid_stream_event(
                    &self.route,
                    Some(raw_str.to_owned()),
                    Some(self.http.clone()),
                ));
            }
        }

        if let Some(r) = finish_reason
            && map_finish_reason(Some(r), self.has_tool_calls) == FinishReason::Error
        {
            let body = Some(raw_str.to_owned());
            let code = reported_code(body.as_deref(), Some(&self.http));
            let reason = if is_recoverable_finish_reason(r) {
                AiErrorReason::Provider {
                    problem: ProviderProblem::IncompleteStream,
                    retry_after: None,
                }
            } else {
                AiErrorReason::InvalidOutput {
                    route: Some(self.route.clone()),
                }
            };
            return Err(AiError::new(reason, format!("Gemini stopped with {r}"))
                .with_body(body)
                .with_http(Some(self.http.clone()))
                .with_code(code));
        }

        let content = match candidate.get("content") {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(Value::Object(c)) => c,
            _ => {
                return Err(invalid_stream_event(
                    &self.route,
                    Some(raw_str.to_owned()),
                    Some(self.http.clone()),
                ));
            }
        };

        // Intentionally strict: parse response `role` at the boundary into `Option<GeminiResponseRole>`.
        let _role = GeminiResponseRole::parse_optional(content.get("role")).map_err(|()| {
            invalid_stream_event(
                &self.route,
                Some(raw_str.to_owned()),
                Some(self.http.clone()),
            )
        })?;

        let parts = match content.get("parts") {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(Value::Array(arr)) => arr,
            _ => {
                return Err(invalid_stream_event(
                    &self.route,
                    Some(raw_str.to_owned()),
                    Some(self.http.clone()),
                ));
            }
        };

        let mut events = Vec::new();
        for part_val in parts {
            let part = decode_response_part(part_val).map_err(|()| {
                invalid_stream_event(
                    &self.route,
                    Some(raw_str.to_owned()),
                    Some(self.http.clone()),
                )
            })?;

            match part {
                DecodedPart::Ignored => {}
                DecodedPart::InlineData {
                    mime_type,
                    data,
                    signature,
                } => {
                    events.push(StreamEvent::Media(MediaEvent {
                        media: MediaAsset::from_base64(data, mime_type),
                        native: signature_metadata(&self.metadata_key, signature),
                    }));
                }
                DecodedPart::Text {
                    text,
                    thought,
                    signature,
                } => {
                    if let Some(sig) = signature {
                        if thought {
                            self.reasoning_signature = Some(sig.to_owned());
                        } else {
                            self.text_signature = Some(sig.to_owned());
                        }
                    }
                    if text.is_empty() {
                        continue;
                    }
                    if thought {
                        self.end_text(&mut events);
                        let id = if let Some(existing) = &self.reasoning_id {
                            existing.clone()
                        } else {
                            let new_id = format!("reasoning-{}", self.next_reasoning_id);
                            self.next_reasoning_id += 1;
                            self.reasoning_id = Some(new_id.clone());
                            events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
                                id: new_id.clone(),
                                native: None,
                            }));
                            new_id
                        };
                        events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                            id,
                            text: text.to_owned(),
                            native: signature_metadata(&self.metadata_key, signature),
                        }));
                    } else {
                        self.end_reasoning(&mut events);
                        let id = if let Some(existing) = &self.text_id {
                            existing.clone()
                        } else {
                            let new_id = format!("text-{}", self.next_text_id);
                            self.next_text_id += 1;
                            self.text_id = Some(new_id.clone());
                            events.push(StreamEvent::TextStart(TextStartEvent {
                                id: new_id.clone(),
                                native: None,
                            }));
                            new_id
                        };
                        let text_sig = self.text_signature.take();
                        events.push(StreamEvent::TextDelta(TextDeltaEvent {
                            id,
                            text: text.to_owned(),
                            native: signature_metadata(&self.metadata_key, text_sig.as_deref()),
                        }));
                    }
                }
                DecodedPart::FunctionCall {
                    id: supplied,
                    name,
                    args,
                    signature,
                } => {
                    let duplicate = supplied.is_some_and(|s| self.seen_call_ids.contains(s));
                    if let Some(s) = supplied {
                        self.seen_call_ids.insert(s.to_owned());
                    }
                    let call_id = match supplied {
                        Some(s) if !duplicate => s.to_owned(),
                        _ => generate_tool_call_id(),
                    };
                    self.end_reasoning(&mut events);
                    self.end_text(&mut events);
                    events.push(StreamEvent::ToolCall(ToolCallEvent {
                        id: call_id,
                        name: name.to_owned(),
                        namespace: None,
                        input: args,
                        provider_executed: None,
                        native: signature_metadata(&self.metadata_key, signature),
                    }));
                    self.has_tool_calls = true;
                }
            }
        }

        Ok(events)
    }

    fn finish(&mut self) -> Vec<StreamEvent> {
        let prompt_block_reason = if self.finish_reason.is_none() {
            self.prompt_feedback
                .as_ref()
                .and_then(|pf| pf.get("blockReason"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else {
            None
        };
        let finish_reason = self
            .finish_reason
            .clone()
            .or_else(|| prompt_block_reason.clone());
        if finish_reason.is_none() && self.usage.is_none() && self.continued_usage.is_none() {
            return Vec::new();
        }

        let mut events = Vec::new();
        self.end_reasoning(&mut events);
        self.end_text(&mut events);

        let reason = if prompt_block_reason.is_some() {
            FinishReason::ContentFilter
        } else {
            map_finish_reason(finish_reason.as_deref(), self.has_tool_calls)
        };
        let mut finish = FinishDetails::new(reason);
        if let Some(raw) = finish_reason {
            finish = finish.with_raw(raw);
        }
        if let Some(detail) = self.finish_message.take() {
            finish = finish.with_detail(detail);
        }

        let usage = if let Some(mut hops) = self.continued_usage.take() {
            hops.push(self.usage.take().unwrap_or_default());
            map_continued_usage(&hops, &self.metadata_key)
        } else {
            map_usage(self.usage.as_ref(), &self.metadata_key)
        };

        let native = self.prompt_feedback.take().map(|pf| {
            let mut inner = Map::new();
            inner.insert("promptFeedback".into(), Value::Object(pf));
            let mut meta = NativeMetadata::new();
            meta.insert(self.metadata_key.clone(), inner);
            meta
        });

        events.push(StreamEvent::Finish(FinishEvent {
            finish,
            usage,
            message: None,
            native,
        }));
        events
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Arc, Mutex};

    use bytes::Bytes;

    use super::*;
    use crate::Client;
    use crate::provider::{AuthSource, Provider};
    use crate::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};

    struct SequenceSseTransport {
        responses: Mutex<VecDeque<&'static str>>,
        requests: Mutex<Vec<HttpRequest>>,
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

    #[test]
    fn decode_response_part_ignores_null_sibling_keys() {
        let with_null_text = serde_json::json!({
            "text": null,
            "functionCall": { "name": "f", "args": {} }
        });
        assert!(matches!(
            decode_response_part(&with_null_text),
            Ok(DecodedPart::FunctionCall { name: "f", .. })
        ));

        let with_null_inline = serde_json::json!({
            "inlineData": null,
            "functionCall": { "name": "g", "args": { "x": 1 } }
        });
        assert!(matches!(
            decode_response_part(&with_null_inline),
            Ok(DecodedPart::FunctionCall { name: "g", .. })
        ));

        // Only null or wrong-type known keys with no matching variant still fail.
        assert!(decode_response_part(&serde_json::json!({ "text": null })).is_err());
        assert!(decode_response_part(&serde_json::json!({ "text": 123 })).is_err());
        assert!(decode_response_part(&serde_json::json!({ "inlineData": "bad" })).is_err());
        assert!(decode_response_part(&serde_json::json!({ "functionCall": 42 })).is_err());
    }

    #[tokio::test]
    async fn continuation_hop_reapplies_custom_auth_after_body_change() {
        let hop1 = "data: {\"candidates\":[{\"finishReason\":\"CONTINUATION\",\"continuationToken\":\"tok_1\"}]}\n\n";
        let hop2 = "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"ok\"}]},\"finishReason\":\"STOP\"}]}\n\n";
        let transport = Arc::new(SequenceSseTransport {
            responses: Mutex::new(VecDeque::from([hop1, hop2])),
            requests: Mutex::new(Vec::new()),
        });
        let client = Client::builder()
            .transport(transport.clone())
            .build()
            .unwrap();
        let provider = Provider::builder("google")
            .base_url("https://example.test/v1beta")
            .auth(AuthSource::custom(|req, _| {
                let len = req.body.as_ref().map_or(0, Bytes::len);
                req.set_header("x-body-len", len.to_string());
                Ok(())
            }))
            .api(api())
            .build()
            .unwrap();
        let model = provider.try_model("gemini-2.5-flash").unwrap();
        let mut stream = client
            .stream(TextRequest::prompt(model, "hi"))
            .await
            .unwrap();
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

    #[test]
    fn maps_policy_finish_reasons_and_finish_message() {
        let http = || HttpContext {
            url: "https://example.test".to_owned(),
            status: 200,
            headers: BTreeMap::new(),
        };
        let parse = |frame: Value| {
            let raw = frame.to_string();
            let mut state = ParserState::new(
                "google/generate-content".to_owned(),
                "google".to_owned(),
                http(),
            );
            state.step(&frame, &raw).unwrap();
            let events = state.finish();
            match events.into_iter().last() {
                Some(StreamEvent::Finish(f)) => f.finish,
                other => panic!("expected finish event, got {other:?}"),
            }
        };

        for raw in ["ESCALATION", "PUP_LIMITED_DISABLED"] {
            let finish = parse(serde_json::json!({
                "candidates": [{ "finishReason": raw, "finishMessage": "Blocked by policy." }]
            }));
            assert_eq!(finish.reason, FinishReason::ContentFilter);
            assert_eq!(finish.raw.as_deref(), Some(raw));
            assert_eq!(finish.detail.as_deref(), Some("Blocked by policy."));
        }

        let empty = parse(serde_json::json!({
            "candidates": [{ "finishReason": "SAFETY", "finishMessage": "" }]
        }));
        assert_eq!(empty.reason, FinishReason::ContentFilter);
        assert_eq!(empty.detail, None);

        let null_msg = parse(serde_json::json!({
            "candidates": [{ "finishReason": "SAFETY", "finishMessage": null }]
        }));
        assert_eq!(null_msg.detail, None);

        // Continuation hop resets finish_message from the prior request.
        let mut state = ParserState::new(
            "google/generate-content".to_owned(),
            "google".to_owned(),
            http(),
        );
        let hop1 = serde_json::json!({
            "candidates": [{ "finishReason": "CONTINUATION", "finishMessage": "Continuing." }]
        });
        state.step(&hop1, &hop1.to_string()).unwrap();
        state.begin_next_request();
        let hop2 = serde_json::json!({
            "candidates": [{ "finishReason": "STOP" }]
        });
        state.step(&hop2, &hop2.to_string()).unwrap();
        let Some(StreamEvent::Finish(f)) = state.finish().into_iter().last() else {
            panic!("expected finish event");
        };
        assert_eq!(f.finish.detail, None);
    }

    #[test]
    fn maps_cache_none_to_top_level_cache_control_on_google_only() {
        use crate::providers::google::Google;

        let client = Client::default();
        let model = Google::from_env()
            .api_key("test")
            .gemini("gemini-2.5-flash");

        let disabled = client
            .compile_request(&TextRequest::prompt(model.clone(), "hi").cache(CachePolicy::None))
            .unwrap();
        assert_eq!(
            disabled.body.get("cacheControl"),
            Some(&json!({ "mode": "OFF" }))
        );
        assert!(!disabled.body.contains_key("generationConfig"));

        let auto = client
            .compile_request(&TextRequest::prompt(model.clone(), "hi").cache(CachePolicy::Auto))
            .unwrap();
        assert!(!auto.body.contains_key("cacheControl"));

        let unset = client
            .compile_request(&TextRequest::prompt(model, "hi"))
            .unwrap();
        assert!(!unset.body.contains_key("cacheControl"));

        let other = Provider::builder("opencode")
            .base_url("https://example.test/v1beta")
            .api(api())
            .build()
            .unwrap()
            .try_model("gemini-2.5-flash")
            .unwrap();
        let other_req = client
            .compile_request(&TextRequest::prompt(other, "hi").cache(CachePolicy::None))
            .unwrap();
        assert!(!other_req.body.contains_key("cacheControl"));
    }
}
