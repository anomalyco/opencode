use opencode_ai::providers::openai::{self, OpenAiResponsesOptions, ServiceTier, TextVerbosity};
use opencode_ai::{Client, HttpOptions, Request, Result};
use serde_json::{Map, Value, json};

async fn run(
    client: &Client,
    provider: openai::OpenAi,
) -> Result<(&'static [&'static str], String, String)> {
    // #region native
    let model = provider.model("gpt-4.1-mini");
    // The keys this API maps from `native`. Any other key goes to the provider as written.
    let mapped = model.api().native_keys();

    let answer = client
        .text(
            Request::prompt(model.clone(), "Say ok.").native(
                OpenAiResponsesOptions::default()
                    .service_tier(ServiceTier::Default) // mapped: sent as service_tier
                    .extra("prompt_cache_retention", "in_memory"), // not mapped: sent as written
            ),
        )
        .await?;
    // #endregion

    // #region http
    let mut overlay = Map::new();
    overlay.insert("metadata".into(), json!({ "example": "overlays" }));
    let overlaid = client
        .text(
            Request::prompt(model, "Say ok.")
                .native(
                    OpenAiResponsesOptions::default()
                        .service_tier(ServiceTier::Default)
                        .text_verbosity(TextVerbosity::Medium),
                )
                .http(
                    HttpOptions::default()
                        .header("x-request-source", "examples") // merged over the provider's headers
                        .body(overlay), // the last word on the body, for a field nothing maps yet
                ),
        )
        .await?;
    // #endregion
    let _: Value = Value::Null;
    Ok((mapped, answer, overlaid))
}

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let (mapped, answer, overlaid) = run(&client, openai::OpenAi::from_env()).await?;
    println!(
        "mapped={} answer={answer} overlaid={overlaid}",
        mapped.len()
    );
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
        let (mapped, answer, overlaid) =
            super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
                .await
                .unwrap();
        assert!(mapped.contains(&"serviceTier"));
        assert!(!answer.is_empty());
        assert!(!overlaid.is_empty());
        transport.assert_exhausted();
    }
}
