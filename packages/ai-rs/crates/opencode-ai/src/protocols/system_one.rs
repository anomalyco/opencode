//! System One wire protocol (`POST /systemone`).
//!
//! Port of `packages/ai/src/protocols/system-one.ts`. Shared by TypeSafeAI, OpenCode,
//! OpenRouter, DigitalOcean, Baseten, Cloudflare Run Decisions, and OpenAI-compatible hosts.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::api::{Api, DecisionProtocol};
use crate::error::{AiError, AiErrorReason, Result};
use crate::media::decision::{
    ChoiceProbability, ChoiceValue, DecisionAnswer, DecisionErrorReason, DecisionPart,
    DecisionQuestion, DecisionRequest, DecisionResponse, ScoreProbability,
};
use crate::protocols::shared::{
    merge_json_records, require_inline_media, total_tokens, validate_probability,
};
use crate::schema::events::{Usage, UsageCost, UsageCostSource};
use crate::schema::media::{MediaAsset, MediaKind};
use crate::schema::options::MediaInput;

const ID: &str = "system-one";
const NAME: &str = "System One";
pub const DEFAULT_BASE_URL: &str = "https://api.typesafe.ai/v1";
pub const PATH: &str = "/systemone";

/// Media placement mode for System One hosts (`state.messages` is Baseten's own placement).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemOneMediaInput {
    Assets,
    State,
    Root,
    StateMessages,
}

impl From<MediaInput> for SystemOneMediaInput {
    fn from(value: MediaInput) -> Self {
        match value {
            MediaInput::Assets => Self::Assets,
            MediaInput::State => Self::State,
            MediaInput::Root => Self::Root,
        }
    }
}

/// System One wire protocol implementation.
pub struct SystemOneProtocol;

/// Construct the canonical `system-one` [`Api`] handle.
pub fn api() -> Api {
    Api::decision(ID, Arc::new(SystemOneProtocol))
}

/// Baseten's System One protocol variant placing media in `state.messages`.
pub struct BasetenSystemOneProtocol;

/// Construct Baseten's `baseten-system-one` [`Api`] handle.
pub fn baseten_api() -> Api {
    Api::decision("baseten-system-one", Arc::new(BasetenSystemOneProtocol))
}

impl DecisionProtocol for BasetenSystemOneProtocol {
    fn id(&self) -> &'static str {
        "baseten-system-one"
    }

    fn path(&self, _model_id: &str) -> String {
        PATH.to_owned()
    }

    fn inline_media(&self) -> bool {
        true
    }

    fn encode_request(&self, request: &DecisionRequest) -> Result<Map<String, Value>> {
        let mut body = encode_body(request, SystemOneMediaInput::StateMessages)?;
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        Ok(body)
    }

    fn decode_response(&self, request: &DecisionRequest, body: &str) -> Result<DecisionResponse> {
        let parsed: WireResponse = serde_json::from_str(body).map_err(|err| {
            AiError::invalid_output(
                "baseten-system-one",
                format!("{NAME} returned an invalid response: {err}"),
                Some(body.to_owned()),
            )
        })?;
        to_response(
            parsed,
            request,
            request.model.metadata_key(),
            "baseten-system-one",
            body,
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub(crate) enum WireAnswer {
    Noul {
        noul: f64,
    },
    Choice {
        choice: String,
        probabilities: Map<String, Value>,
        confidence: f64,
    },
    Score {
        score: f64,
        probabilities: Map<String, Value>,
        confidence: f64,
    },
    Refusal {
        message: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
pub(crate) struct WireResponse {
    pub model: String,
    pub answers: BTreeMap<String, WireAnswer>,
    pub usage: Option<Map<String, Value>>,
    pub id: Option<String>,
    pub provider: Option<String>,
    pub provider_metadata: Option<BTreeMap<String, Map<String, Value>>>,
}

impl DecisionProtocol for SystemOneProtocol {
    fn id(&self) -> &'static str {
        ID
    }

    fn path(&self, _model_id: &str) -> String {
        PATH.to_owned()
    }

    fn inline_media(&self) -> bool {
        true
    }

    fn encode_request(&self, request: &DecisionRequest) -> Result<Map<String, Value>> {
        let mut body = encode_body(request, SystemOneMediaInput::Assets)?;
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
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
        to_response(parsed, request, request.model.metadata_key(), ID, body)
    }
}

/// Encode the System One body without `model`; media goes where `compatibility.media_input` says,
/// falling back to `fallback`.
pub(crate) fn encode_body(
    request: &DecisionRequest,
    fallback: SystemOneMediaInput,
) -> Result<Map<String, Value>> {
    let questions = encode_questions(&request.questions)?;
    let media_input = request
        .model
        .compatibility()
        .media_input
        .map(SystemOneMediaInput::from)
        .unwrap_or(fallback);
    let placed = place_media(request, media_input)?;

    let mut out = merge_json_records(&request.native, request.http.body.as_ref());
    for (k, v) in placed {
        out.insert(k, v);
    }
    out.insert("questions".into(), Value::Object(questions));
    Ok(out)
}

/// Encode decision questions into System One's `{ [name]: question }` wire map.
pub(crate) fn encode_questions(questions: &[DecisionQuestion]) -> Result<Map<String, Value>> {
    let mut map = Map::new();
    for question in questions {
        match question {
            DecisionQuestion::Predicate {
                name,
                instructions,
                criteria,
            } => {
                let mut obj = Map::new();
                obj.insert("type".into(), Value::String("noul".into()));
                obj.insert("instructions".into(), Value::String(instructions.clone()));
                if let Some(c) = criteria {
                    let mut c_obj = Map::new();
                    if let Some(t) = &c.when_true {
                        c_obj.insert("true".into(), Value::String(t.clone()));
                    }
                    if let Some(f) = &c.when_false {
                        c_obj.insert("false".into(), Value::String(f.clone()));
                    }
                    obj.insert("criteria".into(), Value::Object(c_obj));
                }
                map.insert(name.clone(), Value::Object(obj));
            }
            DecisionQuestion::Score {
                name,
                instructions,
                levels,
            } => {
                let criteria: Vec<Value> = levels
                    .iter()
                    .map(|level| match &level.description {
                        Some(desc) => Value::String(format!("{}: {desc}", level.label)),
                        None => Value::String(level.label.clone()),
                    })
                    .collect();
                map.insert(
                    name.clone(),
                    json!({
                        "type": "score",
                        "instructions": instructions,
                        "criteria": criteria,
                    }),
                );
            }
            DecisionQuestion::Choice {
                name,
                instructions,
                choices,
            } => {
                let mut seen = HashSet::with_capacity(choices.len());
                let mut criteria = Map::new();
                for choice in choices {
                    let key = choice.value.as_key().into_owned();
                    if !seen.insert(key.clone()) {
                        return Err(AiError::invalid_request(format!(
                            "Decision choice options are sent as string keys; \"{name}\" has a boolean and a string with the same text"
                        )));
                    }
                    criteria.insert(
                        key,
                        Value::String(choice.description.clone().unwrap_or_default()),
                    );
                }
                map.insert(
                    name.clone(),
                    json!({
                        "type": "choice",
                        "instructions": instructions,
                        "criteria": criteria,
                    }),
                );
            }
        }
    }
    Ok(map)
}

fn place_media(
    request: &DecisionRequest,
    media_input: SystemOneMediaInput,
) -> Result<Map<String, Value>> {
    let parts = &request.input;
    let unsupported = |asset: &MediaAsset, accepted: &str| {
        AiError::new(AiErrorReason::Unsupported {
            message: format!("{NAME} takes {accepted} here; got {}", asset.media_type),
            operation: "decision.media".into(),
            provider: Some(request.model.provider().to_owned()),
            route: Some(request.model.api().name().to_owned()),
        })
    };

    let media: Vec<&MediaAsset> = parts
        .iter()
        .filter_map(|p| match p {
            DecisionPart::Media { media, .. } => Some(media),
            _ => None,
        })
        .collect();

    if media.is_empty() {
        let items: Vec<Value> = parts.iter().filter_map(plain_part).collect();
        let mut out = Map::new();
        out.insert("state".into(), lone_or_list(items));
        return Ok(out);
    }

    match media_input {
        SystemOneMediaInput::State => {
            let mut items = Vec::with_capacity(parts.len());
            for part in parts {
                items.push(state_item(part, &unsupported, true)?);
            }
            let mut out = Map::new();
            out.insert("state".into(), Value::Array(items));
            Ok(out)
        }
        SystemOneMediaInput::StateMessages => {
            let mut content = Vec::with_capacity(parts.len());
            for part in parts {
                match part {
                    DecisionPart::Media { .. } => {
                        content.push(state_item(part, &unsupported, false)?);
                    }
                    DecisionPart::Text { text } => {
                        content.push(json!({ "type": "text", "text": text }));
                    }
                    DecisionPart::Json { value } => {
                        let serialized = serde_json::to_string(value).map_err(|err| {
                            AiError::invalid_request(format!("Failed to encode JSON input: {err}"))
                        })?;
                        content.push(json!({ "type": "text", "text": serialized }));
                    }
                }
            }
            let mut out = Map::new();
            out.insert(
                "state".into(),
                json!({ "messages": [{ "role": "user", "content": content }] }),
            );
            Ok(out)
        }
        SystemOneMediaInput::Root => {
            let mut images = Vec::new();
            let mut audio = Vec::new();
            let mut videos = Vec::new();
            for asset in &media {
                match asset.kind() {
                    MediaKind::Image => {
                        images.push(Value::String(require_inline_media(NAME, asset)?.data_url));
                    }
                    MediaKind::Audio => {
                        audio.push(Value::String(require_inline_media(NAME, asset)?.data_url));
                    }
                    MediaKind::Video => {
                        videos.push(Value::String(require_inline_media(NAME, asset)?.data_url));
                    }
                    MediaKind::Document | MediaKind::Other => {
                        return Err(unsupported(asset, "images, audio and video"));
                    }
                }
            }
            let non_media: Vec<Value> = parts
                .iter()
                .filter(|p| !matches!(p, DecisionPart::Media { .. }))
                .filter_map(plain_part)
                .collect();
            let mut out = Map::new();
            out.insert("state".into(), lone_or_list(non_media));
            if !images.is_empty() {
                out.insert("images".into(), Value::Array(images));
            }
            if !audio.is_empty() {
                out.insert("audio".into(), Value::Array(audio));
            }
            if !videos.is_empty() {
                out.insert("videos".into(), Value::Array(videos));
            }
            Ok(out)
        }
        SystemOneMediaInput::Assets => {
            for asset in &media {
                if asset.kind() != MediaKind::Image {
                    return Err(unsupported(asset, "images"));
                }
            }
            let mut items = Vec::with_capacity(parts.len());
            let mut assets = Map::new();
            let mut next_idx = 1usize;
            for part in parts {
                match part {
                    DecisionPart::Media { media, .. } => {
                        let inline = require_inline_media(NAME, media)?;
                        let reference = format!("<image-{next_idx}>");
                        next_idx += 1;
                        let format = inline
                            .media_type
                            .strip_prefix("image/")
                            .unwrap_or(&inline.media_type);
                        assets.insert(
                            reference.clone(),
                            json!({
                                "type": "image",
                                "format": format,
                                "data_base64": inline.base64,
                            }),
                        );
                        items.push(Value::String(reference));
                    }
                    _ => {
                        if let Some(v) = plain_part(part) {
                            items.push(v);
                        }
                    }
                }
            }
            let mut out = Map::new();
            out.insert("state".into(), Value::Array(items));
            out.insert("assets".into(), Value::Object(assets));
            Ok(out)
        }
    }
}

fn lone_or_list(mut items: Vec<Value>) -> Value {
    if items.len() == 1 {
        items.pop().unwrap_or(Value::Null)
    } else {
        Value::Array(items)
    }
}

fn plain_part(part: &DecisionPart) -> Option<Value> {
    match part {
        DecisionPart::Text { text } => Some(Value::String(text.clone())),
        DecisionPart::Json { value } => Some(value.clone()),
        DecisionPart::Media { .. } => None,
    }
}

fn state_item(
    part: &DecisionPart,
    unsupported: &dyn Fn(&MediaAsset, &str) -> AiError,
    files: bool,
) -> Result<Value> {
    let DecisionPart::Media { media, filename } = part else {
        return Ok(plain_part(part).unwrap_or(Value::Null));
    };
    let kind = media.kind();
    if !files && !matches!(kind, MediaKind::Image | MediaKind::Audio | MediaKind::Video) {
        return Err(unsupported(media, "images, audio and video"));
    }
    let inline = require_inline_media(NAME, media)?;
    match kind {
        MediaKind::Image => Ok(json!({
            "type": "image_url",
            "image_url": { "url": inline.data_url }
        })),
        MediaKind::Video => Ok(json!({
            "type": "video_url",
            "video_url": { "url": inline.data_url }
        })),
        MediaKind::Audio => {
            let subtype = inline
                .media_type
                .strip_prefix("audio/")
                .unwrap_or(&inline.media_type)
                .to_ascii_lowercase();
            let format = match subtype.as_str() {
                "x-wav" | "wave" | "vnd.wave" => "wav",
                "x-m4a" => "m4a",
                "x-aiff" => "aiff",
                "x-flac" => "flac",
                other => other,
            };
            Ok(json!({
                "type": "input_audio",
                "input_audio": { "data": inline.base64, "format": format }
            }))
        }
        MediaKind::Document | MediaKind::Other => {
            let mut file = Map::new();
            file.insert("file_data".into(), Value::String(inline.data_url));
            if let Some(name) = filename {
                file.insert("filename".into(), Value::String(name.clone()));
            }
            Ok(json!({ "type": "file", "file": file }))
        }
    }
}

pub(crate) fn to_response(
    data: WireResponse,
    request: &DecisionRequest,
    metadata_key: &str,
    route_id: &str,
    raw_body: &str,
) -> Result<DecisionResponse> {
    if data.answers.len() != request.questions.len() {
        return Err(AiError::invalid_output(
            route_id,
            "System One answers do not match the requested questions",
            Some(raw_body.to_owned()),
        ));
    }

    let answers = request
        .questions
        .iter()
        .map(|question| {
            let wire = data.answers.get(question.name()).ok_or_else(|| {
                AiError::invalid_output(
                    route_id,
                    "System One answers do not match the requested questions",
                    Some(raw_body.to_owned()),
                )
            })?;
            to_answer(question, wire, route_id, raw_body)
        })
        .collect::<Result<Vec<_>>>()?;

    let usage = data.usage.as_ref().map(|u| {
        let input_tokens = u.get("input_tokens").and_then(Value::as_u64);
        let output_tokens = u.get("output_tokens").and_then(Value::as_u64);
        let cost = u.get("cost").and_then(Value::as_f64).map(|usd| UsageCost {
            usd,
            source: UsageCostSource::Provider,
        });
        Usage {
            input_tokens,
            output_tokens,
            total_tokens: total_tokens(input_tokens, output_tokens, None),
            cost,
            ..Default::default()
        }
    });

    let mut provider_meta = Map::new();
    provider_meta.insert("model".into(), Value::String(data.model));
    if let Some(raw_usage) = data.usage {
        provider_meta.insert("usage".into(), Value::Object(raw_usage));
    }
    if let Some(id) = data.id {
        provider_meta.insert("responseId".into(), Value::String(id));
    }
    if let Some(provider) = data.provider {
        provider_meta.insert("provider".into(), Value::String(provider));
    }
    if let Some(mut extra) = data
        .provider_metadata
        .and_then(|mut m| m.remove(metadata_key))
    {
        provider_meta.append(&mut extra);
    }

    let mut native = BTreeMap::new();
    native.insert(metadata_key.to_owned(), provider_meta);

    Ok(DecisionResponse {
        answers,
        usage,
        native: Some(native),
    })
}

pub(crate) fn to_answer(
    question: &DecisionQuestion,
    answer: &WireAnswer,
    route_id: &str,
    raw_body: &str,
) -> Result<DecisionAnswer> {
    match answer {
        WireAnswer::Refusal { message } => Ok(DecisionAnswer::Error {
            name: question.name().to_owned(),
            reason: DecisionErrorReason::Refusal,
            raw: None,
            message: message.clone(),
        }),
        WireAnswer::Noul { noul } => Ok(DecisionAnswer::Predicate {
            name: question.name().to_owned(),
            probability: validate_probability(*noul, route_id, raw_body)?,
        }),
        WireAnswer::Choice {
            choice,
            probabilities,
            confidence,
        } => {
            let choices = match question {
                DecisionQuestion::Choice { choices, .. } => choices.as_slice(),
                _ => &[],
            };
            let resolve_value = |key: &str| -> ChoiceValue {
                choices
                    .iter()
                    .find(|c| c.value.as_key() == key)
                    .map(|c| c.value.clone())
                    .unwrap_or_else(|| ChoiceValue::String(key.to_owned()))
            };
            let rank = |key: &str| -> usize {
                choices
                    .iter()
                    .position(|c| c.value.as_key() == key)
                    .unwrap_or(choices.len())
            };

            let mut entries: Vec<(&str, f64)> = Vec::with_capacity(probabilities.len());
            for (k, v) in probabilities {
                let p = v.as_f64().ok_or_else(|| {
                    AiError::invalid_output(
                        route_id,
                        format!("Expected numeric probability for choice `{k}`"),
                        Some(raw_body.to_owned()),
                    )
                })?;
                entries.push((k.as_str(), validate_probability(p, route_id, raw_body)?));
            }
            entries.sort_by_key(|(k, _)| rank(k));

            Ok(DecisionAnswer::Choice {
                name: question.name().to_owned(),
                choice: resolve_value(choice),
                probabilities: entries
                    .into_iter()
                    .map(|(k, probability)| ChoiceProbability {
                        value: resolve_value(k),
                        probability,
                    })
                    .collect(),
                confidence: validate_probability(*confidence, route_id, raw_body)?,
            })
        }
        WireAnswer::Score {
            score,
            probabilities,
            confidence,
        } => {
            let levels = match question {
                DecisionQuestion::Score { levels, .. } => levels.as_slice(),
                _ => &[],
            };
            let mut entries: Vec<ScoreProbability> = Vec::with_capacity(probabilities.len());
            for (k, v) in probabilities {
                let idx = k.parse::<i64>().map_err(|_| {
                    AiError::invalid_output(
                        route_id,
                        format!("Expected integer score key, got `{k}`"),
                        Some(raw_body.to_owned()),
                    )
                })?;
                let p = v.as_f64().ok_or_else(|| {
                    AiError::invalid_output(
                        route_id,
                        format!("Expected numeric probability for score `{k}`"),
                        Some(raw_body.to_owned()),
                    )
                })?;
                let label = usize::try_from(idx)
                    .ok()
                    .and_then(|i| levels.get(i))
                    .map(|l| l.label.clone())
                    .unwrap_or_else(|| k.clone());
                entries.push(ScoreProbability {
                    value: idx,
                    label,
                    probability: validate_probability(p, route_id, raw_body)?,
                });
            }
            entries.sort_by_key(|e| e.value);

            Ok(DecisionAnswer::Score {
                name: question.name().to_owned(),
                score: *score,
                probabilities: entries,
                confidence: validate_probability(*confidence, route_id, raw_body)?,
            })
        }
    }
}
