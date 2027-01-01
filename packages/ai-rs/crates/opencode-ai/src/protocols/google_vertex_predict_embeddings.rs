//! Google Vertex AI `:predict` text embeddings wire protocol.
//!
//! Port of `packages/ai/src/protocols/google-vertex-predict-embeddings.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::{Api, EmbeddingProtocol};
use crate::error::{AiError, AiErrorReason, Result};
use crate::media::embedding::{
    EmbeddingInputType, EmbeddingRequest, EmbeddingResponse, EmbeddingValue,
};
use crate::protocols::shared::merge_json_records;
use crate::schema::events::Usage;
use crate::schema::options::NativeMap;

const ID: &str = "google-vertex-predict-embeddings";
const NAME: &str = "Google Vertex text embeddings";
/// `text-embedding-005` and `text-multilingual-embedding-002` take up to 250 instances per call.
pub const MAX_INSTANCES: usize = 250;

/// Typed options for Vertex `:predict` text embeddings. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleVertexPredictEmbeddingOptions {
    /// Task type.
    #[serde(rename = "taskType", skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    /// Title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Auto truncate.
    #[serde(rename = "autoTruncate", skip_serializing_if = "Option::is_none")]
    pub auto_truncate: Option<bool>,
}

impl GoogleVertexPredictEmbeddingOptions {
    /// Create a new `GoogleVertexPredictEmbeddingOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set task type.
    pub fn task_type(mut self, task_type: impl Into<String>) -> Self {
        self.task_type = Some(task_type.into());
        self
    }

    /// Set title.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Set auto truncate.
    pub fn auto_truncate(mut self, auto_truncate: bool) -> Self {
        self.auto_truncate = Some(auto_truncate);
        self
    }
}

impl From<GoogleVertexPredictEmbeddingOptions> for NativeMap {
    fn from(opts: GoogleVertexPredictEmbeddingOptions) -> Self {
        match serde_json::to_value(opts) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// Google Vertex `:predict` text embeddings protocol implementation.
pub struct GoogleVertexPredictEmbeddingsProtocol;

/// Construct the canonical `google-vertex-predict-embeddings` [`Api`] handle.
pub fn api() -> Api {
    Api::embedding(ID, Arc::new(GoogleVertexPredictEmbeddingsProtocol))
}

#[derive(Debug, Deserialize)]
struct PredictResponse {
    predictions: Vec<Prediction>,
    metadata: Option<Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
struct Prediction {
    embeddings: PredictionEmbedding,
}

#[derive(Debug, Deserialize)]
struct PredictionEmbedding {
    values: Vec<f64>,
    statistics: Option<Map<String, Value>>,
}

impl EmbeddingProtocol for GoogleVertexPredictEmbeddingsProtocol {
    fn id(&self) -> &'static str {
        ID
    }

    fn path(&self, model_id: &str) -> String {
        if model_id.starts_with("endpoints/") {
            format!("/{model_id}:predict")
        } else {
            format!("/models/{model_id}:predict")
        }
    }

    fn max_values(&self, _model_id: &str) -> Option<usize> {
        Some(MAX_INSTANCES)
    }

    fn encode_request(&self, request: &EmbeddingRequest) -> Result<Map<String, Value>> {
        let mut contents = Vec::with_capacity(request.values.len());
        for value in &request.values {
            match value {
                EmbeddingValue::Text(s) => contents.push(s.as_str()),
                EmbeddingValue::Media(_) => {
                    return Err(AiError::new(
                        AiErrorReason::Unsupported {
                            operation: "embedding.media".into(),
                            provider: Some(request.model.provider().to_owned()),
                            route: Some(request.model.api().name().to_owned()),
                        },
                        format!(
                            "{} on Vertex :predict embeds text only; use gemini-embedding-2 for media values",
                            request.model.id()
                        ),
                    ));
                }
            }
        }

        let mut parameters = Map::new();
        if let Some(dimensions) = request.dimensions {
            parameters.insert("outputDimensionality".into(), Value::from(dimensions));
        }
        let mut task_type = None;
        let mut title = None;
        for (k, v) in &request.native_raw {
            match k.as_str() {
                "taskType" => task_type = Some(v.clone()),
                "title" => title = Some(v.clone()),
                _ => {
                    parameters.insert(k.clone(), v.clone());
                }
            }
        }

        let resolved_task = task_type.or_else(|| {
            request.input_type.map(|it| {
                Value::String(match it {
                    EmbeddingInputType::Query => "RETRIEVAL_QUERY".into(),
                    EmbeddingInputType::Document => "RETRIEVAL_DOCUMENT".into(),
                })
            })
        });

        let instances: Vec<Value> = contents
            .into_iter()
            .map(|content| {
                let mut item = Map::new();
                item.insert("content".into(), Value::String(content.to_owned()));
                if let Some(ref task) = resolved_task {
                    item.insert("task_type".into(), task.clone());
                }
                if let Some(ref t) = title {
                    item.insert("title".into(), t.clone());
                }
                Value::Object(item)
            })
            .collect();

        let mut base = Map::new();
        base.insert("instances".into(), Value::Array(instances));
        if !parameters.is_empty() {
            base.insert("parameters".into(), Value::Object(parameters));
        }
        Ok(merge_json_records(&base, request.http.body_object()?))
    }

    fn decode_response(&self, request: &EmbeddingRequest, body: &str) -> Result<EmbeddingResponse> {
        let parsed: PredictResponse = serde_json::from_str(body).map_err(|err| {
            AiError::invalid_output(
                ID,
                format!("{NAME} returned an invalid response: {err}"),
                Some(body.to_owned()),
            )
        })?;

        let mut embeddings = Vec::with_capacity(parsed.predictions.len());
        let mut stats_list = Vec::with_capacity(parsed.predictions.len());
        let mut token_counts: Vec<Option<u64>> = Vec::with_capacity(parsed.predictions.len());

        for pred in parsed.predictions {
            embeddings.push(pred.embeddings.values);
            let stats = pred.embeddings.statistics.unwrap_or_default();
            token_counts.push(stats.get("token_count").and_then(Value::as_u64));
            stats_list.push(Value::Object(stats));
        }

        let usage = if token_counts.iter().all(Option::is_some) {
            let sum: u64 = token_counts.into_iter().flatten().sum();
            Some(Usage {
                input_tokens: Some(sum),
                ..Default::default()
            })
        } else {
            None
        };

        let mut provider_meta = Map::new();
        provider_meta.insert("statistics".into(), Value::Array(stats_list));
        if let Some(metadata) = parsed.metadata {
            provider_meta.insert("metadata".into(), Value::Object(metadata));
        }
        let mut native = BTreeMap::new();
        native.insert(request.model.metadata_key().to_owned(), provider_meta);

        Ok(EmbeddingResponse {
            embeddings,
            usage,
            native: Some(native),
        })
    }
}
