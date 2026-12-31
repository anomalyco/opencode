//! Google Gemini Images protocol (`/models/{id}:generateContent`).
//!
//! Mirrors `packages/ai/src/protocols/google-images.ts`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::Result;
use crate::media::image::{ImageRequest, ImageResponse};
use crate::media::protocol::{
    DecodeContext, ImageRouteProtocol, MediaBody, MediaIdentity, MediaMode, MediaProtocolKind,
    decoded_asset, inline_required, modality_usage, ref_id, total_tokens,
};
use crate::protocols::shared::{is_http_url, subtract_tokens};
use crate::schema::events::Usage;
use crate::schema::media::{MediaAsset, MediaKind, MediaSource};
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

const ROUTE: MediaIdentity = MediaIdentity::new("google-images", "Google Images", "google");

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
    "ESCALATION",
    "PUP_LIMITED_DISABLED",
];

pub(crate) fn is_gemini_content_filtered(reason: &str) -> bool {
    CONTENT_FILTER_REASONS.contains(&reason)
}

/// Typed provider-native `generationConfig` options for Google Images.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleImageOptions {
    /// Best-effort deterministic sampling seed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Thinking level.
    #[serde(rename = "thinkingLevel", skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// Include thoughts.
    #[serde(rename = "includeThoughts", skip_serializing_if = "Option::is_none")]
    pub include_thoughts: Option<bool>,
}

impl GoogleImageOptions {
    /// Create a new `GoogleImageOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set seed.
    pub fn seed(mut self, seed: i64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Set thinking level.
    pub fn thinking_level(mut self, thinking_level: impl Into<String>) -> Self {
        self.thinking_level = Some(thinking_level.into());
        self
    }

    /// Set include thoughts.
    pub fn include_thoughts(mut self, include_thoughts: bool) -> Self {
        self.include_thoughts = Some(include_thoughts);
        self
    }
}

impl From<GoogleImageOptions> for NativeMap {
    fn from(options: GoogleImageOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct GoogleImagesProtocol;

pub fn api() -> Api {
    Api::image("google-images", Arc::new(GoogleImagesProtocol))
}

fn gemini_media_part(asset: &MediaAsset) -> Result<Value> {
    let file_uri = if asset.kind() == MediaKind::Video
        && let MediaSource::Url { url } = &asset.source
        && is_http_url(url)
    {
        Some(url.as_str())
    } else {
        ref_id(asset, "google")
    };
    if let Some(uri) = file_uri {
        return Ok(json!({
            "fileData": {
                "mimeType": asset.media_type,
                "fileUri": uri
            }
        }));
    }
    let Some(inline) = asset.inline() else {
        return Err(inline_required(ROUTE.name, asset));
    };
    Ok(json!({
        "inlineData": {
            "mimeType": inline.media_type,
            "data": inline.base64
        }
    }))
}

fn build_generation_config(request: &ImageRequest) -> Map<String, Value> {
    let mut base = Map::new();
    base.insert("responseModalities".into(), json!(["IMAGE"]));

    let mut image_config = Map::new();
    if let Some(aspect) = &request.aspect {
        image_config.insert(
            "aspectRatio".into(),
            Value::String(aspect.as_str().to_owned()),
        );
    }
    if let Some(res) = &request.resolution {
        let upper = res.as_str().to_ascii_uppercase();
        let image_size = if upper == "0.5K" {
            "512".to_owned()
        } else {
            upper
        };
        image_config.insert("imageSize".into(), Value::String(image_size));
    }
    if !image_config.is_empty() {
        base.insert("imageConfig".into(), Value::Object(image_config));
    }

    let mut thinking_config = Map::new();
    if let Some(level) = request.native_raw.get("thinkingLevel")
        && !level.is_null()
    {
        thinking_config.insert("thinkingLevel".into(), level.clone());
    }
    if let Some(inc) = request.native_raw.get("includeThoughts")
        && !inc.is_null()
    {
        thinking_config.insert("includeThoughts".into(), inc.clone());
    }
    if !thinking_config.is_empty() {
        base.insert("thinkingConfig".into(), Value::Object(thinking_config));
    }

    let mut rest = Map::new();
    for (k, v) in &request.native_raw {
        if matches!(k.as_str(), "thinkingLevel" | "includeThoughts") {
            continue;
        }
        if !v.is_null() {
            rest.insert(k.clone(), v.clone());
        }
    }
    deep_merge_json(&mut base, rest);
    base
}

impl ImageRouteProtocol for GoogleImagesProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Inline
    }

    fn path(&self, request: &ImageRequest, _mode: MediaMode) -> String {
        format!("/models/{}:generateContent", request.model.id())
    }

    fn encode_request(&self, request: &ImageRequest, _mode: MediaMode) -> Result<MediaBody> {
        if let Some(n) = request.n
            && n.get() > 1
        {
            return Err(ROUTE.unsupported(
                "media.n",
                format!(
                    "{} generates one image per request; call it once per image instead of n={n}",
                    ROUTE.name
                ),
            ));
        }
        let mut parts = Vec::with_capacity(1 + request.images.len());
        parts.push(json!({ "text": request.prompt }));
        for image in &request.images {
            parts.push(gemini_media_part(image)?);
        }
        let mut body = Map::new();
        body.insert(
            "contents".into(),
            json!([{ "role": "user", "parts": parts }]),
        );
        body.insert(
            "generationConfig".into(),
            Value::Object(build_generation_config(request)),
        );
        request.http.merge_body_into(&mut body)?;
        Ok(MediaBody::json(body))
    }

    fn decode_inline(
        &self,
        response: ExecutedResponse,
        _context: DecodeContext<ImageRequest>,
    ) -> BoxFuture<'static, Result<ImageResponse>> {
        Box::pin(async move {
            let (output, decoded): (_, GoogleImageDoc) = ROUTE.decode_json(response).await?;
            let candidates = decoded.candidates.unwrap_or_default();

            let mut candidate_metadata = Vec::with_capacity(candidates.len());
            let mut images = Vec::new();

            for (cand_idx, cand) in candidates.iter().enumerate() {
                let effective_index = cand.index.unwrap_or(cand_idx as u64);
                let parts = cand
                    .content
                    .as_ref()
                    .map(|c| c.parts.as_slice())
                    .unwrap_or(&[]);

                let mut part_meta = Vec::with_capacity(parts.len());
                for (part_idx, part) in parts.iter().enumerate() {
                    if let Some(inline) = &part.inline_data {
                        let mut pm = Map::new();
                        pm.insert("type".into(), json!("inlineData"));
                        pm.insert("mediaType".into(), json!(inline.mime_type));
                        if let Some(t) = part.thought {
                            pm.insert("thought".into(), json!(t));
                        }
                        if let Some(sig) = &part.thought_signature {
                            pm.insert("thoughtSignature".into(), json!(sig));
                        }
                        part_meta.push(Value::Object(pm));

                        if part.thought != Some(true) {
                            let mut img_google = Map::new();
                            img_google.insert("candidateIndex".into(), json!(effective_index));
                            img_google.insert("partIndex".into(), json!(part_idx));
                            if let Some(fr) = &cand.finish_reason {
                                img_google.insert("finishReason".into(), json!(fr));
                            }
                            if let Some(sr) = &cand.safety_ratings {
                                img_google.insert("safetyRatings".into(), sr.clone());
                            }
                            if let Some(cm) = &cand.citation_metadata {
                                img_google.insert("citationMetadata".into(), cm.clone());
                            }
                            if let Some(gm) = &cand.grounding_metadata {
                                img_google.insert("groundingMetadata".into(), gm.clone());
                            }
                            if let Some(sig) = &part.thought_signature {
                                img_google.insert("thoughtSignature".into(), json!(sig));
                            }
                            let mut img_native = NativeMetadata::new();
                            img_native.insert("google".into(), img_google);
                            let asset = decoded_asset(
                                |msg| output.invalid(msg),
                                &format!("{} candidate {cand_idx} part {part_idx}", ROUTE.name),
                                &inline.data,
                                Some(&inline.mime_type),
                                None,
                                Some(img_native),
                            )?;
                            images.push(asset);
                        }
                    } else {
                        let mut pm = Map::new();
                        pm.insert("type".into(), json!("text"));
                        if let Some(t) = &part.text {
                            pm.insert("text".into(), json!(t));
                        }
                        if let Some(th) = part.thought {
                            pm.insert("thought".into(), json!(th));
                        }
                        if let Some(sig) = &part.thought_signature {
                            pm.insert("thoughtSignature".into(), json!(sig));
                        }
                        part_meta.push(Value::Object(pm));
                    }
                }

                let mut cm = Map::new();
                cm.insert("index".into(), json!(effective_index));
                if let Some(fr) = &cand.finish_reason {
                    cm.insert("finishReason".into(), json!(fr));
                }
                if let Some(fm) = &cand.finish_message {
                    cm.insert("finishMessage".into(), json!(fm));
                }
                if let Some(sr) = &cand.safety_ratings {
                    cm.insert("safetyRatings".into(), sr.clone());
                }
                if let Some(cit) = &cand.citation_metadata {
                    cm.insert("citationMetadata".into(), cit.clone());
                }
                if let Some(gm) = &cand.grounding_metadata {
                    cm.insert("groundingMetadata".into(), gm.clone());
                }
                cm.insert("parts".into(), Value::Array(part_meta));
                candidate_metadata.push(Value::Object(cm));
            }

            if images.is_empty() {
                let finish_reasons: Vec<&str> = candidates
                    .iter()
                    .filter_map(|c| c.finish_reason.as_deref())
                    .collect();
                if finish_reasons.iter().any(|r| is_gemini_content_filtered(r)) {
                    return Err(output.content_policy(format!(
                        "{} withheld its images (finish reasons: {})",
                        ROUTE.name,
                        finish_reasons.join(", ")
                    )));
                }
                if let Some(pf) = &decoded.prompt_feedback
                    && let Some(reason) = pf.get("blockReason").and_then(Value::as_str)
                {
                    let detail = pf
                        .get("blockReasonMessage")
                        .and_then(Value::as_str)
                        .map(|m| format!(": {m}"))
                        .unwrap_or_default();
                    return Err(output.content_policy(format!(
                        "{} blocked the request ({reason}){detail}",
                        ROUTE.name
                    )));
                }
                let reply = candidates
                    .iter()
                    .flat_map(|c| {
                        c.content
                            .as_ref()
                            .map(|x| x.parts.as_slice())
                            .unwrap_or(&[])
                    })
                    .find(|p| {
                        p.thought != Some(true)
                            && p.text.as_deref().is_some_and(|t| !t.trim().is_empty())
                    })
                    .and_then(|p| p.text.as_deref())
                    .map(str::trim);
                let reasons_str = if finish_reasons.is_empty() {
                    String::new()
                } else {
                    format!(" (finish reasons: {})", finish_reasons.join(", "))
                };
                let tail = match reply {
                    Some(text) => format!(": {text}"),
                    None => "; inspect body for prompt feedback and candidate details".into(),
                };
                return Err(output.invalid(format!(
                    "{} returned no final images{reasons_str}{tail}",
                    ROUTE.name
                )));
            }

            let usage = decoded.usage_metadata.as_ref().map(parse_google_usage);

            let mut google_meta = Map::new();
            if let Some(mv) = decoded.model_version {
                google_meta.insert("modelVersion".into(), Value::String(mv));
            }
            if let Some(rid) = decoded.response_id {
                google_meta.insert("responseId".into(), Value::String(rid));
            }
            if let Some(pf) = decoded.prompt_feedback {
                google_meta.insert("promptFeedback".into(), pf);
            }
            google_meta.insert("candidates".into(), Value::Array(candidate_metadata));
            let mut native = NativeMetadata::new();
            native.insert("google".into(), google_meta);

            Ok(ImageResponse {
                images,
                usage,
                native: Some(native),
                warnings: None,
            })
        })
    }
}

fn parse_google_usage(raw: &Map<String, Value>) -> Usage {
    let prompt = raw.get("promptTokenCount").and_then(Value::as_u64);
    let cached = raw.get("cachedContentTokenCount").and_then(Value::as_u64);
    let candidates = raw.get("candidatesTokenCount").and_then(Value::as_u64);
    let thoughts = raw.get("thoughtsTokenCount").and_then(Value::as_u64);
    let reported_total = raw.get("totalTokenCount").and_then(Value::as_u64);
    let output_tokens = candidates.map(|c| c.saturating_add(thoughts.unwrap_or(0)));

    let parse_details = |key: &str| -> Vec<(String, Option<u64>)> {
        raw.get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let obj = item.as_object()?;
                        let modality = obj.get("modality")?.as_str()?.to_owned();
                        let count = obj.get("tokenCount").and_then(Value::as_u64);
                        Some((modality, count))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mod_usage = modality_usage(
        &parse_details("promptTokensDetails"),
        &parse_details("candidatesTokensDetails"),
    );

    let mut native = NativeMetadata::new();
    native.insert("google".into(), raw.clone());

    Usage {
        input_tokens: prompt,
        non_cached_input_tokens: subtract_tokens(prompt, cached),
        cache_read_input_tokens: cached,
        output_tokens,
        reasoning_tokens: thoughts,
        total_tokens: total_tokens(prompt, output_tokens, reported_total),
        image: mod_usage.image,
        audio: mod_usage.audio,
        video: mod_usage.video,
        native: Some(native),
        ..Usage::default()
    }
}

#[derive(Debug, Deserialize)]
struct GoogleImageDoc {
    candidates: Option<Vec<GoogleCandidate>>,
    #[serde(rename = "usageMetadata")]
    usage_metadata: Option<Map<String, Value>>,
    #[serde(rename = "modelVersion")]
    model_version: Option<String>,
    #[serde(rename = "responseId")]
    response_id: Option<String>,
    #[serde(rename = "promptFeedback")]
    prompt_feedback: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct GoogleCandidate {
    index: Option<u64>,
    content: Option<GoogleContent>,
    #[serde(rename = "finishReason")]
    finish_reason: Option<String>,
    #[serde(rename = "finishMessage")]
    finish_message: Option<String>,
    #[serde(rename = "safetyRatings")]
    safety_ratings: Option<Value>,
    #[serde(rename = "citationMetadata")]
    citation_metadata: Option<Value>,
    #[serde(rename = "groundingMetadata")]
    grounding_metadata: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct GoogleContent {
    parts: Vec<GooglePart>,
}

#[derive(Debug, Deserialize)]
struct GooglePart {
    text: Option<String>,
    thought: Option<bool>,
    #[serde(rename = "thoughtSignature")]
    thought_signature: Option<String>,
    #[serde(rename = "inlineData")]
    inline_data: Option<GoogleInlineData>,
}

#[derive(Debug, Deserialize)]
struct GoogleInlineData {
    #[serde(rename = "mimeType")]
    mime_type: String,
    data: String,
}
