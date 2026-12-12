//! Embedding request/response schema and batched execution engine.
//!
//! Port of `packages/ai/src/embedding.ts` and `packages/ai/src/embedding-client.ts`.

use std::collections::BTreeMap;

use bytes::Bytes;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::{ApiImpl, ApiKind, EmbeddingProtocol};
use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::shared::join_url;
use crate::provider::Model;
use crate::sanitize;
use crate::schema::events::Usage;
use crate::schema::media::MediaAsset;
use crate::schema::options::{HttpOptions, NativeMetadata, NativeOptions, deep_merge_json};
use crate::schema::provider_options::EmbeddingProviderOptions;
use crate::secret::Secret;
use crate::transport::{HttpRequest, RequestExecutor};

const BATCH_CONCURRENCY: usize = 4;

/// One value to embed: text, or a media asset for hosts with multimodal embedding APIs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EmbeddingValue {
    /// Text variant.
    Text(String),
    /// Media variant.
    Media(MediaAsset),
}

impl From<String> for EmbeddingValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<&str> for EmbeddingValue {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<MediaAsset> for EmbeddingValue {
    fn from(asset: MediaAsset) -> Self {
        Self::Media(asset)
    }
}

/// Intended use of the embedded vectors (`query` vs stored `document`).
///
/// Hosts without such a field embed both identically and ignore it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EmbeddingInputType {
    /// Query variant.
    Query,
    /// Document variant.
    Document,
}

/// Canonical plain-data embedding request.
#[derive(Debug, Clone)]
pub struct EmbeddingRequest {
    /// Target model selected from a configured provider.
    pub model: Model,
    /// Ordered input values to embed.
    pub values: Vec<EmbeddingValue>,
    /// Requested vector length for models supporting Matryoshka/shortened outputs.
    pub dimensions: Option<u32>,
    /// Semantic role of the embedding inputs (query vs document).
    pub input_type: Option<EmbeddingInputType>,
    /// Typed, protocol-validated per-provider embedding options.
    pub provider_options: Option<EmbeddingProviderOptions>,
    /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
    pub http: HttpOptions,
    /// Per-request credential override taking precedence over provider auth.
    pub api_key: Option<Secret>,
    pub(crate) native: NativeOptions,
}

impl EmbeddingRequest {
    /// Start an embedding request targeting `model` with one or more `values`.
    pub fn new(model: Model, values: impl IntoIterator<Item = impl Into<EmbeddingValue>>) -> Self {
        Self {
            model,
            values: values.into_iter().map(Into::into).collect(),
            dimensions: None,
            input_type: None,
            provider_options: None,
            http: HttpOptions::default(),
            api_key: None,
            native: NativeOptions::new(),
        }
    }

    /// Set dimensions.
    pub fn dimensions(mut self, dimensions: u32) -> Self {
        self.dimensions = Some(dimensions);
        self
    }

    /// Set input type.
    pub fn input_type(mut self, input_type: EmbeddingInputType) -> Self {
        self.input_type = Some(input_type);
        self
    }

    /// Attach typed, protocol-checked per-provider embedding options.
    pub fn provider_options(mut self, options: impl Into<EmbeddingProviderOptions>) -> Self {
        self.provider_options = Some(options.into());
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

/// Embedding vectors returned in input value order, with optional token usage and native metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmbeddingResponse {
    /// Generated embedding vectors in input order.
    pub embeddings: Vec<Vec<f64>>,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

/// Validate and execute an [`EmbeddingRequest`], splitting across requests when `values` exceeds
/// the API's `max_values` batch limit.
pub(crate) async fn execute_embedding(
    executor: &RequestExecutor,
    request: EmbeddingRequest,
    options: RunOptions,
) -> Result<EmbeddingResponse> {
    validate_embedding_request(&request)?;

    let protocol = match &request.model.api().implementation {
        ApiImpl::Embedding(protocol) => protocol.clone(),
        _ => {
            return Err(AiError::new(
                AiErrorReason::Unsupported {
                    operation: "embedding.generate".into(),
                    provider: Some(request.model.provider().to_owned()),
                    route: Some(request.model.api().name().to_owned()),
                },
                format!(
                    "Model `{}` uses `{:?}` API `{}`, not an embedding API",
                    request.model.id(),
                    request.model.kind(),
                    request.model.api().name()
                ),
            ));
        }
    };

    let mut request = request;
    if let Some(opts) = &request.provider_options {
        opts.validate_for(protocol.id())?;
        deep_merge_json(&mut request.native, opts.to_wire_map());
    }
    let expected_len = request.values.len();
    let max_values = request
        .model
        .max_values()
        .or_else(|| protocol.max_values(request.model.id()));

    let response = match max_values {
        Some(0) => {
            return Err(AiError::new(
                AiErrorReason::ProviderConfiguration {
                    provider: request.model.provider().to_owned(),
                },
                format!(
                    "Embedding API `{}` configured invalid max_values of 0",
                    request.model.api().name()
                ),
            ));
        }
        Some(max) if expected_len > max => {
            let chunks: Vec<EmbeddingRequest> = request
                .values
                .chunks(max)
                .map(|chunk| {
                    let mut part = request.clone();
                    part.values = chunk.to_vec();
                    part
                })
                .collect();

            let mut part_responses = Vec::with_capacity(chunks.len());
            let mut stream = futures_util::stream::iter(chunks.into_iter().map(|part| {
                let protocol = protocol.clone();
                let options = options.clone();
                async move { execute_single(executor, protocol.as_ref(), part, &options).await }
            }))
            .buffered(BATCH_CONCURRENCY);

            while let Some(res) = stream.next().await {
                part_responses.push(res?);
            }
            merge_responses(part_responses)
        }
        _ => execute_single(executor, protocol.as_ref(), request, &options).await?,
    };

    if response.embeddings.len() != expected_len {
        return Err(AiError::invalid_output(
            protocol.id(),
            format!(
                "Expected {expected_len} embeddings, got {}",
                response.embeddings.len()
            ),
            None,
        ));
    }

    Ok(response)
}

fn validate_embedding_request(request: &EmbeddingRequest) -> Result<()> {
    if request.model.kind() != ApiKind::Embedding {
        return Err(AiError::invalid_request(format!(
            "Expected an embedding model, got `{:?}` model `{}`",
            request.model.kind(),
            request.model.id()
        )));
    }
    if request.values.is_empty() {
        return Err(AiError::invalid_request(
            "Embedding values must not be empty",
        ));
    }
    if request.dimensions == Some(0) {
        return Err(AiError::invalid_request(
            "Embedding dimensions must be greater than 0",
        ));
    }
    Ok(())
}

async fn execute_single(
    executor: &RequestExecutor,
    protocol: &dyn EmbeddingProtocol,
    request: EmbeddingRequest,
    options: &RunOptions,
) -> Result<EmbeddingResponse> {
    let base_url = request.model.base_url().ok_or_else(|| {
        AiError::new(
            AiErrorReason::ProviderConfiguration {
                provider: request.model.provider().to_owned(),
            },
            format!(
                "Provider `{}` needs a base_url for API `{}`",
                request.model.provider(),
                request.model.api().name()
            ),
        )
    })?;

    let default_path = protocol.path(request.model.id());
    let path = request.model.resolve_path(&default_path);
    let mut query = request.model.query().clone();
    let mut merged_http = request.model.http().merge(&request.http);
    sanitize::http_options(&mut merged_http);
    query.extend(
        merged_http
            .query
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    let url = join_url(base_url, &path, &query)?;

    let mut resolved = request.clone();
    if !request.model.native_defaults().is_empty() {
        let mut effective = request.model.native_defaults().clone();
        deep_merge_json(&mut effective, request.native.clone());
        resolved.native = effective;
    }
    resolved.http = merged_http.clone();
    sanitize::object(&mut resolved.native);
    for input in &mut resolved.values {
        if let EmbeddingValue::Text(text) = input {
            sanitize::text(text);
        }
    }

    let body = protocol.encode_request(&resolved)?;
    let bytes = serde_json::to_vec(&body).map_err(|err| {
        AiError::invalid_request(format!("Failed to serialize embedding request body: {err}"))
    })?;

    let mut http_request = HttpRequest::new("POST", url);
    http_request.set_header("content-type", "application/json");
    for (k, v) in protocol.fixed_headers() {
        http_request.set_header(*k, *v);
    }
    for (k, v) in request.model.headers() {
        http_request.set_header(k.clone(), v.clone());
    }
    for (auth_header, auth_value) in request
        .model
        .auth()
        .resolve_async(request.model.provider(), request.api_key.as_ref())
        .await?
    {
        http_request.set_header(auth_header, auth_value);
    }
    for (k, v) in &merged_http.headers {
        http_request.set_header(k.clone(), v.clone());
    }
    http_request.body = Some(Bytes::from(bytes));
    request
        .model
        .auth()
        .apply_custom(&mut http_request, request.api_key.as_ref())?;

    let timeouts = merged_http.timeout.unwrap_or_default();
    let executed = executor
        .execute(http_request, timeouts, &options.middlewares)
        .await?;
    let body_bytes = crate::media::read_executed_body(executed.body).await?;
    let body_text = String::from_utf8_lossy(&body_bytes);
    protocol.decode_response(&resolved, &body_text)
}

fn merge_responses(responses: Vec<EmbeddingResponse>) -> EmbeddingResponse {
    let all_have_usage = responses.iter().all(|r| r.usage.is_some());
    let usage = if all_have_usage {
        responses
            .iter()
            .fold(None, |acc, r| Usage::add(acc, r.usage.clone()))
    } else {
        None
    };

    let mut keys: Vec<String> = Vec::new();
    for r in &responses {
        if let Some(native) = &r.native {
            for k in native.keys() {
                if !keys.contains(k) {
                    keys.push(k.clone());
                }
            }
        }
    }

    let native = if keys.is_empty() {
        None
    } else {
        let mut merged: NativeMetadata = BTreeMap::new();
        for key in keys {
            let list: Vec<Value> = responses
                .iter()
                .map(|r| {
                    r.native
                        .as_ref()
                        .and_then(|n| n.get(&key))
                        .cloned()
                        .map(Value::Object)
                        .unwrap_or_else(|| Value::Object(Map::new()))
                })
                .collect();
            let mut entry = Map::new();
            entry.insert("responses".into(), Value::Array(list));
            merged.insert(key, entry);
        }
        Some(merged)
    };

    let embeddings = responses.into_iter().flat_map(|r| r.embeddings).collect();

    EmbeddingResponse {
        embeddings,
        usage,
        native,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::client::Client;
    use crate::provider::Provider;
    use crate::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};

    struct OfflineTransport;
    impl Transport for OfflineTransport {
        fn send(
            &self,
            req: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            panic!("invalid request reached network: {}", req.url)
        }
    }

    #[tokio::test]
    async fn rejects_zero_max_values_without_panicking() {
        let provider = Provider::builder("zero-batch")
            .base_url("https://example.test/v1")
            .api(crate::protocols::openai_embeddings::api().with(|o| {
                o.max_values = Some(Arc::new(|_| Some(0)));
            }))
            .build()
            .unwrap();
        let client = Client::builder()
            .transport(Arc::new(OfflineTransport))
            .build()
            .unwrap();
        let err = client
            .embed(EmbeddingRequest::new(
                provider.try_embedding("embed-1").unwrap(),
                ["hello"],
            ))
            .await
            .unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::ProviderConfiguration { .. }
        ));
    }

    struct AsyncBearerResolver(&'static str);

    impl crate::provider::AuthResolver for AsyncBearerResolver {
        fn resolve<'a>(
            &'a self,
            _provider: &'a str,
            _override_key: Option<&'a Secret>,
        ) -> BoxFuture<'a, Result<Vec<(String, String)>>> {
            let token = self.0;
            Box::pin(async move { Ok(vec![("authorization".into(), format!("Bearer {token}"))]) })
        }
    }

    struct RecordingJsonTransport {
        seen: Arc<std::sync::Mutex<Option<HttpRequest>>>,
        body: &'static str,
    }

    impl Transport for RecordingJsonTransport {
        fn send(
            &self,
            req: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            *self.seen.lock().unwrap() = Some(req);
            let body = Bytes::from_static(self.body.as_bytes());
            Box::pin(async move {
                Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: Box::pin(futures_util::stream::once(async move { Ok(body) })),
                })
            })
        }
    }

    #[tokio::test]
    async fn resolves_async_auth_and_strips_nuls_from_embedding_input() {
        let seen = Arc::new(std::sync::Mutex::new(None));
        let provider = Provider::builder("async-embed")
            .base_url("https://example.test/v1")
            .auth(crate::provider::AuthSource::async_resolver(Arc::new(
                AsyncBearerResolver("adc-token-123"),
            )))
            .api(crate::protocols::openai_embeddings::api())
            .build()
            .unwrap();
        let client = Client::builder()
            .transport(Arc::new(RecordingJsonTransport {
                seen: seen.clone(),
                body: r#"{"data":[{"index":0,"embedding":[0.25,0.75]}]}"#,
            }))
            .build()
            .unwrap();
        let res = client
            .embed(EmbeddingRequest::new(
                provider.try_embedding("embed-1").unwrap(),
                ["hel\0lo"],
            ))
            .await
            .unwrap();
        assert_eq!(res.embeddings, vec![vec![0.25, 0.75]]);
        let request = seen.lock().unwrap().take().unwrap();
        assert_eq!(request.headers["authorization"], "Bearer adc-token-123");
        let body: serde_json::Value = serde_json::from_slice(&request.body.unwrap()).unwrap();
        assert_eq!(body["input"], serde_json::json!(["hello"]));
    }
}
