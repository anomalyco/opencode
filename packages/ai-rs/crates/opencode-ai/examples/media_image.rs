//! Generate an image and read its bytes.
//!
//! Mirrors `packages/ai/examples/media/image.ts`.

#[cfg(feature = "image")]
mod example {
    use opencode_ai::providers::openai::{self, OpenAiImageOptions};
    use opencode_ai::{Client, ImageRequest, Result};

    pub async fn run(client: &Client, api_key: Option<&str>) -> Result<(String, usize)> {
        let mut provider = openai::OpenAi::from_env();
        if let Some(key) = api_key {
            provider = provider.api_key(key);
        }
        // #region image
        let response = client
            .image()
            .generate(
                ImageRequest::new(
                    provider.image("gpt-image-2"),
                    "A small red lighthouse on a rock, flat illustration",
                )
                .aspect("1:1")
                .resolution("1K")
                .native(
                    OpenAiImageOptions::default()
                        .quality("low")
                        .output_format("jpeg")
                        .output_compression(30),
                ),
            )
            .await?;
        let image = &response.images[0]; // a MediaAsset with owned bytes or a provider URL
        let bytes = client.media().bytes(image).await?; // also client.media().write, base64, data_url, chunks (or image.write(client, ...))
        // #endregion
        Ok((image.media_type.clone(), bytes.len()))
    }

    #[expect(dead_code)]
    async fn docs_example(client: &Client, provider: &openai::OpenAi) -> Result<()> {
        // #region docs
        let response = client
            .image()
            .generate(
                ImageRequest::new(
                    provider.image("gpt-image-2.6-sunburst"),
                    "A small red lighthouse on a rock, flat illustration",
                )
                .aspect("1:1")
                .resolution("1K")
                .native(
                    OpenAiImageOptions::default()
                        .quality("low")
                        .output_format("jpeg")
                        .output_compression(30),
                ),
            )
            .await?;
        let image = &response.images[0]; // a MediaAsset with owned bytes or a provider URL
        let bytes = client.media().bytes(image).await?; // also client.media().write, base64, data_url, chunks (or image.write(client, ...))
        // #endregion
        let _ = bytes;
        Ok(())
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "image"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let (media_type, size) = example::run(&client, None).await?;
    println!("media_type={media_type} size={size}");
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
    async fn replays_example_media_image() {
        let transport =
            CassetteTransport::load("examples/media/image", ReplayOptions::default()).unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let (media_type, size) = super::example::run(&client, Some("fixture")).await.unwrap();
        assert_eq!(media_type, "image/jpeg");
        assert!(size > 0);
        transport.assert_exhausted();
    }
}
