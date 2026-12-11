//! Raw provider frames on the event stream — mirrors `packages/ai/examples/basics/raw-events.ts`.

use futures_util::StreamExt;
use opencode_ai::providers::openai;
use opencode_ai::{Client, Request, Result, StreamEvent};
use serde_json::Value;

async fn run(client: &Client, provider: openai::OpenAi) -> Result<usize> {
    // #region raw-events
    // `include_raw(true)` adds every provider frame as a `StreamEvent::Raw`,
    // before the events parsed from it.
    let mut frames: Vec<Value> = Vec::new();
    let mut stream = client
        .stream(Request::prompt(provider.model("gpt-4.1-mini"), "Say hi.").include_raw(true))
        .await?;
    while let Some(event) = stream.next().await {
        if let StreamEvent::Raw(raw) = event? {
            frames.push(raw.data);
        }
    }
    // #endregion
    Ok(frames.len())
}

#[tokio::main]
async fn main() -> Result<()> {
    let count = run(&Client::default_http(), openai::OpenAi::from_env()).await?;
    println!("raw frames: {count}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_basics_raw_events_example() {
        let transport =
            CassetteTransport::load("examples/basics/raw-events", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let count = super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert!(count > 0);
        transport.assert_exhausted();
    }
}
