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
    AwaitOptions, GenerationJob, GenerationStatus, JobOptions, ProgressEvent, StartedGeneration,
    result_events, wait,
};
use crate::media::protocol::{
    MediaProtocolKind, VideoRouteProtocol, is_valid_aspect_ratio, merge_native_defaults,
    not_queued_error, queued_cancel, queued_result, queued_status, start_queued,
};
use crate::provider::Model;
use crate::sanitize;
use crate::schema::events::Usage;
use crate::schema::media::MediaAsset;
use crate::schema::native_options::VideoNativeOptions;
use crate::schema::options::{HttpOptions, NativeMap, NativeMetadata, Resolution, deep_merge_json};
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
    pub native: Option<VideoNativeOptions>,
    /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
    pub http: HttpOptions,
    /// Per-request credential override taking precedence over provider auth.
    pub api_key: Option<Secret>,
    pub(crate) native_raw: NativeMap,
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
            native: None,
            http: HttpOptions::default(),
            api_key: None,
            native_raw: NativeMap::new(),
        }
    }

    /// Set the starting frame asset.
    pub fn start(mut self, asset: MediaAsset) -> Self {
        self.start = Some(asset);
        self
    }

    /// Set end.
    pub fn end(mut self, asset: MediaAsset) -> Self {
        self.end = Some(asset);
        self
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
    pub fn native(mut self, options: impl Into<VideoNativeOptions>) -> Self {
        self.native = Some(options.into());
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
#[non_exhaustive]
pub struct VideoResponse {
    /// Generated video assets.
    pub videos: Vec<MediaAsset>,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Terminal metadata carried by [`VideoEvent::Finish`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VideoFinishEvent {
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl VideoResponse {
    /// Create a new `VideoResponse`.
    pub fn new(videos: impl IntoIterator<Item = MediaAsset>) -> Self {
        Self {
            videos: videos.into_iter().collect(),
            usage: None,
            native: None,
        }
    }

    /// Attach usage reported for the response.
    pub fn usage(mut self, usage: Usage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Attach provider-native metadata.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }
}

impl VideoFinishEvent {
    /// Create a new `VideoFinishEvent`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach usage reported for the response.
    pub fn usage(mut self, usage: Usage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Attach provider-native metadata.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }
}

/// Provider-neutral video stream event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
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
        queued_status(self.client, video_protocol(model), model, id, job_options).await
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
        queued_result(self.client, video_protocol(model), model, id, job_options).await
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
        queued_cancel(self.client, video_protocol(model), model, id, job_options).await
    }

    async fn start_inner(
        &self,
        mut request: VideoRequest,
        protocol: &Arc<dyn VideoRouteProtocol>,
        run_options: &RunOptions,
    ) -> Result<StartedGeneration<VideoResponse>> {
        if let Some(opts) = &request.native {
            opts.validate_for(protocol.id())?;
            deep_merge_json(&mut request.native_raw, opts.to_wire_map());
        }
        request.native_raw = merge_native_defaults(&request.model, &request.native_raw);
        request.http = request.model.http().merge(&request.http);
        sanitize::text(&mut request.prompt);
        sanitize::wire(&mut request.resolution, Resolution::as_str);
        sanitize::object(&mut request.native_raw);
        sanitize::http(&mut request.http);
        let model = request.model.clone();
        let http = request.http.clone();
        let api_key = request.api_key.clone();
        start_queued(
            self.client,
            protocol,
            request,
            &model,
            &http,
            api_key,
            run_options,
        )
        .await
    }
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
