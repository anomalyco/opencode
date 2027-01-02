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
use crate::generation::{Clock, GenerationRoute, GenerationStatus, JobOptions, StartedGeneration};
pub(crate) use crate::media::{MediaBody, MediaMode, merge_native_defaults};
use crate::media::{MediaHttpRequest, send_media_request};
#[cfg(feature = "image")]
pub(crate) use crate::protocols::shared::image_token_flow;
#[cfg(feature = "video")]
pub(crate) use crate::protocols::shared::video_token_flow;
pub(crate) use crate::protocols::shared::{
    MediaReference, is_gemini_content_filtered, media_reference, modality_usage, total_tokens,
};
use crate::protocols::shared::{apply_request_headers, join_url};
use crate::provider::Model;
use crate::schema::events::{Usage, UsageCost, UsageCostSource};
use crate::schema::media::{MediaAsset, MediaInfo, MediaSource, decode_base64_str};
use crate::schema::options::{HttpOptions, NativeMetadata};
use crate::secret::Secret;
use crate::transport::{BoxFuture, ExecutedResponse, HttpMiddleware, HttpRequest};

/// Kind of media route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaProtocolKind {
    Inline,
    Stream,
    Queued,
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
        AiError::new(
            AiErrorReason::Unsupported {
                operation: operation.into(),
                provider: Some(self.provider.into()),
                route: Some(self.id.to_owned()),
            },
            message.into(),
        )
    }

    pub fn frame_error(&self, message: impl Into<String>, body: Option<String>) -> AiError {
        let code = reported_code(body.as_deref(), None);
        AiError::new(
            AiErrorReason::InvalidOutput {
                route: Some(self.id.to_owned()),
            },
            message.into(),
        )
        .with_body(body)
        .with_code(code)
    }

    pub fn incomplete(&self) -> AiError {
        AiError::new(
            AiErrorReason::Provider {
                problem: ProviderProblem::IncompleteStream,
                retry_after: None,
            },
            "The provider response ended unexpectedly.",
        )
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
        AiError::new(
            AiErrorReason::InvalidOutput {
                route: Some(self.identity.id.to_owned()),
            },
            message.into(),
        )
        .with_body(Some(self.body.clone()))
        .with_http(Some(self.http.clone()))
        .with_code(self.code.clone())
    }

    pub fn failed(&self, message: impl Into<String>, failure: FailureKind) -> AiError {
        let reason = match failure {
            FailureKind::InvalidRequest => AiErrorReason::InvalidRequest { parameter: None },
            FailureKind::Authentication => AiErrorReason::Authentication,
            FailureKind::RateLimit => AiErrorReason::RateLimit {
                retry_after: None,
                rate_limit: None,
            },
            FailureKind::ContentFilter => AiErrorReason::ContentFilter,
            FailureKind::Provider => AiErrorReason::Provider {
                problem: ProviderProblem::Internal,
                retry_after: None,
            },
        };
        AiError::new(reason, message)
            .with_body(Some(self.body.clone()))
            .with_http(Some(self.http.clone()))
            .with_code(self.code.clone())
    }

    pub fn quota_exceeded(&self, message: impl Into<String>) -> AiError {
        AiError::new(
            AiErrorReason::QuotaExceeded { retry_after: None },
            message.into(),
        )
        .with_body(Some(self.body.clone()))
        .with_http(Some(self.http.clone()))
        .with_code(self.code.clone())
    }

    pub fn content_policy(&self, message: impl Into<String>) -> AiError {
        AiError::new(AiErrorReason::ContentFilter, message.into())
            .with_body(Some(self.body.clone()))
            .with_http(Some(self.http.clone()))
            .with_code(self.code.clone())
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
            StatusState::Running => GenerationStatus::running(),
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
            GenerationStatus::Running(_) => self.job_incomplete(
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
        AiError::new(
            AiErrorReason::JobIncomplete {
                state,
                job_id: job_id.to_owned(),
            },
            format!("{} generation {job_id} {ended}{suffix}", self.identity.name),
        )
        .with_body(Some(self.body.clone()))
        .with_http(Some(self.http.clone()))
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
    pub mode: MediaMode,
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
    http: HttpOptions,
    api_key: Option<Secret>,
    call_middlewares: Vec<Arc<dyn HttpMiddleware>>,
}

impl PollContext {
    /// Resolve download credentials for `url` if and only if `url` shares origin with this route's `base_url`.
    ///
    /// Credentials and scoped call middleware never leave the provider's origin.
    pub async fn credentials(&self, url: &str) -> Result<DownloadCredentials> {
        let (Ok(base), Ok(target)) = (url::Url::parse(&self.base_url), url::Url::parse(url)) else {
            return Ok(DownloadCredentials::default());
        };
        if base.origin() != target.origin() {
            return Ok(DownloadCredentials::default());
        }
        let auth_headers = self
            .model
            .auth()
            .resolve_async(self.model.provider(), self.api_key.as_ref())
            .await?;
        let mut req = HttpRequest::new("GET", url);
        apply_request_headers(&mut req, &self.model, &[], None, auth_headers, &self.http);
        self.model
            .auth()
            .apply_custom(&mut req, self.api_key.as_ref())?;
        Ok(DownloadCredentials {
            headers: req.headers,
            middlewares: self.call_middlewares.clone(),
        })
    }

    /// The absolute URL of `path` on the route's base URL, for results a provider serves at a path it doesn't return.
    pub fn url(&self, path: &str) -> Result<String> {
        join_url(&self.base_url, path, &BTreeMap::new())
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
    fn id(&self) -> &'static str;
    fn kind(&self) -> MediaProtocolKind;

    fn base_url_for(&self, model: &Model) -> Option<String> {
        model.base_url().map(str::to_owned)
    }

    fn start_path(&self, request: &crate::media::video::VideoRequest) -> String;

    /// Headers sent only on the submit POST, never on poll or cancel calls; caller headers win.
    fn start_headers(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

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

/// Shared queued-generation contract implemented by image and video route protocols.
///
/// Mirrors the generic queued client in `packages/ai/src/media-client.ts`.
pub(crate) trait QueuedProtocol: Send + Sync {
    type Request: Clone + Send + Sync + 'static;
    type Response: Send + 'static;
    const MODALITY: &'static str;
    const CANCEL_ARTICLE: &'static str;

    fn kind(&self) -> MediaProtocolKind;
    fn base_url_for(&self, model: &Model) -> Option<String>;
    fn start_path(&self, request: &Self::Request) -> String;
    fn start_headers(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    fn encode_start(&self, request: &Self::Request) -> Result<MediaBody>;
    fn decode_start(
        &self,
        response: ExecutedResponse,
        context: DecodeContext<Self::Request>,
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
    ) -> BoxFuture<'static, Result<Self::Response>>;
    fn cancel_request(&self, token: &str) -> Option<(&'static str, String)>;
}

#[cfg(feature = "image")]
impl QueuedProtocol for dyn ImageRouteProtocol + '_ {
    type Request = crate::media::image::ImageRequest;
    type Response = crate::media::image::ImageResponse;
    const MODALITY: &'static str = "image";
    const CANCEL_ARTICLE: &'static str = "an";

    fn kind(&self) -> MediaProtocolKind {
        ImageRouteProtocol::kind(self)
    }
    fn base_url_for(&self, model: &Model) -> Option<String> {
        ImageRouteProtocol::base_url_for(self, model)
    }
    fn start_path(&self, request: &Self::Request) -> String {
        self.path(request, MediaMode::Generate)
    }
    fn encode_start(&self, request: &Self::Request) -> Result<MediaBody> {
        self.encode_request(request, MediaMode::Generate)
    }
    fn decode_start(
        &self,
        response: ExecutedResponse,
        context: DecodeContext<Self::Request>,
    ) -> BoxFuture<'static, Result<StartedToken>> {
        ImageRouteProtocol::decode_start(self, response, context)
    }
    fn status_path(&self, token: &str) -> String {
        ImageRouteProtocol::status_path(self, token)
    }
    fn decode_status(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, Result<GenerationStatus>> {
        ImageRouteProtocol::decode_status(self, response, context)
    }
    fn result_path(&self, token: &str) -> String {
        ImageRouteProtocol::result_path(self, token)
    }
    fn decode_result(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, Result<Self::Response>> {
        ImageRouteProtocol::decode_result(self, response, context)
    }
    fn cancel_request(&self, token: &str) -> Option<(&'static str, String)> {
        ImageRouteProtocol::cancel_request(self, token)
    }
}

#[cfg(feature = "video")]
impl QueuedProtocol for dyn VideoRouteProtocol + '_ {
    type Request = crate::media::video::VideoRequest;
    type Response = crate::media::video::VideoResponse;
    const MODALITY: &'static str = "video";
    const CANCEL_ARTICLE: &'static str = "a";

    fn kind(&self) -> MediaProtocolKind {
        VideoRouteProtocol::kind(self)
    }
    fn base_url_for(&self, model: &Model) -> Option<String> {
        VideoRouteProtocol::base_url_for(self, model)
    }
    fn start_path(&self, request: &Self::Request) -> String {
        VideoRouteProtocol::start_path(self, request)
    }
    fn start_headers(&self) -> &'static [(&'static str, &'static str)] {
        VideoRouteProtocol::start_headers(self)
    }
    fn encode_start(&self, request: &Self::Request) -> Result<MediaBody> {
        VideoRouteProtocol::encode_start(self, request)
    }
    fn decode_start(
        &self,
        response: ExecutedResponse,
        context: DecodeContext<Self::Request>,
    ) -> BoxFuture<'static, Result<StartedToken>> {
        VideoRouteProtocol::decode_start(self, response, context)
    }
    fn status_path(&self, token: &str) -> String {
        VideoRouteProtocol::status_path(self, token)
    }
    fn decode_status(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, Result<GenerationStatus>> {
        VideoRouteProtocol::decode_status(self, response, context)
    }
    fn result_path(&self, token: &str) -> String {
        VideoRouteProtocol::result_path(self, token)
    }
    fn decode_result(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, Result<Self::Response>> {
        VideoRouteProtocol::decode_result(self, response, context)
    }
    fn cancel_request(&self, token: &str) -> Option<(&'static str, String)> {
        VideoRouteProtocol::cancel_request(self, token)
    }
}

pub(crate) async fn start_queued<P: QueuedProtocol + ?Sized + 'static>(
    client: &Client,
    protocol: &Arc<P>,
    request: P::Request,
    model: &Model,
    http: &HttpOptions,
    api_key: Option<Secret>,
    run_options: &RunOptions,
) -> Result<StartedGeneration<P::Response>> {
    let exchange = Arc::new(resolve_exchange(
        model,
        protocol.base_url_for(model),
        Some(http),
        api_key,
        run_options,
    )?);
    let body = protocol.encode_start(&request)?;
    let path = model
        .api()
        .overrides
        .path
        .clone()
        .unwrap_or_else(|| protocol.start_path(&request));
    let started = crate::retry::retry_future(
        client.retry_for(run_options),
        crate::retry::RetryKind::Unexecuted,
        client.clock().as_ref(),
        || async {
            let url = join_url(&exchange.base_url, &path, &exchange.query)?;
            let response = send_exchange(
                client,
                model,
                &exchange,
                "POST",
                url,
                Some(&body),
                protocol.start_headers(),
            )
            .await?;
            protocol
                .decode_start(
                    response,
                    DecodeContext {
                        request: request.clone(),
                        body: body.clone(),
                        mode: MediaMode::Generate,
                        clock: client.clock().clone(),
                    },
                )
                .await
        },
    )
    .await?;
    let route = build_generation_route(
        client.clone(),
        model.clone(),
        protocol.clone(),
        started.token.clone(),
        exchange,
    );
    Ok(StartedGeneration {
        id: started.token,
        status: started.status,
        route,
    })
}

fn attach_queued<P: QueuedProtocol + ?Sized + 'static>(
    client: &Client,
    protocol: Result<Arc<P>>,
    model: &Model,
    id: &str,
    operation: &str,
    job_options: JobOptions,
) -> Result<GenerationRoute<P::Response>> {
    client.ensure_not_disposed()?;
    let protocol = protocol?;
    if protocol.kind() != MediaProtocolKind::Queued {
        return Err(not_queued_error(P::MODALITY, model, operation));
    }
    let exchange = Arc::new(resolve_exchange(
        model,
        protocol.base_url_for(model),
        None,
        job_options.api_key,
        &job_options.run,
    )?);
    Ok(build_generation_route(
        client.clone(),
        model.clone(),
        protocol,
        id.to_owned(),
        exchange,
    ))
}

pub(crate) async fn queued_status<P: QueuedProtocol + ?Sized + 'static>(
    client: &Client,
    protocol: Result<Arc<P>>,
    model: &Model,
    id: &str,
    job_options: JobOptions,
) -> Result<GenerationStatus> {
    attach_queued(client, protocol, model, id, "status", job_options)?
        .status()
        .await
}

pub(crate) async fn queued_result<P: QueuedProtocol + ?Sized + 'static>(
    client: &Client,
    protocol: Result<Arc<P>>,
    model: &Model,
    id: &str,
    job_options: JobOptions,
) -> Result<P::Response> {
    attach_queued(client, protocol, model, id, "result", job_options)?
        .result()
        .await
}

pub(crate) async fn queued_cancel<P: QueuedProtocol + ?Sized + 'static>(
    client: &Client,
    protocol: Result<Arc<P>>,
    model: &Model,
    id: &str,
    job_options: JobOptions,
) -> Result<()> {
    let route = attach_queued(client, protocol, model, id, "cancel", job_options)?;
    match route.cancel() {
        Some(fut) => fut.await,
        None => Err(AiError::new(
            AiErrorReason::Unsupported {
                operation: format!("{}.cancel", P::MODALITY),
                provider: Some(model.provider().to_owned()),
                route: Some(model.api().name().to_owned()),
            },
            format!(
                "{}/{} has no way to cancel {} {} generation",
                model.provider(),
                model.api().name(),
                P::CANCEL_ARTICLE,
                P::MODALITY,
            ),
        )),
    }
}

struct QueuedHandle<P: ?Sized> {
    client: Client,
    model: Model,
    protocol: Arc<P>,
    token: String,
    exchange: Arc<ResolvedExchange>,
}

fn build_generation_route<P: QueuedProtocol + ?Sized + 'static>(
    client: Client,
    model: Model,
    protocol: Arc<P>,
    token: String,
    exchange: Arc<ResolvedExchange>,
) -> GenerationRoute<P::Response> {
    let cancel_endpoint = protocol.cancel_request(&token);
    let handle = Arc::new(QueuedHandle {
        client,
        model,
        protocol,
        token,
        exchange,
    });
    let cancel_fn = cancel_endpoint.map(|(method, path)| {
        let h = handle.clone();
        Arc::new(move || -> BoxFuture<'static, Result<()>> {
            let h = h.clone();
            let path = path.clone();
            Box::pin(async move {
                let _ = call_followup(&h.client, &h.model, &h.exchange, method, &path).await?;
                Ok(())
            })
        }) as Arc<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>
    });
    let status_h = handle.clone();
    GenerationRoute::new(
        move || {
            let h = status_h.clone();
            Box::pin(async move {
                let path = h.protocol.status_path(&h.token);
                let resp = call_get_with_retry(&h.client, &h.model, &h.exchange, &path).await?;
                let ctx = make_poll_context(
                    h.token.clone(),
                    &h.model,
                    &h.exchange,
                    h.client.clock().clone(),
                );
                h.protocol.decode_status(resp, ctx).await
            })
        },
        move || {
            let h = handle.clone();
            Box::pin(async move {
                let path = h.protocol.result_path(&h.token);
                let resp = call_get_with_retry(&h.client, &h.model, &h.exchange, &path).await?;
                let ctx = make_poll_context(
                    h.token.clone(),
                    &h.model,
                    &h.exchange,
                    h.client.clock().clone(),
                );
                h.protocol.decode_result(resp, ctx).await
            })
        },
        cancel_fn,
    )
}

pub(crate) struct ResolvedExchange {
    pub base_url: String,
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
    let base_url = base_url_override.ok_or_else(|| model.missing_base_url())?;
    let merged_http = match request_http {
        Some(h) => model.http().merge(h),
        None => model.http().clone(),
    };
    let mut query = model.query().clone();
    query.extend(
        merged_http
            .query
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    Ok(ResolvedExchange {
        base_url,
        query,
        http: merged_http,
        api_key,
        call_middlewares: options.middlewares.clone(),
    })
}

pub(crate) async fn submit_media_body(
    client: &Client,
    model: &Model,
    exchange: &ResolvedExchange,
    path: &str,
    body: &MediaBody,
) -> Result<ExecutedResponse> {
    let url = join_url(&exchange.base_url, path, &exchange.query)?;
    send_exchange(client, model, exchange, "POST", url, Some(body), &[]).await
}

pub(crate) async fn call_followup(
    client: &Client,
    model: &Model,
    exchange: &ResolvedExchange,
    method: &str,
    path: &str,
) -> Result<ExecutedResponse> {
    let url = resolve_followup_url(&exchange.base_url, path, &exchange.query)?;
    send_exchange(client, model, exchange, method, url, None, &[]).await
}

async fn send_exchange(
    client: &Client,
    model: &Model,
    exchange: &ResolvedExchange,
    method: &str,
    url: String,
    body: Option<&MediaBody>,
    fixed_headers: &[(&str, &str)],
) -> Result<ExecutedResponse> {
    send_media_request(
        client.executor()?,
        MediaHttpRequest {
            model,
            method,
            url,
            body,
            fixed_headers,
            merged_http: &exchange.http,
            api_key: exchange.api_key.as_ref(),
            middlewares: &exchange.call_middlewares,
        },
    )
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
    crate::media::job::retry_read(client.clock(), || {
        call_followup(client, model, exchange, "GET", path)
    })
    .await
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
        http: exchange.http.clone(),
        api_key: exchange.api_key.clone(),
        call_middlewares: exchange.call_middlewares.clone(),
    }
}

fn resolve_followup_url(
    base_url: &str,
    path: &str,
    query: &BTreeMap<String, String>,
) -> Result<String> {
    if !path.starts_with("http://") && !path.starts_with("https://") {
        return join_url(base_url, path, query);
    }
    let mut parsed = url::Url::parse(path).map_err(|_| {
        AiError::invalid_output(
            "media",
            format!("The provider returned an invalid URL: {path}"),
            None,
        )
    })?;
    if !query.is_empty() {
        let existing: Vec<(String, String)> = parsed
            .query_pairs()
            .filter(|(k, _)| !query.contains_key(k.as_ref()))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let mut pairs = parsed.query_pairs_mut();
        pairs.clear();
        pairs.extend_pairs(existing);
        pairs.extend_pairs(query.iter());
    }
    Ok(parsed.to_string())
}

// ---------------------------------------------------------------------------
// Shared media helpers (port of protocols/utils/media-input.ts & protocols/shared.ts)
// ---------------------------------------------------------------------------

pub(crate) use crate::protocols::shared::encode_uri_component;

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

/// Build an `Unsupported` error when a job verb is called on a non-queued route.
pub fn not_queued_error(modality: &str, model: &Model, operation: &str) -> AiError {
    AiError::new(
        AiErrorReason::Unsupported {
            operation: format!("{modality}.{operation}"),
            provider: Some(model.provider().to_owned()),
            route: Some(model.api().name().to_owned()),
        },
        format!(
            "{}/{} is not a queued route; use generate or stream",
            model.provider(),
            model.api().name()
        ),
    )
}

/// Format a duration in seconds without trailing `.0` for whole numbers (e.g. `3.0` -> `"3s"`, `2.5` -> `"2.5s"`).
pub fn format_seconds_tag(seconds: f64) -> String {
    if seconds.fract() == 0.0 && seconds >= (i64::MIN as f64) && seconds <= (i64::MAX as f64) {
        format!("{}s", seconds as i64)
    } else {
        format!("{seconds}s")
    }
}

/// Parse a positive, finite aspect ratio string (`<number>:<number>`, e.g. `16:9` or `1.5:1`).
pub(crate) fn parse_aspect(value: &str) -> Option<f64> {
    let (w, h) = value.split_once(':')?;
    if !is_unsigned_decimal(w) || !is_unsigned_decimal(h) {
        return None;
    }
    let w: f64 = w.parse().ok()?;
    let h: f64 = h.parse().ok()?;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let ratio = w / h;
    (ratio.is_finite() && ratio > 0.0).then_some(ratio)
}

/// Validate aspect ratio strings (`<number>:<number>`, e.g. `16:9` or `1.5:1`).
pub fn is_valid_aspect_ratio(value: &str) -> bool {
    parse_aspect(value).is_some()
}

pub(crate) fn is_unsigned_decimal(s: &str) -> bool {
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
