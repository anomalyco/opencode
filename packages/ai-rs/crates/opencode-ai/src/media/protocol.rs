//! Shared media route protocol abstractions, transport plumbing, read-retry loop, and wire helpers.
//!
//! Mirrors `packages/ai/src/route/media.ts`, `packages/ai/src/route/media-protocol.ts`,
//! and `packages/ai/src/protocols/utils/media-input.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::classify::reported_code;
use crate::client::{Client, RunOptions};
use crate::error::{
    AiError, AiErrorReason, HttpContext, JobIncompleteState, ProviderProblem, Result,
};
use crate::generation::{Clock, GenerationStatus};
use crate::media::multipart::MultipartForm;
use crate::provider::Model;
use crate::schema::events::{
    AudioMeter, ImageMeter, Usage, UsageCost, UsageCostSource, UsageFlow, VideoMeter,
};
use crate::schema::media::{MediaAsset, MediaInfo, MediaSource, decode_base64_str};
use crate::schema::options::{HttpOptions, NativeMetadata, NativeOptions, deep_merge_json};
use crate::secret::Secret;
use crate::transport::{BoxFuture, ExecutedResponse, HttpMiddleware, HttpRequest};

/// Cap on read-retry backoff for queued `status` and `result` GET calls (30 seconds).
pub const READ_RETRY_MAX_DELAY: Duration = Duration::from_secs(30);
/// Maximum retries for transient `status`/`result` GET failures.
pub const READ_RETRY_MAX_ATTEMPTS: usize = 8;

/// Kind of media route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaProtocolKind {
    Inline,
    Stream,
    Queued,
}

/// Execution mode for streaming media protocols (`generate` vs `stream`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaMode {
    Generate,
    Stream,
}

/// Wire body produced by a media protocol's request encoder.
#[derive(Debug, Clone)]
pub enum MediaBody {
    Json {
        value: Map<String, Value>,
        query: Vec<(String, String)>,
    },
    Multipart(MultipartForm),
    #[allow(dead_code)]
    Binary {
        value: Bytes,
        content_type: String,
        query: Vec<(String, String)>,
    },
}

impl MediaBody {
    pub fn json(value: Map<String, Value>) -> Self {
        Self::Json {
            value,
            query: Vec::new(),
        }
    }

    #[allow(dead_code)]
    pub fn json_with_query(value: Map<String, Value>, query: Vec<(String, String)>) -> Self {
        Self::Json { value, query }
    }

    pub fn multipart(form: MultipartForm) -> Self {
        Self::Multipart(form)
    }

    #[allow(dead_code)]
    pub fn binary(value: impl Into<Bytes>, content_type: impl Into<String>) -> Self {
        Self::Binary {
            value: value.into(),
            content_type: content_type.into(),
            query: Vec::new(),
        }
    }

    pub fn json_object(&self) -> Option<&Map<String, Value>> {
        match self {
            Self::Json { value, .. } => Some(value),
            _ => None,
        }
    }
}

/// Reasons a provider can report for a failed queued generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    InvalidRequest,
    Authentication,
    RateLimit,
    ContentFilter,
    Provider,
}

/// Identity of a media protocol, providing consistent error construction and JSON decoding.
#[derive(Debug, Clone, Copy)]
pub struct MediaIdentity {
    pub id: &'static str,
    pub name: &'static str,
    pub provider: &'static str,
}

impl MediaIdentity {
    pub const fn new(id: &'static str, name: &'static str, provider: &'static str) -> Self {
        Self { id, name, provider }
    }

    pub fn unsupported(&self, operation: impl Into<String>, message: impl Into<String>) -> AiError {
        AiError::new(AiErrorReason::Unsupported {
            message: message.into(),
            operation: operation.into(),
            provider: Some(self.provider.into()),
            route: Some(self.id.to_owned()),
        })
    }

    pub fn frame_error(&self, message: impl Into<String>, body: Option<String>) -> AiError {
        let code = reported_code(body.as_deref(), None);
        AiError::new(AiErrorReason::InvalidOutput {
            message: message.into(),
            body,
            http: None,
            code,
            route: Some(self.id.to_owned()),
        })
    }

    pub fn incomplete(&self) -> AiError {
        AiError::new(AiErrorReason::Provider {
            message: "The provider response ended unexpectedly.".into(),
            body: None,
            http: None,
            code: None,
            problem: ProviderProblem::IncompleteStream,
            retry_after_ms: None,
        })
    }

    /// Read an HTTP response as UTF-8 text while retaining its raw body and HTTP context for errors.
    pub async fn read_text(&self, response: ExecutedResponse) -> Result<TextOutput> {
        let http = response.http_context();
        let body = response.text().await?;
        let code = reported_code(Some(&body), Some(&http));
        Ok(TextOutput {
            identity: *self,
            body,
            http,
            code,
        })
    }

    /// Read and deserialize a JSON response body, retaining raw body and HTTP context on failure.
    pub async fn decode_json<T: DeserializeOwned>(
        &self,
        response: ExecutedResponse,
    ) -> Result<(TextOutput, T)> {
        let output = self.read_text(response).await?;
        let value = serde_json::from_str::<T>(&output.body).map_err(|err| {
            output
                .invalid(format!("{} returned an invalid response", self.name))
                .with_source(err)
        })?;
        Ok((output, value))
    }

    /// Deserialize a single JSON stream frame, retaining the raw frame on `reason.body`.
    #[allow(dead_code)]
    pub fn decode_frame<T: DeserializeOwned>(&self, frame: &str) -> Result<T> {
        serde_json::from_str::<T>(frame).map_err(|err| {
            self.frame_error(
                format!("{} sent an invalid stream event", self.name),
                Some(frame.to_owned()),
            )
            .with_source(err)
        })
    }
}

/// Decoded text response retaining raw body, HTTP context, and reported error code.
#[derive(Debug, Clone)]
pub struct TextOutput {
    pub identity: MediaIdentity,
    pub body: String,
    pub http: HttpContext,
    pub code: Option<String>,
}

impl TextOutput {
    pub fn invalid(&self, message: impl Into<String>) -> AiError {
        AiError::new(AiErrorReason::InvalidOutput {
            message: message.into(),
            body: Some(self.body.clone()),
            http: Some(self.http.clone()),
            code: self.code.clone(),
            route: Some(self.identity.id.to_owned()),
        })
    }

    pub fn failed(&self, message: impl Into<String>, failure: FailureKind) -> AiError {
        let message = message.into();
        let body = Some(self.body.clone());
        let http = Some(self.http.clone());
        let code = self.code.clone();
        let reason = match failure {
            FailureKind::InvalidRequest => AiErrorReason::InvalidRequest {
                message,
                body,
                http,
                code,
                parameter: None,
            },
            FailureKind::Authentication => AiErrorReason::Authentication {
                message,
                body,
                http,
                code,
            },
            FailureKind::RateLimit => AiErrorReason::RateLimit {
                message,
                body,
                http,
                code,
                retry_after_ms: None,
                rate_limit: None,
            },
            FailureKind::ContentFilter => AiErrorReason::ContentFilter {
                message,
                body,
                http,
                code,
            },
            FailureKind::Provider => AiErrorReason::Provider {
                message,
                body,
                http,
                code,
                problem: ProviderProblem::Internal,
                retry_after_ms: None,
            },
        };
        AiError::new(reason)
    }

    pub fn quota_exceeded(&self, message: impl Into<String>) -> AiError {
        AiError::new(AiErrorReason::QuotaExceeded {
            message: message.into(),
            body: Some(self.body.clone()),
            http: Some(self.http.clone()),
            code: self.code.clone(),
            retry_after_ms: None,
        })
    }

    pub fn content_policy(&self, message: impl Into<String>) -> AiError {
        AiError::new(AiErrorReason::ContentFilter {
            message: message.into(),
            body: Some(self.body.clone()),
            http: Some(self.http.clone()),
            code: self.code.clone(),
        })
    }

    /// Map a provider job status string through `table`, rejecting unknown statuses as `InvalidOutput`.
    pub fn map_status(
        &self,
        table: &[(&str, StatusState)],
        raw: &str,
        failed: impl FnOnce() -> AiError,
    ) -> Result<GenerationStatus> {
        let Some((_, state)) = table.iter().find(|(k, _)| *k == raw) else {
            return Err(self.invalid(format!(
                "{} reported an unknown job status: {}",
                self.identity.name,
                serde_json::to_string(raw).unwrap_or_else(|_| format!("\"{raw}\""))
            )));
        };
        Ok(match state {
            StatusState::Running => GenerationStatus::Running { progress: None },
            StatusState::Completed => GenerationStatus::Completed,
            StatusState::Failed => GenerationStatus::Failed { error: failed() },
            StatusState::Cancelled => GenerationStatus::Cancelled,
            StatusState::Expired => GenerationStatus::Expired,
        })
    }

    /// Build the error `result()` returns when a job has not completed.
    pub fn unfinished(
        &self,
        status: GenerationStatus,
        job_id: &str,
        detail: Option<&str>,
    ) -> AiError {
        match status {
            GenerationStatus::Failed { error } => error,
            GenerationStatus::Running { .. } => self.job_incomplete(
                JobIncompleteState::Running,
                job_id,
                "has not finished; await it before reading the result",
                detail,
            ),
            GenerationStatus::Cancelled => self.job_incomplete(
                JobIncompleteState::Cancelled,
                job_id,
                "was cancelled",
                detail,
            ),
            GenerationStatus::Expired => {
                self.job_incomplete(JobIncompleteState::Expired, job_id, "expired", detail)
            }
            GenerationStatus::Completed => self.invalid(format!(
                "{} generation {job_id} reported completed unexpectedly",
                self.identity.name
            )),
        }
    }

    fn job_incomplete(
        &self,
        state: JobIncompleteState,
        job_id: &str,
        ended: &str,
        detail: Option<&str>,
    ) -> AiError {
        let suffix = match detail {
            Some(d) if !d.is_empty() => format!(": {d}"),
            _ => String::new(),
        };
        AiError::new(AiErrorReason::JobIncomplete {
            message: format!("{} generation {job_id} {ended}{suffix}", self.identity.name),
            state,
            job_id: job_id.to_owned(),
            body: Some(self.body.clone()),
            http: Some(self.http.clone()),
        })
    }
}

/// Package-level job state targeted by provider status mapping tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusState {
    Running,
    Completed,
    Failed,
    Cancelled,
    Expired,
}

/// Token and initial status decoded from a queued `start` response.
#[derive(Debug)]
pub struct StartedToken {
    pub token: String,
    pub status: GenerationStatus,
}

/// Context passed to inline/stream media decoders.
pub struct DecodeContext<Req> {
    pub request: Req,
    pub body: MediaBody,
    pub clock: Arc<dyn Clock>,
}

/// Credentials resolved for downloading a provider-origin result URL.
#[derive(Default)]
pub struct DownloadCredentials {
    pub headers: BTreeMap<String, String>,
    pub middlewares: Vec<Arc<dyn HttpMiddleware>>,
}

/// Context passed to queued `status` and `result` decoders.
pub struct PollContext {
    pub token: String,
    pub model: Model,
    pub clock: Arc<dyn Clock>,
    base_url: String,
    exchange_headers: BTreeMap<String, String>,
    api_key: Option<Secret>,
    call_middlewares: Vec<Arc<dyn HttpMiddleware>>,
}

impl PollContext {
    /// Resolve download credentials for `url` if and only if `url` shares origin with this route's `base_url`.
    ///
    /// Credentials and scoped call middleware never leave the provider's origin.
    pub fn credentials(&self, url: &str) -> Result<DownloadCredentials> {
        let (Ok(base), Ok(target)) = (url::Url::parse(&self.base_url), url::Url::parse(url)) else {
            return Ok(DownloadCredentials::default());
        };
        if base.origin() != target.origin() {
            return Ok(DownloadCredentials::default());
        }
        let mut req = HttpRequest::new("GET", url);
        for (k, v) in &self.exchange_headers {
            req.set_header(k.clone(), v.clone());
        }
        if let Some((k, v)) = self
            .model
            .auth()
            .resolve(self.model.provider(), self.api_key.as_ref())?
        {
            req.set_header(k, v);
        }
        self.model
            .auth()
            .apply_custom(&mut req, self.api_key.as_ref())?;
        let headers = req.headers;
        Ok(DownloadCredentials {
            headers,
            middlewares: self.call_middlewares.clone(),
        })
    }

    /// Build a URL asset with expiry derived from `clock.now_ms() + retention`.
    pub fn expiring_url(
        &self,
        url: impl Into<String>,
        retention: Duration,
        media_type: Option<&str>,
    ) -> MediaAsset {
        expiring_url(&self.clock, url, retention, media_type)
    }
}

/// Wire protocol implemented by image APIs.
#[cfg(feature = "image")]
pub trait ImageRouteProtocol: Send + Sync {
    #[allow(dead_code)]
    fn id(&self) -> &'static str;
    fn kind(&self) -> MediaProtocolKind;

    fn base_url_for(&self, model: &Model) -> Option<String> {
        model.base_url().map(str::to_owned)
    }

    fn path(&self, request: &crate::media::image::ImageRequest, mode: MediaMode) -> String;

    fn encode_request(
        &self,
        request: &crate::media::image::ImageRequest,
        mode: MediaMode,
    ) -> Result<MediaBody>;

    fn decode_inline(
        &self,
        _response: ExecutedResponse,
        _context: DecodeContext<crate::media::image::ImageRequest>,
    ) -> BoxFuture<'static, Result<crate::media::image::ImageResponse>> {
        Box::pin(async {
            Err(AiError::unsupported(
                "image.generate",
                "Protocol does not implement inline image decoding",
            ))
        })
    }

    fn decode_stream(
        &self,
        _response: ExecutedResponse,
        _context: DecodeContext<crate::media::image::ImageRequest>,
    ) -> crate::media::image::ImageEventStream {
        crate::media::image::ImageEventStream::new(futures_util::stream::once(async {
            Err(AiError::unsupported(
                "image.stream",
                "Protocol does not implement streamed image decoding",
            ))
        }))
    }

    fn decode_start(
        &self,
        _response: ExecutedResponse,
        _context: DecodeContext<crate::media::image::ImageRequest>,
    ) -> BoxFuture<'static, Result<StartedToken>> {
        Box::pin(async {
            Err(AiError::unsupported(
                "image.start",
                "Protocol is not a queued image route",
            ))
        })
    }

    fn status_path(&self, _token: &str) -> String {
        String::new()
    }

    fn decode_status(
        &self,
        _response: ExecutedResponse,
        _context: PollContext,
    ) -> BoxFuture<'static, Result<GenerationStatus>> {
        Box::pin(async {
            Err(AiError::unsupported(
                "image.status",
                "Protocol is not a queued image route",
            ))
        })
    }

    fn result_path(&self, _token: &str) -> String {
        String::new()
    }

    fn decode_result(
        &self,
        _response: ExecutedResponse,
        _context: PollContext,
    ) -> BoxFuture<'static, Result<crate::media::image::ImageResponse>> {
        Box::pin(async {
            Err(AiError::unsupported(
                "image.result",
                "Protocol is not a queued image route",
            ))
        })
    }

    fn cancel_request(&self, _token: &str) -> Option<(&'static str, String)> {
        None
    }
}

/// Wire protocol implemented by video APIs.
#[cfg(feature = "video")]
pub trait VideoRouteProtocol: Send + Sync {
    #[allow(dead_code)]
    fn id(&self) -> &'static str;
    fn kind(&self) -> MediaProtocolKind;

    fn base_url_for(&self, model: &Model) -> Option<String> {
        model.base_url().map(str::to_owned)
    }

    fn start_path(&self, request: &crate::media::video::VideoRequest) -> String;

    fn encode_start(&self, request: &crate::media::video::VideoRequest) -> Result<MediaBody>;

    fn decode_start(
        &self,
        response: ExecutedResponse,
        context: DecodeContext<crate::media::video::VideoRequest>,
    ) -> BoxFuture<'static, Result<StartedToken>>;

    fn status_path(&self, token: &str) -> String;

    fn decode_status(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, Result<GenerationStatus>>;

    fn result_path(&self, token: &str) -> String;

    fn decode_result(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, Result<crate::media::video::VideoResponse>>;

    fn cancel_request(&self, _token: &str) -> Option<(&'static str, String)> {
        None
    }
}

// ---------------------------------------------------------------------------
// Shared HTTP plumbing for media routes
// ---------------------------------------------------------------------------

pub(crate) struct ResolvedExchange {
    pub base_url: String,
    pub headers: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
    pub http: HttpOptions,
    pub api_key: Option<Secret>,
    pub call_middlewares: Vec<Arc<dyn HttpMiddleware>>,
}

pub(crate) fn resolve_exchange(
    model: &Model,
    base_url_override: Option<String>,
    request_http: Option<&HttpOptions>,
    api_key: Option<Secret>,
    options: &RunOptions,
) -> Result<ResolvedExchange> {
    let base_url = base_url_override.ok_or_else(|| {
        AiError::new(AiErrorReason::ProviderConfiguration {
            message: format!(
                "Provider `{}` needs a base_url for API `{}`",
                model.provider(),
                model.api().name()
            ),
            provider: model.provider().to_owned(),
        })
    })?;

    let merged_http = match request_http {
        Some(h) => model.http().merge(h),
        None => model.http().clone(),
    };

    let mut headers = model.headers().clone();
    for (k, v) in &merged_http.headers {
        headers.insert(k.to_ascii_lowercase(), v.clone());
    }

    let mut query = model.query().clone();
    for (k, v) in &merged_http.query {
        query.insert(k.clone(), v.clone());
    }

    Ok(ResolvedExchange {
        base_url,
        headers,
        query,
        http: merged_http,
        api_key,
        call_middlewares: options.middlewares.clone(),
    })
}

pub(crate) fn merge_native_defaults(model: &Model, native: &NativeOptions) -> NativeOptions {
    if model.native_defaults().is_empty() {
        return native.clone();
    }
    let mut merged = model.native_defaults().clone();
    deep_merge_json(&mut merged, native.clone());
    merged
}

pub(crate) async fn submit_media_body(
    client: &Client,
    model: &Model,
    exchange: &ResolvedExchange,
    path: &str,
    body: &MediaBody,
) -> Result<ExecutedResponse> {
    let url = build_media_url(&exchange.base_url, path, body, &exchange.query)?;
    let mut req = HttpRequest::new("POST", url.clone());
    for (k, v) in &exchange.headers {
        req.set_header(k.clone(), v.clone());
    }
    match body {
        MediaBody::Json { value, .. } => {
            let bytes = serde_json::to_vec(value).map_err(|err| {
                AiError::invalid_request(format!("Failed to serialize request body: {err}"))
            })?;
            req.set_header("content-type", "application/json");
            req.body = Some(Bytes::from(bytes));
        }
        MediaBody::Binary {
            value,
            content_type,
            ..
        } => {
            req.set_header("content-type", content_type.clone());
            req.body = Some(value.clone());
        }
        MediaBody::Multipart(form) => {
            // Remove any caller-supplied content-type so the multipart boundary is authoritative.
            req.headers.remove("content-type");
            let (content_type, bytes) = form.encode();
            req.set_header("content-type", content_type);
            req.body = Some(bytes);
        }
    }
    if let Some((k, v)) = model
        .auth()
        .resolve(model.provider(), exchange.api_key.as_ref())?
    {
        req.set_header(k, v);
    }
    model
        .auth()
        .apply_custom(&mut req, exchange.api_key.as_ref())?;

    let timeouts = exchange.http.timeout.unwrap_or_default();
    client
        .executor()?
        .execute(req, timeouts, &exchange.call_middlewares)
        .await
}

pub(crate) async fn call_followup(
    client: &Client,
    model: &Model,
    exchange: &ResolvedExchange,
    method: &str,
    path: &str,
) -> Result<ExecutedResponse> {
    let url = resolve_followup_url(&exchange.base_url, path, &exchange.query)?;
    let mut req = HttpRequest::new(method, url.clone());
    for (k, v) in &exchange.headers {
        req.set_header(k.clone(), v.clone());
    }
    if let Some((k, v)) = model
        .auth()
        .resolve(model.provider(), exchange.api_key.as_ref())?
    {
        req.set_header(k, v);
    }
    model
        .auth()
        .apply_custom(&mut req, exchange.api_key.as_ref())?;
    let timeouts = exchange.http.timeout.unwrap_or_default();
    client
        .executor()?
        .execute(req, timeouts, &exchange.call_middlewares)
        .await
}

/// Execute a follow-up GET with bounded exponential backoff on retryable errors.
///
/// Mirrors TS `READ_RETRY`: up to 8 retries starting at 1s, capped at 30s, honoring
/// `retry_after_ms` on `RateLimit`/`Provider` failures (still capped at 30s).
pub(crate) async fn call_get_with_retry(
    client: &Client,
    model: &Model,
    exchange: &ResolvedExchange,
    path: &str,
) -> Result<ExecutedResponse> {
    let mut attempt = 0usize;
    loop {
        match call_followup(client, model, exchange, "GET", path).await {
            Ok(resp) => return Ok(resp),
            Err(err) if err.is_retryable() && attempt < READ_RETRY_MAX_ATTEMPTS => {
                let exp_secs = 1u64.checked_shl(attempt as u32).unwrap_or(30).min(30);
                let base_delay = Duration::from_secs(exp_secs).min(READ_RETRY_MAX_DELAY);
                let delay = match err.reason() {
                    AiErrorReason::RateLimit {
                        retry_after_ms: Some(ms),
                        ..
                    }
                    | AiErrorReason::Provider {
                        retry_after_ms: Some(ms),
                        ..
                    } => base_delay
                        .max(Duration::from_millis(*ms))
                        .min(READ_RETRY_MAX_DELAY),
                    _ => base_delay,
                };
                attempt += 1;
                client.clock().sleep(delay).await;
            }
            Err(err) => return Err(err),
        }
    }
}

pub(crate) fn make_poll_context(
    token: String,
    model: &Model,
    exchange: &ResolvedExchange,
    clock: Arc<dyn Clock>,
) -> PollContext {
    PollContext {
        token,
        model: model.clone(),
        clock,
        base_url: exchange.base_url.clone(),
        exchange_headers: exchange.headers.clone(),
        api_key: exchange.api_key.clone(),
        call_middlewares: exchange.call_middlewares.clone(),
    }
}

fn build_media_url(
    base_url: &str,
    path: &str,
    body: &MediaBody,
    extra_query: &BTreeMap<String, String>,
) -> Result<String> {
    let base_trimmed = base_url.trim_end_matches('/');
    let path_trimmed = path.trim_start_matches('/');
    let combined = if path_trimmed.is_empty() {
        base_trimmed.to_owned()
    } else {
        format!("{base_trimmed}/{path_trimmed}")
    };
    let mut parsed = url::Url::parse(&combined).map_err(|err| {
        AiError::invalid_request(format!("Invalid request URL `{combined}`: {err}"))
    })?;

    let body_query = match body {
        MediaBody::Json { query, .. } | MediaBody::Binary { query, .. } => Some(query.as_slice()),
        MediaBody::Multipart(_) => None,
    };
    if let Some(items) = body_query
        && !items.is_empty()
    {
        let mut pairs = parsed.query_pairs_mut();
        for (k, v) in items {
            pairs.append_pair(k, v);
        }
    }
    if !extra_query.is_empty() {
        apply_query_overrides(&mut parsed, extra_query);
    }
    Ok(parsed.to_string())
}

fn resolve_followup_url(
    base_url: &str,
    path: &str,
    query: &BTreeMap<String, String>,
) -> Result<String> {
    let mut parsed = if path.starts_with("http://") || path.starts_with("https://") {
        url::Url::parse(path).map_err(|_| {
            AiError::invalid_output(
                "media",
                format!("The provider returned an invalid URL: {path}"),
                None,
            )
        })?
    } else {
        let base_trimmed = base_url.trim_end_matches('/');
        let path_trimmed = path.trim_start_matches('/');
        let combined = if path_trimmed.is_empty() {
            base_trimmed.to_owned()
        } else {
            format!("{base_trimmed}/{path_trimmed}")
        };
        url::Url::parse(&combined).map_err(|err| {
            AiError::invalid_request(format!("Invalid request URL `{combined}`: {err}"))
        })?
    };

    if !query.is_empty() {
        apply_query_overrides(&mut parsed, query);
    }
    Ok(parsed.to_string())
}

fn apply_query_overrides(url: &mut url::Url, query: &BTreeMap<String, String>) {
    let existing: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| !query.contains_key(k.as_ref()))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let mut pairs = url.query_pairs_mut();
    pairs.clear();
    for (k, v) in existing {
        pairs.append_pair(&k, &v);
    }
    for (k, v) in query {
        pairs.append_pair(k, v);
    }
}

// ---------------------------------------------------------------------------
// Shared media helpers (port of protocols/utils/media-input.ts & protocols/shared.ts)
// ---------------------------------------------------------------------------

/// RFC 3986 / JS `encodeURIComponent` encoder for path segments (job IDs).
pub fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unreserved {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Resolved media reference for JSON provider payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaReference {
    DataUrl(String),
    Url(String),
    Ref(String),
}

impl MediaReference {
    pub fn value(&self) -> &str {
        match self {
            Self::DataUrl(s) | Self::Url(s) | Self::Ref(s) => s,
        }
    }
}

/// Resolve an asset into a data URL, http(s) URL, or same-provider ref ID.
///
/// Foreign provider refs are always rejected with `InvalidRequest`.
pub fn media_reference(
    asset: &MediaAsset,
    provider: Option<&str>,
    label: &str,
) -> Result<MediaReference> {
    if let Some(inline) = asset.inline() {
        return Ok(MediaReference::DataUrl(inline.data_url));
    }
    if let MediaSource::Url { url } = &asset.source {
        return Ok(MediaReference::Url(url.clone()));
    }
    if let (Some(expected), MediaSource::Ref { provider: p, id }) = (provider, &asset.source)
        && p == expected
    {
        return Ok(MediaReference::Ref(id.clone()));
    }
    let accepted = match provider {
        Some(p) => format!(", and {p} references"),
        None => String::new(),
    };
    let got = match &asset.source {
        MediaSource::Ref { provider: p, id } => format!("; got {p}:{id}"),
        _ => String::new(),
    };
    Err(AiError::invalid_request(format!(
        "{label} accepts inline bytes, data URLs, http(s) URLs{accepted}{got}"
    )))
}

/// Extract owned bytes from an inline asset; rejects remote URLs and provider refs.
pub fn inline_bytes(route: &str, asset: &MediaAsset) -> Result<Bytes> {
    match asset.decode_inline_bytes()? {
        Some(bytes) => Ok(bytes),
        None => Err(inline_required(route, asset)),
    }
}

pub fn inline_required(route: &str, asset: &MediaAsset) -> AiError {
    let source_kind = match &asset.source {
        MediaSource::Bytes { .. } => "bytes",
        MediaSource::Base64 { .. } => "base64",
        MediaSource::Url { .. } => "url",
        MediaSource::Ref { .. } => "ref",
    };
    AiError::invalid_request(format!(
        "{route} requires inline media (bytes or base64); {source_kind} sources must be materialized first"
    ))
}

/// Provider file handle when the ref belongs to `provider`.
pub fn ref_id<'a>(asset: &'a MediaAsset, provider: &str) -> Option<&'a str> {
    match &asset.source {
        MediaSource::Ref { provider: p, id } if p == provider => Some(id.as_str()),
        _ => None,
    }
}

/// Decode a provider's base64 image/video output into an owned `Bytes` [`MediaAsset`].
pub fn decoded_asset(
    invalid: impl FnOnce(String) -> AiError,
    label: &str,
    data: &str,
    media_type: Option<&str>,
    info: Option<MediaInfo>,
    native: Option<NativeMetadata>,
) -> Result<MediaAsset> {
    let bytes = decode_base64_str(data)
        .map_err(|err| invalid(format!("{label} contains invalid base64 data")).with_source(err))?;
    let mut asset = MediaAsset::bytes_opt(bytes, media_type);
    if let Some(info) = info {
        asset = asset.with_info(info);
    }
    if let Some(native) = native {
        asset = asset.with_native(native);
    }
    Ok(asset)
}

/// Decode one OpenAI-shaped image item (`b64_json` or `url`).
pub fn image_output(
    invalid: impl FnOnce(String) -> AiError,
    label: &str,
    b64_json: Option<&str>,
    url: Option<&str>,
    media_type: Option<&str>,
    info: Option<MediaInfo>,
    native: Option<NativeMetadata>,
) -> Result<MediaAsset> {
    if let Some(b64) = b64_json
        && !b64.is_empty()
    {
        return decoded_asset(invalid, label, b64, media_type, info, native);
    }
    if let Some(raw_url) = url
        && !raw_url.is_empty()
    {
        if raw_url.starts_with("data:") {
            let mut asset = MediaAsset::parse_data_url(raw_url)
                .ok_or_else(|| invalid(format!("{label} has an invalid data URL")))?;
            if let Some(info) = info {
                asset = asset.with_info(info);
            }
            if let Some(native) = native {
                asset = asset.with_native(native);
            }
            return Ok(asset);
        }
        let mut asset = MediaAsset::url_opt(raw_url, media_type, None);
        if let Some(info) = info {
            asset = asset.with_info(info);
        }
        if let Some(native) = native {
            asset = asset.with_native(native);
        }
        return Ok(asset);
    }
    Err(invalid(format!("{label} has neither image data nor a URL")))
}

/// Build a URL asset whose retention window starts at `clock.now_ms()`.
pub fn expiring_url(
    clock: &Arc<dyn Clock>,
    url: impl Into<String>,
    retention: Duration,
    media_type: Option<&str>,
) -> MediaAsset {
    let expires_at = clock
        .now_ms()
        .saturating_add(retention.as_millis().min(u64::MAX as u128) as u64);
    MediaAsset::url_opt(url, media_type, Some(expires_at))
}

/// Map a provider error code through a lookup table, defaulting to `FailureKind::Provider`.
pub fn map_failure(table: &[(&str, FailureKind)], code: Option<&str>) -> FailureKind {
    code.and_then(|c| table.iter().find(|(k, _)| *k == c).map(|(_, f)| *f))
        .unwrap_or(FailureKind::Provider)
}

/// USD cost reported by a provider.
pub fn charged(usd: f64) -> UsageCost {
    UsageCost {
        usd,
        source: UsageCostSource::Provider,
    }
}

/// Parse xAI's `cost_in_usd_ticks` (ten-billionths of a USD) into a [`Usage`].
pub fn xai_usage(usage: Option<&Map<String, Value>>) -> Option<Usage> {
    let ticks = usage?
        .get("cost_in_usd_ticks")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)?;
    Some(Usage {
        cost: Some(charged(ticks / 10_000_000_000.0)),
        ..Usage::default()
    })
}

/// Build an image token flow when either input or output count is positive.
pub fn image_token_flow(input: Option<u64>, output: Option<u64>) -> Option<UsageFlow<ImageMeter>> {
    let input = input.filter(|v| *v > 0).map(|tokens| ImageMeter {
        tokens: Some(tokens),
        ..ImageMeter::default()
    });
    let output = output.filter(|v| *v > 0).map(|tokens| ImageMeter {
        tokens: Some(tokens),
        ..ImageMeter::default()
    });
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(UsageFlow { input, output })
}

/// Build an audio token flow when either input or output count is positive.
pub fn audio_token_flow(input: Option<u64>, output: Option<u64>) -> Option<UsageFlow<AudioMeter>> {
    let input = input.filter(|v| *v > 0).map(|tokens| AudioMeter {
        tokens: Some(tokens),
        ..AudioMeter::default()
    });
    let output = output.filter(|v| *v > 0).map(|tokens| AudioMeter {
        tokens: Some(tokens),
        ..AudioMeter::default()
    });
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(UsageFlow { input, output })
}

/// Build a video token flow when either input or output count is positive.
pub fn video_token_flow(input: Option<u64>, output: Option<u64>) -> Option<UsageFlow<VideoMeter>> {
    let input = input.filter(|v| *v > 0).map(|tokens| VideoMeter {
        tokens: Some(tokens),
        ..VideoMeter::default()
    });
    let output = output.filter(|v| *v > 0).map(|tokens| VideoMeter {
        tokens: Some(tokens),
        ..VideoMeter::default()
    });
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(UsageFlow { input, output })
}

/// Per-modality token flows derived from Gemini or Google Interactions usage metadata.
#[derive(Debug, Clone, Default)]
pub struct ModalityUsage {
    pub image: Option<UsageFlow<ImageMeter>>,
    pub audio: Option<UsageFlow<AudioMeter>>,
    pub video: Option<UsageFlow<VideoMeter>>,
}

/// Modality token counts reported by Gemini and Google Interactions.
pub fn modality_usage(
    input: &[(String, Option<u64>)],
    output: &[(String, Option<u64>)],
) -> ModalityUsage {
    let sum = |items: &[(String, Option<u64>)], target: &str| -> Option<u64> {
        let total: u64 = items
            .iter()
            .filter(|(m, _)| m.eq_ignore_ascii_case(target))
            .filter_map(|(_, t)| *t)
            .sum();
        (total > 0).then_some(total)
    };
    ModalityUsage {
        image: image_token_flow(sum(input, "image"), sum(output, "image")),
        audio: audio_token_flow(sum(input, "audio"), sum(output, "audio")),
        video: video_token_flow(sum(input, "video"), sum(output, "video")),
    }
}

/// Shared total-tokens derivation (`total ?? (input + output)` when at least one is present).
pub fn total_tokens(
    input: Option<u64>,
    output: Option<u64>,
    reported_total: Option<u64>,
) -> Option<u64> {
    if reported_total.is_some() {
        return reported_total;
    }
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(input.unwrap_or(0).saturating_add(output.unwrap_or(0)))
}

/// Helper for merging JSON objects while skipping `Value::Null` entries unless explicitly preserved.
#[allow(dead_code)]
pub fn merge_defined(
    base: Map<String, Value>,
    overlay: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    let mut out = base;
    if let Some(ov) = overlay {
        let mut clean = Map::new();
        for (k, v) in ov {
            if !v.is_null() {
                clean.insert(k.clone(), v.clone());
            }
        }
        deep_merge_json(&mut out, clean);
    }
    out
}

/// Build an `Unsupported` error when a job verb is called on a non-queued route.
pub fn not_queued_error(modality: &str, model: &Model, operation: &str) -> AiError {
    AiError::new(AiErrorReason::Unsupported {
        message: format!(
            "{}/{} is not a queued route; use generate or stream",
            model.provider(),
            model.api().name()
        ),
        operation: format!("{modality}.{operation}"),
        provider: Some(model.provider().to_owned()),
        route: Some(model.api().name().to_owned()),
    })
}

const GEMINI_CONTENT_FILTER_REASONS: &[&str] = &[
    "IMAGE_SAFETY",
    "RECITATION",
    "SAFETY",
    "BLOCKLIST",
    "PROHIBITED_CONTENT",
    "SPII",
    "MODEL_ARMOR",
    "IMAGE_PROHIBITED_CONTENT",
    "IMAGE_RECITATION",
    "LANGUAGE",
];

/// Whether a Gemini / Interactions finish reason or error code represents a content/safety block.
pub fn is_gemini_content_filtered(reason: &str) -> bool {
    GEMINI_CONTENT_FILTER_REASONS.contains(&reason)
}

/// Format a duration in seconds without trailing `.0` for whole numbers (e.g. `3.0` -> `"3s"`, `2.5` -> `"2.5s"`).
pub fn format_seconds_tag(seconds: f64) -> String {
    if seconds.fract() == 0.0 && seconds >= (i64::MIN as f64) && seconds <= (i64::MAX as f64) {
        format!("{}s", seconds as i64)
    } else {
        format!("{seconds}s")
    }
}

/// Validate aspect ratio strings (`<number>:<number>`, e.g. `16:9` or `1.5:1`).
pub fn is_valid_aspect_ratio(value: &str) -> bool {
    let Some((w, h)) = value.split_once(':') else {
        return false;
    };
    is_unsigned_decimal(w) && is_unsigned_decimal(h)
}

fn is_unsigned_decimal(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let mut parts = s.split('.');
    let int_part = parts.next().unwrap_or("");
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(frac) => {
            !frac.is_empty() && frac.bytes().all(|b| b.is_ascii_digit()) && parts.next().is_none()
        }
    }
}
