//! Image generation and editing API (`ImageRequest`, `ImageResponse`, `ImageEvent`, `ImageClient`).
//!
//! Mirrors `packages/ai/src/image.ts` and `packages/ai/src/media-client.ts`.

use std::num::NonZeroU32;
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
    DecodeContext, ImageRouteProtocol, MediaMode, MediaProtocolKind, is_valid_aspect_ratio,
    merge_native_defaults, not_queued_error, queued_cancel, queued_result, queued_status,
    resolve_exchange, start_queued, submit_media_body,
};
use crate::provider::Model;
use crate::sanitize;
use crate::schema::events::Usage;
use crate::schema::media::MediaAsset;
use crate::schema::native_options::ImageNativeOptions;
use crate::schema::options::{HttpOptions, NativeMap, NativeMetadata, Resolution, deep_merge_json};
use crate::secret::Secret;

/// Normalized image generation or editing request.
#[derive(Debug, Clone)]
pub struct ImageRequest {
    /// Target model selected from a configured provider.
    pub model: Model,
    /// Text prompt describing the requested generation.
    pub prompt: String,
    /// Edit sources or style/subject references, in order.
    pub images: Vec<MediaAsset>,
    /// Number of outputs to generate.
    pub n: Option<NonZeroU32>,
    /// Target output aspect ratio.
    pub aspect: Option<crate::schema::options::AspectRatio>,
    /// Target output resolution tier.
    pub resolution: Option<crate::schema::options::Resolution>,
    /// Typed, protocol-validated per-provider image options.
    pub native: Option<ImageNativeOptions>,
    /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
    pub http: HttpOptions,
    /// Per-request credential override taking precedence over provider auth.
    pub api_key: Option<Secret>,
    pub(crate) native_raw: NativeMap,
}

impl ImageRequest {
    /// Create a new `ImageRequest`.
    pub fn new(model: Model, prompt: impl Into<String>) -> Self {
        Self {
            model,
            prompt: prompt.into(),
            images: Vec::new(),
            n: None,
            aspect: None,
            resolution: None,
            native: None,
            http: HttpOptions::default(),
            api_key: None,
            native_raw: NativeMap::new(),
        }
    }

    /// Set image.
    pub fn image(mut self, asset: MediaAsset) -> Self {
        self.images.push(asset);
        self
    }

    /// Set images.
    pub fn images(mut self, assets: impl IntoIterator<Item = MediaAsset>) -> Self {
        self.images.extend(assets);
        self
    }

    /// Set the number of images to generate (positive integer guaranteed by `NonZeroU32`).
    pub fn n(mut self, n: NonZeroU32) -> Self {
        self.n = Some(n);
        self
    }

    /// Parse a `u32` image count into `NonZeroU32`, rejecting `0` with `InvalidRequest`.
    pub fn try_n(mut self, n: u32) -> Result<Self> {
        let count = NonZeroU32::new(n)
            .ok_or_else(|| AiError::invalid_request("Image n must be a positive integer"))?;
        self.n = Some(count);
        Ok(self)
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

    /// Attach typed, protocol-checked per-provider image options.
    pub fn native(mut self, options: impl Into<ImageNativeOptions>) -> Self {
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

/// Completed image generation response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ImageResponse {
    /// Generated or input image assets.
    pub images: Vec<MediaAsset>,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
    /// Warnings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
}

/// Terminal metadata carried by [`ImageEvent::Finish`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ImageFinishEvent {
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
    /// Warnings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
}

impl ImageResponse {
    /// Create a new `ImageResponse`.
    pub fn new(images: impl IntoIterator<Item = MediaAsset>) -> Self {
        Self {
            images: images.into_iter().collect(),
            usage: None,
            native: None,
            warnings: None,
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

    /// Set response warnings.
    pub fn warnings(mut self, warnings: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.warnings = Some(warnings.into_iter().map(Into::into).collect());
        self
    }
}

impl ImageFinishEvent {
    /// Create a new `ImageFinishEvent`.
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

    /// Set response warnings.
    pub fn warnings(mut self, warnings: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.warnings = Some(warnings.into_iter().map(Into::into).collect());
        self
    }
}

/// Provider-neutral image stream event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum ImageEvent {
    /// Generation progress variant.
    GenerationProgress(ProgressEvent),
    /// Image partial variant.
    ImagePartial {
        /// Zero-based index of the image being streamed.
        index: usize,
        /// Partial preview image asset.
        image: MediaAsset,
    },
    /// Image variant.
    Image {
        /// Zero-based index of the completed image.
        index: usize,
        /// Completed image asset.
        image: MediaAsset,
    },
    /// Finish variant.
    Finish(Box<ImageFinishEvent>),
}

impl ImageEvent {
    /// Return event type.
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::GenerationProgress(_) => "generation-progress",
            Self::ImagePartial { .. } => "image-partial",
            Self::Image { .. } => "image",
            Self::Finish { .. } => "finish",
        }
    }
}

/// Stream of [`ImageEvent`] items with convenience `.collect_response()` folding.
pub struct ImageEventStream {
    inner: Pin<Box<dyn Stream<Item = Result<ImageEvent>> + Send>>,
}

impl ImageEventStream {
    /// Create a new `ImageEventStream`.
    pub fn new(stream: impl Stream<Item = Result<ImageEvent>> + Send + 'static) -> Self {
        Self {
            inner: Box::pin(stream),
        }
    }

    /// Pull the next [`ImageEvent`] from this stream without requiring `futures_util::StreamExt`.
    pub async fn next(&mut self) -> Option<Result<ImageEvent>> {
        self.inner.next().await
    }

    /// Consume the stream and fold its events into an [`ImageResponse`].
    pub async fn collect_response(mut self) -> Result<ImageResponse> {
        let mut events = Vec::new();
        while let Some(item) = self.inner.next().await {
            events.push(item?);
        }
        collect_image_response(&events)
    }
}

impl Stream for ImageEventStream {
    type Item = Result<ImageEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

/// Fold a completed sequence of [`ImageEvent`]s into an [`ImageResponse`].
///
/// Fails with [`ProviderProblem::IncompleteStream`] if no `Finish` event is present.
pub(crate) fn collect_image_response(events: &[ImageEvent]) -> Result<ImageResponse> {
    let finish = events.iter().find_map(|event| match event {
        ImageEvent::Finish(f) => Some((f.usage.clone(), f.native.clone(), f.warnings.clone())),
        _ => None,
    });
    let Some((usage, native, warnings)) = finish else {
        return Err(AiError::new(
            AiErrorReason::Provider {
                problem: ProviderProblem::IncompleteStream,
                retry_after: None,
            },
            "The image stream completed without a finish event",
        ));
    };
    let images = events
        .iter()
        .filter_map(|event| match event {
            ImageEvent::Image { image, .. } => Some(image.clone()),
            _ => None,
        })
        .collect();
    Ok(ImageResponse {
        images,
        usage,
        native,
        warnings,
    })
}

pub(crate) fn expand_image_response(response: ImageResponse) -> Vec<ImageEvent> {
    let mut out: Vec<ImageEvent> = response
        .images
        .into_iter()
        .enumerate()
        .map(|(index, image)| ImageEvent::Image { index, image })
        .collect();
    out.push(ImageEvent::Finish(Box::new(ImageFinishEvent {
        usage: response.usage,
        native: response.native,
        warnings: response.warnings,
    })));
    out
}

/// Image modality operations bound to a [`Client`].
#[derive(Clone, Copy)]
pub struct ImageClient<'a> {
    client: &'a Client,
}

define_media_await_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`ImageClient::generate`].
    pub struct ImageGenerateCall<'a>(ImageClient, ImageRequest) -> ImageResponse {
        run = run_generate;
    }
}

define_media_await_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`ImageClient::stream`].
    pub struct ImageStreamCall<'a>(ImageClient, ImageRequest) -> ImageEventStream {
        run = run_stream;
    }
}

define_media_run_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`ImageClient::start`].
    pub struct ImageStartCall<'a>(ImageClient, ImageRequest) -> GenerationJob {
        run = run_start;
    }
}

define_media_job_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`ImageClient::status`].
    pub struct ImageStatusCall<'a>(ImageClient) -> GenerationStatus {
        run = run_status;
    }
}

define_media_job_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`ImageClient::result`].
    pub struct ImageResultCall<'a>(ImageClient) -> ImageResponse {
        run = run_result;
    }
}

define_media_job_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`ImageClient::cancel`].
    pub struct ImageCancelCall<'a>(ImageClient) -> () {
        run = run_cancel;
    }
}

impl<'a> ImageClient<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Generate or edit images, awaiting queued jobs automatically when the route is queued.
    pub fn generate(&self, request: ImageRequest) -> ImageGenerateCall<'a> {
        ImageGenerateCall {
            client: *self,
            request,
            options: AwaitOptions::default(),
        }
    }

    async fn run_generate(
        &self,
        request: ImageRequest,
        await_options: AwaitOptions,
    ) -> Result<ImageResponse> {
        let run_options = await_options.run.clone();
        self.client.ensure_not_disposed()?;
        let protocol = image_protocol(&request.model)?;
        validate_image_request(&request)?;
        match protocol.kind() {
            MediaProtocolKind::Inline => {
                crate::retry::retry_future(
                    self.client.retry_for(&run_options),
                    crate::retry::RetryKind::Unexecuted,
                    self.client.clock().as_ref(),
                    || async {
                        let (resolved, body, response) = self
                            .submit_request(
                                request.clone(),
                                &protocol,
                                MediaMode::Generate,
                                &run_options,
                            )
                            .await?;
                        protocol
                            .decode_inline(
                                response,
                                DecodeContext {
                                    request: resolved,
                                    body,
                                    mode: MediaMode::Generate,
                                    clock: self.client.clock().clone(),
                                },
                            )
                            .await
                    },
                )
                .await
            }
            MediaProtocolKind::Stream => {
                crate::retry::retry_future(
                    self.client.retry_for(&run_options),
                    crate::retry::RetryKind::Unexecuted,
                    self.client.clock().as_ref(),
                    || async {
                        let (resolved, body, response) = self
                            .submit_request(
                                request.clone(),
                                &protocol,
                                MediaMode::Generate,
                                &run_options,
                            )
                            .await?;
                        protocol
                            .decode_stream(
                                response,
                                DecodeContext {
                                    request: resolved,
                                    body,
                                    mode: MediaMode::Generate,
                                    clock: self.client.clock().clone(),
                                },
                            )
                            .collect_response()
                            .await
                    },
                )
                .await
            }
            MediaProtocolKind::Queued => {
                let poll = await_options.resolved_poll();
                let started = self.start_inner(request, &protocol, &run_options).await?;
                wait(started, poll, self.client.clock()).await
            }
        }
    }

    /// Stream partial images, progress updates, final images, and terminal metadata.
    pub fn stream(&self, request: ImageRequest) -> ImageStreamCall<'a> {
        ImageStreamCall {
            client: *self,
            request,
            options: AwaitOptions::default(),
        }
    }

    async fn run_stream(
        &self,
        request: ImageRequest,
        await_options: AwaitOptions,
    ) -> Result<ImageEventStream> {
        let run_options = await_options.run.clone();
        self.client.ensure_not_disposed()?;
        let protocol = image_protocol(&request.model)?;
        validate_image_request(&request)?;
        match protocol.kind() {
            MediaProtocolKind::Stream => {
                let client = self.client.clone();
                let retry = self.client.retry_for(&run_options).clone();
                let stream = crate::retry::retry_stream(
                    &retry,
                    crate::retry::RetryKind::Unexecuted,
                    self.client.clock().clone(),
                    move || {
                        let client = client.clone();
                        let request = request.clone();
                        let protocol = protocol.clone();
                        let run_options = run_options.clone();
                        async move {
                            let (resolved, body, response) = ImageClient::new(&client)
                                .submit_request(request, &protocol, MediaMode::Stream, &run_options)
                                .await?;
                            Ok(protocol.decode_stream(
                                response,
                                DecodeContext {
                                    request: resolved,
                                    body,
                                    mode: MediaMode::Stream,
                                    clock: client.clock().clone(),
                                },
                            ))
                        }
                    },
                )
                .await?;
                Ok(ImageEventStream::new(stream))
            }
            MediaProtocolKind::Inline => {
                let response = self.run_generate(request, await_options).await?;
                let events = expand_image_response(response).into_iter().map(Ok);
                Ok(ImageEventStream::new(futures_util::stream::iter(events)))
            }
            MediaProtocolKind::Queued => {
                let poll = await_options.resolved_poll();
                let started = self.start_inner(request, &protocol, &run_options).await?;
                let stream = result_events(
                    started,
                    ImageEvent::GenerationProgress,
                    expand_image_response,
                    poll,
                    self.client.clock().clone(),
                );
                Ok(ImageEventStream::new(stream))
            }
        }
    }

    /// Submit a queued image generation and return at once without polling.
    ///
    /// Inline and streaming image routes fail with `Unsupported("image.start")` before sending anything.
    pub fn start(&self, request: ImageRequest) -> ImageStartCall<'a> {
        ImageStartCall {
            client: *self,
            request,
            options: RunOptions::default(),
        }
    }

    async fn run_start(
        &self,
        request: ImageRequest,
        run_options: RunOptions,
    ) -> Result<GenerationJob> {
        self.client.ensure_not_disposed()?;
        let protocol = image_protocol(&request.model)?;
        validate_image_request(&request)?;
        if protocol.kind() != MediaProtocolKind::Queued {
            return Err(not_queued_error("image", &request.model, "start"));
        }
        let started = self.start_inner(request, &protocol, &run_options).await?;
        Ok(GenerationJob { id: started.id })
    }

    /// Read one status snapshot for a queued image job ID.
    pub fn status(&self, model: &Model, id: impl Into<String>) -> ImageStatusCall<'a> {
        ImageStatusCall {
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
        queued_status(self.client, image_protocol(model), model, id, job_options).await
    }

    /// Read the finished result for a queued image job ID.
    pub fn result(&self, model: &Model, id: impl Into<String>) -> ImageResultCall<'a> {
        ImageResultCall {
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
    ) -> Result<ImageResponse> {
        queued_result(self.client, image_protocol(model), model, id, job_options).await
    }

    /// Ask the provider to cancel a queued image job.
    pub fn cancel(&self, model: &Model, id: impl Into<String>) -> ImageCancelCall<'a> {
        ImageCancelCall {
            client: *self,
            model: model.clone(),
            id: id.into(),
            options: JobOptions::default(),
        }
    }

    async fn run_cancel(&self, model: &Model, id: &str, job_options: JobOptions) -> Result<()> {
        queued_cancel(self.client, image_protocol(model), model, id, job_options).await
    }

    async fn submit_request(
        &self,
        request: ImageRequest,
        protocol: &Arc<dyn ImageRouteProtocol>,
        mode: MediaMode,
        run_options: &RunOptions,
    ) -> Result<(
        ImageRequest,
        crate::media::protocol::MediaBody,
        crate::transport::ExecutedResponse,
    )> {
        let request = prepare_image_request(request, protocol.id())?;
        let exchange = resolve_exchange(
            &request.model,
            protocol.base_url_for(&request.model),
            Some(&request.http),
            request.api_key.clone(),
            run_options,
        )?;
        let body = protocol.encode_request(&request, mode)?;
        let path = request
            .model
            .api()
            .overrides
            .path
            .clone()
            .unwrap_or_else(|| protocol.path(&request, mode));
        let response =
            submit_media_body(self.client, &request.model, &exchange, &path, &body).await?;
        Ok((request, body, response))
    }

    async fn start_inner(
        &self,
        request: ImageRequest,
        protocol: &Arc<dyn ImageRouteProtocol>,
        run_options: &RunOptions,
    ) -> Result<StartedGeneration<ImageResponse>> {
        let request = prepare_image_request(request, protocol.id())?;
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

fn prepare_image_request(mut request: ImageRequest, protocol_id: &str) -> Result<ImageRequest> {
    if let Some(opts) = &request.native {
        opts.validate_for(protocol_id)?;
        deep_merge_json(&mut request.native_raw, opts.to_wire_map());
    }
    request.native_raw = merge_native_defaults(&request.model, &request.native_raw);
    request.http = request.model.http().merge(&request.http);
    sanitize::text(&mut request.prompt);
    sanitize::wire(&mut request.resolution, Resolution::as_str);
    sanitize::object(&mut request.native_raw);
    sanitize::http(&mut request.http);
    Ok(request)
}

fn image_protocol(model: &Model) -> Result<Arc<dyn ImageRouteProtocol>> {
    if model.kind() != ApiKind::Image {
        return Err(AiError::invalid_request(format!(
            "Expected an image model, got {:?} model `{}`",
            model.kind(),
            model.id()
        )));
    }
    match &model.api().implementation {
        ApiImpl::Image(protocol) => Ok(protocol.clone()),
        _ => Err(AiError::invalid_request(format!(
            "API `{}` is not an image API",
            model.api().name()
        ))),
    }
}

fn validate_image_request(request: &ImageRequest) -> Result<()> {
    if let Some(aspect) = &request.aspect
        && !is_valid_aspect_ratio(aspect.as_str())
    {
        return Err(AiError::invalid_request(format!(
            "Invalid image aspect ratio `{aspect}`; expected `WIDTH:HEIGHT`"
        )));
    }
    Ok(())
}
