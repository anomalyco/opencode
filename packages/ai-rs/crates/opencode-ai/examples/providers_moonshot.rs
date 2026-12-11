//! Moonshot Open Platform multi-API example (Chat, Messages, Responses).

#[cfg(feature = "moonshot")]
mod example {
    use opencode_ai::providers::moonshot;
    use opencode_ai::{Client, Request, Result, Secret};

    pub async fn run(client: &Client) -> Result<String> {
        // #region moonshot
        // Without `.api_key(...)`, Moonshot reads `MOONSHOT_API_KEY`, then `MOONSHOTAI_API_KEY`.
        // Default language API is Chat Completions; Messages and Responses are also served.
        let provider = moonshot::provider().api_key(Secret::new("fixture"));
        let chat = provider.model("kimi-k3");
        let _messages = moonshot::messages_model(&provider, "kimi-k3");
        let _responses = moonshot::responses_model(&provider, "kimi-k3");

        let answer = client
            .text(
                Request::prompt(
                    chat,
                    "What is 173 multiplied by 219? Reply with only the final integer.",
                )
                .native_entry("reasoningEffort", "low")
                .max_tokens(4096),
            )
            .await?;
        // #endregion
        Ok(answer)
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "moonshot"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    println!("{}", example::run(&client).await?);
    Ok(())
}

#[cfg(not(all(feature = "reqwest-transport", feature = "moonshot")))]
fn main() {}

#[cfg(all(test, feature = "moonshot"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_moonshot_k3_chat_cassette() {
        let transport = CassetteTransport::load(
            "moonshot-chat/k3-streams-text-with-low-effort",
            ReplayOptions::default(),
        )
        .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let answer = super::example::run(&client).await.unwrap();
        assert!(answer.replace(',', "").contains("37887"));
        transport.assert_exhausted();
    }
}
