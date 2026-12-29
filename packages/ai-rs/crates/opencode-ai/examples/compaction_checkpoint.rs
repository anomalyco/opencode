use opencode_ai::providers::openai;
use opencode_ai::{
    AssistantContentPart, Client, CompactionMechanism, Message, Result, TextRequest,
};

async fn run(client: &Client, provider: openai::OpenAi) -> Result<(String, String)> {
    // #region checkpoint
    let messages = vec![
        Message::user("My name is Ada and I am planning a trip to Lisbon in May."),
        Message::assistant_text("Great choice! Lisbon in May is warm and sunny."),
        Message::user("I like seafood and old trams."),
    ];
    let request = TextRequest::messages(provider.model("gpt-5.4-mini"), messages.clone())
        .reasoning(opencode_ai::ReasoningEffort::Low);

    assert!(client.can_compact(&request, CompactionMechanism::Trigger));
    // A streamed checkpoint: one encrypted CompactionPart, not a replacement window. You choose what history to keep.
    let result = client.compact_checkpoint(request.clone()).await?;
    let mut next = request;
    next.messages = vec![
        Message::assistant_parts([AssistantContentPart::Compaction(result.checkpoint)]),
        messages[2].clone(),
        Message::user("What is my name?"),
    ];
    let answer = client.generate(next).await?.message.text();
    // #endregion
    Ok((result.response_id, answer))
}

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let (response_id, answer) = run(&client, openai::OpenAi::from_env()).await?;
    println!("response_id={response_id} answer={answer}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_compaction_checkpoint_example() {
        let transport =
            CassetteTransport::load("examples/compaction/checkpoint", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let (response_id, answer) =
            super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
                .await
                .unwrap();
        assert!(!response_id.is_empty());
        assert!(answer.contains("Ada"), "got {answer:?}");
        transport.assert_exhausted();
    }
}
