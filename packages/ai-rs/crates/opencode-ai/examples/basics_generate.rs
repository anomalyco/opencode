use opencode_ai::providers::openai;
use opencode_ai::{Client, FinishReason, Result, TextRequest};

async fn run(
    client: &Client,
    provider: openai::OpenAi,
) -> Result<(String, Option<u64>, FinishReason)> {
    // #region generate
    let response = client
        .generate(
            TextRequest::prompt(
                provider.model("gpt-4.1-mini"),
                "Say hello in one short sentence.",
            )
            .system("You are concise.")
            .max_tokens(40)
            .temperature(0.0),
        )
        .await?;

    let text = response.message.text(); // also response.message.reasoning() and response.message.tool_calls()
    let tokens = response.usage.as_ref().and_then(|u| u.total_tokens);
    let reason = response.finish.reason; // Stop, Length, ToolCalls, ContentFilter, Error or Unknown
    // #endregion
    Ok((text, tokens, reason))
}

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let (text, tokens, reason) = run(&client, openai::OpenAi::from_env()).await?;
    println!("text={text} tokens={tokens:?} reason={reason:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::providers::openai;
    use opencode_ai::{Client, FinishReason};
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_basics_generate_example() {
        let transport =
            CassetteTransport::load("examples/basics/generate", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let (text, tokens, reason) =
            super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
                .await
                .unwrap();
        assert!(!text.is_empty());
        assert!(tokens.unwrap_or(0) > 0);
        assert_eq!(reason, FinishReason::Stop);
        transport.assert_exhausted();
    }
}
