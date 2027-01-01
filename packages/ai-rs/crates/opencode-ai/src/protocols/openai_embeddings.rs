//! OpenAI Embeddings wire protocol (`POST /embeddings`).
//!
//! Port of `packages/ai/src/protocols/openai-embeddings.ts`. Shared by OpenAI, OpenRouter,
//! Vercel AI Gateway, Cohere compatibility API, DeepInfra, Fireworks, DigitalOcean, Alibaba,
//! Azure, OpenCode, and OpenAI-compatible hosts.

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::{Api, EmbeddingProtocol};
use crate::error::{AiError, AiErrorReason, Result};
use crate::media::embedding::{EmbeddingRequest, EmbeddingResponse, EmbeddingValue};
use crate::protocols::shared::merge_json_records;
use crate::schema::events::Usage;
use crate::schema::options::NativeMap;

const ID: &str = "openai-embeddings";
const NAME: &str = "OpenAI Embeddings";
pub const PATH: &str = "/embeddings";

/// Typed options for OpenAI `/embeddings`. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OpenAiEmbeddingOptions {
    /// User.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Encoding format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding_format: Option<String>,
}

impl OpenAiEmbeddingOptions {
    /// Create a new `OpenAiEmbeddingOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set user.
    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }

    /// Set encoding format.
    pub fn encoding_format(mut self, encoding_format: impl Into<String>) -> Self {
        self.encoding_format = Some(encoding_format.into());
        self
    }
}

impl From<OpenAiEmbeddingOptions> for NativeMap {
    fn from(opts: OpenAiEmbeddingOptions) -> Self {
        match serde_json::to_value(opts) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// OpenAI `/embeddings` protocol implementation.
pub struct OpenAiEmbeddingsProtocol;

/// Construct the canonical `openai-embeddings` [`Api`] handle.
pub fn api() -> Api {
    Api::embedding(ID, Arc::new(OpenAiEmbeddingsProtocol))
}

#[derive(Debug, Deserialize)]
struct WireResponse {
    data: Vec<WireItem>,
    model: Option<String>,
    usage: Option<Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
struct WireItem {
    index: Option<i64>,
    embedding: WireEmbedding,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum WireEmbedding {
    Floats(Vec<f64>),
    Base64(String),
}

impl EmbeddingProtocol for OpenAiEmbeddingsProtocol {
    fn id(&self) -> &'static str {
        ID
    }

    fn path(&self, _model_id: &str) -> String {
        PATH.to_owned()
    }

    fn encode_request(&self, request: &EmbeddingRequest) -> Result<Map<String, Value>> {
        let mut texts = Vec::with_capacity(request.values.len());
        for value in &request.values {
            match value {
                EmbeddingValue::Text(s) => texts.push(Value::String(s.clone())),
                EmbeddingValue::Media(_) => {
                    return Err(AiError::new(
                        AiErrorReason::Unsupported {
                            operation: "embedding.media".into(),
                            provider: Some(request.model.provider().to_owned()),
                            route: Some(request.model.api().name().to_owned()),
                        },
                        format!(
                            "{NAME} embeds text only; pass media values to a host with a multimodal embedding API"
                        ),
                    ));
                }
            }
        }

        let mut base = Map::new();
        base.insert("encoding_format".into(), Value::String("float".into()));
        for (k, v) in &request.native_raw {
            base.insert(k.clone(), v.clone());
        }
        let mut body = merge_json_records(&base, request.http.body_object()?);
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("input".into(), Value::Array(texts));
        if let Some(dimensions) = request.dimensions {
            body.insert("dimensions".into(), Value::from(dimensions));
        }
        Ok(body)
    }

    fn decode_response(&self, request: &EmbeddingRequest, body: &str) -> Result<EmbeddingResponse> {
        let parsed: WireResponse = serde_json::from_str(body).map_err(|err| {
            AiError::invalid_output(
                ID,
                format!("{NAME} returned an invalid response: {err}"),
                Some(body.to_owned()),
            )
        })?;

        let mut indexed: Vec<(i64, WireEmbedding)> = parsed
            .data
            .into_iter()
            .enumerate()
            .map(|(pos, item)| (item.index.unwrap_or(pos as i64), item.embedding))
            .collect();
        indexed.sort_by_key(|(idx, _)| *idx);

        let mut embeddings = Vec::with_capacity(indexed.len());
        for (_, emb) in indexed {
            match emb {
                WireEmbedding::Floats(v) => embeddings.push(v),
                WireEmbedding::Base64(encoded) => {
                    let bytes = STANDARD.decode(&encoded).map_err(|err| {
                        AiError::invalid_output(
                            ID,
                            format!("{NAME} returned an invalid base64 embedding: {err}"),
                            Some(body.to_owned()),
                        )
                    })?;
                    if bytes.len() % 4 != 0 {
                        return Err(AiError::invalid_output(
                            ID,
                            format!(
                                "{NAME} returned an invalid base64 embedding: byte length {} is not a multiple of 4",
                                bytes.len()
                            ),
                            Some(body.to_owned()),
                        ));
                    }
                    let floats: Vec<f64> = bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|chunk| f64::from(f32::from_le_bytes(*chunk)))
                        .collect();
                    embeddings.push(floats);
                }
            }
        }

        let usage = parsed.usage.as_ref().and_then(|u| {
            let prompt_tokens = u.get("prompt_tokens").and_then(Value::as_u64)?;
            let total_tokens = u.get("total_tokens").and_then(Value::as_u64);
            Some(Usage {
                input_tokens: Some(prompt_tokens),
                total_tokens,
                ..Default::default()
            })
        });

        let mut provider_meta = Map::new();
        if let Some(model) = parsed.model {
            provider_meta.insert("model".into(), Value::String(model));
        }
        if let Some(raw_usage) = parsed.usage {
            provider_meta.insert("usage".into(), Value::Object(raw_usage));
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
