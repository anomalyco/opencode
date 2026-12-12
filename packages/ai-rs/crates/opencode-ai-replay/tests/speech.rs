//! Speech generation conformance (replaying ALL 10 TS speech cassettes IN PLACE) and unit tests
//! ported from `packages/ai/test/speech.test.ts` and `packages/ai/test/provider/*-speech.recorded.test.ts`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use opencode_ai::SpeechEventStream;
use opencode_ai::providers::{
    cartesia, deepgram, elevenlabs, google, google_vertex, openai, openai_compatible, xai,
};
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiErrorReason, Client, HttpOptions, ProviderProblem, RunOptions, SpeechEvent, SpeechRequest,
    SpeechVoice, middleware_fn,
};
use opencode_ai_replay::{CassetteTransport, RedactOptions, ReplayOptions};
use serde_json::{Map, json};

const TEXT: &str = "Hello from OpenCode.";
const ELEVENLABS_VOICE: &str = "JBFqnCBsd6RMkjVDRZzb";
const CARTESIA_VOICE: &str = "f786b574-daa5-4673-aa0c-cbe3e8534c02";

fn client_for(cassette: &str, options: ReplayOptions) -> (Client, CassetteTransport) {
    let transport = CassetteTransport::load(cassette, options).expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    (client, transport)
}

async fn collect_speech_checked(
    mut stream: opencode_ai::SpeechEventStream,
    client: &Client,
) -> (
    Vec<SpeechEvent>,
    opencode_ai::MediaAsset,
    Option<opencode_ai::Usage>,
) {
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.expect("speech event ok"));
    }
    let deltas: Vec<usize> = events
        .iter()
        .filter_map(|e| match e {
            SpeechEvent::AudioDelta { chunk } => Some(chunk.len()),
            _ => None,
        })
        .collect();
    assert!(!deltas.is_empty(), "expected at least one audio-delta");
    let finish_count = events
        .iter()
        .filter(|e| matches!(e, SpeechEvent::Finish(_)))
        .count();
    assert_eq!(finish_count, 1, "expected exactly one finish event");
    let (audio, usage) = match events.last().unwrap() {
        SpeechEvent::Finish(done) => (done.audio.clone(), done.usage.clone()),
        other => panic!("expected Finish as last event, got {other:?}"),
    };
    let bytes = client.media().bytes(&audio).await.unwrap();
    assert!(!bytes.is_empty());
    let delta_sum: usize = deltas.iter().sum();
    assert_eq!(bytes.len(), delta_sum);
    (events, audio, usage)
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

fn static_response(status: u16, content_type: &str, body: Vec<u8>) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), content_type.into());
    HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::iter([Ok(Bytes::from(body))])),
    }
}

fn chunked_response(status: u16, content_type: &str, chunks: Vec<Vec<u8>>) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), content_type.into());
    let items: Vec<std::result::Result<Bytes, TransportError>> =
        chunks.into_iter().map(|c| Ok(Bytes::from(c))).collect();
    HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::iter(items)),
    }
}

fn sse_body(frames: &[String]) -> Vec<u8> {
    let mut out = String::new();
    for f in frames {
        out.push_str("data: ");
        out.push_str(f);
        out.push_str("\n\n");
    }
    out.into_bytes()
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

// ===========================================================================
// Recorded Cassette Conformance Tests (10 / 10 Speech Cassettes)
// ===========================================================================

#[tokio::test]
async fn replays_openai_speech_generates_speech() {
    let (client, transport) =
        client_for("openai-speech/generates-speech", ReplayOptions::default());
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .speech("gpt-4o-mini-tts");

    let response = client
        .speech()
        .generate(SpeechRequest::new(model, TEXT).voice("coral"))
        .await
        .unwrap();

    assert_eq!(response.audio.media_type, "audio/mpeg");
    assert!(
        !client
            .media()
            .bytes(&response.audio)
            .await
            .unwrap()
            .is_empty()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_speech_streams_speech() {
    let (client, transport) = client_for(
        "openai-speech/streams-speech",
        ReplayOptions {
            chunk_size: Some(64),
            ..ReplayOptions::default()
        },
    );
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .speech("gpt-4o-mini-tts");

    let stream = client
        .speech()
        .stream(SpeechRequest::new(model, TEXT).voice("coral").format("pcm"))
        .await
        .unwrap();
    let (_, audio, usage) = collect_speech_checked(stream, &client).await;

    assert_eq!(audio.media_type, "audio/pcm");
    let info = audio.info.expect("pcm info");
    assert_eq!(info.encoding.as_deref(), Some("pcm_s16le"));
    assert_eq!(info.sample_rate, Some(24000));
    assert_eq!(info.channels, Some(1));
    let audio_out = usage
        .and_then(|u| u.audio)
        .and_then(|a| a.output)
        .and_then(|m| m.tokens)
        .unwrap_or(0);
    assert!(audio_out > 0);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_elevenlabs_speech_generates_speech() {
    let (client, transport) = client_for(
        "elevenlabs-speech/generates-speech",
        ReplayOptions {
            redact: RedactOptions {
                allow_response_headers: vec!["character-cost".into(), "request-id".into()],
                ..RedactOptions::default()
            },
            ..ReplayOptions::default()
        },
    );
    let model = elevenlabs::ElevenLabs::from_env()
        .api_key("fixture")
        .speech("eleven_flash_v2_5");

    let response = client
        .speech()
        .generate(SpeechRequest::new(model, TEXT).voice(ELEVENLABS_VOICE))
        .await
        .unwrap();

    assert_eq!(response.audio.media_type, "audio/mpeg");
    let info = response.audio.info.as_ref().expect("mp3 info");
    assert_eq!(info.format.as_deref(), Some("mp3"));
    assert_eq!(info.sample_rate, Some(44100));
    assert!(
        !client
            .media()
            .bytes(&response.audio)
            .await
            .unwrap()
            .is_empty()
    );
    let credits = response
        .usage
        .and_then(|u| u.experimental)
        .and_then(|e| e.plan_credits);
    assert_eq!(credits, Some(3.0));
    assert!(
        response
            .native
            .as_ref()
            .and_then(|n| n.get("elevenlabs"))
            .and_then(|e| e.get("requestId"))
            .is_some()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_elevenlabs_speech_streams_speech_with_timestamps() {
    let (client, transport) = client_for(
        "elevenlabs-speech/streams-speech-with-timestamps",
        ReplayOptions {
            redact: RedactOptions {
                allow_response_headers: vec!["character-cost".into(), "request-id".into()],
                ..RedactOptions::default()
            },
            chunk_size: Some(97),
            ..ReplayOptions::default()
        },
    );
    let model = elevenlabs::ElevenLabs::from_env()
        .api_key("fixture")
        .speech("eleven_flash_v2_5");

    let stream = client
        .speech()
        .stream(
            SpeechRequest::new(model, TEXT)
                .voice(ELEVENLABS_VOICE)
                .format("pcm")
                .timestamps(true),
        )
        .await
        .unwrap();
    let (events, audio, _) = collect_speech_checked(stream, &client).await;

    let timestamps: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SpeechEvent::Timestamps { items } => Some(items.as_slice()),
            _ => None,
        })
        .flatten()
        .collect();

    assert_eq!(audio.media_type, "audio/pcm");
    let info = audio.info.expect("pcm info");
    assert_eq!(info.encoding.as_deref(), Some("pcm_s16le"));
    assert_eq!(info.sample_rate, Some(24000));
    assert_eq!(info.channels, Some(1));
    let joined: String = timestamps.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(joined.trim(), TEXT);
    assert!(timestamps.iter().all(|t| t.end_seconds >= t.start_seconds));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_cartesia_speech_generates_speech() {
    let (client, transport) = client_for(
        "cartesia-speech/generates-speech",
        ReplayOptions {
            redact: RedactOptions {
                allow_request_headers: vec!["cartesia-version".into()],
                ..RedactOptions::default()
            },
            ..ReplayOptions::default()
        },
    );
    let model = cartesia::Cartesia::from_env()
        .api_key("fixture")
        .speech("sonic-3");

    let response = client
        .speech()
        .generate(
            SpeechRequest::new(model, TEXT)
                .voice(CARTESIA_VOICE)
                .format("mp3"),
        )
        .await
        .unwrap();

    assert_eq!(response.audio.media_type, "audio/mpeg");
    let info = response.audio.info.as_ref().expect("mp3 info");
    assert_eq!(info.format.as_deref(), Some("mp3"));
    assert_eq!(info.sample_rate, Some(44100));
    assert!(
        !client
            .media()
            .bytes(&response.audio)
            .await
            .unwrap()
            .is_empty()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_cartesia_speech_streams_speech_with_timestamps() {
    let (client, transport) = client_for(
        "cartesia-speech/streams-speech-with-timestamps",
        ReplayOptions {
            redact: RedactOptions {
                allow_request_headers: vec!["cartesia-version".into()],
                ..RedactOptions::default()
            },
            chunk_size: Some(73),
            ..ReplayOptions::default()
        },
    );
    let model = cartesia::Cartesia::from_env()
        .api_key("fixture")
        .speech("sonic-3");

    let stream = client
        .speech()
        .stream(
            SpeechRequest::new(model, TEXT)
                .voice(CARTESIA_VOICE)
                .timestamps(true)
                .provider_options(
                    opencode_ai::providers::cartesia::CartesiaSpeechOptions::default()
                        .sample_rate(24000),
                ),
        )
        .await
        .unwrap();
    let (events, audio, _) = collect_speech_checked(stream, &client).await;

    let words: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SpeechEvent::Timestamps { items } => Some(items.as_slice()),
            _ => None,
        })
        .flatten()
        .collect();

    assert_eq!(audio.media_type, "audio/pcm");
    let info = audio.info.expect("pcm info");
    assert_eq!(info.encoding.as_deref(), Some("pcm_s16le"));
    assert_eq!(info.sample_rate, Some(24000));
    assert_eq!(info.channels, Some(1));
    assert!(!words.is_empty());
    assert!(words.iter().all(|w| w.end_seconds >= w.start_seconds));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_deepgram_speech_generates_speech() {
    let (client, transport) = client_for(
        "deepgram-speech/generates-speech",
        ReplayOptions {
            redact: RedactOptions {
                allow_response_headers: vec![
                    "dg-char-count".into(),
                    "dg-request-id".into(),
                    "dg-model-name".into(),
                ],
                ..RedactOptions::default()
            },
            ..ReplayOptions::default()
        },
    );
    let model = deepgram::Deepgram::from_env()
        .api_key("fixture")
        .speech("aura-2-thalia-en");

    let response = client
        .speech()
        .generate(SpeechRequest::new(model, TEXT))
        .await
        .unwrap();

    assert_eq!(response.audio.media_type, "audio/mpeg");
    assert_eq!(
        response
            .audio
            .info
            .as_ref()
            .and_then(|i| i.format.as_deref()),
        Some("mp3")
    );
    assert!(
        !client
            .media()
            .bytes(&response.audio)
            .await
            .unwrap()
            .is_empty()
    );
    let chars = response
        .usage
        .and_then(|u| u.experimental)
        .and_then(|e| e.input_characters);
    assert_eq!(chars, Some(20));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_deepgram_speech_streams_speech() {
    let (client, transport) = client_for(
        "deepgram-speech/streams-speech",
        ReplayOptions {
            redact: RedactOptions {
                allow_response_headers: vec![
                    "dg-char-count".into(),
                    "dg-request-id".into(),
                    "dg-model-name".into(),
                ],
                ..RedactOptions::default()
            },
            ..ReplayOptions::default()
        },
    );
    let model = deepgram::Deepgram::from_env()
        .api_key("fixture")
        .speech("aura-2-thalia-en");

    let stream = client
        .speech()
        .stream(SpeechRequest::new(model, TEXT).format("pcm"))
        .await
        .unwrap();
    let (_, audio, usage) = collect_speech_checked(stream, &client).await;

    let info = audio.info.expect("pcm info");
    assert_eq!(info.format.as_deref(), Some("pcm"));
    assert_eq!(info.encoding.as_deref(), Some("pcm_s16le"));
    assert_eq!(info.sample_rate, Some(24000));
    assert_eq!(info.channels, Some(1));
    assert_eq!(
        usage
            .and_then(|u| u.experimental)
            .and_then(|e| e.input_characters),
        Some(20)
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_speech_generates_speech() {
    let (client, transport) =
        client_for("google-speech/generates-speech", ReplayOptions::default());
    let model = google::Google::from_env()
        .api_key("fixture")
        .speech("gemini-2.5-flash-preview-tts");

    let response = client
        .speech()
        .generate(SpeechRequest::new(model, format!("Say: {TEXT}")).voice("Kore"))
        .await
        .unwrap();

    assert!(
        response
            .audio
            .media_type
            .to_ascii_lowercase()
            .starts_with("audio/l16")
    );
    let info = response.audio.info.as_ref().expect("pcm info");
    assert_eq!(info.encoding.as_deref(), Some("pcm_s16le"));
    assert_eq!(info.sample_rate, Some(24000));
    assert_eq!(info.channels, Some(1));
    assert!(
        !client
            .media()
            .bytes(&response.audio)
            .await
            .unwrap()
            .is_empty()
    );
    let out_tokens = response
        .usage
        .and_then(|u| u.audio)
        .and_then(|a| a.output)
        .and_then(|m| m.tokens)
        .unwrap_or(0);
    assert!(out_tokens > 0);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_speech_streams_speech() {
    let (client, transport) = client_for(
        "google-speech/streams-speech",
        ReplayOptions {
            chunk_size: Some(113),
            ..ReplayOptions::default()
        },
    );
    let model = google::Google::from_env()
        .api_key("fixture")
        .speech("gemini-3.1-flash-tts-preview");

    let stream = client
        .speech()
        .stream(SpeechRequest::new(model, format!("Say: {TEXT}")).voice("Kore"))
        .await
        .unwrap();
    let (_, audio, usage) = collect_speech_checked(stream, &client).await;

    assert!(
        audio
            .media_type
            .to_ascii_lowercase()
            .starts_with("audio/l16")
    );
    let info = audio.info.expect("pcm info");
    assert_eq!(info.encoding.as_deref(), Some("pcm_s16le"));
    assert_eq!(info.sample_rate, Some(24000));
    assert_eq!(info.channels, Some(1));
    let out_tokens = usage
        .and_then(|u| u.audio)
        .and_then(|a| a.output)
        .and_then(|m| m.tokens)
        .unwrap_or(0);
    assert!(out_tokens > 0);
    transport.assert_exhausted();
}

// ===========================================================================
// Unit Tests Ported from `packages/ai/test/speech.test.ts`
// ===========================================================================

#[tokio::test]
async fn preserves_google_wav_output_instead_of_describing_as_raw_pcm() {
    let wav_bytes = b"RIFF....WAVEfmt ".to_vec();
    let body = serde_json::to_vec(&json!({
        "candidates": [{
            "content": {
                "parts": [{
                    "inlineData": {
                        "mimeType": "audio/wav",
                        "data": STANDARD.encode(&wav_bytes),
                    }
                }]
            },
            "finishReason": "STOP"
        }]
    }))
    .unwrap();

    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |_| {
            Ok(static_response(200, "application/json", body.clone()))
        })))
        .build()
        .unwrap();

    let model = google::Google::from_env()
        .api_key("test")
        .base_url("https://google.test/v1beta")
        .speech("gemini-3.8-flash-tts");

    let response = client
        .speech()
        .generate(SpeechRequest::new(model, "Hi"))
        .await
        .unwrap();

    assert_eq!(response.audio.media_type, "audio/wav");
    let info = response.audio.info.as_ref().expect("wav info");
    assert_eq!(info.format.as_deref(), Some("wav"));
    assert_eq!(info.encoding, None);
    assert_eq!(
        client
            .media()
            .bytes(&response.audio)
            .await
            .unwrap()
            .as_ref(),
        wav_bytes.as_slice()
    );
}

#[tokio::test]
async fn describes_openai_audio_in_format_request_body_actually_asked_for() {
    let client = Client::builder()
        .transport(Arc::new(FnTransport(|_| {
            Ok(static_response(200, "application/octet-stream", vec![1, 2]))
        })))
        .build()
        .unwrap();

    let model = openai::OpenAi::from_env()
        .api_key("test")
        .base_url("https://openai.test/v1")
        .speech("gpt-4o-mini-tts");

    let pcm = client
        .speech()
        .generate(
            SpeechRequest::new(model.clone(), "Hi")
                .format("mp3")
                .http(HttpOptions::default().body(json!({ "response_format": "pcm" }))),
        )
        .await
        .unwrap();

    let mut overlay = Map::new();
    overlay.insert("response_format".into(), json!("wav"));
    let wav = client
        .speech()
        .generate(SpeechRequest::new(model, "Hi").http(HttpOptions::default().body(overlay)))
        .await
        .unwrap();

    assert_eq!(pcm.audio.media_type, "audio/pcm");
    let pcm_info = pcm.audio.info.expect("pcm info");
    assert_eq!(pcm_info.format.as_deref(), Some("pcm"));
    assert_eq!(pcm_info.encoding.as_deref(), Some("pcm_s16le"));
    assert_eq!(pcm_info.sample_rate, Some(24000));
    assert_eq!(pcm_info.channels, Some(1));

    assert_eq!(wav.audio.media_type, "audio/wav");
    assert_eq!(wav.audio.info.unwrap().format.as_deref(), Some("wav"));
}

#[tokio::test]
async fn describes_deepgram_raw_encodings_in_default_wav_container() {
    let client = Client::builder()
        .transport(Arc::new(FnTransport(|_| {
            Ok(static_response(
                200,
                "audio/wav",
                b"RIFF....WAVEfmt ".to_vec(),
            ))
        })))
        .build()
        .unwrap();
    let model = deepgram::Deepgram::from_env()
        .api_key("test")
        .base_url("https://deepgram.test")
        .speech("aura-2-thalia-en");

    let response = client
        .speech()
        .generate(SpeechRequest::new(model, "Hi").provider_options(
            opencode_ai::providers::deepgram::DeepgramSpeechOptions::default().encoding("mulaw"),
        ))
        .await
        .unwrap();

    assert_eq!(response.audio.media_type, "audio/wav");
    assert_eq!(response.audio.info.unwrap().format.as_deref(), Some("wav"));
}

#[tokio::test]
async fn always_gives_headerless_deepgram_pcm_a_sample_rate() {
    let client = Client::builder()
        .transport(Arc::new(FnTransport(|_| {
            Ok(static_response(200, "audio/basic", vec![1, 2]))
        })))
        .build()
        .unwrap();
    let model = deepgram::Deepgram::from_env()
        .api_key("test")
        .base_url("https://deepgram.test")
        .speech("aura-2-thalia-en");

    let requested = client
        .speech()
        .generate(SpeechRequest::new(model.clone(), "Hi").provider_options(
            opencode_ai::providers::deepgram::DeepgramSpeechOptions {
                encoding: Some("mulaw".into()),
                container: Some("none".into()),
                sample_rate: Some(16000),
                ..Default::default()
            },
        ))
        .await
        .unwrap();
    let defaulted = client
        .speech()
        .generate(SpeechRequest::new(model, "Hi").provider_options(
            opencode_ai::providers::deepgram::DeepgramSpeechOptions {
                encoding: Some("alaw".into()),
                container: Some("none".into()),
                ..Default::default()
            },
        ))
        .await
        .unwrap();

    let req_info = requested.audio.info.unwrap();
    assert_eq!(req_info.format.as_deref(), Some("pcm"));
    assert_eq!(req_info.encoding.as_deref(), Some("pcm_mulaw"));
    assert_eq!(req_info.sample_rate, Some(16000));
    assert_eq!(req_info.channels, Some(1));

    let def_info = defaulted.audio.info.unwrap();
    assert_eq!(def_info.format.as_deref(), Some("pcm"));
    assert_eq!(def_info.encoding.as_deref(), Some("pcm_alaw"));
    assert_eq!(def_info.sample_rate, Some(8000));
    assert_eq!(def_info.channels, Some(1));
}

#[tokio::test]
async fn rejects_raw_pcm_for_gemini_38_unary_requests_before_sending() {
    let client = panic_client();
    let gp = google::Google::from_env()
        .api_key("test")
        .base_url("https://google.test/v1beta");

    for id in ["gemini-3.8-flash-tts", "gemini-3.8-flash-lite-tts"] {
        let err = client
            .speech()
            .generate(SpeechRequest::new(gp.speech(id), "Hi").format("pcm"))
            .await
            .unwrap_err();
        assert!(
            matches!(err.reason(), AiErrorReason::Unsupported { operation, .. } if operation == "media.format")
        );
    }
}

#[tokio::test]
async fn rejects_unsupported_speech_fields_before_sending() {
    let client = panic_client();
    let oai = openai::OpenAi::from_env()
        .api_key("test")
        .base_url("https://openai.test/v1")
        .speech("gpt-4o-mini-tts");
    let goog = google::Google::from_env()
        .api_key("test")
        .base_url("https://google.test/v1beta")
        .speech("gemini-2.5-flash-preview-tts");
    let el = elevenlabs::ElevenLabs::from_env()
        .api_key("test")
        .base_url("https://elevenlabs.test")
        .speech("eleven_flash_v2_5");
    let cart = cartesia::Cartesia::from_env()
        .api_key("test")
        .base_url("https://cartesia.test")
        .speech("sonic-3");
    let dg = deepgram::Deepgram::from_env()
        .api_key("test")
        .base_url("https://deepgram.test")
        .speech("aura-2-thalia-en");

    type UnsupportedCase = (
        opencode_ai::AiError,
        &'static str,
        Option<(&'static str, &'static str)>,
    );
    let cases: Vec<UnsupportedCase> = vec![
        (
            client
                .speech()
                .generate(SpeechRequest::new(oai.clone(), "Hi").timestamps(true))
                .await
                .unwrap_err(),
            "media.timestamps",
            Some(("openai", "openai-speech")),
        ),
        (
            client
                .speech()
                .generate(SpeechRequest::new(oai, "Hi").format("ogg"))
                .await
                .unwrap_err(),
            "media.format",
            Some(("openai", "openai-speech")),
        ),
        (
            client
                .speech()
                .generate(SpeechRequest::new(goog.clone(), "Hi").format("mp3"))
                .await
                .unwrap_err(),
            "media.format",
            Some(("google", "google-speech")),
        ),
        (
            client
                .speech()
                .generate(SpeechRequest::new(goog, "Hi").instructions("Warm."))
                .await
                .unwrap_err(),
            "media.instructions",
            Some(("google", "google-speech")),
        ),
        (
            client
                .speech()
                .stream(
                    SpeechRequest::new(el, "Hi")
                        .voice(ELEVENLABS_VOICE)
                        .format("wav"),
                )
                .await
                .err()
                .unwrap(),
            "media.format",
            Some(("elevenlabs", "elevenlabs-speech")),
        ),
        (
            client
                .speech()
                .stream(
                    SpeechRequest::new(cart, "Hi")
                        .voice(CARTESIA_VOICE)
                        .format("mp3"),
                )
                .await
                .err()
                .unwrap(),
            "media.format",
            Some(("cartesia", "cartesia-speech")),
        ),
        (
            client
                .speech()
                .generate(SpeechRequest::new(dg, "Hi").voice("thalia"))
                .await
                .unwrap_err(),
            "media.voice",
            Some(("deepgram", "deepgram-speech")),
        ),
    ];

    for (err, expected_op, expected_meta) in cases {
        match err.reason() {
            AiErrorReason::Unsupported {
                operation,
                provider,
                route,
                ..
            } => {
                assert_eq!(operation, expected_op);
                if let Some((exp_p, exp_r)) = expected_meta {
                    assert_eq!(provider.as_deref(), Some(exp_p));
                    assert_eq!(route.as_deref(), Some(exp_r));
                }
            }
            other => panic!("expected Unsupported({expected_op}), got {other:?}"),
        }
    }
}

#[tokio::test]
async fn treats_timestamps_false_as_not_asking_for_timestamps() {
    let gemini_body = serde_json::to_vec(&json!({
        "candidates": [{
            "content": { "parts": [{ "inlineData": { "mimeType": "audio/L16;codec=pcm;rate=24000", "data": "AQID" } }] },
            "finishReason": "STOP"
        }]
    }))
    .unwrap();

    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            if req.url.contains("google.test") {
                Ok(static_response(
                    200,
                    "application/json",
                    gemini_body.clone(),
                ))
            } else {
                Ok(static_response(200, "audio/mpeg", vec![1, 2, 3]))
            }
        })))
        .build()
        .unwrap();

    let models = [
        openai::OpenAi::from_env()
            .api_key("t")
            .base_url("https://openai.test/v1")
            .speech("gpt-4o-mini-tts"),
        google::Google::from_env()
            .api_key("t")
            .base_url("https://google.test/v1beta")
            .speech("gemini-2.5-flash-preview-tts"),
        deepgram::Deepgram::from_env()
            .api_key("t")
            .base_url("https://deepgram.test")
            .speech("aura-2-thalia-en"),
    ];

    for model in &models {
        let res = client
            .speech()
            .generate(SpeechRequest::new(model.clone(), "Hi").timestamps(false))
            .await
            .unwrap();
        assert_eq!(
            client.media().bytes(&res.audio).await.unwrap().as_ref(),
            &[1, 2, 3]
        );
    }

    let panic = panic_client();
    for model in &models {
        let err = panic
            .speech()
            .generate(SpeechRequest::new(model.clone(), "Hi").timestamps(true))
            .await
            .unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::Unsupported { operation, .. } if operation == "media.timestamps"
        ));
    }
}

#[tokio::test]
async fn classifies_speech_stream_failures_and_keeps_payload_and_http_context() {
    let bad_frame = r#"{"type":"speech.audio.delta","audio":"not base64!"}"#.to_owned();
    let cartesia_error = json!({
        "type": "error",
        "done": true,
        "status_code": 400,
        "title": "Invalid model",
        "message": "Nope"
    })
    .to_string();
    let blocked = json!({ "promptFeedback": { "blockReason": "PROHIBITED_CONTENT" } }).to_string();

    // 1. Truncated OpenAI SSE stream
    let c_trunc = Client::builder()
        .transport(Arc::new(FnTransport(|_| {
            Ok(static_response(
                200,
                "text/event-stream",
                sse_body(&[r#"{"type":"speech.audio.delta","audio":"AQI="}"#.into()]),
            ))
        })))
        .build()
        .unwrap();
    let oai = openai::OpenAi::from_env()
        .api_key("t")
        .base_url("https://openai.test/v1")
        .speech("gpt-4o-mini-tts");
    let err = c_trunc
        .speech()
        .stream(SpeechRequest::new(oai.clone(), "Hi"))
        .await
        .unwrap()
        .collect_response()
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    assert_eq!(err.status(), Some(200));

    // 2. Invalid base64 frame
    let bf = bad_frame.clone();
    let c_bad = Client::builder()
        .transport(Arc::new(FnTransport(move |_| {
            Ok(static_response(
                200,
                "text/event-stream",
                sse_body(std::slice::from_ref(&bf)),
            ))
        })))
        .build()
        .unwrap();
    let err = c_bad
        .speech()
        .stream(SpeechRequest::new(oai, "Hi"))
        .await
        .unwrap()
        .collect_response()
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    assert_eq!(err.body(), Some(bad_frame.as_str()));
    assert_eq!(err.status(), Some(200));

    // 3. Cartesia SSE error frame
    let ce = cartesia_error.clone();
    let c_cart = Client::builder()
        .transport(Arc::new(FnTransport(move |_| {
            Ok(static_response(
                200,
                "text/event-stream",
                sse_body(std::slice::from_ref(&ce)),
            ))
        })))
        .build()
        .unwrap();
    let cart = cartesia::Cartesia::from_env()
        .api_key("t")
        .base_url("https://cartesia.test")
        .speech("sonic-3");
    let err = c_cart
        .speech()
        .stream(SpeechRequest::new(cart, "Hi").voice(CARTESIA_VOICE))
        .await
        .unwrap()
        .collect_response()
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert_eq!(err.body(), Some(cartesia_error.as_str()));
    assert_eq!(
        err.message(),
        "Cartesia stream failed (Invalid model): Nope"
    );
    assert_eq!(err.status(), Some(200));

    // 4. Google content policy block
    let blk = blocked.clone();
    let c_goog = Client::builder()
        .transport(Arc::new(FnTransport(move |_| {
            Ok(static_response(
                200,
                "application/json",
                blk.as_bytes().to_vec(),
            ))
        })))
        .build()
        .unwrap();
    let goog = google::Google::from_env()
        .api_key("t")
        .base_url("https://google.test/v1beta")
        .speech("gemini-2.5-flash-preview-tts");
    let err = c_goog
        .speech()
        .generate(SpeechRequest::new(goog, "Hi"))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::ContentFilter));
    assert_eq!(err.body(), Some(blocked.as_str()));
}

#[tokio::test]
async fn ignores_unknown_openai_speech_stream_events() {
    let body = sse_body(&[
        r#"{"type":"speech.audio.delta","audio":"AQI="}"#.into(),
        r#"{"type":"speech.audio.future","value":1}"#.into(),
        r#"{"type":"speech.audio.done"}"#.into(),
    ]);
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |_| {
            Ok(static_response(200, "text/event-stream", body.clone()))
        })))
        .build()
        .unwrap();
    let model = openai::OpenAi::from_env()
        .api_key("t")
        .base_url("https://openai.test/v1")
        .speech("gpt-4o-mini-tts");

    let mut stream = client
        .speech()
        .stream(SpeechRequest::new(model, "Hi"))
        .await
        .unwrap();
    let mut kinds = Vec::new();
    while let Some(ev) = stream.next().await {
        match ev.unwrap() {
            SpeechEvent::AudioDelta { .. } => kinds.push("audio-delta"),
            SpeechEvent::Finish(_) => kinds.push("finish"),
            SpeechEvent::Timestamps { .. } => kinds.push("timestamps"),
            SpeechEvent::GenerationProgress(_) => kinds.push("progress"),
            _ => kinds.push("other"),
        }
    }
    assert_eq!(kinds, vec!["audio-delta", "finish"]);
}

#[tokio::test]
async fn parses_elevenlabs_timestamped_records_split_across_network_chunks() {
    let first = json!({
        "audio_base64": STANDARD.encode([1u8, 2u8]),
        "alignment": {
            "characters": ["H"],
            "character_start_times_seconds": [0.0],
            "character_end_times_seconds": [0.1]
        }
    })
    .to_string();
    let second = json!({
        "audio_base64": STANDARD.encode([3u8]),
        "alignment": {
            "characters": ["i"],
            "character_start_times_seconds": [0.1],
            "character_end_times_seconds": [0.2]
        }
    })
    .to_string();
    let chunk1 = format!("{first}\n{}", &second[..10]).into_bytes();
    let chunk2 = format!("{}\n", &second[10..]).into_bytes();

    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |_| {
            Ok(chunked_response(
                200,
                "application/json",
                vec![chunk1.clone(), chunk2.clone()],
            ))
        })))
        .build()
        .unwrap();
    let model = elevenlabs::ElevenLabs::from_env()
        .api_key("t")
        .base_url("https://elevenlabs.test")
        .speech("eleven_flash_v2_5");

    let mut stream = client
        .speech()
        .stream(
            SpeechRequest::new(model, "Hi")
                .voice(ELEVENLABS_VOICE)
                .timestamps(true),
        )
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.unwrap());
    }

    let kinds: Vec<&str> = events
        .iter()
        .map(|e| match e {
            SpeechEvent::AudioDelta { .. } => "audio-delta",
            SpeechEvent::Timestamps { .. } => "timestamps",
            SpeechEvent::Finish(_) => "finish",
            _ => "other",
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "audio-delta",
            "timestamps",
            "audio-delta",
            "timestamps",
            "finish"
        ]
    );

    let response = SpeechEventStream::new(futures_util::stream::iter(events.into_iter().map(Ok)))
        .collect_response()
        .await
        .unwrap();
    let ts = response.timestamps.unwrap();
    assert_eq!(ts.len(), 2);
    assert_eq!(ts[0].text, "H");
    assert_eq!(ts[1].text, "i");
    assert_eq!(
        client
            .media()
            .bytes(&response.audio)
            .await
            .unwrap()
            .as_ref(),
        &[1, 2, 3]
    );
}

#[tokio::test]
async fn speech_auth_headers_custom_voice_tts1_and_vertex_and_compat() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::<(
        String,
        BTreeMap<String, String>,
        String,
    )>::new()));
    let seen_t = seen.clone();
    let mw_hits = Arc::new(AtomicUsize::new(0));
    let mw_hits_c = mw_hits.clone();

    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            let body_text = req
                .body
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            seen_t
                .lock()
                .unwrap()
                .push((req.url.clone(), req.headers.clone(), body_text));
            if req.url.contains("generateContent") {
                let g = serde_json::to_vec(&json!({
                    "candidates": [{
                        "content": { "parts": [{ "inlineData": { "mimeType": "audio/L16;codec=pcm;rate=24000", "data": "AQID" } }] },
                        "finishReason": "STOP"
                    }]
                }))
                .unwrap();
                Ok(static_response(200, "application/json", g))
            } else {
                Ok(static_response(200, "audio/mpeg", vec![1, 2, 3]))
            }
        })))
        .middleware(middleware_fn(move |req, next| {
            let h = mw_hits_c.clone();
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                next.run(req).await
            }
        }))
        .build()
        .unwrap();

    // 1. OpenAI-compatible with tts-1 (streams raw audio, no stream_format: "sse") + custom { id } voice + unknown native pass-through
    let compat_model = openai_compatible::OpenAiCompatible::new("https://compat.test/v1")
        .api_key("compat-key")
        .speech("tts-1");
    client
        .speech()
        .stream(
            SpeechRequest::new(compat_model, "Hi")
                .voice(SpeechVoice::id("voice_1234"))
                .http(HttpOptions::default().body(json!({ "future_knob": true }))),
        )
        .run_options(RunOptions::new())
        .await
        .unwrap()
        .collect_response()
        .await
        .unwrap();

    // 2. Deepgram Token auth header
    let dg = deepgram::Deepgram::from_env()
        .api_key("dg-secret")
        .speech("aura-2-thalia-en");
    client
        .speech()
        .generate(SpeechRequest::new(dg, "Hi"))
        .await
        .unwrap();

    // 3. ElevenLabs xi-api-key header
    let el = elevenlabs::ElevenLabs::from_env()
        .api_key("el-secret")
        .speech("eleven_flash_v2_5");
    client
        .speech()
        .generate(SpeechRequest::new(el, "Hi").voice(ELEVENLABS_VOICE))
        .await
        .unwrap();

    // 4. Google Vertex Express Mode (x-goog-api-key) + Regional OAuth (Bearer)
    let v_express = google_vertex::GoogleVertex::builder()
        .api_key("v-express-key")
        .build()
        .speech("gemini-2.5-flash-preview-tts")
        .unwrap();
    client
        .speech()
        .generate(SpeechRequest::new(v_express, "Hi"))
        .await
        .unwrap();

    let v_regional = google_vertex::GoogleVertex::builder()
        .project("my-proj")
        .location("us-central1")
        .access_token("oauth-tok")
        .build()
        .speech("gemini-2.5-flash-preview-tts")
        .unwrap();
    client
        .speech()
        .generate(SpeechRequest::new(v_regional, "Hi"))
        .await
        .unwrap();

    // 5. Vertex rejects api_key + access_token together
    let conflict = google_vertex::GoogleVertex::builder()
        .api_key("k")
        .access_token("t")
        .build()
        .speech_with(
            "gemini-2.5-flash-preview-tts",
            opencode_ai::ModelDefinition::default(),
        )
        .unwrap_err();
    assert!(matches!(
        conflict.reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));

    assert_eq!(mw_hits.load(Ordering::SeqCst), 5);
    let recorded = seen.lock().unwrap();
    assert_eq!(recorded.len(), 5);

    // Check compat tts-1
    let compat_body: serde_json::Value = serde_json::from_str(&recorded[0].2).unwrap();
    assert_eq!(compat_body["voice"], json!({ "id": "voice_1234" }));
    assert_eq!(compat_body["future_knob"], true);
    assert!(compat_body.get("stream_format").is_none());
    assert_eq!(
        recorded[0].1.get("authorization").map(String::as_str),
        Some("Bearer compat-key")
    );

    // Check Deepgram Token header
    assert_eq!(
        recorded[1].1.get("authorization").map(String::as_str),
        Some("Token dg-secret")
    );

    // Check ElevenLabs xi-api-key header
    assert_eq!(
        recorded[2].1.get("xi-api-key").map(String::as_str),
        Some("el-secret")
    );

    // Check Vertex Express Mode URL & x-goog-api-key
    assert_eq!(
        recorded[3].0,
        "https://aiplatform.googleapis.com/v1/publishers/google/models/gemini-2.5-flash-preview-tts:generateContent"
    );
    assert_eq!(
        recorded[3].1.get("x-goog-api-key").map(String::as_str),
        Some("v-express-key")
    );

    // Check Vertex Regional URL & Bearer token
    assert_eq!(
        recorded[4].0,
        "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/my-proj/locations/us-central1/publishers/google/models/gemini-2.5-flash-preview-tts:generateContent"
    );
    assert_eq!(
        recorded[4].1.get("authorization").map(String::as_str),
        Some("Bearer oauth-tok")
    );
}

#[tokio::test]
async fn unknown_native_options_pass_through_on_all_speech_protocols() {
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
            if url.contains("google.test") {
                Ok(static_response(
                    200,
                    "application/json",
                    serde_json::to_vec(&json!({
                        "candidates": [{
                            "content": { "parts": [{ "inlineData": { "mimeType": "audio/L16;codec=pcm;rate=24000", "data": "AQID" } }] },
                            "finishReason": "STOP"
                        }]
                    }))
                    .unwrap(),
                ))
            } else {
                Ok(static_response(200, "audio/mpeg", vec![1, 2, 3]))
            }
        })))
        .build()
        .unwrap();

    let el = elevenlabs::ElevenLabs::from_env()
        .api_key("t")
        .base_url("https://elevenlabs.test")
        .speech("eleven_flash_v2_5");
    client
        .speech()
        .generate(
            SpeechRequest::new(el, "Hi")
                .voice(ELEVENLABS_VOICE)
                .http(HttpOptions::default().body(json!({ "future_el": true }))),
        )
        .await
        .unwrap();

    let cart = cartesia::Cartesia::from_env()
        .api_key("t")
        .base_url("https://cartesia.test")
        .speech("sonic-3");
    client
        .speech()
        .generate(
            SpeechRequest::new(cart, "Hi")
                .voice(CARTESIA_VOICE)
                .http(HttpOptions::default().body(json!({ "future_cart": "ok" }))),
        )
        .await
        .unwrap();

    let dg = deepgram::Deepgram::from_env()
        .api_key("t")
        .base_url("https://deepgram.test")
        .speech("aura-2-thalia-en");
    client
        .speech()
        .generate(
            SpeechRequest::new(dg, "Hi")
                .http(HttpOptions::default().query_param("future_dg", "val")),
        )
        .await
        .unwrap();

    let goog = google::Google::from_env()
        .api_key("t")
        .base_url("https://google.test/v1beta")
        .speech("gemini-2.5-flash-preview-tts");
    client
        .speech()
        .generate(SpeechRequest::new(goog, "Hi").http(
            HttpOptions::default().body(json!({ "generationConfig": { "future_goog": 99 } })),
        ))
        .await
        .unwrap();

    let recorded = seen.lock().unwrap();
    let el_body: serde_json::Value = serde_json::from_str(&recorded[0].1).unwrap();
    assert_eq!(el_body["future_el"], true);
    let cart_body: serde_json::Value = serde_json::from_str(&recorded[1].1).unwrap();
    assert_eq!(cart_body["future_cart"], "ok");
    assert!(recorded[2].0.contains("future_dg=val"));
    let goog_body: serde_json::Value = serde_json::from_str(&recorded[3].1).unwrap();
    assert_eq!(goog_body["generationConfig"]["future_goog"], 99);
}

#[tokio::test]
async fn speech_speed_rejects_non_positive_and_non_finite_values() {
    for bad in [0.0, -0.5, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let err = opencode_ai::SpeechSpeed::new(bad).unwrap_err();
        assert!(
            matches!(err.reason(), AiErrorReason::InvalidRequest { .. }),
            "expected InvalidRequest for {bad}, got {:?}",
            err.reason()
        );
    }
    assert!(serde_json::from_str::<opencode_ai::SpeechSpeed>("0").is_err());
    assert!(serde_json::from_str::<opencode_ai::SpeechSpeed>("-1.5").is_err());
    let parsed: opencode_ai::SpeechSpeed = serde_json::from_str("1.25").unwrap();
    assert_eq!(parsed.get(), 1.25);

    let seen = Arc::new(Mutex::new(None::<serde_json::Value>));
    let s = seen.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            *s.lock().unwrap() = Some(serde_json::from_slice(req.body.as_ref().unwrap()).unwrap());
            Ok(static_response(200, "audio/mpeg", vec![1, 2, 3]))
        })))
        .build()
        .unwrap();
    let model = openai::OpenAi::from_env()
        .api_key("test")
        .base_url("https://openai.test/v1")
        .speech("gpt-4o-mini-tts");
    client
        .speech()
        .generate(
            SpeechRequest::new(model, "Hi").speed(opencode_ai::SpeechSpeed::new(1.25).unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap().as_ref().unwrap()["speed"], json!(1.25));
}

// ===========================================================================
// xAI Speech, ported from `packages/ai/test/provider/xai-speech.test.ts`
// ===========================================================================

#[tokio::test]
async fn xai_speech_speaks_through_tts_with_voice_language_and_codec() {
    let seen = Arc::new(Mutex::new(
        None::<(String, Option<String>, serde_json::Value)>,
    ));
    let s = seen.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            *s.lock().unwrap() = Some((
                req.url.clone(),
                req.headers.get("authorization").cloned(),
                serde_json::from_slice(req.body.as_ref().unwrap()).unwrap(),
            ));
            Ok(static_response(200, "audio/wav", vec![82, 73, 70, 70]))
        })))
        .build()
        .unwrap();
    let model = xai::Xai::from_env()
        .api_key("test")
        .base_url("https://api.xai.test/v1")
        .speech("grok-tts");

    let response = client
        .speech()
        .generate(
            SpeechRequest::new(model, "So I walked in and [pause] there it was.")
                .voice("rex")
                .format("wav")
                .speed(opencode_ai::SpeechSpeed::new(1.2).unwrap())
                .provider_options(xai::XaiSpeechOptions {
                    text_normalization: Some(true),
                    ..Default::default()
                }),
        )
        .await
        .unwrap();

    assert_eq!(response.audio.media_type, "audio/wav");
    let info = response.audio.info.as_ref().expect("wav info");
    assert_eq!(info.format.as_deref(), Some("wav"));
    assert_eq!(info.sample_rate, Some(24000));
    assert_eq!(
        client
            .media()
            .bytes(&response.audio)
            .await
            .unwrap()
            .as_ref(),
        &[82, 73, 70, 70]
    );
    let (url, authorization, body) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(url, "https://api.xai.test/v1/tts");
    assert_eq!(authorization.as_deref(), Some("Bearer test"));
    assert_eq!(
        body,
        json!({
            "text": "So I walked in and [pause] there it was.",
            "voice_id": "rex",
            "language": "auto",
            "output_format": { "codec": "wav", "sample_rate": 24000 },
            "speed": 1.2,
            "text_normalization": true,
        })
    );
}

#[tokio::test]
async fn xai_speech_streams_headerless_pcm_defaulting_the_voice_to_eve() {
    let seen = Arc::new(Mutex::new(None::<serde_json::Value>));
    let s = seen.clone();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            *s.lock().unwrap() = Some(serde_json::from_slice(req.body.as_ref().unwrap()).unwrap());
            Ok(chunked_response(
                200,
                "audio/pcm",
                vec![vec![0, 1], vec![2, 3]],
            ))
        })))
        .build()
        .unwrap();
    let model = xai::Xai::from_env()
        .api_key("test")
        .base_url("https://api.xai.test/v1")
        .speech("grok-tts");

    let stream = client
        .speech()
        .stream(
            SpeechRequest::new(model, "Hello")
                .format("pcm")
                .language("en"),
        )
        .await
        .unwrap();
    let (_, audio, _) = collect_speech_checked(stream, &client).await;

    let info = audio.info.as_ref().expect("pcm info");
    assert_eq!(info.encoding.as_deref(), Some("pcm_s16le"));
    assert_eq!(info.sample_rate, Some(24000));
    let body = seen.lock().unwrap().clone().unwrap();
    assert_eq!(body["voice_id"], json!("eve"));
    assert_eq!(body["language"], json!("en"));
    assert_eq!(
        body["output_format"],
        json!({ "codec": "pcm", "sample_rate": 24000 })
    );
}

#[tokio::test]
async fn xai_speech_reads_character_timestamps_from_its_json_document() {
    let body = json!({
        "audio": STANDARD.encode([1u8, 2, 3]),
        "content_type": "audio/mpeg",
        "duration": 0.2,
        "audio_timestamps": {
            "graph_chars": ["H", "i"],
            "graph_times": [[0.0, 0.1], [0.1, 0.2]],
        },
    })
    .to_string()
    .into_bytes();
    let client = Client::builder()
        .transport(Arc::new(FnTransport(move |req: HttpRequest| {
            let sent: serde_json::Value =
                serde_json::from_slice(req.body.as_ref().unwrap()).unwrap();
            assert_eq!(sent["with_timestamps"], json!(true));
            Ok(static_response(200, "application/json", body.clone()))
        })))
        .build()
        .unwrap();
    let model = xai::Xai::from_env()
        .api_key("test")
        .base_url("https://api.xai.test/v1")
        .speech("grok-tts");

    let response = client
        .speech()
        .generate(SpeechRequest::new(model, "Hi").timestamps(true))
        .await
        .unwrap();

    assert_eq!(
        client
            .media()
            .bytes(&response.audio)
            .await
            .unwrap()
            .as_ref(),
        &[1, 2, 3]
    );
    let timestamps = response.timestamps.expect("timestamps");
    assert_eq!(timestamps.len(), 2);
    assert_eq!(timestamps[0].text, "H");
    assert_eq!(timestamps[1].start_seconds, 0.1);
    assert_eq!(timestamps[1].end_seconds, 0.2);
}
