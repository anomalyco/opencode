//! Google Vertex AI `embedContent` wire protocol (`POST /models/{id}:embedContent`).
//!
//! Port of `packages/ai/src/protocols/google-vertex-embed-content.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::{Api, EmbeddingProtocol};
use crate::error::{AiError, Result};
use crate::media::embedding::{EmbeddingRequest, EmbeddingResponse};
use crate::protocols::google_embed_content::{
    WireValues, embed_config, embed_content, embed_usage,
};
use crate::protocols::shared::merge_json_records;
use crate::schema::options::NativeMap;

const ID: &str = "google-vertex-embed-content";
const NAME: &str = "Google Vertex embedContent";

/// Typed options for Vertex `embedContentConfig`. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleVertexEmbeddingOptions {
    /// Task type.
    #[serde(rename = "taskType", skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    /// Title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Auto truncate.
    #[serde(rename = "autoTruncate", skip_serializing_if = "Option::is_none")]
    pub auto_truncate: Option<bool>,
    /// Document ocr.
    #[serde(rename = "documentOcr", skip_serializing_if = "Option::is_none")]
    pub document_ocr: Option<bool>,
    #[serde(
        rename = "audioTrackExtraction",
        skip_serializing_if = "Option::is_none"
    )]
    /// Audio track extraction.
    pub audio_track_extraction: Option<bool>,
}

impl GoogleVertexEmbeddingOptions {
    /// Create a new `GoogleVertexEmbeddingOptions`.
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

    /// Set document ocr.
    pub fn document_ocr(mut self, document_ocr: bool) -> Self {
        self.document_ocr = Some(document_ocr);
        self
    }

    /// Set audio track extraction.
    pub fn audio_track_extraction(mut self, audio_track_extraction: bool) -> Self {
        self.audio_track_extraction = Some(audio_track_extraction);
        self
    }
}

impl From<GoogleVertexEmbeddingOptions> for NativeMap {
    fn from(opts: GoogleVertexEmbeddingOptions) -> Self {
        match serde_json::to_value(opts) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// Google Vertex `embedContent` protocol implementation (one value per HTTP request).
pub struct GoogleVertexEmbedContentProtocol;

/// Construct the canonical `google-vertex-embed-content` [`Api`] handle.
pub fn api() -> Api {
    Api::embedding(ID, Arc::new(GoogleVertexEmbedContentProtocol))
}

#[derive(Debug, Deserialize)]
struct VertexEmbedResponse {
    embedding: WireValues,
    #[serde(rename = "usageMetadata")]
    usage_metadata: Option<Map<String, Value>>,
    truncated: Option<bool>,
}

impl EmbeddingProtocol for GoogleVertexEmbedContentProtocol {
    fn id(&self) -> &'static str {
        ID
    }

    fn path(&self, model_id: &str) -> String {
        format!("/models/{model_id}:embedContent")
    }

    fn max_values(&self, _model_id: &str) -> Option<usize> {
        Some(1)
    }

    fn encode_request(&self, request: &EmbeddingRequest) -> Result<Map<String, Value>> {
        let mut contents = Vec::with_capacity(request.values.len());
        for value in &request.values {
            contents.push(embed_content(NAME, value)?);
        }
        let fields = embed_config(request);

        let mut base = Map::new();
        if let Some(first) = contents.into_iter().next() {
            base.insert("content".into(), first);
        }
        if !fields.is_empty() {
            base.insert("embedContentConfig".into(), Value::Object(fields));
        }
        Ok(merge_json_records(&base, request.http.body_object()?))
    }

    fn decode_response(&self, request: &EmbeddingRequest, body: &str) -> Result<EmbeddingResponse> {
        let parsed: VertexEmbedResponse = serde_json::from_str(body).map_err(|err| {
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
        if let Some(truncated) = parsed.truncated {
            provider_meta.insert("truncated".into(), Value::Bool(truncated));
        }
        let mut native = BTreeMap::new();
        native.insert(request.model.metadata_key().to_owned(), provider_meta);

        Ok(EmbeddingResponse {
            embeddings: vec![parsed.embedding.values],
            usage,
            native: Some(native),
        })
    }
}
