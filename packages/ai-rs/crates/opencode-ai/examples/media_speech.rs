//! Speech generation example mirroring `packages/ai/examples/media/speech.ts`.

#[cfg(all(feature = "speech", feature = "openai"))]
mod example {
    use futures_util::StreamExt;
    use opencode_ai::providers::openai;
    use opencode_ai::{Client, Result, SpeechEvent, SpeechRequest};

    pub async fn run(client: &Client, api_key: Option<&str>) -> Result<(String, usize)> {
        let provider = match api_key {
            Some(key) => openai::OpenAi::from_env().api_key(key),
            None => openai::OpenAi::from_env(),
        };
        let model = provider.speech("gpt-4o-mini-tts");
        // #region speech
        // The whole file.
        let response = client
            .speech()
            .generate(
                SpeechRequest::new(model.clone(), "Hello from OpenCode.")
                    .voice("coral")
                    .format("mp3")
                    .instructions("Warm and unhurried."),
            )
            .await?;
        let _audio = &response.audio; // a MediaAsset; save it with client.write(&response.audio, "hello.mp3").await?

        // Chunks as they arrive, then one finish with the assembled clip.
        let mut received = 0usize;
        let mut stream = client
            .speech()
            .stream(
                SpeechRequest::new(model, "Hello from OpenCode.")
                    .voice("coral")
                    .format("pcm"),
            )
            .await?;
        while let Some(event) = stream.next().await {
            if let SpeechEvent::AudioDelta { chunk } = event? {
                received += chunk.len();
            }
        }
        // #endregion
        Ok((response.audio.media_type, received))
    }
}

#[cfg(all(feature = "speech", feature = "openai", feature = "reqwest-transport"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let (media_type, received) = example::run(&client, None).await?;
    println!("media_type={media_type} received={received}");
    Ok(())
}

#[cfg(not(all(feature = "speech", feature = "openai", feature = "reqwest-transport")))]
fn main() {}

#[cfg(all(test, feature = "speech", feature = "openai"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_media_speech_example_cassette() {
        let transport = CassetteTransport::load("examples/media/speech", ReplayOptions::default())
            .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let (media_type, received) = super::example::run(&client, Some("fixture"))
            .await
            .expect("speech example succeeds");
        assert_eq!(media_type, "audio/mpeg");
        assert!(received > 0);
        transport.assert_exhausted();
    }
}
