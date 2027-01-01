//! Cloudflare Workers AI Run API image generation protocol (`/{model_id}`).
//!
//! Mirrors `packages/ai/src/protocols/cloudflare-workers-ai-images.ts`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::Result;
use crate::media::image::{ImageRequest, ImageResponse};
use crate::media::multipart::MultipartForm;
use crate::media::protocol::{
    DecodeContext, ImageRouteProtocol, MediaBody, MediaIdentity, MediaMode, MediaProtocolKind,
    decoded_asset, inline_bytes, inline_required,
};
use crate::protocols::image_sizing::{self, Limits, Shape};
use crate::schema::media::MediaAsset;
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

const ROUTE: MediaIdentity = MediaIdentity::new(
    "cloudflare-workers-ai-images",
    "Cloudflare Workers AI",
    "cloudflare-workers-ai",
);
const MULTIPART_MODEL_PREFIX: &str = "@cf/black-forest-labs/flux-2-";

/// Typed native options for Cloudflare Workers AI Run API image models.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CloudflareWorkersAiImageOptions {
    /// Width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Best-effort deterministic sampling seed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Number of diffusion steps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    /// Num steps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_steps: Option<u32>,
    /// Guidance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guidance: Option<f64>,
    /// Negative prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub negative_prompt: Option<String>,
}

impl CloudflareWorkersAiImageOptions {
    /// Create a new `CloudflareWorkersAiImageOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set width.
    pub fn width(mut self, width: u32) -> Self {
        self.width = Some(width);
        self
    }

    /// Set height.
    pub fn height(mut self, height: u32) -> Self {
        self.height = Some(height);
        self
    }

    /// Set seed.
    pub fn seed(mut self, seed: i64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Set steps.
    pub fn steps(mut self, steps: u32) -> Self {
        self.steps = Some(steps);
        self
    }

    /// Set num steps.
    pub fn num_steps(mut self, num_steps: u32) -> Self {
        self.num_steps = Some(num_steps);
        self
    }

    /// Set guidance.
    pub fn guidance(mut self, guidance: f64) -> Self {
        self.guidance = Some(guidance);
        self
    }

    /// Set negative prompt.
    pub fn negative_prompt(mut self, negative_prompt: impl Into<String>) -> Self {
        self.negative_prompt = Some(negative_prompt.into());
        self
    }
}

impl From<CloudflareWorkersAiImageOptions> for NativeMap {
    fn from(options: CloudflareWorkersAiImageOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct CloudflareWorkersAiImagesProtocol;

pub fn api() -> Api {
    Api::image(
        "cloudflare-workers-ai-images",
        Arc::new(CloudflareWorkersAiImagesProtocol),
    )
}

impl ImageRouteProtocol for CloudflareWorkersAiImagesProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Inline
    }

    fn path(&self, request: &ImageRequest, _mode: MediaMode) -> String {
        format!("/{}", request.model.id())
    }

    fn encode_request(&self, request: &ImageRequest, _mode: MediaMode) -> Result<MediaBody> {
        if request.n.is_some_and(|n| n.get() > 1) {
            return Err(ROUTE.unsupported(
                "media.n",
                format!(
                    "{} generates one image per request; call it once per image",
                    ROUTE.name
                ),
            ));
        }

        let shape = Shape {
            aspect: request.aspect.as_ref().map(|a| a.as_str()),
            resolution: request.resolution.as_ref().map(|r| r.as_str()),
        };
        let size = image_sizing::exact(
            ROUTE,
            shape,
            Limits {
                multiple: 16,
                min_edge: Some(256),
                max_edge: Some(2048),
                min_pixels: None,
                max_pixels: None,
                max_ratio: None,
            },
        )?;

        let mut fields = Map::new();
        fields.insert("prompt".into(), Value::String(request.prompt.clone()));
        if let Some(s) = size {
            fields.insert("width".into(), json!(s.width));
            fields.insert("height".into(), json!(s.height));
        }

        let mut native_overlay = Map::new();
        for (k, v) in &request.native_raw {
            if !v.is_null() {
                native_overlay.insert(k.clone(), v.clone());
            }
        }
        request.http.merge_body_into(&mut native_overlay)?;

        if !request.model.id().starts_with(MULTIPART_MODEL_PREFIX) {
            if request.images.len() > 1 {
                return Err(ROUTE.unsupported(
                    "media.images",
                    format!("{} takes one input image as image_b64", request.model.id()),
                ));
            }
            if let Some(first) = request.images.first() {
                let inline = first
                    .inline()
                    .ok_or_else(|| inline_required(ROUTE.id, first))?;
                fields.insert("image_b64".into(), Value::String(inline.base64));
            }
            deep_merge_json(&mut fields, native_overlay);
            return Ok(MediaBody::json(fields));
        }

        let mut form = MultipartForm::new();
        let reserved = ["prompt"];
        form.append_fields(fields, Some(&native_overlay), &reserved, None);
        for (index, image) in request.images.iter().enumerate() {
            let data = inline_bytes(ROUTE.id, image)?;
            form.add_file(
                format!("input_image_{index}"),
                format!("image_{index}"),
                image.media_type.clone(),
                data,
            );
        }
        Ok(MediaBody::multipart(form))
    }

    fn decode_inline(
        &self,
        response: ExecutedResponse,
        _context: DecodeContext<ImageRequest>,
    ) -> BoxFuture<'static, Result<ImageResponse>> {
        Box::pin(async move {
            let is_json = response
                .header("content-type")
                .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("application/json"));
            if !is_json {
                let bytes = response.bytes().await?;
                return Ok(ImageResponse {
                    images: vec![MediaAsset::bytes_opt(bytes, None)],
                    usage: None,
                    native: None,
                    warnings: None,
                });
            }

            let (output, decoded): (_, RunEnvelope) = ROUTE.decode_json(response).await?;
            let Some(image_b64) = decoded.result.image else {
                return Err(output.invalid(format!("{} returned no image", ROUTE.name)));
            };
            let asset = decoded_asset(
                |msg| output.invalid(msg),
                &format!("{} result", ROUTE.name),
                &image_b64,
                None,
                None,
                None,
            )?;
            let native = decoded.result.usage.map(|u| {
                let mut cf = Map::new();
                cf.insert("usage".into(), Value::Object(u));
                let mut m = NativeMetadata::new();
                m.insert("cloudflare-workers-ai".into(), cf);
                m
            });
            Ok(ImageResponse {
                images: vec![asset],
                usage: None,
                native,
                warnings: None,
            })
        })
    }
}

#[derive(Debug, Deserialize)]
struct RunEnvelope {
    result: RunResult,
}

#[derive(Debug, Deserialize)]
struct RunResult {
    image: Option<String>,
    usage: Option<Map<String, Value>>,
}
