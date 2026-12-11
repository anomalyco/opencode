//! Stream progress updates, then each video and finish.
//!
//! Mirrors `packages/ai/examples/media/video-stream.ts`.

#[cfg(feature = "video")]
mod example {
    use std::time::Duration;

    use futures_util::StreamExt;
    use opencode_ai::{
        AwaitOptions, Client, PollConfig, Result, VideoEvent, VideoRequest, providers::videos,
    };

    pub async fn run(client: &Client, api_key: Option<&str>) -> Result<Vec<&'static str>> {
        let mut provider = videos::xai();
        if let Some(key) = api_key {
            provider = provider.api_key(key);
        }
        // #region video-stream
        // Progress while the job runs, then one `video` event per video and `finish`.
        let mut events = Vec::new();
        let mut stream = client
            .video()
            .stream_with(
                VideoRequest::new(
                    provider.video("grok-imagine-video-1.5"),
                    "A single red balloon drifting slowly upward against a clear blue sky.",
                )
                .aspect("16:9")
                .resolution("480p")
                .duration(2.0),
                AwaitOptions::new().poll(PollConfig::new().interval(Duration::from_secs(5))),
                Default::default(),
            )
            .await?;
        while let Some(item) = stream.next().await {
            let event = item?;
            if let VideoEvent::GenerationProgress(ref p) = event {
                let _ = p.progress;
            }
            events.push(event.event_type());
        }
        // #endregion
        Ok(events)
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "video"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let events = example::run(&client, None).await?;
    println!("{events:?}");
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
    async fn replays_example_media_video_stream() {
        let transport =
            CassetteTransport::load("examples/media/video-stream", ReplayOptions::default())
                .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .clock(Arc::new(InstantClock::new()))
            .build()
            .unwrap();
        let events = super::example::run(&client, Some("fixture")).await.unwrap();
        assert_eq!(events, vec!["video", "finish"]);
        transport.assert_exhausted();
    }
}
