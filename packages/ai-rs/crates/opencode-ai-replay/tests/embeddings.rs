//! Cross-language conformance and unit tests for embeddings.
//!
//! Replays all 7 TS embedding cassettes IN PLACE from `packages/ai/test/fixtures/recordings/`
//! and ports every test case from `packages/ai/test/embedding.test.ts` and
//! `packages/ai/test/provider/embedding.recorded.test.ts`.

#![cfg(feature = "embedding")]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use opencode_ai::providers::{
    alibaba::{self, AlibabaConfig},
    azure, cohere, deepinfra, digitalocean, fireworks, google, google_vertex, openai,
    openai_compatible, opencode, openrouter, vercel_ai_gateway,
};
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiErrorReason, Client, EmbeddingInputType, EmbeddingRequest, EmbeddingResponse, EmbeddingValue,
    HttpOptions, ImageMeter, MediaAsset, Model, ModelDefinition, Timeout, TimeoutConfig,
    TimeoutScope, Usage, UsageFlow,
};
use opencode_ai_replay::{CassetteTransport, ReplayOptions};
use serde_json::{Map, Value, json};

const VALUES: [&str; 2] = [
    "The invoice was charged twice.",
    "Refund the duplicate payment.",
];

fn cassette_client(cassette: &str) -> (Client, CassetteTransport) {
    let transport =
        CassetteTransport::load(cassette, ReplayOptions::default()).expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    (client, transport)
}

struct FnTransport<F>(F);

impl<F> Transport for FnTransport<F>
where
    F: Fn(HttpRequest) -> Result<HttpResponse, TransportError> + Send + Sync + 'static,
{
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let res = (self.0)(request);
        Box::pin(async move { res })
    }
}

fn mock_client<F>(handler: F) -> Client
where
    F: Fn(HttpRequest) -> Result<HttpResponse, TransportError> + Send + Sync + 'static,
{
    Client::builder()
        .transport(Arc::new(FnTransport(handler)))
        .build()
        .unwrap()
}

fn offline_client() -> Client {
    mock_client(|req| {
        panic!(
            "an invalid embedding request reached the network: {}",
            req.url
        )
    })
}

fn json_response(status: u16, body: Value) -> Result<HttpResponse, TransportError> {
    let bytes = Bytes::from(serde_json::to_vec(&body).unwrap());
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    Ok(HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::iter(vec![Ok(bytes)])),
    })
}

fn parse_req_body(req: &HttpRequest) -> Value {
    let bytes = req.body.as_ref().expect("request body present");
    serde_json::from_slice(bytes).expect("valid JSON request body")
}

async fn assert_recorded_embedding(client: &Client, model: Model) -> EmbeddingResponse {
    let response = client
        .embed(
            EmbeddingRequest::new(model, VALUES)
                .dimensions(256)
                .input_type(EmbeddingInputType::Document),
        )
        .await
        .unwrap();
    assert_eq!(response.embeddings.len(), 2);
    for vector in &response.embeddings {
        assert_eq!(vector.len(), 256);
    }
    assert_ne!(response.embeddings[0], response.embeddings[1]);
    assert!(
        response
            .usage
            .as_ref()
            .and_then(|u| u.input_tokens)
            .unwrap_or(0)
            > 0
    );
    response
}

// ---------------------------------------------------------------------------
// Recorded cassette conformance tests (7 / 7)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_openai_embedding_with_requested_dimensions() {
    let (client, transport) =
        cassette_client("openai-embedding/embeds-text-with-requested-dimensions");
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .embedding_with(
            "text-embedding-3-small",
            ModelDefinition::api("openai-embeddings"),
        )
        .unwrap();
    assert_recorded_embedding(&client, model).await;
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_cohere_embedding_through_compatibility_api() {
    let (client, transport) =
        cassette_client("cohere-embedding/embeds-text-through-the-compatibility-api");
    let model = cohere::Cohere::from_env()
        .api_key("fixture")
        .embedding_with("embed-v4.0", ModelDefinition::api("openai-embeddings"))
        .unwrap();
    assert_recorded_embedding(&client, model).await;
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_embedding_through_batch_embed_contents() {
    let (client, transport) =
        cassette_client("google-embedding/embeds-text-through-batchembedcontents");
    let model = google::Google::from_env()
        .api_key("fixture")
        .embedding_with(
            "gemini-embedding-2",
            ModelDefinition::api("google-embed-content"),
        )
        .unwrap();
    assert_recorded_embedding(&client, model).await;
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_embedding_image_and_text_into_one_vector_each() {
    let (client, transport) =
        cassette_client("google-embedding/embeds-an-image-and-text-into-one-vector-each");
    let image_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ai/test/fixtures/images/edit-source.jpg");
    let image = MediaAsset::from_file_sync(&image_path).unwrap();
    assert_eq!(image.media_type, "image/jpeg");

    let model = google::Google::from_env()
        .api_key("fixture")
        .embedding_with(
            "gemini-embedding-2",
            ModelDefinition::api("google-embed-content"),
        )
        .unwrap();

    let response = client
        .embed(
            EmbeddingRequest::new(
                model,
                [
                    EmbeddingValue::Media(image),
                    EmbeddingValue::Text("A small square image.".into()),
                ],
            )
            .dimensions(128),
        )
        .await
        .unwrap();

    assert_eq!(response.embeddings.len(), 2);
    for vector in &response.embeddings {
        assert_eq!(vector.len(), 128);
    }
    let usage = response.usage.expect("usage present");
    assert!(usage.input_tokens.unwrap_or(0) > 258);
    assert_eq!(
        usage.image,
        Some(UsageFlow {
            input: Some(ImageMeter {
                tokens: Some(258),
                ..Default::default()
            }),
            output: None,
        })
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_embedding_maps_input_type_to_task_type_for_gemini_embedding_001() {
    let (client, transport) =
        cassette_client("google-embedding/maps-inputtype-to-a-task-type-for-gemini-embedding-001");
    let model = google::Google::from_env()
        .api_key("fixture")
        .embedding_with(
            "gemini-embedding-001",
            ModelDefinition::api("google-embed-content"),
        )
        .unwrap();

    let query = client
        .embed(
            EmbeddingRequest::new(model.clone(), [VALUES[0]])
                .dimensions(64)
                .input_type(EmbeddingInputType::Query),
        )
        .await
        .unwrap();
    let document = client
        .embed(
            EmbeddingRequest::new(model, [VALUES[0]])
                .dimensions(64)
                .input_type(EmbeddingInputType::Document),
        )
        .await
        .unwrap();

    assert_eq!(query.embeddings[0].len(), 64);
    assert_ne!(query.embeddings[0], document.embeddings[0]);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_vertex_embedding_through_predict() {
    let (client, transport) =
        cassette_client("google-vertex-embedding/embeds-text-through-predict");
    let model = google_vertex::GoogleVertex::builder()
        .api_key("fixture")
        .build()
        .embedding_with(
            "text-embedding-005",
            ModelDefinition::api("google-vertex-predict-embeddings"),
        )
        .unwrap();
    assert_recorded_embedding(&client, model).await;
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_vertex_embedding_gemini_001_one_text_per_predict_request() {
    let (client, transport) = cassette_client(
        "google-vertex-embedding/embeds-gemini-embedding-001-one-text-per-predict-request",
    );
    let model = google_vertex::GoogleVertex::builder()
        .api_key("fixture")
        .build()
        .embedding_with(
            "gemini-embedding-001",
            ModelDefinition::api("google-vertex-predict-embeddings"),
        )
        .unwrap();
    assert_recorded_embedding(&client, model).await;
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// Ported unit tests from packages/ai/test/embedding.test.ts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sends_text_values_to_openai_and_returns_vectors_in_value_order() {
    let client = mock_client(|req| {
        assert_eq!(req.url, "https://api.openai.com/v1/embeddings");
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer openai-key")
        );
        assert_eq!(
            parse_req_body(&req),
            json!({
                "encoding_format": "float",
                "user": "user-1",
                "model": "text-embedding-3-small",
                "input": ["first", "second"],
                "dimensions": 2,
            })
        );
        json_response(
            200,
            json!({
                "object": "list",
                "model": "text-embedding-3-small",
                "data": [
                    { "object": "embedding", "index": 1, "embedding": [0.3, 0.4] },
                    { "object": "embedding", "index": 0, "embedding": [0.1, 0.2] },
                ],
                "usage": { "prompt_tokens": 4, "total_tokens": 4 },
            }),
        )
    });

    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .embedding("text-embedding-3-small");
    let response = client
        .embed(
            EmbeddingRequest::new(model, ["first", "second"])
                .dimensions(2)
                .input_type(EmbeddingInputType::Query)
                .provider_options(opencode_ai::providers::openai::OpenAiEmbeddingOptions {
                    user: Some("user-1".into()),
                    ..Default::default()
                }),
        )
        .await
        .unwrap();

    assert_eq!(response.embeddings, vec![vec![0.1, 0.2], vec![0.3, 0.4]]);
    assert_eq!(
        response.usage,
        Some(Usage {
            input_tokens: Some(4),
            total_tokens: Some(4),
            ..Default::default()
        })
    );
    let openai_meta = &response.native.as_ref().unwrap()["openai"];
    assert_eq!(openai_meta["model"], "text-embedding-3-small");
    assert_eq!(
        openai_meta["usage"],
        json!({ "prompt_tokens": 4, "total_tokens": 4 })
    );
}

#[tokio::test]
async fn sends_host_fields_through_openai_compatible_and_decodes_base64_vectors() {
    let client = mock_client(|req| {
        assert_eq!(req.url, "https://integrate.api.nvidia.test/v1/embeddings");
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer nvidia-key")
        );
        assert_eq!(
            parse_req_body(&req),
            json!({
                "encoding_format": "base64",
                "input_type": "passage",
                "truncate": "END",
                "model": "nvidia/nemotron-3.5-embed-1b",
                "input": ["a document"],
            })
        );
        let mut raw = Vec::new();
        raw.extend_from_slice(&1.0f32.to_le_bytes());
        raw.extend_from_slice(&(-2.0f32).to_le_bytes());
        let encoded = STANDARD.encode(raw);
        json_response(200, json!({ "data": [{ "embedding": encoded }] }))
    });

    let mut body = Map::new();
    body.insert("truncate".into(), json!("END"));
    let model = openai_compatible::OpenAiCompatible::with_id(
        "nvidia",
        "https://integrate.api.nvidia.test/v1/",
    )
    .api_key("nvidia-key")
    .embedding_with(
        "nvidia/nemotron-3.5-embed-1b",
        ModelDefinition::default().http(HttpOptions::default().body(body)),
    )
    .unwrap();

    let response = client
        .embed(
            EmbeddingRequest::new(model, ["a document"])
                .provider_options(opencode_ai::providers::openai::OpenAiEmbeddingOptions {
                    encoding_format: Some("base64".into()),
                    ..Default::default()
                })
                .http(HttpOptions::default().body(json!({ "input_type": "passage" }))),
        )
        .await
        .unwrap();

    assert_eq!(response.embeddings, vec![vec![1.0, -2.0]]);
    assert!(response.usage.is_none());
    assert_eq!(response.native.as_ref().unwrap()["nvidia"], Map::new());
}

#[tokio::test]
async fn rejects_media_values_before_sending_to_openai() {
    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .embedding("text-embedding-3-small");
    let err = offline_client()
        .embed(EmbeddingRequest::new(
            model,
            [
                EmbeddingValue::Text("caption".into()),
                EmbeddingValue::Media(MediaAsset::from_bytes(vec![1, 2, 3], "image/png")),
            ],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Unsupported { .. }));
    assert!(err.message().contains("embeds text only"));
}

#[tokio::test]
async fn rejects_empty_value_list() {
    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .embedding("text-embedding-3-small");
    let err = offline_client()
        .embed(EmbeddingRequest::new(model, Vec::<String>::new()))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert!(err.message().contains("Embedding values must not be empty"));
}

#[tokio::test]
async fn fails_when_host_returns_different_number_of_vectors() {
    let client = mock_client(|_| {
        json_response(200, json!({ "data": [{ "index": 0, "embedding": [0.1] }] }))
    });
    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .embedding("text-embedding-3-small");
    let err = client
        .embed(EmbeddingRequest::new(model, ["one", "two"]))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    assert!(err.message().contains("Expected 2 embeddings, got 1"));
}

#[tokio::test]
async fn batches_google_values_as_one_content_each_and_maps_input_type_to_task_type() {
    let client = mock_client(|req| {
        assert_eq!(
            req.url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-embedding-2:batchEmbedContents"
        );
        assert_eq!(
            req.headers.get("x-goog-api-key").map(String::as_str),
            Some("google-key")
        );
        assert_eq!(
            parse_req_body(&req),
            json!({
                "requests": [
                    {
                        "model": "models/gemini-embedding-2",
                        "content": { "parts": [{ "text": "a caption" }] },
                        "taskType": "RETRIEVAL_DOCUMENT",
                        "outputDimensionality": 256,
                        "title": "Restroom",
                    },
                    {
                        "model": "models/gemini-embedding-2",
                        "content": { "parts": [{ "inlineData": { "mimeType": "image/png", "data": "iVBORw0KGgo=" } }] },
                        "taskType": "RETRIEVAL_DOCUMENT",
                        "outputDimensionality": 256,
                        "title": "Restroom",
                    },
                ],
            })
        );
        json_response(
            200,
            json!({
                "embeddings": [{ "values": [0.1, 0.2] }, { "values": [0.3, 0.4] }],
                "usageMetadata": { "promptTokenCount": 260 },
            }),
        )
    });

    let model = google::Google::from_env()
        .api_key("google-key")
        .embedding("gemini-embedding-2");
    let response = client
        .embed(
            EmbeddingRequest::new(
                model,
                [
                    EmbeddingValue::Text("a caption".into()),
                    EmbeddingValue::Media(MediaAsset::from_base64("iVBORw0KGgo=", "image/png")),
                ],
            )
            .dimensions(256)
            .input_type(EmbeddingInputType::Document)
            .provider_options(opencode_ai::providers::google::GoogleEmbeddingOptions {
                title: Some("Restroom".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    assert_eq!(response.embeddings, vec![vec![0.1, 0.2], vec![0.3, 0.4]]);
    assert_eq!(
        response.usage,
        Some(Usage {
            input_tokens: Some(260),
            ..Default::default()
        })
    );
    assert_eq!(
        response.native.as_ref().unwrap()["google"]["usageMetadata"],
        json!({ "promptTokenCount": 260 })
    );
}

#[tokio::test]
async fn lets_google_task_type_option_replace_input_type_mapping_and_sends_settings() {
    let client = mock_client(|req| {
        assert_eq!(req.headers.get("x-test").map(String::as_str), Some("yes"));
        assert_eq!(
            parse_req_body(&req),
            json!({
                "requests": [{
                    "model": "models/gemini-embedding-001",
                    "content": { "parts": [{ "text": "query" }] },
                    "taskType": "CODE_RETRIEVAL_QUERY",
                }],
                "extra": true,
            })
        );
        json_response(200, json!({ "embeddings": [{ "values": [1] }] }))
    });

    let mut body = Map::new();
    body.insert("extra".into(), json!(true));
    let model = google::Google::from_env()
        .api_key("google-key")
        .header("x-test", "yes")
        .embedding_with(
            "gemini-embedding-001",
            ModelDefinition::default().http(HttpOptions::default().body(body)),
        )
        .unwrap();

    let response = client
        .embed(
            EmbeddingRequest::new(model, ["query"])
                .input_type(EmbeddingInputType::Query)
                .provider_options(opencode_ai::providers::google::GoogleEmbeddingOptions {
                    task_type: Some("CODE_RETRIEVAL_QUERY".into()),
                    ..Default::default()
                }),
        )
        .await
        .unwrap();

    assert!(response.usage.is_none());
    assert_eq!(response.native.as_ref().unwrap()["google"], Map::new());
}

#[tokio::test]
async fn splits_more_than_100_google_values_across_batches_and_joins_in_order() {
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let sizes_clone = sizes.clone();
    let client = mock_client(move |req| {
        let body = parse_req_body(&req);
        let reqs = body["requests"].as_array().unwrap();
        sizes_clone.lock().unwrap().push(reqs.len());
        let embeddings: Vec<Value> = reqs
            .iter()
            .map(|r| {
                let n: f64 = r["content"]["parts"][0]["text"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap();
                json!({ "values": [n] })
            })
            .collect();
        json_response(
            200,
            json!({
                "embeddings": embeddings,
                "usageMetadata": { "promptTokenCount": reqs.len() },
            }),
        )
    });

    let model = google::Google::from_env()
        .api_key("google-key")
        .embedding("gemini-embedding-2");
    let values: Vec<String> = (0..105).map(|i| i.to_string()).collect();
    let response = client
        .embed(EmbeddingRequest::new(model, values))
        .await
        .unwrap();

    let mut seen = sizes.lock().unwrap().clone();
    seen.sort();
    assert_eq!(seen, vec![5, 100]);
    let expected: Vec<Vec<f64>> = (0..105).map(|i| vec![i as f64]).collect();
    assert_eq!(response.embeddings, expected);
    assert_eq!(
        response.usage,
        Some(Usage {
            input_tokens: Some(105),
            ..Default::default()
        })
    );
    assert_eq!(
        response.native.as_ref().unwrap()["google"]["responses"],
        json!([
            { "usageMetadata": { "promptTokenCount": 100 } },
            { "usageMetadata": { "promptTokenCount": 5 } },
        ])
    );
}

#[tokio::test]
async fn sends_one_vertex_embed_content_request_per_value_with_embed_content_config() {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let bodies_clone = bodies.clone();
    let client = mock_client(move |req| {
        assert_eq!(
            req.url,
            "https://aiplatform.us.rep.googleapis.com/v1beta1/projects/proj/locations/us/publishers/google/models/gemini-embedding-2:embedContent"
        );
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer vertex-token")
        );
        let body = parse_req_body(&req);
        let is_text = body["content"]["parts"][0].get("text").is_some();
        bodies_clone.lock().unwrap().push(body);
        json_response(
            200,
            json!({
                "embedding": { "values": [if is_text { 1 } else { 2 }] },
                "usageMetadata": { "promptTokenCount": 3 },
                "truncated": false,
            }),
        )
    });

    let model = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .project("proj")
        .location("us")
        .build()
        .embedding("gemini-embedding-2")
        .unwrap();

    let response = client
        .embed(
            EmbeddingRequest::new(
                model,
                [
                    EmbeddingValue::Text("first".into()),
                    EmbeddingValue::Media(MediaAsset::from_base64("JVBERi0=", "application/pdf")),
                ],
            )
            .dimensions(128)
            .provider_options(
                opencode_ai::providers::google_vertex::GoogleVertexEmbeddingOptions {
                    document_ocr: Some(true),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();

    let recorded = bodies.lock().unwrap();
    assert!(recorded.contains(&json!({
        "content": { "parts": [{ "text": "first" }] },
        "embedContentConfig": { "outputDimensionality": 128, "documentOcr": true },
    })));
    assert!(recorded.contains(&json!({
        "content": { "parts": [{ "inlineData": { "mimeType": "application/pdf", "data": "JVBERi0=" } }] },
        "embedContentConfig": { "outputDimensionality": 128, "documentOcr": true },
    })));
    assert_eq!(response.embeddings, vec![vec![1.0], vec![2.0]]);
    assert_eq!(
        response.usage,
        Some(Usage {
            input_tokens: Some(6),
            ..Default::default()
        })
    );
    assert_eq!(
        response.native.as_ref().unwrap()["vertex"]["responses"],
        json!([
            { "usageMetadata": { "promptTokenCount": 3 }, "truncated": false },
            { "usageMetadata": { "promptTokenCount": 3 }, "truncated": false },
        ])
    );
}

#[test]
fn rejects_vertex_express_mode_keys_for_embed_content() {
    let err = google_vertex::GoogleVertex::builder()
        .api_key("vertex-key")
        .build()
        .embedding("gemini-embedding-2")
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));
    assert!(
        err.message()
            .contains("does not support Express Mode API keys")
    );
}

#[tokio::test]
async fn sends_vertex_text_embedding_models_through_predict_with_instances_and_parameters() {
    let client = mock_client(|req| {
        assert_eq!(
            req.url,
            "https://aiplatform.googleapis.com/v1/publishers/google/models/text-embedding-005:predict"
        );
        assert_eq!(
            req.headers.get("x-goog-api-key").map(String::as_str),
            Some("vertex-key")
        );
        assert_eq!(
            parse_req_body(&req),
            json!({
                "instances": [
                    { "content": "first", "task_type": "RETRIEVAL_QUERY", "title": "Docs" },
                    { "content": "second", "task_type": "RETRIEVAL_QUERY", "title": "Docs" },
                ],
                "parameters": { "outputDimensionality": 256, "autoTruncate": false },
            })
        );
        json_response(
            200,
            json!({
                "predictions": [
                    { "embeddings": { "values": [0.1], "statistics": { "token_count": 2, "truncated": false } } },
                    { "embeddings": { "values": [0.2], "statistics": { "token_count": 3, "truncated": false } } },
                ],
                "metadata": { "billableCharacterCount": 11 },
            }),
        )
    });

    let model = google_vertex::GoogleVertex::builder()
        .api_key("vertex-key")
        .build()
        .embedding("text-embedding-005")
        .unwrap();
    let response = client
        .embed(
            EmbeddingRequest::new(model, ["first", "second"])
                .dimensions(256)
                .input_type(EmbeddingInputType::Query)
                .provider_options(
                    opencode_ai::providers::google_vertex::GoogleVertexPredictEmbeddingOptions {
                        title: Some("Docs".into()),
                        auto_truncate: Some(false),
                        ..Default::default()
                    },
                ),
        )
        .await
        .unwrap();

    assert_eq!(response.embeddings, vec![vec![0.1], vec![0.2]]);
    assert_eq!(
        response.usage,
        Some(Usage {
            input_tokens: Some(5),
            ..Default::default()
        })
    );
    assert_eq!(
        response.native.as_ref().unwrap()["vertex"],
        serde_json::from_value::<Map<String, Value>>(json!({
            "statistics": [
                { "token_count": 2, "truncated": false },
                { "token_count": 3, "truncated": false },
            ],
            "metadata": { "billableCharacterCount": 11 },
        }))
        .unwrap()
    );
}

#[tokio::test]
async fn sends_gemini_embedding_001_on_vertex_one_text_per_predict_request() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sent_clone = sent.clone();
    let client = mock_client(move |req| {
        let body = parse_req_body(&req);
        let instances = body["instances"].as_array().unwrap();
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0]["task_type"], "CLUSTERING");
        assert!(body.get("parameters").is_none());
        let content = instances[0]["content"].as_str().unwrap().to_owned();
        let n: f64 = content.parse().unwrap();
        sent_clone.lock().unwrap().push(content);
        json_response(
            200,
            json!({ "predictions": [{ "embeddings": { "values": [n] } }] }),
        )
    });

    let model = google_vertex::GoogleVertex::builder()
        .api_key("vertex-key")
        .build()
        .embedding("gemini-embedding-001")
        .unwrap();
    let response = client
        .embed(
            EmbeddingRequest::new(model, ["0", "1", "2"]).provider_options(
                opencode_ai::providers::google_vertex::GoogleVertexPredictEmbeddingOptions {
                    task_type: Some("CLUSTERING".into()),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();

    let mut seen = sent.lock().unwrap().clone();
    seen.sort();
    assert_eq!(seen, vec!["0", "1", "2"]);
    assert_eq!(response.embeddings, vec![vec![0.0], vec![1.0], vec![2.0]]);
    assert!(response.usage.is_none());
}

#[tokio::test]
async fn splits_more_than_250_vertex_predict_values() {
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let sizes_clone = sizes.clone();
    let client = mock_client(move |req| {
        let body = parse_req_body(&req);
        let instances = body["instances"].as_array().unwrap();
        sizes_clone.lock().unwrap().push(instances.len());
        let predictions: Vec<Value> = instances
            .iter()
            .map(|inst| {
                let n: f64 = inst["content"].as_str().unwrap().parse().unwrap();
                json!({ "embeddings": { "values": [n] } })
            })
            .collect();
        json_response(200, json!({ "predictions": predictions }))
    });

    let model = google_vertex::GoogleVertex::builder()
        .api_key("vertex-key")
        .build()
        .embedding("text-multilingual-embedding-002")
        .unwrap();
    let values: Vec<String> = (0..251).map(|i| i.to_string()).collect();
    let response = client
        .embed(EmbeddingRequest::new(model, values))
        .await
        .unwrap();

    let mut seen = sizes.lock().unwrap().clone();
    seen.sort();
    assert_eq!(seen, vec![1, 250]);
    let expected: Vec<Vec<f64>> = (0..251).map(|i| vec![i as f64]).collect();
    assert_eq!(response.embeddings, expected);
}

#[tokio::test]
async fn rejects_media_values_before_sending_to_vertex_predict() {
    let model = google_vertex::GoogleVertex::builder()
        .api_key("vertex-key")
        .build()
        .embedding("text-embedding-005")
        .unwrap();
    let err = offline_client()
        .embed(EmbeddingRequest::new(
            model,
            [MediaAsset::from_bytes(vec![1, 2, 3], "image/png")],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Unsupported { .. }));
    assert!(err.message().contains("embeds text only"));
}

#[tokio::test]
async fn sends_tuned_vertex_embedding_endpoints_through_predict() {
    let client = mock_client(|req| {
        assert_eq!(
            req.url,
            "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/proj/locations/us-central1/endpoints/123:predict"
        );
        json_response(
            200,
            json!({ "predictions": [{ "embeddings": { "values": [1] } }] }),
        )
    });

    let model = google_vertex::GoogleVertex::builder()
        .access_token("vertex-token")
        .project("proj")
        .location("us-central1")
        .build()
        .embedding("endpoints/123")
        .unwrap();

    let response = client
        .embed(EmbeddingRequest::new(model, ["text"]))
        .await
        .unwrap();
    assert_eq!(response.embeddings, vec![vec![1.0]]);
}

// ---------------------------------------------------------------------------
// Coverage for every TS embedding provider + decode/validation/timeout edges
// ---------------------------------------------------------------------------

#[tokio::test]
async fn covers_all_remaining_embedding_providers_urls_and_auth() {
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen_clone = seen.clone();
    let client = mock_client(move |req| {
        let auth = req
            .headers
            .get("authorization")
            .or_else(|| req.headers.get("api-key"))
            .cloned()
            .unwrap_or_default();
        seen_clone.lock().unwrap().push((req.url.clone(), auth));
        json_response(200, json!({ "data": [{ "embedding": [0.5] }] }))
    });

    let models = vec![
        openrouter::OpenRouter::from_env()
            .api_key("or-key")
            .embedding("openai/text-embedding-3-small"),
        vercel_ai_gateway::VercelAiGateway::from_env()
            .api_key("v-key")
            .embedding("openai/text-embedding-3-small"),
        deepinfra::DeepInfra::from_env()
            .api_key("di-key")
            .embedding("BAAI/bge-large-en-v1.5"),
        deepinfra::DeepInfra::from_env()
            .base_url("https://proxy.deepinfra.test/v1")
            .api_key("di-key2")
            .embedding("BAAI/bge-large-en-v1.5"),
        fireworks::Fireworks::from_env()
            .api_key("fw-key")
            .embedding("nomic-ai/nomic-embed-text-v1.5"),
        digitalocean::DigitalOcean::from_env()
            .api_key("do-key")
            .embedding("text-embedding-3-small"),
        opencode::OpenCode::from_env()
            .api_key("oc-key")
            .embedding("bge-m3"),
        alibaba::Alibaba::region("ap-southeast-1")
            .unwrap()
            .api_key("ali-key")
            .embedding("text-embedding-v3"),
        azure::Azure::resource("my-res")
            .api_key("az-key")
            .build()
            .unwrap()
            .embedding("text-embedding-3-small"),
        azure::Azure::resource("my-res")
            .use_deployment_based_urls(true)
            .api_version("2024-06-01")
            .api_key("az-dep-key")
            .build()
            .unwrap()
            .embedding("embed-dep"),
    ];

    for model in models {
        let res = client
            .embed(EmbeddingRequest::new(model, ["hello"]))
            .await
            .unwrap();
        assert_eq!(res.embeddings, vec![vec![0.5]]);
    }

    let recorded = seen.lock().unwrap();
    assert_eq!(
        *recorded,
        vec![
            ("https://openrouter.ai/api/v1/embeddings".into(), "Bearer or-key".into()),
            ("https://ai-gateway.vercel.sh/v1/embeddings".into(), "Bearer v-key".into()),
            ("https://api.deepinfra.com/v1/openai/embeddings".into(), "Bearer di-key".into()),
            ("https://proxy.deepinfra.test/v1/openai/embeddings".into(), "Bearer di-key2".into()),
            ("https://api.fireworks.ai/inference/v1/embeddings".into(), "Bearer fw-key".into()),
            ("https://inference.do-ai.run/v1/embeddings".into(), "Bearer do-key".into()),
            ("https://opencode.ai/inference/openai/v1/embeddings".into(), "Bearer oc-key".into()),
            (
                "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/embeddings".into(),
                "Bearer ali-key".into()
            ),
            (
                "https://my-res.openai.azure.com/openai/v1/embeddings?api-version=v1".into(),
                "az-key".into()
            ),
            (
                "https://my-res.openai.azure.com/openai/deployments/embed-dep/embeddings?api-version=2024-06-01".into(),
                "az-dep-key".into()
            ),
        ]
    );

    // Config validation errors
    assert!(matches!(
        alibaba::Alibaba::from_config(AlibabaConfig::default())
            .unwrap_err()
            .reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));
    assert!(matches!(
        alibaba::Alibaba::region("eu-central-1")
            .unwrap_err()
            .reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));
    assert!(matches!(
        azure::Azure::builder().build().unwrap_err().reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));
}

#[tokio::test]
async fn rejects_invalid_base64_embedding() {
    let client = mock_client(|_| {
        json_response(
            200,
            json!({ "data": [{ "embedding": "!!!not-base64!!!" }] }),
        )
    });
    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .embedding("text-embedding-3-small");
    let err = client
        .embed(EmbeddingRequest::new(model, ["hello"]))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

#[tokio::test]
async fn rejects_zero_dimensions_before_network() {
    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .embedding("text-embedding-3-small");
    let err = offline_client()
        .embed(EmbeddingRequest::new(model, ["hello"]).dimensions(0))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
}

#[tokio::test(start_paused = true)]
async fn enforces_fake_clock_headers_timeout_on_embed() {
    struct HangingTransport;
    impl Transport for HangingTransport {
        fn send(&self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            Box::pin(async {
                futures_util::future::pending::<()>().await;
                unreachable!()
            })
        }
    }

    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .embedding("text-embedding-3-small");
    let hanging = Client::builder()
        .transport(Arc::new(HangingTransport))
        .build()
        .unwrap();
    let timeout_err = hanging
        .embed(
            EmbeddingRequest::new(model, ["hello"]).http(HttpOptions::default().timeout(
                TimeoutConfig {
                    headers: Some(Timeout::Duration(Duration::from_millis(25))),
                    ..Default::default()
                },
            )),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        timeout_err.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Headers),
            ..
        }
    ));
}
