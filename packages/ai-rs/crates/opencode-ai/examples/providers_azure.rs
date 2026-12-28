//! Azure OpenAI and Azure AI Foundry Chat Completions example.
//!
//! Run live with:
//! `AZURE_OPENAI_API_KEY=... cargo run --example providers_azure`
//! Run offline against TS cassettes with:
//! `cargo test --examples providers_azure`

#[cfg(feature = "azure")]
mod example {
    use opencode_ai::provider::ModelDefinition;
    use opencode_ai::providers::azure;
    use opencode_ai::{Client, TextRequest};

    pub async fn run_azure_chat(
        client: &Client,
        resource_name: &str,
    ) -> opencode_ai::Result<String> {
        // #region azure
        let provider = azure::Azure::resource(resource_name)
            .api_key(std::env::var("AZURE_OPENAI_API_KEY").unwrap_or_else(|_| "fixture".into()))
            .build()?;
        let model =
            provider.model_with("gpt-5.6-luna", ModelDefinition::api("chat-completions"))?;

        let answer = client
            .text(TextRequest::prompt(
                model,
                "Reply with exactly one word: hello",
            ))
            .await?;
        // #endregion
        Ok(answer)
    }

    pub async fn run_azure_foundry(
        client: &Client,
        resource_name: &str,
    ) -> opencode_ai::Result<String> {
        // #region azure-foundry
        let provider = azure::Azure::from_base_url(format!(
            "https://{resource_name}.services.ai.azure.com/models"
        ))
        .api_key(std::env::var("AZURE_OPENAI_API_KEY").unwrap_or_else(|_| "fixture".into()))
        .build()?;
        let model = provider.model_with("Kimi-K2.5", ModelDefinition::api("chat-completions"))?;

        let answer = client
            .text(TextRequest::prompt(
                model,
                "Reply with exactly one word: hello",
            ))
            .await?;
        // #endregion
        Ok(answer)
    }
}

#[cfg(all(feature = "azure", feature = "reqwest-transport"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let resource =
        std::env::var("AZURE_OPENAI_RESOURCE_NAME").unwrap_or_else(|_| "aiden-azury-group".into());
    println!("{}", example::run_azure_chat(&client, &resource).await?);
    println!("{}", example::run_azure_foundry(&client, &resource).await?);
    Ok(())
}

#[cfg(not(all(feature = "azure", feature = "reqwest-transport")))]
fn main() {}

#[cfg(all(test, feature = "azure"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    use super::example;

    #[tokio::test]
    async fn replays_azure_examples_against_ts_cassettes() {
        let t1 =
            CassetteTransport::load("azure/chat-streams-text", ReplayOptions::default()).unwrap();
        let c1 = Client::builder()
            .transport(Arc::new(t1.clone()))
            .build()
            .unwrap();
        let a1 = example::run_azure_chat(&c1, "aiden-azury-group")
            .await
            .unwrap();
        assert!(a1.to_ascii_lowercase().contains("hello"));
        t1.assert_exhausted();

        let t2 = CassetteTransport::load(
            "azure/chat-streams-text-from-a-foundry-models-url",
            ReplayOptions::default(),
        )
        .unwrap();
        let c2 = Client::builder()
            .transport(Arc::new(t2.clone()))
            .build()
            .unwrap();
        let a2 = example::run_azure_foundry(&c2, "aiden-azury-group")
            .await
            .unwrap();
        assert!(a2.to_ascii_lowercase().contains("hello"));
        t2.assert_exhausted();
    }
}
