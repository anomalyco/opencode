//! Generate a video (submit, poll, and materialize the expiring URL).
//!
//! Mirrors `packages/ai/examples/media/video.ts`.

#[cfg(feature = "video")]
mod example {
    use std::time::Duration;

    use opencode_ai::{
        AwaitOptions, Client, MediaSource, PollConfig, Result, VideoRequest, providers::videos,
    };

    pub async fn run(client: &Client, api_key: Option<&str>) -> Result<(String, &'static str)> {
        let mut provider = videos::xai();
        if let Some(key) = api_key {
            provider = provider.api_key(key);
        }
        // #region video
        let model = provider.video("grok-imagine-video-1.5");

        // Submits the job, polls it every 5 seconds and returns the videos.
        let response = client
            .video()
            .generate_with(
                VideoRequest::new(
                    model,
                    "A single red balloon drifting slowly upward against a clear blue sky.",
                )
                .aspect("16:9")
                .resolution("480p")
                .duration(2.0),
                AwaitOptions::new().poll(
                    PollConfig::new()
                        .interval(Duration::from_secs(5))
                        .timeout(Duration::from_secs(10 * 60)),
                ),
                Default::default(),
            )
            .await?;
        // Finished videos are usually URLs that expire: download them with write, chunks or materialize.
        let video = client.materialize(&response.videos[0]).await?;
        // #endregion
        let source = match video.source {
            MediaSource::Bytes { .. } => "bytes",
            MediaSource::Base64 { .. } => "base64",
            MediaSource::Url { .. } => "url",
            MediaSource::Ref { .. } => "ref",
        };
        Ok((video.media_type, source))
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "video"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let (media_type, source) = example::run(&client, None).await?;
    println!("media_type={media_type} source={source}");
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
    async fn replays_example_media_video() {
        let transport =
            CassetteTransport::load("examples/media/video", ReplayOptions::default()).unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .clock(Arc::new(InstantClock::new()))
            .build()
            .unwrap();
        let (media_type, source) = super::example::run(&client, Some("fixture")).await.unwrap();
        assert_eq!(media_type, "video/mp4");
        assert_eq!(source, "bytes");
        transport.assert_exhausted();
    }
}
