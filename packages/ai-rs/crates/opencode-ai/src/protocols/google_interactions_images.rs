//! Google Interactions Images protocol (`/interactions`, `/interactions/{id}`, `POST /interactions/{id}/cancel`).
//!
//! Mirrors `packages/ai/src/protocols/google-interactions-images.ts` (PR #69944).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::generation::GenerationStatus;
use crate::media::image::{ImageRequest, ImageResponse};
use crate::media::protocol::{
    DecodeContext, ImageRouteProtocol, MediaBody, MediaIdentity, MediaMode, MediaProtocolKind,
    PollContext, StartedToken,
};
use crate::protocols::interactions_job::{
    self, InteractionDoc, interactions_media_content, is_blocked, job_status, model_outputs,
    reported_errors, to_usage,
};
use crate::schema::media::MediaAsset;
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub use crate::protocols::interactions_job::PATH;

const ROUTE: MediaIdentity = MediaIdentity::new(
    "google-interactions-images",
    "Google Interactions Images",
    "google",
);

/// Per-image annotation on an Interactions `image` input item (e.g. binary mask editing).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleInteractionsImageAnnotation {
    /// Annotation type.
    #[serde(rename = "type")]
    pub annotation_type: String,
    /// Reference type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_type: Option<String>,
}

impl GoogleInteractionsImageAnnotation {
    /// Create a new `GoogleInteractionsImageAnnotation`.
    pub fn new(annotation_type: impl Into<String>) -> Self {
        Self {
            annotation_type: annotation_type.into(),
            reference_type: None,
        }
    }

    /// Set the reference type.
    pub fn reference_type(mut self, reference_type: impl Into<String>) -> Self {
        self.reference_type = Some(reference_type.into());
        self
    }
}

/// `response_format` entry for image output on the Interactions API.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleInteractionsImageResponseFormat {
    /// Format type.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub format_type: Option<String>,
    /// MIME type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Background.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    /// Whether the request payload may have been delivered to the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    /// Aspect ratio.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<String>,
    /// Image size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_size: Option<String>,
    /// Gcs uri.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gcs_uri: Option<String>,
}

impl GoogleInteractionsImageResponseFormat {
    /// Create a new `GoogleInteractionsImageResponseFormat`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set format type.
    pub fn format_type(mut self, format_type: impl Into<String>) -> Self {
        self.format_type = Some(format_type.into());
        self
    }

    /// Set mime type.
    pub fn mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into());
        self
    }

    /// Set background.
    pub fn background(mut self, background: impl Into<String>) -> Self {
        self.background = Some(background.into());
        self
    }

    /// Set delivery.
    pub fn delivery(mut self, delivery: impl Into<String>) -> Self {
        self.delivery = Some(delivery.into());
        self
    }

    /// Set aspect ratio.
    pub fn aspect_ratio(mut self, aspect_ratio: impl Into<String>) -> Self {
        self.aspect_ratio = Some(aspect_ratio.into());
        self
    }

    /// Set image size.
    pub fn image_size(mut self, image_size: impl Into<String>) -> Self {
        self.image_size = Some(image_size.into());
        self
    }

    /// Set gcs uri.
    pub fn gcs_uri(mut self, gcs_uri: impl Into<String>) -> Self {
        self.gcs_uri = Some(gcs_uri.into());
        self
    }
}

/// Typed provider-native options for Google Interactions Images. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleInteractionsImageOptions {
    /// Mask.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mask: Option<MediaAsset>,
    /// Image annotations.
    #[serde(rename = "imageAnnotations", skip_serializing_if = "Option::is_none")]
    pub image_annotations: Option<Vec<Option<Vec<GoogleInteractionsImageAnnotation>>>>,
    /// Previous interaction ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_interaction_id: Option<String>,
    /// Store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Background.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<bool>,
    /// System instruction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_instruction: Option<String>,
    /// Response format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<Value>,
    /// Generation config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_config: Option<Value>,
    /// Service tier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// Webhook config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_config: Option<Value>,
    /// Optional hosted tool entries (e.g. `google_search`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
}

impl GoogleInteractionsImageOptions {
    /// Create a new `GoogleInteractionsImageOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set mask.
    pub fn mask(mut self, mask: MediaAsset) -> Self {
        self.mask = Some(mask);
        self
    }

    /// Set image annotations.
    pub fn image_annotations(
        mut self,
        image_annotations: Vec<Option<Vec<GoogleInteractionsImageAnnotation>>>,
    ) -> Self {
        self.image_annotations = Some(image_annotations);
        self
    }

    /// Set previous interaction id.
    pub fn previous_interaction_id(mut self, previous_interaction_id: impl Into<String>) -> Self {
        self.previous_interaction_id = Some(previous_interaction_id.into());
        self
    }

    /// Set store.
    pub fn store(mut self, store: bool) -> Self {
        self.store = Some(store);
        self
    }

    /// Set background.
    pub fn background(mut self, background: bool) -> Self {
        self.background = Some(background);
        self
    }

    /// Set system instruction.
    pub fn system_instruction(mut self, system_instruction: impl Into<String>) -> Self {
        self.system_instruction = Some(system_instruction.into());
        self
    }

    /// Set response format.
    pub fn response_format(mut self, response_format: Value) -> Self {
        self.response_format = Some(response_format);
        self
    }

    /// Set generation config.
    pub fn generation_config(mut self, generation_config: Value) -> Self {
        self.generation_config = Some(generation_config);
        self
    }

    /// Set service tier.
    pub fn service_tier(mut self, service_tier: impl Into<String>) -> Self {
        self.service_tier = Some(service_tier.into());
        self
    }

    /// Set webhook config.
    pub fn webhook_config(mut self, webhook_config: Value) -> Self {
        self.webhook_config = Some(webhook_config);
        self
    }

    /// Set tools.
    pub fn tools(mut self, tools: Vec<Value>) -> Self {
        self.tools = Some(tools);
        self
    }
}

impl From<GoogleInteractionsImageOptions> for NativeMap {
    fn from(options: GoogleInteractionsImageOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct GoogleInteractionsImagesProtocol;

pub fn api() -> Api {
    Api::image(
        "interactions-images",
        Arc::new(GoogleInteractionsImagesProtocol),
    )
}

fn build_response_format(request: &ImageRequest, native_format: Option<&Value>) -> Value {
    let mut base = Map::new();
    base.insert("type".into(), Value::String("image".into()));
    if let Some(aspect) = &request.aspect {
        base.insert(
            "aspect_ratio".into(),
            Value::String(aspect.as_str().to_owned()),
        );
    }
    if let Some(res) = &request.resolution {
        let upper = res.as_str().to_ascii_uppercase();
        let image_size = if upper == "0.5K" {
            "512".to_owned()
        } else {
            upper
        };
        base.insert("image_size".into(), Value::String(image_size));
    }

    match native_format {
        Some(Value::Array(entries)) => Value::Array(
            entries
                .iter()
                .map(|entry| {
                    if let Some(obj) = entry.as_object()
                        && obj.get("type").and_then(Value::as_str) == Some("image")
                    {
                        let mut merged = base.clone();
                        deep_merge_json(&mut merged, obj.clone());
                        Value::Object(merged)
                    } else {
                        entry.clone()
                    }
                })
                .collect(),
        ),
        Some(Value::Object(obj)) => {
            let mut merged = base;
            deep_merge_json(&mut merged, obj.clone());
            Value::Object(merged)
        }
        _ => Value::Object(base),
    }
}

fn extract_mask(native: &NativeMap) -> Result<Option<MediaAsset>> {
    let Some(val) = native.get("mask") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let asset: MediaAsset = serde_json::from_value(val.clone()).map_err(|err| {
        AiError::invalid_request(format!(
            "Invalid Google Interactions image mask asset: {err}"
        ))
    })?;
    Ok(Some(asset))
}

fn extract_annotations(native: &NativeMap) -> Vec<Option<Vec<Value>>> {
    native
        .get("imageAnnotations")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|entry| entry.as_array().cloned())
                .collect()
        })
        .unwrap_or_default()
}

fn build_media_inputs(
    request: &ImageRequest,
    mask: Option<&MediaAsset>,
    annotations: &[Option<Vec<Value>>],
) -> Result<Vec<Value>> {
    if mask.is_some() && request.images.is_empty() {
        return Err(AiError::invalid_request(
            "A Google Interactions image mask requires at least one input image",
        ));
    }
    let has_base_tag = annotations.iter().flatten().any(|list| {
        list.iter().any(|item| {
            item.as_object()
                .and_then(|o| o.get("reference_type"))
                .and_then(Value::as_str)
                == Some("base_image")
        })
    });

    let provider = request.model.provider();
    let mut items = request
        .images
        .iter()
        .enumerate()
        .map(|(index, image)| {
            let mut content = interactions_media_content(image, Some(provider))?;
            let extra = annotations
                .get(index)
                .and_then(|v| v.as_ref())
                .cloned()
                .unwrap_or_default();
            let mut tagged = Vec::new();
            if mask.is_some() && !has_base_tag && index == 0 {
                tagged.push(json!({ "type": "image_metadata", "reference_type": "base_image" }));
            }
            tagged.extend(extra);
            if !tagged.is_empty() {
                content.insert("annotations".into(), Value::Array(tagged));
            }
            Ok(Value::Object(content))
        })
        .collect::<Result<Vec<_>>>()?;

    if let Some(mask_asset) = mask {
        let mut mask_content = interactions_media_content(mask_asset, Some(provider))?;
        mask_content.insert(
            "annotations".into(),
            json!([{ "type": "image_metadata", "reference_type": "mask" }]),
        );
        items.push(Value::Object(mask_content));
    }
    Ok(items)
}

impl ImageRouteProtocol for GoogleInteractionsImagesProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Queued
    }

    fn path(&self, _request: &ImageRequest, _mode: MediaMode) -> String {
        PATH.to_owned()
    }

    fn encode_request(&self, request: &ImageRequest, _mode: MediaMode) -> Result<MediaBody> {
        if let Some(n) = request.n
            && n.get() > 1
        {
            return Err(ROUTE.unsupported(
                "media.n",
                format!(
                    "{} generates one image per request; call it once per image instead of n={n}",
                    ROUTE.name
                ),
            ));
        }

        let mask = extract_mask(&request.native_raw)?;
        let annotations = extract_annotations(&request.native_raw);
        let mut input = build_media_inputs(request, mask.as_ref(), &annotations)?;
        if !request.prompt.is_empty() {
            input.push(json!({ "type": "text", "text": request.prompt }));
        }

        let response_format =
            build_response_format(request, request.native_raw.get("response_format"));

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        if !input.is_empty() {
            body.insert("input".into(), Value::Array(input));
        }
        body.insert("background".into(), Value::Bool(true));
        body.insert("store".into(), Value::Bool(true));
        body.insert("response_format".into(), response_format);

        let mut native_out = Map::new();
        for (k, v) in &request.native_raw {
            if matches!(k.as_str(), "mask" | "imageAnnotations" | "response_format") {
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

    fn decode_start(
        &self,
        response: ExecutedResponse,
        _context: DecodeContext<ImageRequest>,
    ) -> BoxFuture<'static, Result<StartedToken>> {
        Box::pin(interactions_job::decode_start(&ROUTE, response))
    }

    fn status_path(&self, token: &str) -> String {
        interactions_job::item_path(token)
    }

    fn decode_status(
        &self,
        response: ExecutedResponse,
        _context: PollContext,
    ) -> BoxFuture<'static, Result<GenerationStatus>> {
        Box::pin(interactions_job::decode_status(&ROUTE, response))
    }

    fn result_path(&self, token: &str) -> String {
        interactions_job::item_path(token)
    }

    fn decode_result(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, Result<ImageResponse>> {
        Box::pin(async move {
            let (output, decoded): (_, InteractionDoc) = ROUTE.decode_json(response).await?;
            let status = job_status(&ROUTE, &output, &decoded)?;
            if !status.is_completed() {
                return Err(output.unfinished(status, &context.token, None));
            }
            let (codes, messages) = reported_errors(&decoded);
            let contents = model_outputs(&decoded);
            let images = interactions_job::decode_assets(
                &ROUTE,
                &output,
                &contents,
                "image",
                &context,
                context.model.provider(),
            )
            .await?;

            let text_parts: Vec<&str> = contents
                .iter()
                .filter(|c| c.content_type == "text")
                .filter_map(|c| c.text.as_deref().map(str::trim).filter(|t| !t.is_empty()))
                .collect();
            let text = (!text_parts.is_empty()).then(|| text_parts.join("\n"));

            if images.is_empty() {
                if is_blocked(&codes) {
                    let detail = if messages.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", messages.join("\n"))
                    };
                    return Err(output
                        .content_policy(format!("{} withheld its images{detail}", ROUTE.name)));
                }
                let tail = text
                    .as_deref()
                    .map(|t| format!(": {t}"))
                    .unwrap_or_default();
                return Err(output.invalid(format!(
                    "{} {} without an image{tail}",
                    ROUTE.name, decoded.status
                )));
            }

            let key = context.model.metadata_key();
            let usage = decoded
                .usage
                .as_ref()
                .and_then(Value::as_object)
                .map(|raw| to_usage(raw, key));

            let mut meta = Map::new();
            meta.insert("interactionId".into(), Value::String(decoded.id));
            if let Some(m) = decoded.model {
                meta.insert("model".into(), Value::String(m));
            }
            meta.insert("status".into(), Value::String(decoded.status));
            if let Some(t) = text {
                meta.insert("text".into(), Value::String(t));
            }
            let mut native = NativeMetadata::new();
            native.insert(key.to_owned(), meta);

            Ok(ImageResponse {
                images,
                usage,
                native: Some(native),
                warnings: None,
            })
        })
    }

    fn cancel_request(&self, token: &str) -> Option<(&'static str, String)> {
        interactions_job::cancel_request(token)
    }
}

#[cfg(all(test, feature = "google"))]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use bytes::Bytes;

    use super::interactions_media_content;
    use crate::Client;
    use crate::providers::google::Google;
    use crate::schema::media::{MediaAsset, MediaSource};
    use crate::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};

    struct StaticTransport(String);

    impl Transport for StaticTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            let body = Bytes::from(self.0.clone());
            Box::pin(async move {
                let mut headers = BTreeMap::new();
                headers.insert("content-type".to_owned(), "application/json".to_owned());
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(futures_util::stream::iter(vec![Ok(body)])),
                })
            })
        }
    }

    #[tokio::test]
    async fn accepts_case_insensitive_http_scheme() {
        let video = MediaAsset::from_url("HTTPS://example.com/in.mp4").media_type("video/mp4");
        let lowered = interactions_media_content(&video, Some("google")).expect("lower video url");
        assert_eq!(
            lowered.get("uri").and_then(serde_json::Value::as_str),
            Some("HTTPS://example.com/in.mp4")
        );

        let payload = serde_json::json!({
            "id": "int_1",
            "status": "completed",
            "steps": [{
                "type": "model_output",
                "content": [
                    { "type": "image", "uri": "HTTPS://example.com/a.png", "mime_type": "image/png" },
                    { "type": "image", "uri": "files/abc", "mime_type": "image/png" }
                ]
            }]
        })
        .to_string();
        let client = Client::builder()
            .transport(Arc::new(StaticTransport(payload)))
            .build()
            .unwrap();
        let model = Google::from_env()
            .api_key("test")
            .interactions_image("imagen-4.0");
        let resp = client
            .image()
            .result(&model, "int_1")
            .await
            .expect("decode image result");
        assert_eq!(resp.images.len(), 2);
        assert!(matches!(
            &resp.images[0].source,
            MediaSource::Url { url } if url == "HTTPS://example.com/a.png"
        ));
        assert!(matches!(
            &resp.images[1].source,
            MediaSource::Ref { id, .. } if id == "files/abc"
        ));
    }

    #[test]
    fn accepts_dotx_document_mime_type() {
        let asset = MediaAsset::from_bytes(
            Bytes::from_static(b"PK"),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.template",
        );
        let lowered = interactions_media_content(&asset, Some("google")).expect("lower dotx");
        assert_eq!(
            lowered.get("type").and_then(serde_json::Value::as_str),
            Some("document")
        );
    }
}
