//! Google Gemini `batchEmbedContents` wire protocol (`POST /models/{id}:batchEmbedContents`).
//!
//! Port of `packages/ai/src/protocols/google-embed-content.ts` and
//! `packages/ai/src/protocols/utils/gemini-embed-content.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::{Api, EmbeddingProtocol};
use crate::error::{AiError, Result};
use crate::media::embedding::{
    EmbeddingInputType, EmbeddingRequest, EmbeddingResponse, EmbeddingValue,
};
use crate::protocols::shared::{
    ModalityTokens, is_http_url, merge_json_records, modality_usage, require_inline_media,
};
use crate::schema::events::Usage;
use crate::schema::media::{MediaKind, MediaSource};
use crate::schema::options::NativeMap;

const ID: &str = "google-embed-content";
const NAME: &str = "Google embedContent";
/// `batchEmbedContents` takes at most 100 requests per HTTP call.
pub const MAX_BATCH: usize = 100;

/// Typed options for Gemini `batchEmbedContents`. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleEmbeddingOptions {
    /// Task type.
    #[serde(rename = "taskType", skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    /// Title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl GoogleEmbeddingOptions {
    /// Create a new `GoogleEmbeddingOptions`.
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
}

impl From<GoogleEmbeddingOptions> for NativeMap {
    fn from(opts: GoogleEmbeddingOptions) -> Self {
        match serde_json::to_value(opts) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// Google Gemini `batchEmbedContents` protocol implementation.
pub struct GoogleEmbedContentProtocol;

/// Construct the canonical `google-embed-content` [`Api`] handle.
pub fn api() -> Api {
    Api::embedding(ID, Arc::new(GoogleEmbedContentProtocol))
}

#[derive(Debug, Deserialize)]
pub(crate) struct WireValues {
    pub values: Vec<f64>,
}

#[derive(Debug, Deserialize)]
struct BatchResponse {
    embeddings: Vec<WireValues>,
    #[serde(rename = "usageMetadata")]
    usage_metadata: Option<Map<String, Value>>,
}

impl EmbeddingProtocol for GoogleEmbedContentProtocol {
    fn id(&self) -> &'static str {
        ID
    }

    fn path(&self, model_id: &str) -> String {
        format!("/models/{model_id}:batchEmbedContents")
    }

    fn max_values(&self, _model_id: &str) -> Option<usize> {
        Some(MAX_BATCH)
    }

    fn encode_request(&self, request: &EmbeddingRequest) -> Result<Map<String, Value>> {
        let fields = embed_config(request);
        let mut requests = Vec::with_capacity(request.values.len());
        for value in &request.values {
            let content = embed_content(NAME, value)?;
            let mut item = Map::new();
            item.insert(
                "model".into(),
                Value::String(format!("models/{}", request.model.id())),
            );
            item.insert("content".into(), content);
            for (k, v) in &fields {
                item.insert(k.clone(), v.clone());
            }
            requests.push(Value::Object(item));
        }

        let mut base = Map::new();
        base.insert("requests".into(), Value::Array(requests));
        Ok(merge_json_records(&base, request.http.body_object()?))
    }

    fn decode_response(&self, request: &EmbeddingRequest, body: &str) -> Result<EmbeddingResponse> {
        let parsed: BatchResponse = serde_json::from_str(body).map_err(|err| {
            AiError::invalid_output(
                ID,
                format!("{NAME} returned an invalid response: {err}"),
                Some(body.to_owned()),
            )
        })?;

        let usage = parsed.usage_metadata.as_ref().and_then(embed_usage);
        let mut provider_meta = Map::new();
        if let Some(meta) = parsed.usage_metadata {
            provider_meta.insert("usageMetadata".into(), Value::Object(meta));
        }
        let mut native = BTreeMap::new();
        native.insert(request.model.metadata_key().to_owned(), provider_meta);

        Ok(EmbeddingResponse {
            embeddings: parsed.embeddings.into_iter().map(|e| e.values).collect(),
            usage,
            native: Some(native),
        })
    }
}

/// Shared Gemini/Vertex `content` encoding: text part or inline/fileData media part.
pub(crate) fn embed_content(route_name: &str, value: &EmbeddingValue) -> Result<Value> {
    match value {
        EmbeddingValue::Text(text) => Ok(json!({ "parts": [{ "text": text }] })),
        EmbeddingValue::Media(asset) => {
            let file_uri = match &asset.source {
                MediaSource::Url { url }
                    if asset.kind() == MediaKind::Video && is_http_url(url) =>
                {
                    Some(url.clone())
                }
                MediaSource::Ref { provider, id } if provider == "google" => Some(id.clone()),
                _ => None,
            };
            if let Some(uri) = file_uri {
                return Ok(json!({
                    "parts": [{
                        "fileData": {
                            "mimeType": asset.media_type,
                            "fileUri": uri
                        }
                    }]
                }));
            }
            let inline = require_inline_media(route_name, asset)?;
            Ok(json!({
                "parts": [{
                    "inlineData": {
                        "mimeType": inline.media_type,
                        "data": inline.base64
                    }
                }]
            }))
        }
    }
}

/// Shared Gemini/Vertex per-value config fields (`taskType`, `outputDimensionality`, plus `native`).
pub(crate) fn embed_config(request: &EmbeddingRequest) -> Map<String, Value> {
    let mut fields = Map::new();
    if let Some(input_type) = request.input_type {
        let task = match input_type {
            EmbeddingInputType::Query => "RETRIEVAL_QUERY",
            EmbeddingInputType::Document => "RETRIEVAL_DOCUMENT",
        };
        fields.insert("taskType".into(), Value::String(task.into()));
    }
    if let Some(dimensions) = request.dimensions {
        fields.insert("outputDimensionality".into(), Value::from(dimensions));
    }
    for (k, v) in &request.native_raw {
        fields.insert(k.clone(), v.clone());
    }
    fields
}

/// Shared Gemini/Vertex embedding `usageMetadata` mapper (including per-modality token counts).
pub(crate) fn embed_usage(meta: &Map<String, Value>) -> Option<Usage> {
    let prompt_tokens = meta.get("promptTokenCount").and_then(Value::as_u64)?;
    let details: Vec<ModalityTokens> = meta
        .get("promptTokenDetails")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let obj = item.as_object()?;
                    let modality = obj.get("modality")?.as_str()?.to_owned();
                    let tokens = obj.get("tokenCount").and_then(Value::as_u64);
                    Some(ModalityTokens { modality, tokens })
                })
                .collect()
        })
        .unwrap_or_default();
    let mod_usage = modality_usage((!details.is_empty()).then_some(details.as_slice()), None);
    Some(Usage {
        input_tokens: Some(prompt_tokens),
        image: mod_usage.image,
        audio: mod_usage.audio,
        video: mod_usage.video,
        ..Default::default()
    })
}
