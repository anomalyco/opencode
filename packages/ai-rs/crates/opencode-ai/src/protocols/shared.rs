//! Pure protocol helpers shared across all wire API implementations.

use std::collections::BTreeMap;

use serde_json::{Map, Number, Value};

use crate::error::{AiError, Result};
use crate::schema::events::{StreamEvent, ToolCallEvent, ToolInputErrorEvent};
use crate::schema::options::{NativeMetadata, NativeOptions, deep_merge_json};
use crate::schema::tools::{ToolDefinition, ToolEntry};

/// Merge unknown `native` keys under the protocol-encoded request body (`Protocol.withNative`).
///
/// Keys listed in `typed_keys` are owned by the protocol's encoder and are not copied blindly;
/// every other key in `native` passes through unchanged to the provider wire body.
pub fn with_native(
    encoded: Map<String, Value>,
    native: &NativeOptions,
    typed_keys: &[&str],
    native_field: Option<&str>,
) -> Map<String, Value> {
    if native.is_empty() {
        return encoded;
    }
    let mut extras = Map::new();
    for (k, v) in native {
        if !typed_keys.contains(&k.as_str()) {
            extras.insert(k.clone(), v.clone());
        }
    }
    if extras.is_empty() {
        return encoded;
    }
    if let Some(field) = native_field {
        let mut out = encoded;
        let mut merged = extras;
        if let Some(Value::Object(existing)) = out.remove(field) {
            deep_merge_json(&mut merged, existing);
        }
        out.insert(field.to_owned(), Value::Object(merged));
        return out;
    }
    // Unknown native keys merge under the protocol-built body so protocol fields win on conflicts;
    // callers wanting to override protocol fields use `http.body`.
    let mut out = extras;
    deep_merge_json(&mut out, encoded);
    out
}

/// Flatten nested [`ToolEntry`] namespaces into a flat list of [`ToolDefinition`]s,
/// preserving declaration order for prompt-cache stability.
pub fn flatten_tools(entries: &[ToolEntry]) -> Vec<ToolDefinition> {
    fn walk(entries: &[ToolEntry], prefix: Option<&str>, out: &mut Vec<ToolDefinition>) {
        for entry in entries {
            match entry {
                ToolEntry::Tool(def) => {
                    let mut cloned = (**def).clone();
                    if let Some(ns) = prefix {
                        cloned.name = format!("{ns}_{}", def.name);
                    }
                    out.push(cloned);
                }
                ToolEntry::Namespace(ns) => {
                    let next = match prefix {
                        Some(p) => format!("{p}_{}", ns.name),
                        None => ns.name.clone(),
                    };
                    walk(&ns.tools, Some(&next), out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(entries, None, &mut out);
    out
}

/// Join `base_url` and `path` cleanly and append `query` parameters.
pub fn join_url(base_url: &str, path: &str, query: &BTreeMap<String, String>) -> Result<String> {
    let base_trimmed = base_url.trim_end_matches('/');
    let path_trimmed = path.trim_start_matches('/');
    let combined = if path_trimmed.is_empty() {
        base_trimmed.to_owned()
    } else {
        format!("{base_trimmed}/{path_trimmed}")
    };
    let mut parsed = url::Url::parse(&combined).map_err(|err| {
        AiError::invalid_request(format!("Invalid request URL `{combined}`: {err}"))
    })?;
    if !query.is_empty() {
        let mut pairs = parsed.query_pairs_mut();
        for (k, v) in query {
            pairs.append_pair(k, v);
        }
    }
    Ok(parsed.to_string())
}

/// Parse a tool call's accumulated JSON argument string into either `ToolCall` or `ToolInputError`.
///
/// Empty text decodes as `{}` (matching `StreamEvent.toolCallText` in TS).
pub fn tool_call_from_json_text(
    id: String,
    name: String,
    namespace: Option<String>,
    raw_arguments: String,
    provider_executed: Option<bool>,
    native: Option<NativeMetadata>,
) -> StreamEvent {
    let text = if raw_arguments.is_empty() {
        "{}"
    } else {
        raw_arguments.as_str()
    };
    match serde_json::from_str::<Value>(text) {
        Ok(input) => StreamEvent::ToolCall(ToolCallEvent {
            id,
            name,
            namespace,
            input,
            provider_executed,
            native,
        }),
        Err(_) => StreamEvent::ToolInputError(ToolInputErrorEvent {
            id,
            name,
            namespace,
            raw: raw_arguments,
        }),
    }
}

/// Encode an `f64` as a JSON number using JS-compatible integer representation for whole numbers
/// (e.g. `0.0` -> `0`, `0.5` -> `0.5`).
pub fn json_number_f64(value: f64) -> Option<Value> {
    if !value.is_finite() {
        return None;
    }
    if value.fract() == 0.0 && value >= (i64::MIN as f64) && value <= (i64::MAX as f64) {
        return Some(Value::Number(Number::from(value as i64)));
    }
    Number::from_f64(value).map(Value::Number)
}

pub fn sum_tokens(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (None, None) => None,
        (x, y) => Some(x.unwrap_or(0).saturating_add(y.unwrap_or(0))),
    }
}

pub fn subtract_tokens(total: Option<u64>, part: Option<u64>) -> Option<u64> {
    total.map(|t| t.saturating_sub(part.unwrap_or(0)))
}

/// Compute inclusive total tokens: prefer `reported`, else `input + output` when either is present.
pub fn total_tokens(input: Option<u64>, output: Option<u64>, reported: Option<u64>) -> Option<u64> {
    reported.or_else(|| sum_tokens(input, output))
}

/// Per-modality token count reported by Google/Gemini APIs.
#[derive(Debug, Clone)]
pub struct ModalityTokens {
    pub modality: String,
    pub tokens: Option<u64>,
}

/// Per-modality token flows (image, audio, video) derived from provider modality breakdowns.
#[derive(Debug, Clone, Default)]
pub struct ModalityUsage {
    pub image: Option<crate::schema::events::UsageFlow<crate::schema::events::ImageMeter>>,
    pub audio: Option<crate::schema::events::UsageFlow<crate::schema::events::AudioMeter>>,
    pub video: Option<crate::schema::events::UsageFlow<crate::schema::events::VideoMeter>>,
}

/// Derive image, audio, and video input/output token meters from modality breakdowns.
pub fn modality_usage(
    input: Option<&[ModalityTokens]>,
    output: Option<&[ModalityTokens]>,
) -> ModalityUsage {
    let count = |counts: Option<&[ModalityTokens]>, target: &str| -> u64 {
        counts
            .unwrap_or(&[])
            .iter()
            .filter(|item| item.modality.eq_ignore_ascii_case(target))
            .map(|item| item.tokens.unwrap_or(0))
            .sum()
    };
    let image_in = count(input, "image");
    let image_out = count(output, "image");
    let audio_in = count(input, "audio");
    let audio_out = count(output, "audio");
    let video_in = count(input, "video");
    let video_out = count(output, "video");

    ModalityUsage {
        image: (image_in > 0 || image_out > 0).then(|| crate::schema::events::UsageFlow {
            input: (image_in > 0).then_some(crate::schema::events::ImageMeter {
                tokens: Some(image_in),
                ..Default::default()
            }),
            output: (image_out > 0).then_some(crate::schema::events::ImageMeter {
                tokens: Some(image_out),
                ..Default::default()
            }),
        }),
        audio: (audio_in > 0 || audio_out > 0).then(|| crate::schema::events::UsageFlow {
            input: (audio_in > 0).then_some(crate::schema::events::AudioMeter {
                tokens: Some(audio_in),
                ..Default::default()
            }),
            output: (audio_out > 0).then_some(crate::schema::events::AudioMeter {
                tokens: Some(audio_out),
                ..Default::default()
            }),
        }),
        video: (video_in > 0 || video_out > 0).then(|| crate::schema::events::UsageFlow {
            input: (video_in > 0).then_some(crate::schema::events::VideoMeter {
                tokens: Some(video_in),
                ..Default::default()
            }),
            output: (video_out > 0).then_some(crate::schema::events::VideoMeter {
                tokens: Some(video_out),
                ..Default::default()
            }),
        }),
    }
}

/// Inline base64 + data URL extracted from a `MediaAsset`.
#[derive(Debug, Clone)]
pub struct InlineMedia {
    pub media_type: String,
    pub base64: String,
    pub data_url: String,
}

/// Require an inline (`Bytes` or `Base64`) media asset; fail with `InvalidRequest` for URL/Ref sources.
pub fn require_inline_media(
    route: &str,
    asset: &crate::schema::media::MediaAsset,
) -> Result<InlineMedia> {
    if let Some(base64) = asset.inline_base64() {
        let data_url = format!("data:{};base64,{base64}", asset.media_type);
        return Ok(InlineMedia {
            media_type: asset.media_type.clone(),
            base64,
            data_url,
        });
    }
    let kind = match &asset.source {
        crate::schema::media::MediaSource::Url { .. } => "url",
        crate::schema::media::MediaSource::Ref { .. } => "ref",
        crate::schema::media::MediaSource::Bytes { .. }
        | crate::schema::media::MediaSource::Base64 { .. } => unreachable!(),
    };
    Err(AiError::invalid_request(format!(
        "{route} requires inline media (bytes or base64); {kind} sources must be materialized first"
    )))
}

/// Wire string referencing a media asset (inline data URL, remote URL, or provider file ref).
pub fn media_reference(
    asset: &crate::schema::media::MediaAsset,
    provider: Option<&str>,
    label: &str,
) -> Result<String> {
    if let Some(data_url) = asset.inline_data_url() {
        return Ok(data_url);
    }
    match &asset.source {
        crate::schema::media::MediaSource::Url { url } => Ok(url.clone()),
        crate::schema::media::MediaSource::Ref {
            provider: ref_provider,
            id,
        } => {
            if provider.is_some_and(|expected| expected == ref_provider) {
                return Ok(id.clone());
            }
            let accepted = match provider {
                Some(p) => format!(", and {p} references"),
                None => String::new(),
            };
            Err(AiError::invalid_request(format!(
                "{label} accepts inline bytes, data URLs, http(s) URLs{accepted}; got {ref_provider}:{id}"
            )))
        }
        crate::schema::media::MediaSource::Bytes { .. }
        | crate::schema::media::MediaSource::Base64 { .. } => unreachable!(),
    }
}

/// Merge two JSON objects with `overlay` winning on conflicts (mirrors TS `mergeJsonRecords`).
pub fn merge_json_records(
    base: &Map<String, Value>,
    overlay: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    let mut out = base.clone();
    if let Some(extra) = overlay {
        deep_merge_json(&mut out, extra.clone());
    }
    out
}

/// Validate that a JSON number is a valid probability in `[0.0, 1.0]`.
pub fn validate_probability(value: f64, route: &str, body: &str) -> Result<f64> {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        return Ok(value);
    }
    Err(AiError::invalid_output(
        route,
        format!("Expected probability in [0, 1], got {value}"),
        Some(body.to_owned()),
    ))
}

/// Sanitize a replayed tool call/result name when it is not in the declared tool set
/// (mirrors `flattenToolName` in `packages/ai/src/protocols/shared.ts`).
pub fn sanitize_tool_name(
    name: &str,
    namespace: Option<&str>,
    declared: &std::collections::HashSet<String>,
) -> String {
    let flat = match namespace {
        Some(ns) => format!("{ns}_{name}"),
        None => name.to_owned(),
    };
    if declared.contains(&flat) {
        return flat;
    }
    let sanitized: String = flat
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "_".to_owned()
    } else {
        sanitized
    }
}

/// Default OpenAI native options per model ID (port of `packages/ai/src/providers/openai-options.ts`).
///
/// Sets `store: false` for all models and adds GPT-5 stateless reasoning defaults
/// (`reasoningEffort: "medium"`, `reasoningSummary: "auto"`, `include: ["reasoning.encrypted_content"]`)
/// for `gpt-5*` models other than `gpt-5-chat` and `gpt-5-pro`.
pub fn openai_default_options(model_id: &str) -> NativeOptions {
    let mut map = Map::new();
    map.insert("store".into(), Value::Bool(false));
    let id = model_id.to_ascii_lowercase();
    if id.contains("gpt-5") && !id.contains("gpt-5-chat") && !id.contains("gpt-5-pro") {
        map.insert("reasoningEffort".into(), Value::String("medium".into()));
        map.insert("reasoningSummary".into(), Value::String("auto".into()));
        map.insert(
            "include".into(),
            Value::Array(vec![Value::String("reasoning.encrypted_content".into())]),
        );
    }
    map
}
