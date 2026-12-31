//! Alibaba Model Studio multimodal image generation protocol (`/services/aigc/multimodal-generation/generation`).
//!
//! Mirrors `packages/ai/src/protocols/alibaba-images.ts`.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::Result;
use crate::media::image::{ImageRequest, ImageResponse};
use crate::media::protocol::{
    DecodeContext, ImageRouteProtocol, MediaBody, MediaIdentity, MediaMode, MediaProtocolKind,
    expiring_url, media_reference,
};
use crate::protocols::image_sizing::{self, Limits, Shape};
use crate::schema::events::{ImageMeter, Usage, UsageFlow};
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/services/aigc/multimodal-generation/generation";
const OUTPUT_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

const ROUTE: MediaIdentity = MediaIdentity::new("alibaba-images", "Alibaba Images", "alibaba");

/// Typed native `parameters` options for Alibaba Images.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AlibabaImageOptions {
    /// Size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// Best-effort deterministic sampling seed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Negative prompt.
    #[serde(rename = "negativePrompt", skip_serializing_if = "Option::is_none")]
    pub negative_prompt: Option<String>,
    /// Prompt extend.
    #[serde(rename = "promptExtend", skip_serializing_if = "Option::is_none")]
    pub prompt_extend: Option<bool>,
    /// Watermark.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watermark: Option<bool>,
    /// Thinking mode.
    #[serde(rename = "thinkingMode", skip_serializing_if = "Option::is_none")]
    pub thinking_mode: Option<bool>,
    /// Enable sequential.
    #[serde(rename = "enableSequential", skip_serializing_if = "Option::is_none")]
    pub enable_sequential: Option<bool>,
}

impl AlibabaImageOptions {
    /// Create a new `AlibabaImageOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set size.
    pub fn size(mut self, size: impl Into<String>) -> Self {
        self.size = Some(size.into());
        self
    }

    /// Set seed.
    pub fn seed(mut self, seed: i64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Set negative prompt.
    pub fn negative_prompt(mut self, negative_prompt: impl Into<String>) -> Self {
        self.negative_prompt = Some(negative_prompt.into());
        self
    }

    /// Set prompt extend.
    pub fn prompt_extend(mut self, prompt_extend: bool) -> Self {
        self.prompt_extend = Some(prompt_extend);
        self
    }

    /// Set watermark.
    pub fn watermark(mut self, watermark: bool) -> Self {
        self.watermark = Some(watermark);
        self
    }

    /// Set thinking mode.
    pub fn thinking_mode(mut self, thinking_mode: bool) -> Self {
        self.thinking_mode = Some(thinking_mode);
        self
    }

    /// Set enable sequential.
    pub fn enable_sequential(mut self, enable_sequential: bool) -> Self {
        self.enable_sequential = Some(enable_sequential);
        self
    }
}

impl From<AlibabaImageOptions> for NativeMap {
    fn from(options: AlibabaImageOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct AlibabaImagesProtocol;

pub fn api() -> Api {
    Api::image("alibaba-images", Arc::new(AlibabaImagesProtocol))
}

fn normalize_native(native: &NativeMap) -> Map<String, Value> {
    let mut out = Map::new();
    let aliases = [
        ("negativePrompt", "negative_prompt"),
        ("promptExtend", "prompt_extend"),
        ("thinkingMode", "thinking_mode"),
        ("enableSequential", "enable_sequential"),
    ];
    for (camel, snake) in aliases {
        if let Some(v) = native.get(camel)
            && !v.is_null()
        {
            out.insert(snake.into(), v.clone());
        }
    }
    for (k, v) in native {
        if aliases.iter().any(|(c, _)| *c == k.as_str()) {
            continue;
        }
        if !v.is_null() {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

impl ImageRouteProtocol for AlibabaImagesProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Inline
    }

    fn path(&self, _request: &ImageRequest, _mode: MediaMode) -> String {
        PATH.to_owned()
    }

    fn encode_request(&self, request: &ImageRequest, _mode: MediaMode) -> Result<MediaBody> {
        let mut content = Vec::with_capacity(request.images.len() + 1);
        for image in &request.images {
            let item = media_reference(image, None, &format!("{} input", ROUTE.name))?;
            content.push(json!({ "image": item.value() }));
        }
        content.push(json!({ "text": request.prompt }));

        let shape = Shape {
            aspect: request.aspect.as_ref().map(|a| a.as_str()),
            resolution: request.resolution.as_ref().map(|r| r.as_str()),
        };
        let size = image_sizing::exact(
            ROUTE,
            shape,
            Limits {
                multiple: 16,
                min_edge: None,
                max_edge: None,
                min_pixels: Some(512 * 512),
                max_pixels: Some(2048 * 2048),
                max_ratio: None,
            },
        )?;

        let mut parameters = Map::new();
        if let Some(s) = size {
            parameters.insert(
                "size".into(),
                Value::String(format!("{}*{}", s.width, s.height)),
            );
        }
        if let Some(n) = request.n {
            parameters.insert("n".into(), json!(n.get()));
        }
        let native_params = normalize_native(&request.native_raw);
        deep_merge_json(&mut parameters, native_params);

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert(
            "input".into(),
            json!({ "messages": [{ "role": "user", "content": content }] }),
        );
        if !parameters.is_empty() {
            body.insert("parameters".into(), Value::Object(parameters));
        }
        request.http.merge_body_into(&mut body)?;
        Ok(MediaBody::json(body))
    }

    fn decode_inline(
        &self,
        response: ExecutedResponse,
        context: DecodeContext<ImageRequest>,
    ) -> BoxFuture<'static, Result<ImageResponse>> {
        Box::pin(async move {
            let (output, decoded): (_, AlibabaImageDoc) = ROUTE.decode_json(response).await?;
            let urls: Vec<String> = decoded
                .output
                .choices
                .into_iter()
                .flat_map(|c| c.message.content.into_iter())
                .filter_map(|item| item.image)
                .collect();
            if urls.is_empty() {
                return Err(output.invalid(format!("{} returned no images", ROUTE.name)));
            }
            let images = urls
                .into_iter()
                .map(|url| expiring_url(&context.clock, url, OUTPUT_RETENTION, None))
                .collect();

            let usage_map = decoded.usage.as_ref().and_then(Value::as_object);
            let image_count = usage_map
                .and_then(|u| u.get("image_count"))
                .and_then(Value::as_u64)
                .filter(|c| *c > 0);
            let usage = image_count.map(|count| Usage {
                image: Some(UsageFlow {
                    input: None,
                    output: Some(ImageMeter {
                        images: Some(count),
                        ..ImageMeter::default()
                    }),
                }),
                ..Usage::default()
            });

            let mut alibaba_meta = Map::new();
            if let Some(req_id) = decoded.request_id {
                alibaba_meta.insert("requestID".into(), Value::String(req_id));
            }
            if let Some(u) = usage_map {
                alibaba_meta.insert("usage".into(), Value::Object(u.clone()));
            }
            let mut native = NativeMetadata::new();
            native.insert("alibaba".into(), alibaba_meta);

            Ok(ImageResponse {
                images,
                usage,
                native: Some(native),
                warnings: None,
            })
        })
    }
}

#[derive(Debug, Deserialize)]
struct AlibabaImageDoc {
    output: AlibabaOutput,
    usage: Option<Value>,
    request_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AlibabaOutput {
    choices: Vec<AlibabaChoice>,
}

#[derive(Debug, Deserialize)]
struct AlibabaChoice {
    message: AlibabaMessage,
}

#[derive(Debug, Deserialize)]
struct AlibabaMessage {
    content: Vec<AlibabaContentItem>,
}

#[derive(Debug, Deserialize)]
struct AlibabaContentItem {
    image: Option<String>,
}
