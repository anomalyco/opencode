//! Queued transcription jobs example mirroring `packages/ai/examples/media/transcription-jobs.ts`.

#[cfg(all(feature = "transcription", feature = "assemblyai"))]
mod example {
    use std::path::Path;

    use opencode_ai::providers::assemblyai;
    use opencode_ai::{AiErrorReason, Client, JobStatus, Result, TranscriptionRequest};

    pub async fn run(client: &Client, audio_path: &Path, api_key: Option<&str>) -> Result<String> {
        let base = assemblyai::AssemblyAi::from_env().base_url("https://api.eu.assemblyai.com");
        let provider = match api_key {
            Some(key) => base.api_key(key),
            None => base,
        };
        // #region transcription-jobs
        // AssemblyAI is queued: `generate` and `stream` poll it for you, or manage the job yourself.
        let model = provider.transcription("universal-3-5-pro");
        let audio = client.media().file(audio_path).await?;

        let job = client
            .transcription()
            .start(TranscriptionRequest::new(model.clone(), audio).diarize(true))
            .await?; // uploads the audio, then submits
        let status = client.transcription().status(&model, &job.id).await?;
        if !status.is_completed() {
            // AssemblyAI has no cancel endpoint, so `cancel` fails with an Unsupported reason.
            if let Err(err) = client.transcription().cancel(&model, &job.id).await
                && !matches!(err.reason(), AiErrorReason::Unsupported { .. })
            {
                return Err(err);
            }
            return Ok(match status {
                JobStatus::Running { .. } => "running".into(),
                JobStatus::Completed => "completed".into(),
                JobStatus::Failed { .. } => "failed".into(),
                JobStatus::Cancelled => "cancelled".into(),
                JobStatus::Expired => "expired".into(),
                _ => "unknown".into(),
            });
        }
        let transcript = client.transcription().result(&model, &job.id).await?;
        let _segments = &transcript.segments; // [{ text, startSeconds, endSeconds, speaker: "A" }]
        // #endregion
        Ok(transcript.text)
    }
}

#[cfg(all(
    feature = "transcription",
    feature = "assemblyai",
    feature = "reqwest-transport"
))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let audio_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ai/examples/assets/hello.mp3");
    let text = example::run(&client, &audio_path, None).await?;
    println!("text={text:?}");
    Ok(())
}

#[cfg(not(all(
    feature = "transcription",
    feature = "assemblyai",
    feature = "reqwest-transport"
)))]
fn main() {}

#[cfg(all(test, feature = "transcription", feature = "assemblyai"))]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{
        CassetteTransport, RedactOptions, ReplayOptions, RequestSnapshot, canonicalize_json,
    };

    fn redact_binary(body: &str) -> String {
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
    async fn replays_media_transcription_jobs_example_cassette() {
        let transport = CassetteTransport::load(
            "examples/media/transcription-jobs",
            example_replay_options(),
        )
        .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let audio_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ai/examples/assets/hello.mp3");
        let text = super::example::run(&client, &audio_path, Some("fixture"))
            .await
            .expect("transcription jobs example succeeds");
        assert!(text.to_ascii_lowercase().contains("hello"));
        transport.assert_exhausted();
    }
}
