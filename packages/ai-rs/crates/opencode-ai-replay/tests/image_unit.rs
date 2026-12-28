//! Exhaustive image protocol & provider unit tests porting:
//! - `packages/ai/test/image.test.ts`
//! - `packages/ai/test/provider/alibaba-images.test.ts`
//! - `packages/ai/test/provider/cloudflare-workers-ai-images.test.ts`
//! - `packages/ai/test/provider/deepinfra-images.test.ts`
//! - `packages/ai/test/provider/minimax-images.test.ts`
//! - `packages/ai/test/provider/xai-images.test.ts`
//! - `packages/ai/test/provider/zai-images.test.ts`

use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use opencode_ai::providers::{
    alibaba, azure,
    cloudflare_workers_ai::{self, CloudflareWorkersAiConfig},
    deepinfra, digitalocean, google, google_vertex, meta, minimax, openai, openai_compatible,
    openrouter, vercel_ai_gateway, xai, zai,
};
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiErrorReason, AuthSource, Client, HttpOptions, ImageRequest, MediaAsset, MediaSource,
    ModelDefinition,
};
use opencode_ai_replay::ManualClock;
use serde_json::{Map, Value, json};
use std::num::NonZeroU32;

#[derive(Debug, Clone)]
struct RecordedCall {
    url: String,
    headers: BTreeMap<String, String>,
    body: String,
}

type HandlerFn = Arc<dyn Fn(HttpRequest, usize) -> HttpResponse + Send + Sync>;

#[derive(Clone)]
struct ScriptedTransport {
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    handler: HandlerFn,
}

impl ScriptedTransport {
    fn new(handler: impl Fn(HttpRequest, usize) -> HttpResponse + Send + Sync + 'static) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            handler: Arc::new(handler),
        }
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl Transport for ScriptedTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let nth = {
            let mut calls = self.calls.lock().unwrap();
            let raw_body = request.body.clone().unwrap_or_default();
            let body = String::from_utf8_lossy(&raw_body).into_owned();
            calls.push(RecordedCall {
                url: request.url.clone(),
                headers: request.headers.clone(),
                body,
            });
            calls.len()
        };
        let handler = self.handler.clone();
        Box::pin(async move { Ok(handler(request, nth)) })
    }
}

fn resp_with_headers(
    status: u16,
    headers: BTreeMap<String, String>,
    body: impl Into<Bytes>,
) -> HttpResponse {
    let bytes = body.into();
    HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::once(async move { Ok(bytes) })),
    }
}

fn json_resp(status: u16, value: Value) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    resp_with_headers(status, headers, serde_json::to_vec(&value).unwrap())
}

fn sse_resp(body: &str) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "text/event-stream".into());
    resp_with_headers(200, headers, body.as_bytes().to_vec())
}

fn obj(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

// ---------------------------------------------------------------------------
// image.test.ts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn retains_response_body_http_and_decode_cause_across_image_providers() {
    let models = [
        openai::OpenAi::from_env()
            .api_key("test")
            .base_url("https://image.test")
            .image("image-model"),
        google::Google::from_env()
            .api_key("test")
            .base_url("https://image.test")
            .image("image-model"),
        xai::Xai::from_env()
            .api_key("test")
            .base_url("https://image.test")
            .image("image-model"),
        zai::Zai::from_env()
            .api_key("test")
            .base_url("https://image.test")
            .image("image-model"),
    ];
    let bad_bodies = [
        r#"{"data":42,"candidates":42,"opaque":{"nested":[1,2]},"trace":"outer"}"#,
        r#"{"invalid":"#,
    ];

    for model in &models {
        for raw_body in &bad_bodies {
            let body_owned = (*raw_body).to_owned();
            let t = ScriptedTransport::new(move |_, _| {
                let mut h = BTreeMap::new();
                h.insert("content-type".into(), "application/json".into());
                h.insert("x-image-trace".into(), "trace-1".into());
                resp_with_headers(200, h, body_owned.as_bytes().to_vec())
            });
            let client = Client::builder().transport(Arc::new(t)).build().unwrap();
            let err = client
                .image()
                .generate(ImageRequest::new(model.clone(), "hello"))
                .await
                .unwrap_err();
            assert!(
                matches!(err.reason(), AiErrorReason::InvalidOutput { .. }),
                "expected InvalidOutput for {}, got {:?}",
                model.provider(),
                err.reason()
            );
            assert!(err.message().contains("invalid response"));
            assert_eq!(err.body(), Some(*raw_body));
            let http = err.http().unwrap();
            assert_eq!(http.status, 200);
            assert_eq!(
                http.headers.get("x-image-trace").map(String::as_str),
                Some("trace-1")
            );
            assert!(http.url.starts_with("https://image.test/"));
            assert!(err.source().is_some());
        }
    }
}

#[tokio::test]
async fn openai_images_options_precedence_defaults_url_results_and_sse_events() {
    // 1. Full option precedence: common < camelCase native < snake_case native < provider http.body < request http.body
    let t = ScriptedTransport::new(|_, _| {
        json_resp(
            200,
            json!({
                "data": [{ "b64_json": "AQID" }, { "b64_json": "BAUG" }],
                "output_format": "webp",
                "size": "2048x2048",
                "quality": "high",
                "background": "opaque",
                "usage": { "input_tokens": 4, "output_tokens": 8, "total_tokens": 12 }
            }),
        )
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();
    let model = openai::OpenAi::from_env()
        .api_key("test")
        .base_url("https://api.openai.test/v1")
        .header("x-default", "yes")
        .image_with(
            "gpt-image-2",
            ModelDefinition::default().http(
                HttpOptions::default()
                    .query_param("api-version", "v1")
                    .body(obj(json!({ "deployment": "test" }))),
            ),
        )
        .unwrap();

    let res = client
        .image()
        .generate(
            ImageRequest::new(model, "A robot tending a rooftop garden")
                .n(NonZeroU32::new(2).unwrap())
                .aspect("1:1")
                .resolution("2K")
                .provider_options(
                    opencode_ai::providers::openai::OpenAiImageOptions::default()
                        .quality("future-quality")
                        .output_format("avif")
                        .output_compression(40)
                        .background("opaque"),
                )
                .http(
                    HttpOptions::default()
                        .header("x-request", "yes")
                        .query_param("trace", "1")
                        .body(json!({
                            "native_default": true,
                            "output_format": "webp",
                            "output_compression": 50,
                            "future_option": "http",
                            "request_metadata": "value"
                        })),
                ),
        )
        .await
        .unwrap();

    assert_eq!(res.images.len(), 2);
    assert_eq!(res.images[0].media_type, "image/webp");
    assert_eq!(
        client.media().bytes(&res.images[0]).await.unwrap(),
        Bytes::from_static(&[1, 2, 3])
    );
    let info = res.images[0].info.as_ref().unwrap();
    assert_eq!(
        (info.format.as_deref(), info.width, info.height),
        (Some("webp"), Some(2048), Some(2048))
    );
    assert_eq!(res.usage.as_ref().unwrap().total_tokens, Some(12));
    let call = &t.calls()[0];
    assert_eq!(
        call.url,
        "https://api.openai.test/v1/images/generations?api-version=v1&trace=1"
    );
    assert_eq!(
        call.headers.get("authorization").map(String::as_str),
        Some("Bearer test")
    );
    assert_eq!(
        call.headers.get("x-default").map(String::as_str),
        Some("yes")
    );
    assert_eq!(
        call.headers.get("x-request").map(String::as_str),
        Some("yes")
    );
    assert_eq!(
        serde_json::from_str::<Value>(&call.body).unwrap(),
        json!({
            "model": "gpt-image-2",
            "prompt": "A robot tending a rooftop garden",
            "n": 2,
            "size": "2048x2048",
            "quality": "future-quality",
            "background": "opaque",
            "output_format": "webp",
            "output_compression": 50,
            "native_default": true,
            "future_option": "http",
            "deployment": "test",
            "request_metadata": "value"
        })
    );

    // 2. Minimal body & JPEG magic-byte sniffing when output_format is absent
    let t_min = ScriptedTransport::new(|_, _| {
        json_resp(200, json!({ "data": [{ "b64_json": "/9j/4AAQ" }] }))
    });
    let c_min = Client::builder()
        .transport(Arc::new(t_min.clone()))
        .build()
        .unwrap();
    let min_res = c_min
        .image()
        .generate(ImageRequest::new(
            openai::OpenAi::from_env()
                .api_key("test")
                .base_url("https://openai.test/v1")
                .image("gpt-image-2"),
            "A lighthouse",
        ))
        .await
        .unwrap();
    assert_eq!(min_res.images[0].media_type, "image/jpeg");
    assert_eq!(
        serde_json::from_str::<Value>(&t_min.calls()[0].body).unwrap(),
        json!({ "model": "gpt-image-2", "prompt": "A lighthouse" })
    );

    // 3. Inline response_format default on openai_compatible & xai, dropped with null
    let t_def =
        ScriptedTransport::new(|_, _| json_resp(200, json!({ "data": [{ "b64_json": "AQID" }] })));
    let c_def = Client::builder()
        .transport(Arc::new(t_def.clone()))
        .build()
        .unwrap();
    c_def
        .image()
        .generate(ImageRequest::new(
            openai_compatible::OpenAiCompatible::new("https://compatible.test/v1")
                .no_auth()
                .image("flux-schnell"),
            "A lighthouse",
        ))
        .await
        .unwrap();
    c_def
        .image()
        .generate(
            ImageRequest::new(
                openai_compatible::OpenAiCompatible::new("https://compatible.test/v1")
                    .no_auth()
                    .image("flux-schnell"),
                "A lighthouse",
            )
            .provider_options(opencode_ai::providers::openai::OpenAiImageOptions {
                response_format: Some("url".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    c_def
        .image()
        .generate(ImageRequest::new(
            openai_compatible::OpenAiCompatible::new("https://compatible.test/v1")
                .no_auth()
                .image("openai/gpt-image-2"),
            "A lighthouse",
        ))
        .await
        .unwrap();
    c_def
        .image()
        .generate(
            ImageRequest::new(
                openai_compatible::OpenAiCompatible::new("https://compatible.test/v1")
                    .no_auth()
                    .image("image-alias"),
                "A lighthouse",
            )
            .http(HttpOptions::default().body(json!({ "response_format": null }))),
        )
        .await
        .unwrap();
    let bodies: Vec<Value> = t_def
        .calls()
        .iter()
        .map(|c| serde_json::from_str(&c.body).unwrap())
        .collect();
    assert_eq!(
        bodies,
        vec![
            json!({ "model": "flux-schnell", "prompt": "A lighthouse", "response_format": "b64_json" }),
            json!({ "model": "flux-schnell", "prompt": "A lighthouse", "response_format": "url" }),
            json!({ "model": "openai/gpt-image-2", "prompt": "A lighthouse" }),
            json!({ "model": "image-alias", "prompt": "A lighthouse" }),
        ]
    );

    // 4. OpenAI-style URL, data URL, b64_json+null url, and empty item
    let dall_e = openai::OpenAi::from_env()
        .api_key("test")
        .base_url("https://openai.test/v1")
        .image("dall-e-3");
    let t_url = ScriptedTransport::new(|_, nth| match nth {
        1 => json_resp(
            200,
            json!({ "data": [{ "url": "https://cdn.image.test/result.png" }] }),
        ),
        2 => json_resp(
            200,
            json!({ "data": [{ "url": "data:image/png;base64,iVBORw==" }] }),
        ),
        3 => json_resp(
            200,
            json!({ "data": [{ "b64_json": "/9j/4AAQ", "url": null }] }),
        ),
        _ => json_resp(200, json!({ "data": [{}] })),
    });
    let c_url = Client::builder()
        .transport(Arc::new(t_url))
        .build()
        .unwrap();
    let r1 = c_url
        .image()
        .generate(ImageRequest::new(dall_e.clone(), "x"))
        .await
        .unwrap();
    assert_eq!(
        r1.images[0].source,
        MediaSource::Url {
            url: "https://cdn.image.test/result.png".into()
        }
    );
    let r2 = c_url
        .image()
        .generate(ImageRequest::new(dall_e.clone(), "x"))
        .await
        .unwrap();
    assert_eq!(r2.images[0].media_type, "image/png");
    assert_eq!(
        r2.images[0].source,
        MediaSource::Base64 {
            data: "iVBORw==".into()
        }
    );
    let r3 = c_url
        .image()
        .generate(ImageRequest::new(dall_e.clone(), "x"))
        .await
        .unwrap();
    assert_eq!(r3.images[0].media_type, "image/jpeg");
    let e4 = c_url
        .image()
        .generate(ImageRequest::new(dall_e, "x"))
        .await
        .unwrap_err();
    assert!(matches!(e4.reason(), AiErrorReason::InvalidOutput { .. }));
    assert!(e4.message().contains("has neither image data nor a URL"));

    // 5. SSE moderation error -> ContentFilter, unknown SSE event ignored
    let t_sse = ScriptedTransport::new(|_, nth| {
        if nth == 1 {
            let ev = json!({
                "type": "error",
                "error": {
                    "type": "image_generation_user_error",
                    "code": "moderation_blocked",
                    "message": "Your request was rejected by the safety system."
                },
                "sequence_number": 0
            });
            sse_resp(&format!("event: error\ndata: {ev}\n\n"))
        } else {
            let e1 = json!({ "type": "image_generation.in_progress", "sequence_number": 0 });
            let e2 = json!({
                "type": "image_generation.completed",
                "b64_json": "iVBORw==",
                "output_format": "png"
            });
            sse_resp(&format!("data: {e1}\n\ndata: {e2}\n\n"))
        }
    });
    let c_sse = Client::builder()
        .transport(Arc::new(t_sse))
        .build()
        .unwrap();
    let mini = openai::OpenAi::from_env()
        .api_key("test")
        .base_url("https://openai.test/v1")
        .image("gpt-image-1-mini");
    let mut s1 = c_sse
        .image()
        .stream(ImageRequest::new(mini.clone(), "x"))
        .await
        .unwrap();
    let err = s1.next().await.unwrap().unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::ContentFilter));
    assert!(err.message().contains("rejected by the safety system"));

    let mut s2 = c_sse
        .image()
        .stream(ImageRequest::new(mini, "x"))
        .await
        .unwrap();
    let mut types = Vec::new();
    while let Some(ev) = s2.next().await {
        types.push(ev.unwrap().event_type());
    }
    assert_eq!(types, vec!["image", "finish"]);
}

#[tokio::test]
async fn openai_edits_multipart_json_chatgpt_openrouter_vercel_and_sizing_conflicts() {
    // 1. Multipart edit with reserved-field protection
    let t_mp =
        ScriptedTransport::new(|_, _| json_resp(200, json!({ "data": [{ "b64_json": "AQID" }] })));
    let c_mp = Client::builder()
        .transport(Arc::new(t_mp.clone()))
        .build()
        .unwrap();
    let model = openai::OpenAi::from_env()
        .api_key("test")
        .base_url("https://api.openai.test/v1")
        .image("future-model");
    c_mp.image()
        .generate(
            ImageRequest::new(model.clone(), "Combine these images")
                .image(MediaAsset::from_bytes(vec![1, 2, 3], "image/png"))
                .image(MediaAsset::from_data_url("data:image/jpeg;base64,BAUG").unwrap())
                .provider_options(
                    opencode_ai::providers::openai::OpenAiImageOptions::default()
                        .mask(MediaAsset::from_bytes(vec![7, 8, 9], "image/png"))
                        .quality("high"),
                )
                .http(HttpOptions::default().body(json!({ "future_option": true })))
                .http(
                    HttpOptions::default()
                        .header("content-type", "application/json")
                        .body(obj(json!({
                            "quality": "low",
                            "model": "corrupt",
                            "prompt": "corrupt",
                            "image": "corrupt",
                            "image[]": "corrupt"
                        }))),
                ),
        )
        .await
        .unwrap();
    let mp_call = &t_mp.calls()[0];
    assert_eq!(mp_call.url, "https://api.openai.test/v1/images/edits");
    assert!(mp_call.headers["content-type"].starts_with("multipart/form-data; boundary="));
    assert!(mp_call.body.contains("name=\"model\"\r\n\r\nfuture-model"));
    assert!(
        mp_call
            .body
            .contains("name=\"prompt\"\r\n\r\nCombine these images")
    );
    assert_eq!(mp_call.body.matches("name=\"image[]\"").count(), 2);
    assert!(mp_call.body.contains("name=\"mask\""));
    assert!(mp_call.body.contains("name=\"quality\"\r\n\r\nlow"));
    assert!(!mp_call.body.contains("corrupt"));

    // 2. JSON edits for URL + provider ref + mask ref
    let t_je =
        ScriptedTransport::new(|_, _| json_resp(200, json!({ "data": [{ "b64_json": "AQID" }] })));
    let c_je = Client::builder()
        .transport(Arc::new(t_je.clone()))
        .build()
        .unwrap();
    c_je.image()
        .generate(
            ImageRequest::new(model.clone(), "Combine these images")
                .image(MediaAsset::from_url("https://example.test/source.png"))
                .image(MediaAsset::from_provider_ref("openai", "file_123"))
                .provider_options(
                    opencode_ai::providers::openai::OpenAiImageOptions::default()
                        .mask(MediaAsset::from_provider_ref("openai", "file_mask")),
                )
                .http(HttpOptions::default().body(obj(json!({ "future_option": true })))),
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&t_je.calls()[0].body).unwrap(),
        json!({
            "model": "future-model",
            "prompt": "Combine these images",
            "images": [{ "image_url": "https://example.test/source.png" }, { "file_id": "file_123" }],
            "mask": { "file_id": "file_mask" },
            "future_option": true
        })
    );

    // 3. ChatGPT backend sends byte edits as JSON (no multipart)
    let t_cg =
        ScriptedTransport::new(|_, _| json_resp(200, json!({ "data": [{ "b64_json": "AQID" }] })));
    let c_cg = Client::builder()
        .transport(Arc::new(t_cg.clone()))
        .build()
        .unwrap();
    let cg_model = openai::OpenAi::builder()
        .base_url("https://chatgpt.com/backend-api/codex")
        .build()
        .api_key("test")
        .image("gpt-image-2");
    c_cg.image()
        .generate(
            ImageRequest::new(cg_model, "Add a red cap")
                .image(MediaAsset::from_bytes(vec![1, 2, 3], "image/png")),
        )
        .await
        .unwrap();
    assert_eq!(
        t_cg.calls()[0].url,
        "https://chatgpt.com/backend-api/codex/images/edits"
    );
    assert_eq!(t_cg.calls()[0].headers["content-type"], "application/json");
    assert_eq!(
        serde_json::from_str::<Value>(&t_cg.calls()[0].body).unwrap(),
        json!({
            "model": "gpt-image-2",
            "prompt": "Add a red cap",
            "images": [{ "image_url": "data:image/png;base64,AQID" }]
        })
    );

    // 4. OpenRouter input_references, sizing tiers, 8K omitted, and mask rejection
    let t_or =
        ScriptedTransport::new(|_, _| json_resp(200, json!({ "data": [{ "b64_json": "AQID" }] })));
    let c_or = Client::builder()
        .transport(Arc::new(t_or.clone()))
        .build()
        .unwrap();
    let or = openrouter::OpenRouter::from_env()
        .api_key("test")
        .base_url("https://openrouter.test/v1");
    c_or.image()
        .generate(
            ImageRequest::new(or.image("google/gemini-3.1-flash-image"), "A lighthouse")
                .aspect("16:9")
                .resolution("0.5K"),
        )
        .await
        .unwrap();
    c_or.image()
        .generate(
            ImageRequest::new(or.image("x/y"), "A lighthouse")
                .aspect("1:1")
                .resolution("8K"),
        )
        .await
        .unwrap();
    c_or.image()
        .generate(
            ImageRequest::new(or.image("openai/gpt-image-1-mini"), "Combine these images")
                .image(MediaAsset::from_bytes(vec![1, 2, 3], "image/png"))
                .image(MediaAsset::from_url("https://example.test/source.png"))
                .provider_options(
                    opencode_ai::providers::openai::OpenAiImageOptions::default().quality("low"),
                ),
        )
        .await
        .unwrap();
    let or_calls = t_or.calls();
    assert_eq!(
        serde_json::from_str::<Value>(&or_calls[0].body).unwrap(),
        json!({ "model": "google/gemini-3.1-flash-image", "prompt": "A lighthouse", "aspect_ratio": "16:9", "resolution": "512" })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&or_calls[1].body).unwrap(),
        json!({ "model": "x/y", "prompt": "A lighthouse", "aspect_ratio": "1:1" })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&or_calls[2].body).unwrap(),
        json!({
            "model": "openai/gpt-image-1-mini",
            "prompt": "Combine these images",
            "input_references": [
                { "type": "image_url", "image_url": { "url": "data:image/png;base64,AQID" } },
                { "type": "image_url", "image_url": { "url": "https://example.test/source.png" } }
            ],
            "quality": "low"
        })
    );
    let mask_err = c_or
        .image()
        .generate(
            ImageRequest::new(or.image("openai/gpt-image-1-mini"), "Paint")
                .image(MediaAsset::from_bytes(vec![1, 2, 3], "image/png"))
                .provider_options(
                    opencode_ai::providers::openai::OpenAiImageOptions::default()
                        .mask(MediaAsset::from_bytes(vec![7, 8, 9], "image/png")),
                ),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        mask_err.reason(),
        AiErrorReason::Unsupported { .. }
    ));
    assert!(
        mask_err
            .message()
            .contains("openrouter image edits take no mask")
    );

    // 5. Vercel AI Gateway free size & Grok providerOptions.xai sizing
    let t_v =
        ScriptedTransport::new(|_, _| json_resp(200, json!({ "data": [{ "b64_json": "AQID" }] })));
    let c_v = Client::builder()
        .transport(Arc::new(t_v.clone()))
        .build()
        .unwrap();
    let vg = vercel_ai_gateway::VercelAiGateway::from_env()
        .api_key("test")
        .base_url("https://gateway.test/v1");
    c_v.image()
        .generate(ImageRequest::new(vg.image("bfl/flux-2-klein-4b"), "A lighthouse").aspect("16:9"))
        .await
        .unwrap();
    for grok_id in ["spacexai/grok-imagine-image", "xai/grok-imagine-image"] {
        c_v.image()
            .generate(
                ImageRequest::new(vg.image(grok_id), "A lighthouse")
                    .aspect("16:9")
                    .resolution("2K"),
            )
            .await
            .unwrap();
    }
    let v_calls = t_v.calls();
    assert_eq!(
        serde_json::from_str::<Value>(&v_calls[0].body).unwrap(),
        json!({ "model": "bfl/flux-2-klein-4b", "prompt": "A lighthouse", "size": "1360x768" })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&v_calls[1].body).unwrap(),
        json!({ "model": "spacexai/grok-imagine-image", "prompt": "A lighthouse", "providerOptions": { "xai": { "aspect_ratio": "16:9", "resolution": "2k" } } })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&v_calls[2].body).unwrap(),
        json!({ "model": "xai/grok-imagine-image", "prompt": "A lighthouse", "providerOptions": { "xai": { "aspect_ratio": "16:9", "resolution": "2k" } } })
    );

    // 6. Conflict native.size + aspect, and stream with n > 1 rejected before sending
    let no_net = ScriptedTransport::new(|_, _| panic!("must not send"));
    let c_no = Client::builder()
        .transport(Arc::new(no_net))
        .build()
        .unwrap();
    let conflict = c_no
        .image()
        .generate(
            ImageRequest::new(model.clone(), "x")
                .aspect("16:9")
                .provider_options(
                    opencode_ai::providers::openai::OpenAiImageOptions::default().size("1024x1024"),
                ),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        conflict.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    let stream_n = c_no
        .image()
        .stream(ImageRequest::new(model, "x").n(NonZeroU32::new(2).unwrap()))
        .await
        .err()
        .unwrap();
    assert!(matches!(
        stream_n.reason(),
        AiErrorReason::Unsupported { operation, .. } if operation == "media.n"
    ));
}

#[tokio::test]
async fn google_images_inputs_options_candidates_thoughts_safety_and_declines() {
    // 1. Ordered input parts + 0.5K -> 512 + full candidate/thought/usage decoding
    let t = ScriptedTransport::new(|_, _| {
        json_resp(
            200,
            json!({
                "candidates": [
                    {
                        "content": {
                            "parts": [
                                { "inlineData": { "mimeType": "image/png", "data": "AQID" }, "thoughtSignature": "signature-1" },
                                { "text": "planning", "thought": true, "thoughtSignature": "text-signature" },
                                { "inlineData": { "mimeType": "image/png", "data": "CgsM" }, "thought": true, "thoughtSignature": "draft-signature" },
                                { "inlineData": { "mimeType": "image/jpeg", "data": "BAUG" } }
                            ]
                        },
                        "finishReason": "STOP",
                        "safetyRatings": [{ "category": "safe" }]
                    },
                    {
                        "index": 7,
                        "content": { "parts": [{ "inlineData": { "mimeType": "image/webp", "data": "BwgJ" } }] }
                    }
                ],
                "usageMetadata": {
                    "promptTokenCount": 5,
                    "candidatesTokenCount": 7,
                    "thoughtsTokenCount": 3,
                    "totalTokenCount": 15,
                    "serviceTier": "STANDARD"
                },
                "modelVersion": "gemini-3.1-flash-image",
                "responseId": "response-1"
            }),
        )
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();
    let model = google::Google::from_env()
        .api_key("test")
        .base_url("https://generativelanguage.test/v1beta/")
        .header("x-default", "yes")
        .image_with(
            "any-model-id",
            ModelDefinition::default().http(
                HttpOptions::default().body(obj(json!({ "labels": { "deployment": "test" } }))),
            ),
        )
        .unwrap();

    let res = client
        .image()
        .generate(
            ImageRequest::new(model, "A robot tending a rooftop garden")
                .image(MediaAsset::from_bytes(vec![1, 2, 3], "image/png"))
                .image(
                    MediaAsset::from_provider_ref(
                        "google",
                        "https://generativelanguage.googleapis.com/v1beta/files/123",
                    )
                    .media_type("image/webp"),
                )
                .aspect("16:9")
                .resolution("0.5K")
                .provider_options(opencode_ai::providers::google::GoogleImageOptions {
                    seed: Some(42),
                    thinking_level: Some("HIGH".into()),
                    include_thoughts: Some(true),
                })
                .http(
                    HttpOptions::default()
                        .body(json!({ "generationConfig": { "futureOption": true } })),
                )
                .http(
                    HttpOptions::default()
                        .header("x-request", "yes")
                        .query_param("trace", "1")
                        .body(obj(json!({
                            "safetySettings": [],
                            "generationConfig": { "futureOption": "http" }
                        }))),
                ),
        )
        .await
        .unwrap();

    assert_eq!(res.images.len(), 3);
    assert_eq!(res.images[0].media_type, "image/png");
    assert_eq!(res.images[1].media_type, "image/jpeg");
    assert_eq!(res.images[2].media_type, "image/webp");
    assert_eq!(
        res.images[0].native.as_ref().unwrap()["google"]["thoughtSignature"],
        "signature-1"
    );
    assert_eq!(
        res.images[1].native.as_ref().unwrap()["google"]["partIndex"],
        3
    );
    assert_eq!(
        res.images[2].native.as_ref().unwrap()["google"]["candidateIndex"],
        7
    );
    let usage = res.usage.as_ref().unwrap();
    assert_eq!(usage.input_tokens, Some(5));
    assert_eq!(usage.output_tokens, Some(10)); // 7 + 3 thoughts
    assert_eq!(usage.reasoning_tokens, Some(3));

    let call = &t.calls()[0];
    assert_eq!(
        call.url,
        "https://generativelanguage.test/v1beta/models/any-model-id:generateContent?trace=1"
    );
    assert_eq!(
        call.headers.get("x-goog-api-key").map(String::as_str),
        Some("test")
    );
    let body: Value = serde_json::from_str(&call.body).unwrap();
    assert_eq!(
        body["generationConfig"]["imageConfig"],
        json!({ "aspectRatio": "16:9", "imageSize": "512" })
    );
    assert_eq!(body["generationConfig"]["futureOption"], "http");
    assert_eq!(
        body["contents"][0]["parts"][1],
        json!({ "inlineData": { "mimeType": "image/png", "data": "AQID" } })
    );
    assert_eq!(
        body["contents"][0]["parts"][2],
        json!({ "fileData": { "mimeType": "image/webp", "fileUri": "https://generativelanguage.googleapis.com/v1beta/files/123" } })
    );

    // 2. Safety stop, blocked prompt, text decline, URL input rejection, n > 1 rejection
    let g_model = google::Google::from_env()
        .api_key("test")
        .base_url("https://google.test/v1beta")
        .image("gemini-3.1-flash-image");
    let t_err = ScriptedTransport::new(|_, nth| match nth {
        1 => json_resp(
            200,
            json!({
                "candidates": [{ "content": { "parts": [{ "text": "blocked" }] }, "finishReason": "IMAGE_SAFETY" }],
                "promptFeedback": { "blockReason": "SAFETY" }
            }),
        ),
        2 => json_resp(
            200,
            json!({ "promptFeedback": { "blockReason": "PROHIBITED_CONTENT" } }),
        ),
        _ => json_resp(
            200,
            json!({
                "candidates": [{
                    "content": { "parts": [{ "text": "Drafting", "thought": true }, { "text": "I can't make that image." }] },
                    "finishReason": "STOP"
                }]
            }),
        ),
    });
    let c_err = Client::builder()
        .transport(Arc::new(t_err))
        .build()
        .unwrap();
    let e1 = c_err
        .image()
        .generate(ImageRequest::new(g_model.clone(), "x"))
        .await
        .unwrap_err();
    assert!(matches!(e1.reason(), AiErrorReason::ContentFilter));
    assert!(e1.message().contains("finish reasons: IMAGE_SAFETY"));
    let e2 = c_err
        .image()
        .generate(ImageRequest::new(g_model.clone(), "x"))
        .await
        .unwrap_err();
    assert!(matches!(e2.reason(), AiErrorReason::ContentFilter));
    assert!(e2.message().contains("PROHIBITED_CONTENT"));
    let e3 = c_err
        .image()
        .generate(ImageRequest::new(g_model.clone(), "x"))
        .await
        .unwrap_err();
    assert!(matches!(e3.reason(), AiErrorReason::InvalidOutput { .. }));
    assert!(e3.message().contains("I can't make that image."));

    let e_url = c_err
        .image()
        .generate(
            ImageRequest::new(g_model.clone(), "edit")
                .image(MediaAsset::from_url("https://example.test/i.png")),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        e_url.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    let e_n = c_err
        .image()
        .generate(ImageRequest::new(g_model, "x").n(NonZeroU32::new(2).unwrap()))
        .await
        .unwrap_err();
    assert!(
        matches!(e_n.reason(), AiErrorReason::Unsupported { operation, .. } if operation == "media.n")
    );
}

// ---------------------------------------------------------------------------
// provider/xai-images.test.ts + image.test.ts xAI cases
// ---------------------------------------------------------------------------

#[tokio::test]
async fn xai_images_edits_moderation_warnings_and_custom_auth() {
    let t = ScriptedTransport::new(|_, nth| match nth {
        1 => json_resp(
            200,
            json!({ "data": [{ "b64_json": "AQID", "mime_type": "image/png" }] }),
        ),
        2 => json_resp(
            200,
            json!({ "data": [{ "b64_json": "AQID", "mime_type": "image/png" }] }),
        ),
        3 => json_resp(
            200,
            json!({ "data": [{ "respect_moderation": false }, { "respect_moderation": false }] }),
        ),
        4 => json_resp(
            200,
            json!({
                "data": [
                    { "url": "https://xai.test/a.png", "mime_type": "image/png" },
                    { "b64_json": "", "respect_moderation": false },
                    { "url": "https://xai.test/c.png", "mime_type": "image/png", "respect_moderation": true },
                    { "respect_moderation": false }
                ]
            }),
        ),
        _ => json_resp(
            200,
            json!({ "data": [{ "b64_json": "AQID", "mime_type": "image/png" }] }),
        ),
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();
    let model = xai::Xai::from_env()
        .api_key("test")
        .base_url("https://api.xai.test/v1")
        .image("future-model");

    // 1. Multiple images -> `images` array
    client
        .image()
        .generate(
            ImageRequest::new(model.clone(), "Combine")
                .image(MediaAsset::from_bytes(vec![1, 2, 3], "image/png"))
                .image(MediaAsset::from_url("https://example.test/source.jpg"))
                .image(MediaAsset::from_provider_ref("xai", "file_123")),
        )
        .await
        .unwrap();
    // 2. Single image -> singular `image` field
    client
        .image()
        .generate(
            ImageRequest::new(model.clone(), "Edit")
                .image(MediaAsset::from_provider_ref("xai", "file_123")),
        )
        .await
        .unwrap();
    // 3. All withheld -> ContentFilter
    let all_mod = client
        .image()
        .generate(ImageRequest::new(model.clone(), "x"))
        .await
        .unwrap_err();
    assert!(matches!(all_mod.reason(), AiErrorReason::ContentFilter));
    // 4. Partially withheld -> remaining images + warning
    let partial = client
        .image()
        .generate(ImageRequest::new(model, "x"))
        .await
        .unwrap();
    assert_eq!(partial.images.len(), 2);
    assert_eq!(
        partial.warnings.as_deref(),
        Some(&["Images 2 and 4 of 4 were withheld by xAI moderation".to_owned()][..])
    );

    let calls = t.calls();
    assert_eq!(
        serde_json::from_str::<Value>(&calls[0].body).unwrap(),
        json!({
            "model": "future-model",
            "prompt": "Combine",
            "images": [
                { "url": "data:image/png;base64,AQID", "type": "image_url" },
                { "url": "https://example.test/source.jpg", "type": "image_url" },
                { "file_id": "file_123" }
            ],
            "response_format": "b64_json"
        })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&calls[1].body).unwrap(),
        json!({
            "model": "future-model",
            "prompt": "Edit",
            "image": { "file_id": "file_123" },
            "response_format": "b64_json"
        })
    );

    // 5. Custom request-level auth hook using hostname
    let custom_model = xai::Xai::from_env()
        .base_url("https://api.xai.test/v1")
        .auth(AuthSource::custom(|req, _| {
            let host = url::Url::parse(&req.url)
                .unwrap()
                .host_str()
                .unwrap()
                .to_owned();
            req.set_header("x-custom-auth", host);
            Ok(())
        }))
        .image("grok-imagine-image");
    client
        .image()
        .generate(ImageRequest::new(custom_model, "x"))
        .await
        .unwrap();
    assert_eq!(
        t.calls()
            .last()
            .unwrap()
            .headers
            .get("x-custom-auth")
            .map(String::as_str),
        Some("api.xai.test")
    );
}

// ---------------------------------------------------------------------------
// provider/alibaba-images.test.ts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn alibaba_images_workspace_regions_errors_and_validation() {
    let t = ScriptedTransport::new(|_, nth| match nth {
        1 => json_resp(
            200,
            json!({
                "output": {
                    "choices": [
                        { "message": { "content": [{ "image": "https://oss.example/first.png", "type": "image" }] } },
                        { "message": { "content": [{ "image": "https://oss.example/second.png", "type": "image" }] } }
                    ]
                },
                "usage": { "image_count": 2, "size": "1024*768" },
                "request_id": "request-1"
            }),
        ),
        2..=4 => json_resp(
            200,
            json!({ "output": { "choices": [{ "message": { "content": [{ "image": "https://oss.example/g.png" }] } }] } }),
        ),
        5 => json_resp(
            400,
            json!({ "code": "InvalidParameter", "message": "Model not exist.", "request_id": "r" }),
        ),
        _ => json_resp(200, json!({ "output": { "choices": [] } })),
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .clock(Arc::new(ManualClock::new()))
        .build()
        .unwrap();

    let ws_model = alibaba::Alibaba::workspace("cn-beijing", "llm-fixture")
        .api_key("test")
        .header("x-default", "yes")
        .image("wan2.7-image-pro");
    let res = client
        .image()
        .generate(
            ImageRequest::new(ws_model, "Put the clock from image 1 into image 2")
                .image(MediaAsset::from_url("https://example.test/clock.png"))
                .image(MediaAsset::from_bytes(vec![1, 2, 3], "image/png"))
                .n(NonZeroU32::new(2).unwrap())
                .provider_options(opencode_ai::providers::alibaba::AlibabaImageOptions {
                    size: Some("1024*768".into()),
                    seed: Some(7),
                    negative_prompt: Some("blurry".into()),
                    watermark: Some(false),
                    thinking_mode: Some(true),
                    ..Default::default()
                })
                .http(HttpOptions::default().body(json!({
                    "parameters": {
                        "watermark": true,
                        "bbox_list": [[], [[1, 2, 3, 4]]]
                    }
                }))),
        )
        .await
        .unwrap();
    assert_eq!(res.images.len(), 2);
    assert_eq!(res.images[0].expires_at, Some(24 * 60 * 60 * 1000));
    assert_eq!(
        t.calls()[0].url,
        "https://llm-fixture.cn-beijing.maas.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation"
    );
    let sent: Value = serde_json::from_str(&t.calls()[0].body).unwrap();
    assert_eq!(sent["parameters"]["watermark"], true);
    assert_eq!(sent["parameters"]["bbox_list"], json!([[], [[1, 2, 3, 4]]]));

    // Regional hosts and explicit base_url
    for model in [
        alibaba::Alibaba::region("ap-southeast-1")
            .unwrap()
            .api_key("test")
            .image("qwen-image-2.0"),
        alibaba::Alibaba::region("us-east-1")
            .unwrap()
            .api_key("test")
            .image("qwen-image-2.0"),
        alibaba::Alibaba::from_base_url("https://token-plan.example/api/v1")
            .api_key("test")
            .image("qwen-image-2.0"),
    ] {
        client
            .image()
            .generate(ImageRequest::new(model, "test"))
            .await
            .unwrap();
    }
    let recorded = t.calls();
    let urls: Vec<&str> = recorded[1..4].iter().map(|c| c.url.as_str()).collect();
    assert_eq!(
        urls,
        vec![
            "https://dashscope-intl.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation",
            "https://dashscope-us.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation",
            "https://token-plan.example/api/v1/services/aigc/multimodal-generation/generation",
        ]
    );

    // 400 error message, empty choices InvalidOutput, provider ref rejected, 4K rejected
    let qwen = alibaba::Alibaba::region("ap-southeast-1")
        .unwrap()
        .api_key("test")
        .image("qwen-image-2.0");
    let err400 = client
        .image()
        .generate(ImageRequest::new(qwen.clone(), "test"))
        .await
        .unwrap_err();
    assert!(matches!(
        err400.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    assert_eq!(err400.message(), "Model not exist.");
    let empty_err = client
        .image()
        .generate(ImageRequest::new(qwen.clone(), "test"))
        .await
        .unwrap_err();
    assert!(matches!(
        empty_err.reason(),
        AiErrorReason::InvalidOutput { .. }
    ));

    let ref_err = client
        .image()
        .generate(
            ImageRequest::new(qwen.clone(), "test")
                .image(MediaAsset::from_provider_ref("alibaba", "file-1")),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        ref_err.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    let big_err = client
        .image()
        .generate(
            ImageRequest::new(qwen, "test")
                .aspect("1:1")
                .resolution("4K"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(big_err.reason(), AiErrorReason::Unsupported { operation, .. } if operation == "media.resolution")
    );
    assert!(big_err.message().contains("2048x2048 (1:1)"));
}

// ---------------------------------------------------------------------------
// provider/cloudflare-workers-ai-images.test.ts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cloudflare_workers_ai_run_url_json_multipart_and_limits() {
    assert_eq!(
        cloudflare_workers_ai::CloudflareWorkersAi::from_config(
            CloudflareWorkersAiConfig::base_url("https://proxy.test/client/v4/accounts/a/ai/v1")
        )
        .image("@cf/leonardo/lucid-origin")
        .unwrap()
        .base_url(),
        Some("https://proxy.test/client/v4/accounts/a/ai/run")
    );
    let bad_gw = cloudflare_workers_ai::CloudflareWorkersAi::from_config(
        CloudflareWorkersAiConfig::base_url(
            "https://gateway.ai.cloudflare.com/v1/a/g/workers-ai/v1",
        ),
    )
    .api_key("test");
    let cfg_err = bad_gw
        .image_with("@cf/black-forest-labs/flux-1-schnell", Default::default())
        .unwrap_err();
    assert!(matches!(
        cfg_err.reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));
    assert!(cfg_err.message().contains("ending in /ai/v1"));

    let t = ScriptedTransport::new(|_, nth| match nth {
        1 => json_resp(
            200,
            json!({ "result": { "image": "iVBORw0KGgo=", "usage": { "neurons": 12 } } }),
        ),
        2 => json_resp(200, json!({ "result": {} })),
        3 => json_resp(200, json!({ "result": { "image": "iVBORw0KGgo=" } })),
        _ => {
            let mut h = BTreeMap::new();
            h.insert("content-type".into(), "application/octet-stream".into());
            resp_with_headers(200, h, vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
        }
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();
    let workers = cloudflare_workers_ai::CloudflareWorkersAi::from_config(
        CloudflareWorkersAiConfig::account("test-account"),
    )
    .api_key("test");

    // 1. JSON Run API + base64 envelope
    let res = client
        .image()
        .generate(
            ImageRequest::new(
                workers.image("@cf/leonardo/lucid-origin").unwrap(),
                "A red apple",
            )
            .provider_options(
                opencode_ai::providers::cloudflare_workers_ai::CloudflareWorkersAiImageOptions {
                    width: Some(512),
                    height: Some(256),
                    seed: Some(7),
                    steps: Some(4),
                    guidance: Some(3.0),
                    ..Default::default()
                },
            )
            .http(HttpOptions::default().body(json!({ "guidance": 5 }))),
        )
        .await
        .unwrap();
    assert_eq!(res.images[0].media_type, "image/png");
    assert_eq!(
        res.native.as_ref().unwrap()["cloudflare-workers-ai"]["usage"]["neurons"],
        12
    );
    assert_eq!(
        t.calls()[0].url,
        "https://api.cloudflare.com/client/v4/accounts/test-account/ai/run/@cf/leonardo/lucid-origin"
    );

    // 2. Envelope without image -> InvalidOutput
    let missing = client
        .image()
        .generate(ImageRequest::new(
            workers
                .image("@cf/black-forest-labs/flux-1-schnell")
                .unwrap(),
            "test",
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        missing.reason(),
        AiErrorReason::InvalidOutput { .. }
    ));

    // 3. FLUX.2 numbered multipart files
    client
        .image()
        .generate(
            ImageRequest::new(
                workers
                    .image("@cf/black-forest-labs/flux-2-klein-4b")
                    .unwrap(),
                "Put cat",
            )
            .image(MediaAsset::from_bytes(vec![1, 2], "image/png"))
            .image(MediaAsset::from_base64("AwQ=", "image/jpeg")),
        )
        .await
        .unwrap();
    assert!(t.calls()[2].body.contains("name=\"input_image_0\""));
    assert!(t.calls()[2].body.contains("name=\"input_image_1\""));
    assert!(t.calls()[2].body.contains("name=\"prompt\"\r\n\r\nPut cat"));

    // 4. JSON model single input image as image_b64 + raw binary response
    let raw = client
        .image()
        .generate(
            ImageRequest::new(
                workers.image("@cf/lykon/dreamshaper-8-lcm").unwrap(),
                "Make it green",
            )
            .image(MediaAsset::from_bytes(vec![1, 2, 3], "image/png")),
        )
        .await
        .unwrap();
    assert_eq!(raw.images[0].media_type, "image/png");
    assert_eq!(
        serde_json::from_str::<Value>(&t.calls()[3].body).unwrap(),
        json!({ "prompt": "Make it green", "image_b64": "AQID" })
    );

    // 5. Unsupported n > 1 and > 1 image on JSON model
    let e_n = client
        .image()
        .generate(
            ImageRequest::new(
                workers.image("@cf/black-forest-labs/flux-2-dev").unwrap(),
                "t",
            )
            .n(NonZeroU32::new(2).unwrap()),
        )
        .await
        .unwrap_err();
    let e_imgs = client
        .image()
        .generate(
            ImageRequest::new(workers.image("@cf/lykon/dreamshaper-8-lcm").unwrap(), "t")
                .image(MediaAsset::from_bytes(vec![1], "image/png"))
                .image(MediaAsset::from_bytes(vec![2], "image/png")),
        )
        .await
        .unwrap_err();
    assert!(matches!(e_n.reason(), AiErrorReason::Unsupported { .. }));
    assert!(matches!(e_imgs.reason(), AiErrorReason::Unsupported { .. }));
}

// ---------------------------------------------------------------------------
// provider/deepinfra-images.test.ts + azure + digitalocean + google_vertex + meta
// ---------------------------------------------------------------------------

#[tokio::test]
async fn deepinfra_azure_digitalocean_vertex_and_meta_image_wiring() {
    let t = ScriptedTransport::new(|req, _| {
        if req.url.contains("/images/generations") {
            json_resp(
                200,
                json!({ "created": 1, "data": [{ "b64_json": "AQID" }] }),
            )
        } else if req.url.ends_with("/images/edits") {
            json_resp(
                200,
                json!({ "created": 1, "data": [{ "b64_json": "BAUG" }] }),
            )
        } else {
            json_resp(
                200,
                json!({ "candidates": [{ "content": { "parts": [{ "inlineData": { "mimeType": "image/png", "data": "AQID" } }] } }] }),
            )
        }
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();

    // DeepInfra uses singular `image` upload field and rejects >1 image
    let di = deepinfra::DeepInfra::from_env()
        .api_key("test")
        .image("PrunaAI/p-image-Edit");
    let generated = client
        .image()
        .generate(ImageRequest::new(di.clone(), "Astronaut").aspect("1:1"))
        .await
        .unwrap();
    assert_eq!(
        client.media().bytes(&generated.images[0]).await.unwrap(),
        Bytes::from_static(&[1, 2, 3])
    );
    let edited = client
        .image()
        .generate(
            ImageRequest::new(di.clone(), "Add a hat")
                .image(MediaAsset::from_bytes(vec![1, 2, 3], "image/png")),
        )
        .await
        .unwrap();
    assert_eq!(
        client.media().bytes(&edited.images[0]).await.unwrap(),
        Bytes::from_static(&[4, 5, 6])
    );
    assert!(
        t.calls()[1]
            .body
            .contains("name=\"image\"; filename=\"image-0\"")
    );
    assert!(!t.calls()[1].body.contains("name=\"image[]\""));
    let multi_err = client
        .image()
        .generate(
            ImageRequest::new(di, "Add a hat")
                .image(MediaAsset::from_bytes(vec![1], "image/png"))
                .image(MediaAsset::from_bytes(vec![2], "image/png")),
        )
        .await
        .unwrap_err();
    assert!(multi_err.message().contains("take one input image"));

    // Azure resource + api-key header + api-version=v1
    let az = azure::Azure::resource("my-res")
        .build()
        .unwrap()
        .api_key("az-key")
        .image("gpt-image-1");
    client
        .image()
        .generate(ImageRequest::new(az, "x"))
        .await
        .unwrap();
    let az_call = t.calls().last().unwrap().clone();
    assert_eq!(
        az_call.url,
        "https://my-res.openai.azure.com/openai/v1/images/generations?api-version=v1"
    );
    assert_eq!(
        az_call.headers.get("api-key").map(String::as_str),
        Some("az-key")
    );

    // DigitalOcean
    let do_m = digitalocean::DigitalOcean::from_env()
        .api_key("do-key")
        .image("img-1");
    client
        .image()
        .generate(ImageRequest::new(do_m, "x"))
        .await
        .unwrap();
    assert_eq!(
        t.calls().last().unwrap().url,
        "https://inference.do-ai.run/v1/images/generations"
    );

    // Google Vertex Express Mode
    let gv = google_vertex::GoogleVertex::builder()
        .api_key("gv-key")
        .build()
        .image("gemini-3.1-flash-image")
        .unwrap();
    client
        .image()
        .generate(ImageRequest::new(gv, "x"))
        .await
        .unwrap();
    let gv_call = t.calls().last().unwrap().clone();
    assert_eq!(
        gv_call.url,
        "https://aiplatform.googleapis.com/v1/publishers/google/models/gemini-3.1-flash-image:generateContent"
    );
    assert_eq!(
        gv_call.headers.get("x-goog-api-key").map(String::as_str),
        Some("gv-key")
    );

    // Meta conflict native.size + aspect rejected before sending
    let meta_m = meta::Meta::from_env()
        .api_key("m-key")
        .image("muse-image-1.0");
    let meta_err = client
        .image()
        .generate(
            ImageRequest::new(meta_m, "x")
                .aspect("16:9")
                .provider_options(opencode_ai::providers::meta::MetaImageOptions {
                    size: Some("512x512".into()),
                    ..Default::default()
                }),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        meta_err.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
}

// ---------------------------------------------------------------------------
// provider/minimax-images.test.ts + provider/zai-images.test.ts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn minimax_images_presets_limits_and_status_code_mapping() {
    let t = ScriptedTransport::new(|_, _| {
        json_resp(
            200,
            json!({
                "id": "trace-1",
                "data": { "image_base64": ["AQID"], "image_urls": ["https://cdn.minimax.test/b.jpeg"] },
                "metadata": { "success_count": 2, "failed_count": 0 },
                "base_resp": { "status_code": 0, "status_msg": "success" }
            }),
        )
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .clock(Arc::new(ManualClock::new()))
        .build()
        .unwrap();
    let model = minimax::MiniMax::from_env()
        .api_key("test")
        .image("image-01");

    // 1. Full request + 24h expiry on URL
    let res = client
        .image()
        .generate(
            ImageRequest::new(model.clone(), "A girl")
                .n(NonZeroU32::new(2).unwrap())
                .aspect("16:9")
                .image(MediaAsset::from_url("https://example.test/face.jpg"))
                .provider_options(opencode_ai::providers::minimax::MiniMaxImageOptions {
                    response_format: Some("base64".into()),
                    prompt_optimizer: Some(true),
                    seed: Some(7),
                    ..Default::default()
                }),
        )
        .await
        .unwrap();
    assert_eq!(res.images.len(), 2);
    assert_eq!(res.images[1].expires_at, Some(24 * 60 * 60 * 1000));
    let body: Value = serde_json::from_str(&t.calls()[0].body).unwrap();
    assert_eq!(body["aspect_ratio"], "16:9");
    assert_eq!(body["response_format"], "base64");
    assert_eq!(body["prompt_optimizer"], true);
    assert_eq!(
        body["subject_reference"],
        json!([{ "type": "character", "image_file": "https://example.test/face.jpg" }])
    );

    // 2. Presets vs width/height on image-01, and unsupported shapes on image-01-live
    client
        .image()
        .generate(
            ImageRequest::new(model.clone(), "x")
                .aspect("16:9")
                .resolution("2K"),
        )
        .await
        .unwrap();
    let b2: Value = serde_json::from_str(&t.calls()[1].body).unwrap();
    assert_eq!((&b2["width"], &b2["height"]), (&json!(2048), &json!(1152)));

    let live = minimax::MiniMax::from_env()
        .api_key("test")
        .image("image-01-live");
    let live_err = client
        .image()
        .generate(ImageRequest::new(live.clone(), "x").aspect("5:4"))
        .await
        .unwrap_err();
    assert!(matches!(
        live_err.reason(),
        AiErrorReason::Unsupported { .. }
    ));
    assert!(live_err.message().contains("1152x864 (4:3)"));

    let live_21 = client
        .image()
        .generate(ImageRequest::new(live, "x").aspect("21:9"))
        .await
        .unwrap_err();
    assert!(live_21.message().contains("1280x720 (16:9)"));

    // 3. MiniMax HTTP 200 status_code mapping
    let codes = [
        (1002, "RateLimit"),
        (1004, "Authentication"),
        (1008, "QuotaExceeded"),
        (1026, "ContentFilter"),
        (2013, "InvalidRequest"),
        (9999, "Provider"),
    ];
    for (code, expected) in codes {
        let t_code = ScriptedTransport::new(move |_, _| {
            json_resp(
                200,
                json!({ "data": null, "base_resp": { "status_code": code, "status_msg": "msg" } }),
            )
        });
        let c_code = Client::builder()
            .transport(Arc::new(t_code))
            .build()
            .unwrap();
        let err = c_code
            .image()
            .generate(ImageRequest::new(model.clone(), "x"))
            .await
            .unwrap_err();
        let actual = match err.reason() {
            AiErrorReason::RateLimit { .. } => "RateLimit",
            AiErrorReason::Authentication => "Authentication",
            AiErrorReason::QuotaExceeded { .. } => "QuotaExceeded",
            AiErrorReason::ContentFilter => "ContentFilter",
            AiErrorReason::InvalidRequest { .. } => "InvalidRequest",
            AiErrorReason::Provider { .. } => "Provider",
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(actual, expected, "status_code={code}");
    }

    // Blocked metadata -> ContentFilter; empty data -> InvalidOutput
    let t_blk = ScriptedTransport::new(|_, nth| {
        if nth == 1 {
            json_resp(
                200,
                json!({ "data": { "image_urls": [] }, "metadata": { "success_count": "0", "failed_count": "1" }, "base_resp": { "status_code": 0 } }),
            )
        } else {
            json_resp(
                200,
                json!({ "data": {}, "base_resp": { "status_code": 0 } }),
            )
        }
    });
    let c_blk = Client::builder()
        .transport(Arc::new(t_blk))
        .build()
        .unwrap();
    assert!(matches!(
        c_blk
            .image()
            .generate(ImageRequest::new(model.clone(), "x"))
            .await
            .unwrap_err()
            .reason(),
        AiErrorReason::ContentFilter
    ));
    assert!(matches!(
        c_blk
            .image()
            .generate(ImageRequest::new(model, "x"))
            .await
            .unwrap_err()
            .reason(),
        AiErrorReason::InvalidOutput { .. }
    ));
}

#[tokio::test]
async fn zai_images_precedence_expiry_and_invalid_structures() {
    let t = ScriptedTransport::new(|_, nth| match nth {
        1 => json_resp(
            200,
            json!({
                "created": 1_760_335_349,
                "id": "generation-1",
                "request_id": "request-1",
                "data": [{ "url": "https://cdn.z.ai/generated.png" }],
                "content_filter": [{ "role": "future-role", "level": 4.5 }]
            }),
        ),
        2 => json_resp(200, json!({ "data": [] })),
        3 => json_resp(200, json!({ "data": [{ "b64_json": "image" }] })),
        _ => json_resp(
            200,
            json!({ "data": [{ "url": "https://x" }], "content_filter": [{ "role": 1 }] }),
        ),
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .clock(Arc::new(ManualClock::new()))
        .build()
        .unwrap();

    let model = zai::Zai::from_env()
        .api_key("test")
        .base_url("https://api.z.ai.test/api/paas/v4")
        .header("x-default", "yes")
        .image_with(
            "glm-image",
            ModelDefinition::default().http(
                HttpOptions::default()
                    .body(obj(json!({ "configured": true, "quality": "configured" }))),
            ),
        )
        .unwrap();

    let res = client
        .image()
        .generate(
            ImageRequest::new(model.clone(), "A red circle")
                .provider_options(opencode_ai::providers::zai::ZaiImageOptions {
                    quality: Some("hd".into()),
                    user_id: Some("raw-user".into()),
                    ..Default::default()
                })
                .http(
                    HttpOptions::default()
                        .header("x-request", "yes")
                        .query_param("trace", "request")
                        .body(json!({
                            "quality": "final",
                            "user_id": "final-user",
                            "future_option": true
                        })),
                ),
        )
        .await
        .unwrap();
    assert_eq!(res.images[0].media_type, "application/octet-stream");
    assert_eq!(res.images[0].expires_at, Some(30 * 24 * 60 * 60 * 1000));
    assert_eq!(
        res.native.as_ref().unwrap()["zai"]["requestID"],
        "request-1"
    );
    let call = &t.calls()[0];
    assert_eq!(
        call.url,
        "https://api.z.ai.test/api/paas/v4/images/generations?trace=request"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&call.body).unwrap(),
        json!({
            "model": "glm-image",
            "prompt": "A red circle",
            "quality": "final",
            "user_id": "final-user",
            "future_option": true,
            "configured": true
        })
    );

    // Invalid response structures -> InvalidOutput
    for _ in 0..3 {
        let err = client
            .image()
            .generate(ImageRequest::new(model.clone(), "x"))
            .await
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    }

    // Unsupported images and n != 1 rejected before sending
    let e_img = client
        .image()
        .generate(
            ImageRequest::new(model.clone(), "edit")
                .image(MediaAsset::from_bytes(vec![1], "image/png")),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e_img.reason(), AiErrorReason::Unsupported { operation, .. } if operation == "media.images")
    );
    let e_n = client
        .image()
        .generate(ImageRequest::new(model, "x").n(NonZeroU32::new(2).unwrap()))
        .await
        .unwrap_err();
    assert!(
        matches!(e_n.reason(), AiErrorReason::Unsupported { operation, .. } if operation == "media.n")
    );
}

#[tokio::test]
async fn image_n_rejects_zero_as_invalid_request_before_sending() {
    let model = openai::OpenAi::from_env()
        .api_key("test")
        .image("gpt-image-2");
    let err = ImageRequest::new(model, "A lighthouse")
        .try_n(0)
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert!(err.message().contains("positive integer"));
}
