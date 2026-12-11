//! Unit tests mirroring `packages/ai/test/google-interactions-images.test.ts` (PR #69944).

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use opencode_ai::providers::{google, google_vertex};
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiErrorReason, Client, HttpOptions, ImageEvent, ImageRequest, MediaAsset, MediaSource,
    ModelDefinition, PollConfig, Provider,
};
use opencode_ai_replay::ManualClock;
use serde_json::{Value, json};

#[derive(Debug, Clone)]
struct RecordedCall {
    method: String,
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
            let body = request
                .body
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            calls.push(RecordedCall {
                method: request.method.clone(),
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

fn json_resp(status: u16, value: Value) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    let bytes = Bytes::from(serde_json::to_vec(&value).unwrap());
    HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::once(async move { Ok(bytes) })),
    }
}

fn bytes_resp(status: u16, content_type: &str, data: &[u8]) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), content_type.into());
    let bytes = Bytes::copy_from_slice(data);
    HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::once(async move { Ok(bytes) })),
    }
}

const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

#[tokio::test]
async fn google_interactions_images_start_masks_annotations_and_upscale() {
    let model = google::Google::from_env()
        .api_key("test")
        .base_url("https://google.test/v1beta")
        .image_with(
            "paper-volcano-eap",
            ModelDefinition::api("google-interactions-images"),
        )
        .unwrap();
    let started = json!({ "id": "v1_img_1", "status": "in_progress", "object": "interaction", "model": "paper-volcano-eap" });

    let st_clone = started.clone();
    let t = ScriptedTransport::new(move |_, nth| match nth {
        7 => json_resp(200, json!({ "id": "v1_img_1", "status": "provisioning" })),
        _ => json_resp(200, st_clone.clone()),
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();

    client
        .image()
        .start(
            ImageRequest::new(model.clone(), "A transparent studio sticker of a red panda")
                .aspect("4:5")
                .resolution("2k")
                .provider_options(opencode_ai::providers::google::GoogleInteractionsImageOptions {
                    previous_interaction_id: Some("v1_prev".into()),
                    store: Some(true),
                    response_format: Some(json!({ "mime_type": "image/png", "background": "transparent", "delivery": "inline" })),
                    generation_config: Some(json!({ "thinking_level": "high", "seed": 7 })),
                    service_tier: Some("flex".into()),
                    tools: Some(vec![json!({ "type": "google_search" })]),
                    ..Default::default()
                })
                .http(
                    HttpOptions::default()
                        .header("x-request", "yes")
                        .query_param("trace", "1")
                        .body(json!({ "future_top_level": { "enabled": true } })),
                ),
        )
        .await
        .unwrap();

    // 0.5K -> 512
    client
        .image()
        .start(ImageRequest::new(model.clone(), "A dot").resolution("0.5K"))
        .await
        .unwrap();

    // Array response_format preserves explicit entry values
    client
        .image()
        .start(
            ImageRequest::new(model.clone(), "An illustrated story")
                .aspect("16:9")
                .resolution("2K")
                .provider_options(opencode_ai::providers::google::GoogleInteractionsImageOptions {
                    response_format: Some(json!([{ "type": "text" }, { "type": "image", "mime_type": "image/jpeg", "image_size": "4K" }])),
                    ..Default::default()
                }),
        )
        .await
        .unwrap();

    // Mask tags images[0] as base_image and appends mask
    let img = MediaAsset::from_data_url(&format!("data:image/png;base64,{PNG_B64}")).unwrap();
    let style = MediaAsset::provider_ref(
        "google",
        "https://generativelanguage.googleapis.com/v1beta/files/style",
        "image/jpeg",
    );
    client
        .image()
        .start(
            ImageRequest::new(model.clone(), "Replace mug")
                .image(img.clone())
                .image(style)
                .provider_options(
                    opencode_ai::providers::google::GoogleInteractionsImageOptions {
                        mask: Some(img.clone()),
                        ..Default::default()
                    },
                ),
        )
        .await
        .unwrap();

    // Explicit imageAnnotations avoids duplicating base_image
    client
        .image()
        .start(
            ImageRequest::new(model.clone(), "Edit second")
                .image(img.clone())
                .image(img.clone())
                .provider_options(
                    opencode_ai::providers::google::GoogleInteractionsImageOptions {
                        mask: Some(img.clone()),
                        image_annotations: Some(vec![
                            None,
                            Some(vec![
                                opencode_ai::providers::google::GoogleInteractionsImageAnnotation {
                                    annotation_type: "image_metadata".into(),
                                    reference_type: Some("base_image".into()),
                                },
                            ]),
                        ]),
                        ..Default::default()
                    },
                ),
        )
        .await
        .unwrap();

    // Empty prompt for chained upscale omits input
    client
        .image()
        .start(ImageRequest::new(model.clone(), "").provider_options(
            opencode_ai::providers::google::GoogleInteractionsImageOptions {
                previous_interaction_id: Some("v1_turn1".into()),
                generation_config: Some(json!({ "image_config": { "task": "upscale" } })),
                ..Default::default()
            },
        ))
        .await
        .unwrap();

    // Unknown start status "provisioning" keeps the job
    let job_prov = client
        .image()
        .start(ImageRequest::new(model.clone(), "x"))
        .await
        .unwrap();
    assert_eq!(job_prov.id, "v1_img_1");

    let calls = t.calls();
    assert_eq!(
        calls[0].url,
        "https://google.test/v1beta/interactions?trace=1"
    );
    assert_eq!(
        calls[0].headers.get("x-goog-api-key").map(String::as_str),
        Some("test")
    );
    let b0: Value = serde_json::from_str(&calls[0].body).unwrap();
    assert_eq!(b0["future_top_level"], json!({ "enabled": true }));
    assert!(b0.get("generationConfig").is_none());
    assert_eq!(
        b0["response_format"],
        json!({
            "type": "image",
            "aspect_ratio": "4:5",
            "image_size": "2K",
            "mime_type": "image/png",
            "background": "transparent",
            "delivery": "inline"
        })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&calls[1].body).unwrap()["response_format"],
        json!({ "type": "image", "image_size": "512" })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&calls[2].body).unwrap()["response_format"],
        json!([{ "type": "text" }, { "type": "image", "aspect_ratio": "16:9", "image_size": "4K", "mime_type": "image/jpeg" }])
    );
    let b3: Value = serde_json::from_str(&calls[3].body).unwrap();
    assert!(b3.get("mask").is_none());
    assert_eq!(
        b3["input"][0]["annotations"],
        json!([{ "type": "image_metadata", "reference_type": "base_image" }])
    );
    assert_eq!(
        b3["input"][2]["annotations"],
        json!([{ "type": "image_metadata", "reference_type": "mask" }])
    );
    let b4: Value = serde_json::from_str(&calls[4].body).unwrap();
    assert!(b4["input"][0].get("annotations").is_none());
    assert_eq!(
        b4["input"][1]["annotations"],
        json!([{ "type": "image_metadata", "reference_type": "base_image" }])
    );
    let b5: Value = serde_json::from_str(&calls[5].body).unwrap();
    assert!(b5.get("input").is_none());
    assert_eq!(b5["previous_interaction_id"], "v1_turn1");

    // n > 1 and orphan mask rejected before sending
    let e_n = client
        .image()
        .start(ImageRequest::new(model.clone(), "x").n(NonZeroU32::new(2).unwrap()))
        .await
        .unwrap_err();
    assert!(matches!(
        e_n.reason(),
        AiErrorReason::Unsupported { operation, .. } if operation == "media.n"
    ));
    let e_mask = client
        .image()
        .start(ImageRequest::new(model, "x").provider_options(
            opencode_ai::providers::google::GoogleInteractionsImageOptions {
                mask: Some(img),
                ..Default::default()
            },
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        e_mask.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
}

#[tokio::test]
async fn google_interactions_images_polling_multi_output_files_cancel_errors_vertex_and_catalog() {
    let model = google::Google::from_env()
        .api_key("test")
        .base_url("https://google.test/v1beta")
        .image_with(
            "paper-volcano-eap",
            ModelDefinition::api("google-interactions-images"),
        )
        .unwrap();
    let started = json!({ "id": "v1_img_1", "status": "in_progress", "object": "interaction", "model": "paper-volcano-eap" });
    let completed = json!({
        "id": "v1_img_1",
        "status": "completed",
        "model": "paper-volcano-eap",
        "usage": {
            "total_input_tokens": 14,
            "total_cached_tokens": 2,
            "total_output_tokens": 1120,
            "total_thought_tokens": 154,
            "total_tokens": 1288,
            "input_tokens_by_modality": [{ "modality": "text", "tokens": 14 }],
            "output_tokens_by_modality": [{ "modality": "image", "tokens": 1120 }]
        },
        "steps": [
            { "type": "user_input", "content": [{ "type": "text", "text": "A red circle" }] },
            { "type": "thought", "content": [{ "type": "image", "mime_type": "image/png", "data": PNG_B64 }] },
            {
                "type": "model_output",
                "content": [
                    { "type": "text", "text": "Here are the two layers." },
                    { "type": "image", "mime_type": "image/png", "data": PNG_B64 },
                    { "type": "image", "mime_type": "image/png", "data": PNG_B64 }
                ]
            }
        ]
    });

    let clock = ManualClock::new();
    let st_p = started.clone();
    let comp_p = completed.clone();
    let file_uri = "https://google.test/v1beta/files/img-out:download?alt=media";
    let t_poll = ScriptedTransport::new(move |req, nth| {
        if req.url == file_uri {
            bytes_resp(200, "image/png", &[1, 2, 3])
        } else if req.method == "POST" && req.url.ends_with("/cancel") {
            json_resp(200, json!({ "id": "v1_img_1", "status": "cancelled" }))
        } else if req.method == "POST" || nth == 2 {
            json_resp(200, st_p.clone())
        } else if nth <= 4 {
            json_resp(200, comp_p.clone())
        } else if nth == 5 {
            json_resp(
                200,
                json!({
                    "id": "v1_img_1",
                    "status": "completed",
                    "steps": [{
                        "type": "model_output",
                        "content": [
                            { "type": "image", "mime_type": "image/png", "uri": file_uri },
                            { "type": "image", "mime_type": "image/png", "uri": "gs://bucket/layer1.png" }
                        ]
                    }]
                }),
            )
        } else {
            json_resp(
                200,
                json!({
                    "id": "v1_img_1",
                    "status": "failed",
                    "errors": [{ "code": "type.googleapis.com/INVALID_ARGUMENT", "message": "transparent requires image/png." }]
                }),
            )
        }
    });
    let c_poll = Client::builder()
        .transport(Arc::new(t_poll.clone()))
        .clock(Arc::new(clock.clone()))
        .build()
        .unwrap();

    let mut stream = c_poll
        .image()
        .stream(ImageRequest::new(model.clone(), "Layers"))
        .poll(PollConfig::new().interval(Duration::from_secs(5)))
        .await
        .unwrap();
    let h = tokio::spawn(async move {
        let mut evs = Vec::new();
        while let Some(item) = stream.next().await {
            evs.push(item.unwrap());
        }
        evs
    });
    let evs = clock.drive(h, Duration::from_secs(5), 4).await.unwrap();
    let ev_types: Vec<&str> = evs.iter().map(ImageEvent::event_type).collect();
    assert_eq!(
        ev_types,
        vec!["generation-progress", "image", "image", "finish"]
    );

    let ImageEvent::Finish(finish) = evs.last().unwrap() else {
        panic!("expected finish");
    };
    let usage = finish.usage.as_ref().unwrap();
    assert_eq!(usage.input_tokens, Some(14));
    assert_eq!(usage.non_cached_input_tokens, Some(12));
    assert_eq!(usage.cache_read_input_tokens, Some(2));
    assert_eq!(usage.output_tokens, Some(1274));
    assert_eq!(usage.reasoning_tokens, Some(154));
    assert_eq!(
        usage
            .image
            .as_ref()
            .unwrap()
            .output
            .as_ref()
            .unwrap()
            .tokens,
        Some(1120)
    );
    assert_eq!(
        finish.native.as_ref().unwrap()["google"]["text"],
        "Here are the two layers."
    );

    // Files API download with auth + gs:// kept as ref
    let uri_res = c_poll.image().result(&model, "v1_img_1").await.unwrap();
    assert_eq!(uri_res.images.len(), 2);
    assert_eq!(
        c_poll.bytes(&uri_res.images[0]).await.unwrap(),
        Bytes::from_static(&[1, 2, 3])
    );
    assert_eq!(
        uri_res.images[1].source,
        MediaSource::Ref {
            provider: "google".into(),
            id: "gs://bucket/layer1.png".into()
        }
    );

    // Cancel & terminal error
    c_poll.image().cancel(&model, "v1_img_1").await.unwrap();
    assert_eq!(
        t_poll.calls()[6].url,
        "https://google.test/v1beta/interactions/v1_img_1/cancel"
    );
    assert_eq!(t_poll.calls()[6].method, "POST");
    let inv_err = c_poll.image().result(&model, "v1_img_1").await.unwrap_err();
    assert!(matches!(
        inv_err.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    assert_eq!(
        inv_err.message(),
        "Google Interactions Images generation failed (INVALID_ARGUMENT): transparent requires image/png."
    );

    // Vertex project + Express Mode URLs & vertex metadata key
    let gv_proj = google_vertex::GoogleVertex::builder()
        .project("vertex-project")
        .location("global")
        .access_token("vertex-token")
        .build()
        .image_with(
            "gemini-nano-banana-3",
            ModelDefinition::api("google-interactions-images"),
        )
        .unwrap();
    assert_eq!(
        gv_proj.base_url(),
        Some("https://aiplatform.googleapis.com/v1beta1/projects/vertex-project/locations/global")
    );
    assert_eq!(gv_proj.metadata_key(), "vertex");
    let comp_v = completed.clone();
    let t_v = ScriptedTransport::new(move |_, _| json_resp(200, comp_v.clone()));
    let c_v = Client::builder().transport(Arc::new(t_v)).build().unwrap();
    let v_res = c_v.image().result(&gv_proj, "v1_img_1").await.unwrap();
    assert!(v_res.native.as_ref().unwrap().contains_key("vertex"));
    assert!(
        v_res
            .usage
            .as_ref()
            .unwrap()
            .native
            .as_ref()
            .unwrap()
            .contains_key("vertex")
    );

    let gv_express = google_vertex::GoogleVertex::builder()
        .api_key("vertex-key")
        .build()
        .image_with(
            "gemini-nano-banana-3",
            ModelDefinition::api("google-interactions-images"),
        )
        .unwrap();
    assert_eq!(
        gv_express.base_url(),
        Some("https://aiplatform.googleapis.com/v1beta1/locations/global")
    );
    let gv_eu = google_vertex::GoogleVertex::builder()
        .project("vertex-project")
        .location("eu")
        .access_token("vertex-token")
        .build()
        .image_with(
            "gemini-nano-banana-3",
            ModelDefinition::api("google-interactions-images"),
        )
        .unwrap();
    assert_eq!(
        gv_eu.base_url(),
        Some(
            "https://aiplatform.eu.rep.googleapis.com/v1beta1/projects/vertex-project/locations/eu"
        )
    );

    // Primary Google provider serves both google-images (default) and google-interactions-images
    let google_provider = google::Google::from_env();
    assert_eq!(
        google_provider.image("gemini-3.1-flash-image").api().name(),
        "google-images"
    );
    assert_eq!(
        google_provider
            .image_with(
                "paper-volcano-eap",
                ModelDefinition::api("google-interactions-images")
            )
            .unwrap()
            .api()
            .name(),
        "google-interactions-images"
    );
    let catalog_provider = Provider::builder("custom")
        .base_url("https://custom.test/v1")
        .api(opencode_ai::apis::chat_completions())
        .api(opencode_ai::apis::responses())
        .catalog_model("responses", "special-model", ModelDefinition::default())
        .build()
        .unwrap();
    assert_eq!(
        catalog_provider
            .try_model("special-model")
            .unwrap()
            .api()
            .name(),
        "responses"
    );
    assert_eq!(
        catalog_provider
            .try_model("default-model")
            .unwrap()
            .api()
            .name(),
        "chat-completions"
    );
}
