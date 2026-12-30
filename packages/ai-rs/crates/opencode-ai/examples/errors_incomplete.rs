//! Incomplete answers & partial text on `ai::text` — mirrors `packages/ai/examples/errors/incomplete.ts`.

use opencode_ai::providers::openai;
use opencode_ai::{AiErrorReason, Client, FinishReason, Result, TextRequest};

async fn run(client: &Client, provider: openai::OpenAi) -> Result<Option<String>> {
    // #region incomplete
    // `text` returns only complete answers. Any other finish fails with `AiErrorReason::Incomplete`,
    // whose `finish` says why, and `error.partial()` holds what arrived.
    let partial = match client
        .text(
            TextRequest::prompt(
                provider.model("gpt-4.1-mini"),
                "Write a long poem about the sea.",
            )
            .max_tokens(16),
        )
        .await
    {
        Ok(text) => Some(text),
        Err(err) => match err.reason() {
            AiErrorReason::Incomplete { finish, .. } if finish.reason == FinishReason::Length => {
                err.partial().map(|p| p.text.clone())
            }
            _ => return Err(err),
        },
    };
    // #endregion
    Ok(partial)
}

#[tokio::main]
async fn main() -> Result<()> {
    let partial = run(&Client::default_http(), openai::OpenAi::from_env()).await?;
    println!("{partial:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_errors_incomplete_example() {
        let transport =
            CassetteTransport::load("examples/errors/incomplete", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let partial = super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert!(partial.as_deref().is_some_and(|s| !s.is_empty()));
        transport.assert_exhausted();
    }
}
