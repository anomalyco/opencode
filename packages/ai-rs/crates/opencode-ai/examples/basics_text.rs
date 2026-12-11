use opencode_ai::providers::openai;
use opencode_ai::{Client, Request, Result};

async fn run(client: &Client, provider: openai::OpenAi) -> Result<String> {
    // #region text
    let model = provider.model("gpt-4.1-mini");

    let answer = client
        .text(Request::prompt(
            model,
            "Name the largest planet in one word.",
        ))
        .await?;
    // #endregion
    Ok(answer)
}

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    println!("{}", run(&client, openai::OpenAi::from_env()).await?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_basics_text_example() {
        let transport = CassetteTransport::load("examples/basics/text", ReplayOptions::default())
            .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let answer = super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert!(
            answer.to_ascii_lowercase().contains("jupiter"),
            "got {answer:?}"
        );
        transport.assert_exhausted();
    }
}
