//! Seedance Video (Volcengine Ark / BytePlus ModelArk) protocol (`/contents/generations/tasks`).
//!
//! Mirrors `packages/ai/src/protocols/seedance-video.ts`.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::Result;
use crate::generation::GenerationStatus;
use crate::media::protocol::{
    DecodeContext, FailureKind, MediaBody, MediaIdentity, MediaProtocolKind, MediaReference,
    PollContext, StartedToken, StatusState, TextOutput, VideoRouteProtocol, encode_uri_component,
    map_failure, media_reference, video_token_flow,
};
use crate::media::video::{VideoRequest, VideoResponse};
use crate::protocols::shared::json_number_f64;
use crate::schema::events::Usage;
use crate::schema::media::{MediaAsset, MediaInfo, MediaKind};
use crate::schema::options::{NativeMap, NativeMetadata, Resolution, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const VOLCENGINE_BASE_URL: &str = "https://ark.cn-beijing.volces.com/api/v3";
pub const BYTEPLUS_BASE_URL: &str = "https://ark.ap-southeast.bytepluses.com/api/v3";
pub const PATH: &str = "/contents/generations/tasks";
const OUTPUT_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

const ROUTE: MediaIdentity = MediaIdentity::new("seedance-video", "Seedance Video", "volcengine");

const STATUS_TABLE: &[(&str, StatusState)] = &[
    ("queued", StatusState::Running),
    ("running", StatusState::Running),
    ("succeeded", StatusState::Completed),
    ("failed", StatusState::Failed),
    ("cancelled", StatusState::Cancelled),
    ("expired", StatusState::Expired),
];

const FAILURES: &[(&str, FailureKind)] = &[
    ("InvalidParameter", FailureKind::InvalidRequest),
    ("MissingParameter", FailureKind::InvalidRequest),
    ("InvalidArgumentError", FailureKind::InvalidRequest),
    ("InvalidImageURL", FailureKind::InvalidRequest),
    ("AuthenticationError", FailureKind::Authentication),
    ("AccessDenied", FailureKind::Authentication),
    ("QuotaExceeded", FailureKind::RateLimit),
    ("RateLimitExceeded", FailureKind::RateLimit),
];

/// Typed native options for Seedance Video.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SeedanceVideoOptions {
    /// Draft task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_task: Option<Value>,
    /// Draft.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
    /// Frames.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<u64>,
    /// Best-effort deterministic sampling seed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Camera fixed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_fixed: Option<bool>,
    /// Watermark.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watermark: Option<bool>,
    /// Return last frame.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_last_frame: Option<bool>,
    /// Omni reference task type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omni_reference_task_type: Option<String>,
    /// Output format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    /// Service tier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// Callback URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_url: Option<String>,
    /// Execution expires after.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_expires_after: Option<u64>,
    /// Priority.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    /// Safety identifier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety_identifier: Option<String>,
}

impl SeedanceVideoOptions {
    /// Create a new `SeedanceVideoOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set draft task.
    pub fn draft_task(mut self, draft_task: Value) -> Self {
        self.draft_task = Some(draft_task);
        self
    }

    /// Set draft.
    pub fn draft(mut self, draft: bool) -> Self {
        self.draft = Some(draft);
        self
    }

    /// Set frames.
    pub fn frames(mut self, frames: u64) -> Self {
        self.frames = Some(frames);
        self
    }

    /// Set seed.
    pub fn seed(mut self, seed: i64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Set camera fixed.
    pub fn camera_fixed(mut self, camera_fixed: bool) -> Self {
        self.camera_fixed = Some(camera_fixed);
        self
    }

    /// Set watermark.
    pub fn watermark(mut self, watermark: bool) -> Self {
        self.watermark = Some(watermark);
        self
    }

    /// Set return last frame.
    pub fn return_last_frame(mut self, return_last_frame: bool) -> Self {
        self.return_last_frame = Some(return_last_frame);
        self
    }

    /// Set omni reference task type.
    pub fn omni_reference_task_type(mut self, omni_reference_task_type: impl Into<String>) -> Self {
        self.omni_reference_task_type = Some(omni_reference_task_type.into());
        self
    }

    /// Set output format.
    pub fn output_format(mut self, output_format: impl Into<String>) -> Self {
        self.output_format = Some(output_format.into());
        self
    }

    /// Set service tier.
    pub fn service_tier(mut self, service_tier: impl Into<String>) -> Self {
        self.service_tier = Some(service_tier.into());
        self
    }

    /// Set callback url.
    pub fn callback_url(mut self, callback_url: impl Into<String>) -> Self {
        self.callback_url = Some(callback_url.into());
        self
    }

    /// Set execution expires after.
    pub fn execution_expires_after(mut self, execution_expires_after: u64) -> Self {
        self.execution_expires_after = Some(execution_expires_after);
        self
    }

    /// Set priority.
    pub fn priority(mut self, priority: i64) -> Self {
        self.priority = Some(priority);
        self
    }

    /// Set safety identifier.
    pub fn safety_identifier(mut self, safety_identifier: impl Into<String>) -> Self {
        self.safety_identifier = Some(safety_identifier.into());
        self
    }
}

impl From<SeedanceVideoOptions> for NativeMap {
    fn from(options: SeedanceVideoOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct SeedanceVideoProtocol;

pub fn api() -> Api {
    Api::video("seedance-video", Arc::new(SeedanceVideoProtocol))
}

fn content_item(asset: &MediaAsset, provider: &str, field: &str, role: &str) -> Result<Value> {
    let url = match media_reference(asset, Some(provider), ROUTE.name)? {
        MediaReference::Ref(id) => format!("asset://{id}"),
        MediaReference::DataUrl(u) | MediaReference::Url(u) => u,
    };
    Ok(json!({
        "type": field,
        field: { "url": url },
        "role": role,
    }))
}

fn reference_item(asset: &MediaAsset, provider: &str) -> Result<Value> {
    match asset.kind() {
        MediaKind::Video => content_item(asset, provider, "video_url", "reference_video"),
        MediaKind::Audio => content_item(asset, provider, "audio_url", "reference_audio"),
        _ => content_item(asset, provider, "image_url", "reference_image"),
    }
}

fn map_job_status(output: &TextOutput, task: &SeedanceTaskDoc) -> Result<GenerationStatus> {
    output.map_status(STATUS_TABLE, &task.status, || {
        let code = task.error.as_ref().and_then(|e| e.code.as_deref());
        let detail = task.error.as_ref().and_then(|e| e.message.as_deref());
        let code_part = code.map(|c| format!(" ({c})")).unwrap_or_default();
        let detail_part = detail.map(|m| format!(": {m}")).unwrap_or_default();
        let message = format!("{} generation failed{code_part}{detail_part}", ROUTE.name);
        if code.is_some_and(|c| c.contains("SensitiveContentDetected")) {
            return output.content_policy(message);
        }
        let category = code.and_then(|c| c.split('.').next());
        output.failed(message, map_failure(FAILURES, category))
    })
}

fn derive_duration_seconds(task: &SeedanceTaskDoc) -> Option<f64> {
    if let (Some(frames), Some(fps)) = (task.frames, task.framespersecond)
        && fps > 0.0
    {
        return Some((frames as f64) / fps);
    }
    task.duration
}

impl VideoRouteProtocol for SeedanceVideoProtocol {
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
        let provider = request.model.provider();
        let mut content = Vec::new();
        if !request.prompt.is_empty() {
            content.push(json!({ "type": "text", "text": request.prompt }));
        }
        if let Some(start) = &request.start {
            content.push(content_item(start, provider, "image_url", "first_frame")?);
        }
        if let Some(end) = &request.end {
            content.push(content_item(end, provider, "image_url", "last_frame")?);
        }
        for asset in &request.references {
            content.push(reference_item(asset, provider)?);
        }
        if let Some(draft_task) = request.native_raw.get("draft_task")
            && !draft_task.is_null()
        {
            content.push(json!({ "type": "draft_task", "draft_task": draft_task }));
        }

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("content".into(), Value::Array(content));
        if let Some(dur) = request.duration
            && let Some(num) = json_number_f64(dur.as_secs_f64())
        {
            body.insert("duration".into(), num);
        }
        if let Some(aspect) = &request.aspect {
            let ratio = if aspect == "auto" {
                "adaptive"
            } else {
                aspect.as_str()
            };
            body.insert("ratio".into(), Value::String(ratio.to_owned()));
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
            if k == "draft_task" {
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
            let (_output, decoded): (_, SeedanceStartDoc) = ROUTE.decode_json(response).await?;
            Ok(StartedToken {
                token: decoded.id,
                status: GenerationStatus::running(),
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
            let (output, decoded): (_, SeedanceTaskDoc) = ROUTE.decode_json(response).await?;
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
            let (output, task): (_, SeedanceTaskDoc) = ROUTE.decode_json(response).await?;
            let status = map_job_status(&output, &task)?;
            if !status.is_completed() {
                return Err(output.unfinished(status, &context.token, None));
            }
            let Some(video_url) = task.content.as_ref().and_then(|c| c.video_url.as_deref()) else {
                return Err(output.invalid(format!("{} completed without a video URL", ROUTE.name)));
            };

            let media_type = if task.output_format.as_deref() == Some("mov") {
                "video/quicktime"
            } else {
                "video/mp4"
            };
            let mut video = match task.updated_at {
                Some(updated_secs) => {
                    let retention_ms = OUTPUT_RETENTION.as_millis() as u64;
                    let expires_at_ms = updated_secs
                        .saturating_mul(1000)
                        .saturating_add(retention_ms);
                    MediaAsset::url_opt(video_url, Some(media_type), Some(expires_at_ms))
                }
                None => context.expiring_url(video_url, OUTPUT_RETENTION, Some(media_type)),
            };
            if let Some(dur) = derive_duration_seconds(&task) {
                video = video.with_info(MediaInfo {
                    duration_seconds: Some(dur),
                    ..MediaInfo::default()
                });
            }

            let usage = task
                .usage
                .as_ref()
                .and_then(|u| u.completion_tokens)
                .map(|ct| Usage {
                    output_tokens: Some(ct),
                    total_tokens: task.usage.as_ref().and_then(|u| u.total_tokens),
                    video: video_token_flow(None, Some(ct)),
                    ..Usage::default()
                });

            let mut meta = Map::new();
            meta.insert("taskId".into(), Value::String(context.token));
            if let Some(v) = task.model {
                meta.insert("model".into(), Value::String(v));
            }
            if let Some(v) = task.seed {
                meta.insert("seed".into(), json!(v));
            }
            if let Some(v) = task.ratio {
                meta.insert("ratio".into(), Value::String(v));
            }
            if let Some(v) = task.resolution {
                meta.insert("resolution".into(), Value::String(v));
            }
            if let Some(v) = task.duration
                && let Some(num) = json_number_f64(v)
            {
                meta.insert("duration".into(), num);
            }
            if let Some(v) = task.frames {
                meta.insert("frames".into(), json!(v));
            }
            if let Some(v) = task.framespersecond
                && let Some(num) = json_number_f64(v)
            {
                meta.insert("framesPerSecond".into(), num);
            }
            if let Some(v) = task.generate_audio {
                meta.insert("generateAudio".into(), Value::Bool(v));
            }
            if let Some(v) = task.output_format {
                meta.insert("outputFormat".into(), Value::String(v));
            }
            if let Some(v) = task.draft {
                meta.insert("draft".into(), Value::Bool(v));
            }
            if let Some(v) = task.service_tier {
                meta.insert("serviceTier".into(), Value::String(v));
            }
            if let Some(v) = task.content.and_then(|c| c.last_frame_url) {
                meta.insert("lastFrameUrl".into(), Value::String(v));
            }

            let mut native = NativeMetadata::new();
            native.insert(context.model.provider().as_str().to_owned(), meta);

            Ok(VideoResponse {
                videos: vec![video],
                usage,
                native: Some(native),
            })
        })
    }

    fn cancel_request(&self, token: &str) -> Option<(&'static str, String)> {
        Some(("DELETE", format!("{PATH}/{}", encode_uri_component(token))))
    }
}

#[derive(Debug, Deserialize)]
struct SeedanceStartDoc {
    id: String,
}

#[derive(Debug, Deserialize)]
struct SeedanceTaskDoc {
    model: Option<String>,
    status: String,
    content: Option<SeedanceTaskContent>,
    error: Option<SeedanceTaskError>,
    usage: Option<SeedanceTaskUsage>,
    updated_at: Option<u64>,
    seed: Option<i64>,
    resolution: Option<String>,
    ratio: Option<String>,
    duration: Option<f64>,
    frames: Option<u64>,
    framespersecond: Option<f64>,
    generate_audio: Option<bool>,
    output_format: Option<String>,
    draft: Option<bool>,
    service_tier: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SeedanceTaskContent {
    video_url: Option<String>,
    last_frame_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SeedanceTaskError {
    code: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SeedanceTaskUsage {
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
}
