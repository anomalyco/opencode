//! Google AI Studio provider example (Gemini GenerateContent + Google Interactions).
//!
//! Mirrors `packages/ai/examples/providers/built-in.ts` for Google models.

#[cfg(feature = "google")]
use opencode_ai::provider::ModelDefinition;
#[cfg(feature = "google")]
use opencode_ai::providers::google;
#[cfg(feature = "google")]
use opencode_ai::{Client, Result, TextRequest};

#[cfg(feature = "google")]
pub async fn run_interactions(client: &Client) -> Result<String> {
    // #region providers
    let provider = google::Google::from_env().api_key("fixture");
    let _gemini = provider.model("gemini-2.5-flash");
    let interactions =
        provider.model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))?;

    let req = TextRequest::prompt(interactions, "Reply with exactly one word: hello")
        .max_tokens(2048)
        .native(google::GoogleInteractionsOptions::default().thinking_level("low"));
    client.text(req).await
    // #endregion
}

#[cfg(all(feature = "google", feature = "reqwest-transport"))]
#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let provider = google::Google::from_env();
    let gemini = provider.model("gemini-2.5-flash");
    let answer = client
        .text(TextRequest::prompt(
            gemini,
            "Reply with the single word: ready.",
        ))
        .await?;
    println!("{answer}");
    Ok(())
}

#[cfg(not(all(feature = "google", feature = "reqwest-transport")))]
fn main() {}

#[cfg(all(test, feature = "google"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn runs_google_example_against_cassette() {
        let transport = CassetteTransport::load(
            "google-interactions/streams-text-and-reports-usage",
            ReplayOptions::default(),
        )
        .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let text = super::run_interactions(&client).await.unwrap();
        assert_eq!(text.trim().to_ascii_lowercase(), "hello");
        transport.assert_exhausted();
    }
}
