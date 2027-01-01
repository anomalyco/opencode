//! Anthropic Messages explicit prompt caching example.

#[cfg(feature = "anthropic")]
mod example {
    use opencode_ai::providers::anthropic;
    use opencode_ai::{CacheHint, CachePolicy, Client, Result, SystemPart, TextRequest};

    const SENTENCE: &str = "You are a concise, factual assistant. Answer precisely and avoid filler. Cite numbers when known. ";

    pub async fn run(client: &Client) -> Result<u64> {
        // #region anthropic-cache
        let model = anthropic::Anthropic::from_env()
            .api_key("fixture")
            .model("claude-haiku-4-5-20251001");

        let req = TextRequest::prompt(model, "Say hi.")
            .system_parts([SystemPart::new(SENTENCE.repeat(250)).cache(CacheHint::ephemeral())])
            .cache(CachePolicy::None)
            .max_tokens(16)
            .temperature(0.0);

        // First call writes the cache; second identical call reads it back.
        let _first = client.generate(req.clone()).await?;
        let second = client.generate(req).await?;
        let cache_read = second
            .usage
            .and_then(|u| u.cache_read_input_tokens)
            .unwrap_or(0);
        // #endregion
        Ok(cache_read)
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "anthropic"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    println!("cache_read_input_tokens={}", example::run(&client).await?);
    Ok(())
}

#[cfg(not(all(feature = "reqwest-transport", feature = "anthropic")))]
fn main() {}

#[cfg(all(test, feature = "anthropic"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, RedactOptions, ReplayOptions};

    #[tokio::test]
    async fn replays_anthropic_cache_cassette() {
        let transport = CassetteTransport::load(
            "anthropic-messages-cache/writes-then-reads-cache-control-on-identical-second-call",
            ReplayOptions {
                redact: RedactOptions {
                    allow_request_headers: vec!["anthropic-version".into()],
                    ..RedactOptions::default()
                },
                ..ReplayOptions::default()
            },
        )
        .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        assert!(super::example::run(&client).await.unwrap() > 0);
        transport.assert_exhausted();
    }
}
