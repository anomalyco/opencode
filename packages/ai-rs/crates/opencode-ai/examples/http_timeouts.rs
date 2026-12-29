//! Model-level and per-request HTTP timeouts — mirrors `packages/ai/examples/http/timeouts.ts`.

use std::time::Duration;

use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::openai;
use opencode_ai::{Client, HttpOptions, Result, TextRequest, Timeout, TimeoutOptions};

async fn run(client: &Client, provider: openai::OpenAi) -> Result<[String; 2]> {
    // #region timeouts
    // A model default: no more than 10 seconds to the response headers.
    let model = provider.model_with(
        "gpt-4.1-mini",
        ModelDefinition::default().http(HttpOptions::default().timeout(TimeoutOptions {
            headers: Some(Timeout::Duration(Duration::from_secs(10))),
            ..Default::default()
        })),
    )?;

    // A request's own limit: the whole call, or per phase. `Timeout::Disabled` turns a limit off.
    let quick =
        client
            .text(TextRequest::prompt(model.clone(), "Say one.").http(
                HttpOptions::default().timeout(TimeoutOptions::total(Duration::from_secs(30))),
            ))
            .await?;
    let phased = client
        .text(
            TextRequest::prompt(model, "Say two.").http(HttpOptions::default().timeout(
                TimeoutOptions {
                    total: Some(Timeout::Duration(Duration::from_secs(60))),
                    headers: Some(Timeout::Duration(Duration::from_secs(15))),
                    chunk: Some(Timeout::Duration(Duration::from_secs(5))),
                },
            )),
        )
        .await?;
    // #endregion
    Ok([quick, phased])
}

#[tokio::main]
async fn main() -> Result<()> {
    let answers = run(&Client::default_http(), openai::OpenAi::from_env()).await?;
    println!("{answers:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_http_timeouts_example() {
        let transport = CassetteTransport::load("examples/http/timeouts", ReplayOptions::default())
            .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let answers = super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert!(answers.iter().all(|a| !a.is_empty()));
        transport.assert_exhausted();
    }
}
