//! Alibaba Cloud Model Studio (DashScope) async video-synthesis protocol
//! (`/api/v1/services/aigc/video-generation/video-synthesis`).
//!
//! Mirrors `packages/ai/src/protocols/alibaba-video.ts`.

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
    map_failure, media_reference,
};
use crate::media::video::{VideoRequest, VideoResponse};
use crate::protocols::shared::json_number_f64;
use crate::schema::events::{Usage, UsageFlow, VideoMeter};
use crate::schema::media::{MediaAsset, MediaInfo, MediaKind};
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/api/v1/services/aigc/video-generation/video-synthesis";
pub const TASK_PATH: &str = "/api/v1/tasks";
pub const ASYNC_HEADER: &str = "X-DashScope-Async";
const START_HEADERS: &[(&str, &str)] = &[(ASYNC_HEADER, "enable")];
const OUTPUT_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

const ROUTE: MediaIdentity = MediaIdentity::new("alibaba-video", "Alibaba Video", "alibaba");

const STATUS_TABLE: &[(&str, StatusState)] = &[
    ("PENDING", StatusState::Running),
    ("RUNNING", StatusState::Running),
    ("SUCCEEDED", StatusState::Completed),
    ("FAILED", StatusState::Failed),
    ("CANCELED", StatusState::Cancelled),
    // DashScope returns UNKNOWN once a task's 24-hour query window expires or when the task does not exist.
    ("UNKNOWN", StatusState::Expired),
];

const FAILURES: &[(&str, FailureKind)] = &[
    ("InvalidParameter", FailureKind::InvalidRequest),
    ("InvalidURL", FailureKind::InvalidRequest),
    ("InvalidFile", FailureKind::InvalidRequest),
    ("BadRequest", FailureKind::InvalidRequest),
    ("InvalidApiKey", FailureKind::Authentication),
    ("Unauthorized", FailureKind::Authentication),
    ("AccessDenied", FailureKind::Authentication),
    ("Throttling", FailureKind::RateLimit),
    ("RateLimit", FailureKind::RateLimit),
    ("QuotaExceeded", FailureKind::RateLimit),
];

/// Typed native options for Alibaba Video.
///
/// `negative_prompt` maps to `input.negative_prompt`; the remaining fields merge into `parameters`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct AlibabaVideoOptions {
    /// Best-effort deterministic sampling seed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Negative prompt describing content to avoid (sent as `input.negative_prompt`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub negative_prompt: Option<String>,
    /// Whether to enable prompt rewriting/extension (sent as `parameters.prompt_extend`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_extend: Option<bool>,
    /// Whether to add a watermark to the generated video.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watermark: Option<bool>,
    /// Whether the output video includes generated audio, overriding `VideoRequest::sound`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<bool>,
    /// Reference task mode (`"auto"`, `"reference"`, `"edit"`, `"extend"`, or provider-specific).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_task_type: Option<String>,
}

impl AlibabaVideoOptions {
    /// Create a new `AlibabaVideoOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set seed.
    pub fn seed(mut self, seed: i64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Set negative prompt.
    pub fn negative_prompt(mut self, negative_prompt: impl Into<String>) -> Self {
        self.negative_prompt = Some(negative_prompt.into());
        self
    }

    /// Set prompt extend.
    pub fn prompt_extend(mut self, prompt_extend: bool) -> Self {
        self.prompt_extend = Some(prompt_extend);
        self
    }

    /// Set watermark.
    pub fn watermark(mut self, watermark: bool) -> Self {
        self.watermark = Some(watermark);
        self
    }

    /// Set audio.
    pub fn audio(mut self, audio: bool) -> Self {
        self.audio = Some(audio);
        self
    }

    /// Set reference task type.
    pub fn reference_task_type(mut self, reference_task_type: impl Into<String>) -> Self {
        self.reference_task_type = Some(reference_task_type.into());
        self
    }
}

impl From<AlibabaVideoOptions> for NativeMap {
    fn from(options: AlibabaVideoOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct AlibabaVideoProtocol;

pub fn api() -> Api {
    Api::video("alibaba-video", Arc::new(AlibabaVideoProtocol))
}

fn is_moderated(code: &str) -> bool {
    code.starts_with("DataInspection")
        || code.starts_with("IPInfringement")
        || code.contains("SensitiveContent")
}

#[derive(Clone, Copy)]
enum InputShape {
    Media {
        video: &'static str,
        audio: Option<&'static str>,
    },
    AudioUrl,
    LegacyI2v,
    LegacyR2v,
}

#[derive(Clone, Copy)]
enum Sizing {
    ResolutionRatio,
    Resolution,
    Size,
}

#[derive(Clone, Copy)]
struct WireShape {
    input: InputShape,
    sizing: Sizing,
}

// Documented `parameters.size` values (`width*height`) for legacy Wan text-to-video and reference-to-video models
// (`wan2.6` and earlier). `wan2.6-t2v` and `wan2.6-r2v*` default to `1920*1080` (1080P, 16:9).
const LEGACY_SIZES: &[(&str, &str, &str)] = &[
    ("480P", "16:9", "832*480"),
    ("480P", "9:16", "480*832"),
    ("480P", "1:1", "624*624"),
    ("720P", "16:9", "1280*720"),
    ("720P", "9:16", "720*1280"),
    ("720P", "1:1", "960*960"),
    ("720P", "4:3", "1088*832"),
    ("720P", "3:4", "832*1088"),
    ("1080P", "16:9", "1920*1080"),
    ("1080P", "9:16", "1080*1920"),
    ("1080P", "1:1", "1440*1440"),
    ("1080P", "4:3", "1632*1248"),
    ("1080P", "3:4", "1248*1632"),
];

fn is_legacy_wan(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("wanx").or_else(|| id.strip_prefix("wan")) else {
        return false;
    };
    let major_end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let Ok(major) = rest[..major_end].parse::<u32>() else {
        return false;
    };
    let after_major = &rest[major_end..];
    let (minor, tail) = match after_major.strip_prefix('.') {
        Some(after_dot) => {
            let minor_end = after_dot
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(after_dot.len());
            match after_dot[..minor_end].parse::<u32>() {
                Ok(m) => (m, &after_dot[minor_end..]),
                Err(_) => return false,
            }
        }
        None => (0, after_major),
    };
    (tail.is_empty() || tail.starts_with('-') || tail.starts_with('.'))
        && (major < 2 || (major == 2 && minor < 7))
}

// Every DashScope video model shares `PATH` and `TASK_PATH`, but older families and edit/i2v models vary in `input`
// layout and `parameters` sizing. Unrecognized IDs default to the modern all-in-one `input.media` shape.
fn wire_shape(id: &str) -> WireShape {
    if is_legacy_wan(id) {
        if id.contains("-i2v") {
            return WireShape {
                input: InputShape::LegacyI2v,
                sizing: Sizing::Resolution,
            };
        }
        if id.contains("-r2v") {
            return WireShape {
                input: InputShape::LegacyR2v,
                sizing: Sizing::Size,
            };
        }
        return WireShape {
            input: InputShape::AudioUrl,
            sizing: Sizing::Size,
        };
    }
    if id.starts_with("wan2.7-i2v") {
        return WireShape {
            input: InputShape::Media {
                video: "first_clip",
                audio: Some("driving_audio"),
            },
            sizing: Sizing::Resolution,
        };
    }
    if id.starts_with("wan2.7-r2v") {
        return WireShape {
            input: InputShape::Media {
                video: "reference_video",
                audio: None,
            },
            sizing: Sizing::ResolutionRatio,
        };
    }
    if id.starts_with("wan2.7-t2v") {
        return WireShape {
            input: InputShape::AudioUrl,
            sizing: Sizing::ResolutionRatio,
        };
    }
    if id.contains("video-edit") || id.contains("videoedit") {
        return WireShape {
            input: InputShape::Media {
                video: "video",
                audio: Some("reference_audio"),
            },
            sizing: if id.starts_with("happyhorse-") {
                Sizing::Resolution
            } else {
                Sizing::ResolutionRatio
            },
        };
    }
    let sizing = if id.starts_with("happyhorse-") && id.contains("-i2v") {
        Sizing::Resolution
    } else {
        Sizing::ResolutionRatio
    };
    WireShape {
        input: InputShape::Media {
            video: "reference_video",
            audio: Some("reference_audio"),
        },
        sizing,
    }
}

fn explicit_dimensions(value: &str) -> Option<String> {
    let (w, h) = value.split_once(['*', 'x', 'X'])?;
    (!w.is_empty()
        && !h.is_empty()
        && w.bytes().all(|b| b.is_ascii_digit())
        && h.bytes().all(|b| b.is_ascii_digit()))
    .then(|| format!("{w}*{h}"))
}

fn media_url(asset: &MediaAsset) -> Result<String> {
    match media_reference(asset, None, ROUTE.name)? {
        MediaReference::DataUrl(u) | MediaReference::Url(u) | MediaReference::Ref(u) => Ok(u),
    }
}

fn media_item(asset: &MediaAsset, kind: &str) -> Result<Value> {
    Ok(json!({ "type": kind, "url": media_url(asset)? }))
}

fn encode_input_media(
    shape: InputShape,
    request: &VideoRequest,
    input: &mut Map<String, Value>,
) -> Result<()> {
    let id = request.model.id().as_str();
    match shape {
        InputShape::LegacyR2v => {
            if request.start.is_some() {
                return Err(ROUTE.unsupported(
                    "video.start",
                    format!("{id} does not support a start frame"),
                ));
            }
            if request.end.is_some() {
                return Err(
                    ROUTE.unsupported("video.end", format!("{id} does not support an end frame"))
                );
            }
            if request
                .references
                .iter()
                .any(|asset| asset.kind() == MediaKind::Audio)
            {
                return Err(ROUTE.unsupported(
                    "video.references",
                    format!("{id} only supports image and video references"),
                ));
            }
            if !request.references.is_empty() {
                let urls = request
                    .references
                    .iter()
                    .map(|asset| media_url(asset).map(Value::String))
                    .collect::<Result<Vec<_>>>()?;
                input.insert("reference_urls".into(), Value::Array(urls));
            }
        }
        InputShape::AudioUrl | InputShape::LegacyI2v => {
            if matches!(shape, InputShape::AudioUrl) && request.start.is_some() {
                return Err(ROUTE.unsupported(
                    "video.start",
                    format!("{id} does not support a start frame"),
                ));
            }
            if request.end.is_some() {
                return Err(
                    ROUTE.unsupported("video.end", format!("{id} does not support an end frame"))
                );
            }
            if request
                .references
                .iter()
                .any(|asset| asset.kind() != MediaKind::Audio)
            {
                return Err(ROUTE.unsupported(
                    "video.references",
                    format!("{id} only supports a single audio reference"),
                ));
            }
            if request.references.len() > 1 {
                return Err(ROUTE.unsupported(
                    "video.references",
                    format!("{id} supports at most one audio reference"),
                ));
            }
            if matches!(shape, InputShape::LegacyI2v)
                && let Some(start) = &request.start
            {
                input.insert("img_url".into(), Value::String(media_url(start)?));
            }
            if let Some(audio) = request.references.first() {
                input.insert("audio_url".into(), Value::String(media_url(audio)?));
            }
        }
        InputShape::Media { video, audio } => {
            let media: Vec<Value> = request
                .start
                .iter()
                .map(|asset| media_item(asset, "first_frame"))
                .chain(
                    request
                        .end
                        .iter()
                        .map(|asset| media_item(asset, "last_frame")),
                )
                .chain(request.references.iter().map(|asset| match asset.kind() {
                    MediaKind::Video => media_item(asset, video),
                    MediaKind::Audio => match audio {
                        Some(kind) => media_item(asset, kind),
                        None => Err(ROUTE.unsupported(
                            "video.references",
                            format!(
                                "{id} does not support standalone audio references; set reference_voice via http.body"
                            ),
                        )),
                    },
                    _ => media_item(asset, "reference_image"),
                }))
                .collect::<Result<_>>()?;
            if !media.is_empty() {
                input.insert("media".into(), Value::Array(media));
            }
        }
    }
    Ok(())
}

fn encode_sizing(
    sizing: Sizing,
    request: &VideoRequest,
    parameters: &mut Map<String, Value>,
) -> Result<()> {
    let ratio = request
        .aspect
        .as_ref()
        .filter(|aspect| *aspect != "auto")
        .map(|aspect| aspect.as_str());
    match sizing {
        Sizing::Resolution | Sizing::ResolutionRatio => {
            if let Some(res) = &request.resolution {
                // DashScope spells resolution tiers in uppercase (`480P`, `720P`, `1080P`, `4K`).
                parameters.insert(
                    "resolution".into(),
                    Value::String(res.as_str().to_ascii_uppercase()),
                );
            }
            // Omit `ratio` for `auto`: `happywan*` and `wan3.0-video*` default to `adaptive`, while
            // `happyhorse-*` and `wan2.7-*` do not accept `adaptive`.
            if matches!(sizing, Sizing::ResolutionRatio)
                && let Some(ratio) = ratio
            {
                parameters.insert("ratio".into(), Value::String(ratio.to_owned()));
            }
        }
        Sizing::Size => {
            let res = request.resolution.as_ref().map(|r| r.as_str());
            if res.is_none() && ratio.is_none() {
                return Ok(());
            }
            if let Some(size) = res.and_then(explicit_dimensions) {
                parameters.insert("size".into(), Value::String(size));
                return Ok(());
            }
            let tier = res.map_or_else(|| "1080P".to_owned(), str::to_ascii_uppercase);
            let target_ratio = ratio.unwrap_or("16:9");
            let Some((_, _, size)) = LEGACY_SIZES
                .iter()
                .find(|(t, r, _)| *t == tier && *r == target_ratio)
            else {
                return Err(ROUTE.unsupported(
                    "media.resolution",
                    format!(
                        "{} has no legacy size for {tier} at {target_ratio}",
                        ROUTE.name
                    ),
                ));
            };
            parameters.insert("size".into(), Value::String((*size).to_owned()));
        }
    }
    Ok(())
}

fn normalize_parameters(native: &NativeMap) -> Map<String, Value> {
    let aliases = [
        ("promptExtend", "prompt_extend"),
        ("referenceTaskType", "reference_task_type"),
    ];
    let mut out = Map::new();
    for (camel, snake) in aliases {
        if let Some(v) = native.get(camel)
            && !v.is_null()
        {
            out.insert(snake.into(), v.clone());
        }
    }
    for (k, v) in native {
        if k == "negativePrompt" || aliases.iter().any(|(c, _)| *c == k.as_str()) {
            continue;
        }
        if !v.is_null() {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn positive(value: Option<f64>) -> Option<f64> {
    value.filter(|v| *v > 0.0)
}

// Prefer `output_video_duration` over `duration` so reference/edit tasks do not double-count `input_video_duration`.
fn output_duration(usage: Option<&AlibabaTaskUsage>) -> Option<f64> {
    let usage = usage?;
    positive(
        usage
            .output_video_duration
            .or(usage.video_duration)
            .or(usage.duration),
    )
}

fn to_usage(usage: &AlibabaTaskUsage) -> Option<Usage> {
    let input_seconds = positive(usage.input_video_duration);
    let output_seconds = output_duration(Some(usage));
    if input_seconds.is_none() && output_seconds.is_none() {
        return None;
    }
    Some(Usage {
        video: Some(UsageFlow {
            input: input_seconds.map(|seconds| VideoMeter {
                seconds: Some(seconds),
                ..VideoMeter::default()
            }),
            output: output_seconds.map(|seconds| VideoMeter {
                seconds: Some(seconds),
                ..VideoMeter::default()
            }),
        }),
        ..Usage::default()
    })
}

fn map_job_status(output: &TextOutput, doc: &AlibabaTaskDoc) -> Result<GenerationStatus> {
    let Some(task) = doc.output.as_ref() else {
        return Err(output.invalid(format!("{} returned no task output", ROUTE.name)));
    };
    output.map_status(STATUS_TABLE, &task.task_status, || {
        let code = task.code.as_deref().or(doc.code.as_deref());
        let detail = task.message.as_deref().or(doc.message.as_deref());
        let label = code.unwrap_or(&task.task_status);
        let detail_part = detail.map(|m| format!(": {m}")).unwrap_or_default();
        let message = format!("{} generation failed ({label}){detail_part}", ROUTE.name);
        if code.is_some_and(is_moderated) {
            return output.content_policy(message);
        }
        let category = code.and_then(|c| c.split('.').next());
        output.failed(message, map_failure(FAILURES, category))
    })
}

fn task_path(token: &str) -> String {
    format!("{TASK_PATH}/{}", encode_uri_component(token))
}

impl VideoRouteProtocol for AlibabaVideoProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Queued
    }

    fn start_path(&self, _request: &VideoRequest) -> String {
        PATH.to_owned()
    }

    fn start_headers(&self) -> &'static [(&'static str, &'static str)] {
        START_HEADERS
    }

    fn encode_start(&self, request: &VideoRequest) -> Result<MediaBody> {
        let shape = wire_shape(request.model.id().as_str());

        let mut input = Map::new();
        if !request.prompt.is_empty() {
            input.insert("prompt".into(), Value::String(request.prompt.clone()));
        }
        if let Some(neg) = request.native_raw.get("negativePrompt")
            && !neg.is_null()
        {
            input.insert("negative_prompt".into(), neg.clone());
        }
        encode_input_media(shape.input, request, &mut input)?;

        let mut parameters = Map::new();
        encode_sizing(shape.sizing, request, &mut parameters)?;
        if let Some(dur) = request.duration
            && let Some(num) = json_number_f64(dur.as_secs_f64())
        {
            parameters.insert("duration".into(), num);
        }
        if let Some(sound) = request.sound {
            parameters.insert("audio".into(), Value::Bool(sound));
        }
        deep_merge_json(&mut parameters, normalize_parameters(&request.native_raw));

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("input".into(), Value::Object(input));
        if !parameters.is_empty() {
            body.insert("parameters".into(), Value::Object(parameters));
        }
        request.http.merge_body_into(&mut body)?;
        Ok(MediaBody::json(body))
    }

    fn decode_start(
        &self,
        response: ExecutedResponse,
        _context: DecodeContext<VideoRequest>,
    ) -> BoxFuture<'static, Result<StartedToken>> {
        Box::pin(async move {
            let (_output, decoded): (_, AlibabaStartDoc) = ROUTE.decode_json(response).await?;
            Ok(StartedToken {
                token: decoded.output.task_id,
                status: GenerationStatus::running(),
            })
        })
    }

    fn status_path(&self, token: &str) -> String {
        task_path(token)
    }

    fn decode_status(
        &self,
        response: ExecutedResponse,
        _context: PollContext,
    ) -> BoxFuture<'static, Result<GenerationStatus>> {
        Box::pin(async move {
            let (output, decoded): (_, AlibabaTaskDoc) = ROUTE.decode_json(response).await?;
            map_job_status(&output, &decoded)
        })
    }

    fn result_path(&self, token: &str) -> String {
        task_path(token)
    }

    fn decode_result(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, Result<VideoResponse>> {
        Box::pin(async move {
            let (output, doc): (_, AlibabaTaskDoc) = ROUTE.decode_json(response).await?;
            let status = map_job_status(&output, &doc)?;
            if !status.is_completed() {
                return Err(output.unfinished(status, &context.token, None));
            }
            let task = doc.output.as_ref();
            let Some(video_url) = task.and_then(|t| t.video_url.as_deref()) else {
                return Err(output.invalid(format!("{} completed without a video URL", ROUTE.name)));
            };

            let parsed_usage = doc
                .usage
                .as_ref()
                .map(|raw| serde_json::from_value::<AlibabaTaskUsage>(Value::Object(raw.clone())))
                .transpose()
                .map_err(|err| {
                    output
                        .invalid(format!("{} returned an invalid response", ROUTE.name))
                        .with_source(err)
                })?;

            let media_type = if task.and_then(|t| t.output_format.as_deref()) == Some("mov") {
                "video/quicktime"
            } else {
                "video/mp4"
            };
            let mut video = context.expiring_url(video_url, OUTPUT_RETENTION, Some(media_type));
            if let Some(seconds) = output_duration(parsed_usage.as_ref()) {
                video = video.with_info(MediaInfo {
                    duration_seconds: Some(seconds),
                    ..MediaInfo::default()
                });
            }

            let usage = parsed_usage.as_ref().and_then(to_usage);

            let mut meta = Map::new();
            meta.insert("taskID".into(), Value::String(context.token));
            if let Some(v) = doc.request_id {
                meta.insert("requestID".into(), Value::String(v));
            }
            if let Some(u) = &parsed_usage {
                if let Some(ratio) = u.ratio.as_deref().or(u.video_ratio.as_deref()) {
                    meta.insert("ratio".into(), Value::String(ratio.to_owned()));
                }
                if let Some(audio) = u.audio {
                    meta.insert("audio".into(), Value::Bool(audio));
                }
            }
            if let Some(t) = doc.output {
                if let Some(v) = t.orig_prompt {
                    meta.insert("origPrompt".into(), Value::String(v));
                }
                if let Some(v) = t.actual_prompt {
                    meta.insert("actualPrompt".into(), Value::String(v));
                }
            }
            if let Some(raw_usage) = doc.usage {
                meta.insert("usage".into(), Value::Object(raw_usage));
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
        Some(("POST", format!("{}/cancel", task_path(token))))
    }
}

#[derive(Debug, Deserialize)]
struct AlibabaStartDoc {
    output: AlibabaStartOutput,
}

#[derive(Debug, Deserialize)]
struct AlibabaStartOutput {
    task_id: String,
}

#[derive(Debug, Deserialize)]
struct AlibabaTaskDoc {
    output: Option<AlibabaTaskOutput>,
    usage: Option<Map<String, Value>>,
    request_id: Option<String>,
    code: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AlibabaTaskOutput {
    task_status: String,
    video_url: Option<String>,
    output_format: Option<String>,
    orig_prompt: Option<String>,
    actual_prompt: Option<String>,
    code: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AlibabaTaskUsage {
    output_video_duration: Option<f64>,
    input_video_duration: Option<f64>,
    video_duration: Option<f64>,
    duration: Option<f64>,
    ratio: Option<String>,
    video_ratio: Option<String>,
    audio: Option<bool>,
}
