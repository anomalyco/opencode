//! Embedding example mirroring `packages/ai/examples/media/embeddings.ts`.
//!
//! Run live with:
//! `OPENAI_API_KEY=... cargo run --example media_embeddings`

#[cfg(not(all(feature = "reqwest-transport", feature = "embedding")))]
fn main() {}

#[cfg(all(feature = "reqwest-transport", feature = "embedding"))]
mod app {
    use opencode_ai::{Client, EmbeddingInputType, EmbeddingRequest, Result};
    // #region embeddings
    use opencode_ai::providers::openai;
    // #endregion

    #[derive(Debug, PartialEq, Eq)]
    pub struct Summary {
        pub dimensions: [usize; 2],
        pub tokens: Option<u64>,
    }

    pub async fn run(client: &Client, provider: openai::OpenAi) -> Result<Summary> {
        // #region embeddings
        let response = client
            .embed(
                EmbeddingRequest::new(
                    provider.embedding("text-embedding-3-small"),
                    ["I was charged twice.", "How do I reset my password?"],
                )
                .dimensions(256)
                .input_type(EmbeddingInputType::Document),
            )
            .await?;
        let [charge, password] = response.embeddings.as_slice() else {
            unreachable!("two inputs produce two embeddings");
        };
        // #endregion
        Ok(Summary {
            dimensions: [charge.len(), password.len()],
            tokens: response.usage.and_then(|u| u.input_tokens),
        })
    }

    pub fn default_provider() -> openai::OpenAi {
        openai::OpenAi::from_env()
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "embedding"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let summary = app::run(&client, app::default_provider()).await?;
    println!("{summary:?}");
    Ok(())
}

#[cfg(all(test, feature = "reqwest-transport", feature = "embedding"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    use super::app;

    #[tokio::test]
    async fn replays_example_media_embeddings() {
        let transport =
            CassetteTransport::load("examples/media/embeddings", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();

        let summary = app::run(&client, app::default_provider().api_key("fixture"))
            .await
            .unwrap();
        assert_eq!(summary.dimensions, [256, 256]);
        assert!(summary.tokens.unwrap_or(0) > 0);
        transport.assert_exhausted();
    }
}
