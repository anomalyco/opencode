//! Shared Gemini `generateContent` / `streamGenerateContent` helpers for Google Speech and
//! Google Transcription, mirroring `packages/ai/src/protocols/utils/gemini-generate-content.ts`.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::classify::reported_code;
#[cfg(feature = "transcription")]
use crate::error::Result;
use crate::error::{AiError, AiErrorReason};
use crate::media::MediaMode;
use crate::protocols::shared::{subtract_tokens, sum_tokens};
use crate::schema::events::{
    AudioMeter, ImageMeter, Usage, UsageCost, UsageCostSource, UsageFlow, VideoMeter,
};
use crate::schema::finish::{FinishDetails, FinishReason, PartialResponse};
#[cfg(feature = "transcription")]
use crate::schema::media::{MediaAsset, MediaKind, MediaSource};
use crate::schema::options::NativeMetadata;

const CONTENT_FILTER_REASONS: &[&str] = &[
    "IMAGE_SAFETY",
    "RECITATION",
    "SAFETY",
    "BLOCKLIST",
    "PROHIBITED_CONTENT",
    "SPII",
    "MODEL_ARMOR",
    "IMAGE_PROHIBITED_CONTENT",
    "IMAGE_RECITATION",
    "LANGUAGE",
];

#[derive(Debug, Clone, Deserialize)]
pub struct ModalityTokenCount {
    pub modality: String,
    #[serde(rename = "tokenCount")]
    pub token_count: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct GeminiUsageMetadata {
    #[serde(rename = "promptTokenCount")]
    pub prompt_token_count: Option<u64>,
    #[serde(rename = "cachedContentTokenCount")]
    pub cached_content_token_count: Option<u64>,
    #[serde(rename = "toolUsePromptTokenCount")]
    pub tool_use_prompt_token_count: Option<u64>,
    #[serde(rename = "candidatesTokenCount")]
    pub candidates_token_count: Option<u64>,
    #[serde(rename = "thoughtsTokenCount")]
    pub thoughts_token_count: Option<u64>,
    #[serde(rename = "totalTokenCount")]
    pub total_token_count: Option<u64>,
    #[serde(rename = "promptTokensDetails", default)]
    pub prompt_tokens_details: Option<Value>,
    #[serde(rename = "candidatesTokensDetails", default)]
    pub candidates_tokens_details: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GeminiPromptFeedback {
    #[serde(rename = "blockReason")]
    pub block_reason: Option<String>,
    #[serde(rename = "blockReasonMessage")]
    pub block_reason_message: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(bound(deserialize = "P: Deserialize<'de>"))]
pub struct GeminiContent<P> {
    #[serde(default = "Vec::new")]
    pub parts: Vec<P>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(bound(deserialize = "P: Deserialize<'de>"))]
pub struct GeminiCandidate<P> {
    pub content: Option<GeminiContent<P>>,
    #[serde(rename = "finishReason")]
    pub finish_reason: Option<String>,
}

/// Typed envelope decoded once at the boundary for every Gemini `generateContent` chunk.
#[derive(Debug, Clone, Deserialize)]
#[serde(bound(deserialize = "P: Deserialize<'de>"))]
pub struct GeminiChunk<P> {
    #[serde(default = "Vec::new")]
    pub candidates: Vec<GeminiCandidate<P>>,
    #[serde(rename = "promptFeedback")]
    pub prompt_feedback: Option<GeminiPromptFeedback>,
    #[serde(rename = "usageMetadata")]
    pub usage_metadata: Option<Value>,
    #[serde(rename = "modelVersion")]
    pub model_version: Option<String>,
    #[serde(rename = "responseId")]
    pub response_id: Option<String>,
}

impl<P> GeminiChunk<P> {
    pub fn first_finish_reason(&self) -> Option<&str> {
        self.candidates
            .first()
            .and_then(|c| c.finish_reason.as_deref())
    }

    pub fn first_parts(&self) -> &[P] {
        self.candidates
            .first()
            .and_then(|c| c.content.as_ref())
            .map_or(&[], |c| c.parts.as_slice())
    }
}

#[derive(Debug, Clone, Default)]
pub struct GeminiMetadata {
    pub usage: Option<Value>,
    pub finish_reason: Option<String>,
    pub model_version: Option<String>,
    pub response_id: Option<String>,
}

impl GeminiMetadata {
    pub fn with_chunk<P>(self, chunk: &GeminiChunk<P>) -> Self {
        Self {
            usage: chunk
                .usage_metadata
                .as_ref()
                .filter(|u| u.is_object())
                .cloned()
                .or(self.usage),
            finish_reason: chunk
                .first_finish_reason()
                .map(str::to_owned)
                .or(self.finish_reason),
            model_version: chunk.model_version.clone().or(self.model_version),
            response_id: chunk.response_id.clone().or(self.response_id),
        }
    }

    pub fn native_metadata(&self, metadata_key: &str) -> NativeMetadata {
        let inner: Map<String, Value> = [
            ("finishReason", &self.finish_reason),
            ("modelVersion", &self.model_version),
            ("responseId", &self.response_id),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.as_ref().map(|s| (k.to_owned(), Value::String(s.clone()))))
        .collect();
        BTreeMap::from([(metadata_key.to_owned(), inner)])
    }

    pub fn to_usage(&self, metadata_key: &str) -> Option<Usage> {
        let raw = self.usage.as_ref()?;
        let parsed: GeminiUsageMetadata = GeminiUsageMetadata::deserialize(raw).ok()?;
        let input = sum_tokens(
            parsed.prompt_token_count,
            parsed.tool_use_prompt_token_count,
        );
        let cached = parsed.cached_content_token_count;
        let thoughts = parsed.thoughts_token_count;
        let visible = parsed.candidates_token_count;
        let non_cached = subtract_tokens(input, cached);
        let output = visible.map(|v| v.saturating_add(thoughts.unwrap_or(0)));
        let total = parsed.total_token_count.or_else(|| match (input, output) {
            (None, None) => None,
            (i, o) => Some(i.unwrap_or(0).saturating_add(o.unwrap_or(0))),
        });
        let cost = raw
            .get("cost")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|usd| UsageCost {
                usd,
                source: UsageCostSource::Provider,
            });

        let prompt_details = parse_modality_details(
            parsed
                .prompt_tokens_details
                .as_ref()
                .and_then(Value::as_array)
                .map(Vec::as_slice),
        );
        let cand_details = parse_modality_details(
            parsed
                .candidates_tokens_details
                .as_ref()
                .and_then(Value::as_array)
                .map(Vec::as_slice),
        );

        let native = raw
            .as_object()
            .cloned()
            .map(|obj| BTreeMap::from([(metadata_key.to_owned(), obj)]));

        Some(Usage {
            input_tokens: input,
            output_tokens: output,
            non_cached_input_tokens: non_cached,
            cache_read_input_tokens: cached,
            reasoning_tokens: thoughts,
            total_tokens: total,
            cost,
            image: image_flow(
                modality_sum(&prompt_details, "image"),
                modality_sum(&cand_details, "image"),
            ),
            audio: audio_flow(
                modality_sum(&prompt_details, "audio"),
                modality_sum(&cand_details, "audio"),
            ),
            video: video_flow(
                modality_sum(&prompt_details, "video"),
                modality_sum(&cand_details, "video"),
            ),
            native,
            ..Usage::default()
        })
    }
}

fn parse_modality_details(items: Option<&[Value]>) -> Vec<ModalityTokenCount> {
    items
        .unwrap_or(&[])
        .iter()
        .filter_map(|v| ModalityTokenCount::deserialize(v).ok())
        .collect()
}

fn modality_sum(items: &[ModalityTokenCount], modality: &str) -> Option<u64> {
    let sum: u64 = items
        .iter()
        .filter(|i| i.modality.eq_ignore_ascii_case(modality))
        .map(|i| i.token_count.unwrap_or(0))
        .sum();
    (sum > 0).then_some(sum)
}

fn image_flow(input: Option<u64>, output: Option<u64>) -> Option<UsageFlow<ImageMeter>> {
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(UsageFlow {
        input: input.map(|tokens| ImageMeter {
            tokens: Some(tokens),
            ..ImageMeter::default()
        }),
        output: output.map(|tokens| ImageMeter {
            tokens: Some(tokens),
            ..ImageMeter::default()
        }),
    })
}

fn audio_flow(input: Option<u64>, output: Option<u64>) -> Option<UsageFlow<AudioMeter>> {
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(UsageFlow {
        input: input.map(|tokens| AudioMeter {
            tokens: Some(tokens),
            ..AudioMeter::default()
        }),
        output: output.map(|tokens| AudioMeter {
            tokens: Some(tokens),
            ..AudioMeter::default()
        }),
    })
}

fn video_flow(input: Option<u64>, output: Option<u64>) -> Option<UsageFlow<VideoMeter>> {
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(UsageFlow {
        input: input.map(|tokens| VideoMeter {
            tokens: Some(tokens),
            ..VideoMeter::default()
        }),
        output: output.map(|tokens| VideoMeter {
            tokens: Some(tokens),
            ..VideoMeter::default()
        }),
    })
}

pub fn check_blocked<P>(name: &str, chunk: &GeminiChunk<P>, frame: &str) -> Option<AiError> {
    let feedback = chunk.prompt_feedback.as_ref()?;
    let reason = feedback.block_reason.as_deref()?;
    let detail = feedback
        .block_reason_message
        .as_deref()
        .map_or_else(String::new, |m| format!(": {m}"));
    Some(
        AiError::new(
            AiErrorReason::ContentFilter,
            format!("{name} blocked the request ({reason}){detail}"),
        )
        .with_body(Some(frame.to_owned()))
        .with_code(reported_code(Some(frame), None)),
    )
}

pub fn check_stopped<P>(
    name: &str,
    chunk: &GeminiChunk<P>,
    frame: &str,
    partial: &str,
) -> Option<AiError> {
    let finish_reason = chunk.first_finish_reason()?;
    if CONTENT_FILTER_REASONS.contains(&finish_reason) {
        return Some(
            AiError::new(
                AiErrorReason::ContentFilter,
                format!("{name} withheld its output ({finish_reason})"),
            )
            .with_body(Some(frame.to_owned()))
            .with_code(reported_code(Some(frame), None)),
        );
    }
    if finish_reason == "MAX_TOKENS" {
        return Some(
            AiError::new(
                AiErrorReason::Incomplete {
                    finish: FinishDetails {
                        reason: FinishReason::Length,
                        detail: None,
                        raw: Some(finish_reason.to_owned()),
                    },
                },
                format!("{name} stopped at its output token limit ({finish_reason})"),
            )
            .with_body(Some(frame.to_owned()))
            .with_partial(Some(PartialResponse {
                text: partial.to_owned(),
            })),
        );
    }
    None
}

pub fn path(model_id: &str, mode: MediaMode) -> String {
    let target = if model_id.starts_with("endpoints/") {
        model_id.to_owned()
    } else {
        format!("models/{model_id}")
    };
    match mode {
        MediaMode::Stream => format!("/{target}:streamGenerateContent?alt=sse"),
        MediaMode::Generate => format!("/{target}:generateContent"),
    }
}

/// Encode a `MediaAsset` as either `fileData` (for `google` refs or HTTP(S) videos) or `inlineData`.
#[cfg(feature = "transcription")]
pub fn media_part(route_id: &str, asset: &MediaAsset) -> Result<Value> {
    let file_uri = match &asset.source {
        MediaSource::Url { url }
            if asset.kind() == MediaKind::Video
                && (url
                    .get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
                    || url
                        .get(..8)
                        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))) =>
        {
            Some(url.clone())
        }
        MediaSource::Ref { provider, id } if provider == "google" => Some(id.clone()),
        _ => None,
    };
    if let Some(uri) = file_uri {
        return Ok(serde_json::json!({
            "fileData": { "mimeType": asset.media_type, "fileUri": uri }
        }));
    }
    let Some(b64) = asset.inline_base64() else {
        return Err(AiError::invalid_request(format!(
            "{route_id} requires inline media (bytes or base64); remote sources must be materialized first"
        )));
    };
    Ok(serde_json::json!({
        "inlineData": { "mimeType": asset.media_type.to_ascii_lowercase(), "data": b64 }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_token_details_do_not_drop_usage() {
        let meta = GeminiMetadata {
            usage: Some(serde_json::json!({
                "promptTokenCount": 12,
                "candidatesTokenCount": 5,
                "totalTokenCount": 17,
                "promptTokensDetails": "not-an-array",
                "candidatesTokensDetails": { "modality": "AUDIO" }
            })),
            ..GeminiMetadata::default()
        };
        let usage = meta.to_usage("google").expect("usage preserved");
        assert_eq!(usage.input_tokens, Some(12));
        assert_eq!(usage.output_tokens, Some(5));
        assert_eq!(usage.total_tokens, Some(17));
        assert!(usage.audio.is_none());
    }

    #[cfg(feature = "transcription")]
    #[test]
    fn media_part_accepts_case_insensitive_http_video_urls_and_multibyte_safely() {
        let asset = MediaAsset::from_url("HTTPS://example.com/clip.mp4").media_type("video/mp4");
        let part = media_part("google/transcription", &asset).expect("fileData");
        assert_eq!(
            part["fileData"]["fileUri"].as_str(),
            Some("HTTPS://example.com/clip.mp4")
        );

        let non_ascii = MediaAsset::from_url("éééééééé").media_type("video/mp4");
        assert!(media_part("google/transcription", &non_ascii).is_err());
    }
}
