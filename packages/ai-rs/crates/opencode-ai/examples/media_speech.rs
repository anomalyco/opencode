//! Speech generation example mirroring `packages/ai/examples/media/speech.ts`.

#[cfg(all(feature = "speech", feature = "deepgram"))]
mod example {
    use opencode_ai::providers::deepgram;
    use opencode_ai::{Client, Result, SpeechEvent, SpeechRequest};

    pub async fn run(client: &Client, api_key: Option<&str>) -> Result<(String, usize)> {
        let provider = match api_key {
            Some(key) => deepgram::Deepgram::from_env().api_key(key),
            None => deepgram::Deepgram::from_env(),
        };
        let model = provider.speech("aura-2-thalia-en");
        // #region speech
        // The whole file, MP3 unless `format` says otherwise.
        let response = client
            .speech()
            .generate(SpeechRequest::new(model.clone(), "Hello from OpenCode."))
            .await?;
        let _audio = &response.audio; // a MediaAsset; save it with client.media().write(&response.audio, "hello.mp3").await?

        // Chunks as they arrive, then one finish with the assembled clip.
        let mut received = 0usize;
        let mut stream = client
            .speech()
            .stream(SpeechRequest::new(model, "Hello from OpenCode.").format("pcm"))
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

#[cfg(all(
    feature = "speech",
    feature = "deepgram",
    feature = "reqwest-transport"
))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let (media_type, received) = example::run(&client, None).await?;
    println!("media_type={media_type} received={received}");
    Ok(())
}

#[cfg(not(all(
    feature = "speech",
    feature = "deepgram",
    feature = "reqwest-transport"
)))]
fn main() {}

#[cfg(all(test, feature = "speech", feature = "deepgram"))]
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
