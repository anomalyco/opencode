//! OpenAI Decisions wire protocol (`POST /decisions`).
//!
//! Port of `packages/ai/src/protocols/openai-decisions.ts`. Shared by OpenAI, Vercel AI Gateway,
//! and OpenCode (`/decisions`).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::{Api, DecisionProtocol};
use crate::error::{AiError, AiErrorReason, Result};
use crate::media::decision::{
    ChoiceProbability, ChoiceValue, DecisionAnswer, DecisionErrorReason, DecisionPart,
    DecisionQuestion, DecisionRequest, DecisionResponse, ScoreProbability,
};
use crate::protocols::shared::{
    media_reference, merge_json_records, reported_billing, subtract_tokens, sum_tokens,
    total_tokens, validate_probability,
};
use crate::schema::events::Usage;
use crate::schema::media::MediaKind;
use crate::schema::options::NativeMap;

const ID: &str = "openai-decisions";
const NAME: &str = "OpenAI Decisions";
pub const PATH: &str = "/decisions";

/// Typed prompt-cache options for OpenAI `/decisions`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PromptCacheOptions {
    /// Mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Requested cache lifetime (for example `5m` or `1h`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

impl PromptCacheOptions {
    /// Create a new `PromptCacheOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set mode.
    pub fn mode(mut self, mode: impl Into<String>) -> Self {
        self.mode = Some(mode.into());
        self
    }

    /// Set ttl.
    pub fn ttl(mut self, ttl: impl Into<String>) -> Self {
        self.ttl = Some(ttl.into());
        self
    }
}

/// Typed options for OpenAI `/decisions`. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OpenAiDecisionOptions {
    /// Prompt cache key.
    #[serde(rename = "promptCacheKey", skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    /// Prompt cache options.
    #[serde(rename = "promptCacheOptions", skip_serializing_if = "Option::is_none")]
    pub prompt_cache_options: Option<PromptCacheOptions>,
    /// Safety identifier.
    #[serde(rename = "safetyIdentifier", skip_serializing_if = "Option::is_none")]
    pub safety_identifier: Option<String>,
}

impl OpenAiDecisionOptions {
    /// Create a new `OpenAiDecisionOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set prompt cache key.
    pub fn prompt_cache_key(mut self, prompt_cache_key: impl Into<String>) -> Self {
        self.prompt_cache_key = Some(prompt_cache_key.into());
        self
    }

    /// Set prompt cache options.
    pub fn prompt_cache_options(mut self, prompt_cache_options: PromptCacheOptions) -> Self {
        self.prompt_cache_options = Some(prompt_cache_options);
        self
    }

    /// Set safety identifier.
    pub fn safety_identifier(mut self, safety_identifier: impl Into<String>) -> Self {
        self.safety_identifier = Some(safety_identifier.into());
        self
    }
}

impl From<OpenAiDecisionOptions> for NativeMap {
    fn from(opts: OpenAiDecisionOptions) -> Self {
        match serde_json::to_value(opts) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// OpenAI `/decisions` protocol implementation.
pub struct OpenAiDecisionsProtocol;

/// Construct the canonical `openai-decisions` [`Api`] handle.
pub fn api() -> Api {
    Api::decision(ID, Arc::new(OpenAiDecisionsProtocol))
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum WireAnswer {
    Predicate {
        name: String,
        probability: f64,
    },
    Choice {
        name: String,
        choice: ChoiceValue,
        probabilities: Vec<ChoiceProbability>,
        confidence: f64,
    },
    Score {
        name: String,
        score: f64,
        probabilities: Vec<ScoreProbability>,
        confidence: f64,
    },
    Refusal {
        name: String,
        message: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
struct WireResponse {
    model: String,
    answers: Vec<WireAnswer>,
    usage: Option<Map<String, Value>>,
}

impl DecisionProtocol for OpenAiDecisionsProtocol {
    fn id(&self) -> &'static str {
        ID
    }

    fn path(&self, _model_id: &str) -> String {
        PATH.to_owned()
    }

    fn encode_request(&self, request: &DecisionRequest) -> Result<Map<String, Value>> {
        let mut native_base = Map::new();
        for (k, v) in &request.native_raw {
            match k.as_str() {
                "promptCacheKey" => {
                    let s = v.as_str().ok_or_else(|| {
                        AiError::invalid_request("promptCacheKey must be a string")
                    })?;
                    native_base.insert("prompt_cache_key".into(), Value::String(s.to_owned()));
                }
                "promptCacheOptions" => {
                    let _: PromptCacheOptions =
                        PromptCacheOptions::deserialize(v).map_err(|err| {
                            AiError::invalid_request(format!("Invalid promptCacheOptions: {err}"))
                        })?;
                    native_base.insert("prompt_cache_options".into(), v.clone());
                }
                "safetyIdentifier" => {
                    let s = v.as_str().ok_or_else(|| {
                        AiError::invalid_request("safetyIdentifier must be a string")
                    })?;
                    native_base.insert("safety_identifier".into(), Value::String(s.to_owned()));
                }
                _ => {
                    native_base.insert(k.clone(), v.clone());
                }
            }
        }

        let mut content = Vec::with_capacity(request.input.len());
        for part in &request.input {
            content.push(encode_input_part(request, part)?);
        }

        let questions: Vec<Value> = request.questions.iter().map(encode_question).collect();

        let mut body = merge_json_records(&native_base, request.http.body_object()?);
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert(
            "input".into(),
            json!([{ "role": "user", "content": content }]),
        );
        body.insert("questions".into(), Value::Array(questions));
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

        let mut decoded = Vec::with_capacity(parsed.answers.len());
        for wire in parsed.answers {
            decoded.push(match wire {
                WireAnswer::Predicate { name, probability } => DecisionAnswer::Predicate {
                    name,
                    probability: validate_probability(probability, ID, body)?,
                },
                WireAnswer::Choice {
                    name,
                    choice,
                    probabilities,
                    confidence,
                } => {
                    for p in &probabilities {
                        validate_probability(p.probability, ID, body)?;
                    }
                    DecisionAnswer::Choice {
                        name,
                        choice,
                        probabilities,
                        confidence: validate_probability(confidence, ID, body)?,
                    }
                }
                WireAnswer::Score {
                    name,
                    score,
                    probabilities,
                    confidence,
                } => {
                    for p in &probabilities {
                        validate_probability(p.probability, ID, body)?;
                    }
                    DecisionAnswer::Score {
                        name,
                        score,
                        probabilities,
                        confidence: validate_probability(confidence, ID, body)?,
                    }
                }
                WireAnswer::Refusal { name, message } => DecisionAnswer::Error {
                    name,
                    reason: DecisionErrorReason::Refusal,
                    raw: None,
                    message,
                },
            });
        }

        // Restore question order by name when all answers match requested names.
        let mut by_name: HashMap<String, DecisionAnswer> = HashMap::with_capacity(decoded.len());
        let mut duplicate = false;
        for ans in decoded.iter().cloned() {
            if by_name.insert(ans.name().to_owned(), ans).is_some() {
                duplicate = true;
            }
        }
        let answers = if !duplicate && by_name.len() == request.questions.len() {
            let mut ordered = Vec::with_capacity(request.questions.len());
            let mut all_found = true;
            for q in &request.questions {
                if let Some(ans) = by_name.remove(q.name()) {
                    ordered.push(ans);
                } else {
                    all_found = false;
                    break;
                }
            }
            if all_found { ordered } else { decoded }
        } else {
            decoded
        };

        let metadata_key = request.model.metadata_key();
        let usage = parsed
            .usage
            .as_ref()
            .map(|u| map_responses_usage(u, metadata_key));

        let mut provider_meta = Map::new();
        provider_meta.insert("model".into(), Value::String(parsed.model));
        if let Some(raw_usage) = parsed.usage {
            provider_meta.insert("usage".into(), Value::Object(raw_usage));
        }
        let mut native = BTreeMap::new();
        native.insert(metadata_key.to_owned(), provider_meta);

        Ok(DecisionResponse {
            answers,
            usage,
            native: Some(native),
        })
    }
}

fn encode_input_part(request: &DecisionRequest, part: &DecisionPart) -> Result<Value> {
    match part {
        DecisionPart::Text { text } => Ok(json!({ "type": "input_text", "text": text })),
        DecisionPart::Json { value } => {
            let is_input_json = value.is_object()
                || value
                    .as_array()
                    .is_some_and(|arr| arr.iter().all(Value::is_object));
            if is_input_json {
                Ok(json!({ "type": "input_json", "data": value }))
            } else {
                let text = serde_json::to_string(value).map_err(|err| {
                    AiError::invalid_request(format!("Failed to encode JSON value: {err}"))
                })?;
                Ok(json!({ "type": "input_text", "text": text }))
            }
        }
        DecisionPart::Media { media, .. } => {
            let kind = media.kind();
            if kind != MediaKind::Image {
                return Err(AiError::new(
                    AiErrorReason::Unsupported {
                        operation: "decision.media".into(),
                        provider: Some(request.model.provider().to_owned()),
                        route: Some(request.model.api().name().to_owned()),
                    },
                    format!("{NAME} takes images only; got {} media", kind.as_str()),
                ));
            }
            let reference = media_reference(media, None, &format!("{NAME} image input"))?;
            Ok(json!({ "type": "input_image", "image_url": reference.value() }))
        }
    }
}

fn encode_question(question: &DecisionQuestion) -> Value {
    match question {
        DecisionQuestion::Choice {
            name,
            instructions,
            choices,
        } => {
            let wire_choices: Vec<Value> = choices
                .iter()
                .map(|c| {
                    json!({
                        "value": c.value,
                        "description": c.description.as_deref().unwrap_or(""),
                    })
                })
                .collect();
            json!({
                "name": name,
                "type": "choice",
                "instructions": instructions,
                "choices": wire_choices,
            })
        }
        DecisionQuestion::Score {
            name,
            instructions,
            levels,
        } => {
            json!({
                "name": name,
                "type": "score",
                "instructions": instructions,
                "levels": levels,
            })
        }
        DecisionQuestion::Predicate {
            name,
            instructions,
            criteria,
        } => {
            let mut meanings = Vec::new();
            if let Some(c) = criteria {
                if let Some(t) = &c.when_true {
                    meanings.push(format!("True means: {t}"));
                }
                if let Some(f) = &c.when_false {
                    meanings.push(format!("False means: {f}"));
                }
            }
            let full_instructions = if meanings.is_empty() {
                instructions.clone()
            } else {
                format!("{instructions}\n\n{}", meanings.join("\n"))
            };
            json!({
                "name": name,
                "type": "predicate",
                "instructions": full_instructions,
            })
        }
    }
}

fn map_responses_usage(raw: &Map<String, Value>, metadata_key: &str) -> Usage {
    let input_tokens = raw.get("input_tokens").and_then(Value::as_u64);
    let output_tokens = raw.get("output_tokens").and_then(Value::as_u64);
    let reported_total = raw.get("total_tokens").and_then(Value::as_u64);
    let cached = raw
        .get("input_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64);
    let cache_write = raw
        .get("input_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(Value::as_u64);
    let reasoning = raw
        .get("output_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64);
    let non_cached = subtract_tokens(input_tokens, sum_tokens(cached, cache_write));

    let mut native = BTreeMap::new();
    native.insert(metadata_key.to_owned(), raw.clone());

    Usage {
        input_tokens,
        output_tokens,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cached,
        cache_write_input_tokens: cache_write,
        reasoning_tokens: reasoning,
        total_tokens: total_tokens(input_tokens, output_tokens, reported_total),
        cost: reported_billing(raw, &[]),
        native: Some(native),
        ..Default::default()
    }
}
