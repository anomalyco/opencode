//! MiniMax multi-API provider example (Messages, Chat, Responses).

#[cfg(feature = "minimax")]
mod example {
    use opencode_ai::providers::anthropic::{AnthropicOptions, AnthropicThinking};
    use opencode_ai::providers::minimax;
    use opencode_ai::{Client, Request, Result, Secret};

    pub async fn run(client: &Client) -> Result<String> {
        // #region minimax
        // Without `.api_key(...)`, MiniMax reads `MINIMAX_API_KEY`.
        // Default language API is Messages; Chat Completions and Responses are also served.
        let provider = minimax::MiniMax::from_env().api_key(Secret::new("fixture"));
        let messages = provider.model("MiniMax-M3");
        let _chat = provider.chat("MiniMax-M3");
        let _responses = provider.responses("MiniMax-M3");

        let answer = client
            .text(
                Request::prompt(
                    messages,
                    "What is 173 multiplied by 219? Reply with only the final integer.",
                )
                .provider_options(AnthropicOptions::new().thinking(AnthropicThinking::adaptive()))
                .max_tokens(1536),
            )
            .await?;
        // #endregion
        Ok(answer)
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "minimax"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    println!("{}", example::run(&client).await?);
    Ok(())
}

#[cfg(not(all(feature = "reqwest-transport", feature = "minimax")))]
fn main() {}

#[cfg(all(test, feature = "minimax"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_minimax_messages_adaptive_thinking_cassette() {
        let transport = CassetteTransport::load(
            "minimax-messages/m3-streams-adaptive-thinking",
            ReplayOptions::default(),
        )
        .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let answer = super::example::run(&client).await.unwrap();
        assert_eq!(answer.replace(',', "").trim(), "37887");
        transport.assert_exhausted();
    }
}
