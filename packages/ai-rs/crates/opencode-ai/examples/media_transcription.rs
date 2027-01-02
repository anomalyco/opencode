//! Speech-to-text transcription example mirroring `packages/ai/examples/media/transcription.ts`.

#[cfg(all(feature = "transcription", feature = "openai"))]
mod example {
    use std::path::Path;

    use opencode_ai::providers::openai;
    use opencode_ai::{Client, Result, TranscriptionEvent, TranscriptionRequest};

    pub async fn run(
        client: &Client,
        audio_path: &Path,
        api_key: Option<&str>,
    ) -> Result<(String, String)> {
        let provider = match api_key {
            Some(key) => openai::OpenAi::from_env().api_key(key),
            None => openai::OpenAi::from_env(),
        };
        // #region transcription
        let model = provider.transcription("gpt-4o-mini-transcribe");
        let audio = client.media().file(audio_path).await?;

        let response = client
            .transcription()
            .generate(TranscriptionRequest::new(model.clone(), audio.clone()).language("en"))
            .await?;

        // Text deltas as the model transcribes, then one finish with the whole transcript.
        let mut streamed = String::new();
        let mut stream = client
            .transcription()
            .stream(TranscriptionRequest::new(model, audio).language("en"))
            .await?;
        while let Some(event) = stream.next().await {
            if let TranscriptionEvent::TextDelta { text } = event? {
                streamed.push_str(&text);
            }
        }
        // #endregion
        Ok((response.text, streamed))
    }

    #[expect(dead_code)]
    async fn docs_example(
        client: &Client,
        provider: &openai::OpenAi,
        audio_path: &Path,
    ) -> Result<()> {
        // #region docs
        let model = provider.transcription("gpt-transcribe");
        let audio = client.media().file(audio_path).await?;

        let response = client
            .transcription()
            .generate(TranscriptionRequest::new(model.clone(), audio.clone()).language("en"))
            .await?;

        // Text deltas as the model transcribes, then one finish with the whole transcript.
        let mut streamed = String::new();
        let mut stream = client
            .transcription()
            .stream(TranscriptionRequest::new(model, audio).language("en"))
            .await?;
        while let Some(event) = stream.next().await {
            if let TranscriptionEvent::TextDelta { text } = event? {
                streamed.push_str(&text);
            }
        }
        // #endregion
        let _ = (response, streamed);
        Ok(())
    }
}

#[cfg(all(
    feature = "transcription",
    feature = "openai",
    feature = "reqwest-transport"
))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let audio_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ai/examples/assets/hello.mp3");
    let (text, streamed) = example::run(&client, &audio_path, None).await?;
    println!("text={text:?} streamed={streamed:?}");
    Ok(())
}

#[cfg(not(all(
    feature = "transcription",
    feature = "openai",
    feature = "reqwest-transport"
)))]
fn main() {}

#[cfg(all(test, feature = "transcription", feature = "openai"))]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{
        CassetteTransport, RedactOptions, ReplayOptions, RequestSnapshot, canonicalize_json,
    };

    fn redact_binary(body: &str) -> String {
        if let Some(rest) = body.strip_prefix("--")
            && let Some(end) = rest.find("\r\n")
        {
            let boundary = &rest[..end];
            if !boundary.is_empty() && !boundary.chars().any(char::is_whitespace) {
                let pinned = body.replace(boundary, "BOUNDARY");
                let re = regex::Regex::new(
                    r#"(?s)(filename="[^"]*"\r\nContent-Type: [^\r]*\r\n\r\n).*?(\r\n--BOUNDARY)"#,
                )
                .unwrap();
                return re.replace_all(&pinned, "${1}[binary]${2}").into_owned();
            }
        }
        if body.contains('\u{FFFD}') {
            "[binary]".to_owned()
        } else {
            body.to_owned()
        }
    }

    fn strip_boundary(ct: Option<&String>) -> Option<String> {
        ct.map(|s| match s.find("boundary=") {
            Some(idx) => s[..idx].to_owned(),
            None => s.clone(),
        })
    }

    fn same_body(left: &str, right: &str) -> bool {
        if left == right {
            return true;
        }
        if let (Ok(l), Ok(r)) = (
            serde_json::from_str::<serde_json::Value>(left),
            serde_json::from_str::<serde_json::Value>(right),
        ) {
            return canonicalize_json(&l) == canonicalize_json(&r);
        }
        false
    }

    fn example_replay_options() -> ReplayOptions {
        ReplayOptions {
            redact: RedactOptions {
                body: Some(Arc::new(redact_binary)),
                ..RedactOptions::default()
            },
            matcher: Some(Arc::new(
                |incoming: &RequestSnapshot, recorded: &RequestSnapshot| {
                    incoming.method == recorded.method
                        && incoming.url == recorded.url
                        && strip_boundary(incoming.headers.get("content-type"))
                            == strip_boundary(recorded.headers.get("content-type"))
                        && same_body(&incoming.body, &recorded.body)
                },
            )),
            ..ReplayOptions::default()
        }
    }

    #[tokio::test]
    async fn replays_media_transcription_example_cassette() {
        let transport =
            CassetteTransport::load("examples/media/transcription", example_replay_options())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let audio_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ai/examples/assets/hello.mp3");
        let (text, streamed) = super::example::run(&client, &audio_path, Some("fixture"))
            .await
            .expect("transcription example succeeds");
        assert!(text.to_ascii_lowercase().contains("hello"));
        assert_eq!(streamed, text);
        transport.assert_exhausted();
    }
}
