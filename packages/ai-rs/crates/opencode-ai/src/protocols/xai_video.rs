//! xAI Video protocol (`/videos/generations`, `/videos/edits`, `/videos/extensions`, `/videos/{id}`).
//!
//! Mirrors `packages/ai/src/protocols/xai-video.ts`.

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::Result;
use crate::generation::{GenerationStatus, JobProgress};
use crate::media::protocol::{
    DecodeContext, FailureKind, MediaBody, MediaIdentity, MediaProtocolKind, MediaReference,
    PollContext, StartedToken, StatusState, TextOutput, VideoRouteProtocol, encode_uri_component,
    map_failure, media_reference, xai_usage,
};
use crate::media::video::{VideoRequest, VideoResponse};
use crate::protocols::shared::json_number_f64;
use crate::schema::media::{MediaAsset, MediaInfo, MediaKind};
use crate::schema::options::{NativeMap, NativeMetadata, Resolution, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/videos/generations";
pub const EDIT_PATH: &str = "/videos/edits";
pub const EXTEND_PATH: &str = "/videos/extensions";
pub const STATUS_PATH: &str = "/videos";

// Shared wire protocol: keep user-facing messages neutral so hosted/custom models aren't attributed to xAI.
const ROUTE: MediaIdentity = MediaIdentity::new("xai-video", "Video", "xai");

const STATUS_TABLE: &[(&str, StatusState)] = &[
    ("pending", StatusState::Running),
    ("queued", StatusState::Running),
    ("running", StatusState::Running),
    ("processing", StatusState::Running),
    ("in_progress", StatusState::Running),
    ("done", StatusState::Completed),
    ("completed", StatusState::Completed),
    ("cancelled", StatusState::Cancelled),
    ("canceled", StatusState::Cancelled),
    ("failed", StatusState::Failed),
    ("expired", StatusState::Expired),
];

const FAILURES: &[(&str, FailureKind)] = &[
    ("invalid_argument", FailureKind::InvalidRequest),
    ("failed_precondition", FailureKind::InvalidRequest),
    ("permission_denied", FailureKind::Authentication),
    ("imagine:content-moderated", FailureKind::ContentFilter),
];

/// Typed native options for xAI Video.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct XaiVideoOptions {
    /// Mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Video.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<Value>,
    /// Reference audios.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_audios: Option<Vec<Value>>,
}

impl XaiVideoOptions {
    /// Create a new `XaiVideoOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set mode.
    pub fn mode(mut self, mode: impl Into<String>) -> Self {
        self.mode = Some(mode.into());
        self
    }

    /// Set video.
    pub fn video(mut self, video: Value) -> Self {
        self.video = Some(video);
        self
    }

    /// Set reference audios.
    pub fn reference_audios(mut self, reference_audios: Vec<Value>) -> Self {
        self.reference_audios = Some(reference_audios);
        self
    }
}

impl From<XaiVideoOptions> for NativeMap {
    fn from(options: XaiVideoOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct XaiVideoProtocol;

pub fn api() -> Api {
    Api::video("xai-video", Arc::new(XaiVideoProtocol))
}

fn media_input_json(asset: &MediaAsset, label: &str) -> Result<Value> {
    match media_reference(asset, Some(ROUTE.provider), label)? {
        MediaReference::Ref(id) => Ok(json!({ "file_id": id })),
        MediaReference::DataUrl(url) | MediaReference::Url(url) => Ok(json!({ "url": url })),
    }
}

fn map_job_status(output: &TextOutput, doc: &XaiVideoStatusDoc) -> Result<GenerationStatus> {
    if doc.status == "expired"
        && doc.phase.as_deref().is_some_and(|p| {
            p.eq_ignore_ascii_case("cancelled") || p.eq_ignore_ascii_case("canceled")
        })
    {
        return Ok(GenerationStatus::Cancelled);
    }
    output.map_status(STATUS_TABLE, &doc.status, || {
        let code = doc.error.as_ref().and_then(|e| e.code.as_deref());
        let detail = doc.error.as_ref().and_then(|e| e.message.as_deref());
        let code_part = code.map(|c| format!(" ({c})")).unwrap_or_default();
        let detail_part = detail.map(|m| format!(": {m}")).unwrap_or_default();
        output.failed(
            format!("{} generation failed{code_part}{detail_part}", ROUTE.name),
            map_failure(FAILURES, code),
        )
    })
}

fn progress_fraction(progress: Option<f64>) -> Option<f64> {
    let p = progress?;
    (0.0..=100.0).contains(&p).then_some(p / 100.0)
}

impl VideoRouteProtocol for XaiVideoProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Queued
    }

    fn start_path(&self, request: &VideoRequest) -> String {
        match request.native_raw.get("mode").and_then(Value::as_str) {
            Some("edit") => EDIT_PATH.to_owned(),
            Some("extend") => EXTEND_PATH.to_owned(),
            _ => PATH.to_owned(),
        }
    }

    fn encode_start(&self, request: &VideoRequest) -> Result<MediaBody> {
        let label = match request.model.id().as_str() {
            "" => "This video model",
            id => id,
        };
        if request
            .references
            .iter()
            .any(|a| a.kind() == MediaKind::Video)
        {
            return Err(ROUTE.unsupported(
                "video.references",
                format!("{label} does not support reference video input"),
            ));
        }

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("prompt".into(), Value::String(request.prompt.clone()));
        if let Some(start) = &request.start {
            body.insert("image".into(), media_input_json(start, label)?);
        }
        if let Some(end) = &request.end {
            body.insert("last_frame".into(), media_input_json(end, label)?);
        }

        let mut images = Vec::new();
        let mut audios = Vec::new();
        for asset in &request.references {
            if asset.kind() == MediaKind::Audio {
                let r = media_reference(asset, Some(ROUTE.provider), label)?;
                audios.push(json!({ "url": r.value() }));
            } else {
                images.push(media_input_json(asset, label)?);
            }
        }
        if !images.is_empty() {
            body.insert("reference_images".into(), Value::Array(images));
        }
        if !audios.is_empty() {
            body.insert("reference_audios".into(), Value::Array(audios));
        }
        if let Some(d) = request.duration
            && let Some(num) = json_number_f64(d.as_secs_f64())
        {
            body.insert("duration".into(), num);
        }
        if let Some(aspect) = &request.aspect
            && !(aspect == "auto" && request.start.is_some())
        {
            body.insert(
                "aspect_ratio".into(),
                Value::String(aspect.as_str().to_owned()),
            );
        }
        if let Some(res) = &request.resolution {
            let value = match res {
                Resolution::K4 => "4k",
                _ => res.as_str(),
            };
            body.insert("resolution".into(), Value::String(value.to_owned()));
        }
        if let Some(sound) = request.sound {
            body.insert("generate_audio".into(), Value::Bool(sound));
        }

        let mut native_out = Map::new();
        for (k, v) in &request.native_raw {
            if k == "mode" {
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
        _context: DecodeContext<VideoRequest>,
    ) -> BoxFuture<'static, Result<StartedToken>> {
        Box::pin(async move {
            let (_output, decoded): (_, XaiStartDoc) = ROUTE.decode_json(response).await?;
            Ok(StartedToken {
                token: decoded.request_id,
                status: GenerationStatus::running(),
            })
        })
    }

    fn status_path(&self, token: &str) -> String {
        format!("{STATUS_PATH}/{}", encode_uri_component(token))
    }

    fn decode_status(
        &self,
        response: ExecutedResponse,
        _context: PollContext,
    ) -> BoxFuture<'static, Result<GenerationStatus>> {
        Box::pin(async move {
            let (output, decoded): (_, XaiVideoStatusDoc) = ROUTE.decode_json(response).await?;
            let status = map_job_status(&output, &decoded)?;
            match status {
                GenerationStatus::Running(_) => Ok(GenerationStatus::from(JobProgress {
                    progress: progress_fraction(decoded.progress),
                    window: decoded.window,
                    total_windows: decoded.total_windows,
                    rendered_seconds: decoded.rendered_s,
                    eta_seconds: decoded.eta_s,
                    queue_position: decoded.queue_position,
                    queue_wait_seconds: decoded.queue_wait_s,
                    phase: decoded.phase,
                    step: decoded.step,
                    total_steps: decoded.total_steps,
                    refine_step: decoded.refine_step,
                    refine_total: decoded.refine_total,
                    preview_urls: decoded.preview_urls,
                })),
                other => Ok(other),
            }
        })
    }

    fn result_path(&self, token: &str) -> String {
        format!("{STATUS_PATH}/{}", encode_uri_component(token))
    }

    fn decode_result(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, Result<VideoResponse>> {
        Box::pin(async move {
            let (output, decoded): (_, XaiVideoStatusDoc) = ROUTE.decode_json(response).await?;
            let status = map_job_status(&output, &decoded)?;
            if !status.is_completed() {
                return Err(output.unfinished(status, &context.token, None));
            }
            let moderated =
                decoded.video.as_ref().and_then(|v| v.respect_moderation) == Some(false);
            let url = decoded
                .video
                .as_ref()
                .and_then(|v| v.url.as_deref())
                .filter(|u| !u.is_empty());
            let Some(url) = url else {
                if moderated {
                    return Err(output.content_policy("Video was withheld for moderation"));
                }
                return Err(output.invalid("Video generation completed without a video URL"));
            };

            let mut asset = MediaAsset::from_url(url).media_type("video/mp4");
            let duration = decoded.video.as_ref().and_then(|v| v.duration);
            let width = decoded.video.as_ref().and_then(|v| v.width);
            let height = decoded.video.as_ref().and_then(|v| v.height);
            if duration.is_some() || width.is_some() || height.is_some() {
                asset = asset.with_info(MediaInfo {
                    duration_seconds: duration,
                    width,
                    height,
                    ..MediaInfo::default()
                });
            }

            let usage_map = decoded.usage.as_ref().and_then(Value::as_object);
            let usage = xai_usage(usage_map);

            let mut xai_meta = Map::new();
            xai_meta.insert("requestId".into(), Value::String(context.token));
            if let Some(m) = decoded.model {
                xai_meta.insert("model".into(), Value::String(m));
            }
            if let Some(rm) = decoded.video.as_ref().and_then(|v| v.respect_moderation) {
                xai_meta.insert("respectModeration".into(), Value::Bool(rm));
            }
            if let Some(u) = usage_map {
                xai_meta.insert("usage".into(), Value::Object(u.clone()));
            }
            let mut native = NativeMetadata::new();
            native.insert("xai".into(), xai_meta);

            Ok(VideoResponse {
                videos: vec![asset],
                usage,
                native: Some(native),
            })
        })
    }

    fn cancel_request(&self, token: &str) -> Option<(&'static str, String)> {
        Some((
            "DELETE",
            format!("{STATUS_PATH}/{}", encode_uri_component(token)),
        ))
    }
}

#[derive(Debug, Deserialize)]
struct XaiStartDoc {
    request_id: String,
}

// Matches TS `Schema.Number` for optional telemetry counts: non-numbers still fail, whole
// non-negative floats like `4.0` convert to `u64`, and negative/fractional/out-of-range numbers
// become `None` so best-effort telemetry cannot fail a status poll or result decode.
fn deserialize_optional_count<'de, D>(deserializer: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(n) = Option::<serde_json::Number>::deserialize(deserializer)? else {
        return Ok(None);
    };
    if let Some(v) = n.as_u64() {
        return Ok(Some(v));
    }
    Ok(n.as_f64()
        .filter(|v| {
            v.is_finite() && *v >= 0.0 && v.fract() == 0.0 && *v < 18_446_744_073_709_551_616.0
        })
        .map(|v| v as u64))
}

#[derive(Debug, Deserialize)]
struct XaiVideoStatusDoc {
    status: String,
    progress: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_optional_count")]
    queue_position: Option<u64>,
    queue_wait_s: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_optional_count")]
    step: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_count")]
    total_steps: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_count")]
    window: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_count")]
    total_windows: Option<u64>,
    rendered_s: Option<f64>,
    eta_s: Option<f64>,
    phase: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_count")]
    refine_step: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_count")]
    refine_total: Option<u64>,
    preview_urls: Option<Vec<String>>,
    video: Option<XaiVideoResult>,
    error: Option<XaiVideoError>,
    model: Option<String>,
    usage: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct XaiVideoResult {
    url: Option<String>,
    duration: Option<f64>,
    width: Option<u32>,
    height: Option<u32>,
    respect_moderation: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct XaiVideoError {
    code: Option<String>,
    message: Option<String>,
}
