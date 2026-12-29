//! Google Vertex AI provider example (Express Mode, OAuth/ADC, and multi-API registration).
//!
//! Mirrors `packages/ai/examples/providers/catalog.ts` for Google Vertex AI and Google wire APIs.

#[cfg(feature = "google-vertex")]
use opencode_ai::apis;
#[cfg(feature = "google-vertex")]
use opencode_ai::provider::ModelDefinition;
#[cfg(feature = "google-vertex")]
use opencode_ai::providers::google_vertex;
#[cfg(feature = "google-vertex")]
use opencode_ai::{AuthSource, Client, Provider, Result, TextRequest};

#[cfg(feature = "google-vertex")]
pub async fn run_vertex(client: &Client) -> Result<(String, Vec<String>)> {
    // #region catalog
    let vertex = google_vertex::GoogleVertex::builder()
        .project("my-project")
        .location("global")
        .build();
    let catalog_models = [
        vertex.gemini("gemini-3.5-flash")?,
        vertex.interactions("gemini-3.8-flash")?,
        vertex.chat("deepseek-ai/deepseek-v3.2-maas")?,
        vertex.responses("xai/grok-4.20-reasoning")?,
        vertex.messages("claude-sonnet-4-6")?,
        vertex.mistral("mistral-large-2411")?,
    ];

    let custom_host = Provider::builder("my-host")
        .base_url("https://llm.example.com/v1")
        .auth(AuthSource::bearer_env(["MY_HOST_API_KEY"]))
        .api(apis::gemini())
        .api(apis::google_interactions())
        .build()?;
    let served = [
        custom_host.try_model("gemini-3.5-flash")?,
        custom_host.try_model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))?,
    ];

    let descriptions: Vec<String> = catalog_models
        .iter()
        .chain(served.iter())
        .map(|m| format!("{}/{} {}", m.provider(), m.id(), m.api().name()))
        .collect();

    let express = google_vertex::GoogleVertex::builder()
        .api_key("fixture")
        .build()
        .gemini("gemini-3.5-flash")?;
    let text = client
        .text(TextRequest::prompt(
            express,
            "Reply with exactly one word: hello",
        ))
        .await?;
    // #endregion
    Ok((text, descriptions))
}

#[cfg(all(feature = "google-vertex", feature = "reqwest-transport"))]
#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let model = google_vertex::GoogleVertex::builder()
        .location("global")
        .build()
        .model("gemini-3.5-flash")?;
    let answer = client
        .text(TextRequest::prompt(
            model,
            "Reply with the single word: ready.",
        ))
        .await?;
    println!("{answer}");
    Ok(())
}

#[cfg(not(all(feature = "google-vertex", feature = "reqwest-transport")))]
fn main() {}

#[cfg(all(test, feature = "google-vertex"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn runs_google_vertex_example_against_cassette() {
        let transport =
            CassetteTransport::load("google-vertex/streams-text", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let (text, descriptions) = super::run_vertex(&client).await.unwrap();
        assert!(text.to_ascii_lowercase().contains("hello"), "got {text:?}");
        assert_eq!(descriptions.len(), 8);
        assert_eq!(
            descriptions[0],
            "google-vertex/gemini-3.5-flash generate-content"
        );
        transport.assert_exhausted();
    }
}
