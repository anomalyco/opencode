//! Z.ai Images protocol (`/images/generations`).
//!
//! Mirrors `packages/ai/src/protocols/zai-images.ts`.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::Result;
use crate::media::image::{ImageRequest, ImageResponse};
use crate::media::protocol::{
    DecodeContext, ImageRouteProtocol, MediaBody, MediaIdentity, MediaMode, MediaProtocolKind,
    expiring_url,
};
use crate::protocols::image_sizing::{self, Limits, Shape};
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/images/generations";
const OUTPUT_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

const ROUTE: MediaIdentity = MediaIdentity::new("zai-images", "Z.ai Images", "zai");

/// Typed native options for Z.ai Images.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ZaiImageOptions {
    /// Size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// Quality.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    /// User ID.
    #[serde(rename = "userID", skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
}

impl ZaiImageOptions {
    /// Create a new `ZaiImageOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set size.
    pub fn size(mut self, size: impl Into<String>) -> Self {
        self.size = Some(size.into());
        self
    }

    /// Set quality.
    pub fn quality(mut self, quality: impl Into<String>) -> Self {
        self.quality = Some(quality.into());
        self
    }

    /// Set user id.
    pub fn user_id(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }
}

impl From<ZaiImageOptions> for NativeMap {
    fn from(options: ZaiImageOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct ZaiImagesProtocol;

pub fn api() -> Api {
    Api::image("zai-images", Arc::new(ZaiImagesProtocol))
}

fn model_limits(model: &str) -> Limits {
    if model.starts_with("glm-image") {
        Limits {
            multiple: 32,
            min_edge: Some(1024),
            max_edge: Some(2048),
            min_pixels: None,
            max_pixels: Some(1 << 22),
            max_ratio: None,
        }
    } else {
        Limits {
            multiple: 16,
            min_edge: Some(512),
            max_edge: Some(2048),
            min_pixels: None,
            max_pixels: Some(1 << 21),
            max_ratio: None,
        }
    }
}

impl ImageRouteProtocol for ZaiImagesProtocol {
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
        if !request.images.is_empty() {
            return Err(ROUTE.unsupported(
                "media.images",
                format!("{}/{} does not support images", ROUTE.provider, ROUTE.id),
            ));
        }
        if let Some(n) = request.n
            && n.get() != 1
        {
            return Err(ROUTE.unsupported(
                "media.n",
                format!(
                    "{} returns one image per request; call it once per image instead of n={n}",
                    ROUTE.name
                ),
            ));
        }

        let shape = Shape {
            aspect: request.aspect.as_ref().map(|a| a.as_str()),
            resolution: request.resolution.as_ref().map(|r| r.as_str()),
        };
        let size = image_sizing::exact(ROUTE, shape, model_limits(request.model.id()))?;

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("prompt".into(), Value::String(request.prompt.clone()));
        if let Some(s) = size {
            body.insert(
                "size".into(),
                Value::String(format!("{}x{}", s.width, s.height)),
            );
        }

        let mut native_out = Map::new();
        if let Some(uid) = request.native_raw.get("userID")
            && !uid.is_null()
        {
            native_out.insert("user_id".into(), uid.clone());
        }
        for (k, v) in &request.native_raw {
            if k == "userID" {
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
            let (output, decoded): (_, ZaiImageDoc) = ROUTE.decode_json(response).await?;
            if decoded.data.is_empty() {
                return Err(output.invalid(format!("{} returned no images", ROUTE.name)));
            }
            let images = decoded
                .data
                .into_iter()
                .map(|item| expiring_url(&context.clock, item.url, OUTPUT_RETENTION, None))
                .collect();

            let mut zai = Map::new();
            if let Some(created) = decoded.created {
                zai.insert("created".into(), json!(created));
            }
            if let Some(id) = decoded.id {
                zai.insert("id".into(), Value::String(id));
            }
            if let Some(req_id) = decoded.request_id {
                zai.insert("requestID".into(), Value::String(req_id));
            }
            if let Some(cf) = decoded.content_filter {
                zai.insert(
                    "contentFilter".into(),
                    serde_json::to_value(cf).unwrap_or(Value::Null),
                );
            }
            let mut native = NativeMetadata::new();
            native.insert("zai".into(), zai);

            Ok(ImageResponse {
                images,
                usage: None,
                native: Some(native),
                warnings: None,
            })
        })
    }
}

#[derive(Debug, Deserialize)]
struct ZaiImageDoc {
    created: Option<i64>,
    id: Option<String>,
    request_id: Option<String>,
    data: Vec<ZaiImageItem>,
    content_filter: Option<Vec<ZaiContentFilter>>,
}

#[derive(Debug, Deserialize)]
struct ZaiImageItem {
    url: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct ZaiContentFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    level: Option<f64>,
}
