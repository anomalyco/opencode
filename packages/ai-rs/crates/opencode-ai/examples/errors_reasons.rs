//! Matching typed `AiErrorReason` variants — mirrors `packages/ai/examples/errors/reasons.ts`.

use opencode_ai::providers::openai;
use opencode_ai::{AiError, AiErrorReason, Client, Result, TextRequest};

async fn run(client: &Client, provider: openai::OpenAi) -> Result<(String, (String, bool, bool))> {
    // #region reasons
    // Every failure is an `AiError`; shared diagnostics live once on `err` while `err.reason()` is minimal.
    let describe = |err: &AiError| match err.reason() {
        AiErrorReason::RateLimit { retry_after, .. } => {
            format!(
                "retry in {:?}",
                retry_after.unwrap_or(std::time::Duration::from_secs(1))
            )
        }
        AiErrorReason::InvalidRequest { .. } => {
            format!("rejected: {:?} {:?}", err.status(), err.code()) // e.g. Some(404) Some("model_not_found")
        }
        AiErrorReason::Authentication => {
            format!("bad credentials: {:?}", err.status()) // .status(), .code(), .retry_after(), .http(), .body()
        }
        other => format!("{other:?}"),
    };

    let unknown_model = match client
        .text(TextRequest::prompt(
            provider.model("gpt-does-not-exist"),
            "Hi",
        ))
        .await
    {
        Ok(text) => text,
        Err(err) => describe(&err),
    };
    let bad_key = match client
        .text(TextRequest::prompt(
            openai::OpenAi::from_env()
                .api_key("sk-invalid")
                .model("gpt-4.1-mini"),
            "Hi",
        ))
        .await
    {
        Ok(text) => (text, false, false),
        Err(err) => (
            describe(&err),
            err.is_retryable(),
            err.is_context_overflow(),
        ),
    };
    // #endregion
    Ok((unknown_model, bad_key))
}

#[tokio::main]
async fn main() -> Result<()> {
    let summary = run(&Client::default_http(), openai::OpenAi::from_env()).await?;
    println!("{summary:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_errors_reasons_example() {
        let transport =
            CassetteTransport::load("examples/errors/reasons", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let (unknown_model, (bad_key, retryable, overflow)) =
            super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
                .await
                .unwrap();
        assert!(unknown_model.starts_with("rejected:"));
        assert!(bad_key.contains("401"));
        assert!(!retryable);
        assert!(!overflow);
        transport.assert_exhausted();
    }
}
