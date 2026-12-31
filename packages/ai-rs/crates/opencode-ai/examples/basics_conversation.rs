use opencode_ai::providers::openai;
use opencode_ai::{Client, Message, Result, TextRequest};

async fn run(client: &Client, provider: openai::OpenAi) -> Result<String> {
    // #region conversation
    let model = provider.model("gpt-4.1-mini");
    let first = TextRequest::messages(
        model,
        [Message::user("My favorite color is teal. Remember it.")],
    )
    .system("Answer in one word.")
    .temperature(0.0);
    let reply = client.generate(first.clone()).await?;

    // A request is plain data: clone it to append the reply and the next turn.
    let mut second = first;
    second.messages.push(Message::assistant(reply.message));
    second
        .messages
        .push(Message::user("What is my favorite color?"));
    let answer = client.generate(second).await?.message.text();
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
    async fn replays_basics_conversation_example() {
        let transport =
            CassetteTransport::load("examples/basics/conversation", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let answer = super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert!(
            answer.to_ascii_lowercase().contains("teal"),
            "got {answer:?}"
        );
        transport.assert_exhausted();
    }
}
