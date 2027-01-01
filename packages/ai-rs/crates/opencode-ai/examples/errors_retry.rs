//! Retry loop driven by `AiError::is_retryable` and `retry_after` — mirrors `packages/ai/examples/errors/retry.ts`.

use std::future::IntoFuture;
use std::time::Duration;

use opencode_ai::providers::openai;
use opencode_ai::{Client, Result, TextRequest};

async fn with_retries<T, F, Fut>(attempts: usize, mut send: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: IntoFuture<Output = Result<T>>,
{
    let mut remaining = attempts;
    loop {
        match send().await {
            Ok(value) => return Ok(value),
            Err(err) if remaining <= 1 || !err.is_retryable() => return Err(err),
            Err(err) => {
                remaining -= 1;
                tokio::time::sleep(err.retry_after().unwrap_or(Duration::from_secs(1))).await;
            }
        }
    }
}

async fn run(client: &Client, provider: openai::OpenAi) -> Result<String> {
    // #region retry
    // Retry what the provider says may succeed when sent again, after the delay it asked for.
    let answer = with_retries(3, || {
        client.text(TextRequest::prompt(
            provider.model("gpt-4.1-mini"),
            "Say ok.",
        ))
    })
    .await?;
    // #endregion
    Ok(answer)
}

#[tokio::main]
async fn main() -> Result<()> {
    let answer = run(&Client::default_http(), openai::OpenAi::from_env()).await?;
    println!("{answer}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_errors_retry_example() {
        let transport = CassetteTransport::load("examples/errors/retry", ReplayOptions::default())
            .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let answer = super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert!(!answer.is_empty());
        transport.assert_exhausted();
    }
}
