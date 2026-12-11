//! Video generation API (`VideoRequest`, `VideoResponse`, `VideoEvent`, `VideoClient`).
//!
//! Mirrors `packages/ai/src/video.ts` and `packages/ai/src/media-client.ts`.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_core::Stream;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use crate::api::{ApiImpl, ApiKind};
use crate::client::{Client, RunOptions};
use crate::error::{AiError, AiErrorReason, ProviderProblem, Result};
use crate::generation::{
    AwaitOptions, GenerationJob, GenerationRoute, GenerationStatus, JobOptions, ProgressEvent,
    StartedGeneration, result_events, wait,
};
use crate::media::protocol::{
    DecodeContext, MediaProtocolKind, ResolvedExchange, VideoRouteProtocol, call_followup,
    call_get_with_retry, is_valid_aspect_ratio, make_poll_context, merge_native_defaults,
    not_queued_error, resolve_exchange, submit_media_body,
};
use crate::provider::Model;
use crate::schema::events::Usage;
use crate::schema::media::{MediaAsset, MediaAssetInput};
use crate::schema::options::{HttpOptions, NativeMetadata, NativeOptions, deep_merge_json};
use crate::schema::provider_options::VideoProviderOptions;
use crate::secret::Secret;

/// Normalized video generation request.
#[derive(Debug, Clone)]
pub struct VideoRequest {
    /// Target model selected from a configured provider.
    pub model: Model,
    /// Text prompt describing the requested generation.
    pub prompt: String,
    /// Exact first frame image.
    pub start: Option<MediaAsset>,
    /// Exact last frame image.
    pub end: Option<MediaAsset>,
    /// Images, videos, or audio that guide the subject or style without pinning a frame.
    pub references: Vec<MediaAsset>,
    /// Output video length (must be > 0).
    pub duration: Option<std::time::Duration>,
    /// `WIDTH:HEIGHT` aspect ratio, or [`crate::AspectRatio::Auto`] to follow the input image.
    pub aspect: Option<crate::schema::options::AspectRatio>,
    /// Output resolution (e.g. [`crate::Resolution::P720`], [`crate::Resolution::K4`], or provider-specific).
    pub resolution: Option<crate::schema::options::Resolution>,
    /// Whether the video has a generated soundtrack.
    pub sound: Option<bool>,
    /// Typed, protocol-validated per-provider video options.
    pub provider_options: Option<VideoProviderOptions>,
    /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
    pub http: HttpOptions,
    /// Per-request credential override taking precedence over provider auth.
    pub api_key: Option<Secret>,
    pub(crate) native: NativeOptions,
}

impl VideoRequest {
    /// Create a new `VideoRequest`.
    pub fn new(model: Model, prompt: impl Into<String>) -> Self {
        Self {
            model,
            prompt: prompt.into(),
            start: None,
            end: None,
            references: Vec::new(),
            duration: None,
            aspect: None,
            resolution: None,
            sound: None,
            provider_options: None,
            http: HttpOptions::default(),
            api_key: None,
            native: NativeOptions::new(),
        }
    }

    /// Submit an asynchronous job and return its provider job handle immediately.
    pub fn start(mut self, asset: MediaAsset) -> Self {
        self.start = Some(asset);
        self
    }

    /// Normalize a plain image input for the start frame (rejects known non-images).
    pub fn try_start(mut self, input: impl Into<MediaAssetInput>) -> Result<Self> {
        self.start = Some(MediaAsset::image(input, None)?);
        Ok(self)
    }

    /// Set end.
    pub fn end(mut self, asset: MediaAsset) -> Self {
        self.end = Some(asset);
        self
    }

    /// Normalize a plain image input for the end frame (rejects known non-images).
    pub fn try_end(mut self, input: impl Into<MediaAssetInput>) -> Result<Self> {
        self.end = Some(MediaAsset::image(input, None)?);
        Ok(self)
    }

    /// Set reference.
    pub fn reference(mut self, asset: MediaAsset) -> Self {
        self.references.push(asset);
        self
    }

    /// Set references.
    pub fn references(mut self, assets: impl IntoIterator<Item = MediaAsset>) -> Self {
        self.references.extend(assets);
        self
    }

    /// Set try references.
    pub fn try_references<I>(mut self, inputs: impl IntoIterator<Item = I>) -> Result<Self>
    where
        I: Into<MediaAssetInput>,
    {
        for input in inputs {
            self.references.push(MediaAsset::make(input, None)?);
        }
        Ok(self)
    }

    /// Set the desired video length.
    pub fn duration(mut self, duration: std::time::Duration) -> Self {
        self.duration = Some(duration);
        self
    }

    /// Set the desired output aspect ratio.
    pub fn aspect(mut self, aspect: impl Into<crate::schema::options::AspectRatio>) -> Self {
        self.aspect = Some(aspect.into());
        self
    }

    /// Set the desired output resolution tier.
    pub fn resolution(mut self, resolution: impl Into<crate::schema::options::Resolution>) -> Self {
        self.resolution = Some(resolution.into());
        self
    }

    /// Set sound.
    pub fn sound(mut self, sound: bool) -> Self {
        self.sound = Some(sound);
        self
    }

    /// Attach typed, protocol-checked per-provider video options.
    pub fn provider_options(mut self, options: impl Into<VideoProviderOptions>) -> Self {
        self.provider_options = Some(options.into());
        self
    }

    /// Set HTTP.
    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    /// Set API key.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }
}

/// Completed video generation response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoResponse {
    /// Generated video assets.
    pub videos: Vec<MediaAsset>,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native options or metadata (unknown keys pass through unchanged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Terminal metadata carried by [`VideoEvent::Finish`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoFinishEvent {
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native options or metadata (unknown keys pass through unchanged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Provider-neutral video stream event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum VideoEvent {
    /// Generation progress variant.
    GenerationProgress(ProgressEvent),
    /// Video variant.
    Video {
        /// Zero-based index of the completed video.
        index: usize,
        /// Completed video asset.
        video: MediaAsset,
    },
    /// Finish variant.
    Finish(Box<VideoFinishEvent>),
}

impl VideoEvent {
    /// Return event type.
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::GenerationProgress(_) => "generation-progress",
            Self::Video { .. } => "video",
            Self::Finish { .. } => "finish",
        }
    }
}

/// Stream of [`VideoEvent`] items with convenience `.collect_response()` folding.
pub struct VideoEventStream {
    inner: Pin<Box<dyn Stream<Item = Result<VideoEvent>> + Send>>,
}

impl VideoEventStream {
    /// Create a new `VideoEventStream`.
    pub fn new(stream: impl Stream<Item = Result<VideoEvent>> + Send + 'static) -> Self {
        Self {
            inner: Box::pin(stream),
        }
    }

    /// Pull the next [`VideoEvent`] from this stream without requiring `futures_util::StreamExt`.
    pub async fn next(&mut self) -> Option<Result<VideoEvent>> {
        self.inner.next().await
    }

    /// Consume the stream and fold its events into a [`VideoResponse`].
    pub async fn collect_response(mut self) -> Result<VideoResponse> {
        let mut events = Vec::new();
        while let Some(item) = self.inner.next().await {
            events.push(item?);
        }
        collect_video_response(&events)
    }
}

impl Stream for VideoEventStream {
    type Item = Result<VideoEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

/// Fold a completed sequence of [`VideoEvent`]s into a [`VideoResponse`].
pub(crate) fn collect_video_response(events: &[VideoEvent]) -> Result<VideoResponse> {
    let finish = events.iter().find_map(|event| match event {
        VideoEvent::Finish(f) => Some((f.usage.clone(), f.native.clone())),
        _ => None,
    });
    let Some((usage, native)) = finish else {
        return Err(AiError::new(
            AiErrorReason::Provider {
                problem: ProviderProblem::IncompleteStream,
                retry_after: None,
            },
            "The video stream completed without a finish event",
        ));
    };
    let videos = events
        .iter()
        .filter_map(|event| match event {
            VideoEvent::Video { video, .. } => Some(video.clone()),
            _ => None,
        })
        .collect();
    Ok(VideoResponse {
        videos,
        usage,
        native,
    })
}

pub(crate) fn expand_video_response(response: VideoResponse) -> Vec<VideoEvent> {
    let mut out: Vec<VideoEvent> = response
        .videos
        .into_iter()
        .enumerate()
        .map(|(index, video)| VideoEvent::Video { index, video })
        .collect();
    out.push(VideoEvent::Finish(Box::new(VideoFinishEvent {
        usage: response.usage,
        native: response.native,
    })));
    out
}

/// Video modality operations bound to a [`Client`].
#[derive(Clone, Copy)]
pub struct VideoClient<'a> {
    client: &'a Client,
}

define_media_await_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`VideoClient::generate`].
    pub struct VideoGenerateCall<'a>(VideoClient, VideoRequest) -> VideoResponse {
        run = run_generate;
    }
}

define_media_await_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`VideoClient::stream`].
    pub struct VideoStreamCall<'a>(VideoClient, VideoRequest) -> VideoEventStream {
        run = run_stream;
    }
}

define_media_run_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`VideoClient::start`].
    pub struct VideoStartCall<'a>(VideoClient, VideoRequest) -> GenerationJob {
        run = run_start;
    }
}

define_media_job_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`VideoClient::status`].
    pub struct VideoStatusCall<'a>(VideoClient) -> GenerationStatus {
        run = run_status;
    }
}

define_media_job_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`VideoClient::result`].
    pub struct VideoResultCall<'a>(VideoClient) -> VideoResponse {
        run = run_result;
    }
}

define_media_job_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`VideoClient::cancel`].
    pub struct VideoCancelCall<'a>(VideoClient) -> () {
        run = run_cancel;
    }
}

impl<'a> VideoClient<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Submit a generation, poll it until it finishes, and return the videos.
    pub fn generate(&self, request: VideoRequest) -> VideoGenerateCall<'a> {
        VideoGenerateCall {
            client: *self,
            request,
            options: AwaitOptions::default(),
        }
    }

    async fn run_generate(
        &self,
        request: VideoRequest,
        await_options: AwaitOptions,
    ) -> Result<VideoResponse> {
        let run_options = await_options.run.clone();
        self.client.ensure_not_disposed()?;
        if let Some(test) = self.client.test_backend() {
            let Some(handler) = &test.video.generate else {
                return Err(crate::testing::TestBackend::not_implemented(
                    "video.generate",
                ));
            };
            return handler(request).await;
        }
        let protocol = video_protocol(&request.model)?;
        validate_video_request(&request)?;
        let poll = await_options.resolved_poll();
        let started = self.start_inner(request, &protocol, &run_options).await?;
        wait(started, poll, self.client.clock()).await
    }

    /// Submit a generation and stream progress events, then each video and `finish`.
    pub fn stream(&self, request: VideoRequest) -> VideoStreamCall<'a> {
        VideoStreamCall {
            client: *self,
            request,
            options: AwaitOptions::default(),
        }
    }

    async fn run_stream(
        &self,
        request: VideoRequest,
        await_options: AwaitOptions,
    ) -> Result<VideoEventStream> {
        let run_options = await_options.run.clone();
        self.client.ensure_not_disposed()?;
        if let Some(test) = self.client.test_backend() {
            let Some(handler) = &test.video.stream else {
                return Err(crate::testing::TestBackend::not_implemented("video.stream"));
            };
            return handler(request).await;
        }
        let protocol = video_protocol(&request.model)?;
        validate_video_request(&request)?;
        let poll = await_options.resolved_poll();
        let started = self.start_inner(request, &protocol, &run_options).await?;
        let stream = result_events(
            started,
            VideoEvent::GenerationProgress,
            expand_video_response,
            poll,
            self.client.clock().clone(),
        );
        Ok(VideoEventStream::new(stream))
    }

    /// Submit a generation and return its job ID at once without polling.
    pub fn start(&self, request: VideoRequest) -> VideoStartCall<'a> {
        VideoStartCall {
            client: *self,
            request,
            options: RunOptions::default(),
        }
    }

    async fn run_start(
        &self,
        request: VideoRequest,
        run_options: RunOptions,
    ) -> Result<GenerationJob> {
        self.client.ensure_not_disposed()?;
        if let Some(test) = self.client.test_backend() {
            let Some(handler) = &test.video.start else {
                return Err(crate::testing::TestBackend::not_implemented("video.start"));
            };
            return handler(request).await;
        }
        let protocol = video_protocol(&request.model)?;
        validate_video_request(&request)?;
        if protocol.kind() != MediaProtocolKind::Queued {
            return Err(not_queued_error("video", &request.model, "start"));
        }
        let started = self.start_inner(request, &protocol, &run_options).await?;
        Ok(GenerationJob { id: started.id })
    }

    /// Read one status snapshot for a job ID.
    pub fn status(&self, model: &Model, id: impl Into<String>) -> VideoStatusCall<'a> {
        VideoStatusCall {
            client: *self,
            model: model.clone(),
            id: id.into(),
            options: JobOptions::default(),
        }
    }

    async fn run_status(
        &self,
        model: &Model,
        id: &str,
        job_options: JobOptions,
    ) -> Result<GenerationStatus> {
        self.client.ensure_not_disposed()?;
        if let Some(test) = self.client.test_backend() {
            let Some(handler) = &test.video.status else {
                return Err(crate::testing::TestBackend::not_implemented("video.status"));
            };
            return handler(model.clone(), id.to_owned()).await;
        }
        let run_options = job_options.run.clone();
        let route = self.attach(model, id, "status", job_options, run_options)?;
        route.status().await
    }

    /// Read the finished result for a job ID.
    pub fn result(&self, model: &Model, id: impl Into<String>) -> VideoResultCall<'a> {
        VideoResultCall {
            client: *self,
            model: model.clone(),
            id: id.into(),
            options: JobOptions::default(),
        }
    }

    async fn run_result(
        &self,
        model: &Model,
        id: &str,
        job_options: JobOptions,
    ) -> Result<VideoResponse> {
        self.client.ensure_not_disposed()?;
        if let Some(test) = self.client.test_backend() {
            let Some(handler) = &test.video.result else {
                return Err(crate::testing::TestBackend::not_implemented("video.result"));
            };
            return handler(model.clone(), id.to_owned()).await;
        }
        let run_options = job_options.run.clone();
        let route = self.attach(model, id, "result", job_options, run_options)?;
        route.result().await
    }

    /// Ask the provider to stop a job; fails with `Unsupported` when the provider has no cancel call.
    pub fn cancel(&self, model: &Model, id: impl Into<String>) -> VideoCancelCall<'a> {
        VideoCancelCall {
            client: *self,
            model: model.clone(),
            id: id.into(),
            options: JobOptions::default(),
        }
    }

    async fn run_cancel(&self, model: &Model, id: &str, job_options: JobOptions) -> Result<()> {
        self.client.ensure_not_disposed()?;
        if let Some(test) = self.client.test_backend() {
            let Some(handler) = &test.video.cancel else {
                return Err(crate::testing::TestBackend::not_implemented("video.cancel"));
            };
            return handler(model.clone(), id.to_owned()).await;
        }
        let run_options = job_options.run.clone();
        let route = self.attach(model, id, "cancel", job_options, run_options)?;
        match route.cancel() {
            Some(fut) => fut.await,
            None => Err(AiError::new(
                AiErrorReason::Unsupported {
                    operation: "video.cancel".into(),
                    provider: Some(model.provider().to_owned()),
                    route: Some(model.api().name().to_owned()),
                },
                format!(
                    "{}/{} has no way to cancel a video generation",
                    model.provider(),
                    model.api().name()
                ),
            )),
        }
    }

    async fn start_inner(
        &self,
        mut request: VideoRequest,
        protocol: &Arc<dyn VideoRouteProtocol>,
        run_options: &RunOptions,
    ) -> Result<StartedGeneration<VideoResponse>> {
        if let Some(opts) = &request.provider_options {
            opts.validate_for(protocol.id())?;
            deep_merge_json(&mut request.native, opts.to_wire_map());
        }
        request.native = merge_native_defaults(&request.model, &request.native);
        request.http = request.model.http().merge(&request.http);
        let exchange = Arc::new(resolve_exchange(
            &request.model,
            protocol.base_url_for(&request.model),
            Some(&request.http),
            request.api_key.clone(),
            run_options,
        )?);
        let body = protocol.encode_start(&request)?;
        let path = protocol.start_path(&request);
        let response =
            submit_media_body(self.client, &request.model, &exchange, &path, &body).await?;
        let model = request.model.clone();
        let started = protocol
            .decode_start(
                response,
                DecodeContext {
                    request,
                    body,
                    clock: self.client.clock().clone(),
                },
            )
            .await?;
        let route = build_video_generation_route(
            self.client.clone(),
            model,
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

    fn attach(
        &self,
        model: &Model,
        id: &str,
        operation: &str,
        job_options: JobOptions,
        run_options: RunOptions,
    ) -> Result<GenerationRoute<VideoResponse>> {
        let protocol = video_protocol(model)?;
        if protocol.kind() != MediaProtocolKind::Queued {
            return Err(not_queued_error("video", model, operation));
        }
        let exchange = Arc::new(resolve_exchange(
            model,
            protocol.base_url_for(model),
            None,
            job_options.api_key,
            &run_options,
        )?);
        Ok(build_video_generation_route(
            self.client.clone(),
            model.clone(),
            protocol,
            id.to_owned(),
            exchange,
        ))
    }
}

fn build_video_generation_route(
    client: Client,
    model: Model,
    protocol: Arc<dyn VideoRouteProtocol>,
    token: String,
    exchange: Arc<ResolvedExchange>,
) -> GenerationRoute<VideoResponse> {
    let status_client = client.clone();
    let status_model = model.clone();
    let status_protocol = protocol.clone();
    let status_token = token.clone();
    let status_exchange = exchange.clone();

    let result_client = client.clone();
    let result_model = model.clone();
    let result_protocol = protocol.clone();
    let result_token = token.clone();
    let result_exchange = exchange.clone();

    let cancel_fn = protocol.cancel_request(&token).map(|(method, path)| {
        let cancel_client = client.clone();
        let cancel_model = model.clone();
        let cancel_exchange = exchange.clone();
        Arc::new(
            move || -> crate::transport::BoxFuture<'static, Result<()>> {
                let cancel_client = cancel_client.clone();
                let cancel_model = cancel_model.clone();
                let cancel_exchange = cancel_exchange.clone();
                let path = path.clone();
                Box::pin(async move {
                    let _ = call_followup(
                        &cancel_client,
                        &cancel_model,
                        &cancel_exchange,
                        method,
                        &path,
                    )
                    .await?;
                    Ok(())
                })
            },
        ) as Arc<dyn Fn() -> crate::transport::BoxFuture<'static, Result<()>> + Send + Sync>
    });

    GenerationRoute::new(
        move || {
            let client = status_client.clone();
            let model = status_model.clone();
            let protocol = status_protocol.clone();
            let token = status_token.clone();
            let exchange = status_exchange.clone();
            Box::pin(async move {
                let path = protocol.status_path(&token);
                let resp = call_get_with_retry(&client, &model, &exchange, &path).await?;
                let ctx = make_poll_context(token, &model, &exchange, client.clock().clone());
                protocol.decode_status(resp, ctx).await
            })
        },
        move || {
            let client = result_client.clone();
            let model = result_model.clone();
            let protocol = result_protocol.clone();
            let token = result_token.clone();
            let exchange = result_exchange.clone();
            Box::pin(async move {
                let path = protocol.result_path(&token);
                let resp = call_get_with_retry(&client, &model, &exchange, &path).await?;
                let ctx = make_poll_context(token, &model, &exchange, client.clock().clone());
                protocol.decode_result(resp, ctx).await
            })
        },
        cancel_fn,
    )
}

fn video_protocol(model: &Model) -> Result<Arc<dyn VideoRouteProtocol>> {
    if model.kind() != ApiKind::Video {
        return Err(AiError::invalid_request(format!(
            "Expected a video model, got {:?} model `{}`",
            model.kind(),
            model.id()
        )));
    }
    match &model.api().implementation {
        ApiImpl::Video(protocol) => Ok(protocol.clone()),
        _ => Err(AiError::invalid_request(format!(
            "API `{}` is not a video API",
            model.api().name()
        ))),
    }
}

fn validate_video_request(request: &VideoRequest) -> Result<()> {
    if let Some(start) = &request.start
        && !start.is_valid_image()
    {
        return Err(AiError::invalid_request(format!(
            "expected an image, got {}",
            start.media_type
        )));
    }
    if let Some(end) = &request.end
        && !end.is_valid_image()
    {
        return Err(AiError::invalid_request(format!(
            "expected an image, got {}",
            end.media_type
        )));
    }
    if let Some(duration) = request.duration
        && duration.is_zero()
    {
        return Err(AiError::invalid_request(
            "Video duration must be greater than zero",
        ));
    }
    if let Some(aspect) = &request.aspect
        && aspect != "auto"
        && !is_valid_aspect_ratio(aspect.as_str())
    {
        return Err(AiError::invalid_request(format!(
            "Invalid video aspect ratio `{aspect}`; expected `WIDTH:HEIGHT` or `auto`"
        )));
    }
    Ok(())
}
