//! Manage a video job explicitly with `start`, `status`, `result`, and `cancel`.
//!
//! Mirrors `packages/ai/examples/media/video-jobs.ts`.

#[cfg(feature = "video")]
mod example {
    use std::time::Duration;

    use opencode_ai::{AiErrorReason, Client, Result, VideoRequest, providers::xai};

    pub async fn run(client: &Client, api_key: Option<&str>) -> Result<usize> {
        let mut provider = xai::Xai::from_env();
        if let Some(key) = api_key {
            provider = provider.api_key(key);
        }
        // #region video-jobs
        let model = provider.video("grok-imagine-video-1.5");
        let job = client
            .video()
            .start(
                VideoRequest::new(
                    model.clone(),
                    "A single red balloon drifting slowly upward against a clear blue sky.",
                )
                .aspect("16:9")
                .resolution("480p")
                .duration(Duration::from_secs(2)),
            )
            .await?;
        // Store job.id with the provider and model ID; reading it back after a restart is the same call.

        let status = client.video().status(&model, &job.id).await?;
        if !status.is_completed() {
            // xAI cancels via DELETE /videos/{id}; providers without a cancel endpoint fail with Unsupported.
            if let Err(err) = client.video().cancel(&model, &job.id).await
                && !matches!(err.reason(), AiErrorReason::Unsupported { .. })
            {
                return Err(err);
            }
            return Ok(0);
        }
        let response = client.video().result(&model, &job.id).await?;
        let bytes = client.media().bytes(&response.videos[0]).await?;
        // #endregion
        Ok(bytes.len())
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "video"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let size = example::run(&client, None).await?;
    println!("bytes={size}");
    Ok(())
}

#[cfg(not(all(feature = "reqwest-transport", feature = "video")))]
fn main() {}

#[cfg(all(test, feature = "video"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, InstantClock, ReplayOptions};

    #[tokio::test]
    async fn replays_example_media_video_jobs() {
        let transport =
            CassetteTransport::load("examples/media/video-jobs", ReplayOptions::default()).unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .clock(Arc::new(InstantClock::new()))
            .build()
            .unwrap();
        let size = super::example::run(&client, Some("fixture")).await.unwrap();
        assert!(size > 0);
        transport.assert_exhausted();
    }
}
