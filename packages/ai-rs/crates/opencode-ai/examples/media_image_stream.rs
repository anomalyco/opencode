//! Stream image previews before the final image.
//!
//! Mirrors `packages/ai/examples/media/image-stream.ts`.

#[cfg(feature = "image")]
mod example {
    use futures_util::StreamExt;
    use opencode_ai::providers::openai::{self, OpenAiImageOptions};
    use opencode_ai::{Client, ImageRequest, Result};

    pub async fn run(client: &Client, api_key: Option<&str>) -> Result<Vec<&'static str>> {
        let mut provider = openai::OpenAi::from_env();
        if let Some(key) = api_key {
            provider = provider.api_key(key);
        }
        // #region image-stream
        // OpenAI's GPT image models stream previews before the final image.
        let mut kinds = Vec::new();
        let mut stream = client
            .image()
            .stream(
                ImageRequest::new(
                    provider.image("gpt-image-2"),
                    "A paper boat on a pond, flat illustration",
                )
                .provider_options(
                    OpenAiImageOptions::default()
                        .quality("low")
                        .partial_images(1)
                        .output_format("jpeg")
                        .output_compression(30),
                ),
            )
            .await?;
        while let Some(event) = stream.next().await {
            kinds.push(event?.event_type()); // "image-partial", then "image", then "finish"
        }
        // #endregion
        Ok(kinds)
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "image"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let kinds = example::run(&client, None).await?;
    println!("{kinds:?}");
    Ok(())
}

#[cfg(not(all(feature = "reqwest-transport", feature = "image")))]
fn main() {}

#[cfg(all(test, feature = "image"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_example_media_image_stream() {
        let transport =
            CassetteTransport::load("examples/media/image-stream", ReplayOptions::default())
                .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let kinds = super::example::run(&client, Some("fixture")).await.unwrap();
        assert!(kinds.contains(&"image"));
        assert_eq!(kinds.last().copied(), Some("finish"));
        transport.assert_exhausted();
    }
}
