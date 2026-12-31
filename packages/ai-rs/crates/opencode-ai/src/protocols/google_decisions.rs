//! Google Decisions wire protocol (`POST /decisions`).
//!
//! Port of `packages/ai/src/protocols/google-decisions.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::{Api, DecisionProtocol};
use crate::error::{AiError, AiErrorReason, Result};
use crate::media::decision::{DecisionPart, DecisionQuestion, DecisionRequest, DecisionResponse};
use crate::protocols::shared::{ModalityTokens, merge_json_records, modality_usage, total_tokens};
use crate::protocols::system_one;
use crate::schema::events::Usage;
use crate::schema::media::{MediaAsset, MediaKind, MediaSource};
use crate::schema::options::NativeMap;

const ID: &str = "google-decisions";
const NAME: &str = "Google Decisions";
pub const PATH: &str = "/decisions";

/// Typed options for Google `/decisions`. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleDecisionOptions {
    /// Token budget for image and video inputs (`"low"`, `"medium"`, `"high"`, `"ultra_high"`).
    /// `"ultra_high"` applies to images only.
    #[serde(rename = "mediaResolution", skip_serializing_if = "Option::is_none")]
    pub media_resolution: Option<String>,
}

impl GoogleDecisionOptions {
    /// Create a new `GoogleDecisionOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set media resolution.
    pub fn media_resolution(mut self, media_resolution: impl Into<String>) -> Self {
        self.media_resolution = Some(media_resolution.into());
        self
    }
}

impl From<GoogleDecisionOptions> for NativeMap {
    fn from(opts: GoogleDecisionOptions) -> Self {
        match serde_json::to_value(opts) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// Google `/decisions` protocol implementation.
pub struct GoogleDecisionsProtocol;

/// Construct the canonical `google-decisions` [`Api`] handle.
pub fn api() -> Api {
    Api::decision(ID, Arc::new(GoogleDecisionsProtocol))
}

#[derive(Debug, Deserialize)]
struct WireResponse {
    answers: BTreeMap<String, system_one::WireAnswer>,
    usage: Option<Map<String, Value>>,
}

impl DecisionProtocol for GoogleDecisionsProtocol {
    fn id(&self) -> &'static str {
        ID
    }

    fn path(&self, _model_id: &str) -> String {
        PATH.to_owned()
    }

    fn encode_request(&self, request: &DecisionRequest) -> Result<Map<String, Value>> {
        let mut resolution: Option<String> = None;
        let mut passthrough = Map::new();
        for (k, v) in &request.native_raw {
            if k == "mediaResolution" {
                let s = v
                    .as_str()
                    .ok_or_else(|| AiError::invalid_request("mediaResolution must be a string"))?;
                resolution = Some(s.to_owned());
            } else {
                passthrough.insert(k.clone(), v.clone());
            }
        }

        let mut blocks = Vec::with_capacity(request.input.len());
        for part in &request.input {
            blocks.push(encode_input_part(request, part, resolution.as_deref())?);
        }
        separate_adjacent_text(&mut blocks);

        let mut questions = system_one::encode_questions(&request.questions)?;
        // Google names System One's predicate criteria `true_description` and `false_description`.
        for question in &request.questions {
            if let DecisionQuestion::Predicate {
                name,
                instructions,
                criteria: Some(c),
            } = question
            {
                let mut c_obj = Map::new();
                if let Some(t) = &c.when_true {
                    c_obj.insert("true_description".into(), Value::String(t.clone()));
                }
                if let Some(f) = &c.when_false {
                    c_obj.insert("false_description".into(), Value::String(f.clone()));
                }
                questions.insert(
                    name.clone(),
                    json!({
                        "type": "noul",
                        "instructions": instructions,
                        "criteria": c_obj,
                    }),
                );
            }
        }

        let mut body = merge_json_records(&passthrough, request.http.body_object()?);
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("input".into(), Value::Array(blocks));
        body.insert("questions".into(), Value::Object(questions));
        Ok(body)
    }

    fn decode_response(&self, request: &DecisionRequest, body: &str) -> Result<DecisionResponse> {
        let parsed: WireResponse = serde_json::from_str(body).map_err(|err| {
            AiError::invalid_output(
                ID,
                format!("{NAME} returned an invalid response: {err}"),
                Some(body.to_owned()),
            )
        })?;

        if parsed.answers.len() != request.questions.len() {
            return Err(AiError::invalid_output(
                ID,
                format!("{NAME} answers do not match the requested questions"),
                Some(body.to_owned()),
            ));
        }

        let answers = request
            .questions
            .iter()
            .map(|question| {
                let wire = parsed.answers.get(question.name()).ok_or_else(|| {
                    AiError::invalid_output(
                        ID,
                        format!("{NAME} answers do not match the requested questions"),
                        Some(body.to_owned()),
                    )
                })?;
                system_one::to_answer(question, wire, ID, body)
            })
            .collect::<Result<Vec<_>>>()?;

        let usage = parsed.usage.as_ref().map(|u| {
            let input_tokens = u.get("total_input_tokens").and_then(Value::as_u64);
            let output_tokens = u.get("total_output_tokens").and_then(Value::as_u64);
            let reported_total = u.get("total_tokens").and_then(Value::as_u64);
            let details: Vec<ModalityTokens> = u
                .get("input_tokens_by_modality")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            let obj = item.as_object()?;
                            let modality = obj.get("modality")?.as_str()?.to_owned();
                            let tokens = obj.get("tokens").and_then(Value::as_u64);
                            Some(ModalityTokens { modality, tokens })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mod_usage =
                modality_usage((!details.is_empty()).then_some(details.as_slice()), None);
            Usage {
                input_tokens,
                output_tokens,
                total_tokens: total_tokens(input_tokens, output_tokens, reported_total),
                image: mod_usage.image,
                audio: mod_usage.audio,
                video: mod_usage.video,
                ..Default::default()
            }
        });

        let native = parsed.usage.map(|raw_usage| {
            let mut provider_meta = Map::new();
            provider_meta.insert("usage".into(), Value::Object(raw_usage));
            let mut map = BTreeMap::new();
            map.insert(request.model.metadata_key().to_owned(), provider_meta);
            map
        });

        Ok(DecisionResponse {
            answers,
            usage,
            native,
        })
    }
}

fn encode_input_part(
    request: &DecisionRequest,
    part: &DecisionPart,
    resolution: Option<&str>,
) -> Result<Value> {
    match part {
        DecisionPart::Text { text } => Ok(json!({ "type": "text", "text": text })),
        DecisionPart::Json { value } => {
            let text = serde_json::to_string(value).map_err(|err| {
                AiError::invalid_request(format!("Failed to encode JSON input: {err}"))
            })?;
            Ok(json!({ "type": "text", "text": text }))
        }
        DecisionPart::Media { media, .. } => encode_media_part(request, media, resolution),
    }
}

/// Google joins adjacent text blocks with no separator, so each consecutive text block gets `\n`.
fn separate_adjacent_text(blocks: &mut [Value]) {
    let mut prev_is_text = false;
    for block in blocks.iter_mut() {
        let is_text = block.get("type").and_then(Value::as_str) == Some("text");
        if is_text
            && prev_is_text
            && let Some(obj) = block.as_object_mut()
            && let Some(Value::String(s)) = obj.get_mut("text")
        {
            s.insert(0, '\n');
        }
        prev_is_text = is_text;
    }
}

fn encode_media_part(
    request: &DecisionRequest,
    asset: &MediaAsset,
    resolution: Option<&str>,
) -> Result<Value> {
    let lower_mime = asset.media_type.to_ascii_lowercase();
    let block_type = match asset.kind() {
        MediaKind::Image => "image",
        MediaKind::Audio => "audio",
        MediaKind::Video => "video",
        _ if lower_mime == "application/pdf" => "document",
        _ => {
            return Err(AiError::new(
                AiErrorReason::Unsupported {
                    operation: "decision.media".into(),
                    provider: Some(request.model.provider().to_owned()),
                    route: Some(request.model.api().name().to_owned()),
                },
                format!(
                    "{NAME} takes images, audio, video and PDFs; got {}",
                    asset.media_type
                ),
            ));
        }
    };

    let mut block = Map::new();
    block.insert("type".into(), Value::String(block_type.into()));
    block.insert("mime_type".into(), Value::String(lower_mime));
    if let Some(res) = resolution
        && (block_type == "image" || (block_type == "video" && res != "ultra_high"))
    {
        block.insert("resolution".into(), Value::String(res.to_owned()));
    }

    if let Some(b64) = asset.inline_base64() {
        block.insert("data".into(), Value::String(b64));
        return Ok(Value::Object(block));
    }

    match &asset.source {
        // Google fetches URLs itself, so one that needs our download credentials can't be forwarded.
        MediaSource::Url { url }
            if url.to_ascii_lowercase().starts_with("https://")
                && asset.download_headers().is_empty() =>
        {
            block.insert("uri".into(), Value::String(url.clone()));
            Ok(Value::Object(block))
        }
        MediaSource::Ref { provider, id } if provider == "google" => {
            block.insert("uri".into(), Value::String(id.clone()));
            Ok(Value::Object(block))
        }
        other => {
            let source_type = match other {
                MediaSource::Url { .. } => "url",
                MediaSource::Ref { .. } => "ref",
                MediaSource::Bytes { .. } | MediaSource::Base64 { .. } => unreachable!(),
            };
            Err(AiError::invalid_request(format!(
                "{NAME} accepts inline media, public HTTPS URLs and Google Files API URIs; materialize {source_type} media first"
            )))
        }
    }
}
