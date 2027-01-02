//! Shared Google Interactions queued-job helpers for image and video protocols.
//!
//! Mirrors `packages/ai/src/protocols/utils/interactions-job.ts`.

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::error::{AiError, Result};
use crate::generation::GenerationStatus;
use crate::media::protocol::{
    FailureKind, MediaIdentity, PollContext, StartedToken, StatusState, TextOutput, decoded_asset,
    encode_uri_component, inline_required, is_gemini_content_filtered, map_failure, modality_usage,
    ref_id, total_tokens,
};
use crate::protocols::shared::{
    OFFICE_DOCUMENT_MIME_TYPES, is_http_url, subtract_tokens, sum_tokens,
};
use crate::schema::events::Usage;
use crate::schema::media::{MediaAsset, MediaKind, MediaSource};
use crate::schema::options::NativeMetadata;
use crate::transport::ExecutedResponse;

pub const PATH: &str = "/interactions";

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

#[derive(Debug, Deserialize)]
pub(crate) struct InteractionDoc {
    pub(crate) id: String,
    pub(crate) status: String,
    pub(crate) model: Option<String>,
    pub(crate) steps: Option<Vec<InteractionStep>>,
    pub(crate) usage: Option<Value>,
    pub(crate) errors: Option<Vec<InteractionError>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct InteractionStep {
    #[serde(rename = "type")]
    pub(crate) step_type: String,
    pub(crate) content: Option<Vec<InteractionContent>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct InteractionContent {
    #[serde(rename = "type")]
    pub(crate) content_type: String,
    pub(crate) data: Option<String>,
    pub(crate) uri: Option<String>,
    pub(crate) mime_type: Option<String>,
    #[cfg(feature = "image")]
    pub(crate) text: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct InteractionError {
    pub(crate) code: Option<String>,
    pub(crate) message: Option<String>,
}

pub(crate) fn interactions_media_content(
    asset: &MediaAsset,
    image_ref_provider: Option<&str>,
) -> Result<Map<String, Value>> {
    if let Some(provider) = image_ref_provider
        && let Some(uri) = ref_id(asset, provider)
    {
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

fn normalize_error_code(code: Option<&str>) -> Option<String> {
    let last = code?.rsplit('/').next()?.trim();
    if last.is_empty() {
        return None;
    }
    Some(last.to_ascii_uppercase().replace('-', "_"))
}

pub(crate) fn reported_errors(doc: &InteractionDoc) -> (Vec<String>, Vec<String>) {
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

pub(crate) fn is_blocked(codes: &[String]) -> bool {
    codes
        .iter()
        .any(|c| c == "CONTENT_BLOCKED" || is_gemini_content_filtered(c))
}

pub(crate) fn job_status(
    route: &MediaIdentity,
    output: &TextOutput,
    doc: &InteractionDoc,
) -> Result<GenerationStatus> {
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
        let message = format!("{} generation failed{codes_part}{msg_part}", route.name);
        if is_blocked(&codes) {
            return output.content_policy(message);
        }
        output.failed(
            message,
            map_failure(FAILURES, codes.first().map(String::as_str)),
        )
    })
}

pub(crate) fn to_usage(raw: &Map<String, Value>, metadata_key: &str) -> Usage {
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

pub(crate) fn model_outputs(doc: &InteractionDoc) -> Vec<&InteractionContent> {
    doc.steps
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|step| step.step_type == "model_output")
        .flat_map(|step| step.content.as_deref().unwrap_or(&[]).iter())
        .collect()
}

pub(crate) async fn decode_start(
    route: &MediaIdentity,
    response: ExecutedResponse,
) -> Result<StartedToken> {
    let (output, decoded): (_, InteractionDoc) = route.decode_json(response).await?;
    let status = if STATUS_TABLE.iter().any(|(k, _)| *k == decoded.status) {
        job_status(route, &output, &decoded)?
    } else {
        // Google already started a job with this ID; treat unknown start statuses as running.
        GenerationStatus::running()
    };
    Ok(StartedToken {
        token: decoded.id,
        status,
    })
}

pub(crate) async fn decode_status(
    route: &MediaIdentity,
    response: ExecutedResponse,
) -> Result<GenerationStatus> {
    let (output, decoded): (_, InteractionDoc) = route.decode_json(response).await?;
    job_status(route, &output, &decoded)
}

pub(crate) async fn decode_assets(
    route: &MediaIdentity,
    output: &TextOutput,
    contents: &[&InteractionContent],
    kind: &str,
    context: &PollContext,
    ref_provider: &str,
) -> Result<Vec<MediaAsset>> {
    let mut assets = Vec::new();
    for (index, content) in contents
        .iter()
        .filter(|c| c.content_type == kind)
        .enumerate()
    {
        let mt = content.mime_type.as_deref();
        let asset = if let Some(data) = content.data.as_deref().filter(|d| !d.is_empty()) {
            decoded_asset(
                |msg| output.invalid(msg),
                &format!("{} {kind} {index}", route.name),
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
                    Some(m) => MediaAsset::from_provider_ref(ref_provider, uri).media_type(m),
                    None => MediaAsset::from_provider_ref(ref_provider, uri),
                }
            }
        } else {
            let article = if kind == "image" { "an" } else { "a" };
            return Err(output.invalid(format!(
                "{} returned {article} {kind} without data or a URI",
                route.name
            )));
        };
        assets.push(asset);
    }
    Ok(assets)
}

pub(crate) fn item_path(token: &str) -> String {
    format!("{PATH}/{}", encode_uri_component(token))
}

pub(crate) fn cancel_request(token: &str) -> Option<(&'static str, String)> {
    Some(("POST", format!("{}/cancel", item_path(token))))
}
