//! xAI Images protocol (`/images/generations` & `/images/edits`).
//!
//! Mirrors `packages/ai/src/protocols/xai-images.ts`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::Result;
use crate::media::image::{ImageRequest, ImageResponse};
use crate::media::protocol::{
    DecodeContext, ImageRouteProtocol, MediaBody, MediaIdentity, MediaMode, MediaProtocolKind,
    MediaReference, image_output, media_reference, xai_usage,
};
use crate::protocols::image_sizing;
use crate::schema::media::MediaAsset;
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/images/generations";
pub const EDIT_PATH: &str = "/images/edits";

const ROUTE: MediaIdentity = MediaIdentity::new("xai-images", "xAI Images", "xai");

/// Typed native options for xAI Images.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct XaiImageOptions {
    /// Response format.
    #[serde(rename = "responseFormat", skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
}

impl XaiImageOptions {
    /// Create a new `XaiImageOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set response format.
    pub fn response_format(mut self, response_format: impl Into<String>) -> Self {
        self.response_format = Some(response_format.into());
        self
    }
}

impl From<XaiImageOptions> for NativeMap {
    fn from(options: XaiImageOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// xAI renders `1k` or `2k`; other tiers map to the nearest one.
pub fn resolution(res: Option<&str>) -> Option<&'static str> {
    let raw = res?;
    let tier = image_sizing::tier(raw).unwrap_or(1.0);
    Some(if tier < 1.5 { "1k" } else { "2k" })
}

pub struct XaiImagesProtocol;

pub fn api() -> Api {
    Api::image("xai-images", Arc::new(XaiImagesProtocol))
}

fn reference_json(asset: &MediaAsset) -> Result<Value> {
    match media_reference(asset, Some(ROUTE.provider), ROUTE.name)? {
        MediaReference::Ref(id) => Ok(json!({ "file_id": id })),
        MediaReference::DataUrl(url) | MediaReference::Url(url) => {
            Ok(json!({ "url": url, "type": "image_url" }))
        }
    }
}

fn format_index_list(items: &[usize]) -> String {
    if items.len() == 1 {
        return items[0].to_string();
    }
    let head: Vec<String> = items[..items.len() - 1]
        .iter()
        .map(ToString::to_string)
        .collect();
    format!("{} and {}", head.join(", "), items[items.len() - 1])
}

impl ImageRouteProtocol for XaiImagesProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Inline
    }

    fn path(&self, request: &ImageRequest, _mode: MediaMode) -> String {
        if request.images.is_empty() {
            PATH.to_owned()
        } else {
            EDIT_PATH.to_owned()
        }
    }

    fn encode_request(&self, request: &ImageRequest, _mode: MediaMode) -> Result<MediaBody> {
        let mut refs = Vec::with_capacity(request.images.len());
        for img in &request.images {
            refs.push(reference_json(img)?);
        }

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("prompt".into(), Value::String(request.prompt.clone()));
        if refs.len() == 1 {
            body.insert("image".into(), refs.remove(0));
        } else if refs.len() > 1 {
            body.insert("images".into(), Value::Array(refs));
        }
        if let Some(n) = request.n {
            body.insert("n".into(), json!(n.get()));
        }
        if let Some(aspect) = &request.aspect {
            body.insert(
                "aspect_ratio".into(),
                Value::String(aspect.as_str().to_owned()),
            );
        }
        if let Some(res) = resolution(request.resolution.as_ref().map(|r| r.as_str())) {
            body.insert("resolution".into(), Value::String(res.to_owned()));
        }

        let mut native_out = Map::new();
        let default_rf = request
            .native_raw
            .get("responseFormat")
            .and_then(Value::as_str)
            .unwrap_or("b64_json");
        native_out.insert(
            "response_format".into(),
            Value::String(default_rf.to_owned()),
        );
        for (k, v) in &request.native_raw {
            if k == "responseFormat" {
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
        _context: DecodeContext<ImageRequest>,
    ) -> BoxFuture<'static, Result<ImageResponse>> {
        Box::pin(async move {
            let (output, decoded): (_, XaiImageDoc) = ROUTE.decode_json(response).await?;
            let withheld: Vec<usize> = decoded
                .data
                .iter()
                .enumerate()
                .filter_map(|(i, item)| (item.respect_moderation == Some(false)).then_some(i + 1))
                .collect();
            if !decoded.data.is_empty() && withheld.len() == decoded.data.len() {
                return Err(output.content_policy(format!(
                    "{} withheld every image for content moderation",
                    ROUTE.name
                )));
            }

            let mut images = Vec::new();
            for (index, item) in decoded.data.iter().enumerate() {
                if item.respect_moderation == Some(false) {
                    continue;
                }
                let img_native = item.revised_prompt.as_ref().map(|rp| {
                    let mut xai_map = Map::new();
                    xai_map.insert("revisedPrompt".into(), Value::String(rp.clone()));
                    let mut m = NativeMetadata::new();
                    m.insert("xai".into(), xai_map);
                    m
                });
                let asset = image_output(
                    |msg| output.invalid(msg),
                    &format!("{} result {index}", ROUTE.name),
                    item.b64_json.as_deref(),
                    item.url.as_deref(),
                    item.mime_type.as_deref(),
                    None,
                    img_native,
                )?;
                images.push(asset);
            }

            if images.is_empty() {
                return Err(output.invalid(format!("{} returned no images", ROUTE.name)));
            }

            let usage_map = decoded.usage.as_ref().and_then(Value::as_object);
            let usage = xai_usage(usage_map);
            let native = usage_map.map(|u| {
                let mut xai_meta = Map::new();
                xai_meta.insert("usage".into(), Value::Object(u.clone()));
                let mut m = NativeMetadata::new();
                m.insert("xai".into(), xai_meta);
                m
            });
            let warnings = if withheld.is_empty() {
                None
            } else {
                let noun = if withheld.len() == 1 {
                    "Image"
                } else {
                    "Images"
                };
                let verb = if withheld.len() == 1 { "was" } else { "were" };
                Some(vec![format!(
                    "{noun} {} of {} {verb} withheld by xAI moderation",
                    format_index_list(&withheld),
                    decoded.data.len()
                )])
            };

            Ok(ImageResponse {
                images,
                usage,
                native,
                warnings,
            })
        })
    }
}

#[derive(Debug, Deserialize)]
struct XaiImageDoc {
    data: Vec<XaiImageItem>,
    usage: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct XaiImageItem {
    b64_json: Option<String>,
    url: Option<String>,
    revised_prompt: Option<String>,
    mime_type: Option<String>,
    respect_moderation: Option<bool>,
}
