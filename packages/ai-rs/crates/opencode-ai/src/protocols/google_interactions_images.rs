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
    DecodeContext, FailureKind, ImageRouteProtocol, MediaBody, MediaIdentity, MediaMode,
    MediaProtocolKind, PollContext, StartedToken, StatusState, TextOutput, decoded_asset,
    encode_uri_component, inline_required, is_gemini_content_filtered, map_failure, modality_usage,
    ref_id, total_tokens,
};
use crate::protocols::shared::{is_http_url, subtract_tokens, sum_tokens};
use crate::schema::events::Usage;
use crate::schema::media::{MediaAsset, MediaKind, MediaSource};
use crate::schema::options::{NativeMetadata, NativeOptions, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/interactions";

const ROUTE: MediaIdentity = MediaIdentity::new(
    "google-interactions-images",
    "Google Interactions Images",
    "google",
);

const STATUS_TABLE: &[(&str, StatusState)] = &[
    ("queued", StatusState::Running),
    ("in_progress", StatusState::Running),
    ("requires_continuation", StatusState::Running),
    ("requires_action", StatusState::Completed),
    ("completed", StatusState::Completed),
    ("incomplete", StatusState::Completed),
    ("idle", StatusState::Completed),
    ("budget_exceeded", StatusState::Completed),
    ("failed", StatusState::Failed),
    ("cancelled", StatusState::Cancelled),
];

const FAILURES: &[(&str, FailureKind)] = &[
    ("INVALID_ARGUMENT", FailureKind::InvalidRequest),
    ("FAILED_PRECONDITION", FailureKind::InvalidRequest),
    ("OUT_OF_RANGE", FailureKind::InvalidRequest),
    ("PERMISSION_DENIED", FailureKind::Authentication),
    ("UNAUTHENTICATED", FailureKind::Authentication),
    ("RESOURCE_EXHAUSTED", FailureKind::RateLimit),
];

const OFFICE_DOCUMENT_MIME_TYPES: &[&str] = &[
    "application/msword",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.template",
    "application/vnd.oasis.opendocument.text",
    "application/vnd.ms-powerpoint",
    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    "application/vnd.oasis.opendocument.presentation",
    "application/vnd.ms-excel",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    "application/vnd.oasis.opendocument.spreadsheet",
];

/// Per-image annotation on an Interactions `image` input item (e.g. binary mask editing).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GoogleInteractionsImageAnnotation {
    /// Annotation type.
    #[serde(rename = "type")]
    pub annotation_type: String,
    /// Reference type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_type: Option<String>,
}

/// `response_format` entry for image output on the Interactions API.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

/// Typed provider-native options for Google Interactions Images. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

impl From<GoogleInteractionsImageOptions> for NativeOptions {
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

fn interactions_media_content(asset: &MediaAsset, provider: &str) -> Result<Map<String, Value>> {
    if let Some(uri) = ref_id(asset, provider) {
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("image".into()));
        obj.insert("uri".into(), Value::String(uri.to_owned()));
        obj.insert("mime_type".into(), Value::String(asset.media_type.clone()));
        return Ok(obj);
    }

    let kind = asset.kind();
    let allowed = matches!(kind, MediaKind::Image | MediaKind::Audio | MediaKind::Video)
        || asset.media_type == "application/pdf"
        || asset.media_type == "text/csv"
        || OFFICE_DOCUMENT_MIME_TYPES.contains(&asset.media_type.as_str());
    if !allowed {
        return Err(AiError::invalid_request(format!(
            "Google Interactions does not support {} document input",
            asset.media_type
        )));
    }
    let content_type = match kind {
        MediaKind::Image => "image",
        MediaKind::Audio => "audio",
        MediaKind::Video => "video",
        _ => "document",
    };
    let uri = if kind == MediaKind::Video
        && let MediaSource::Url { url } = &asset.source
        && is_http_url(url)
    {
        Some(url.as_str())
    } else {
        ref_id(asset, "google")
    };
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String(content_type.into()));
    if let Some(u) = uri {
        obj.insert("uri".into(), Value::String(u.to_owned()));
        obj.insert("mime_type".into(), Value::String(asset.media_type.clone()));
        return Ok(obj);
    }
    let Some(inline) = asset.inline() else {
        return Err(inline_required("Google Interactions", asset));
    };
    obj.insert("data".into(), Value::String(inline.base64));
    obj.insert("mime_type".into(), Value::String(inline.media_type));
    Ok(obj)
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

fn extract_mask(native: &NativeOptions) -> Result<Option<MediaAsset>> {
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

fn extract_annotations(native: &NativeOptions) -> Vec<Option<Vec<Value>>> {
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
            let mut content = interactions_media_content(image, provider)?;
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
        let mut mask_content = interactions_media_content(mask_asset, provider)?;
        mask_content.insert(
            "annotations".into(),
            json!([{ "type": "image_metadata", "reference_type": "mask" }]),
        );
        items.push(Value::Object(mask_content));
    }
    Ok(items)
}

fn normalize_error_code(code: Option<&str>) -> Option<String> {
    let last = code?.rsplit('/').next()?.trim();
    if last.is_empty() {
        return None;
    }
    Some(last.to_ascii_uppercase().replace('-', "_"))
}

fn reported_errors(doc: &InteractionDoc) -> (Vec<String>, Vec<String>) {
    let mut codes = Vec::new();
    let mut messages = Vec::new();
    for err in doc.errors.as_deref().unwrap_or(&[]) {
        if let Some(c) = normalize_error_code(err.code.as_deref()) {
            codes.push(c);
        }
        if let Some(m) = err
            .message
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            messages.push(m.to_owned());
        }
    }
    (codes, messages)
}

fn is_blocked(codes: &[String]) -> bool {
    codes
        .iter()
        .any(|c| c == "CONTENT_BLOCKED" || is_gemini_content_filtered(c))
}

fn map_job_status(output: &TextOutput, doc: &InteractionDoc) -> Result<GenerationStatus> {
    output.map_status(STATUS_TABLE, &doc.status, || {
        let (codes, messages) = reported_errors(doc);
        let codes_part = if codes.is_empty() {
            String::new()
        } else {
            format!(" ({})", codes.join(", "))
        };
        let msg_part = if messages.is_empty() {
            String::new()
        } else {
            format!(": {}", messages.join("\n"))
        };
        let message = format!("{} generation failed{codes_part}{msg_part}", ROUTE.name);
        if is_blocked(&codes) {
            return output.content_policy(message);
        }
        output.failed(
            message,
            map_failure(FAILURES, codes.first().map(String::as_str)),
        )
    })
}

fn parse_usage(raw: &Map<String, Value>, metadata_key: &str) -> Usage {
    let input = raw.get("total_input_tokens").and_then(Value::as_u64);
    let raw_output = raw.get("total_output_tokens").and_then(Value::as_u64);
    let thoughts = raw.get("total_thought_tokens").and_then(Value::as_u64);
    let cached = raw.get("total_cached_tokens").and_then(Value::as_u64);
    let reported_total = raw.get("total_tokens").and_then(Value::as_u64);
    let output = sum_tokens(raw_output, thoughts);

    let parse_mod = |key: &str| -> Vec<(String, Option<u64>)> {
        raw.get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let obj = item.as_object()?;
                        let modality = obj.get("modality")?.as_str()?.to_owned();
                        let tokens = obj.get("tokens").and_then(Value::as_u64);
                        Some((modality, tokens))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mod_usage = modality_usage(
        &parse_mod("input_tokens_by_modality"),
        &parse_mod("output_tokens_by_modality"),
    );

    let mut native = NativeMetadata::new();
    native.insert(metadata_key.to_owned(), raw.clone());

    Usage {
        input_tokens: input,
        non_cached_input_tokens: subtract_tokens(input, cached),
        cache_read_input_tokens: cached,
        output_tokens: output,
        reasoning_tokens: thoughts,
        total_tokens: total_tokens(input, output, reported_total),
        image: mod_usage.image,
        audio: mod_usage.audio,
        video: mod_usage.video,
        native: Some(native),
        ..Usage::default()
    }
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

        let mask = extract_mask(&request.native)?;
        let annotations = extract_annotations(&request.native);
        let mut input = build_media_inputs(request, mask.as_ref(), &annotations)?;
        if !request.prompt.is_empty() {
            input.push(json!({ "type": "text", "text": request.prompt }));
        }

        let response_format = build_response_format(request, request.native.get("response_format"));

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
        for (k, v) in &request.native {
            if matches!(k.as_str(), "mask" | "imageAnnotations" | "response_format") {
                continue;
            }
            if !v.is_null() {
                native_out.insert(k.clone(), v.clone());
            }
        }
        deep_merge_json(&mut body, native_out);
        if let Some(overlay) = request.http.body_object()? {
            deep_merge_json(&mut body, overlay.clone());
        }
        Ok(MediaBody::json(body))
    }

    fn decode_start(
        &self,
        response: ExecutedResponse,
        _context: DecodeContext<ImageRequest>,
    ) -> BoxFuture<'static, Result<StartedToken>> {
        Box::pin(async move {
            let (output, decoded): (_, InteractionDoc) = ROUTE.decode_json(response).await?;
            let status = if STATUS_TABLE.iter().any(|(k, _)| *k == decoded.status) {
                map_job_status(&output, &decoded)?
            } else {
                GenerationStatus::running()
            };
            Ok(StartedToken {
                token: decoded.id,
                status,
            })
        })
    }

    fn status_path(&self, token: &str) -> String {
        format!("{PATH}/{}", encode_uri_component(token))
    }

    fn decode_status(
        &self,
        response: ExecutedResponse,
        _context: PollContext,
    ) -> BoxFuture<'static, Result<GenerationStatus>> {
        Box::pin(async move {
            let (output, decoded): (_, InteractionDoc) = ROUTE.decode_json(response).await?;
            map_job_status(&output, &decoded)
        })
    }

    fn result_path(&self, token: &str) -> String {
        format!("{PATH}/{}", encode_uri_component(token))
    }

    fn decode_result(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, Result<ImageResponse>> {
        Box::pin(async move {
            let (output, decoded): (_, InteractionDoc) = ROUTE.decode_json(response).await?;
            let status = map_job_status(&output, &decoded)?;
            if !status.is_completed() {
                return Err(output.unfinished(status, &context.token, None));
            }
            let (codes, messages) = reported_errors(&decoded);

            let contents: Vec<&InteractionContent> = decoded
                .steps
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter(|step| step.step_type == "model_output")
                .flat_map(|step| step.content.as_deref().unwrap_or(&[]).iter())
                .collect();

            let mut images = Vec::new();
            for (index, content) in contents
                .iter()
                .filter(|c| c.content_type == "image")
                .enumerate()
            {
                let mt = content.mime_type.as_deref();
                if let Some(data) = content.data.as_deref().filter(|d| !d.is_empty()) {
                    images.push(decoded_asset(
                        |msg| output.invalid(msg),
                        &format!("{} image {index}", ROUTE.name),
                        data,
                        mt,
                        None,
                        None,
                    )?);
                    continue;
                }
                if let Some(uri) = content.uri.as_deref().filter(|u| !u.is_empty()) {
                    let asset = if is_http_url(uri) {
                        let creds = context.credentials(uri).await?;
                        MediaAsset::url_opt(uri, mt, None)
                            .with_download_headers(creds.headers)
                            .with_download_middlewares(creds.middlewares)
                    } else {
                        match mt {
                            Some(m) => MediaAsset::from_provider_ref(context.model.provider(), uri)
                                .media_type(m),
                            None => MediaAsset::from_provider_ref(context.model.provider(), uri),
                        }
                    };
                    images.push(asset);
                    continue;
                }
                return Err(output.invalid(format!(
                    "{} returned an image without data or a URI",
                    ROUTE.name
                )));
            }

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
                .map(|raw| parse_usage(raw, key));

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
        Some((
            "POST",
            format!("{PATH}/{}/cancel", encode_uri_component(token)),
        ))
    }
}

#[derive(Debug, Deserialize)]
struct InteractionDoc {
    id: String,
    status: String,
    model: Option<String>,
    steps: Option<Vec<InteractionStep>>,
    usage: Option<Value>,
    errors: Option<Vec<InteractionError>>,
}

#[derive(Debug, Deserialize)]
struct InteractionStep {
    #[serde(rename = "type")]
    step_type: String,
    content: Option<Vec<InteractionContent>>,
}

#[derive(Debug, Deserialize)]
struct InteractionContent {
    #[serde(rename = "type")]
    content_type: String,
    data: Option<String>,
    uri: Option<String>,
    mime_type: Option<String>,
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InteractionError {
    code: Option<String>,
    message: Option<String>,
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
        let lowered = interactions_media_content(&video, "google").expect("lower video url");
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
        let lowered = interactions_media_content(&asset, "google").expect("lower dotx");
        assert_eq!(
            lowered.get("type").and_then(serde_json::Value::as_str),
            Some("document")
        );
    }
}
