//! Decision request/response schema, validation, inline-media materialization, and execution.
//!
//! Port of `packages/ai/src/decision.ts` and `packages/ai/src/decision-client.ts`.

use std::borrow::Cow;
use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::{ApiImpl, ApiKind};
use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, Result};
use crate::media::{merge_native_defaults, read_executed_body};
use crate::protocols::shared::{JsonRequestSpec, build_json_request};
use crate::provider::Model;
use crate::sanitize;
use crate::schema::events::Usage;
use crate::schema::media::{MediaAsset, MediaSource};
use crate::schema::native_options::DecisionNativeOptions;
use crate::schema::options::{HttpOptions, NativeMap, NativeMetadata, deep_merge_json};
use crate::secret::Secret;
use crate::transport::RequestExecutor;

/// One input item submitted to a decision model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum DecisionPart {
    /// Text variant.
    Text {
        /// Text content.
        text: String,
    },
    /// JSON variant.
    Json {
        /// Extracted or configured value.
        value: Value,
    },
    /// Media variant.
    Media {
        /// Attached media asset.
        media: MediaAsset,
        /// Filename.
        #[serde(skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
    },
}

impl DecisionPart {
    /// Text.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    /// JSON.
    pub fn json(value: impl Into<Value>) -> Self {
        Self::Json {
            value: value.into(),
        }
    }

    /// Media.
    pub fn media(media: MediaAsset) -> Self {
        Self::Media {
            media,
            filename: None,
        }
    }

    /// Media with filename.
    pub fn media_with_filename(media: MediaAsset, filename: impl Into<String>) -> Self {
        Self::Media {
            media,
            filename: Some(filename.into()),
        }
    }
}

/// Typed choice value: `ChoiceValue::Bool(true)` and `ChoiceValue::String("true")` are distinct.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
#[allow(clippy::exhaustive_enums, reason = "deliberately closed enum")]
pub enum ChoiceValue {
    /// Bool variant.
    Bool(bool),
    /// String variant.
    String(String),
}

impl ChoiceValue {
    /// String key used by wire protocols whose criteria are object keys (e.g. System One).
    pub fn as_key(&self) -> Cow<'_, str> {
        match self {
            Self::Bool(true) => Cow::Borrowed("true"),
            Self::Bool(false) => Cow::Borrowed("false"),
            Self::String(s) => Cow::Borrowed(s.as_str()),
        }
    }
}

impl From<bool> for ChoiceValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<&str> for ChoiceValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<String> for ChoiceValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

/// Optional truth/falsehood definitions for a [`DecisionQuestion::Predicate`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::exhaustive_structs,
    reason = "deliberately closed value struct"
)]
pub struct PredicateCriteria {
    /// When true.
    #[serde(rename = "true", skip_serializing_if = "Option::is_none")]
    pub when_true: Option<String>,
    /// When false.
    #[serde(rename = "false", skip_serializing_if = "Option::is_none")]
    pub when_false: Option<String>,
}

impl PredicateCriteria {
    /// Create a new `PredicateCriteria`.
    pub fn new(
        when_true: Option<impl Into<String>>,
        when_false: Option<impl Into<String>>,
    ) -> Self {
        Self {
            when_true: when_true.map(Into::into),
            when_false: when_false.map(Into::into),
        }
    }
}

/// One offered option on a [`DecisionQuestion::Choice`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::exhaustive_structs,
    reason = "deliberately closed value struct"
)]
pub struct ChoiceOption {
    /// Extracted or configured value.
    pub value: ChoiceValue,
    /// Human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl ChoiceOption {
    /// Create a new `ChoiceOption`.
    pub fn new(value: impl Into<ChoiceValue>) -> Self {
        Self {
            value: value.into(),
            description: None,
        }
    }

    /// Return a copy with updated description.
    pub fn with_description(value: impl Into<ChoiceValue>, description: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            description: Some(description.into()),
        }
    }
}

/// One ordered level on a [`DecisionQuestion::Score`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::exhaustive_structs,
    reason = "deliberately closed value struct"
)]
pub struct ScoreLevel {
    /// Human-readable level or option label.
    pub label: String,
    /// Human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl ScoreLevel {
    /// Create a new `ScoreLevel`.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            description: None,
        }
    }

    /// Return a copy with updated description.
    pub fn with_description(label: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            description: Some(description.into()),
        }
    }
}

/// Typed question posed to a decision model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum DecisionQuestion {
    /// Predicate variant.
    Predicate {
        /// Item or tool name.
        name: String,
        /// Guidance or style instructions for the model.
        instructions: String,
        /// Criteria.
        #[serde(skip_serializing_if = "Option::is_none")]
        criteria: Option<PredicateCriteria>,
    },
    /// Choice variant.
    Choice {
        /// Item or tool name.
        name: String,
        /// Guidance or style instructions for the model.
        instructions: String,
        /// Choices.
        choices: Vec<ChoiceOption>,
    },
    /// Score variant.
    Score {
        /// Item or tool name.
        name: String,
        /// Guidance or style instructions for the model.
        instructions: String,
        /// Levels.
        levels: Vec<ScoreLevel>,
    },
}

impl DecisionQuestion {
    /// Predicate.
    pub fn predicate(name: impl Into<String>, instructions: impl Into<String>) -> Self {
        Self::Predicate {
            name: name.into(),
            instructions: instructions.into(),
            criteria: None,
        }
    }

    /// Predicate with criteria.
    pub fn predicate_with_criteria(
        name: impl Into<String>,
        instructions: impl Into<String>,
        criteria: PredicateCriteria,
    ) -> Self {
        Self::Predicate {
            name: name.into(),
            instructions: instructions.into(),
            criteria: Some(criteria),
        }
    }

    /// Choice.
    pub fn choice(
        name: impl Into<String>,
        instructions: impl Into<String>,
        choices: impl IntoIterator<Item = ChoiceOption>,
    ) -> Self {
        Self::Choice {
            name: name.into(),
            instructions: instructions.into(),
            choices: choices.into_iter().collect(),
        }
    }

    /// Score.
    pub fn score(
        name: impl Into<String>,
        instructions: impl Into<String>,
        levels: impl IntoIterator<Item = ScoreLevel>,
    ) -> Self {
        Self::Score {
            name: name.into(),
            instructions: instructions.into(),
            levels: levels.into_iter().collect(),
        }
    }

    /// Return name.
    pub fn name(&self) -> &str {
        match self {
            Self::Predicate { name, .. } | Self::Choice { name, .. } | Self::Score { name, .. } => {
                name
            }
        }
    }
}

/// Choice probability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(
    clippy::exhaustive_structs,
    reason = "deliberately closed value struct"
)]
pub struct ChoiceProbability {
    /// Extracted or configured value.
    pub value: ChoiceValue,
    /// Estimated probability in `0.0..=1.0`.
    pub probability: f64,
}

/// Score probability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(
    clippy::exhaustive_structs,
    reason = "deliberately closed value struct"
)]
pub struct ScoreProbability {
    /// Extracted or configured value.
    pub value: i64,
    /// Human-readable level or option label.
    pub label: String,
    /// Estimated probability in `0.0..=1.0`.
    pub probability: f64,
}

/// Why one question in a decision response has no answer while other answers succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum DecisionErrorReason {
    /// Refusal variant.
    Refusal,
    /// Unknown variant.
    Unknown,
}

/// Answer to one [`DecisionQuestion`], returned in question order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum DecisionAnswer {
    /// Predicate variant.
    Predicate {
        /// Item or tool name.
        name: String,
        /// Estimated probability in `0.0..=1.0`.
        probability: f64,
    },
    /// Choice variant.
    Choice {
        /// Item or tool name.
        name: String,
        /// Selected choice value.
        choice: ChoiceValue,
        /// Per-option probability distribution.
        probabilities: Vec<ChoiceProbability>,
        /// Model confidence score, when reported.
        confidence: f64,
    },
    /// Score variant.
    Score {
        /// Item or tool name.
        name: String,
        /// Numeric score or index.
        score: f64,
        /// Per-option probability distribution.
        probabilities: Vec<ScoreProbability>,
        /// Model confidence score, when reported.
        confidence: f64,
    },
    /// Error variant.
    Error {
        /// Item or tool name.
        name: String,
        /// Normalized reason code.
        reason: DecisionErrorReason,
        /// Raw provider string or payload.
        #[serde(skip_serializing_if = "Option::is_none")]
        raw: Option<String>,
        /// Human-readable message.
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

impl DecisionAnswer {
    /// Return name.
    pub fn name(&self) -> &str {
        match self {
            Self::Predicate { name, .. }
            | Self::Choice { name, .. }
            | Self::Score { name, .. }
            | Self::Error { name, .. } => name,
        }
    }
}

/// Canonical plain-data decision request.
#[derive(Debug, Clone)]
pub struct DecisionRequest {
    /// Target model selected from a configured provider.
    pub model: Model,
    /// Input payload or arguments.
    pub input: Vec<DecisionPart>,
    /// Ordered decision questions to evaluate.
    pub questions: Vec<DecisionQuestion>,
    /// Typed, protocol-validated per-provider decision options.
    pub native: Option<DecisionNativeOptions>,
    /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
    pub http: HttpOptions,
    /// Per-request credential override taking precedence over provider auth.
    pub api_key: Option<Secret>,
    pub(crate) native_raw: NativeMap,
}

impl DecisionRequest {
    /// Build a decision request from explicit [`DecisionPart`]s and [`DecisionQuestion`]s.
    pub fn new(
        model: Model,
        input: impl IntoIterator<Item = DecisionPart>,
        questions: impl IntoIterator<Item = DecisionQuestion>,
    ) -> Self {
        Self {
            model,
            input: input.into_iter().collect(),
            questions: questions.into_iter().collect(),
            native: None,
            http: HttpOptions::default(),
            api_key: None,
            native_raw: NativeMap::new(),
        }
    }

    /// Build a decision request whose input is a single text part.
    pub fn text(
        model: Model,
        text: impl Into<String>,
        questions: impl IntoIterator<Item = DecisionQuestion>,
    ) -> Self {
        Self::new(model, [DecisionPart::text(text)], questions)
    }

    /// Build a decision request whose input is a single JSON value (e.g. a JSON state object).
    pub fn json(
        model: Model,
        value: impl Into<Value>,
        questions: impl IntoIterator<Item = DecisionQuestion>,
    ) -> Self {
        Self::new(model, [DecisionPart::json(value)], questions)
    }

    /// Attach typed, protocol-checked per-provider decision options.
    pub fn native(mut self, options: impl Into<DecisionNativeOptions>) -> Self {
        self.native = Some(options.into());
        self
    }

    /// Set HTTP.
    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    /// Set API key.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }
}

/// Decision response with answers in question order plus optional usage and native metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DecisionResponse {
    /// Answers returned in question/field order.
    pub answers: Vec<DecisionAnswer>,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl DecisionResponse {
    /// Create a new `DecisionResponse`.
    pub fn new(answers: impl IntoIterator<Item = DecisionAnswer>) -> Self {
        Self {
            answers: answers.into_iter().collect(),
            usage: None,
            native: None,
        }
    }

    /// Attach usage reported for the response.
    pub fn usage(mut self, usage: Usage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Attach provider-native metadata.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }
}

/// Validate, materialize URL media when required, execute, and post-validate a [`DecisionRequest`].
pub(crate) async fn execute_decision(
    executor: &RequestExecutor,
    retry: &crate::retry::RetryOptions,
    clock: &dyn crate::media::job::Clock,
    request: DecisionRequest,
    options: RunOptions,
) -> Result<DecisionResponse> {
    validate_decision_request(&request)?;

    let protocol = match &request.model.api().implementation {
        ApiImpl::Decision(protocol) => protocol.clone(),
        _ => {
            return Err(AiError::new(
                AiErrorReason::Unsupported {
                    operation: "decision.generate".into(),
                    provider: Some(request.model.provider().to_owned()),
                    route: Some(request.model.api().name().to_owned()),
                },
                format!(
                    "Model `{}` uses `{:?}` API `{}`, not a decision API",
                    request.model.id(),
                    request.model.kind(),
                    request.model.api().name()
                ),
            ));
        }
    };

    let mut merged_http = request.model.http().merge(&request.http);
    sanitize::http(&mut merged_http);
    let timeouts = merged_http.timeout.unwrap_or_default();

    let mut resolved = request.clone();
    if let Some(opts) = &resolved.native {
        opts.validate_for(protocol.id())?;
        deep_merge_json(&mut resolved.native_raw, opts.to_wire_map());
    }
    if protocol.inline_media() {
        let mut materialized = Vec::with_capacity(resolved.input.len());
        for part in resolved.input {
            materialized.push(materialize_part(executor, part, timeouts).await?);
        }
        resolved.input = materialized;
    }

    let base_url = request.model.require_base_url()?;

    let default_path = protocol.path(resolved.model.id());
    let path = resolved.model.resolve_path(&default_path);

    resolved.native_raw = merge_native_defaults(&resolved.model, &resolved.native_raw);
    resolved.http = merged_http.clone();
    sanitize_request(&mut resolved);

    let body = protocol.encode_request(&resolved)?;
    let http_request = build_json_request(JsonRequestSpec {
        model: &resolved.model,
        base_url,
        path: &path,
        merged_http: &merged_http,
        api_key: resolved.api_key.as_ref(),
        fixed_headers: protocol.fixed_headers(),
        text_request: None,
        body: &body,
        body_label: "decision request body",
    })
    .await?;

    let (body_text, response) = crate::retry::retry_future(
        retry,
        crate::retry::RetryKind::Unexecuted,
        clock,
        || async {
            let executed = executor
                .execute(http_request.clone(), timeouts, &options.middlewares)
                .await?;
            let body_bytes = read_executed_body(executed.body).await?;
            let body_text = String::from_utf8_lossy(&body_bytes).into_owned();
            let response = protocol.decode_response(&resolved, &body_text)?;
            Ok((body_text, response))
        },
    )
    .await?;

    if !answers_match(&resolved.questions, &response.answers) {
        return Err(AiError::invalid_output(
            protocol.id(),
            "Decision answers do not match the requested questions",
            Some(body_text),
        ));
    }

    Ok(response)
}

fn sanitize_request(request: &mut DecisionRequest) {
    sanitize::object(&mut request.native_raw);
    for part in &mut request.input {
        match part {
            DecisionPart::Text { text } => sanitize::text(text),
            DecisionPart::Json { value } => sanitize::json(value),
            DecisionPart::Media { filename, .. } => sanitize::optional(filename),
        }
    }
    for question in &mut request.questions {
        match question {
            DecisionQuestion::Predicate {
                instructions,
                criteria,
                name,
            } => {
                sanitize::text(name);
                sanitize::text(instructions);
                if let Some(criteria) = criteria {
                    sanitize::optional(&mut criteria.when_true);
                    sanitize::optional(&mut criteria.when_false);
                }
            }
            DecisionQuestion::Choice {
                instructions,
                choices,
                name,
            } => {
                sanitize::text(name);
                sanitize::text(instructions);
                for choice in choices {
                    if let ChoiceValue::String(value) = &mut choice.value {
                        sanitize::text(value);
                    }
                    sanitize::optional(&mut choice.description);
                }
            }
            DecisionQuestion::Score {
                instructions,
                levels,
                name,
            } => {
                sanitize::text(name);
                sanitize::text(instructions);
                for level in levels {
                    sanitize::text(&mut level.label);
                    sanitize::optional(&mut level.description);
                }
            }
        }
    }
}

fn validate_decision_request(request: &DecisionRequest) -> Result<()> {
    if request.model.kind() != ApiKind::Decision {
        return Err(AiError::invalid_request(format!(
            "Expected a decision model, got `{:?}` model `{}`",
            request.model.kind(),
            request.model.id()
        )));
    }
    if request.questions.is_empty() {
        return Err(AiError::invalid_request(
            "Decision questions must not be empty",
        ));
    }
    let mut seen = HashSet::with_capacity(request.questions.len());
    for question in &request.questions {
        if !seen.insert(question.name()) {
            return Err(AiError::invalid_request(
                "Decision question names must be unique",
            ));
        }
    }
    Ok(())
}

async fn materialize_part(
    executor: &RequestExecutor,
    part: DecisionPart,
    timeouts: crate::schema::options::TimeoutOptions,
) -> Result<DecisionPart> {
    let DecisionPart::Media { media, filename } = part else {
        return Ok(part);
    };
    if !matches!(media.source, MediaSource::Url { .. }) {
        return Ok(DecisionPart::Media { media, filename });
    }
    let media = crate::media::io::materialize_with_executor(executor, &media, timeouts).await?;
    Ok(DecisionPart::Media { media, filename })
}

fn is_prob(v: f64) -> bool {
    v.is_finite() && (0.0..=1.0).contains(&v)
}

fn answers_match(questions: &[DecisionQuestion], answers: &[DecisionAnswer]) -> bool {
    if questions.len() != answers.len() {
        return false;
    }
    questions.iter().zip(answers).all(|(question, answer)| {
        if answer.name() != question.name() {
            return false;
        }
        if matches!(answer, DecisionAnswer::Error { .. }) {
            return true;
        }
        match (question, answer) {
            (DecisionQuestion::Predicate { .. }, DecisionAnswer::Predicate { probability, .. }) => {
                is_prob(*probability)
            }
            (
                DecisionQuestion::Choice { choices, .. },
                DecisionAnswer::Choice {
                    choice,
                    probabilities,
                    confidence,
                    ..
                },
            ) => {
                if !is_prob(*confidence) || !probabilities.iter().all(|p| is_prob(p.probability)) {
                    return false;
                }
                let expected: Vec<&ChoiceValue> = choices.iter().map(|c| &c.value).collect();
                if !expected.contains(&choice) || probabilities.len() != expected.len() {
                    return false;
                }
                let mut seen = HashSet::with_capacity(probabilities.len());
                probabilities
                    .iter()
                    .all(|item| expected.contains(&&item.value) && seen.insert(&item.value))
            }
            (
                DecisionQuestion::Score { levels, .. },
                DecisionAnswer::Score {
                    score,
                    probabilities,
                    confidence,
                    ..
                },
            ) => {
                if levels.is_empty()
                    || !score.is_finite()
                    || *score < 0.0
                    || *score > (levels.len() - 1) as f64
                    || !is_prob(*confidence)
                    || !probabilities.iter().all(|p| is_prob(p.probability))
                    || probabilities.len() != levels.len()
                {
                    return false;
                }
                let mut seen = HashSet::with_capacity(probabilities.len());
                probabilities.iter().all(|item| {
                    item.value >= 0
                        && (item.value as usize) < levels.len()
                        && seen.insert(item.value)
                })
            }
            _ => false,
        }
    })
}
