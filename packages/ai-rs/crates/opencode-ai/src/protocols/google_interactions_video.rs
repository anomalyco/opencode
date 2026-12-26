//! Google Interactions Video protocol (`/interactions`, `/interactions/{id}`, `POST /interactions/{id}/cancel`).
//!
//! Mirrors `packages/ai/src/protocols/google-interactions-video.ts`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::generation::GenerationStatus;
use crate::media::protocol::{
    DecodeContext, FailureKind, MediaBody, MediaIdentity, MediaProtocolKind, PollContext,
    StartedToken, StatusState, TextOutput, VideoRouteProtocol, decoded_asset, encode_uri_component,
    format_seconds_tag, inline_required, is_gemini_content_filtered, map_failure, modality_usage,
    ref_id, total_tokens,
};
use crate::media::video::{VideoRequest, VideoResponse};
use crate::protocols::shared::{is_http_url, subtract_tokens, sum_tokens};
use crate::schema::events::Usage;
use crate::schema::media::{MediaAsset, MediaKind, MediaSource};
use crate::schema::options::{NativeMetadata, NativeOptions, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/interactions";

const ROUTE: MediaIdentity = MediaIdentity::new(
    "google-interactions-video",
    "Google Interactions Video",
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

/// Typed native options for Google Interactions Video.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GoogleVideoOptions {
    /// Previous interaction ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_interaction_id: Option<String>,
    /// Generation config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_config: Option<Value>,
    /// Response format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<Value>,
    /// Service tier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// Webhook config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_config: Option<Value>,
}

impl From<GoogleVideoOptions> for NativeOptions {
    fn from(options: GoogleVideoOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct GoogleInteractionsVideoProtocol;

pub fn api() -> Api {
    Api::video(
        "google-interactions-video",
        Arc::new(GoogleInteractionsVideoProtocol),
    )
}

fn interactions_media_content(asset: &MediaAsset) -> Result<Value> {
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
    if let Some(u) = uri {
        return Ok(json!({
            "type": content_type,
            "uri": u,
            "mime_type": asset.media_type,
        }));
    }
    let Some(inline) = asset.inline() else {
        return Err(inline_required("Google Interactions", asset));
    };
    Ok(json!({
        "type": content_type,
        "data": inline.base64,
        "mime_type": inline.media_type,
    }))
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

fn parse_usage(raw: &Map<String, Value>) -> Usage {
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
    native.insert("google".into(), raw.clone());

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

impl VideoRouteProtocol for GoogleInteractionsVideoProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Queued
    }

    fn start_path(&self, _request: &VideoRequest) -> String {
        PATH.to_owned()
    }

    fn encode_start(&self, request: &VideoRequest) -> Result<MediaBody> {
        if request.end.is_some() && request.start.is_none() {
            return Err(ROUTE.unsupported(
                "video.end",
                format!(
                    "{} reads a lone image as the start frame; send start too",
                    ROUTE.name
                ),
            ));
        }

        let mut input = Vec::new();
        if let Some(start) = &request.start {
            input.push(interactions_media_content(start)?);
        }
        if let Some(end) = &request.end {
            input.push(interactions_media_content(end)?);
        }
        for asset in &request.references {
            input.push(interactions_media_content(asset)?);
        }
        input.push(json!({ "type": "text", "text": request.prompt }));

        let mut rf = Map::new();
        if let Some(aspect) = &request.aspect
            && aspect != "auto"
        {
            rf.insert(
                "aspect_ratio".into(),
                Value::String(aspect.as_str().to_owned()),
            );
        }
        if let Some(res) = &request.resolution {
            rf.insert(
                "resolution".into(),
                Value::String(res.as_str().to_ascii_lowercase()),
            );
        }
        if let Some(dur) = request.duration {
            rf.insert(
                "duration".into(),
                Value::String(format_seconds_tag(dur.as_secs_f64())),
            );
        }

        let frames = request.start.is_some() || request.end.is_some();
        let has_refs = !request.references.is_empty();
        let video_task = if frames && !has_refs {
            Some("image_to_video")
        } else if has_refs && !frames {
            Some("reference_to_video")
        } else {
            None
        };

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("input".into(), Value::Array(input));
        body.insert("background".into(), Value::Bool(true));
        if !rf.is_empty() {
            let mut rf_full = Map::new();
            rf_full.insert("type".into(), Value::String("video".into()));
            rf_full.extend(rf);
            body.insert("response_format".into(), Value::Object(rf_full));
        }
        if let Some(task) = video_task {
            body.insert(
                "generation_config".into(),
                json!({ "video_config": { "task": task } }),
            );
        }

        let mut native_out = Map::new();
        for (k, v) in &request.native {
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
        _context: DecodeContext<VideoRequest>,
    ) -> BoxFuture<'static, Result<StartedToken>> {
        Box::pin(async move {
            let (output, decoded): (_, InteractionDoc) = ROUTE.decode_json(response).await?;
            let status = if STATUS_TABLE.iter().any(|(k, _)| *k == decoded.status) {
                map_job_status(&output, &decoded)?
            } else {
                // Google already started a job with this ID; treat unknown start statuses as running.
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
    ) -> BoxFuture<'static, Result<VideoResponse>> {
        Box::pin(async move {
            let (output, decoded): (_, InteractionDoc) = ROUTE.decode_json(response).await?;
            let status = map_job_status(&output, &decoded)?;
            if !status.is_completed() {
                return Err(output.unfinished(status, &context.token, None));
            }
            let (codes, messages) = reported_errors(&decoded);
            let mut videos = Vec::new();
            let mut idx = 0usize;
            for step in decoded.steps.as_deref().unwrap_or(&[]) {
                if step.step_type != "model_output" {
                    continue;
                }
                for content in step.content.as_deref().unwrap_or(&[]) {
                    if content.content_type != "video" {
                        continue;
                    }
                    let mt = content.mime_type.as_deref();
                    let asset =
                        if let Some(data) = content.data.as_deref().filter(|d| !d.is_empty()) {
                            decoded_asset(
                                |msg| output.invalid(msg),
                                &format!("{} video {idx}", ROUTE.name),
                                data,
                                mt,
                                None,
                                None,
                            )?
                        } else if let Some(uri) = content.uri.as_deref().filter(|u| !u.is_empty()) {
                            if is_http_url(uri) {
                                let creds = context.credentials(uri).await?;
                                MediaAsset::url_opt(uri, mt, None)
                                    .with_download_headers(creds.headers)
                                    .with_download_middlewares(creds.middlewares)
                            } else {
                                match mt {
                                    Some(m) => MediaAsset::from_provider_ref(ROUTE.provider, uri)
                                        .media_type(m),
                                    None => MediaAsset::from_provider_ref(ROUTE.provider, uri),
                                }
                            }
                        } else {
                            return Err(output.invalid(format!(
                                "{} returned a video without data or a URI",
                                ROUTE.name
                            )));
                        };
                    videos.push(asset);
                    idx += 1;
                }
            }

            if videos.is_empty() {
                if is_blocked(&codes) {
                    let detail = if messages.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", messages.join("\n"))
                    };
                    return Err(
                        output.content_policy(format!("{} withheld the video{detail}", ROUTE.name))
                    );
                }
                return Err(
                    output.invalid(format!("{} {} without a video", ROUTE.name, decoded.status))
                );
            }

            let usage = decoded
                .usage
                .as_ref()
                .and_then(Value::as_object)
                .map(parse_usage);
            let mut g_meta = Map::new();
            g_meta.insert("interactionId".into(), Value::String(decoded.id));
            if let Some(m) = decoded.model {
                g_meta.insert("model".into(), Value::String(m));
            }
            g_meta.insert("status".into(), Value::String(decoded.status));
            let mut native = NativeMetadata::new();
            native.insert("google".into(), g_meta);

            Ok(VideoResponse {
                videos,
                usage,
                native: Some(native),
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

    use crate::Client;
    use crate::providers::google::Google;
    use crate::schema::media::MediaSource;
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
    async fn decode_result_accepts_case_insensitive_http_scheme() {
        let payload = serde_json::json!({
            "id": "int_1",
            "status": "completed",
            "steps": [{
                "type": "model_output",
                "content": [
                    { "type": "video", "uri": "HTTPS://example.com/a.mp4", "mime_type": "video/mp4" },
                    { "type": "video", "uri": "Http://example.com/b.mp4", "mime_type": "video/mp4" },
                    { "type": "video", "uri": "files/abc", "mime_type": "video/mp4" },
                    { "type": "video", "uri": "éééééééé", "mime_type": "video/mp4" }
                ]
            }]
        })
        .to_string();
        let client = Client::builder()
            .transport(Arc::new(StaticTransport(payload)))
            .build()
            .unwrap();
        let model = Google::from_env().api_key("test").video("veo-3.0");
        let resp = client
            .video()
            .result(&model, "int_1")
            .await
            .expect("decode video result");
        assert_eq!(resp.videos.len(), 4);
        assert!(matches!(
            &resp.videos[0].source,
            MediaSource::Url { url } if url == "HTTPS://example.com/a.mp4"
        ));
        assert!(matches!(
            &resp.videos[1].source,
            MediaSource::Url { url } if url == "Http://example.com/b.mp4"
        ));
        assert!(matches!(
            &resp.videos[2].source,
            MediaSource::Ref { id, .. } if id == "files/abc"
        ));
        assert!(matches!(
            &resp.videos[3].source,
            MediaSource::Ref { id, .. } if id == "éééééééé"
        ));

        let input = crate::schema::media::MediaAsset::from_url("HTTPS://example.com/in.mp4")
            .media_type("video/mp4");
        let lowered = super::interactions_media_content(&input).expect("lower video url");
        assert_eq!(
            lowered.get("uri").and_then(serde_json::Value::as_str),
            Some("HTTPS://example.com/in.mp4")
        );
    }

    #[test]
    fn accepts_dotx_document_mime_type() {
        let asset = crate::schema::media::MediaAsset::from_bytes(
            Bytes::from_static(b"PK"),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.template",
        );
        let lowered = super::interactions_media_content(&asset).expect("lower dotx");
        assert_eq!(
            lowered.get("type").and_then(serde_json::Value::as_str),
            Some("document")
        );
    }
}
