//! OpenAI Images protocol (`/images/generations` & `/images/edits`, JSON, multipart, and SSE streaming previews).
//!
//! Mirrors `packages/ai/src/protocols/openai-images.ts`.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_core::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::classify::{ProviderFailureInput, classify_provider_failure};
use crate::error::HttpContext;
use crate::error::{AiError, Result};
use crate::media::image::{ImageEvent, ImageEventStream, ImageFinishEvent, ImageRequest};
use crate::media::multipart::MultipartForm;
use crate::media::protocol::{
    DecodeContext, ImageRouteProtocol, MediaBody, MediaIdentity, MediaMode, MediaProtocolKind,
    MediaReference, decoded_asset, image_output, image_token_flow, inline_bytes, media_reference,
};
use crate::protocols::image_sizing::{self, Limits, Shape, Size};
use crate::schema::events::Usage;
use crate::schema::media::{MediaAsset, MediaInfo, MediaSource};
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::sse::{SseOptions, SseStream};
use crate::transport::{BoxFuture, ExecutedResponse, TimedBodyStream};

pub const PATH: &str = "/images/generations";
pub const EDIT_PATH: &str = "/images/edits";

const ROUTE: MediaIdentity = MediaIdentity::new("openai-images", "OpenAI Images", "openai");

/// How input images are sent on an OpenAI Images host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenAiImageInput {
    /// `/images/edits` with multipart uploads for inline bytes and JSON for URLs/refs.
    Edits,
    /// `/images/edits` always sent as JSON with data URLs (e.g. ChatGPT backend).
    JsonEdits,
    /// `/images/generations` with `input_references` (e.g. OpenRouter).
    References,
}

/// Multipart field name for uploaded edit images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenAiImageField {
    /// OpenAI standard `image[]`.
    ImageArray,
    /// Single `image` field (e.g. DeepInfra).
    Image,
}

impl OpenAiImageField {
    fn as_str(self) -> &'static str {
        match self {
            Self::ImageArray => "image[]",
            Self::Image => "image",
        }
    }
}

/// Custom sizing strategy converting `(aspect, resolution)` into wire JSON fields.
pub type OpenAiImageSizing = Arc<dyn Fn(&ImageRequest) -> Option<Map<String, Value>> + Send + Sync>;

/// Typed options for OpenAI Images. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OpenAiImageOptions {
    /// Size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// Output format.
    #[serde(rename = "outputFormat", skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    /// Mask.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mask: Option<MediaAsset>,
    /// Quality.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    /// Background.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    /// Moderation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moderation: Option<String>,
    /// Output compression.
    #[serde(rename = "outputCompression", skip_serializing_if = "Option::is_none")]
    pub output_compression: Option<u32>,
    /// Partial images.
    #[serde(rename = "partialImages", skip_serializing_if = "Option::is_none")]
    pub partial_images: Option<u32>,
    /// Wire `response_format` (e.g. `b64_json` or `url`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
}

impl OpenAiImageOptions {
    /// Create a new `OpenAiImageOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set size.
    pub fn size(mut self, size: impl Into<String>) -> Self {
        self.size = Some(size.into());
        self
    }

    /// Set output format.
    pub fn output_format(mut self, format: impl Into<String>) -> Self {
        self.output_format = Some(format.into());
        self
    }

    /// Set mask.
    pub fn mask(mut self, mask: MediaAsset) -> Self {
        self.mask = Some(mask);
        self
    }

    /// Set quality.
    pub fn quality(mut self, quality: impl Into<String>) -> Self {
        self.quality = Some(quality.into());
        self
    }

    /// Set background.
    pub fn background(mut self, background: impl Into<String>) -> Self {
        self.background = Some(background.into());
        self
    }

    /// Set moderation.
    pub fn moderation(mut self, moderation: impl Into<String>) -> Self {
        self.moderation = Some(moderation.into());
        self
    }

    /// Set output compression.
    pub fn output_compression(mut self, compression: u32) -> Self {
        self.output_compression = Some(compression);
        self
    }

    /// Set partial images.
    pub fn partial_images(mut self, count: u32) -> Self {
        self.partial_images = Some(count);
        self
    }

    /// Set response format.
    pub fn response_format(mut self, response_format: impl Into<String>) -> Self {
        self.response_format = Some(response_format.into());
        self
    }
}

impl From<OpenAiImageOptions> for NativeMap {
    fn from(options: OpenAiImageOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// Default OpenAI pixel sizing for `aspect` and `resolution`.
pub fn pixel_size(request: &ImageRequest) -> Option<Map<String, Value>> {
    let shape = Shape {
        aspect: request.aspect.as_ref().map(|a| a.as_str()),
        resolution: request.resolution.as_ref().map(|r| r.as_str()),
    };
    if !image_sizing::is_requested(shape) {
        return None;
    }
    let model = request.model.id();
    let id = model.rsplit('/').next().unwrap_or(model);
    let size = if id.starts_with("dall-e-2") {
        image_sizing::nearest(
            shape,
            &[
                Size {
                    width: 256,
                    height: 256,
                },
                Size {
                    width: 512,
                    height: 512,
                },
                Size {
                    width: 1024,
                    height: 1024,
                },
            ],
        )
    } else if id.starts_with("dall-e-3") {
        image_sizing::nearest(
            shape,
            &[
                Size {
                    width: 1024,
                    height: 1024,
                },
                Size {
                    width: 1792,
                    height: 1024,
                },
                Size {
                    width: 1024,
                    height: 1792,
                },
            ],
        )
    } else if id.starts_with("gpt-image-1") || id.starts_with("chatgpt-image") {
        image_sizing::nearest(
            shape,
            &[
                Size {
                    width: 1024,
                    height: 1024,
                },
                Size {
                    width: 1536,
                    height: 1024,
                },
                Size {
                    width: 1024,
                    height: 1536,
                },
            ],
        )
    } else if id.starts_with("gpt-image-") {
        image_sizing::fit(
            shape,
            Limits {
                multiple: 16,
                min_edge: None,
                max_edge: Some(3840),
                min_pixels: Some(655_360),
                max_pixels: Some(8_294_400),
                max_ratio: Some(3.0),
            },
        )
    } else {
        image_sizing::fit(shape, Limits::multiple(16))
    };
    let mut map = Map::new();
    map.insert(
        "size".into(),
        Value::String(format!("{}x{}", size.width, size.height)),
    );
    Some(map)
}

/// OpenAI Images protocol configuration supporting host variants (OpenRouter, Vercel, DeepInfra, ChatGPT).
pub struct OpenAiImagesProtocol {
    sizing: OpenAiImageSizing,
    image_input: OpenAiImageInput,
    image_field: OpenAiImageField,
}

impl Default for OpenAiImagesProtocol {
    fn default() -> Self {
        Self {
            sizing: Arc::new(pixel_size),
            image_input: OpenAiImageInput::Edits,
            image_field: OpenAiImageField::ImageArray,
        }
    }
}

impl OpenAiImagesProtocol {
    pub fn variant(
        sizing: Option<OpenAiImageSizing>,
        image_input: OpenAiImageInput,
        image_field: OpenAiImageField,
    ) -> Self {
        Self {
            sizing: sizing.unwrap_or_else(|| Arc::new(pixel_size)),
            image_input,
            image_field,
        }
    }
}

/// Default OpenAI Images API (`openai-images`).
pub fn api() -> Api {
    Api::image("openai-images", Arc::new(OpenAiImagesProtocol::default()))
}

/// OpenRouter image sizing: sends `aspect_ratio` and a supported `resolution` tier instead of a
/// pixel `size` (matching `openRouterSizing` in `packages/ai/src/protocols/openai-images.ts`).
#[cfg(any(feature = "openrouter", feature = "opencode"))]
pub(crate) fn openrouter_sizing(
    request: &crate::media::image::ImageRequest,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    const OPENROUTER_IMAGE_RESOLUTIONS: &[&str] = &["512", "768", "1K", "1.5K", "2K", "4K"];
    let mut map = serde_json::Map::new();
    if let Some(aspect) = &request.aspect {
        map.insert(
            "aspect_ratio".into(),
            serde_json::Value::String(aspect.as_str().to_owned()),
        );
    }
    if let Some(res) = &request.resolution {
        let upper = res.as_str().to_ascii_uppercase();
        let mapped = match upper.as_str() {
            "0.5K" => "512",
            "0.75K" => "768",
            other => other,
        };
        if OPENROUTER_IMAGE_RESOLUTIONS.contains(&mapped) {
            map.insert(
                "resolution".into(),
                serde_json::Value::String(mapped.to_owned()),
            );
        }
    }
    (!map.is_empty()).then_some(map)
}

/// OpenAI Images API variant for hosts with custom sizing, edit transport, or upload field names.
pub fn variant(
    sizing: Option<OpenAiImageSizing>,
    image_input: OpenAiImageInput,
    image_field: OpenAiImageField,
) -> Api {
    Api::image(
        "openai-images",
        Arc::new(OpenAiImagesProtocol::variant(
            sizing,
            image_input,
            image_field,
        )),
    )
}

fn is_inline(asset: &MediaAsset) -> bool {
    matches!(
        asset.source,
        MediaSource::Bytes { .. } | MediaSource::Base64 { .. }
    )
}

fn is_edit(request: &ImageRequest) -> bool {
    !request.images.is_empty()
}

fn extract_mask(native: &NativeMap) -> Result<Option<MediaAsset>> {
    let Some(val) = native.get("mask") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let asset: MediaAsset = serde_json::from_value(val.clone()).map_err(|err| {
        AiError::invalid_request(format!("Invalid OpenAI image mask asset: {err}"))
    })?;
    Ok(Some(asset))
}

fn normalize_native(native: &NativeMap) -> Map<String, Value> {
    let mut out = Map::new();
    // Apply camelCase aliases first so explicit snake_case keys in `native` win over aliases.
    if let Some(v) = native.get("outputCompression")
        && !v.is_null()
    {
        out.insert("output_compression".into(), v.clone());
    }
    if let Some(v) = native.get("outputFormat")
        && !v.is_null()
    {
        out.insert("output_format".into(), v.clone());
    }
    for (k, v) in native {
        if matches!(
            k.as_str(),
            "outputCompression" | "outputFormat" | "partialImages" | "mask"
        ) {
            continue;
        }
        if k == "response_format" && v.is_null() {
            // Explicit `response_format: null` drops a provider's default.
            out.remove("response_format");
            continue;
        }
        if !v.is_null() {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn reference_json(asset: &MediaAsset, provider: &str) -> Result<Value> {
    match media_reference(asset, Some(provider), ROUTE.name)? {
        MediaReference::Ref(id) => Ok(json!({ "file_id": id })),
        MediaReference::DataUrl(url) | MediaReference::Url(url) => Ok(json!({ "image_url": url })),
    }
}

impl ImageRouteProtocol for OpenAiImagesProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Stream
    }

    fn path(&self, request: &ImageRequest, _mode: MediaMode) -> String {
        if self.image_input != OpenAiImageInput::References && is_edit(request) {
            EDIT_PATH.to_owned()
        } else {
            PATH.to_owned()
        }
    }

    fn encode_request(&self, request: &ImageRequest, mode: MediaMode) -> Result<MediaBody> {
        let mask = extract_mask(&request.native_raw)?;
        if self.image_input == OpenAiImageInput::References && mask.is_some() {
            return Err(AiError::new(
                crate::error::AiErrorReason::Unsupported {
                    operation: "media.mask".into(),
                    provider: Some(request.model.provider().to_owned()),
                    route: Some(ROUTE.id.to_owned()),
                },
                format!("{} image edits take no mask", request.model.provider()),
            ));
        }
        if mask.is_some() && request.images.is_empty() {
            return Err(AiError::invalid_request(
                "An OpenAI image mask requires at least one input image",
            ));
        }
        if self.image_field == OpenAiImageField::Image && request.images.len() > 1 {
            return Err(AiError::new(
                crate::error::AiErrorReason::Unsupported {
                    operation: "media.images".into(),
                    provider: Some(request.model.provider().to_owned()),
                    route: Some(ROUTE.id.to_owned()),
                },
                format!(
                    "{} image edits take one input image",
                    request.model.provider()
                ),
            ));
        }
        let shape = Shape {
            aspect: request.aspect.as_ref().map(|a| a.as_str()),
            resolution: request.resolution.as_ref().map(|r| r.as_str()),
        };
        if request.native_raw.get("size").is_some_and(|v| !v.is_null())
            && image_sizing::is_requested(shape)
        {
            return Err(AiError::invalid_request(
                "OpenAI native.size replaces aspect and resolution; set one or the other",
            ));
        }

        let mut fields = Map::new();
        if let Some(n) = request.n {
            fields.insert("n".into(), json!(n.get()));
        }
        if let Some(sizing_fields) = (self.sizing)(request) {
            deep_merge_json(&mut fields, sizing_fields);
        }
        if mode == MediaMode::Stream {
            if let Some(n) = request.n
                && n.get() > 1
            {
                return Err(ROUTE.unsupported(
                    "media.n",
                    format!(
                        "{} streams one image; use Image.generate for n={n}",
                        ROUTE.name
                    ),
                ));
            }
            let partial_images = request
                .native_raw
                .get("partialImages")
                .and_then(Value::as_u64)
                .unwrap_or(2);
            fields.insert("stream".into(), Value::Bool(true));
            fields.insert("partial_images".into(), json!(partial_images));
        }

        let native_fields = normalize_native(&request.native_raw);
        deep_merge_json(&mut fields, native_fields);
        if let Some(overlay) = request.http.body_object()? {
            deep_merge_json(&mut fields, overlay.clone());
            if overlay.get("response_format").is_some_and(Value::is_null) {
                fields.remove("response_format");
            }
        }

        if self.image_input == OpenAiImageInput::References {
            let mut body = Map::new();
            body.insert(
                "model".into(),
                Value::String(request.model.id().as_str().to_owned()),
            );
            body.insert("prompt".into(), Value::String(request.prompt.clone()));
            if !request.images.is_empty() {
                let mut refs = Vec::with_capacity(request.images.len());
                for image in &request.images {
                    let item = media_reference(image, None, ROUTE.name)?;
                    refs.push(json!({
                        "type": "image_url",
                        "image_url": { "url": item.value() }
                    }));
                }
                body.insert("input_references".into(), Value::Array(refs));
            }
            deep_merge_json(&mut body, fields);
            return Ok(MediaBody::json(body));
        }

        let effective_input = if self.image_input == OpenAiImageInput::Edits
            && request.model.provider() == "openai"
            && request
                .model
                .base_url()
                .is_some_and(|u| u.starts_with("https://chatgpt.com/"))
        {
            OpenAiImageInput::JsonEdits
        } else {
            self.image_input
        };

        if effective_input == OpenAiImageInput::Edits
            && !request.images.is_empty()
            && request.images.iter().all(is_inline)
            && mask.as_ref().is_none_or(is_inline)
        {
            let mut form = MultipartForm::new();
            let mut base = Map::new();
            base.insert(
                "model".into(),
                Value::String(request.model.id().as_str().to_owned()),
            );
            base.insert("prompt".into(), Value::String(request.prompt.clone()));
            let reserved = ["model", "prompt", "image", "image[]", "images", "mask"];
            form.append_fields(base, Some(&fields), &reserved, None);
            for (index, image) in request.images.iter().enumerate() {
                let data = inline_bytes(ROUTE.id, image)?;
                form.add_file(
                    self.image_field.as_str(),
                    format!("image-{index}"),
                    image.media_type.clone(),
                    data,
                );
            }
            if let Some(mask_asset) = mask {
                let data = inline_bytes(ROUTE.id, &mask_asset)?;
                form.add_file("mask", "mask", mask_asset.media_type.clone(), data);
            }
            return Ok(MediaBody::multipart(form));
        }

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("prompt".into(), Value::String(request.prompt.clone()));
        if !request.images.is_empty() {
            let mut refs = Vec::with_capacity(request.images.len());
            for image in &request.images {
                refs.push(reference_json(image, request.model.provider())?);
            }
            body.insert("images".into(), Value::Array(refs));
        }
        if let Some(mask_asset) = mask {
            body.insert(
                "mask".into(),
                reference_json(&mask_asset, request.model.provider())?,
            );
        }
        deep_merge_json(&mut body, fields);
        Ok(MediaBody::json(body))
    }

    fn decode_stream(
        &self,
        response: ExecutedResponse,
        context: DecodeContext<ImageRequest>,
    ) -> ImageEventStream {
        let http = response.http_context();
        let provider = context.request.model.provider().as_str().to_owned();
        let state = match context.mode {
            MediaMode::Stream => OpenAiImageStreamState::Sse {
                sse: SseStream::new(response.body, SseOptions::default()),
                phase: ImageStreamPhase::AwaitingImages,
            },
            MediaMode::Generate => OpenAiImageStreamState::Json {
                text_fut: Box::pin(async move { response.text().await }),
                phase: ImageStreamPhase::AwaitingImages,
            },
        };

        ImageEventStream::new(OpenAiImageStream {
            state,
            buffer: VecDeque::new(),
            http,
            provider,
        })
    }
}

enum OpenAiImageStreamState {
    Sse {
        sse: SseStream<TimedBodyStream>,
        phase: ImageStreamPhase,
    },
    Json {
        text_fut: BoxFuture<'static, Result<String>>,
        phase: ImageStreamPhase,
    },
    Draining,
    Done,
}

/// Pull-based OpenAI image stream converting SSE previews or a single JSON document into
/// [`ImageEvent`]s with back-pressure and no background task or channel.
struct OpenAiImageStream {
    state: OpenAiImageStreamState,
    buffer: VecDeque<ImageEvent>,
    http: HttpContext,
    provider: String,
}

impl Unpin for OpenAiImageStream {}

impl Stream for OpenAiImageStream {
    type Item = Result<ImageEvent>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(ev) = this.buffer.pop_front() {
                return Poll::Ready(Some(Ok(ev)));
            }
            match &mut this.state {
                OpenAiImageStreamState::Done => return Poll::Ready(None),
                OpenAiImageStreamState::Draining => {
                    this.state = OpenAiImageStreamState::Done;
                    return Poll::Ready(None);
                }
                OpenAiImageStreamState::Sse { sse, phase } => match Pin::new(sse).poll_next(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Some(Ok(event))) => match handle_sse_frame(phase, &event.data) {
                        Ok(events) => this.buffer.extend(events),
                        Err(err) => {
                            this.state = OpenAiImageStreamState::Done;
                            return Poll::Ready(Some(
                                Err(err.with_http_context(this.http.clone())),
                            ));
                        }
                    },
                    Poll::Ready(Some(Err(err))) => {
                        this.state = OpenAiImageStreamState::Done;
                        return Poll::Ready(Some(Err(err.with_http_context(this.http.clone()))));
                    }
                    Poll::Ready(None) => {
                        let finished = std::mem::replace(phase, ImageStreamPhase::AwaitingImages);
                        match finished {
                            ImageStreamPhase::AwaitingImages => {
                                this.state = OpenAiImageStreamState::Done;
                                return Poll::Ready(Some(Err(ROUTE
                                    .incomplete()
                                    .with_http_context(this.http.clone()))));
                            }
                            ImageStreamPhase::Completed(meta) => {
                                this.buffer
                                    .push_back(build_finish_event(*meta, &this.provider));
                                this.state = OpenAiImageStreamState::Draining;
                            }
                        }
                    }
                },
                OpenAiImageStreamState::Json { text_fut, phase } => {
                    match text_fut.as_mut().poll(cx) {
                        Poll::Pending => return Poll::Pending,
                        Poll::Ready(Err(err)) => {
                            this.state = OpenAiImageStreamState::Done;
                            return Poll::Ready(Some(
                                Err(err.with_http_context(this.http.clone())),
                            ));
                        }
                        Poll::Ready(Ok(text)) => match handle_json_document(phase, &text) {
                            Ok(events) => {
                                this.buffer.extend(events);
                                let finished =
                                    std::mem::replace(phase, ImageStreamPhase::AwaitingImages);
                                match finished {
                                    ImageStreamPhase::AwaitingImages => {
                                        this.state = OpenAiImageStreamState::Done;
                                        return Poll::Ready(Some(Err(ROUTE
                                            .incomplete()
                                            .with_http_context(this.http.clone()))));
                                    }
                                    ImageStreamPhase::Completed(meta) => {
                                        this.buffer
                                            .push_back(build_finish_event(*meta, &this.provider));
                                        this.state = OpenAiImageStreamState::Draining;
                                    }
                                }
                            }
                            Err(err) => {
                                this.state = OpenAiImageStreamState::Done;
                                return Poll::Ready(Some(Err(
                                    err.with_http_context(this.http.clone())
                                )));
                            }
                        },
                    }
                }
            }
        }
    }
}

enum ImageStreamPhase {
    AwaitingImages,
    Completed(Box<CompletedImageMeta>),
}

impl ImageStreamPhase {
    fn completed_count(&self) -> usize {
        match self {
            Self::AwaitingImages => 0,
            Self::Completed(meta) => meta.count,
        }
    }
}

struct CompletedImageMeta {
    count: usize,
    format: Option<String>,
    size: Option<String>,
    quality: Option<String>,
    background: Option<String>,
    usage: Option<NativeUsage>,
    usage_raw: Option<Map<String, Value>>,
    svg_usage: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Deserialize)]
struct NativeUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    total_tokens: Option<u64>,
    input_tokens_details: Option<Value>,
    output_tokens_details: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct OpenAiImageItem {
    b64_json: Option<String>,
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenAiImageDocument {
    data: Vec<OpenAiImageItem>,
    output_format: Option<String>,
    size: Option<String>,
    quality: Option<String>,
    background: Option<String>,
    usage: Option<Value>,
    svg_usage: Option<Map<String, Value>>,
}

fn format_media_type(format: &str) -> Cow<'static, str> {
    match format {
        "svg" => Cow::Borrowed("image/svg+xml"),
        other => Cow::Owned(format!("image/{other}")),
    }
}

fn parse_size_info(format: Option<&str>, size: Option<&str>) -> Option<MediaInfo> {
    let mut info = MediaInfo {
        format: format.map(str::to_owned),
        ..MediaInfo::default()
    };
    if let Some(s) = size
        && let Some((w, h)) = s.split_once('x')
        && let (Ok(width), Ok(height)) = (w.parse::<u32>(), h.parse::<u32>())
    {
        info.width = Some(width);
        info.height = Some(height);
    }
    if info.format.is_none() && info.width.is_none() && info.height.is_none() {
        return None;
    }
    Some(info)
}

fn parse_usage_pair(raw: Option<Value>) -> (Option<NativeUsage>, Option<Map<String, Value>>) {
    let Some(val) = raw else {
        return (None, None);
    };
    let raw_map = val.as_object().cloned();
    let parsed = serde_json::from_value::<NativeUsage>(val).ok();
    (parsed, raw_map)
}

fn handle_json_document(phase: &mut ImageStreamPhase, body: &str) -> Result<Vec<ImageEvent>> {
    let decoded: OpenAiImageDocument = serde_json::from_str(body).map_err(|err| {
        ROUTE
            .frame_error(
                format!("{} returned an invalid response", ROUTE.name),
                Some(body.to_owned()),
            )
            .with_source(err)
    })?;
    if decoded.data.is_empty() {
        return Err(ROUTE.frame_error(
            format!("{} returned no images", ROUTE.name),
            Some(body.to_owned()),
        ));
    }
    let format = decoded.output_format.clone();
    let media_type = format.as_deref().map(format_media_type);
    let info = parse_size_info(format.as_deref(), decoded.size.as_deref());
    let mut events = Vec::with_capacity(decoded.data.len());
    for (index, item) in decoded.data.iter().enumerate() {
        let asset = image_output(
            |msg| ROUTE.frame_error(msg, Some(body.to_owned())),
            &format!("{} result {index}", ROUTE.name),
            item.b64_json.as_deref(),
            item.url.as_deref(),
            media_type.as_deref(),
            info.clone(),
            None,
        )?;
        events.push(ImageEvent::Image {
            index,
            image: asset,
        });
    }
    let (usage, usage_raw) = parse_usage_pair(decoded.usage);
    *phase = ImageStreamPhase::Completed(Box::new(CompletedImageMeta {
        count: events.len(),
        format,
        size: decoded.size,
        quality: decoded.quality,
        background: decoded.background,
        usage,
        usage_raw,
        svg_usage: decoded.svg_usage,
    }));
    Ok(events)
}

#[derive(Debug, Deserialize)]
struct OpenAiImageSseTag<'a> {
    #[serde(rename = "type", borrow)]
    event_type: Cow<'a, str>,
}

#[derive(Debug, Deserialize)]
struct OpenAiImagePartialFrame<'a> {
    #[serde(borrow)]
    b64_json: Cow<'a, str>,
    partial_image_index: usize,
    #[serde(borrow)]
    output_format: Cow<'a, str>,
    #[serde(borrow)]
    size: Option<Cow<'a, str>>,
}

#[derive(Debug, Deserialize)]
struct OpenAiImageCompletedFrame<'a> {
    #[serde(borrow)]
    b64_json: Cow<'a, str>,
    #[serde(borrow)]
    output_format: Cow<'a, str>,
    #[serde(borrow)]
    size: Option<Cow<'a, str>>,
    #[serde(borrow)]
    quality: Option<Cow<'a, str>>,
    #[serde(borrow)]
    background: Option<Cow<'a, str>>,
    usage: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct OpenAiImageErrorFrame<'a> {
    #[serde(borrow)]
    error: Option<OpenAiImageSseError<'a>>,
}

#[derive(Debug, Deserialize)]
struct OpenAiImageSseError<'a> {
    #[serde(borrow)]
    message: Option<Cow<'a, str>>,
}

fn handle_sse_frame(phase: &mut ImageStreamPhase, frame: &str) -> Result<Vec<ImageEvent>> {
    let invalid = |err: serde_json::Error| {
        ROUTE
            .frame_error(
                format!("{} sent an invalid stream event", ROUTE.name),
                Some(frame.to_owned()),
            )
            .with_source(err)
    };
    let tag: OpenAiImageSseTag<'_> = serde_json::from_str(frame).map_err(invalid)?;

    match tag.event_type.as_ref() {
        "image_generation.partial_image" | "image_edit.partial_image" => {
            let parsed: OpenAiImagePartialFrame<'_> =
                serde_json::from_str(frame).map_err(invalid)?;
            let format = parsed.output_format.as_ref();
            let media_type = format_media_type(format);
            let info = parse_size_info(Some(format), parsed.size.as_deref());
            let image = decoded_asset(
                |msg| ROUTE.frame_error(msg, Some(frame.to_owned())),
                &format!("{} partial image", ROUTE.name),
                parsed.b64_json.as_ref(),
                Some(&media_type),
                info,
                None,
            )?;
            Ok(vec![ImageEvent::ImagePartial {
                index: parsed.partial_image_index,
                image,
            }])
        }
        "image_generation.completed" | "image_edit.completed" => {
            let parsed: OpenAiImageCompletedFrame<'_> =
                serde_json::from_str(frame).map_err(invalid)?;
            let format = parsed.output_format.as_ref();
            let size = parsed.size.map(Cow::into_owned);
            let quality = parsed.quality.map(Cow::into_owned);
            let background = parsed.background.map(Cow::into_owned);
            let media_type = format_media_type(format);
            let info = parse_size_info(Some(format), size.as_deref());
            let idx = phase.completed_count();
            let image = decoded_asset(
                |msg| ROUTE.frame_error(msg, Some(frame.to_owned())),
                &format!("{} result {idx}", ROUTE.name),
                parsed.b64_json.as_ref(),
                Some(&media_type),
                info,
                None,
            )?;
            let (usage, usage_raw) = parse_usage_pair(parsed.usage);
            *phase = ImageStreamPhase::Completed(Box::new(CompletedImageMeta {
                count: idx + 1,
                format: Some(format.to_owned()),
                size,
                quality,
                background,
                usage,
                usage_raw,
                svg_usage: None,
            }));
            Ok(vec![ImageEvent::Image { index: idx, image }])
        }
        "error" => {
            let parsed: OpenAiImageErrorFrame<'_> = serde_json::from_str(frame).map_err(invalid)?;
            let msg = parsed
                .error
                .and_then(|e| e.message)
                .unwrap_or(Cow::Borrowed("unknown error"));
            let data = serde_json::from_str::<Value>(frame).ok();
            Err(classify_provider_failure(ProviderFailureInput {
                message: format!("{} stream failed: {msg}", ROUTE.name),
                status: None,
                raw_body: Some(frame.to_owned()),
                data,
                http: None,
                retry_after_ms: None,
                rate_limit: None,
            }))
        }
        // Unknown OpenAI image stream event types are ignored for forward compatibility.
        _ => Ok(Vec::new()),
    }
}

fn build_finish_event(state: CompletedImageMeta, provider: &str) -> ImageEvent {
    // `svg_usage` tracks a separate SVG-authoring model, so preserve it in `usage.native` without mixing token totals.
    let counts = state.usage.filter(|u| {
        u.input_tokens.is_some() || u.output_tokens.is_some() || u.total_tokens.is_some()
    });
    let usage = if counts.is_none() && state.svg_usage.is_none() {
        None
    } else {
        let in_img = counts
            .as_ref()
            .and_then(|u| u.input_tokens_details.as_ref())
            .and_then(|d| d.get("image_tokens"))
            .and_then(Value::as_u64);
        let out_img = counts
            .as_ref()
            .and_then(|u| u.output_tokens_details.as_ref())
            .and_then(|d| d.get("image_tokens"))
            .and_then(Value::as_u64);
        let mut raw = if counts.is_some() {
            state.usage_raw.unwrap_or_default()
        } else {
            Map::new()
        };
        if let Some(svg_usage) = state.svg_usage {
            raw.insert("svg_usage".into(), Value::Object(svg_usage));
        }
        let native = (!raw.is_empty()).then(|| {
            let mut m = NativeMetadata::new();
            m.insert(provider.to_owned(), raw);
            m
        });
        Some(Usage {
            input_tokens: counts.as_ref().and_then(|u| u.input_tokens),
            output_tokens: counts.as_ref().and_then(|u| u.output_tokens),
            total_tokens: counts.as_ref().and_then(|u| u.total_tokens),
            image: image_token_flow(in_img, out_img),
            native,
            ..Usage::default()
        })
    };

    let mut provider_meta = Map::new();
    if let Some(v) = state.format {
        provider_meta.insert("outputFormat".into(), Value::String(v));
    }
    if let Some(v) = state.size {
        provider_meta.insert("size".into(), Value::String(v));
    }
    if let Some(v) = state.quality {
        provider_meta.insert("quality".into(), Value::String(v));
    }
    if let Some(v) = state.background {
        provider_meta.insert("background".into(), Value::String(v));
    }
    let mut native = NativeMetadata::new();
    native.insert(provider.to_owned(), provider_meta);

    ImageEvent::Finish(Box::new(ImageFinishEvent {
        usage,
        native: Some(native),
        warnings: None,
    }))
}
