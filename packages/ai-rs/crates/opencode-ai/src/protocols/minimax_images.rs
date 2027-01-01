//! MiniMax Images protocol (`/image_generation`).
//!
//! Mirrors `packages/ai/src/protocols/minimax-images.ts`.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::media::image::{ImageRequest, ImageResponse};
use crate::media::protocol::{
    DecodeContext, FailureKind, ImageRouteProtocol, MediaBody, MediaIdentity, MediaMode,
    MediaProtocolKind, decoded_asset, expiring_url, map_failure, media_reference,
};
use crate::protocols::image_sizing::{self, Limits, Shape, Size};
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/image_generation";
const OUTPUT_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

const ROUTE: MediaIdentity = MediaIdentity::new("minimax-images", "MiniMax Images", "minimax");

const FAILURES: &[(&str, FailureKind)] = &[
    ("1002", FailureKind::RateLimit),
    ("1004", FailureKind::Authentication),
    ("2013", FailureKind::InvalidRequest),
    ("2049", FailureKind::Authentication),
];
const INSUFFICIENT_BALANCE: i64 = 1008;
const CONTENT_POLICY: i64 = 1026;

const PRESETS: &[(&str, Size)] = &[
    (
        "1:1",
        Size {
            width: 1024,
            height: 1024,
        },
    ),
    (
        "16:9",
        Size {
            width: 1280,
            height: 720,
        },
    ),
    (
        "4:3",
        Size {
            width: 1152,
            height: 864,
        },
    ),
    (
        "3:2",
        Size {
            width: 1248,
            height: 832,
        },
    ),
    (
        "2:3",
        Size {
            width: 832,
            height: 1248,
        },
    ),
    (
        "3:4",
        Size {
            width: 864,
            height: 1152,
        },
    ),
    (
        "9:16",
        Size {
            width: 720,
            height: 1280,
        },
    ),
    (
        "21:9",
        Size {
            width: 1344,
            height: 576,
        },
    ),
];

const LIMITS: Limits = Limits {
    multiple: 8,
    min_edge: Some(512),
    max_edge: Some(2048),
    min_pixels: None,
    max_pixels: None,
    max_ratio: None,
};

/// Typed native options for MiniMax Images.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MiniMaxImageOptions {
    /// Response format.
    #[serde(rename = "responseFormat", skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    /// Best-effort deterministic sampling seed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Prompt optimizer.
    #[serde(rename = "promptOptimizer", skip_serializing_if = "Option::is_none")]
    pub prompt_optimizer: Option<bool>,
    /// Aspect ratio.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<String>,
    /// Width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

impl MiniMaxImageOptions {
    /// Create a new `MiniMaxImageOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set response format.
    pub fn response_format(mut self, response_format: impl Into<String>) -> Self {
        self.response_format = Some(response_format.into());
        self
    }

    /// Set seed.
    pub fn seed(mut self, seed: i64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Set prompt optimizer.
    pub fn prompt_optimizer(mut self, prompt_optimizer: bool) -> Self {
        self.prompt_optimizer = Some(prompt_optimizer);
        self
    }

    /// Set aspect ratio.
    pub fn aspect_ratio(mut self, aspect_ratio: impl Into<String>) -> Self {
        self.aspect_ratio = Some(aspect_ratio.into());
        self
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
}

impl From<MiniMaxImageOptions> for NativeMap {
    fn from(options: MiniMaxImageOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct MiniMaxImagesProtocol;

pub fn api() -> Api {
    Api::image("minimax-images", Arc::new(MiniMaxImagesProtocol))
}

fn model_presets(model: &str) -> Vec<(&'static str, Size)> {
    if model == "image-01" {
        PRESETS.to_vec()
    } else {
        PRESETS
            .iter()
            .copied()
            .filter(|(name, _)| *name != "21:9")
            .collect()
    }
}

fn match_preset(request: &ImageRequest) -> Option<&'static str> {
    let aspect = request.aspect.as_ref().map(|a| a.as_str()).unwrap_or("1:1");
    let available = model_presets(request.model.id());
    let (name, _) = available.iter().find(|(k, _)| *k == aspect)?;
    if let Some(res) = request.resolution.as_ref().map(|r| r.as_str())
        && image_sizing::tier(res) != Some(1.0)
    {
        return None;
    }
    Some(*name)
}

fn resolve_sizing(request: &ImageRequest) -> Result<Map<String, Value>> {
    let shape = Shape {
        aspect: request.aspect.as_ref().map(|a| a.as_str()),
        resolution: request.resolution.as_ref().map(|r| r.as_str()),
    };
    if !image_sizing::is_requested(shape) {
        return Ok(Map::new());
    }
    if let Some(preset_name) = match_preset(request) {
        let mut m = Map::new();
        m.insert("aspect_ratio".into(), Value::String(preset_name.to_owned()));
        return Ok(m);
    }
    if request.model.id() == "image-01" {
        let mut m = Map::new();
        if let Some(size) = image_sizing::exact(ROUTE, shape, LIMITS)? {
            m.insert("width".into(), json!(size.width));
            m.insert("height".into(), json!(size.height));
        }
        return Ok(m);
    }
    let available = model_presets(request.model.id());
    let sizes: Vec<Size> = available.iter().map(|(_, s)| *s).collect();
    let closest = image_sizing::nearest(shape, &sizes);
    let name = available
        .iter()
        .find(|(_, s)| *s == closest)
        .map(|(n, _)| *n)
        .unwrap_or("1:1");
    let mut req_parts = Vec::new();
    if let Some(a) = &request.aspect {
        req_parts.push(a.as_str());
    }
    if let Some(r) = &request.resolution {
        req_parts.push(r.as_str());
    }
    let op = if request.resolution.is_none() {
        "media.aspect"
    } else {
        "media.resolution"
    };
    Err(ROUTE.unsupported(
        op,
        format!(
            "{} can't render {}; the closest size it takes is {}x{} ({name}). Change aspect or resolution, or set aspect_ratio in native",
            request.model.id(),
            req_parts.join(" at "),
            closest.width,
            closest.height
        ),
    ))
}

fn has_native_size(native: &NativeMap) -> bool {
    native.get("aspect_ratio").is_some_and(|v| !v.is_null())
        || native.get("width").is_some_and(|v| !v.is_null())
        || native.get("height").is_some_and(|v| !v.is_null())
}

impl ImageRouteProtocol for MiniMaxImagesProtocol {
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
        if request.images.len() > 1 {
            return Err(ROUTE.unsupported(
                "media.images",
                format!("{} takes one subject reference image", ROUTE.name),
            ));
        }
        let shape = Shape {
            aspect: request.aspect.as_ref().map(|a| a.as_str()),
            resolution: request.resolution.as_ref().map(|r| r.as_str()),
        };
        if has_native_size(&request.native_raw) && image_sizing::is_requested(shape) {
            return Err(AiError::invalid_request(
                "MiniMax native aspect_ratio, width and height replace aspect and resolution; set one or the other",
            ));
        }

        let mut references = Vec::with_capacity(request.images.len());
        for img in &request.images {
            let item = media_reference(img, None, &format!("{} input", ROUTE.name))?;
            references.push(json!({ "type": "character", "image_file": item.value() }));
        }

        let sizing = resolve_sizing(request)?;

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("prompt".into(), Value::String(request.prompt.clone()));
        if !references.is_empty() {
            body.insert("subject_reference".into(), Value::Array(references));
        }
        if let Some(n) = request.n {
            body.insert("n".into(), json!(n.get()));
        }
        deep_merge_json(&mut body, sizing);

        let mut native_out = Map::new();
        let rf = request
            .native_raw
            .get("responseFormat")
            .and_then(Value::as_str)
            .unwrap_or("base64");
        native_out.insert("response_format".into(), Value::String(rf.to_owned()));
        if let Some(po) = request.native_raw.get("promptOptimizer")
            && !po.is_null()
        {
            native_out.insert("prompt_optimizer".into(), po.clone());
        }
        for (k, v) in &request.native_raw {
            if matches!(k.as_str(), "responseFormat" | "promptOptimizer") {
                continue;
            }
            if !v.is_null() {
                native_out.insert(k.clone(), v.clone());
            }
        }
        deep_merge_json(&mut body, native_out);

        request.http.merge_body_into(&mut body)?;
        Ok(MediaBody::json(body))
    }

    fn decode_inline(
        &self,
        response: ExecutedResponse,
        context: DecodeContext<ImageRequest>,
    ) -> BoxFuture<'static, Result<ImageResponse>> {
        Box::pin(async move {
            let (output, decoded): (_, MiniMaxImageDoc) = ROUTE.decode_json(response).await?;
            if let Some(base_resp) = &decoded.base_resp
                && base_resp.status_code != 0
            {
                let msg = format!(
                    "{} failed ({}): {}",
                    ROUTE.name,
                    base_resp.status_code,
                    base_resp.status_msg.as_deref().unwrap_or("unknown error")
                );
                if base_resp.status_code == CONTENT_POLICY {
                    return Err(output.content_policy(msg));
                }
                if base_resp.status_code == INSUFFICIENT_BALANCE {
                    return Err(output.quota_exceeded(msg));
                }
                let code_str = base_resp.status_code.to_string();
                return Err(output.failed(msg, map_failure(FAILURES, Some(&code_str))));
            }

            let mut images = Vec::new();
            if let Some(data) = &decoded.data {
                if let Some(b64_list) = &data.image_base64 {
                    for (index, b64) in b64_list.iter().enumerate() {
                        images.push(decoded_asset(
                            |msg| output.invalid(msg),
                            &format!("{} result {index}", ROUTE.name),
                            b64,
                            None,
                            None,
                            None,
                        )?);
                    }
                }
                if let Some(urls) = &data.image_urls {
                    for url in urls {
                        images.push(expiring_url(&context.clock, url, OUTPUT_RETENTION, None));
                    }
                }
            }

            let failed_count = decoded
                .metadata
                .as_ref()
                .and_then(|m| m.failed_count.as_ref())
                .and_then(parse_count_value)
                .unwrap_or(0);
            if images.is_empty() && failed_count > 0 {
                return Err(output.content_policy(format!(
                    "{} blocked {failed_count} image(s) for content safety",
                    ROUTE.name
                )));
            }
            if images.is_empty() {
                return Err(output.invalid(format!("{} returned no images", ROUTE.name)));
            }

            let mut mm = Map::new();
            if let Some(id) = decoded.id {
                mm.insert("id".into(), Value::String(id));
            }
            if let Some(meta) = decoded.metadata {
                if let Some(sc) = meta.success_count {
                    mm.insert("successCount".into(), sc);
                }
                if let Some(fc) = meta.failed_count {
                    mm.insert("failedCount".into(), fc);
                }
            }
            let mut native = NativeMetadata::new();
            native.insert("minimax".into(), mm);

            Ok(ImageResponse {
                images,
                usage: None,
                native: Some(native),
                warnings: None,
            })
        })
    }
}

fn parse_count_value(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
}

#[derive(Debug, Deserialize)]
struct MiniMaxImageDoc {
    id: Option<String>,
    data: Option<MiniMaxImageData>,
    metadata: Option<MiniMaxImageMetadata>,
    base_resp: Option<MiniMaxBaseResp>,
}

#[derive(Debug, Deserialize)]
struct MiniMaxImageData {
    image_urls: Option<Vec<String>>,
    image_base64: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct MiniMaxImageMetadata {
    success_count: Option<Value>,
    failed_count: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct MiniMaxBaseResp {
    status_code: i64,
    status_msg: Option<String>,
}
