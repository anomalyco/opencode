//! Exhaustive video protocol & provider unit tests porting:
//! - `packages/ai/test/video.test.ts`
//! - `packages/ai/test/google-interactions-video.test.ts`
//! - `packages/ai/test/minimax-video.test.ts`
//! - `packages/ai/test/openrouter-video.test.ts`
//! - `packages/ai/test/meta-video.test.ts`
//! - `packages/ai/test/seedance-video.test.ts`

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use opencode_ai::providers::{byteplus, google, meta, minimax, openrouter, volcengine, xai};
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiErrorReason, Client, HttpOptions, JobIncompleteState, MediaAsset, MediaSource, PollConfig,
    UsageCostSource, VideoEvent, VideoRequest, middleware_fn,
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
    json_resp_headers(status, value, BTreeMap::new())
}

fn json_resp_headers(
    status: u16,
    value: Value,
    mut headers: BTreeMap<String, String>,
) -> HttpResponse {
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

// ===========================================================================
// 1. video.test.ts (xAI start/status/result/cancel/generate/stream/retries/chunks)
// ===========================================================================

#[tokio::test]
async fn xai_video_start_modes_validation_and_no_submit_retry() {
    let model = xai::Xai::from_env()
        .api_key("test")
        .base_url("https://xai.test/v1")
        .video("grok-imagine-video-1.5");

    // 1. Full request body mapping
    let t = ScriptedTransport::new(|_, _| json_resp(200, json!({ "request_id": "req_1" })));
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();
    let job = client
        .video()
        .start(
            VideoRequest::new(model.clone(), "Make the water crash down")
                .start(MediaAsset::from_data_url("data:image/png;base64,AQID").unwrap())
                .end(MediaAsset::from_url("https://example.test/last.png"))
                .reference(MediaAsset::from_provider_ref("xai", "file_1"))
                .reference(
                    MediaAsset::from_url("https://example.test/voice.mp3").media_type("audio/mpeg"),
                )
                .duration(std::time::Duration::from_secs(10))
                .aspect("16:9")
                .resolution("720p")
                .sound(false)
                .http(
                    HttpOptions::default()
                        .header("x-request", "yes")
                        .query_param("trace", "1")
                        .body(json!({ "future_option": true })),
                ),
        )
        .await
        .unwrap();
    assert_eq!(job.id, "req_1");
    let c0 = &t.calls()[0];
    assert_eq!(c0.url, "https://xai.test/v1/videos/generations?trace=1");
    assert_eq!(
        c0.headers.get("authorization").map(String::as_str),
        Some("Bearer test")
    );
    assert_eq!(c0.headers.get("x-request").map(String::as_str), Some("yes"));
    assert_eq!(
        serde_json::from_str::<Value>(&c0.body).unwrap(),
        json!({
            "model": "grok-imagine-video-1.5",
            "prompt": "Make the water crash down",
            "image": { "url": "data:image/png;base64,AQID" },
            "last_frame": { "url": "https://example.test/last.png" },
            "reference_images": [{ "file_id": "file_1" }],
            "reference_audios": [{ "url": "https://example.test/voice.mp3" }],
            "duration": 10,
            "aspect_ratio": "16:9",
            "resolution": "720p",
            "generate_audio": false,
            "future_option": true
        })
    );

    // 2. aspect=auto omitted with start frame, kept without start frame
    client
        .video()
        .start(
            VideoRequest::new(model.clone(), "x")
                .start(MediaAsset::from_url("https://example.test/first.png"))
                .aspect("auto"),
        )
        .await
        .unwrap();
    client
        .video()
        .start(VideoRequest::new(model.clone(), "x").aspect("auto"))
        .await
        .unwrap();
    let calls = t.calls();
    assert!(
        serde_json::from_str::<Value>(&calls[1].body)
            .unwrap()
            .get("aspect_ratio")
            .is_none()
    );
    assert_eq!(
        serde_json::from_str::<Value>(&calls[2].body).unwrap()["aspect_ratio"],
        "auto"
    );

    // 3. XaiVideoOptions mode edit & extend endpoints (stripping mode from body)
    let vid = json!({ "url": "https://example.test/in.mp4" });
    client
        .video()
        .start(
            VideoRequest::new(model.clone(), "brighter").provider_options(
                opencode_ai::providers::xai::XaiVideoOptions {
                    mode: Some("edit".into()),
                    video: Some(vid.clone()),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();
    client
        .video()
        .start(
            VideoRequest::new(model.clone(), "keep going").provider_options(
                opencode_ai::providers::xai::XaiVideoOptions {
                    mode: Some("extend".into()),
                    video: Some(vid.clone()),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();
    let calls = t.calls();
    assert_eq!(calls[3].url, "https://xai.test/v1/videos/edits");
    assert_eq!(calls[4].url, "https://xai.test/v1/videos/extensions");
    assert_eq!(
        serde_json::from_str::<Value>(&calls[3].body).unwrap(),
        json!({ "model": "grok-imagine-video-1.5", "prompt": "brighter", "video": vid })
    );

    // 4. Unknown-type URL and ref frames accepted
    client
        .video()
        .start(
            VideoRequest::new(model.clone(), "x")
                .start(MediaAsset::from_url("https://example.test/frame?id=7"))
                .end(MediaAsset::from_provider_ref("xai", "file_1")),
        )
        .await
        .unwrap();
    let b5: Value = serde_json::from_str(&t.calls()[5].body).unwrap();
    assert_eq!(
        b5["image"],
        json!({ "url": "https://example.test/frame?id=7" })
    );
    assert_eq!(b5["last_frame"], json!({ "file_id": "file_1" }));

    // 5. Validation failures before network: reference video, non-image frames, non-positive/non-finite durations
    let no_net = ScriptedTransport::new(|_, _| panic!("must not reach network"));
    let c_no = Client::builder()
        .transport(Arc::new(no_net))
        .build()
        .unwrap();
    let e_ref_vid = c_no
        .video()
        .start(VideoRequest::new(model.clone(), "x").reference(
            MediaAsset::from_url("https://example.test/motion.mp4").media_type("video/mp4"),
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        e_ref_vid.reason(),
        AiErrorReason::Unsupported { .. }
    ));
    assert_eq!(
        e_ref_vid.message(),
        "grok-imagine-video-1.5 does not support reference video input"
    );

    let e_start_vid = c_no
        .video()
        .start(
            VideoRequest::new(model.clone(), "x")
                .start(MediaAsset::from_data_url("data:video/mp4;base64,AAAA").unwrap()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        e_start_vid.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    assert!(
        e_start_vid
            .message()
            .contains("expected an image, got video/mp4")
    );

    let e_end_aud = c_no
        .video()
        .start(
            VideoRequest::new(model.clone(), "x")
                .end(MediaAsset::from_url("https://example.test/a.mp3").media_type("audio/mpeg")),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        e_end_aud.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    let e = c_no
        .video()
        .start(VideoRequest::new(model.clone(), "x").duration(std::time::Duration::ZERO))
        .await
        .unwrap_err();
    assert!(matches!(e.reason(), AiErrorReason::InvalidRequest { .. }));

    // 6. Never retries a failed 503 submit
    let t_503 = ScriptedTransport::new(|_, _| json_resp(503, json!({ "error": "HTTP 503" })));
    let c_503 = Client::builder()
        .transport(Arc::new(t_503.clone()))
        .build()
        .unwrap();
    let err = c_503
        .video()
        .start(VideoRequest::new(model, "x"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Provider { .. }));
    assert_eq!(t_503.calls().len(), 1);
}

#[tokio::test]
async fn xai_video_parses_rich_progress_telemetry_and_streams_progress_event() {
    let model = xai::Xai::from_env()
        .api_key("test")
        .base_url("https://xai.test/v1")
        .video("grok-imagine-video-1.5");

    let t_status = ScriptedTransport::new(|_, nth| match nth {
        1 => json_resp(
            200,
            json!({
                "status": "pending",
                "progress": 43.5,
                "window": 2,
                "total_windows": 5,
                "rendered_s": 13,
                "eta_s": 82,
                "phase": "refining",
                "refine_step": 2,
                "refine_total": 4,
                "preview_urls": [
                    "https://video.test/window-1.mp4",
                    "https://video.test/window-2.mp4"
                ]
            }),
        ),
        2 => json_resp(
            200,
            json!({
                "status": "queued",
                "queue_position": 4,
                "queue_wait_s": 12.5,
                "step": 3,
                "total_steps": 10
            }),
        ),
        3 => json_resp(
            200,
            json!({
                "status": "pending",
                "progress": null,
                "queue_position": null,
                "queue_wait_s": null,
                "step": null,
                "total_steps": null,
                "window": null,
                "total_windows": null,
                "rendered_s": null,
                "eta_s": null,
                "phase": null,
                "refine_step": null,
                "refine_total": null,
                "preview_urls": null
            }),
        ),
        4 => json_resp(
            200,
            json!({
                "status": "running",
                "queue_position": 4.0,
                "step": -1,
                "total_steps": 2.5,
                "window": 1.0,
                "total_windows": 1e30,
                "refine_step": 0.0,
                "refine_total": -3.5
            }),
        ),
        5 => json_resp(
            200,
            json!({
                "status": "running",
                "step": "bad"
            }),
        ),
        _ => json_resp(
            200,
            json!({
                "status": "completed",
                "video": { "url": "https://vidgen.x.ai/out.mp4", "duration": 10, "respect_moderation": true }
            }),
        ),
    });
    let c_status = Client::builder()
        .transport(Arc::new(t_status))
        .build()
        .unwrap();

    let running = c_status.video().status(&model, "req_1").await.unwrap();
    assert_eq!(
        running.as_running(),
        Some(&opencode_ai::JobProgress {
            progress: Some(0.435),
            window: Some(2),
            total_windows: Some(5),
            rendered_seconds: Some(13.0),
            eta_seconds: Some(82.0),
            phase: Some("refining".into()),
            refine_step: Some(2),
            refine_total: Some(4),
            preview_urls: Some(vec![
                "https://video.test/window-1.mp4".into(),
                "https://video.test/window-2.mp4".into(),
            ]),
            ..opencode_ai::JobProgress::default()
        })
    );

    let queued = c_status.video().status(&model, "req_1").await.unwrap();
    assert_eq!(
        queued.as_running(),
        Some(&opencode_ai::JobProgress {
            queue_position: Some(4),
            queue_wait_seconds: Some(12.5),
            step: Some(3),
            total_steps: Some(10),
            ..opencode_ai::JobProgress::default()
        })
    );

    let nulls = c_status.video().status(&model, "req_1").await.unwrap();
    assert_eq!(
        nulls.as_running(),
        Some(&opencode_ai::JobProgress::default())
    );

    let lenient = c_status.video().status(&model, "req_1").await.unwrap();
    assert_eq!(
        lenient.as_running(),
        Some(&opencode_ai::JobProgress {
            queue_position: Some(4),
            window: Some(1),
            refine_step: Some(0),
            ..opencode_ai::JobProgress::default()
        })
    );

    assert!(c_status.video().status(&model, "req_1").await.is_err());

    let completed = c_status.video().status(&model, "req_1").await.unwrap();
    assert!(completed.is_completed());

    // Stream forwards the ProgressEvent telemetry subset with camelCase serde keys.
    let clock = ManualClock::new();
    let t_stream = ScriptedTransport::new(|req, nth| {
        if req.method == "POST" {
            json_resp(200, json!({ "request_id": "req_1" }))
        } else if nth == 2 {
            json_resp(
                200,
                json!({
                    "status": "pending",
                    "progress": 43.5,
                    "queue_position": 4,
                    "queue_wait_s": 12.5,
                    "step": 3,
                    "total_steps": 10,
                    "window": 2,
                    "total_windows": 5,
                    "rendered_s": 13.5,
                    "eta_s": 82.0,
                    "phase": "refining",
                    "refine_step": 2,
                    "refine_total": 4,
                    "preview_urls": ["https://video.test/window-1.mp4"]
                }),
            )
        } else {
            json_resp(
                200,
                json!({
                    "status": "completed",
                    "video": { "url": "https://vidgen.x.ai/out.mp4", "duration": 10 }
                }),
            )
        }
    });
    let c_stream = Client::builder()
        .transport(Arc::new(t_stream))
        .clock(Arc::new(clock.clone()))
        .build()
        .unwrap();
    let mut stream = c_stream
        .video()
        .stream(VideoRequest::new(model, "x"))
        .poll(PollConfig::new().interval(Duration::from_secs(1)))
        .await
        .unwrap();
    let handle = tokio::spawn(async move {
        let mut evs = Vec::new();
        while let Some(item) = stream.next().await {
            evs.push(item.unwrap());
        }
        evs
    });
    let evs = clock
        .drive(handle, Duration::from_secs(1), 4)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&evs[0]).unwrap(),
        json!({
            "type": "generation-progress",
            "id": "req_1",
            "progress": 0.435,
            "window": 2,
            "totalWindows": 5,
            "renderedSeconds": 13.5,
            "etaSeconds": 82.0,
            "phase": "refining",
            "refineStep": 2,
            "refineTotal": 4,
            "previewUrls": ["https://video.test/window-1.mp4"]
        })
    );
}

#[tokio::test]
async fn xai_video_status_result_cancel_terminals_poll_stream_and_retries() {
    let model = xai::Xai::from_env()
        .api_key("test")
        .base_url("https://xai.test/v1")
        .video("grok-imagine-video-1.5");
    let done = json!({ "status": "done", "video": { "url": "https://vidgen.x.ai/out.mp4", "duration": 10, "respect_moderation": true }, "model": "grok-imagine-video-1.5" });

    // 1. Path encoding of job ID
    let done_clone = done.clone();
    let t_enc = ScriptedTransport::new(move |_, _| json_resp(200, done_clone.clone()));
    let c_enc = Client::builder()
        .transport(Arc::new(t_enc.clone()))
        .build()
        .unwrap();
    c_enc.video().status(&model, "../files?x=1").await.unwrap();
    assert_eq!(
        t_enc.calls()[0].url,
        "https://xai.test/v1/videos/..%2Ffiles%3Fx%3D1"
    );

    // 2. Result metadata & pending JobIncomplete
    let res = c_enc.video().result(&model, "req_1").await.unwrap();
    assert_eq!(res.videos[0].media_type, "video/mp4");
    assert_eq!(
        res.videos[0].info.as_ref().unwrap().duration_seconds,
        Some(10.0)
    );
    assert_eq!(res.native.as_ref().unwrap()["xai"]["requestId"], "req_1");

    let t_pend = ScriptedTransport::new(|_, _| {
        json_resp(200, json!({ "status": "pending", "progress": 40 }))
    });
    let c_pend = Client::builder()
        .transport(Arc::new(t_pend))
        .build()
        .unwrap();
    let err_pend = c_pend.video().result(&model, "req_1").await.unwrap_err();
    assert!(matches!(
        err_pend.reason(),
        AiErrorReason::JobIncomplete {
            state: JobIncompleteState::Running,
            ..
        }
    ));
    assert_eq!(
        err_pend.message(),
        "Video generation req_1 has not finished; await it before reading the result"
    );
    assert!(err_pend.body().unwrap().contains("\"pending\""));

    // 3. All 7 terminal error mappings + moderated/withheld ContentFilter
    let terminals = [
        (
            json!({ "status": "failed", "error": { "code": "invalid_argument", "message": "Prompt cannot be empty." } }),
            "InvalidRequest",
            "Video generation failed (invalid_argument): Prompt cannot be empty.",
        ),
        (
            json!({ "status": "failed", "error": { "code": "failed_precondition", "message": "Extension is not supported." } }),
            "InvalidRequest",
            "Video generation failed (failed_precondition): Extension is not supported.",
        ),
        (
            json!({ "status": "failed", "error": { "code": "imagine:content-moderated", "message": "Generated video rejected by content moderation." } }),
            "ContentFilter",
            "Video generation failed (imagine:content-moderated): Generated video rejected by content moderation.",
        ),
        (
            json!({ "status": "failed", "error": { "code": "permission_denied", "message": "Team lacks access." } }),
            "Authentication",
            "Video generation failed (permission_denied): Team lacks access.",
        ),
        (
            json!({ "status": "failed", "error": { "code": "service_unavailable", "message": "Overloaded." } }),
            "Provider",
            "Video generation failed (service_unavailable): Overloaded.",
        ),
        (
            json!({ "status": "failed", "error": { "code": "constructor", "message": "Future code." } }),
            "Provider",
            "Video generation failed (constructor): Future code.",
        ),
        (
            json!({ "status": "expired" }),
            "JobIncomplete",
            "Video generation req_1 expired",
        ),
    ];
    for (body, expected_tag, expected_msg) in terminals {
        let b = body.clone();
        let tt = ScriptedTransport::new(move |_, _| json_resp(200, b.clone()));
        let cc = Client::builder().transport(Arc::new(tt)).build().unwrap();
        let e = cc.video().result(&model, "req_1").await.unwrap_err();
        let actual_tag = match e.reason() {
            AiErrorReason::InvalidRequest { .. } => "InvalidRequest",
            AiErrorReason::ContentFilter => "ContentFilter",
            AiErrorReason::Authentication => "Authentication",
            AiErrorReason::Provider { .. } => "Provider",
            AiErrorReason::JobIncomplete { .. } => "JobIncomplete",
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(actual_tag, expected_tag);
        assert_eq!(e.message(), expected_msg);
        assert_eq!(
            e.body(),
            Some(serde_json::to_string(&body).unwrap().as_str())
        );
    }

    // Moderated with URL succeeds; moderated without/empty URL -> ContentFilter
    let t_mod = ScriptedTransport::new(|_, nth| match nth {
        1 => json_resp(
            200,
            json!({ "status": "done", "video": { "url": "https://vidgen.x.ai/o.mp4", "respect_moderation": false } }),
        ),
        2 => json_resp(
            200,
            json!({ "status": "done", "video": { "respect_moderation": false } }),
        ),
        _ => json_resp(
            200,
            json!({ "status": "done", "video": { "url": "", "respect_moderation": false } }),
        ),
    });
    let c_mod = Client::builder()
        .transport(Arc::new(t_mod))
        .build()
        .unwrap();
    let flagged = c_mod.video().result(&model, "req_1").await.unwrap();
    assert_eq!(
        flagged.native.as_ref().unwrap()["xai"]["respectModeration"],
        false
    );
    assert!(matches!(
        c_mod
            .video()
            .result(&model, "req_1")
            .await
            .unwrap_err()
            .reason(),
        AiErrorReason::ContentFilter
    ));
    assert!(matches!(
        c_mod
            .video()
            .result(&model, "req_1")
            .await
            .unwrap_err()
            .reason(),
        AiErrorReason::ContentFilter
    ));

    // Cancel sends DELETE /videos/:id (URL-encoded)
    let t_cancel = ScriptedTransport::new(|_, _| {
        json_resp(
            200,
            json!({ "request_id": "req_1", "status": "expired", "phase": "cancelled" }),
        )
    });
    let c_cancel = Client::builder()
        .transport(Arc::new(t_cancel.clone()))
        .build()
        .unwrap();
    c_cancel.video().cancel(&model, "req/1").await.unwrap();
    assert_eq!(t_cancel.calls().len(), 1);
    assert_eq!(t_cancel.calls()[0].method, "DELETE");
    assert_eq!(
        t_cancel.calls()[0].url,
        "https://xai.test/v1/videos/req%2F1"
    );

    // Additional job statuses, expired+cancelled phase, and video width/height
    for raw in ["queued", "running", "processing", "in_progress"] {
        let body = json!({ "status": raw });
        let tt = ScriptedTransport::new(move |_, _| json_resp(200, body.clone()));
        let cc = Client::builder().transport(Arc::new(tt)).build().unwrap();
        let st = cc.video().status(&model, "req_1").await.unwrap();
        assert!(
            matches!(st, opencode_ai::JobStatus::Running(_)),
            "expected Running for {raw}, got {st:?}"
        );
    }
    for body in [
        json!({ "status": "cancelled" }),
        json!({ "status": "canceled" }),
        json!({ "status": "expired", "phase": "cancelled" }),
        json!({ "status": "expired", "phase": "CANCELED" }),
    ] {
        let b = body.clone();
        let tt = ScriptedTransport::new(move |_, _| json_resp(200, b.clone()));
        let cc = Client::builder().transport(Arc::new(tt)).build().unwrap();
        let st = cc.video().status(&model, "req_1").await.unwrap();
        assert!(
            matches!(st, opencode_ai::JobStatus::Cancelled),
            "expected Cancelled for {body}, got {st:?}"
        );
    }
    let t_exp = ScriptedTransport::new(|_, _| json_resp(200, json!({ "status": "expired" })));
    let c_exp = Client::builder()
        .transport(Arc::new(t_exp))
        .build()
        .unwrap();
    assert!(matches!(
        c_exp.video().status(&model, "req_1").await.unwrap(),
        opencode_ai::JobStatus::Expired
    ));

    let t_dim = ScriptedTransport::new(|_, _| {
        json_resp(
            200,
            json!({
                "status": "completed",
                "video": { "url": "https://vidgen.x.ai/out.mp4", "width": 1280, "height": 720 }
            }),
        )
    });
    let c_dim = Client::builder()
        .transport(Arc::new(t_dim))
        .build()
        .unwrap();
    let dim_res = c_dim.video().result(&model, "req_1").await.unwrap();
    let info = dim_res.videos[0].info.as_ref().unwrap();
    assert_eq!(info.width, Some(1280));
    assert_eq!(info.height, Some(720));
    assert_eq!(info.duration_seconds, None);

    // Custom-hosted models using the shared xai-video wire protocol do not attribute errors to xAI
    let custom = xai::Xai::from_env()
        .api_key("test")
        .base_url("https://gateway.test/xai/v1")
        .video("custom-video");
    let c_custom_no_net = Client::builder()
        .transport(Arc::new(ScriptedTransport::new(|_, _| {
            panic!("should not send")
        })))
        .build()
        .unwrap();
    let custom_ref_err = c_custom_no_net
        .video()
        .start(VideoRequest::new(custom.clone(), "x").reference(
            MediaAsset::from_url("https://example.test/motion.mp4").media_type("video/mp4"),
        ))
        .await
        .unwrap_err();
    assert_eq!(
        custom_ref_err.message(),
        "custom-video does not support reference video input"
    );
    assert!(
        !custom_ref_err
            .message()
            .to_ascii_lowercase()
            .contains("xai")
    );

    for (body, expected) in [
        (
            json!({ "status": "pending", "progress": 40 }),
            "Video generation req_1 has not finished; await it before reading the result",
        ),
        (
            json!({ "status": "failed", "error": { "message": "boom" } }),
            "Video generation failed: boom",
        ),
        (
            json!({ "status": "expired" }),
            "Video generation req_1 expired",
        ),
        (
            json!({ "status": "done", "video": { "respect_moderation": false } }),
            "Video was withheld for moderation",
        ),
        (
            json!({ "status": "done", "video": {} }),
            "Video generation completed without a video URL",
        ),
    ] {
        let cc = Client::builder()
            .transport(Arc::new(ScriptedTransport::new(move |_, _| {
                json_resp(200, body.clone())
            })))
            .build()
            .unwrap();
        let err = cc.video().result(&custom, "req_1").await.unwrap_err();
        assert_eq!(err.message(), expected);
        assert!(!err.message().to_ascii_lowercase().contains("xai"));
    }

    // 4. generate + stream + timeout with ManualClock
    let clock_gen = ManualClock::new();
    let done_g = done.clone();
    let t_gen = ScriptedTransport::new(move |req, nth| {
        if req.method == "POST" {
            json_resp(200, json!({ "request_id": "req_1" }))
        } else if nth == 2 {
            json_resp(200, json!({ "status": "pending", "progress": 40 }))
        } else {
            json_resp(200, done_g.clone())
        }
    });
    let c_gen = Client::builder()
        .transport(Arc::new(t_gen.clone()))
        .clock(Arc::new(clock_gen.clone()))
        .build()
        .unwrap();
    let m_gen = model.clone();
    let h_gen = tokio::spawn(async move {
        c_gen
            .video()
            .generate(VideoRequest::new(m_gen, "x"))
            .poll(PollConfig::new().interval(Duration::from_secs(1)))
            .await
    });
    let gen_res = clock_gen
        .drive(h_gen, Duration::from_secs(1), 4)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(gen_res.videos.len(), 1);
    assert_eq!(t_gen.calls().len(), 4);

    // stream emits generation-progress (0.4), video, finish
    let clock_st = ManualClock::new();
    let done_s = done.clone();
    let t_st = ScriptedTransport::new(move |req, nth| {
        if req.method == "POST" {
            json_resp(200, json!({ "request_id": "req_1" }))
        } else if nth == 2 {
            json_resp(200, json!({ "status": "pending", "progress": 40 }))
        } else {
            json_resp(200, done_s.clone())
        }
    });
    let c_st = Client::builder()
        .transport(Arc::new(t_st))
        .clock(Arc::new(clock_st.clone()))
        .build()
        .unwrap();
    let mut stream = c_st
        .video()
        .stream(VideoRequest::new(model.clone(), "x"))
        .poll(PollConfig::new().interval(Duration::from_secs(1)))
        .await
        .unwrap();
    let h_st = tokio::spawn(async move {
        let mut evs = Vec::new();
        while let Some(item) = stream.next().await {
            evs.push(item.unwrap());
        }
        evs
    });
    let evs = clock_st
        .drive(h_st, Duration::from_secs(1), 4)
        .await
        .unwrap();
    let types: Vec<&str> = evs.iter().map(VideoEvent::event_type).collect();
    assert_eq!(types, vec!["generation-progress", "video", "finish"]);
    assert!(
        matches!(&evs[0], VideoEvent::GenerationProgress(p) if p.id == "req_1" && p.progress == Some(0.4))
    );

    // 5. Transient 503 retries on status + result, 429 retry-after exact wait, 400 no retry
    let clock_503 = ManualClock::new();
    let done_r = done.clone();
    let t_retry = ScriptedTransport::new(move |_, nth| {
        if nth == 1 || nth == 3 {
            json_resp(503, json!({ "error": "HTTP 503" }))
        } else {
            json_resp(200, done_r.clone())
        }
    });
    let c_retry = Client::builder()
        .transport(Arc::new(t_retry.clone()))
        .clock(Arc::new(clock_503.clone()))
        .build()
        .unwrap();
    let m_r = model.clone();
    let h_r = tokio::spawn(async move {
        let st = c_retry.video().status(&m_r, "req_1").await.unwrap();
        assert!(st.is_completed());
        c_retry.video().result(&m_r, "req_1").await.unwrap()
    });
    assert_eq!(
        clock_503
            .drive(h_r, Duration::from_secs(1), 4)
            .await
            .unwrap()
            .videos
            .len(),
        1
    );
    assert_eq!(t_retry.calls().len(), 4);

    // 429 retry-after: 10s waits full 10s before second attempt
    let clock_429 = ManualClock::new();
    let done_429 = done.clone();
    let t_429 = ScriptedTransport::new(move |_, nth| {
        if nth == 1 {
            let mut h = BTreeMap::new();
            h.insert("retry-after".into(), "10".into());
            json_resp_headers(429, json!({ "error": "HTTP 429" }), h)
        } else {
            json_resp(200, done_429.clone())
        }
    });
    let c_429 = Client::builder()
        .transport(Arc::new(t_429.clone()))
        .clock(Arc::new(clock_429.clone()))
        .build()
        .unwrap();
    let m_429 = model.clone();
    let h_429 = tokio::spawn(async move { c_429.video().status(&m_429, "req_1").await });
    clock_429.wait_until_sleeping().await;
    clock_429.advance(Duration::from_secs(9)).await;
    assert_eq!(t_429.calls().len(), 1);
    clock_429.advance(Duration::from_secs(1)).await;
    assert!(h_429.await.unwrap().unwrap().is_completed());
    assert_eq!(t_429.calls().len(), 2);

    // 400 status fails without retry
    let t_400 = ScriptedTransport::new(|_, _| json_resp(400, json!({ "error": "HTTP 400" })));
    let c_400 = Client::builder()
        .transport(Arc::new(t_400.clone()))
        .build()
        .unwrap();
    assert!(matches!(
        c_400
            .video()
            .status(&model, "req_1")
            .await
            .unwrap_err()
            .reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    assert_eq!(t_400.calls().len(), 1);

    // 6. chunks streaming for URL with headers and inline without network
    let t_ch = ScriptedTransport::new(|_, _| bytes_resp(200, "video/mp4", &[1, 2, 3]));
    let c_ch = Client::builder()
        .transport(Arc::new(t_ch.clone()))
        .build()
        .unwrap();
    let asset = MediaAsset::from_url("https://vidgen.x.ai/out.mp4")
        .media_type("video/mp4")
        .with_download_header("x-key", "k");
    let mut ch = c_ch.media().chunks(&asset).await.unwrap();
    let mut buf = Vec::new();
    while let Some(c) = ch.next().await {
        buf.extend_from_slice(&c.unwrap());
    }
    assert_eq!(buf, vec![1, 2, 3]);
    assert_eq!(
        t_ch.calls()[0].headers.get("x-key").map(String::as_str),
        Some("k")
    );

    let c_no = Client::builder()
        .transport(Arc::new(ScriptedTransport::new(|_, _| {
            panic!("inline chunks must not send")
        })))
        .build()
        .unwrap();
    let mut ch_inline = c_no
        .media()
        .chunks(&MediaAsset::from_bytes(vec![4, 5], "video/mp4"))
        .await
        .unwrap();
    assert_eq!(
        ch_inline.next().await.unwrap().unwrap(),
        Bytes::from_static(&[4, 5])
    );
}

// ===========================================================================
// 2. google-interactions-video.test.ts
// ===========================================================================

#[tokio::test]
async fn google_interactions_video_full_lifecycle_and_errors() {
    let model = google::Google::from_env()
        .api_key("test")
        .base_url("https://google.test/v1beta")
        .video("gemini-omni-1.2-flash");
    let started = json!({ "id": "v1_abc", "status": "in_progress", "object": "interaction", "model": "gemini-omni-1.2-flash" });

    // 1. Start mapping, task inference, auto aspect, unknown start status, end-without-start rejection
    let st_clone = started.clone();
    let t = ScriptedTransport::new(move |_, nth| match nth {
        2 => json_resp(200, json!({ "id": "v1_abc", "status": "provisioning" })),
        _ => json_resp(200, st_clone.clone()),
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();

    let job = client
        .video()
        .start(
            VideoRequest::new(model.clone(), "A balloon drifts upward")
                .duration(std::time::Duration::from_secs(3))
                .aspect("9:16")
                .resolution("4K")
                .sound(true)
                .provider_options(opencode_ai::providers::google::GoogleVideoOptions {
                    service_tier: Some("flex".into()),
                    response_format: Some(json!({ "delivery": "uri" })),
                    ..Default::default()
                })
                .http(
                    HttpOptions::default()
                        .header("x-request", "yes")
                        .query_param("trace", "1"),
                ),
        )
        .await
        .unwrap();
    assert_eq!(job.id, "v1_abc");
    assert_eq!(
        t.calls()[0].url,
        "https://google.test/v1beta/interactions?trace=1"
    );
    assert_eq!(
        t.calls()[0]
            .headers
            .get("x-goog-api-key")
            .map(String::as_str),
        Some("test")
    );
    assert_eq!(
        serde_json::from_str::<Value>(&t.calls()[0].body).unwrap(),
        json!({
            "model": "gemini-omni-1.2-flash",
            "input": [{ "type": "text", "text": "A balloon drifts upward" }],
            "background": true,
            "response_format": { "type": "video", "aspect_ratio": "9:16", "resolution": "4k", "duration": "3s", "delivery": "uri" },
            "service_tier": "flex"
        })
    );

    // Unknown start status "provisioning" keeps the job
    let job2 = client
        .video()
        .start(VideoRequest::new(model.clone(), "x"))
        .await
        .unwrap();
    assert_eq!(job2.id, "v1_abc");

    // Start + end frames pin task: image_to_video; references pin reference_to_video; both leaves task unset
    let img = MediaAsset::from_data_url("data:image/png;base64,AQID").unwrap();
    client
        .video()
        .start(
            VideoRequest::new(model.clone(), "Morph")
                .start(img.clone())
                .end(
                    MediaAsset::from_provider_ref(
                        "google",
                        "https://generativelanguage.googleapis.com/v1beta/files/last",
                    )
                    .media_type("image/jpeg"),
                ),
        )
        .await
        .unwrap();
    client
        .video()
        .start(
            VideoRequest::new(model.clone(), "Play")
                .reference(img.clone())
                .reference(
                    MediaAsset::from_url("https://example.test/motion.mp4").media_type("video/mp4"),
                ),
        )
        .await
        .unwrap();
    client
        .video()
        .start(
            VideoRequest::new(model.clone(), "Mix")
                .start(img.clone())
                .reference(img),
        )
        .await
        .unwrap();
    let calls = t.calls();
    assert_eq!(
        serde_json::from_str::<Value>(&calls[2].body).unwrap()["generation_config"],
        json!({ "video_config": { "task": "image_to_video" } })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&calls[3].body).unwrap()["generation_config"],
        json!({ "video_config": { "task": "reference_to_video" } })
    );
    assert!(
        serde_json::from_str::<Value>(&calls[4].body)
            .unwrap()
            .get("generation_config")
            .is_none()
    );

    // End without start -> Unsupported("video.end")
    let e_end = client
        .video()
        .start(
            VideoRequest::new(model.clone(), "x")
                .end(MediaAsset::from_data_url("data:image/png;base64,AQID").unwrap()),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e_end.reason(), AiErrorReason::Unsupported { operation, .. } if operation == "video.end")
    );

    // 2. Result inline bytes + inclusive outputTokens + Files API authenticated download + cancel + terminals
    let file_uri = "https://google.test/v1beta/files/out:download?alt=media";
    let t_res = ScriptedTransport::new(move |req, nth| {
        if req.url == file_uri {
            bytes_resp(200, "video/mp4", &[1, 2, 3])
        } else if req.method == "POST" && req.url.ends_with("/cancel") {
            json_resp(200, json!({ "id": "v1_abc", "status": "cancelled" }))
        } else if nth == 1 {
            json_resp(
                200,
                json!({
                    "id": "v1_abc",
                    "status": "completed",
                    "model": "gemini-omni-1.2-flash",
                    "usage": {
                        "total_input_tokens": 17,
                        "total_output_tokens": 5793,
                        "total_thought_tokens": 361,
                        "total_tokens": 6171,
                        "output_tokens_by_modality": [{ "modality": "video", "tokens": 5793 }]
                    },
                    "steps": [
                        { "type": "user_input", "content": [{ "type": "text", "text": "x" }] },
                        { "type": "model_output", "content": [{ "type": "video", "mime_type": "video/mp4", "data": "AAAAIGZ0eXBpc29t" }] }
                    ]
                }),
            )
        } else if nth == 2 {
            json_resp(
                200,
                json!({
                    "id": "v1_abc",
                    "status": "completed",
                    "steps": [{ "type": "model_output", "content": [{ "type": "video", "mime_type": "video/mp4", "uri": file_uri }] }]
                }),
            )
        } else if nth == 5 {
            json_resp(
                200,
                json!({ "id": "v1_abc", "status": "failed", "errors": [{ "code": "type.googleapis.com/INVALID_ARGUMENT", "message": "Bad duration." }] }),
            )
        } else if nth == 6 {
            json_resp(
                200,
                json!({ "id": "v1_abc", "status": "completed", "steps": [], "errors": [{ "code": "PROHIBITED_CONTENT", "message": "No." }] }),
            )
        } else {
            json_resp(
                200,
                json!({ "id": "v1_abc", "status": "incomplete", "steps": [] }),
            )
        }
    });
    let c_res = Client::builder()
        .transport(Arc::new(t_res.clone()))
        .build()
        .unwrap();
    let inline_res = c_res.video().result(&model, "v1_abc").await.unwrap();
    assert_eq!(
        inline_res.videos[0].inline().unwrap().base64,
        "AAAAIGZ0eXBpc29t"
    );
    let usage = inline_res.usage.as_ref().unwrap();
    assert_eq!(usage.input_tokens, Some(17));
    assert_eq!(usage.output_tokens, Some(6154)); // 5793 + 361
    assert_eq!(usage.reasoning_tokens, Some(361));
    assert_eq!(
        usage
            .video
            .as_ref()
            .unwrap()
            .output
            .as_ref()
            .unwrap()
            .tokens,
        Some(5793)
    );

    let uri_res = c_res.video().result(&model, "v1_abc").await.unwrap();
    assert_eq!(
        c_res.media().bytes(&uri_res.videos[0]).await.unwrap(),
        Bytes::from_static(&[1, 2, 3])
    );
    assert_eq!(
        t_res.calls()[2]
            .headers
            .get("x-goog-api-key")
            .map(String::as_str),
        Some("test")
    );

    c_res.video().cancel(&model, "v1_abc").await.unwrap();
    assert_eq!(t_res.calls()[3].method, "POST");
    assert_eq!(
        t_res.calls()[3].url,
        "https://google.test/v1beta/interactions/v1_abc/cancel"
    );

    let e_inv = c_res.video().result(&model, "v1_abc").await.unwrap_err();
    assert!(matches!(
        e_inv.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    assert_eq!(
        e_inv.message(),
        "Google Interactions Video generation failed (INVALID_ARGUMENT): Bad duration."
    );
    let e_blk = c_res.video().result(&model, "v1_abc").await.unwrap_err();
    assert!(matches!(e_blk.reason(), AiErrorReason::ContentFilter));
    let e_inc = c_res.video().result(&model, "v1_abc").await.unwrap_err();
    assert!(matches!(
        e_inc.reason(),
        AiErrorReason::InvalidOutput { .. }
    ));
}

// ===========================================================================
// 3. minimax-video.test.ts
// ===========================================================================

#[tokio::test]
async fn minimax_video_start_base_url_stripping_flat_format_cancel_and_errors() {
    let model = minimax::MiniMax::from_env()
        .api_key("test")
        .base_url("https://minimax.test/v1")
        .video("MiniMax-H3-Lite");

    let t = ScriptedTransport::new(|req, nth| {
        if req.method == "POST" {
            json_resp(200, json!({ "task_id": "task_1" }))
        } else if req.method == "DELETE" {
            json_resp(200, json!({}))
        } else if nth == 4 {
            // Flat response format (without `task` wrapper)
            json_resp(
                200,
                json!({
                    "id": "task_1",
                    "model": "MiniMax-H3-Lite",
                    "status": "succeeded",
                    "content": { "url": "https://cdn.minimax.test/out.mp4" },
                    "resolution": "480P",
                    "duration": 4,
                    "ratio": "16:9",
                    "usage": { "total_seconds": 4, "output_seconds": 4, "input_image_count": 0 }
                }),
            )
        } else if nth == 5 {
            json_resp(
                200,
                json!({ "task": { "status": "failed", "error": { "code": "1026", "message": "sensitive" } } }),
            )
        } else if nth == 6 {
            json_resp(
                200,
                json!({ "task": { "status": "failed", "error": { "code": "1008", "message": "insufficient balance" } } }),
            )
        } else {
            json_resp(200, json!({ "task": { "status": "running" } }))
        }
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();

    // 1. Full H3 content array + base_url /v1 stripped to /v2/video_generation
    let job = client
        .video()
        .start(
            VideoRequest::new(model.clone(), "Make the water crash down")
                .reference(MediaAsset::from_data_url("data:image/png;base64,AQID").unwrap())
                .reference(
                    MediaAsset::from_url("https://example.test/motion.mp4").media_type("video/mp4"),
                )
                .reference(
                    MediaAsset::from_url("https://example.test/voice.mp3").media_type("audio/mpeg"),
                )
                .reference(MediaAsset::from_provider_ref("minimax", "file_1"))
                .duration(std::time::Duration::from_secs(6))
                .aspect("16:9")
                .resolution("768p")
                .sound(true)
                .provider_options(opencode_ai::providers::minimax::MiniMaxVideoOptions {
                    extra_config: Some(json!({ "prompt_expansion_mode": "disabled" })),
                    ..Default::default()
                }),
        )
        .await
        .unwrap();
    assert_eq!(job.id, "task_1");
    assert_eq!(t.calls()[0].url, "https://minimax.test/v2/video_generation");
    let b0: Value = serde_json::from_str(&t.calls()[0].body).unwrap();
    assert_eq!(b0["resolution"], "768P");
    assert_eq!(
        b0["content"][4],
        json!({ "type": "image_url", "image_url": { "url": "mm_file://file_1" }, "role": "reference_image" })
    );
    assert!(b0.get("generate_audio").is_none());

    // 2. Text-only defaults ratio to 16:9; frames with aspect=auto map to adaptive
    client
        .video()
        .start(VideoRequest::new(model.clone(), "test").aspect("auto"))
        .await
        .unwrap();
    client
        .video()
        .start(
            VideoRequest::new(model.clone(), "test")
                .start(MediaAsset::from_url("https://example.test/first.png"))
                .end(MediaAsset::from_url("https://example.test/last.png"))
                .aspect("auto")
                .resolution("2k"),
        )
        .await
        .unwrap();
    let calls = t.calls();
    assert_eq!(
        serde_json::from_str::<Value>(&calls[1].body).unwrap()["ratio"],
        "16:9"
    );
    let b2: Value = serde_json::from_str(&calls[2].body).unwrap();
    assert_eq!(b2["ratio"], "adaptive");
    assert_eq!(b2["resolution"], "2K");

    // 3. Flat result format, error code 1026 -> ContentFilter, 1008 -> QuotaExceeded, DELETE cancel
    let flat = client.video().result(&model, "task_1").await.unwrap();
    assert_eq!(
        flat.videos[0].source,
        MediaSource::Url {
            url: "https://cdn.minimax.test/out.mp4".into()
        }
    );
    assert_eq!(
        flat.usage
            .as_ref()
            .unwrap()
            .video
            .as_ref()
            .unwrap()
            .output
            .as_ref()
            .unwrap()
            .seconds,
        Some(4.0)
    );
    assert!(matches!(
        client
            .video()
            .result(&model, "task_1")
            .await
            .unwrap_err()
            .reason(),
        AiErrorReason::ContentFilter
    ));
    assert!(matches!(
        client
            .video()
            .result(&model, "task_1")
            .await
            .unwrap_err()
            .reason(),
        AiErrorReason::QuotaExceeded { .. }
    ));

    client.video().cancel(&model, "task_1").await.unwrap();
    assert_eq!(t.calls().last().unwrap().method, "DELETE");
    assert_eq!(
        t.calls().last().unwrap().url,
        "https://minimax.test/v2/video_generation/task_1"
    );
}

// ===========================================================================
// 4. openrouter-video.test.ts (including scoped middleware same-origin isolation)
// ===========================================================================

#[tokio::test]
async fn openrouter_video_frames_refs_origin_credentials_and_scoped_middleware() {
    let model = openrouter::OpenRouter::from_env()
        .api_key("test")
        .base_url("https://openrouter.test/api/v1")
        .video("x-ai/grok-imagine-video-1.5-lite");
    let cdn = "https://cdn.example.test/video.mp4";
    let own_url = "https://openrouter.test/api/v1/videos/gen-vid-1-abc/content?index=0";

    let t = ScriptedTransport::new(move |req, _| {
        if req.method == "POST" {
            json_resp(202, json!({ "id": "gen-vid-1-abc", "status": "pending" }))
        } else if req.url == own_url || req.url == cdn {
            bytes_resp(200, "video/mp4", &[1, 2, 3])
        } else if req.url.ends_with("/other") {
            json_resp(
                200,
                json!({ "id": "other", "status": "completed", "unsigned_urls": [cdn], "expires_at": 1794633487, "usage": { "cost": 0.03, "is_byok": false } }),
            )
        } else if req.url.ends_with("/policy") {
            json_resp(
                200,
                json!({ "id": "policy", "status": "failed", "error": "Content policy violation" }),
            )
        } else {
            json_resp(
                200,
                json!({ "id": "gen-vid-1-abc", "generation_id": "gen-vid-1-abc", "status": "completed", "unsigned_urls": [own_url], "expires_at": 1794633487, "usage": { "cost": 0.03, "is_byok": false } }),
            )
        }
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();

    // 1. Start maps frame_images, 4k -> 4K, native provider routing
    let job = client
        .video()
        .start(
            VideoRequest::new(model.clone(), "A red balloon floats up")
                .start(MediaAsset::from_data_url("data:image/png;base64,AQID").unwrap())
                .end(MediaAsset::from_url("https://example.test/last.png"))
                .duration(std::time::Duration::from_secs(6))
                .aspect("16:9")
                .resolution("4k")
                .sound(false)
                .provider_options(opencode_ai::providers::openrouter::OpenRouterVideoOptions {
                    provider: Some(json!({ "only": ["seed"] })),
                    seed: Some(7),
                    ..Default::default()
                }),
        )
        .await
        .unwrap();
    assert_eq!(job.id, "gen-vid-1-abc");
    let b0: Value = serde_json::from_str(&t.calls()[0].body).unwrap();
    assert_eq!(b0["resolution"], "4K");
    assert_eq!(b0["frame_images"][0]["frame_type"], "first_frame");
    assert_eq!(b0["frame_images"][1]["frame_type"], "last_frame");

    // 2. Rejects inline video and inline audio references before sending
    let e_vid = client
        .video()
        .start(
            VideoRequest::new(model.clone(), "x")
                .reference(MediaAsset::from_bytes(vec![0, 0, 0], "video/mp4")),
        )
        .await
        .unwrap_err();
    assert!(matches!(e_vid.reason(), AiErrorReason::Unsupported { .. }));
    assert!(
        e_vid
            .message()
            .contains("only takes reference video as http(s) URLs")
    );

    let e_aud = client
        .video()
        .start(
            VideoRequest::new(model.clone(), "x")
                .reference(MediaAsset::from_bytes(vec![0x49, 0x44, 0x33], "audio/mpeg")),
        )
        .await
        .unwrap_err();
    assert!(matches!(e_aud.reason(), AiErrorReason::Unsupported { .. }));
    assert!(
        e_aud
            .message()
            .contains("only takes reference audio as http(s) URLs")
    );

    // 3. Same-origin download keeps scoped middleware + auth header; cross-origin drops both!
    let hooked = Arc::new(Mutex::new(Vec::<String>::new()));
    let h_ref = hooked.clone();
    let mw = middleware_fn(move |req, next| {
        h_ref.lock().unwrap().push(req.url.clone());
        async move { next.run(req).await }
    });
    let own = client
        .video()
        .result(&model, "gen-vid-1-abc")
        .middleware(mw.clone())
        .await
        .unwrap();
    assert_eq!(own.videos[0].expires_at, Some(1_794_633_487_000));
    assert_eq!(
        own.usage.as_ref().unwrap().cost.as_ref().unwrap().source,
        UsageCostSource::Provider
    );
    assert_eq!(
        client.media().bytes(&own.videos[0]).await.unwrap(),
        Bytes::from_static(&[1, 2, 3])
    );

    let other = client
        .video()
        .result(&model, "other")
        .middleware(mw)
        .await
        .unwrap();
    assert!(other.videos[0].download_headers().is_empty());
    assert!(other.videos[0].download_middlewares().is_empty());
    assert_eq!(
        client.media().bytes(&other.videos[0]).await.unwrap(),
        Bytes::from_static(&[1, 2, 3])
    );

    assert_eq!(
        *hooked.lock().unwrap(),
        vec![
            "https://openrouter.test/api/v1/videos/gen-vid-1-abc".to_owned(),
            own_url.to_owned(),
            "https://openrouter.test/api/v1/videos/other".to_owned(),
        ]
    );

    // 4. Content policy failure & unsupported cancel
    let e_pol = client.video().result(&model, "policy").await.unwrap_err();
    assert!(matches!(e_pol.reason(), AiErrorReason::ContentFilter));
    assert!(matches!(
        client
            .video()
            .cancel(&model, "gen-vid-1-abc")
            .await
            .unwrap_err()
            .reason(),
        AiErrorReason::Unsupported { .. }
    ));
}

// ===========================================================================
// 5. seedance-video.test.ts (Volcengine & BytePlus)
// ===========================================================================

#[tokio::test]
async fn seedance_video_volcengine_byteplus_draft_task_frames_cancel_and_errors() {
    let volc = volcengine::Volcengine::from_env()
        .api_key("test")
        .base_url("https://ark.test/api/v3")
        .video("doubao-seedance-2-0-260128");

    let t = ScriptedTransport::new(|req, nth| {
        if req.method == "POST" {
            json_resp(200, json!({ "id": "cgt-1" }))
        } else if req.method == "DELETE" {
            if nth == 6 {
                json_resp(200, json!({}))
            } else {
                json_resp(
                    400,
                    json!({ "error": { "code": "InvalidParameter", "message": "running" } }),
                )
            }
        } else if nth == 4 {
            json_resp(
                200,
                json!({
                    "id": "cgt-1",
                    "model": "doubao-seedance-2-0-260128",
                    "status": "succeeded",
                    "content": { "video_url": "https://ark-content.test/out.mp4" },
                    "usage": { "completion_tokens": 108900, "total_tokens": 108900 },
                    "updated_at": 1779348874,
                    "seed": 78674,
                    "resolution": "720p",
                    "ratio": "16:9",
                    "duration": 5,
                    "framespersecond": 24,
                    "service_tier": "default",
                    "generate_audio": true,
                    "draft": false
                }),
            )
        } else if nth == 5 {
            json_resp(
                200,
                json!({
                    "status": "succeeded",
                    "content": { "video_url": "https://ark-content.test/out.mov", "last_frame_url": "https://ark-content.test/l.jpg" },
                    "frames": 57,
                    "framespersecond": 24,
                    "output_format": "mov"
                }),
            )
        } else {
            json_resp(
                200,
                json!({
                    "status": "failed",
                    "error": { "code": "OutputVideoSensitiveContentDetected", "message": "The output video may be sensitive." }
                }),
            )
        }
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .clock(Arc::new(ManualClock::new()))
        .build()
        .unwrap();

    // 1. Frames + refs + asset:// URI + BytePlus host
    client
        .video()
        .start(
            VideoRequest::new(volc.clone(), "Match @Image1")
                .reference(MediaAsset::from_provider_ref("volcengine", "asset-123"))
                .reference(
                    MediaAsset::from_url("https://example.test/motion.mp4").media_type("video/mp4"),
                )
                .reference(
                    MediaAsset::from_url("https://example.test/voice.mp3").media_type("audio/mpeg"),
                )
                .aspect("auto"),
        )
        .await
        .unwrap();
    // 2. Empty prompt omitted + draft_task content item
    client
        .video()
        .start(
            VideoRequest::new(volc.clone(), "")
                .resolution("720p")
                .provider_options(opencode_ai::providers::volcengine::SeedanceVideoOptions {
                    draft_task: Some(json!({ "id": "cgt-draft" })),
                    ..Default::default()
                }),
        )
        .await
        .unwrap();
    // 3. BytePlus uses its own Ark host and provider ref namespace
    let bp = byteplus::BytePlus::from_env()
        .api_key("bp")
        .video("dreamina-seedance-2-0-260128");
    client
        .video()
        .start(
            VideoRequest::new(bp, "x").reference(MediaAsset::from_provider_ref("byteplus", "a1")),
        )
        .await
        .unwrap();

    let calls = t.calls();
    let b0: Value = serde_json::from_str(&calls[0].body).unwrap();
    assert_eq!(b0["ratio"], "adaptive");
    assert_eq!(b0["content"][1]["image_url"]["url"], "asset://asset-123");
    assert_eq!(b0["content"][2]["role"], "reference_video");
    assert_eq!(b0["content"][3]["role"], "reference_audio");
    assert_eq!(
        serde_json::from_str::<Value>(&calls[1].body).unwrap(),
        json!({ "model": "doubao-seedance-2-0-260128", "content": [{ "type": "draft_task", "draft_task": { "id": "cgt-draft" } }], "resolution": "720p" })
    );
    assert_eq!(
        calls[2].url,
        "https://ark.ap-southeast.bytepluses.com/api/v3/contents/generations/tasks"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&calls[2].body).unwrap()["content"][1]["image_url"]["url"],
        "asset://a1"
    );

    // Foreign provider ref rejected before network
    let foreign = client
        .video()
        .start(
            VideoRequest::new(volc.clone(), "x")
                .reference(MediaAsset::from_provider_ref("xai", "file_1")),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        foreign.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    assert!(foreign.message().contains("volcengine references"));

    // 4. Succeeded result with updated_at + 24h expiry, usage, and mov frames/fps derivation
    let res1 = client.video().result(&volc, "cgt-1").await.unwrap();
    assert_eq!(
        res1.videos[0].expires_at,
        Some((1779348874 + 24 * 60 * 60) * 1000)
    );
    assert_eq!(res1.usage.as_ref().unwrap().output_tokens, Some(108900));
    assert_eq!(res1.native.as_ref().unwrap()["volcengine"]["seed"], 78674);

    let res2 = client.video().result(&volc, "cgt-1").await.unwrap();
    assert_eq!(res2.videos[0].media_type, "video/quicktime");
    assert!(
        (res2.videos[0]
            .info
            .as_ref()
            .unwrap()
            .duration_seconds
            .unwrap()
            - 57.0 / 24.0)
            .abs()
            < 1e-9
    );
    assert_eq!(
        res2.native.as_ref().unwrap()["volcengine"]["lastFrameUrl"],
        "https://ark-content.test/l.jpg"
    );

    // 5. DELETE cancel + 400 refusal + SensitiveContentDetected -> ContentFilter
    client.video().cancel(&volc, "cgt-1").await.unwrap();
    let refused = client.video().cancel(&volc, "cgt-1").await.unwrap_err();
    assert!(matches!(
        refused.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    let sens = client.video().result(&volc, "cgt-1").await.unwrap_err();
    assert!(matches!(sens.reason(), AiErrorReason::ContentFilter));
}

// ===========================================================================
// 6. meta-video.test.ts
// ===========================================================================

#[tokio::test]
async fn meta_video_references_gateway_billing_and_failures() {
    let model = meta::Meta::from_env()
        .api_key("test")
        .base_url("https://meta.test/v1")
        .video("muse-video-2.0");

    let t = ScriptedTransport::new(|req, _| {
        if req.method == "POST" {
            // OpenCode's create answer carries only the id and status.
            json_resp(
                200,
                json!({ "type": "video", "id": "video_abc", "object": "video", "status": "queued" }),
            )
        } else if req.url.ends_with("/content") {
            bytes_resp(200, "video/mp4", &[1, 2, 3])
        } else if req.url.ends_with("/video_abc") {
            json_resp(
                200,
                json!({ "id": "video_abc", "status": "completed", "completed_at": 1797478488, "usage": { "cost": 0.32, "opencode": { "tier": "pay" }, "is_byok": false } }),
            )
        } else if req.url.ends_with("/metered") {
            json_resp(
                200,
                json!({ "id": "metered", "model": "muse-video-2.0", "status": "completed", "size": "720x1280", "seconds": "6", "usage": { "output_video_seconds": 6, "input_video_seconds": 5, "input_images": 0 } }),
            )
        } else {
            let code = req.url.rsplit('/').next().unwrap().to_owned();
            json_resp(
                200,
                json!({ "id": code, "status": "failed", "error": { "code": code, "message": "Nope", "retryable": false } }),
            )
        }
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();

    // 1. The start image leads the reference images; each kind goes in its own list.
    let job = client
        .video()
        .start(
            VideoRequest::new(model.clone(), "x")
                .start(MediaAsset::from_data_url("data:image/png;base64,AQID").unwrap())
                .reference(MediaAsset::from_url("https://example.test/bar.png"))
                .reference(
                    MediaAsset::from_provider_ref("meta", "file-img").media_type("image/png"),
                )
                .reference(
                    MediaAsset::from_url("https://example.test/motion.mp4").media_type("video/mp4"),
                )
                .reference(
                    MediaAsset::from_provider_ref("meta", "video_prev").media_type("video/mp4"),
                )
                .reference(
                    MediaAsset::from_url("https://example.test/voice.mp3").media_type("audio/mpeg"),
                )
                .duration(Duration::from_secs(6))
                .aspect("9:16")
                .resolution("720p")
                .provider_options(meta::MetaVideoOptions {
                    previous_video: Some(json!({ "video_id": "video_before" })),
                    safety_identifier: Some("user-1".into()),
                    ..Default::default()
                }),
        )
        .await
        .unwrap();
    assert_eq!(job.id, "video_abc");
    let calls = t.calls();
    assert_eq!(calls[0].url, "https://meta.test/v1/videos");
    assert_eq!(calls[0].headers["authorization"], "Bearer test");
    let body: Value = serde_json::from_str(&calls[0].body).unwrap();
    assert_eq!(
        body,
        json!({
            "model": "muse-video-2.0",
            "prompt": "x",
            "reference_images": [
                { "image_url": "data:image/png;base64,AQID" },
                { "image_url": "https://example.test/bar.png" },
                { "file_id": "file-img" },
            ],
            "reference_videos": [{ "video_url": "https://example.test/motion.mp4" }, { "video_id": "video_prev" }],
            "reference_audios": [{ "audio_url": "https://example.test/voice.mp3" }],
            "duration": 6,
            "ratio": "9:16",
            "resolution": "720p",
            "previous_video": { "video_id": "video_before" },
            "safety_identifier": "user-1",
        })
    );

    // 2. An end frame and a silent video are rejected before sending.
    for request in [
        VideoRequest::new(model.clone(), "x")
            .end(MediaAsset::from_url("https://example.test/last.png")),
        VideoRequest::new(model.clone(), "x").sound(false),
    ] {
        let err = client.video().start(request).await.unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::Unsupported { .. }));
    }
    assert_eq!(t.calls().len(), 1);

    // 3. The content path downloads with the API key; OpenCode's billing becomes the cost.
    let response = client.video().result(&model, "video_abc").await.unwrap();
    assert!(matches!(
        &response.videos[0].source,
        MediaSource::Url { url } if url == "https://meta.test/v1/videos/video_abc/content"
    ));
    assert_eq!(
        response.videos[0].expires_at,
        Some((1_797_478_488 + 30 * 24 * 60 * 60) * 1000)
    );
    let cost = response.usage.as_ref().unwrap().cost.as_ref().unwrap();
    assert!((cost.usd - 0.32).abs() < 1e-9);
    assert_eq!(cost.source, UsageCostSource::Provider);
    assert_eq!(
        client.media().bytes(&response.videos[0]).await.unwrap(),
        Bytes::from_static(&[1, 2, 3])
    );
    let download = t.calls().last().unwrap().clone();
    assert_eq!(
        download.url,
        "https://meta.test/v1/videos/video_abc/content"
    );
    assert_eq!(download.headers["authorization"], "Bearer test");

    // 4. Meta's metered seconds and the clip's size and length.
    let metered = client.video().result(&model, "metered").await.unwrap();
    let info = metered.videos[0].info.as_ref().unwrap();
    assert_eq!(
        (info.width, info.height, info.duration_seconds),
        (Some(720), Some(1280), Some(6.0))
    );
    let video = metered.usage.as_ref().unwrap().video.as_ref().unwrap();
    assert_eq!(video.input.as_ref().unwrap().seconds, Some(5.0));
    assert_eq!(video.output.as_ref().unwrap().seconds, Some(6.0));
    assert!(metered.usage.as_ref().unwrap().image.is_none());
    assert_eq!(metered.native.as_ref().unwrap()["meta"]["seconds"], 6);

    // 5. Failure codes map to their reasons.
    let policy = client
        .video()
        .result(&model, "content_policy_violation")
        .await
        .unwrap_err();
    assert!(matches!(policy.reason(), AiErrorReason::ContentFilter));
    assert_eq!(
        policy.message(),
        "Meta Video generation failed (content_policy_violation): Nope"
    );
    let invalid = client
        .video()
        .result(&model, "invalid_request")
        .await
        .unwrap_err();
    assert!(matches!(
        invalid.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    let busy = client
        .video()
        .result(&model, "service_overloaded")
        .await
        .unwrap_err();
    assert!(matches!(busy.reason(), AiErrorReason::Provider { .. }));
}
