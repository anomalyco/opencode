//! Generate and chain-edit images through Google's background Interactions API.
//!
//! Mirrors `packages/ai/examples/media/google-interactions-image.ts`.

#[cfg(feature = "image")]
mod example {
    use std::time::Duration;

    use opencode_ai::providers::google::{self, GoogleInteractionsImageOptions};
    use opencode_ai::{Client, ImageRequest, PollConfig, Result};
    use serde_json::json;

    pub async fn run(client: &Client, api_key: Option<&str>) -> Result<(String, usize)> {
        let mut provider = google::Google::from_env();
        if let Some(key) = api_key {
            provider = provider.api_key(key);
        }
        // #region google-interactions-image
        let model = provider.interactions_image("gemini-nano-banana-3");

        // Runs in background mode and polls automatically, so long 4K/8K or multi-layer generations
        // never hit HTTP header timeouts.
        let poll = PollConfig::new()
            .interval(Duration::from_secs(5))
            .timeout(Duration::from_secs(10 * 60));
        let first = client
            .image()
            .generate(
                ImageRequest::new(
                    model.clone(),
                    "A simple flat blue lighthouse centered on a plain white background.",
                )
                .aspect("1:1")
                .resolution("1K")
                .provider_options(GoogleInteractionsImageOptions {
                    response_format: Some(json!({ "mime_type": "image/jpeg" })),
                    generation_config: Some(json!({ "thinking_level": "minimal" })),
                    ..Default::default()
                }),
            )
            .poll(poll)
            .await?;

        let interaction_id = first
            .native
            .as_ref()
            .and_then(|m| m.get("google"))
            .and_then(|g| g.get("interactionId"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();

        // Chain a stateful follow-up edit without re-uploading the generated image.
        let edited = client
            .image()
            .generate(
                ImageRequest::new(model, "Add a bright yellow sun in the top right corner.")
                    .aspect("1:1")
                    .resolution("1K")
                    .provider_options(GoogleInteractionsImageOptions {
                        previous_interaction_id: Some(interaction_id),
                        response_format: Some(json!({ "mime_type": "image/jpeg" })),
                        generation_config: Some(json!({ "thinking_level": "minimal" })),
                        ..Default::default()
                    }),
            )
            .poll(poll)
            .await?;
        let bytes = client.media().bytes(&edited.images[0]).await?;
        // #endregion
        Ok((edited.images[0].media_type.clone(), bytes.len()))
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
    use opencode_ai_replay::{CassetteTransport, InstantClock, ReplayOptions};

    #[tokio::test]
    async fn replays_example_media_google_interactions_image() {
        let transport = CassetteTransport::load(
            "examples/media/google-interactions-image",
            ReplayOptions::default(),
        )
        .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .clock(Arc::new(InstantClock::new()))
            .build()
            .unwrap();
        let (media_type, size) = super::example::run(&client, Some("fixture")).await.unwrap();
        assert_eq!(media_type, "image/jpeg");
        assert!(size > 0);
        transport.assert_exhausted();
    }
}
