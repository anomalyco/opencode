// #region docs
use opencode_ai::providers::openai::OpenAi;
use opencode_ai::{Client, Result, StreamEvent, TextRequest};
// #endregion
use opencode_ai::FinishReason;

async fn run(client: &Client, provider: OpenAi) -> Result<(String, FinishReason)> {
    // #region stream
    // A TextRequest is plain, provider-neutral data you can keep, clone, edit and send again.
    let request =
        TextRequest::prompt(provider.model("gpt-4.1-mini"), "Count from 1 to 5.").temperature(0.0);

    let mut text = String::new();
    let mut stream = client.stream(request.clone()).await?;
    while let Some(event) = stream.next().await {
        match event? {
            StreamEvent::TextDelta(d) => text.push_str(&d.text),
            StreamEvent::Finish(f) => {
                let _ = (
                    f.finish.reason,
                    f.usage.as_ref().and_then(|u| u.total_tokens),
                );
            }
            _ => {}
        }
    }
    // #endregion

    // #region collect
    // `collect_response` folds the events of `stream` into one `TextResponse` instead.
    let result = client.stream(request).await?.collect_response().await?;
    let _ = result.message.text();
    // #endregion
    Ok((text, result.finish.reason))
}

#[expect(dead_code)]
async fn docs_example() -> Result<()> {
    // #region docs
    let client = Client::default_http();
    let model = OpenAi::from_env().model("gpt-4.1-mini");
    let mut stream = client
        .stream(TextRequest::prompt(model, "Count from 1 to 5."))
        .await?;

    while let Some(event) = stream.next().await {
        if let StreamEvent::TextDelta(delta) = event? {
            print!("{}", delta.text);
        }
    }
    // #endregion
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let (text, reason) = run(&client, OpenAi::from_env()).await?;
    println!("text={text} reason={reason:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::providers::openai::OpenAi;
    use opencode_ai::{Client, FinishReason};
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_basics_stream_example() {
        let transport = CassetteTransport::load("examples/basics/stream", ReplayOptions::default())
            .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let (text, reason) = super::run(&client, OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert!(text.contains('1') && text.contains('5'), "got {text:?}");
        assert_eq!(reason, FinishReason::Stop);
        transport.assert_exhausted();
    }
}
