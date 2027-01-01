//! Finish outcomes as data — mirrors `packages/ai/examples/basics/outcomes.ts`.

use opencode_ai::providers::openai;
use opencode_ai::{Client, FinishDetails, FinishReason, Result, TextRequest};

async fn run(client: &Client, provider: openai::OpenAi) -> Result<FinishDetails> {
    // #region outcomes
    // `generate`, `stream` and `agent_loop` report how the model stopped as data.
    // This answer runs out of tokens.
    let response = client
        .generate(
            TextRequest::prompt(
                provider.model("gpt-4.1-mini"),
                "Write a long poem about the sea.",
            )
            .max_tokens(16),
        )
        .await?;
    if response.finish.reason == FinishReason::Length {
        println!(
            "cut off after {:?} tokens",
            response.usage.as_ref().and_then(|u| u.output_tokens)
        );
    }
    // #endregion
    Ok(response.finish)
}

#[tokio::main]
async fn main() -> Result<()> {
    let finish = run(&Client::default_http(), openai::OpenAi::from_env()).await?;
    println!("{finish:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::providers::openai;
    use opencode_ai::{Client, FinishReason};
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_basics_outcomes_example() {
        let transport =
            CassetteTransport::load("examples/basics/outcomes", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let finish = super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert_eq!(finish.reason, FinishReason::Length);
        transport.assert_exhausted();
    }
}
