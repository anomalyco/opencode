//! Amazon Bedrock Converse and Mantle Chat example.
//!
//! Run live with:
//! `AWS_BEARER_TOKEN_BEDROCK=... cargo run --example providers_amazon_bedrock`
//! Run offline against TS cassettes with:
//! `cargo test --examples providers_amazon_bedrock`

#[cfg(feature = "amazon-bedrock")]
mod example {
    use std::collections::BTreeMap;

    use opencode_ai::auth::aws_sigv4::AwsCredentials;
    use opencode_ai::protocols::bedrock_converse::{BedrockConverseOptions, BedrockThinking};
    use opencode_ai::providers::amazon_bedrock;
    use opencode_ai::{CachePolicy, Client, ReasoningEffort, Request};

    pub async fn run_converse(client: &Client) -> opencode_ai::Result<String> {
        // #region amazon-bedrock
        let provider = amazon_bedrock::builder()
            .credentials(AwsCredentials::new(
                std::env::var("AWS_REGION").unwrap_or_else(|_| "us-east-1".into()),
                std::env::var("AWS_ACCESS_KEY_ID").unwrap_or_else(|_| "fixture".into()),
                std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_else(|_| "fixture".into()),
            ))
            .build()?;
        let model = provider.model("us.amazon.nova-micro-v1:0");

        let answer = client
            .text(
                Request::prompt(model, "Say hello.")
                    .system("Reply with the single word 'Hello'.")
                    .cache(CachePolicy::None)
                    .max_tokens(16)
                    .temperature(0.0),
            )
            .await?;
        // #endregion
        Ok(answer)
    }

    pub async fn run_converse_options(client: &Client) -> opencode_ai::Result<String> {
        // #region amazon-bedrock-options
        let mut metadata = BTreeMap::new();
        metadata.insert("suite".into(), "opencode-ai".into());

        let provider = amazon_bedrock::builder()
            .api_key(std::env::var("AWS_BEARER_TOKEN_BEDROCK").unwrap_or_else(|_| "fixture".into()))
            .region("us-east-1")
            .native_defaults(
                BedrockConverseOptions::new()
                    .effort(ReasoningEffort::High)
                    .thinking(BedrockThinking::adaptive_display("summarized"))
                    .service_tier("default")
                    .request_metadata(metadata),
            )
            .build()?;
        let model = provider.model("us.anthropic.claude-sonnet-4-6");

        let response = client
            .generate(
                Request::prompt(
                    model,
                    "How many primes are below 60? Reply with the number only.",
                )
                .cache(CachePolicy::None)
                .max_tokens(4_000),
            )
            .await?;
        // #endregion
        Ok(response.message.text())
    }
}

#[cfg(all(feature = "amazon-bedrock", feature = "reqwest-transport"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    println!("{}", example::run_converse(&client).await?);
    println!("{}", example::run_converse_options(&client).await?);
    Ok(())
}

#[cfg(not(all(feature = "amazon-bedrock", feature = "reqwest-transport")))]
fn main() {}

#[cfg(all(test, feature = "amazon-bedrock"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    use super::example;

    #[tokio::test]
    async fn replays_amazon_bedrock_example_against_ts_cassettes() {
        let t1 = CassetteTransport::load("bedrock-converse/streams-text", ReplayOptions::default())
            .unwrap();
        let c1 = Client::builder()
            .transport(Arc::new(t1.clone()))
            .build()
            .unwrap();
        let hello = example::run_converse(&c1).await.unwrap();
        assert_eq!(hello, "Hello");
        t1.assert_exhausted();

        let t2 = CassetteTransport::load(
            "bedrock-converse-options/sends-claude-effort-with-adaptive-thinking-service-tier-and-request-metadata",
            ReplayOptions::default(),
        )
        .unwrap();
        let c2 = Client::builder()
            .transport(Arc::new(t2.clone()))
            .build()
            .unwrap();
        let primes = example::run_converse_options(&c2).await.unwrap();
        assert!(primes.contains("17"));
        t2.assert_exhausted();
    }
}
