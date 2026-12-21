use opencode_ai::providers::openai::{self, OpenAiResponsesOptions, ServiceTier, TextVerbosity};
use opencode_ai::{Client, HttpOptions, Request, Result};
use serde_json::json;

async fn run(client: &Client, provider: openai::OpenAi) -> Result<(String, String)> {
    // #region native
    let model = provider.model("gpt-4.1-mini");

    // Typed provider options cover stable provider knobs; raw unmapped wire fields go through `http.body`.
    let answer = client
        .text(
            Request::prompt(model.clone(), "Say ok.")
                .provider_options(
                    OpenAiResponsesOptions::default().service_tier(ServiceTier::Default),
                )
                .http(
                    HttpOptions::default().body(json!({ "prompt_cache_retention": "in_memory" })),
                ),
        )
        .await?;
    // #endregion

    // #region http
    let overlaid = client
        .text(
            Request::prompt(model, "Say ok.")
                .provider_options(
                    OpenAiResponsesOptions::default()
                        .service_tier(ServiceTier::Default)
                        .text_verbosity(TextVerbosity::Medium),
                )
                .http(
                    HttpOptions::default()
                        .header("x-request-source", "examples") // merged over the provider's headers
                        .body(json!({ "metadata": { "example": "overlays" } })), // single raw-JSON escape hatch
                ),
        )
        .await?;
    // #endregion
    Ok((answer, overlaid))
}

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default();
    let (answer, overlaid) = run(&client, openai::OpenAi::from_env()).await?;
    println!("answer={answer} overlaid={overlaid}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_http_overlays_example() {
        let transport = CassetteTransport::load("examples/http/overlays", ReplayOptions::default())
            .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let (answer, overlaid) = super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert!(!answer.is_empty());
        assert!(!overlaid.is_empty());
        transport.assert_exhausted();
    }
}
