//! Transcription conformance (replaying ALL 11 TS transcription cassettes IN PLACE), unit tests
//! ported from `packages/ai/test/transcription.test.ts`, fake-clock polling tests ported from
//! `packages/ai/test/generation.test.ts`, and media sniffing/IO tests ported from
//! `packages/ai/test/media.test.ts`.

use std::collections::{BTreeMap, HashSet};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures_util::StreamExt;
use opencode_ai::media::job::{JobStatus, StartedJob, poll_stream, poll_wait};
use opencode_ai::providers::{
    assemblyai, deepgram, elevenlabs, google, google_vertex, openai, openai_compatible, opencode,
};
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiError, AiErrorReason, AwaitOptions, Client, FinishReason, HttpOptions, JobIncompleteState,
    MediaAsset, MediaKind, PollConfig, ProgressEvent, ProviderProblem, TimeoutScope,
    TranscriptionEvent, TranscriptionRequest, TranscriptionTimestamps, detect_media_type,
};
use opencode_ai_replay::{
    CassetteTransport, RedactOptions, ReplayOptions, RequestSnapshot, canonicalize_json,
};
use regex::Regex;
use serde_json::{Map, Value, json};

fn audio_fixture(name: &str) -> MediaAsset {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ai/test/fixtures/audio")
        .join(name);
    let bytes = std::fs::read(&path).expect("audio fixture exists");
    MediaAsset::bytes(bytes, "audio/mpeg")
}

fn hello_audio() -> MediaAsset {
    audio_fixture("hello.mp3")
}

fn dialog_audio() -> MediaAsset {
    audio_fixture("dialog.mp3")
}

fn matches_hello_transcript(text: &str) -> bool {
    Regex::new(r"(?i)^hello,? from open ?code[.!]?$")
        .unwrap()
        .is_match(text)
}

/// Exact port of `audioRecording` in `packages/ai/test/provider/transcription-recording.ts`.
fn audio_replay_options() -> ReplayOptions {
    let redact_audio = Arc::new(|body: &str| -> String {
        if let Some(rest) = body.strip_prefix("--")
            && let Some(end) = rest.find("\r\n")
        {
            let boundary = &rest[..end];
            if !boundary.is_empty() && !boundary.chars().any(char::is_whitespace) {
                let pinned = body.replace(boundary, "BOUNDARY");
                let re = Regex::new(
                    r#"(?s)(filename="[^"]*"\r\nContent-Type: [^\r]*\r\n\r\n).*?(\r\n--BOUNDARY)"#,
                )
                .unwrap();
                return re.replace_all(&pinned, "${1}[audio]${2}").into_owned();
            }
        }
        if body.contains('\u{FFFD}') {
            "[audio]".to_owned()
        } else {
            body.to_owned()
        }
    });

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
            serde_json::from_str::<Value>(left),
            serde_json::from_str::<Value>(right),
        ) {
            return canonicalize_json(&l) == canonicalize_json(&r);
        }
        false
    }

    ReplayOptions {
        redact: RedactOptions {
            body: Some(redact_audio),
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

fn client_for(cassette: &str) -> (Client, CassetteTransport) {
    let transport = CassetteTransport::load(cassette, audio_replay_options())
        .unwrap_or_else(|e| panic!("cassette {cassette} failed to load: {e}"));
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    (client, transport)
}

struct FnTransport<F>(F);

impl<F> Transport for FnTransport<F>
where
    F: Fn(HttpRequest) -> std::result::Result<HttpResponse, TransportError> + Send + Sync,
{
    fn send(
        &self,
        request: HttpRequest,
    ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
        let res = (self.0)(request);
        Box::pin(async move { res })
    }
}

fn json_response(status: u16, value: Value) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::iter([Ok(Bytes::from(
            serde_json::to_vec(&value).unwrap(),
        ))])),
    }
}

fn sse_response(frames: &[String]) -> HttpResponse {
    let mut raw = String::new();
    for f in frames {
        raw.push_str("data: ");
        raw.push_str(f);
        raw.push_str("\n\n");
    }
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "text/event-stream".into());
    HttpResponse {
        status: 200,
        headers,
        body: Box::pin(futures_util::stream::iter([Ok(Bytes::from(raw))])),
    }
}

fn panic_client() -> Client {
    Client::builder()
        .transport(Arc::new(FnTransport(|req: HttpRequest| {
            panic!(
                "an unsupported request reached the network: {} {}",
                req.method, req.url
            );
        })))
        .build()
        .unwrap()
}

/// Parse text fields of a multipart body in order (for verifying form encoding in unit tests).
fn parse_multipart_fields(body: &str) -> Vec<(String, String)> {
    let rest = body.strip_prefix("--").expect("starts with --");
    let end = rest.find("\r\n").expect("boundary line");
    let boundary = &rest[..end];
    let delimiter = format!("--{boundary}");
    let mut out = Vec::new();
    for section in body.split(&delimiter) {
        let trimmed = section.trim_start_matches("\r\n");
        if trimmed.is_empty() || trimmed.starts_with("--") {
            continue;
        }
        let Some((headers, value_part)) = trimmed.split_once("\r\n\r\n") else {
            continue;
        };
        if headers.contains("filename=\"") {
            continue;
        }
        if let Some(idx) = headers.find("name=\"") {
            let after = &headers[idx + 6..];
            if let Some(q) = after.find('"') {
                let name = after[..q].to_owned();
                let value = value_part.trim_end_matches("\r\n").to_owned();
                out.push((name, value));
            }
        }
    }
    out
}

fn tiny_mp3() -> MediaAsset {
    MediaAsset::bytes(vec![0x49, 0x44, 0x33, 4, 0, 0], "audio/mpeg")
}

// ===========================================================================
// Recorded Cassette Conformance Tests (11 / 11 Transcription Cassettes)
// ===========================================================================

#[tokio::test]
async fn replays_openai_transcription_language_hint() {
    let (client, transport) = client_for("openai-transcription/transcribes-with-a-language-hint");
    let model = openai::provider()
        .api_key("fixture")
        .transcription("gpt-transcribe");

    let response = client
        .transcription()
        .generate(TranscriptionRequest::new(model, hello_audio()).language("en"))
        .await
        .unwrap();

    assert!(
        matches_hello_transcript(&response.text),
        "got {:?}",
        response.text
    );
    assert_eq!(response.language.as_deref(), Some("en"));
    assert!(response.usage.is_some());
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_transcription_streams_text_deltas() {
    let (client, transport) = client_for("openai-transcription/streams-text-deltas");
    let model = openai::provider()
        .api_key("fixture")
        .transcription("gpt-4o-mini-transcribe");

    let mut stream = client
        .transcription()
        .stream(TranscriptionRequest::new(model, hello_audio()))
        .await
        .unwrap();

    let mut deltas = Vec::new();
    let mut finish = None;
    while let Some(ev) = stream.next().await {
        match ev.unwrap() {
            TranscriptionEvent::TextDelta { text } => deltas.push(text),
            ev @ TranscriptionEvent::Finish(_) => finish = Some(ev),
            _ => {}
        }
    }
    assert!(deltas.len() > 1);
    let Some(TranscriptionEvent::Finish(done)) = finish else {
        panic!("expected finish event");
    };
    assert_eq!(deltas.concat(), done.text);
    assert!(matches_hello_transcript(&done.text), "got {:?}", done.text);
    let u = done.usage.expect("usage present");
    assert!(u.input_tokens.unwrap_or(0) > 0);
    assert!(u.output_tokens.unwrap_or(0) > 0);
    assert!(
        u.audio
            .and_then(|a| a.input)
            .and_then(|m| m.tokens)
            .unwrap_or(0)
            > 0
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_transcription_diarizes_speakers() {
    let (client, transport) = client_for("openai-transcription/diarizes-speakers-into-segments");
    let model = openai::provider()
        .api_key("fixture")
        .transcription("gpt-4o-transcribe-diarize");

    let response = client
        .transcription()
        .generate(TranscriptionRequest::new(model, hello_audio()).diarize(true))
        .await
        .unwrap();

    assert!(matches_hello_transcript(&response.text));
    let segments = response.segments.expect("segments");
    assert_eq!(segments.len(), 1);
    assert!(matches_hello_transcript(&segments[0].text));
    assert_eq!(segments[0].speaker.as_deref(), Some("A"));
    assert!(response.duration_seconds.unwrap_or(0.0) > 1.0);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_transcription_whisper_word_timestamps() {
    let (client, transport) = client_for("openai-transcription/returns-whisper-word-timestamps");
    let model = openai::provider()
        .api_key("fixture")
        .transcription("whisper-1");

    let response = client
        .transcription()
        .generate(
            TranscriptionRequest::new(model, hello_audio())
                .timestamps(TranscriptionTimestamps::Word),
        )
        .await
        .unwrap();

    let words = response.words.expect("words");
    let lowered: Vec<String> = words.iter().map(|w| w.text.to_ascii_lowercase()).collect();
    assert_eq!(lowered, vec!["hello", "from", "opencode"]);
    assert!(words.iter().all(|w| w.end_seconds > w.start_seconds));
    assert_eq!(response.language.as_deref(), Some("english"));
    assert!(
        response
            .usage
            .and_then(|u| u.audio)
            .and_then(|a| a.input)
            .and_then(|m| m.seconds)
            .unwrap_or(0.0)
            > 0.0
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_elevenlabs_transcription_word_timestamps_and_inline_stream() {
    let (client, transport) =
        client_for("elevenlabs-transcription/transcribes-audio-with-word-timestamps");
    let model = elevenlabs::provider()
        .api_key("fixture")
        .transcription("scribe_v2");

    let req =
        TranscriptionRequest::new(model, hello_audio()).timestamps(TranscriptionTimestamps::Word);
    let response = client.transcription().generate(req.clone()).await.unwrap();

    assert!(matches_hello_transcript(&response.text));
    let words = response.words.expect("words");
    let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(texts, vec!["Hello", "from", "OpenCode"]);
    assert!(
        words
            .iter()
            .all(|w| w.speaker.is_none() && w.confidence.unwrap_or(0.0) > 0.0)
    );
    assert!(response.segments.is_none());
    assert_eq!(response.language.as_deref(), Some("eng"));
    assert!(response.duration_seconds.unwrap_or(0.0) > 0.0);
    assert_eq!(
        response
            .usage
            .and_then(|u| u.audio)
            .and_then(|a| a.input)
            .and_then(|m| m.seconds),
        response.duration_seconds
    );
    assert!(
        response
            .native
            .as_ref()
            .and_then(|n| n.get("elevenlabs"))
            .and_then(|e| e.get("transcriptionId"))
            .is_some()
    );

    // Inline route emits only `finish` on `stream()`.
    let mut stream = client.transcription().stream(req).await.unwrap();
    let mut event_types = Vec::new();
    while let Some(ev) = stream.next().await {
        match ev.unwrap() {
            TranscriptionEvent::Finish(_) => event_types.push("finish"),
            _ => event_types.push("other"),
        }
    }
    assert_eq!(event_types, vec!["finish"]);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_elevenlabs_transcription_groups_diarized_speaker_turns() {
    let (client, transport) =
        client_for("elevenlabs-transcription/groups-diarized-words-into-speaker-turns");
    let model = elevenlabs::provider()
        .api_key("fixture")
        .transcription("scribe_v2");

    let response = client
        .transcription()
        .generate(TranscriptionRequest::new(model, dialog_audio()).diarize(true))
        .await
        .unwrap();

    let segments = response.segments.expect("segments");
    let speakers: Vec<Option<&str>> = segments.iter().map(|s| s.speaker.as_deref()).collect();
    assert_eq!(speakers, vec![Some("speaker_0"), Some("speaker_1")]);
    assert_eq!(segments[0].text, "Did the release ship?");
    assert!(
        segments[1].text == "Yes, it shipped this morning."
            || segments[1].text == "Yes, it shipped this morning"
    );
    let joined = segments
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(joined, response.text);
    let words = response.words.expect("words");
    assert!(words.iter().all(|w| !w.text.trim().is_empty()));
    let word_speakers: HashSet<Option<&str>> = words.iter().map(|w| w.speaker.as_deref()).collect();
    assert_eq!(
        word_speakers,
        HashSet::from([Some("speaker_0"), Some("speaker_1")])
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_deepgram_transcription_raw_audio_and_inline_stream() {
    let (client, transport) = client_for(
        "deepgram-transcription/transcribes-raw-audio-with-speakers-and-word-timestamps",
    );
    let model = deepgram::provider()
        .api_key("fixture")
        .transcription("nova-3");

    let req = TranscriptionRequest::new(model, hello_audio())
        .diarize(true)
        .timestamps(TranscriptionTimestamps::Word);
    let response = client.transcription().generate(req.clone()).await.unwrap();

    assert!(matches_hello_transcript(&response.text));
    let words = response.words.expect("words");
    let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(texts, vec!["Hello", "from", "OpenCode."]);
    assert!(
        words
            .iter()
            .all(|w| w.speaker.as_deref() == Some("0") && w.confidence.is_some())
    );
    let segments = response.segments.expect("segments");
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].text, response.text);
    assert_eq!(segments[0].speaker.as_deref(), Some("0"));
    assert_eq!(response.language.as_deref(), Some("en"));
    assert_eq!(
        response
            .usage
            .and_then(|u| u.audio)
            .and_then(|a| a.input)
            .and_then(|m| m.seconds),
        response.duration_seconds
    );

    // Inline route emits only `finish` on `stream()`.
    let mut stream = client.transcription().stream(req).await.unwrap();
    let mut types = Vec::new();
    while let Some(ev) = stream.next().await {
        match ev.unwrap() {
            TranscriptionEvent::Finish(_) => types.push("finish"),
            _ => types.push("other"),
        }
    }
    assert_eq!(types, vec!["finish"]);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_deepgram_transcription_splits_utterances_at_speaker_changes() {
    let (client, transport) =
        client_for("deepgram-transcription/splits-utterances-at-speaker-changes");
    let model = deepgram::provider()
        .api_key("fixture")
        .transcription("nova-3");

    let response = client
        .transcription()
        .generate(TranscriptionRequest::new(model, dialog_audio()).diarize(true))
        .await
        .unwrap();

    let segments = response.segments.expect("segments");
    let speakers: Vec<Option<&str>> = segments.iter().map(|s| s.speaker.as_deref()).collect();
    assert_eq!(speakers, vec![Some("0"), Some("1")]);
    assert!(segments[0].text.ends_with("release ship?"));
    assert!(segments[1].text.ends_with("shipped this morning."));
    transport.assert_exhausted();
}

#[tokio::test(start_paused = true)]
async fn replays_assemblyai_transcription_uploads_submits_and_polls_with_no_real_time() {
    let (client, transport) =
        client_for("assemblyai-transcription/uploads-submits-and-polls-a-transcript");
    let model = assemblyai::provider()
        .api_key("fixture")
        .base_url("https://api.eu.assemblyai.com")
        .transcription("universal-3-5-pro");

    // Default 5s poll interval auto-advances instantaneously under `start_paused = true`.
    let response = client
        .transcription()
        .generate(TranscriptionRequest::new(model, hello_audio()).diarize(true))
        .await
        .unwrap();

    assert!(matches_hello_transcript(&response.text));
    let words = response.words.expect("words");
    assert_eq!(words[0].text, "Hello");
    assert_eq!(words[0].speaker.as_deref(), Some("A"));
    assert!(
        words
            .iter()
            .all(|w| w.start_seconds < 5.0 && w.end_seconds < 5.0)
    );
    let segments = response.segments.expect("segments");
    assert_eq!(segments[0].speaker.as_deref(), Some("A"));
    assert!(
        response
            .usage
            .and_then(|u| u.audio)
            .and_then(|a| a.input)
            .and_then(|m| m.seconds)
            .unwrap_or(0.0)
            > 0.0
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_transcription_with_speakers_and_word_timestamps() {
    let (client, transport) =
        client_for("google-transcription/transcribes-with-speakers-and-word-timestamps");
    let model = google::provider()
        .api_key("fixture")
        .transcription("gemini-3.5-transcribe");

    let response = client
        .transcription()
        .generate(
            TranscriptionRequest::new(model, hello_audio())
                .diarize(true)
                .language("en-US"),
        )
        .await
        .unwrap();

    assert!(matches_hello_transcript(&response.text));
    let words = response.words.expect("words");
    assert!(words.len() > 2);
    assert!(words.iter().all(|w| w.end_seconds > w.start_seconds));
    let segments = response.segments.expect("segments");
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].text, response.text);
    assert_eq!(segments[0].start_seconds, words[0].start_seconds);
    assert_eq!(segments[0].end_seconds, words.last().unwrap().end_seconds);
    assert!(segments[0].speaker.is_some());
    assert!(
        response
            .usage
            .and_then(|u| u.audio)
            .and_then(|a| a.input)
            .and_then(|m| m.tokens)
            .unwrap_or(0)
            > 0
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_transcription_streams_speaker_turns() {
    let (client, transport) = client_for("google-transcription/streams-speaker-turns");
    let model = google::provider()
        .api_key("fixture")
        .transcription("gemini-3.5-transcribe");

    let mut stream = client
        .transcription()
        .stream(TranscriptionRequest::new(model, dialog_audio()).diarize(true))
        .await
        .unwrap();

    let mut speakers = Vec::new();
    let mut finish_text = None;
    while let Some(ev) = stream.next().await {
        match ev.unwrap() {
            TranscriptionEvent::Segment { segment } => speakers.push(segment.speaker),
            TranscriptionEvent::Finish(done) => finish_text = Some(done.text),
            _ => {}
        }
    }
    let text = finish_text.expect("finish");
    assert!(
        text.ends_with("release ship? Yes, it shipped this morning."),
        "got {text:?}"
    );
    assert_eq!(speakers.len(), 2);
    let unique: HashSet<_> = speakers.into_iter().collect();
    assert_eq!(unique.len(), 2);
    transport.assert_exhausted();
}

// ===========================================================================
// Unit Tests Ported from `packages/ai/test/transcription.test.ts`
// ===========================================================================

#[tokio::test]
async fn rejects_unsupported_and_invalid_transcription_requests_before_sending() {
    let client = panic_client();
    let oai = openai::provider()
        .api_key("test")
        .base_url("https://openai.test/v1");
    let dg = deepgram::provider()
        .api_key("test")
        .base_url("https://deepgram.test")
        .transcription("nova-3");
    let goog = google::provider()
        .api_key("test")
        .base_url("https://google.test/v1beta")
        .transcription("gemini-3.5-transcribe");
    let aai = assemblyai::provider()
        .api_key("aai-key")
        .base_url("https://assemblyai.test")
        .transcription("universal-3-5-pro");

    let mut body_overlay = Map::new();
    body_overlay.insert("callback".into(), json!("https://hook.test"));

    let audio = tiny_mp3();
    let cases: Vec<(AiError, &str)> = vec![
        (
            client
                .transcription()
                .generate(
                    TranscriptionRequest::new(
                        oai.transcription("gpt-4o-mini-transcribe"),
                        audio.clone(),
                    )
                    .diarize(true),
                )
                .await
                .unwrap_err(),
            "Unsupported:media.diarize",
        ),
        (
            client
                .transcription()
                .generate(
                    TranscriptionRequest::new(
                        oai.transcription("gpt-4o-mini-transcribe"),
                        audio.clone(),
                    )
                    .timestamps(TranscriptionTimestamps::Word),
                )
                .await
                .unwrap_err(),
            "Unsupported:media.timestamps",
        ),
        (
            client
                .transcription()
                .generate(
                    TranscriptionRequest::new(
                        oai.transcription("gpt-4o-transcribe-diarize"),
                        audio.clone(),
                    )
                    .prompt("Names"),
                )
                .await
                .unwrap_err(),
            "Unsupported:media.prompt",
        ),
        (
            client
                .transcription()
                .generate(TranscriptionRequest::new(dg.clone(), audio.clone()).prompt("OpenCode"))
                .await
                .unwrap_err(),
            "Unsupported:media.prompt",
        ),
        (
            client
                .transcription()
                .generate(
                    TranscriptionRequest::new(goog, audio.clone())
                        .speakers(NonZeroU32::new(2).unwrap()),
                )
                .await
                .unwrap_err(),
            "Unsupported:media.speakers",
        ),
        (
            client
                .transcription()
                .start(TranscriptionRequest::new(dg.clone(), audio.clone()))
                .await
                .unwrap_err(),
            "Unsupported:transcription.start",
        ),
        (
            client
                .transcription()
                .generate(
                    TranscriptionRequest::new(dg, audio.clone())
                        .http(HttpOptions::default().body(body_overlay)),
                )
                .await
                .unwrap_err(),
            "InvalidRequest",
        ),
        (
            client
                .transcription()
                .generate(TranscriptionRequest::new(
                    oai.transcription("gpt-transcribe"),
                    MediaAsset::url("https://a.test/x.mp3", "audio/mpeg"),
                ))
                .await
                .unwrap_err(),
            "InvalidRequest",
        ),
        (
            client
                .transcription()
                .start(TranscriptionRequest::new(
                    aai,
                    MediaAsset::provider_ref("openai", "file_1", "audio/mpeg"),
                ))
                .await
                .unwrap_err(),
            "InvalidRequest",
        ),
        (
            client
                .transcription()
                .generate(TranscriptionRequest::new(
                    oai.transcription("gpt-transcribe"),
                    MediaAsset::bytes(vec![1, 2, 3], "audio/x-unknown"),
                ))
                .await
                .unwrap_err(),
            "InvalidRequest",
        ),
        (
            client
                .transcription()
                .generate(TranscriptionRequest::new(
                    google::provider()
                        .api_key("test")
                        .transcription("gemini-3.6-flash"),
                    audio,
                ))
                .await
                .unwrap_err(),
            "Unsupported:transcription.model",
        ),
    ];

    for (err, expected) in cases {
        let actual = match err.reason() {
            AiErrorReason::Unsupported { operation, .. } => format!("Unsupported:{operation}"),
            AiErrorReason::InvalidRequest { .. } => "InvalidRequest".to_owned(),
            other => format!("Other:{other:?}"),
        };
        assert_eq!(actual, expected, "message was: {}", err.message());
    }
}

#[tokio::test]
async fn ignores_unknown_openai_tx_stream_events_and_fails_on_error_frame() {
    let failure = r#"{"type":"error","error":{"type":"server_error","code":"server_error","message":"The server had an error"}}"#;
    let bodies = Arc::new(Mutex::new(vec![
        sse_response(&[
            r#"{"type":"transcript.text.delta","delta":"Hi"}"#.into(),
            r#"{"type":"transcript.text.future","payload":1}"#.into(),
            r#"{"type":"transcript.text.done","text":"Hi"}"#.into(),
            "[DONE]".into(),
        ]),
        sse_response(&[
            r#"{"type":"transcript.text.delta","delta":"Hi"}"#.into(),
            failure.into(),
        ]),
    ]));
    let b = bodies.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |_: HttpRequest| {
            Ok(b.lock().unwrap().remove(0))
        })))
        .build()
        .unwrap();
    let model = openai::provider()
        .api_key("test")
        .base_url("https://openai.test/v1")
        .transcription("gpt-4o-mini-transcribe");

    let mut s1 = client
        .transcription()
        .stream(TranscriptionRequest::new(model.clone(), tiny_mp3()))
        .await
        .unwrap();
    let mut kinds = Vec::new();
    while let Some(ev) = s1.next().await {
        match ev.unwrap() {
            TranscriptionEvent::TextDelta { .. } => kinds.push("text-delta"),
            TranscriptionEvent::Finish(_) => kinds.push("finish"),
            _ => kinds.push("other"),
        }
    }
    assert_eq!(kinds, vec!["text-delta", "finish"]);

    let err = client
        .transcription()
        .stream(TranscriptionRequest::new(model, tiny_mp3()))
        .await
        .unwrap()
        .collect_response()
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Provider { body: Some(b), .. } if b == failure));
    assert!(err.message().contains("The server had an error"));
}

#[tokio::test]
async fn streams_whisper_1_as_single_finish_without_stream_form_field() {
    let bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let b = bodies.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            let txt = String::from_utf8_lossy(req.body.as_ref().unwrap()).into_owned();
            b.lock().unwrap().push(txt);
            Ok(json_response(
                200,
                json!({ "text": "Hello there.", "usage": { "type": "duration", "seconds": 2 } }),
            ))
        })))
        .build()
        .unwrap();

    let model = openai::provider()
        .api_key("test")
        .base_url("https://openai.test/v1")
        .transcription("whisper-1");

    let mut stream = client
        .transcription()
        .stream(TranscriptionRequest::new(model, tiny_mp3()))
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.unwrap());
    }

    assert!(!bodies.lock().unwrap()[0].contains("name=\"stream\""));
    assert_eq!(events.len(), 1);
    match &events[0] {
        TranscriptionEvent::Finish(done) => {
            assert_eq!(done.text, "Hello there.");
            assert_eq!(
                done.usage
                    .as_ref()
                    .and_then(|u| u.audio.as_ref())
                    .and_then(|a| a.input.as_ref())
                    .and_then(|m| m.seconds),
                Some(2.0)
            );
        }
        other => panic!("expected Finish, got {other:?}"),
    }
}

#[tokio::test]
async fn streams_diarized_segments_and_finishes_with_accumulated_segments() {
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let c = calls.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            c.lock()
                .unwrap()
                .push(String::from_utf8_lossy(req.body.as_ref().unwrap()).into_owned());
            Ok(sse_response(&[
                json!({ "type": "transcript.text.segment", "id": "seg_0", "text": " Hello", "start": 0.25, "end": 0.7, "speaker": "A" }).to_string(),
                json!({ "type": "transcript.text.segment", "id": "seg_1", "text": " there.", "start": 0.7, "end": 1.25, "speaker": "B" }).to_string(),
                json!({ "type": "transcript.text.done", "text": "Hello there.", "usage": { "type": "duration", "seconds": 2 } }).to_string(),
            ]))
        })))
        .build()
        .unwrap();

    let model = openai::provider()
        .api_key("test")
        .base_url("https://openai.test/v1")
        .transcription("gpt-4o-transcribe-diarize");

    let mut stream = client
        .transcription()
        .stream(TranscriptionRequest::new(model, tiny_mp3()).diarize(true))
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.unwrap());
    }

    let fields = parse_multipart_fields(&calls.lock().unwrap()[0]);
    assert!(fields.contains(&("model".into(), "gpt-4o-transcribe-diarize".into())));
    assert!(fields.contains(&("response_format".into(), "diarized_json".into())));
    assert!(fields.contains(&("chunking_strategy".into(), "auto".into())));
    assert!(fields.contains(&("stream".into(), "true".into())));

    assert_eq!(events.len(), 3);
    assert!(
        matches!(&events[0], TranscriptionEvent::Segment { segment } if segment.text == "Hello" && segment.speaker.as_deref() == Some("A"))
    );
    assert!(
        matches!(&events[1], TranscriptionEvent::Segment { segment } if segment.text == "there." && segment.speaker.as_deref() == Some("B"))
    );
    match &events[2] {
        TranscriptionEvent::Finish(done) => {
            assert_eq!(done.text, "Hello there.");
            assert_eq!(done.segments.as_ref().unwrap().len(), 2);
        }
        other => panic!("expected Finish, got {other:?}"),
    }
}

#[tokio::test]
async fn requests_whisper_1_segment_timestamps_as_verbose_json() {
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let c = calls.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            c.lock()
                .unwrap()
                .push(String::from_utf8_lossy(req.body.as_ref().unwrap()).into_owned());
            Ok(json_response(
                200,
                json!({
                    "text": "Hello there.",
                    "language": "English",
                    "duration": 1.25,
                    "segments": [
                        { "id": 0, "text": " Hello", "start": 0.25, "end": 0.7 },
                        { "id": 1, "text": " there.", "start": 0.7, "end": 1.25 }
                    ],
                    "usage": { "type": "duration", "seconds": 2 }
                }),
            ))
        })))
        .build()
        .unwrap();

    let model = openai::provider()
        .api_key("test")
        .base_url("https://openai.test/v1")
        .transcription("whisper-1");

    let response = client
        .transcription()
        .generate(
            TranscriptionRequest::new(model, tiny_mp3())
                .timestamps(TranscriptionTimestamps::Segment),
        )
        .await
        .unwrap();

    let fields = parse_multipart_fields(&calls.lock().unwrap()[0]);
    assert!(fields.contains(&("model".into(), "whisper-1".into())));
    assert!(fields.contains(&("response_format".into(), "verbose_json".into())));
    assert!(fields.contains(&("timestamp_granularities[]".into(), "segment".into())));
    assert!(!fields.iter().any(|(k, _)| k == "stream"));

    assert_eq!(response.text, "Hello there.");
    assert_eq!(response.language.as_deref(), Some("english"));
    assert_eq!(response.duration_seconds, Some(1.25));
    let segs = response.segments.unwrap();
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[0].text, "Hello");
    assert_eq!(segs[1].text, "there.");
}

#[tokio::test]
async fn fails_openai_tx_stream_ending_without_done_as_incomplete() {
    let client = Client::builder()
        .transport(Arc::new(FnTransport(|_: HttpRequest| {
            Ok(sse_response(&[
                json!({ "type": "transcript.text.delta", "delta": "Hel" }).to_string(),
            ]))
        })))
        .build()
        .unwrap();
    let model = openai::provider()
        .api_key("test")
        .base_url("https://openai.test/v1")
        .transcription("gpt-4o-mini-transcribe");

    let mut stream = client
        .transcription()
        .stream(TranscriptionRequest::new(model, tiny_mp3()))
        .await
        .unwrap();
    let first = stream.next().await.unwrap().unwrap();
    assert!(matches!(first, TranscriptionEvent::TextDelta { text } if text == "Hel"));
    let err = stream.next().await.unwrap().unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    assert_eq!(err.status(), Some(200));
}

#[tokio::test]
async fn deepgram_url_source_sends_json_body_and_repeats_array_query_params() {
    let calls = Arc::new(Mutex::new(Vec::<HttpRequest>::new()));
    let c = calls.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            c.lock().unwrap().push(req);
            Ok(json_response(
                200,
                json!({
                    "metadata": { "request_id": "dg_1", "duration": 2 },
                    "results": { "channels": [{ "alternatives": [{ "transcript": "Hello there." }] }] }
                }),
            ))
        })))
        .build()
        .unwrap();
    let model = deepgram::provider()
        .api_key("test")
        .base_url("https://deepgram.test")
        .transcription("nova-3");

    let response = client
        .transcription()
        .generate(
            TranscriptionRequest::new(
                model,
                MediaAsset::url("https://a.test/call.mp3", "audio/mpeg"),
            )
            .language("en")
            .native_entry("keyterm", json!(["OpenCode", "Effect"])),
        )
        .await
        .unwrap();

    let recorded = calls.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let url = url::Url::parse(&recorded[0].url).unwrap();
    assert_eq!(
        format!(
            "{}://{}{}",
            url.scheme(),
            url.host_str().unwrap(),
            url.path()
        ),
        "https://deepgram.test/v1/listen"
    );
    let params: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(
        params,
        vec![
            ("model".into(), "nova-3".into()),
            ("smart_format".into(), "true".into()),
            ("language".into(), "en".into()),
            ("keyterm".into(), "OpenCode".into()),
            ("keyterm".into(), "Effect".into()),
        ]
    );
    assert_eq!(
        recorded[0].headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    let body: Value = serde_json::from_slice(recorded[0].body.as_ref().unwrap()).unwrap();
    assert_eq!(body, json!({ "url": "https://a.test/call.mp3" }));
    assert_eq!(response.text, "Hello there.");
    assert_eq!(
        response
            .native
            .unwrap()
            .get("deepgram")
            .unwrap()
            .get("requestId")
            .and_then(Value::as_str),
        Some("dg_1")
    );
}

#[tokio::test(start_paused = true)]
async fn transcribes_assemblyai_url_without_uploading_first() {
    let calls = Arc::new(Mutex::new(Vec::<(String, String, String)>::new()));
    let c = calls.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            let body = req
                .body
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            let method = req.method.clone();
            c.lock().unwrap().push((method.clone(), req.url, body));
            if method == "POST" {
                Ok(json_response(200, json!({ "id": "tr_1", "status": "queued" })))
            } else {
                Ok(json_response(
                    200,
                    json!({ "id": "tr_1", "status": "completed", "text": "Hello there.", "audio_duration": 2 }),
                ))
            }
        })))
        .build()
        .unwrap();
    let model = assemblyai::provider()
        .api_key("aai-key")
        .base_url("https://assemblyai.test")
        .transcription("universal-3-5-pro");

    let response = client
        .transcription()
        .generate(TranscriptionRequest::new(
            model,
            MediaAsset::url("https://a.test/call.mp3", "audio/mpeg"),
        ))
        .await
        .unwrap();

    let recorded = calls.lock().unwrap();
    let endpoints: Vec<String> = recorded
        .iter()
        .map(|(m, u, _)| format!("{m} {u}"))
        .collect();
    assert_eq!(
        endpoints,
        vec![
            "POST https://assemblyai.test/v2/transcript",
            "GET https://assemblyai.test/v2/transcript/tr_1",
            "GET https://assemblyai.test/v2/transcript/tr_1",
        ]
    );
    let req_body: Value = serde_json::from_str(&recorded[0].2).unwrap();
    assert_eq!(
        req_body,
        json!({
            "audio_url": "https://a.test/call.mp3",
            "speech_models": ["universal-3-5-pro"],
            "language_detection": true
        })
    );
    assert_eq!(response.text, "Hello there.");
}

#[tokio::test]
async fn uploads_inline_audio_to_assemblyai_reads_job_by_id_and_surfaces_failures() {
    let failed_json =
        json!({ "id": "tr_2", "status": "error", "error": "Audio file could not be decoded" })
            .to_string();
    let calls = Arc::new(Mutex::new(
        Vec::<(String, String, Option<String>, String)>::new(),
    ));
    let c = calls.clone();
    let f = failed_json.clone();
    let tr1_polls = Arc::new(AtomicUsize::new(0));
    let p = tr1_polls.clone();

    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            let body = req
                .body
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            let auth = req.headers.get("authorization").cloned();
            let url = req.url.clone();
            let method = req.method.clone();
            c.lock().unwrap().push((method.clone(), url.clone(), auth, body));

            if url.ends_with("/tr_2") {
                return Ok(json_response(200, serde_json::from_str(&f).unwrap()));
            }
            if url.ends_with("/v2/upload") {
                return Ok(json_response(200, json!({ "upload_url": "https://cdn.assemblyai.test/upload/1" })));
            }
            if method == "POST" {
                return Ok(json_response(200, json!({ "id": "tr_1", "status": "queued" })));
            }
            let n = p.fetch_add(1, Ordering::SeqCst) + 1;
            if n < 3 {
                Ok(json_response(200, json!({ "id": "tr_1", "status": "processing" })))
            } else {
                Ok(json_response(
                    200,
                    json!({
                        "id": "tr_1",
                        "status": "completed",
                        "text": "Hello there.",
                        "words": [
                            { "text": "Hello", "start": 250, "end": 700, "confidence": 0.9, "speaker": "A" },
                            { "text": "there.", "start": 700, "end": 1250, "confidence": 0.8, "speaker": "B" }
                        ],
                        "utterances": [
                            { "text": "Hello", "start": 250, "end": 700, "speaker": "A" },
                            { "text": "there.", "start": 700, "end": 1250, "speaker": "B" }
                        ],
                        "language_code": "en_us",
                        "audio_duration": 2
                    }),
                ))
            }
        })))
        .build()
        .unwrap();

    let model = assemblyai::provider()
        .api_key("aai-key")
        .base_url("https://assemblyai.test")
        .transcription("universal-3-5-pro");

    let job = client
        .transcription()
        .start(
            TranscriptionRequest::new(model.clone(), tiny_mp3())
                .diarize(true)
                .speakers(NonZeroU32::new(2).unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(job.id, "tr_1");
    assert!(
        client
            .transcription()
            .status(&model, &job.id)
            .await
            .unwrap()
            .is_running()
    );
    assert!(
        client
            .transcription()
            .status(&model, &job.id)
            .await
            .unwrap()
            .is_running()
    );
    let response = client
        .transcription()
        .result(&model, &job.id)
        .await
        .unwrap();
    assert!(
        client
            .transcription()
            .status(&model, "tr_2")
            .await
            .unwrap()
            .is_failed()
    );
    let failure = client
        .transcription()
        .result(&model, "tr_2")
        .await
        .unwrap_err();

    let recorded = calls.lock().unwrap();
    assert_eq!(recorded[0].0, "POST");
    assert_eq!(recorded[0].1, "https://assemblyai.test/v2/upload");
    assert_eq!(recorded[0].2.as_deref(), Some("aai-key"));
    assert_eq!(recorded[1].0, "POST");
    assert_eq!(recorded[1].1, "https://assemblyai.test/v2/transcript");
    assert_eq!(recorded[1].2.as_deref(), Some("aai-key"));
    let sub_body: Value = serde_json::from_str(&recorded[1].3).unwrap();
    assert_eq!(
        sub_body,
        json!({
            "audio_url": "https://cdn.assemblyai.test/upload/1",
            "speech_models": ["universal-3-5-pro"],
            "language_detection": true,
            "speaker_labels": true,
            "speakers_expected": 2
        })
    );

    let segs = response.segments.unwrap();
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[0].start_seconds, 0.25);
    assert_eq!(segs[0].end_seconds, 0.7);
    assert_eq!(segs[0].speaker.as_deref(), Some("A"));
    let words = response.words.unwrap();
    assert_eq!(words[1].confidence, Some(0.8));
    assert_eq!(response.language.as_deref(), Some("en_us"));
    assert!(
        matches!(failure.reason(), AiErrorReason::Provider { body: Some(b), .. } if b == &failed_json)
    );
}

#[tokio::test]
async fn enables_assemblyai_speaker_labels_when_only_speakers_given() {
    let body_seen = Arc::new(Mutex::new(None::<Value>));
    let bs = body_seen.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            *bs.lock().unwrap() = Some(serde_json::from_slice(req.body.as_ref().unwrap()).unwrap());
            Ok(json_response(
                200,
                json!({ "id": "tr_1", "status": "queued" }),
            ))
        })))
        .build()
        .unwrap();
    let model = assemblyai::provider()
        .api_key("aai-key")
        .base_url("https://assemblyai.test")
        .transcription("universal-3-5-pro");

    client
        .transcription()
        .start(
            TranscriptionRequest::new(
                model,
                MediaAsset::url("https://a.test/call.mp3", "audio/mpeg"),
            )
            .speakers(NonZeroU32::new(2).unwrap()),
        )
        .await
        .unwrap();

    assert_eq!(
        body_seen.lock().unwrap().clone().unwrap(),
        json!({
            "audio_url": "https://a.test/call.mp3",
            "speech_models": ["universal-3-5-pro"],
            "language_detection": true,
            "speaker_labels": true,
            "speakers_expected": 2
        })
    );
}

#[tokio::test]
async fn rejects_elevenlabs_prompts_webhooks_multichannel_untimed_diarization_and_refs() {
    let client = panic_client();
    let el = elevenlabs::provider()
        .api_key("test")
        .base_url("https://elevenlabs.test")
        .transcription("scribe_v2");
    let audio = tiny_mp3();

    let mut mc = Map::new();
    mc.insert("use_multi_channel".into(), json!(true));

    let cases = vec![
        (
            client
                .transcription()
                .generate(TranscriptionRequest::new(el.clone(), audio.clone()).prompt("OpenCode"))
                .await
                .unwrap_err(),
            "Unsupported:media.prompt",
        ),
        (
            client
                .transcription()
                .generate(
                    TranscriptionRequest::new(el.clone(), audio.clone())
                        .native_entry("webhook", true),
                )
                .await
                .unwrap_err(),
            "Unsupported:transcription.webhook",
        ),
        (
            client
                .transcription()
                .generate(
                    TranscriptionRequest::new(el.clone(), audio.clone())
                        .http(HttpOptions::default().body(mc)),
                )
                .await
                .unwrap_err(),
            "Unsupported:transcription.multichannel",
        ),
        (
            client
                .transcription()
                .generate(
                    TranscriptionRequest::new(el.clone(), audio)
                        .diarize(true)
                        .native_entry("timestamps_granularity", "none"),
                )
                .await
                .unwrap_err(),
            "Unsupported:media.timestamps",
        ),
        (
            client
                .transcription()
                .generate(TranscriptionRequest::new(
                    el,
                    MediaAsset::provider_ref("elevenlabs", "file_1", "audio/mpeg"),
                ))
                .await
                .unwrap_err(),
            "InvalidRequest",
        ),
    ];

    for (err, expected) in cases {
        let actual = match err.reason() {
            AiErrorReason::Unsupported { operation, .. } => format!("Unsupported:{operation}"),
            AiErrorReason::InvalidRequest { .. } => "InvalidRequest".to_owned(),
            other => format!("Other:{other:?}"),
        };
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn sends_elevenlabs_url_as_source_url_and_groups_diarized_speaker_turns() {
    let seen = Arc::new(Mutex::new(None::<HttpRequest>));
    let s = seen.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            *s.lock().unwrap() = Some(req);
            Ok(json_response(
                200,
                json!({
                    "language_code": "ENG",
                    "text": "Ready? (laughs) Yes. Go",
                    "words": [
                        { "text": "Ready?", "type": "word", "start": 0.0, "end": 0.5, "speaker_id": "speaker_0", "logprob": 0.0 },
                        { "text": " ", "type": "spacing", "start": 0.5, "end": 0.6, "speaker_id": "speaker_0", "logprob": 0.0 },
                        { "text": "(laughs)", "type": "audio_event", "start": 0.6, "end": 1.0, "speaker_id": "speaker_0", "logprob": 0.0 },
                        { "text": " ", "type": "spacing", "start": 1.0, "end": 1.1, "speaker_id": "speaker_0", "logprob": 0.0 },
                        { "text": "Yes.", "type": "word", "start": 1.2, "end": 1.5, "speaker_id": "speaker_1", "logprob": 0.0 },
                        { "text": " ", "type": "spacing", "start": 1.5, "end": 1.6, "speaker_id": "speaker_1", "logprob": 0.0 },
                        { "text": "Go", "type": "word", "start": 1.6, "end": 1.9, "speaker_id": "speaker_0", "logprob": 0.0 }
                    ],
                    "transcription_id": "tr_1",
                    "audio_duration_secs": 2
                }),
            ))
        })))
        .build()
        .unwrap();
    let el = elevenlabs::provider()
        .api_key("test")
        .base_url("https://elevenlabs.test")
        .transcription("scribe_v2");

    let response = client
        .transcription()
        .generate(
            TranscriptionRequest::new(el, MediaAsset::url("https://a.test/call.mp3", "audio/mpeg"))
                .language("en")
                .speakers(NonZeroU32::new(2).unwrap())
                .native_entry("keyterms", json!(["OpenCode", "Scribe"]))
                .native_entry("tag_audio_events", true)
                .native_entry("diarize", false),
        )
        .await
        .unwrap();

    let req = seen.lock().unwrap().take().unwrap();
    assert_eq!(req.url, "https://elevenlabs.test/v1/speech-to-text");
    assert_eq!(
        req.headers.get("xi-api-key").map(String::as_str),
        Some("test")
    );
    let body_text = String::from_utf8_lossy(req.body.as_ref().unwrap()).into_owned();
    let fields = parse_multipart_fields(&body_text);
    assert_eq!(
        fields,
        vec![
            ("model_id".into(), "scribe_v2".into()),
            ("source_url".into(), "https://a.test/call.mp3".into()),
            ("language_code".into(), "en".into()),
            ("diarize".into(), "true".into()),
            ("num_speakers".into(), "2".into()),
            ("keyterms".into(), "OpenCode".into()),
            ("keyterms".into(), "Scribe".into()),
            ("tag_audio_events".into(), "true".into()),
        ]
    );

    let segs = response.segments.unwrap();
    assert_eq!(segs.len(), 3);
    assert_eq!(segs[0].text, "Ready?");
    assert_eq!(segs[0].speaker.as_deref(), Some("speaker_0"));
    assert_eq!(segs[1].text, "Yes.");
    assert_eq!(segs[1].speaker.as_deref(), Some("speaker_1"));
    assert_eq!(segs[2].text, "Go");
    assert_eq!(segs[2].speaker.as_deref(), Some("speaker_0"));
    let words = response.words.unwrap();
    assert_eq!(words.len(), 3);
    assert_eq!(words[0].confidence, Some(1.0));
    assert_eq!(response.language.as_deref(), Some("eng"));
}

#[tokio::test]
async fn fails_assemblyai_cancel_as_unsupported_without_network() {
    let client = panic_client();
    let aai = assemblyai::provider()
        .api_key("aai-key")
        .base_url("https://assemblyai.test")
        .transcription("universal-3-5-pro");

    let err = client
        .transcription()
        .cancel(&aai, "tr_1")
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Unsupported { operation, .. } if operation == "transcription.cancel"
    ));
}

#[tokio::test]
async fn rejects_reading_assemblyai_result_before_finished_with_job_incomplete() {
    let body = json!({ "id": "tr_1", "status": "processing" });
    let expected_body = serde_json::to_string(&body).unwrap();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |_: HttpRequest| {
            Ok(json_response(200, body.clone()))
        })))
        .build()
        .unwrap();
    let aai = assemblyai::provider()
        .api_key("aai-key")
        .base_url("https://assemblyai.test")
        .transcription("universal-3-5-pro");

    let err = client
        .transcription()
        .result(&aai, "tr_1")
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::JobIncomplete {
            state: JobIncompleteState::Running,
            job_id,
            body: Some(b),
            http: Some(h),
            ..
        } if job_id == "tr_1" && b == &expected_body && h.status == 200
    ));
    assert_eq!(
        err.message(),
        "AssemblyAI generation tr_1 has not finished; await it before reading the result"
    );
}

// ===========================================================================
// Fake-Clock Polling Tests Ported from `packages/ai/test/generation.test.ts`
// ===========================================================================

#[tokio::test(start_paused = true)]
async fn polling_running_to_completed_and_already_completed() {
    let polls = Arc::new(AtomicUsize::new(0));
    let p = polls.clone();
    let res = poll_wait(
        StartedJob {
            id: "gen_1".into(),
            status: JobStatus::Running { progress: None },
        },
        PollConfig::new().interval(Duration::from_secs(1)),
        move || {
            let n = p.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if n < 3 {
                    Ok(JobStatus::Running {
                        progress: Some(n as f64 / 3.0),
                    })
                } else {
                    Ok(JobStatus::Completed)
                }
            }
        },
        || async { Ok::<_, AiError>("done") },
    )
    .await
    .unwrap();
    assert_eq!(res, "done");
    assert_eq!(polls.load(Ordering::SeqCst), 3);

    // Already completed skips polling altogether.
    let skipped = Arc::new(AtomicUsize::new(0));
    let s = skipped.clone();
    let res2 = poll_wait(
        StartedJob {
            id: "gen_2".into(),
            status: JobStatus::Completed,
        },
        PollConfig::default(),
        move || {
            s.fetch_add(1, Ordering::SeqCst);
            async { Ok(JobStatus::Completed) }
        },
        || async { Ok::<_, AiError>("instant") },
    )
    .await
    .unwrap();
    assert_eq!(res2, "instant");
    assert_eq!(skipped.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn polling_timeout_and_sub_millisecond_timeout_non_retryable() {
    let polls = Arc::new(AtomicUsize::new(0));
    let p = polls.clone();
    let err = poll_wait(
        StartedJob {
            id: "gen_1".into(),
            status: JobStatus::Running { progress: None },
        },
        PollConfig::new()
            .interval(Duration::from_secs(1))
            .timeout(Duration::from_secs(5)),
        move || {
            p.fetch_add(1, Ordering::SeqCst);
            async { Ok(JobStatus::Running { progress: None }) }
        },
        || async { Ok::<_, AiError>("never") },
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Poll),
            timeout_ms: Some(5000),
            ..
        }
    ));
    assert!(err.message().contains("gen_1"));
    assert!(!err.is_retryable());
    assert!(polls.load(Ordering::SeqCst) > 1);

    // Sub-millisecond timeout rounds up to 1ms.
    let sub_err = poll_wait(
        StartedJob {
            id: "gen_sub".into(),
            status: JobStatus::Running { progress: None },
        },
        PollConfig::new()
            .interval(Duration::from_secs(1))
            .timeout(Duration::from_micros(500)),
        || async { Ok(JobStatus::Running { progress: None }) },
        || async { Ok::<_, AiError>("never") },
    )
    .await
    .unwrap_err();
    assert!(matches!(
        sub_err.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Poll),
            timeout_ms: Some(1),
            ..
        }
    ));
    assert!(!sub_err.is_retryable());
}

#[tokio::test(start_paused = true)]
async fn poll_stream_emits_progress_handles_hang_and_long_interval() {
    // 1. Progress events followed by expanded result
    let polls = Arc::new(AtomicUsize::new(0));
    let p = polls.clone();
    let mut s = poll_stream(
        StartedJob {
            id: "gen_1".into(),
            status: JobStatus::Running { progress: None },
        },
        PollConfig::new().interval(Duration::from_secs(1)),
        |r: String| vec![TranscriptionEvent::TextDelta { text: r }],
        move || {
            let n = p.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if n < 3 {
                    Ok(JobStatus::Running {
                        progress: Some(n as f64 / 3.0),
                    })
                } else {
                    Ok(JobStatus::Completed)
                }
            }
        },
        || async { Ok::<_, AiError>("done".to_owned()) },
    );
    let mut collected = Vec::new();
    while let Some(ev) = s.next().await {
        collected.push(ev.unwrap());
    }
    assert_eq!(
        collected,
        vec![
            TranscriptionEvent::GenerationProgress(ProgressEvent {
                id: "gen_1".into(),
                progress: Some(1.0 / 3.0),
            }),
            TranscriptionEvent::GenerationProgress(ProgressEvent {
                id: "gen_1".into(),
                progress: Some(2.0 / 3.0),
            }),
            TranscriptionEvent::TextDelta {
                text: "done".into(),
            },
        ]
    );

    // 2. Hanging status poll still fails at deadline
    let mut s_hang = poll_stream(
        StartedJob {
            id: "gen_hang".into(),
            status: JobStatus::Running { progress: None },
        },
        PollConfig::new()
            .interval(Duration::from_secs(1))
            .timeout(Duration::from_secs(5)),
        |r: String| vec![TranscriptionEvent::TextDelta { text: r }],
        || async {
            futures_util::future::pending::<()>().await;
            Ok(JobStatus::Completed)
        },
        || async { Ok::<_, AiError>("never".to_owned()) },
    );
    let err = s_hang.next().await.unwrap().unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Poll),
            ..
        }
    ));

    // 3. Interval (30s) longer than timeout (10s) fails at deadline after 1 poll
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    let mut s_long = poll_stream(
        StartedJob {
            id: "gen_long".into(),
            status: JobStatus::Running { progress: None },
        },
        PollConfig::new()
            .interval(Duration::from_secs(30))
            .timeout(Duration::from_secs(10)),
        |r: String| vec![TranscriptionEvent::TextDelta { text: r }],
        move || {
            c.fetch_add(1, Ordering::SeqCst);
            async { Ok(JobStatus::Running { progress: None }) }
        },
        || async { Ok::<_, AiError>("never".to_owned()) },
    );
    let _first_progress = s_long.next().await.unwrap().unwrap();
    let err_long = s_long.next().await.unwrap().unwrap_err();
    assert!(matches!(err_long.reason(), AiErrorReason::Timeout { .. }));
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn queued_status_retries_transient_503_and_assemblyai_stream_emits_progress() {
    let get_hits = Arc::new(AtomicUsize::new(0));
    let gh = get_hits.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            if req.method == "POST" {
                return Ok(json_response(200, json!({ "id": "tr_retry", "status": "queued" })));
            }
            let n = gh.fetch_add(1, Ordering::SeqCst) + 1;
            match n {
                // First GET fails transiently (503) -> automatically retried by READ_RETRY!
                1 => Ok(json_response(503, json!({ "error": "temporarily unavailable" }))),
                // Retry succeeds -> still processing -> emits GenerationProgress!
                2 => Ok(json_response(200, json!({ "id": "tr_retry", "status": "processing" }))),
                // Next poll -> completed
                _ => Ok(json_response(
                    200,
                    json!({ "id": "tr_retry", "status": "completed", "text": "Recovered.", "audio_duration": 1.5 }),
                )),
            }
        })))
        .build()
        .unwrap();

    let aai = assemblyai::provider()
        .api_key("aai-key")
        .base_url("https://assemblyai.test")
        .transcription("universal-3-5-pro");

    let mut stream = client
        .transcription()
        .stream_with(
            TranscriptionRequest::new(
                aai,
                MediaAsset::url("https://a.test/call.mp3", "audio/mpeg"),
            ),
            AwaitOptions::new().poll(PollConfig::new().interval(Duration::from_secs(1))),
        )
        .await
        .unwrap();

    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.unwrap());
    }
    assert!(matches!(&events[0], TranscriptionEvent::GenerationProgress(p) if p.id == "tr_retry"));
    assert!(matches!(&events[1], TranscriptionEvent::Finish(done) if done.text == "Recovered."));
    assert_eq!(get_hits.load(Ordering::SeqCst), 4);
}

// ===========================================================================
// Media Sniffing & I/O Tests Ported from `packages/ai/test/media.test.ts`
// ===========================================================================

#[test]
fn detects_media_types_and_iso_bmff_brands_and_data_urls() {
    assert_eq!(
        detect_media_type(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0]),
        Some("image/png")
    );
    assert_eq!(
        detect_media_type(&[0xff, 0xd8, 0xff, 0xe0]),
        Some("image/jpeg")
    );
    assert_eq!(detect_media_type(b"GIF89a"), Some("image/gif"));
    assert_eq!(detect_media_type(b"RIFF\0\0\0\0WEBP"), Some("image/webp"));
    assert_eq!(detect_media_type(b"%PDF-1.7"), Some("application/pdf"));
    assert_eq!(detect_media_type(&[1, 2, 3]), None);
    assert_eq!(detect_media_type(b"ID3\x04"), Some("audio/mpeg"));
    assert_eq!(
        detect_media_type(&[0xff, 0xfb, 0x90, 0x64]),
        Some("audio/mpeg")
    );
    assert_eq!(
        detect_media_type(&[0xff, 0xf3, 0x90, 0x64]),
        Some("audio/mpeg")
    );
    assert_eq!(
        detect_media_type(&[0xff, 0xf1, 0x50, 0x80]),
        Some("audio/aac")
    );
    assert_eq!(
        detect_media_type(b"RIFF\0\0\0\0WAVEfmt "),
        Some("audio/wav")
    );
    assert_eq!(detect_media_type(b"OggS\0\x02"), Some("audio/ogg"));
    assert_eq!(detect_media_type(b"fLaC\0\0\0\x22"), Some("audio/flac"));
    assert_eq!(
        detect_media_type(b"FORM\0\0\0\0AIFFCOMM"),
        Some("audio/aiff")
    );
    assert_eq!(
        detect_media_type(b"RIFF\0\0\0\0AVI LIST"),
        Some("video/x-msvideo")
    );
    assert_eq!(detect_media_type(&[0xff, 0xfe, 0x61, 0x00]), None);

    // Ogg Theora video
    let mut ogg_theora = vec![b'O', b'g', b'g', b'S', 0, 2];
    ogg_theora.resize(28, 0);
    ogg_theora.extend_from_slice(b"\x80theora");
    assert_eq!(detect_media_type(&ogg_theora), Some("video/ogg"));

    // ISO-BMFF brands
    let from_hex = |hex: &str| -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    };
    assert_eq!(
        detect_media_type(&from_hex(
            "000000206674797061766966000000004d695072617669666d6961666d696631"
        )),
        Some("image/avif")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "00000018667479706d69663100000000617669666d69663100000000"
        )),
        Some("image/avif")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "00000018667479706d69663100000000686569636d69663100000000"
        )),
        Some("image/heic")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "000000206674797069736f6d0000020069736f6d69736f32617663316d703431"
        )),
        Some("video/mp4")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "00000014667479707174202000000200717420200000000877696465"
        )),
        Some("video/quicktime")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "0000001c667479704d344120000002004d34412069736f6d69736f3200000008"
        )),
        Some("audio/mp4")
    );

    // Data URLs
    let jpeg = MediaAsset::from_data_url("data:image/jpeg;base64,/9j/").unwrap();
    assert_eq!(jpeg.media_type, "image/jpeg");
    assert_eq!(jpeg.kind(), MediaKind::Image);
    let text = MediaAsset::from_data_url("data:text/plain;charset=utf-8;base64,aGk=").unwrap();
    assert_eq!(text.media_type, "text/plain");
    assert!(MediaAsset::from_data_url("https://example.test/a.png").is_none());
    assert!(MediaAsset::from_data_url("data:image/png,rawtext").is_none());
}

#[tokio::test]
async fn client_file_bytes_and_atomic_write_preserve_existing_file_on_download_failure() {
    let client = Client::builder()
        .transport(Arc::new(FnTransport(|req: HttpRequest| {
            if req.url.ends_with("/ok.mp4") {
                let mut headers = BTreeMap::new();
                headers.insert("content-type".into(), "video/mp4".into());
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(futures_util::stream::iter([Ok(Bytes::from_static(&[
                        7, 8, 9,
                    ]))])),
                })
            } else {
                Ok(json_response(
                    404,
                    json!({ "error": { "message": "file expired" } }),
                ))
            }
        })))
        .build()
        .unwrap();

    let dir = std::env::temp_dir().join(format!("opencode-ai-media-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let src = dir.join("source.bin");
    std::fs::write(&src, b"ID3\x04\x00\x00").unwrap();
    let asset = client.file(&src).await.unwrap();
    assert_eq!(asset.media_type, "audio/mpeg");

    let target = dir.join("clip.mp4");
    client
        .write(
            &MediaAsset::url("https://cdn.example.test/ok.mp4", "video/mp4"),
            &target,
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), vec![7, 8, 9]);

    let err = client
        .write(
            &MediaAsset::url("https://cdn.example.test/expired.mp4", "video/mp4"),
            &target,
        )
        .await
        .unwrap_err();
    assert_eq!(err.status(), Some(404));
    assert!(err.message().contains("file expired"));
    assert_eq!(std::fs::read(&target).unwrap(), vec![7, 8, 9]);

    // Ref cannot be materialized
    let ref_err = client
        .bytes(&MediaAsset::provider_ref("openai", "file_1", "audio/mpeg"))
        .await
        .unwrap_err();
    assert!(matches!(
        ref_err.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    // Base64 decoding works and rejects invalid base64
    let b64 = MediaAsset::base64(STANDARD.encode([4u8, 5, 6]), "audio/mpeg");
    assert_eq!(client.bytes(&b64).await.unwrap().as_ref(), &[4, 5, 6]);
    let bad = client
        .bytes(&MediaAsset::base64("not base64!", "audio/mpeg"))
        .await
        .unwrap_err();
    assert!(matches!(bad.reason(), AiErrorReason::InvalidRequest { .. }));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn opencode_compat_vertex_transcription_and_google_max_tokens_partial() {
    let seen = Arc::new(Mutex::new(Vec::<(String, BTreeMap<String, String>)>::new()));
    let s = seen.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            s.lock().unwrap().push((req.url.clone(), req.headers.clone()));
            if req.url.contains("generateContent") {
                Ok(json_response(
                    200,
                    json!({
                        "candidates": [{
                            "content": { "parts": [{ "audioTranscription": { "text": "Cut off" } }] },
                            "finishReason": "MAX_TOKENS"
                        }]
                    }),
                ))
            } else {
                Ok(json_response(200, json!({ "text": "Hi." })))
            }
        })))
        .build()
        .unwrap();

    // OpenCode transcription endpoint
    let oc = opencode::provider()
        .api_key("oc-key")
        .transcription("gpt-4o-mini-transcribe");
    assert_eq!(
        client
            .transcription()
            .generate(TranscriptionRequest::new(oc, tiny_mp3()))
            .await
            .unwrap()
            .text,
        "Hi."
    );

    // OpenAI-compatible transcription endpoint
    let compat = openai_compatible::provider("https://compat.test/v1")
        .api_key("compat-key")
        .transcription("whisper-1");
    assert_eq!(
        client
            .transcription()
            .generate(TranscriptionRequest::new(compat, tiny_mp3()))
            .await
            .unwrap()
            .text,
        "Hi."
    );

    // Vertex transcription hitting MAX_TOKENS returns Incomplete with partial text
    let vertex = google_vertex::provider()
        .project("proj")
        .location("global")
        .access_token("v-tok")
        .build()
        .transcription("gemini-3.5-transcribe");
    let err = client
        .transcription()
        .generate(TranscriptionRequest::new(vertex, tiny_mp3()))
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Incomplete { finish, .. } if finish.reason == FinishReason::Length
    ));
    assert_eq!(err.partial().map(|p| p.text.as_str()), Some("Cut off"));

    let recorded = seen.lock().unwrap();
    assert_eq!(
        recorded[0].0,
        "https://opencode.ai/inference/openai/v1/audio/transcriptions"
    );
    assert_eq!(
        recorded[0].1.get("authorization").map(String::as_str),
        Some("Bearer oc-key")
    );
    assert_eq!(recorded[1].0, "https://compat.test/v1/audio/transcriptions");
    assert_eq!(
        recorded[2].0,
        "https://aiplatform.googleapis.com/v1beta1/projects/proj/locations/global/publishers/google/models/gemini-3.5-transcribe:generateContent"
    );
    assert_eq!(
        recorded[2].1.get("authorization").map(String::as_str),
        Some("Bearer v-tok")
    );
}

#[tokio::test(start_paused = true)]
async fn poll_wait_surfaces_route_failure_and_abort_drops_cleanly() {
    let polls = Arc::new(AtomicUsize::new(0));
    let p = polls.clone();
    let err = poll_wait(
        StartedJob {
            id: "gen_fail".into(),
            status: JobStatus::Running { progress: None },
        },
        PollConfig::new().interval(Duration::from_secs(1)),
        move || {
            let n = p.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if n == 1 {
                    Ok(JobStatus::Running {
                        progress: Some(0.5),
                    })
                } else {
                    Ok(JobStatus::Failed {
                        error: AiError::invalid_output("test", "Generation ended failed", None),
                    })
                }
            }
        },
        || async {
            Err::<String, _>(AiError::invalid_output(
                "test",
                "Generation ended failed",
                None,
            ))
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    assert!(err.message().contains("Generation ended failed"));

    // Aborting a hung poll via `tokio::select!` / drop terminates cleanly without blocking.
    let started = StartedJob {
        id: "gen_abort".into(),
        status: JobStatus::Running { progress: None },
    };
    let aborted = tokio::select! {
        _ = poll_wait(
            started,
            PollConfig::new().interval(Duration::from_secs(10)),
            || async {
                futures_util::future::pending::<()>().await;
                Ok(JobStatus::Completed)
            },
            || async { Ok::<_, AiError>("never") },
        ) => false,
        _ = tokio::time::sleep(Duration::from_millis(5)) => true,
    };
    assert!(aborted);
}

#[tokio::test(start_paused = true)]
async fn transcription_headers_timeout_fires_with_fake_clock() {
    struct HangingTransport;
    impl Transport for HangingTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            Box::pin(async {
                futures_util::future::pending::<()>().await;
                unreachable!()
            })
        }
    }

    let client = Client::builder()
        .transport(Arc::new(HangingTransport))
        .build()
        .unwrap();
    let model = deepgram::provider()
        .api_key("test")
        .base_url("https://deepgram.test")
        .transcription("nova-3");

    let timeouts = opencode_ai::TimeoutConfig {
        headers: Some(opencode_ai::Timeout::Duration(Duration::from_secs(2))),
        ..opencode_ai::TimeoutConfig::default()
    };
    let err = client
        .transcription()
        .generate(
            TranscriptionRequest::new(model, tiny_mp3())
                .http(HttpOptions::default().timeout(timeouts)),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Headers),
            timeout_ms: Some(2000),
            ..
        }
    ));
    assert!(err.is_retryable());
}

#[tokio::test]
async fn unknown_native_options_pass_through_on_all_transcription_protocols() {
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let s = seen.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            let body = req
                .body
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            let url = req.url.clone();
            s.lock().unwrap().push((url.clone(), body));
            if url.contains("assemblyai.test") {
                Ok(json_response(200, json!({ "id": "tr_1", "status": "queued" })))
            } else if url.contains("google.test") {
                Ok(json_response(
                    200,
                    json!({
                        "candidates": [{
                            "content": { "parts": [{ "audioTranscription": { "text": "ok" } }] },
                            "finishReason": "STOP"
                        }]
                    }),
                ))
            } else if url.contains("deepgram.test") {
                Ok(json_response(
                    200,
                    json!({ "results": { "channels": [{ "alternatives": [{ "transcript": "ok" }] }] } }),
                ))
            } else {
                Ok(json_response(200, json!({ "text": "ok" })))
            }
        })))
        .build()
        .unwrap();

    // OpenAI multipart native pass-through
    let oai = openai::provider()
        .api_key("t")
        .base_url("https://openai.test/v1")
        .transcription("gpt-4o-mini-transcribe");
    client
        .transcription()
        .generate(TranscriptionRequest::new(oai, tiny_mp3()).native_entry("future_oai", "yes"))
        .await
        .unwrap();

    // ElevenLabs multipart native pass-through
    let el = elevenlabs::provider()
        .api_key("t")
        .base_url("https://elevenlabs.test")
        .transcription("scribe_v2");
    client
        .transcription()
        .generate(TranscriptionRequest::new(el, tiny_mp3()).native_entry("future_el", 42))
        .await
        .unwrap();

    // Deepgram query native pass-through
    let dg = deepgram::provider()
        .api_key("t")
        .base_url("https://deepgram.test")
        .transcription("nova-3");
    client
        .transcription()
        .generate(TranscriptionRequest::new(dg, tiny_mp3()).native_entry("future_dg", true))
        .await
        .unwrap();

    // AssemblyAI JSON native pass-through
    let aai = assemblyai::provider()
        .api_key("t")
        .base_url("https://assemblyai.test")
        .transcription("universal-3-5-pro");
    client
        .transcription()
        .start(
            TranscriptionRequest::new(aai, MediaAsset::url("https://a.test/a.mp3", "audio/mpeg"))
                .native_entry("future_aai", "v1"),
        )
        .await
        .unwrap();

    // Google generationConfig native pass-through
    let goog = google::provider()
        .api_key("t")
        .base_url("https://google.test/v1beta")
        .transcription("gemini-3.5-transcribe");
    client
        .transcription()
        .generate(
            TranscriptionRequest::new(goog, tiny_mp3())
                .native_entry("future_goog", json!({ "enabled": true })),
        )
        .await
        .unwrap();

    let recorded = seen.lock().unwrap();
    assert!(recorded[0].1.contains("name=\"future_oai\"\r\n\r\nyes"));
    assert!(recorded[1].1.contains("name=\"future_el\"\r\n\r\n42"));
    assert!(recorded[2].0.contains("future_dg=true"));
    let aai_body: Value = serde_json::from_str(&recorded[3].1).unwrap();
    assert_eq!(aai_body["future_aai"], "v1");
    let goog_body: Value = serde_json::from_str(&recorded[4].1).unwrap();
    assert_eq!(
        goog_body["generationConfig"]["future_goog"],
        json!({ "enabled": true })
    );
}

#[test]
fn transcription_speakers_rejects_zero_with_invalid_request() {
    let err = opencode_ai::SpeakerCount::new(0).unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert!(serde_json::from_str::<opencode_ai::SpeakerCount>("0").is_err());
    assert_eq!(
        serde_json::from_str::<opencode_ai::SpeakerCount>("2")
            .unwrap()
            .get(),
        2
    );
    assert_eq!(
        opencode_ai::SpeakerCount::from(NonZeroU32::new(3).unwrap()).get(),
        3
    );
}
