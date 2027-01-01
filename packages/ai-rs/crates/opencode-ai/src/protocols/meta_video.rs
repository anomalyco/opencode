//! Meta Video protocol (Muse Video, `/videos`, `/videos/{id}`, `/videos/{id}/content`).
//!
//! Mirrors `packages/ai/src/protocols/meta-video.ts`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::Api;
use crate::error::Result;
use crate::generation::GenerationStatus;
use crate::media::protocol::{
    DecodeContext, FailureKind, MediaBody, MediaIdentity, MediaProtocolKind, MediaReference,
    PollContext, StartedToken, StatusState, TextOutput, VideoRouteProtocol, charged,
    encode_uri_component, map_failure, media_reference,
};
use crate::media::video::{VideoRequest, VideoResponse};
use crate::protocols::shared::json_number_f64;
use crate::schema::events::{ImageMeter, Usage, UsageFlow, VideoMeter};
use crate::schema::media::{MediaAsset, MediaInfo, MediaKind};
use crate::schema::options::{NativeMap, NativeMetadata, Resolution, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/videos";

const ROUTE: MediaIdentity = MediaIdentity::new("meta-video", "Meta Video", "meta");

const STATUS_TABLE: &[(&str, StatusState)] = &[
    ("queued", StatusState::Running),
    ("in_progress", StatusState::Running),
    ("completed", StatusState::Completed),
    ("failed", StatusState::Failed),
];

const FAILURES: &[(&str, FailureKind)] = &[
    ("content_policy_violation", FailureKind::ContentFilter),
    ("invalid_request", FailureKind::InvalidRequest),
];

/// Meta keeps a finished video for 30 days after the job ends.
const RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// Typed native options for Meta Video.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MetaVideoOptions {
    /// Clip to continue from its last frame: `{ "video_url" }`, `{ "file_id" }` or, for a finished
    /// Muse Video job, `{ "video_id" }`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_video: Option<Value>,
    /// Stable, privacy-preserving ID of the end user behind the request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety_identifier: Option<String>,
    /// Moderation level (`low` or `auto`) on models enabled for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moderation: Option<String>,
}

impl MetaVideoOptions {
    /// Create a new `MetaVideoOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set previous video.
    pub fn previous_video(mut self, previous_video: Value) -> Self {
        self.previous_video = Some(previous_video);
        self
    }

    /// Set safety identifier.
    pub fn safety_identifier(mut self, safety_identifier: impl Into<String>) -> Self {
        self.safety_identifier = Some(safety_identifier.into());
        self
    }

    /// Set moderation.
    pub fn moderation(mut self, moderation: impl Into<String>) -> Self {
        self.moderation = Some(moderation.into());
        self
    }
}

impl From<MetaVideoOptions> for NativeMap {
    fn from(options: MetaVideoOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct MetaVideoProtocol;

pub fn api() -> Api {
    Api::video("meta-video", Arc::new(MetaVideoProtocol))
}

/// A Meta reference is a Files API `file_id`, except a finished Muse Video job (`video_...`), which is a `video_id`.
fn input(asset: &MediaAsset) -> Result<Value> {
    let kind = match asset.kind() {
        MediaKind::Video => "video",
        MediaKind::Audio => "audio",
        _ => "image",
    };
    let mut item = Map::new();
    match media_reference(asset, Some(ROUTE.provider), ROUTE.name)? {
        MediaReference::Ref(id) if kind == "video" && id.starts_with("video_") => {
            item.insert("video_id".into(), Value::String(id));
        }
        MediaReference::Ref(id) => {
            item.insert("file_id".into(), Value::String(id));
        }
        MediaReference::DataUrl(url) | MediaReference::Url(url) => {
            item.insert(format!("{kind}_url"), Value::String(url));
        }
    }
    Ok(Value::Object(item))
}

fn map_job_status(output: &TextOutput, job: &MetaJob) -> Result<GenerationStatus> {
    output.map_status(STATUS_TABLE, &job.status, || {
        let code = job.error.as_ref().and_then(|e| e.code.as_deref());
        let message = job.error.as_ref().and_then(|e| e.message.as_deref());
        let code_part = code.map(|c| format!(" ({c})")).unwrap_or_default();
        let message_part = message.map(|m| format!(": {m}")).unwrap_or_default();
        output.failed(
            format!("{} generation failed{code_part}{message_part}", ROUTE.name),
            map_failure(FAILURES, code),
        )
    })
}

/// Meta meters seconds of video in and out and the input images, reporting zero for inputs a request didn't use;
/// OpenCode's inference reports the USD it charged as `cost` instead.
fn parse_usage(raw: &Map<String, Value>) -> Option<Usage> {
    let positive = |key: &str| raw.get(key).and_then(Value::as_f64).filter(|v| *v > 0.0);
    let input_seconds = positive("input_video_seconds");
    let output_seconds = positive("output_video_seconds");
    let images = raw
        .get("input_images")
        .and_then(Value::as_u64)
        .filter(|v| *v > 0);
    let cost = raw
        .get("cost")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0);
    if input_seconds.is_none() && output_seconds.is_none() && images.is_none() && cost.is_none() {
        return None;
    }
    let meter = |seconds: Option<f64>| {
        seconds.map(|seconds| VideoMeter {
            seconds: Some(seconds),
            tokens: None,
        })
    };
    Some(Usage {
        video: (input_seconds.is_some() || output_seconds.is_some()).then(|| UsageFlow {
            input: meter(input_seconds),
            output: meter(output_seconds),
        }),
        image: images.map(|count| UsageFlow {
            input: Some(ImageMeter {
                images: Some(count),
                ..ImageMeter::default()
            }),
            output: None,
        }),
        cost: cost.map(charged),
        ..Usage::default()
    })
}

fn parse_size(size: &str) -> Option<(u32, u32)> {
    let (width, height) = size.split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

impl VideoRouteProtocol for MetaVideoProtocol {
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
        if request.end.is_some() {
            return Err(ROUTE.unsupported(
                "video.end",
                format!(
                    "{} has no last-frame input; describe the ending instead",
                    ROUTE.name
                ),
            ));
        }
        if request.sound == Some(false) {
            return Err(ROUTE.unsupported(
                "video.sound",
                format!("{} always generates a soundtrack", ROUTE.name),
            ));
        }
        let of_kind = |pick: fn(MediaKind) -> bool| -> Result<Vec<Value>> {
            request
                .references
                .iter()
                .filter(|asset| pick(asset.kind()))
                .map(input)
                .collect()
        };
        // Meta has no first-frame field: the start image leads the reference images, as `@Image1`.
        let images = request
            .start
            .iter()
            .map(input)
            .chain(
                of_kind(|kind| !matches!(kind, MediaKind::Video | MediaKind::Audio))?
                    .into_iter()
                    .map(Ok),
            )
            .collect::<Result<Vec<_>>>()?;
        let videos = of_kind(|kind| kind == MediaKind::Video)?;
        let audios = of_kind(|kind| kind == MediaKind::Audio)?;

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("prompt".into(), Value::String(request.prompt.clone()));
        for (field, items) in [
            ("reference_images", images),
            ("reference_videos", videos),
            ("reference_audios", audios),
        ] {
            if !items.is_empty() {
                body.insert(field.into(), Value::Array(items));
            }
        }
        if let Some(num) = request
            .duration
            .and_then(|dur| json_number_f64(dur.as_secs_f64()))
        {
            body.insert("duration".into(), num);
        }
        if let Some(aspect) = &request.aspect {
            body.insert("ratio".into(), Value::String(aspect.as_str().to_owned()));
        }
        if let Some(res) = &request.resolution {
            let value = match res {
                Resolution::K4 => "4k",
                _ => res.as_str(),
            };
            body.insert("resolution".into(), Value::String(value.to_owned()));
        }

        let native_out: Map<String, Value> = request
            .native_raw
            .iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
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
            let (output, decoded): (_, MetaStartDoc) = ROUTE.decode_json(response).await?;
            let raw_status = decoded.status.as_deref().unwrap_or("queued");
            let status = if STATUS_TABLE.iter().any(|(k, _)| *k == raw_status) {
                output.map_status(STATUS_TABLE, raw_status, || {
                    output.failed(
                        format!("{} generation failed", ROUTE.name),
                        FailureKind::Provider,
                    )
                })?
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
            let (output, decoded): (_, MetaJob) = ROUTE.decode_json(response).await?;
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
            let (output, job): (_, MetaJob) = ROUTE.decode_json(response).await?;
            let status = map_job_status(&output, &job)?;
            if !status.is_completed() {
                let detail = job.error.as_ref().and_then(|e| e.message.as_deref());
                return Err(output.unfinished(status, &context.token, detail));
            }
            // The content endpoint answers the MP4 itself and only with the API key.
            let url = context.url(&format!(
                "{PATH}/{}/content",
                encode_uri_component(&context.token)
            ))?;
            let creds = context.credentials(&url).await?;
            let size = job.size.as_deref().and_then(parse_size);
            let seconds = match &job.seconds {
                Some(Value::String(s)) => s.parse::<f64>().ok(),
                Some(Value::Number(n)) => n.as_f64(),
                _ => None,
            }
            .filter(|s| s.is_finite());
            let expires_at_ms = job
                .completed_at
                .map(|secs| secs.saturating_mul(1000).saturating_add(RETENTION_MS));
            let mut asset = MediaAsset::url_opt(url, Some("video/mp4"), expires_at_ms)
                .with_download_headers(creds.headers)
                .with_download_middlewares(creds.middlewares);
            if size.is_some() || seconds.is_some() {
                asset = asset.with_info(MediaInfo {
                    width: size.map(|(w, _)| w),
                    height: size.map(|(_, h)| h),
                    duration_seconds: seconds,
                    ..MediaInfo::default()
                });
            }

            let usage_map = job.usage.as_ref().and_then(Value::as_object);
            let mut meta = Map::new();
            meta.insert("id".into(), Value::String(context.token));
            if let Some(model) = job.model {
                meta.insert("model".into(), Value::String(model));
            }
            if let Some(size) = job.size {
                meta.insert("size".into(), Value::String(size));
            }
            if let Some(num) = seconds.and_then(json_number_f64) {
                meta.insert("seconds".into(), num);
            }
            if let Some(u) = usage_map {
                meta.insert("usage".into(), Value::Object(u.clone()));
            }
            let mut native = NativeMetadata::new();
            native.insert("meta".into(), meta);

            Ok(VideoResponse {
                videos: vec![asset],
                usage: usage_map.and_then(parse_usage),
                native: Some(native),
            })
        })
    }
}

#[derive(Debug, Deserialize)]
struct MetaStartDoc {
    id: String,
    status: Option<String>,
}

/// OpenCode's inference serves the same job without `model`, `size` or `seconds`, and with its own billing in `usage`.
#[derive(Debug, Deserialize)]
struct MetaJob {
    status: String,
    model: Option<String>,
    size: Option<String>,
    seconds: Option<Value>,
    completed_at: Option<u64>,
    error: Option<MetaJobError>,
    usage: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct MetaJobError {
    code: Option<String>,
    message: Option<String>,
}
