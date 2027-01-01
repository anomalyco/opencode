//! OpenRouter Video protocol (`/videos`, `/videos/{id}`).
//!
//! Mirrors `packages/ai/src/protocols/openrouter-video.ts`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::Result;
use crate::generation::GenerationStatus;
use crate::media::protocol::{
    DecodeContext, FailureKind, MediaBody, MediaIdentity, MediaProtocolKind, PollContext,
    StartedToken, StatusState, TextOutput, VideoRouteProtocol, charged, encode_uri_component,
    media_reference,
};
use crate::media::video::{VideoRequest, VideoResponse};
use crate::protocols::shared::json_number_f64;
use crate::schema::events::Usage;
use crate::schema::media::{MediaAsset, MediaKind, MediaSource};
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/videos";

const ROUTE: MediaIdentity =
    MediaIdentity::new("openrouter-video", "OpenRouter Video", "openrouter");

const STATUS_TABLE: &[(&str, StatusState)] = &[
    ("pending", StatusState::Running),
    ("in_progress", StatusState::Running),
    ("completed", StatusState::Completed),
    ("failed", StatusState::Failed),
    ("cancelled", StatusState::Cancelled),
    ("expired", StatusState::Expired),
];

/// Typed native options for OpenRouter Video.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OpenRouterVideoOptions {
    /// Canonical provider identifier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<Value>,
    /// Previous job ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_job_id: Option<String>,
    /// Best-effort deterministic sampling seed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// Callback URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_url: Option<String>,
    /// User.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Session ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl OpenRouterVideoOptions {
    /// Create a new `OpenRouterVideoOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set provider.
    pub fn provider(mut self, provider: Value) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Set previous job id.
    pub fn previous_job_id(mut self, previous_job_id: impl Into<String>) -> Self {
        self.previous_job_id = Some(previous_job_id.into());
        self
    }

    /// Set seed.
    pub fn seed(mut self, seed: i64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Set size.
    pub fn size(mut self, size: impl Into<String>) -> Self {
        self.size = Some(size.into());
        self
    }

    /// Set callback url.
    pub fn callback_url(mut self, callback_url: impl Into<String>) -> Self {
        self.callback_url = Some(callback_url.into());
        self
    }

    /// Set user.
    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }

    /// Set session id.
    pub fn session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }
}

impl From<OpenRouterVideoOptions> for NativeMap {
    fn from(options: OpenRouterVideoOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct OpenRouterVideoProtocol;

pub fn api() -> Api {
    Api::video("openrouter-video", Arc::new(OpenRouterVideoProtocol))
}

fn normalize_resolution(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_digit() && bytes[1] == b'k' {
        value.to_ascii_uppercase()
    } else {
        value.to_owned()
    }
}

fn image_part(asset: &MediaAsset, frame_type: &str) -> Result<Value> {
    let r = media_reference(asset, None, ROUTE.name)?;
    Ok(json!({
        "type": "image_url",
        "image_url": { "url": r.value() },
        "frame_type": frame_type,
    }))
}

fn reference_part(asset: &MediaAsset) -> Result<Value> {
    let kind = asset.kind();
    if matches!(kind, MediaKind::Video | MediaKind::Audio)
        && !matches!(asset.source, MediaSource::Url { .. })
    {
        let kind_name = if kind == MediaKind::Video {
            "video"
        } else {
            "audio"
        };
        return Err(ROUTE.unsupported(
            "video.references",
            format!(
                "{} only takes reference {kind_name} as http(s) URLs",
                ROUTE.name
            ),
        ));
    }
    let r = media_reference(asset, None, ROUTE.name)?;
    let field = match kind {
        MediaKind::Video => "video_url",
        MediaKind::Audio => "audio_url",
        _ => "image_url",
    };
    Ok(json!({
        "type": field,
        field: { "url": r.value() },
    }))
}

fn map_failed(output: &TextOutput, error: Option<&str>) -> crate::error::AiError {
    let suffix = error
        .filter(|e| !e.is_empty())
        .map(|e| format!(": {e}"))
        .unwrap_or_default();
    let msg = format!("{} generation failed{suffix}", ROUTE.name);
    if let Some(e) = error {
        let lower = e.to_ascii_lowercase();
        if lower.contains("content policy") || lower.contains("moderat") {
            return output.content_policy(msg);
        }
    }
    output.failed(msg, FailureKind::Provider)
}

impl VideoRouteProtocol for OpenRouterVideoProtocol {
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
        let mut frames = Vec::new();
        if let Some(start) = &request.start {
            frames.push(image_part(start, "first_frame")?);
        }
        if let Some(end) = &request.end {
            frames.push(image_part(end, "last_frame")?);
        }
        let mut input_refs = Vec::with_capacity(request.references.len());
        for asset in &request.references {
            input_refs.push(reference_part(asset)?);
        }

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("prompt".into(), Value::String(request.prompt.clone()));
        if !frames.is_empty() {
            body.insert("frame_images".into(), Value::Array(frames));
        }
        if !input_refs.is_empty() {
            body.insert("input_references".into(), Value::Array(input_refs));
        }
        if let Some(dur) = request.duration
            && let Some(num) = json_number_f64(dur.as_secs_f64())
        {
            body.insert("duration".into(), num);
        }
        if let Some(aspect) = &request.aspect
            && aspect != "auto"
        {
            body.insert(
                "aspect_ratio".into(),
                Value::String(aspect.as_str().to_owned()),
            );
        }
        if let Some(res) = &request.resolution {
            body.insert(
                "resolution".into(),
                Value::String(normalize_resolution(res.as_str())),
            );
        }
        if let Some(sound) = request.sound {
            body.insert("generate_audio".into(), Value::Bool(sound));
        }

        let mut native_out = Map::new();
        for (k, v) in &request.native_raw {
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
            let (output, decoded): (_, OpenRouterStartDoc) = ROUTE.decode_json(response).await?;
            let raw_status = decoded.status.as_deref().unwrap_or("pending");
            let status = if STATUS_TABLE.iter().any(|(k, _)| *k == raw_status) {
                output.map_status(STATUS_TABLE, raw_status, || map_failed(&output, None))?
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
            let (output, decoded): (_, OpenRouterJobDoc) = ROUTE.decode_json(response).await?;
            output.map_status(STATUS_TABLE, &decoded.status, || {
                map_failed(&output, decoded.error.as_deref())
            })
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
            let (output, decoded): (_, OpenRouterJobDoc) = ROUTE.decode_json(response).await?;
            let status = output.map_status(STATUS_TABLE, &decoded.status, || {
                map_failed(&output, decoded.error.as_deref())
            })?;
            if !status.is_completed() {
                let detail = decoded.error.as_deref().filter(|s| !s.is_empty());
                return Err(output.unfinished(status, &context.token, detail));
            }
            let urls = decoded.unsigned_urls.unwrap_or_default();
            if urls.is_empty() {
                return Err(output.invalid(format!("{} completed without a video URL", ROUTE.name)));
            }
            let expires_at_ms = decoded.expires_at.map(|secs| secs.saturating_mul(1000));
            let mut videos = Vec::with_capacity(urls.len());
            for url in urls {
                let creds = context.credentials(&url).await?;
                let asset = MediaAsset::url_opt(url, Some("video/mp4"), expires_at_ms)
                    .with_download_headers(creds.headers)
                    .with_download_middlewares(creds.middlewares);
                videos.push(asset);
            }

            let cost = decoded.usage.as_ref().and_then(|u| u.cost);
            let usage = cost.map(|usd| Usage {
                cost: Some(charged(usd)),
                ..Usage::default()
            });

            let mut or_meta = Map::new();
            or_meta.insert("id".into(), Value::String(context.token));
            if let Some(gid) = decoded.generation_id {
                or_meta.insert("generationId".into(), Value::String(gid));
            }
            if let Some(c) = cost {
                or_meta.insert("cost".into(), json!(c));
            }
            if let Some(byok) = decoded.usage.as_ref().and_then(|u| u.is_byok) {
                or_meta.insert("isByok".into(), Value::Bool(byok));
            }
            let mut native = NativeMetadata::new();
            native.insert("openrouter".into(), or_meta);

            Ok(VideoResponse {
                videos,
                usage,
                native: Some(native),
            })
        })
    }
}

#[derive(Debug, Deserialize)]
struct OpenRouterStartDoc {
    id: String,
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenRouterJobDoc {
    generation_id: Option<String>,
    status: String,
    unsigned_urls: Option<Vec<String>>,
    expires_at: Option<u64>,
    error: Option<String>,
    usage: Option<OpenRouterJobUsage>,
}

#[derive(Debug, Deserialize)]
struct OpenRouterJobUsage {
    cost: Option<f64>,
    is_byok: Option<bool>,
}
