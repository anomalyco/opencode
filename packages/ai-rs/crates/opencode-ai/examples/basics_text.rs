// #region docs
use opencode_ai::providers::openai::OpenAi;
use opencode_ai::{Client, Result, TextRequest};
// #endregion

async fn run(client: &Client, provider: OpenAi) -> Result<String> {
    // #region text
    let model = provider.model("gpt-4.1-mini");

    let answer = client
        .text(TextRequest::prompt(
            model,
            "Name the largest planet in one word.",
        ))
        .await?;
    // #endregion
    Ok(answer)
}

#[expect(dead_code)]
async fn docs_example() -> Result<()> {
    // #region docs
    let client = Client::default_http();
    let model = OpenAi::from_env().model("gpt-4.1-mini");
    let answer = client
        .text(TextRequest::prompt(
            model,
            "Name the largest planet in one word.",
        ))
        .await?;
    println!("{answer}");
    // #endregion
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    println!("{}", run(&client, OpenAi::from_env()).await?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai::OpenAi;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_basics_text_example() {
        let transport = CassetteTransport::load("examples/basics/text", ReplayOptions::default())
            .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let answer = super::run(&client, OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert!(
            answer.to_ascii_lowercase().contains("jupiter"),
            "got {answer:?}"
        );
        transport.assert_exhausted();
    }
}
