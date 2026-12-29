use opencode_ai::providers::openai;
use opencode_ai::{Client, CompactionMechanism, Message, Result, TextRequest};

async fn run(client: &Client, provider: openai::OpenAi) -> Result<(usize, String)> {
    // #region endpoint
    let request = TextRequest::messages(
        provider.model("gpt-5.4-mini"),
        [
            Message::user("My name is Ada and I am planning a trip to Lisbon in May."),
            Message::assistant_text("Great choice! Lisbon in May is warm and sunny."),
            Message::user("I like seafood and old trams."),
        ],
    )
    .reasoning(opencode_ai::ReasoningEffort::Low);

    // One call to /responses/compact. `replacement` replaces the whole input window; don't append it.
    assert!(client.can_compact(&request, CompactionMechanism::Endpoint));
    let compacted = client.compact(request.clone()).await?;
    let mut next_messages = compacted.replacement.clone();
    next_messages.push(Message::user("What is my name?"));
    let mut next = request;
    next.messages = next_messages;
    let answer = client.generate(next).await?.message.text();
    // #endregion
    Ok((compacted.replacement.len(), answer))
}

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let (kept, answer) = run(&client, openai::OpenAi::from_env()).await?;
    println!("kept={kept} answer={answer}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_compaction_endpoint_example() {
        let transport =
            CassetteTransport::load("examples/compaction/endpoint", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let (kept, answer) = super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert!(kept > 0);
        assert!(answer.contains("Ada"), "got {answer:?}");
        transport.assert_exhausted();
    }
}
