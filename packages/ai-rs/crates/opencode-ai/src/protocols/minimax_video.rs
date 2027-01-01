//! MiniMax Video (H3 v2) protocol (`/v2/video_generation`, `/v2/query/video_generation/{id}`).
//!
//! Mirrors `packages/ai/src/protocols/minimax-video.ts`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::Result;
use crate::generation::GenerationStatus;
use crate::media::protocol::{
    DecodeContext, FailureKind, MediaBody, MediaIdentity, MediaProtocolKind, MediaReference,
    PollContext, StartedToken, StatusState, TextOutput, VideoRouteProtocol, encode_uri_component,
    map_failure, media_reference,
};
use crate::media::video::{VideoRequest, VideoResponse};
use crate::protocols::shared::json_number_f64;
use crate::provider::Model;
use crate::schema::events::{ImageMeter, Usage, UsageFlow, VideoMeter};
use crate::schema::media::{MediaAsset, MediaInfo, MediaKind};
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const DEFAULT_BASE_URL: &str = "https://api.minimax.io";
pub const PATH: &str = "/v2/video_generation";
pub const STATUS_PATH: &str = "/v2/query/video_generation";

const ROUTE: MediaIdentity = MediaIdentity::new("minimax-video", "MiniMax Video", "minimax");

const STATUS_TABLE: &[(&str, StatusState)] = &[
    ("queued", StatusState::Running),
    ("running", StatusState::Running),
    ("succeeded", StatusState::Completed),
    ("failed", StatusState::Failed),
    ("cancelled", StatusState::Cancelled),
    ("expired", StatusState::Expired),
];

const FAILURES: &[(&str, FailureKind)] = &[
    ("1002", FailureKind::RateLimit),
    ("1004", FailureKind::Authentication),
    ("1026", FailureKind::ContentFilter),
    ("1027", FailureKind::ContentFilter),
    ("1039", FailureKind::RateLimit),
    ("2013", FailureKind::InvalidRequest),
    ("2049", FailureKind::Authentication),
];
const INSUFFICIENT_BALANCE: i64 = 1008;

/// Typed native options for MiniMax Video.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MiniMaxVideoOptions {
    /// MiniMax `extra` wire configuration object.
    #[serde(rename = "extra", skip_serializing_if = "Option::is_none")]
    pub extra_config: Option<Value>,
    /// Response format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    /// Callback URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_url: Option<String>,
}

impl MiniMaxVideoOptions {
    /// Create a new `MiniMaxVideoOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set extra config.
    pub fn extra_config(mut self, extra_config: Value) -> Self {
        self.extra_config = Some(extra_config);
        self
    }

    /// Set response format.
    pub fn response_format(mut self, response_format: impl Into<String>) -> Self {
        self.response_format = Some(response_format.into());
        self
    }

    /// Set callback url.
    pub fn callback_url(mut self, callback_url: impl Into<String>) -> Self {
        self.callback_url = Some(callback_url.into());
        self
    }
}

impl From<MiniMaxVideoOptions> for NativeMap {
    fn from(options: MiniMaxVideoOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct MiniMaxVideoProtocol {
    strip_v1: bool,
}

pub fn api() -> Api {
    Api::video(
        "minimax-video",
        Arc::new(MiniMaxVideoProtocol { strip_v1: false }),
    )
}

/// MiniMax-hosted variant that strips a trailing `/v1` from shared `MiniMax` base URLs
/// (including post-build `MiniMax::base_url` overrides) before appending `/v2/*` paths.
#[cfg(feature = "minimax")]
pub(crate) fn api_stripping_v1() -> Api {
    Api::video(
        "minimax-video",
        Arc::new(MiniMaxVideoProtocol { strip_v1: true }),
    )
}

/// Strip a trailing `/v1` version prefix so shared MiniMax `base_url`s work with `/v2/*` paths.
pub fn normalize_video_base_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_owned()
}

fn content_item(asset: &MediaAsset, role: &str) -> Result<Value> {
    let url = match media_reference(asset, Some(ROUTE.provider), ROUTE.name)? {
        MediaReference::Ref(id) => format!("mm_file://{id}"),
        MediaReference::DataUrl(u) | MediaReference::Url(u) => u,
    };
    let field = match asset.kind() {
        MediaKind::Video => "video_url",
        MediaKind::Audio => "audio_url",
        _ => "image_url",
    };
    Ok(json!({
        "type": field,
        field: { "url": url },
        "role": role,
    }))
}

fn reference_item(asset: &MediaAsset) -> Result<Value> {
    let role = match asset.kind() {
        MediaKind::Video => "reference_video",
        MediaKind::Audio => "reference_audio",
        _ => "reference_image",
    };
    content_item(asset, role)
}

fn error_code_str(code: &Option<Value>) -> Option<String> {
    match code.as_ref()? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn map_job_status(output: &TextOutput, task: &MiniMaxTask) -> Result<GenerationStatus> {
    let Some(raw_status) = task.status.as_deref() else {
        return Err(output.invalid(format!("{} returned a task without a status", ROUTE.name)));
    };
    output.map_status(STATUS_TABLE, raw_status, || {
        let code = task.error.as_ref().and_then(|e| error_code_str(&e.code));
        let detail = task.error.as_ref().and_then(|e| e.message.as_deref());
        let code_part = code
            .as_deref()
            .map(|c| format!(" ({c})"))
            .unwrap_or_default();
        let detail_part = detail.map(|m| format!(": {m}")).unwrap_or_default();
        let message = format!("{} generation failed{code_part}{detail_part}", ROUTE.name);
        if code.as_deref().and_then(|c| c.parse::<i64>().ok()) == Some(INSUFFICIENT_BALANCE) {
            return output.quota_exceeded(message);
        }
        output.failed(message, map_failure(FAILURES, code.as_deref()))
    })
}

fn parse_usage(raw: &Map<String, Value>) -> Option<Usage> {
    let positive_f64 = |key: &str| raw.get(key).and_then(Value::as_f64).filter(|v| *v > 0.0);
    let positive_u64 = |key: &str| raw.get(key).and_then(Value::as_u64).filter(|v| *v > 0);
    let opt_u64 = |key: &str| raw.get(key).and_then(Value::as_u64);

    let prompt_tokens = opt_u64("prompt_tokens");
    let completion_tokens = opt_u64("completion_tokens");
    let total_tokens = opt_u64("total_tokens");
    let input_seconds = positive_f64("input_seconds");
    let output_seconds = positive_f64("output_seconds");
    let video_tokens = positive_u64("completion_tokens");
    let images = positive_u64("input_image_count");

    if prompt_tokens.is_none()
        && completion_tokens.is_none()
        && total_tokens.is_none()
        && input_seconds.is_none()
        && output_seconds.is_none()
        && images.is_none()
    {
        return None;
    }

    let video = if input_seconds.is_none() && output_seconds.is_none() && video_tokens.is_none() {
        None
    } else {
        Some(UsageFlow {
            input: input_seconds.map(|seconds| VideoMeter {
                seconds: Some(seconds),
                tokens: None,
            }),
            output: if output_seconds.is_none() && video_tokens.is_none() {
                None
            } else {
                Some(VideoMeter {
                    seconds: output_seconds,
                    tokens: video_tokens,
                })
            },
        })
    };

    let image = images.map(|count| UsageFlow {
        input: Some(ImageMeter {
            images: Some(count),
            ..ImageMeter::default()
        }),
        output: None,
    });

    Some(Usage {
        input_tokens: prompt_tokens,
        output_tokens: completion_tokens,
        total_tokens,
        video,
        image,
        ..Usage::default()
    })
}

impl VideoRouteProtocol for MiniMaxVideoProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Queued
    }

    fn base_url_for(&self, model: &Model) -> Option<String> {
        if self.strip_v1 {
            model.base_url().map(normalize_video_base_url)
        } else {
            model.base_url().map(str::to_owned)
        }
    }

    fn start_path(&self, _request: &VideoRequest) -> String {
        PATH.to_owned()
    }

    fn encode_start(&self, request: &VideoRequest) -> Result<MediaBody> {
        let mut content = vec![json!({ "type": "text", "text": request.prompt })];
        if let Some(start) = &request.start {
            content.push(content_item(start, "first_frame")?);
        }
        if let Some(end) = &request.end {
            content.push(content_item(end, "last_frame")?);
        }
        for asset in &request.references {
            content.push(reference_item(asset)?);
        }

        let ratio = if content.len() == 1
            && (request.aspect.is_none()
                || request.aspect.as_ref().map(|a| a.as_str()) == Some("auto"))
        {
            Some("16:9".to_owned())
        } else if request.aspect.as_ref().map(|a| a.as_str()) == Some("auto") {
            Some("adaptive".to_owned())
        } else {
            request.aspect.as_ref().map(|a| a.as_str().to_owned())
        };

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("content".into(), Value::Array(content));
        if let Some(res) = &request.resolution {
            body.insert(
                "resolution".into(),
                Value::String(res.as_str().to_ascii_uppercase()),
            );
        }
        if let Some(dur) = request.duration
            && let Some(num) = json_number_f64(dur.as_secs_f64())
        {
            body.insert("duration".into(), num);
        }
        if let Some(r) = ratio {
            body.insert("ratio".into(), Value::String(r));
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
            let (_output, decoded): (_, MiniMaxStartDoc) = ROUTE.decode_json(response).await?;
            Ok(StartedToken {
                token: decoded.task_id,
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
            let (output, decoded): (_, MiniMaxTaskEnvelope) = ROUTE.decode_json(response).await?;
            let task = decoded.task.as_ref().unwrap_or(&decoded.flat);
            map_job_status(&output, task)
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
            let (output, decoded): (_, MiniMaxTaskEnvelope) = ROUTE.decode_json(response).await?;
            let task = decoded.task.as_ref().unwrap_or(&decoded.flat);
            let status = map_job_status(&output, task)?;
            if !status.is_completed() {
                return Err(output.unfinished(status, &context.token, None));
            }
            let Some(url) = task.content.as_ref().and_then(|c| c.url.as_deref()) else {
                return Err(output.invalid(format!("{} completed without a video URL", ROUTE.name)));
            };

            let mut asset = MediaAsset::from_url(url).media_type("video/mp4");
            if let Some(dur) = task.duration {
                asset = asset.with_info(MediaInfo {
                    duration_seconds: Some(dur),
                    ..MediaInfo::default()
                });
            }

            let usage_map = task.usage.as_ref().and_then(Value::as_object);
            let usage = usage_map.and_then(parse_usage);

            let mut mm = Map::new();
            mm.insert("taskId".into(), Value::String(context.token));
            if let Some(m) = &task.model {
                mm.insert("model".into(), Value::String(m.clone()));
            }
            if let Some(r) = &task.resolution {
                mm.insert("resolution".into(), Value::String(r.clone()));
            }
            if let Some(ratio) = &task.ratio {
                mm.insert("ratio".into(), Value::String(ratio.clone()));
            }
            if let Some(u) = usage_map {
                mm.insert("usage".into(), Value::Object(u.clone()));
            }
            let mut native = NativeMetadata::new();
            native.insert("minimax".into(), mm);

            Ok(VideoResponse {
                videos: vec![asset],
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
struct MiniMaxStartDoc {
    task_id: String,
}

#[derive(Debug, Deserialize)]
struct MiniMaxTaskEnvelope {
    task: Option<MiniMaxTask>,
    #[serde(flatten)]
    flat: MiniMaxTask,
}

#[derive(Debug, Deserialize)]
struct MiniMaxTask {
    model: Option<String>,
    status: Option<String>,
    error: Option<MiniMaxTaskError>,
    content: Option<MiniMaxTaskContent>,
    resolution: Option<String>,
    duration: Option<f64>,
    ratio: Option<String>,
    usage: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct MiniMaxTaskError {
    code: Option<Value>,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MiniMaxTaskContent {
    url: Option<String>,
}
