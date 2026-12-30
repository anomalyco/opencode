//! In-place cassette replay conformance tests for all 5 video generation cassettes
//! in `packages/ai/test/fixtures/recordings/`.

use std::sync::Arc;

use opencode_ai::providers::{google, meta, minimax, openrouter, xai};
use opencode_ai::schema::events::UsageCostSource;
use opencode_ai::schema::media::detect_media_type;
use opencode_ai::{Client, MediaSource, VideoRequest};
use opencode_ai_replay::{CassetteTransport, InstantClock, ReplayOptions};

fn client_for(cassette: &str) -> (Client, CassetteTransport) {
    let transport =
        CassetteTransport::load(cassette, ReplayOptions::default()).expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .clock(Arc::new(InstantClock::new()))
        .build()
        .unwrap();
    (client, transport)
}

#[tokio::test]
async fn replays_google_interactions_video_generates_a_video() {
    let (client, transport) = client_for("google-interactions-video/generates-a-video");
    let model = google::Google::from_env()
        .api_key("fixture")
        .video("gemini-omni-1.2-flash");

    let job = client
        .video()
        .start(
            VideoRequest::new(
                model.clone(),
                "A single red balloon drifting slowly upward against a clear blue sky. No dialogue.",
            )
            .aspect("16:9")
            .resolution("360p")
            .duration(std::time::Duration::from_secs(3)),
        )
        .await
        .unwrap();

    let mut observed = Vec::new();
    loop {
        let status = client.video().status(&model, &job.id).await.unwrap();
        let done = status.is_terminal();
        observed.push(status);
        if done {
            break;
        }
    }
    assert!(observed.last().unwrap().is_completed());

    let response = client.video().result(&model, &job.id).await.unwrap();
    assert_eq!(response.videos.len(), 1);
    assert_eq!(response.videos[0].media_type, "video/mp4");
    assert!(
        !client
            .media()
            .bytes(&response.videos[0])
            .await
            .unwrap()
            .is_empty()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_minimax_video_generates_an_h3_video() {
    let (client, transport) = client_for("minimax-video/generates-an-h3-video");
    let model = minimax::MiniMax::from_env()
        .api_key("fixture")
        .video("MiniMax-H3-Lite");

    let job = client
        .video()
        .start(
            VideoRequest::new(
                model.clone(),
                "A single red balloon drifting slowly upward against a clear blue sky.",
            )
            .aspect("16:9")
            .resolution("480p")
            .duration(std::time::Duration::from_secs(4)),
        )
        .await
        .unwrap();

    let mut observed = Vec::new();
    loop {
        let status = client.video().status(&model, &job.id).await.unwrap();
        let done = status.is_terminal();
        observed.push(status);
        if done {
            break;
        }
    }
    assert!(observed.last().unwrap().is_completed());

    let response = client.video().result(&model, &job.id).await.unwrap();
    assert_eq!(response.videos.len(), 1);
    assert!(matches!(response.videos[0].source, MediaSource::Url { .. }));
    assert_eq!(
        response.videos[0]
            .info
            .as_ref()
            .and_then(|i| i.duration_seconds),
        Some(4.0)
    );
    let usage = response.usage.as_ref().unwrap();
    assert_eq!(usage.input_tokens, Some(0));
    assert_eq!(usage.output_tokens, Some(41664));
    assert_eq!(usage.total_tokens, Some(41664));
    let v_out = usage.video.as_ref().unwrap().output.as_ref().unwrap();
    assert_eq!(v_out.seconds, Some(4.0));
    assert_eq!(v_out.tokens, Some(41664));
    let mm = &response.native.as_ref().unwrap()["minimax"];
    assert_eq!(mm["model"], "MiniMax-H3-Lite");
    assert_eq!(mm["resolution"], "480P");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openrouter_video_generates_a_video() {
    let (client, transport) = client_for("openrouter-video/generates-a-video");
    let model = openrouter::OpenRouter::from_env()
        .api_key("fixture")
        .video("x-ai/grok-imagine-video-1.5-lite");

    let job = client
        .video()
        .start(
            VideoRequest::new(
                model.clone(),
                "A single red balloon drifting slowly upward against a clear blue sky.",
            )
            .aspect("16:9")
            .resolution("480p")
            .duration(std::time::Duration::from_secs(1)),
        )
        .await
        .unwrap();

    let mut observed = Vec::new();
    loop {
        let status = client.video().status(&model, &job.id).await.unwrap();
        let done = status.is_terminal();
        observed.push(status);
        if done {
            break;
        }
    }
    assert!(observed.iter().all(|s| s.progress().is_none()));
    assert!(observed.last().unwrap().is_completed());

    let response = client.video().result(&model, &job.id).await.unwrap();
    assert_eq!(response.videos.len(), 1);
    assert!(matches!(response.videos[0].source, MediaSource::Url { .. }));
    assert!(response.videos[0].expires_at.unwrap_or(0) > 1_767_225_600_000);
    let cost = response
        .usage
        .as_ref()
        .and_then(|u| u.cost.as_ref())
        .unwrap();
    assert!((cost.usd - 0.02).abs() < 1e-9);
    assert_eq!(cost.source, UsageCostSource::Provider);

    // Authenticated download attaches Bearer header for OpenRouter's content URL.
    let bytes = client.media().bytes(&response.videos[0]).await.unwrap();
    assert_eq!(detect_media_type(&bytes), Some("video/mp4"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_xai_video_generates_a_video() {
    let (client, transport) = client_for("xai-video/generates-a-video");
    let model = xai::Xai::from_env()
        .api_key("fixture")
        .video("grok-imagine-video-1.5");

    let job = client
        .video()
        .start(
            VideoRequest::new(
                model.clone(),
                "A single red balloon drifting slowly upward against a clear blue sky.",
            )
            .aspect("16:9")
            .resolution("480p")
            .duration(std::time::Duration::from_secs(2)),
        )
        .await
        .unwrap();

    let mut progress = Vec::new();
    let last_completed;
    loop {
        let status = client.video().status(&model, &job.id).await.unwrap();
        if let Some(p) = status.progress() {
            progress.push(p);
        } else if status.is_terminal() {
            last_completed = status.is_completed();
            break;
        }
    }
    assert!(!progress.is_empty());
    assert!(progress.iter().all(|p| (0.0..=1.0).contains(p)));
    let mut sorted = progress.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(progress, sorted);
    assert!(last_completed);

    let response = client.video().result(&model, &job.id).await.unwrap();
    assert_eq!(response.videos.len(), 1);
    assert!(matches!(response.videos[0].source, MediaSource::Url { .. }));
    assert_eq!(
        response.videos[0]
            .info
            .as_ref()
            .and_then(|i| i.duration_seconds),
        Some(2.0)
    );
    let cost = response
        .usage
        .as_ref()
        .and_then(|u| u.cost.as_ref())
        .unwrap();
    assert!((cost.usd - 0.16).abs() < 1e-9);
    assert!(
        !client
            .media()
            .bytes(&response.videos[0])
            .await
            .unwrap()
            .is_empty()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_meta_video_generates_a_video() {
    let (client, transport) = client_for("meta-video/generates-a-video");
    let model = meta::Meta::from_env()
        .api_key("fixture")
        .video("muse-video-2.0");

    let job = client
        .video()
        .start(
            VideoRequest::new(
                model.clone(),
                "A single red balloon drifting slowly upward against a clear blue sky. No dialogue.",
            )
            .aspect("16:9")
            .duration(std::time::Duration::from_secs(4)),
        )
        .await
        .unwrap();

    loop {
        let status = client.video().status(&model, &job.id).await.unwrap();
        if status.is_terminal() {
            assert!(status.is_completed());
            break;
        }
    }

    let response = client.video().result(&model, &job.id).await.unwrap();
    assert_eq!(response.videos.len(), 1);
    assert!(matches!(response.videos[0].source, MediaSource::Url { .. }));
    let info = response.videos[0].info.as_ref().unwrap();
    assert_eq!(
        (info.width, info.height, info.duration_seconds),
        (Some(1280), Some(720), Some(4.0))
    );
    let output = response
        .usage
        .as_ref()
        .and_then(|u| u.video.as_ref())
        .and_then(|v| v.output.as_ref())
        .unwrap();
    assert_eq!(output.seconds, Some(4.0));

    // The content endpoint only downloads with the API key, which the result attaches to the asset.
    let bytes = client.media().bytes(&response.videos[0]).await.unwrap();
    assert_eq!(detect_media_type(&bytes), Some("video/mp4"));
    transport.assert_exhausted();
}
