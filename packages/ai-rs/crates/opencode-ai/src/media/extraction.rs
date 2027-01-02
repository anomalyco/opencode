//! Experimental structured text extraction request/response schema and execution.
//!
//! Port of `packages/ai/src/experimental/extraction.ts`. Guarded behind the `experimental` feature.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::{ApiImpl, ApiKind};
use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, Result};
use crate::media::{merge_native_defaults, read_executed_body};
use crate::protocols::shared::{JsonRequestSpec, build_json_request};
use crate::provider::Model;
use crate::sanitize;
use crate::schema::events::Usage;
use crate::schema::options::{HttpOptions, NativeMap, NativeMetadata};
use crate::secret::Secret;
use crate::transport::RequestExecutor;

/// `[start, end)` character offsets into `ExtractionRequest::input`.
pub type Span = [i64; 2];

/// An ISO date string for date estimates/forecasts, or a numeric value otherwise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
#[allow(clippy::exhaustive_enums, reason = "deliberately closed enum")]
pub enum NumberOrDate {
    /// Number variant.
    Number(f64),
    /// Date variant.
    Date(String),
}

/// One item in an extracted list value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
#[allow(clippy::exhaustive_enums, reason = "deliberately closed enum")]
pub enum ExtractionListItem {
    /// String variant.
    String(String),
    /// Number variant.
    Number(f64),
}

/// Extracted scalar value (`text`, `number`, `date`, `time`, `datetime`, or `duration`).
///
/// `value` is `None` (`null`) when the input does not determine it; `guess` is the most likely
/// value either way. Decodes wire `p_null` into `null_probability`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExtractionValueAnswer<T> {
    /// Extracted or configured value.
    pub value: Option<T>,
    /// Best-effort guess even when null probability exceeds the threshold.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guess: Option<T>,
    #[serde(
        rename = "nullProbability",
        alias = "p_null",
        skip_serializing_if = "Option::is_none"
    )]
    /// Estimated probability that the field is absent from the input.
    pub null_probability: Option<f64>,
    /// Model confidence score, when reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    /// Character offset span `[start, end]` into the input text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
}

/// Extracted list answer (`list` field type).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExtractionListAnswer {
    /// Extracted or configured value.
    pub value: Option<Vec<ExtractionListItem>>,
    /// Spans.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spans: Option<Vec<Span>>,
    /// Model confidence score, when reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
}

/// Extracted probabilistic estimate (`estimate` field type).
///
/// `value` is the most likely point; `p10`..`p90` is the 80% interval.
/// Decodes wire `p_below`/`p_above` into `below_probability`/`above_probability`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExtractionEstimateAnswer {
    /// Extracted or configured value.
    pub value: NumberOrDate,
    /// Mean.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean: Option<NumberOrDate>,
    /// Median (p50) estimate or forecast.
    pub median: NumberOrDate,
    /// 10th-percentile lower bound.
    pub p10: NumberOrDate,
    /// 90th-percentile upper bound.
    pub p90: NumberOrDate,
    #[serde(
        rename = "belowProbability",
        alias = "p_below",
        skip_serializing_if = "Option::is_none"
    )]
    /// Below probability.
    pub below_probability: Option<f64>,
    #[serde(
        rename = "aboveProbability",
        alias = "p_above",
        skip_serializing_if = "Option::is_none"
    )]
    /// Above probability.
    pub above_probability: Option<f64>,
    /// Quantiles.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quantiles: Option<Vec<NumberOrDate>>,
}

/// Extracted multi-step forecast (`forecast` field type).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExtractionForecastAnswer {
    /// Extracted or configured value.
    pub value: Vec<NumberOrDate>,
    /// Completed step responses in execution order.
    pub steps: Vec<ExtractionEstimateAnswer>,
}

impl<T> ExtractionValueAnswer<T> {
    /// Create a new `ExtractionValueAnswer`.
    pub fn new(value: Option<T>) -> Self {
        Self {
            value,
            guess: None,
            null_probability: None,
            confidence: None,
            span: None,
        }
    }

    /// Set the best-effort guess.
    pub fn guess(mut self, guess: T) -> Self {
        self.guess = Some(guess);
        self
    }

    /// Set the estimated probability that the field is absent from the input.
    pub fn null_probability(mut self, null_probability: f64) -> Self {
        self.null_probability = Some(null_probability);
        self
    }

    /// Set the model confidence score.
    pub fn confidence(mut self, confidence: f64) -> Self {
        self.confidence = Some(confidence);
        self
    }

    /// Set the character offset span `[start, end]` into the input text.
    pub fn span(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }
}

impl ExtractionListAnswer {
    /// Create a new `ExtractionListAnswer`.
    pub fn new(value: Option<Vec<ExtractionListItem>>) -> Self {
        Self {
            value,
            spans: None,
            confidence: None,
        }
    }

    /// Set the character offset spans for the extracted items.
    pub fn spans(mut self, spans: impl IntoIterator<Item = Span>) -> Self {
        self.spans = Some(spans.into_iter().collect());
        self
    }

    /// Set the model confidence score.
    pub fn confidence(mut self, confidence: f64) -> Self {
        self.confidence = Some(confidence);
        self
    }
}

impl ExtractionEstimateAnswer {
    /// Create a new `ExtractionEstimateAnswer`.
    pub fn new(
        value: NumberOrDate,
        median: NumberOrDate,
        p10: NumberOrDate,
        p90: NumberOrDate,
    ) -> Self {
        Self {
            value,
            mean: None,
            median,
            p10,
            p90,
            below_probability: None,
            above_probability: None,
            quantiles: None,
        }
    }

    /// Set the mean estimate.
    pub fn mean(mut self, mean: NumberOrDate) -> Self {
        self.mean = Some(mean);
        self
    }

    /// Set the probability below the lower bound.
    pub fn below_probability(mut self, below_probability: f64) -> Self {
        self.below_probability = Some(below_probability);
        self
    }

    /// Set the probability above the upper bound.
    pub fn above_probability(mut self, above_probability: f64) -> Self {
        self.above_probability = Some(above_probability);
        self
    }

    /// Set the reported quantiles.
    pub fn quantiles(mut self, quantiles: impl IntoIterator<Item = NumberOrDate>) -> Self {
        self.quantiles = Some(quantiles.into_iter().collect());
        self
    }
}

impl ExtractionForecastAnswer {
    /// Create a new `ExtractionForecastAnswer`.
    pub fn new(value: Vec<NumberOrDate>, steps: Vec<ExtractionEstimateAnswer>) -> Self {
        Self { value, steps }
    }
}

/// Typed extraction answer decoded according to the requested field's `type`.
///
/// Answers for unknown/future field types pass through unchanged as [`ExtractionAnswer::Custom`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum ExtractionAnswer {
    /// Text variant.
    Text(ExtractionValueAnswer<String>),
    /// Number variant.
    Number(ExtractionValueAnswer<f64>),
    /// List variant.
    List(ExtractionListAnswer),
    /// Estimate variant.
    Estimate(ExtractionEstimateAnswer),
    /// Forecast variant.
    Forecast(ExtractionForecastAnswer),
    /// Custom variant.
    Custom(Map<String, Value>),
}

impl ExtractionAnswer {
    /// Return as text.
    pub fn as_text(&self) -> Option<&ExtractionValueAnswer<String>> {
        match self {
            Self::Text(v) => Some(v),
            _ => None,
        }
    }

    /// Return as number.
    pub fn as_number(&self) -> Option<&ExtractionValueAnswer<f64>> {
        match self {
            Self::Number(v) => Some(v),
            _ => None,
        }
    }

    /// Return as list.
    pub fn as_list(&self) -> Option<&ExtractionListAnswer> {
        match self {
            Self::List(v) => Some(v),
            _ => None,
        }
    }

    /// Return as estimate.
    pub fn as_estimate(&self) -> Option<&ExtractionEstimateAnswer> {
        match self {
            Self::Estimate(v) => Some(v),
            _ => None,
        }
    }

    /// Return as forecast.
    pub fn as_forecast(&self) -> Option<&ExtractionForecastAnswer> {
        match self {
            Self::Forecast(v) => Some(v),
            _ => None,
        }
    }

    /// Return as custom.
    pub fn as_custom(&self) -> Option<&Map<String, Value>> {
        match self {
            Self::Custom(v) => Some(v),
            _ => None,
        }
    }
}

/// Specification of one field to extract. Extra properties (`unit`, `decimals`, `items`, `min`,
/// `max`, `step`, `horizon`, `interval`, ...) pass through unchanged to the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExtractionField {
    /// Field type.
    #[serde(rename = "type")]
    pub field_type: String,
    /// Guidance or style instructions for the model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Probability of null above which `value` becomes `null` (host default is 0.5).
    #[serde(rename = "nullThreshold", skip_serializing_if = "Option::is_none")]
    pub null_threshold: Option<f64>,
    /// Extra.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ExtractionField {
    /// Create a new `ExtractionField`.
    pub fn new(field_type: impl Into<String>) -> Self {
        Self {
            field_type: field_type.into(),
            instructions: None,
            null_threshold: None,
            extra: Map::new(),
        }
    }

    /// Text.
    pub fn text() -> Self {
        Self::new("text")
    }

    /// Number.
    pub fn number() -> Self {
        Self::new("number")
    }

    /// Date.
    pub fn date() -> Self {
        Self::new("date")
    }

    /// Time.
    pub fn time() -> Self {
        Self::new("time")
    }

    /// Datetime.
    pub fn datetime() -> Self {
        Self::new("datetime")
    }

    /// Duration.
    pub fn duration() -> Self {
        Self::new("duration")
    }

    /// List.
    pub fn list(items: impl Into<String>) -> Self {
        Self::new("list").extra("items", Value::String(items.into()))
    }

    /// Estimate.
    pub fn estimate() -> Self {
        Self::new("estimate")
    }

    /// Set forecast.
    pub fn forecast() -> Self {
        Self::new("forecast")
    }

    /// Set instructions.
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Set null threshold.
    pub fn null_threshold(mut self, threshold: f64) -> Self {
        self.null_threshold = Some(threshold);
        self
    }

    /// Set extra.
    pub fn extra(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.extra.insert(key.into(), value.into());
        self
    }
}

/// Canonical plain-data extraction request.
#[derive(Debug, Clone)]
pub struct ExtractionRequest {
    /// Target model selected from a configured provider.
    pub model: Model,
    /// Source text to extract fields from; text answers carry character spans into it.
    pub input: String,
    /// Structured fields to extract.
    pub fields: BTreeMap<String, ExtractionField>,
    /// Optional ISO date anchoring dates written without a year.
    pub reference_date: Option<String>,
    /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
    pub http: HttpOptions,
    /// Per-request credential override taking precedence over provider auth.
    pub api_key: Option<Secret>,
    pub(crate) native_raw: NativeMap,
}

impl ExtractionRequest {
    /// Create a new `ExtractionRequest`.
    pub fn new(
        model: Model,
        input: impl Into<String>,
        fields: impl IntoIterator<Item = (impl Into<String>, ExtractionField)>,
    ) -> Self {
        Self {
            model,
            input: input.into(),
            fields: fields.into_iter().map(|(k, v)| (k.into(), v)).collect(),
            reference_date: None,
            http: HttpOptions::default(),
            api_key: None,
            native_raw: NativeMap::new(),
        }
    }

    /// Set reference date.
    pub fn reference_date(mut self, date: impl Into<String>) -> Self {
        self.reference_date = Some(date.into());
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

/// Extraction response mapping each requested field name to its decoded answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExtractionResponse {
    /// Answers returned in question/field order.
    pub answers: BTreeMap<String, ExtractionAnswer>,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl ExtractionResponse {
    /// Create a new `ExtractionResponse`.
    pub fn new(answers: BTreeMap<String, ExtractionAnswer>) -> Self {
        Self {
            answers,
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

/// Validate and execute an [`ExtractionRequest`].
pub(crate) async fn execute_extraction(
    executor: &RequestExecutor,
    request: ExtractionRequest,
    options: RunOptions,
) -> Result<ExtractionResponse> {
    if request.model.kind() != ApiKind::Extraction {
        return Err(AiError::invalid_request(format!(
            "Expected an extraction model, got `{:?}` model `{}`",
            request.model.kind(),
            request.model.id()
        )));
    }
    if request.fields.is_empty() {
        return Err(AiError::invalid_request(
            "Extraction fields must not be empty",
        ));
    }

    let protocol = match &request.model.api().implementation {
        ApiImpl::Extraction(protocol) => protocol.clone(),
        _ => {
            return Err(AiError::new(
                AiErrorReason::Unsupported {
                    operation: "extraction.generate".into(),
                    provider: Some(request.model.provider().to_owned()),
                    route: Some(request.model.api().name().to_owned()),
                },
                format!(
                    "Model `{}` uses `{:?}` API `{}`, not an extraction API",
                    request.model.id(),
                    request.model.kind(),
                    request.model.api().name()
                ),
            ));
        }
    };

    let base_url = request.model.require_base_url()?;

    let default_path = protocol.path(request.model.id());
    let path = request.model.resolve_path(&default_path);
    let mut merged_http = request.model.http().merge(&request.http);
    sanitize::http(&mut merged_http);

    let mut resolved = request.clone();
    resolved.native_raw = merge_native_defaults(&request.model, &request.native_raw);
    resolved.http = merged_http.clone();
    sanitize::object(&mut resolved.native_raw);
    // Answers carry character offsets into the input, so replace NULs instead of stripping them.
    resolved.input = resolved.input.replace('\0', " ");
    sanitize::optional(&mut resolved.reference_date);
    sanitize::keys(&mut resolved.fields);
    for field in resolved.fields.values_mut() {
        sanitize::text(&mut field.field_type);
        sanitize::optional(&mut field.instructions);
        sanitize::object(&mut field.extra);
    }

    let body = protocol.encode_request(&resolved)?;
    let http_request = build_json_request(JsonRequestSpec {
        model: &request.model,
        base_url,
        path: &path,
        merged_http: &merged_http,
        api_key: request.api_key.as_ref(),
        fixed_headers: protocol.fixed_headers(),
        text_request: None,
        body: &body,
        body_label: "extraction request body",
    })
    .await?;

    let timeouts = merged_http.timeout.unwrap_or_default();
    let executed = executor
        .execute(http_request, timeouts, &options.middlewares)
        .await?;
    let body_bytes = read_executed_body(executed.body).await?;
    let body_text = String::from_utf8_lossy(&body_bytes);
    protocol.decode_response(&resolved, &body_text)
}
