//! Meta Images protocol (`/images/generations` & `/images/edits`).
//!
//! Mirrors `packages/ai/src/protocols/meta-images.ts`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::media::image::{ImageRequest, ImageResponse};
use crate::media::protocol::{
    DecodeContext, ImageRouteProtocol, MediaBody, MediaIdentity, MediaMode, MediaProtocolKind,
    image_output, media_reference,
};
use crate::protocols::image_sizing::{self, Limits, Shape};
use crate::schema::events::Usage;
use crate::schema::media::MediaInfo;
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

const ROUTE: MediaIdentity = MediaIdentity::new("meta-images", "Meta Images", "meta");

/// Typed native options for Meta Images.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MetaImageOptions {
    /// Size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// Output format.
    #[serde(rename = "outputFormat", skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    /// Response format.
    #[serde(rename = "responseFormat", skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    /// Reasoning strength.
    #[serde(rename = "reasoningStrength", skip_serializing_if = "Option::is_none")]
    pub reasoning_strength: Option<String>,
    /// Tool enablement.
    #[serde(rename = "toolEnablement", skip_serializing_if = "Option::is_none")]
    pub tool_enablement: Option<Value>,
}

impl MetaImageOptions {
    /// Create a new `MetaImageOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set size.
    pub fn size(mut self, size: impl Into<String>) -> Self {
        self.size = Some(size.into());
        self
    }

    /// Set output format.
    pub fn output_format(mut self, output_format: impl Into<String>) -> Self {
        self.output_format = Some(output_format.into());
        self
    }

    /// Set response format.
    pub fn response_format(mut self, response_format: impl Into<String>) -> Self {
        self.response_format = Some(response_format.into());
        self
    }

    /// Set reasoning strength.
    pub fn reasoning_strength(mut self, reasoning_strength: impl Into<String>) -> Self {
        self.reasoning_strength = Some(reasoning_strength.into());
        self
    }

    /// Set tool enablement.
    pub fn tool_enablement(mut self, tool_enablement: Value) -> Self {
        self.tool_enablement = Some(tool_enablement);
        self
    }
}

impl From<MetaImageOptions> for NativeMap {
    fn from(options: MetaImageOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct MetaImagesProtocol;

pub fn api() -> Api {
    Api::image("meta-images", Arc::new(MetaImagesProtocol))
}

impl ImageRouteProtocol for MetaImagesProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Inline
    }

    fn path(&self, request: &ImageRequest, _mode: MediaMode) -> String {
        if request.images.is_empty() {
            "/images/generations".to_owned()
        } else {
            "/images/edits".to_owned()
        }
    }

    fn encode_request(&self, request: &ImageRequest, _mode: MediaMode) -> Result<MediaBody> {
        let mut refs = Vec::with_capacity(request.images.len());
        for image in &request.images {
            // Meta has no file handles: refs are rejected even when naming `meta`.
            let item = media_reference(image, None, ROUTE.name)?;
            refs.push(json!({ "image_url": item.value() }));
        }

        if request.native_raw.get("size").is_some_and(|v| !v.is_null()) && request.aspect.is_some()
        {
            return Err(AiError::invalid_request(
                "Meta native.size replaces aspect; set one or the other",
            ));
        }

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("prompt".into(), Value::String(request.prompt.clone()));
        if !refs.is_empty() {
            body.insert("images".into(), Value::Array(refs));
        }
        if let Some(n) = request.n {
            body.insert("n".into(), json!(n.get()));
        }
        if let Some(aspect) = &request.aspect {
            let hint = image_sizing::fit(
                Shape {
                    aspect: Some(aspect.as_str()),
                    resolution: None,
                },
                Limits::multiple(16),
            );
            body.insert(
                "size".into(),
                Value::String(format!("{}x{}", hint.width, hint.height)),
            );
        }

        let aliases = [
            ("outputFormat", "output_format"),
            ("responseFormat", "response_format"),
            ("reasoningStrength", "reasoning_strength"),
            ("toolEnablement", "tool_enablement"),
        ];
        for (camel, snake) in aliases {
            if let Some(v) = request.native_raw.get(camel)
                && !v.is_null()
            {
                body.insert(snake.into(), v.clone());
            }
        }
        let mut rest = Map::new();
        for (k, v) in &request.native_raw {
            if aliases.iter().any(|(c, _)| *c == k.as_str()) {
                continue;
            }
            if !v.is_null() {
                rest.insert(k.clone(), v.clone());
            }
        }
        deep_merge_json(&mut body, rest);
        request.http.merge_body_into(&mut body)?;
        Ok(MediaBody::json(body))
    }

    fn decode_inline(
        &self,
        response: ExecutedResponse,
        context: DecodeContext<ImageRequest>,
    ) -> BoxFuture<'static, Result<ImageResponse>> {
        Box::pin(async move {
            let (output, decoded): (_, MetaImageDoc) = ROUTE.decode_json(response).await?;
            let requested = context
                .body
                .json_object()
                .and_then(|obj| obj.get("output_format"))
                .and_then(Value::as_str);
            let format = decoded
                .output_format
                .as_deref()
                .or(requested)
                .unwrap_or("webp")
                .to_owned();
            let media_type = format!("image/{format}");
            let info = MediaInfo {
                format: Some(format.clone()),
                ..MediaInfo::default()
            };

            let mut images = Vec::with_capacity(decoded.data.len());
            for (index, item) in decoded.data.iter().enumerate() {
                let asset = image_output(
                    |msg| output.invalid(msg),
                    &format!("{} result {index}", ROUTE.name),
                    item.b64_json.as_deref(),
                    item.url.as_deref(),
                    Some(&media_type),
                    Some(info.clone()),
                    None,
                )?;
                images.push(asset);
            }
            if images.is_empty() {
                return Err(output.invalid(format!("{} returned no images", ROUTE.name)));
            }

            let usage = decoded.usage.as_ref().map(|u| {
                let mut raw_map = Map::new();
                if let Some(v) = u.input_tokens {
                    raw_map.insert("input_tokens".into(), json!(v));
                }
                if let Some(v) = u.output_tokens {
                    raw_map.insert("output_tokens".into(), json!(v));
                }
                if let Some(v) = u.total_tokens {
                    raw_map.insert("total_tokens".into(), json!(v));
                }
                let mut u_native = NativeMetadata::new();
                u_native.insert("meta".into(), raw_map);
                Usage {
                    input_tokens: u.input_tokens,
                    output_tokens: u.output_tokens,
                    total_tokens: u.total_tokens,
                    native: Some(u_native),
                    ..Usage::default()
                }
            });

            let mut meta = Map::new();
            meta.insert("outputFormat".into(), Value::String(format));
            let mut native = NativeMetadata::new();
            native.insert("meta".into(), meta);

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
struct MetaImageDoc {
    data: Vec<MetaImageItem>,
    output_format: Option<String>,
    usage: Option<MetaUsage>,
}

#[derive(Debug, Deserialize)]
struct MetaImageItem {
    b64_json: Option<String>,
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MetaUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    total_tokens: Option<u64>,
}
