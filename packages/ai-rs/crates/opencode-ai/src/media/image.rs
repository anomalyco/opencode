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
    AwaitOptions, GenerationJob, GenerationRoute, GenerationStatus, JobOptions, ProgressEvent,
    StartedGeneration, result_events, wait,
};
use crate::media::protocol::{
    DecodeContext, ImageRouteProtocol, MediaMode, MediaProtocolKind, ResolvedExchange,
    call_followup, call_get_with_retry, is_valid_aspect_ratio, make_poll_context,
    merge_native_defaults, not_queued_error, resolve_exchange, submit_media_body,
};
use crate::provider::Model;
use crate::schema::events::Usage;
use crate::schema::media::MediaAsset;
use crate::schema::native_options::ImageNativeOptions;
use crate::schema::options::{HttpOptions, NativeMap, NativeMetadata, deep_merge_json};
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
        self.client.ensure_not_disposed()?;
        let run_options = job_options.run.clone();
        let route = self.attach(model, id, "status", job_options, run_options)?;
        route.status().await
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
        self.client.ensure_not_disposed()?;
        let run_options = job_options.run.clone();
        let route = self.attach(model, id, "result", job_options, run_options)?;
        route.result().await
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
        self.client.ensure_not_disposed()?;
        let run_options = job_options.run.clone();
        let route = self.attach(model, id, "cancel", job_options, run_options)?;
        match route.cancel() {
            Some(fut) => fut.await,
            None => Err(AiError::new(
                AiErrorReason::Unsupported {
                    operation: "image.cancel".into(),
                    provider: Some(model.provider().to_owned()),
                    route: Some(model.api().name().to_owned()),
                },
                format!(
                    "{}/{} has no way to cancel an image generation",
                    model.provider(),
                    model.api().name()
                ),
            )),
        }
    }

    async fn submit_request(
        &self,
        mut request: ImageRequest,
        protocol: &Arc<dyn ImageRouteProtocol>,
        mode: MediaMode,
        run_options: &RunOptions,
    ) -> Result<(
        ImageRequest,
        crate::media::protocol::MediaBody,
        crate::transport::ExecutedResponse,
    )> {
        if let Some(opts) = &request.native {
            opts.validate_for(protocol.id())?;
            deep_merge_json(&mut request.native_raw, opts.to_wire_map());
        }
        request.native_raw = merge_native_defaults(&request.model, &request.native_raw);
        let merged_http = request.model.http().merge(&request.http);
        request.http = merged_http;
        let exchange = resolve_exchange(
            &request.model,
            protocol.base_url_for(&request.model),
            Some(&request.http),
            request.api_key.clone(),
            run_options,
        )?;
        let body = protocol.encode_request(&request, mode)?;
        let path = protocol.path(&request, mode);
        let response =
            submit_media_body(self.client, &request.model, &exchange, &path, &body).await?;
        Ok((request, body, response))
    }

    async fn start_inner(
        &self,
        mut request: ImageRequest,
        protocol: &Arc<dyn ImageRouteProtocol>,
        run_options: &RunOptions,
    ) -> Result<StartedGeneration<ImageResponse>> {
        if let Some(opts) = &request.native {
            opts.validate_for(protocol.id())?;
            deep_merge_json(&mut request.native_raw, opts.to_wire_map());
        }
        request.native_raw = merge_native_defaults(&request.model, &request.native_raw);
        request.http = request.model.http().merge(&request.http);
        let exchange = Arc::new(resolve_exchange(
            &request.model,
            protocol.base_url_for(&request.model),
            Some(&request.http),
            request.api_key.clone(),
            run_options,
        )?);
        let body = protocol.encode_request(&request, MediaMode::Generate)?;
        let path = protocol.path(&request, MediaMode::Generate);
        let model = request.model.clone();
        let started = crate::retry::retry_future(
            self.client.retry_for(run_options),
            crate::retry::RetryKind::Unexecuted,
            self.client.clock().as_ref(),
            || async {
                let response =
                    submit_media_body(self.client, &request.model, &exchange, &path, &body).await?;
                protocol
                    .decode_start(
                        response,
                        DecodeContext {
                            request: request.clone(),
                            body: body.clone(),
                            mode: MediaMode::Generate,
                            clock: self.client.clock().clone(),
                        },
                    )
                    .await
            },
        )
        .await?;
        let route = build_image_generation_route(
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
    ) -> Result<GenerationRoute<ImageResponse>> {
        let protocol = image_protocol(model)?;
        if protocol.kind() != MediaProtocolKind::Queued {
            return Err(not_queued_error("image", model, operation));
        }
        let exchange = Arc::new(resolve_exchange(
            model,
            protocol.base_url_for(model),
            None,
            job_options.api_key,
            &run_options,
        )?);
        Ok(build_image_generation_route(
            self.client.clone(),
            model.clone(),
            protocol,
            id.to_owned(),
            exchange,
        ))
    }
}

fn build_image_generation_route(
    client: Client,
    model: Model,
    protocol: Arc<dyn ImageRouteProtocol>,
    token: String,
    exchange: Arc<ResolvedExchange>,
) -> GenerationRoute<ImageResponse> {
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
