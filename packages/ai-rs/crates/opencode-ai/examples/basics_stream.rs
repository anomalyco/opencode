use futures_util::StreamExt;
use opencode_ai::providers::openai;
use opencode_ai::{Client, FinishReason, Request, Result, StreamEvent};

async fn run(client: &Client, provider: openai::OpenAi) -> Result<(String, FinishReason)> {
    // #region stream
    // A Request is plain, provider-neutral data you can keep, clone, edit and send again.
    let request =
        Request::prompt(provider.model("gpt-4.1-mini"), "Count from 1 to 5.").temperature(0.0);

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
    // `collect` folds the events of `stream` into one `TextResponse` instead.
    let result = client.collect(client.stream(request).await?).await?;
    let _ = result.message.text();
    // #endregion
    Ok((text, result.finish.reason))
}

#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default_http();
    let (text, reason) = run(&client, openai::OpenAi::from_env()).await?;
    println!("text={text} reason={reason:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::providers::openai;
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
        let (text, reason) = super::run(&client, openai::OpenAi::from_env().api_key("fixture"))
            .await
            .unwrap();
        assert!(text.contains('1') && text.contains('5'), "got {text:?}");
        assert_eq!(reason, FinishReason::Stop);
        transport.assert_exhausted();
    }
}
