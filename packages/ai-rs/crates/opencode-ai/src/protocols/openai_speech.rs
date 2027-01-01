//! OpenAI Speech (`/audio/speech`) protocol mirroring `packages/ai/src/protocols/openai-speech.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::media::speech::{SpeechEvent, SpeechEventStream, SpeechProtocol, SpeechRequest};
use crate::media::{MediaBody, MediaMode, SentBodyMeta};
use crate::protocols::shared::json_number_f64;
use crate::protocols::speech_common::{
    AudioOutputDesc, PcmEncoding, container, finish_audio, pcm, pull_raw_audio_stream,
};
use crate::schema::events::{AudioMeter, Usage, UsageFlow};
use crate::schema::options::{NativeMap, deep_merge_json};
use crate::transport::ExecutedResponse;
use crate::transport::sse::{SseOptions, SseStream};

pub const PATH: &str = "/audio/speech";
const PCM_SAMPLE_RATE: u32 = 24000;
const FORMATS: &[&str] = &["mp3", "opus", "aac", "flac", "wav", "pcm"];

/// Typed provider-native options for OpenAI Speech. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OpenAiSpeechOptions {
    /// Stream format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_format: Option<String>,
}

impl OpenAiSpeechOptions {
    /// Create a new `OpenAiSpeechOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set stream format.
    pub fn stream_format(mut self, format: impl Into<String>) -> Self {
        self.stream_format = Some(format.into());
        self
    }
}

impl From<OpenAiSpeechOptions> for NativeMap {
    fn from(options: OpenAiSpeechOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct OpenAiSpeechProtocol {
    /// OpenAI rejects `language`; a host that accepts it sends it.
    language: bool,
}

fn supports_sse(model_id: &str) -> bool {
    !matches!(model_id, "tts-1" | "tts-1-hd")
        && !model_id.starts_with("tts-1-")
        && !model_id.starts_with("tts-1-hd-")
}

#[derive(Debug, Deserialize)]
struct WireDoneUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

/// Typed OpenAI Speech SSE frame decoded once at the stream boundary.
enum OpenAiSpeechFrame {
    AudioDelta(Bytes),
    AudioDone(Option<Box<Usage>>),
    Unknown,
}

/// Explicit state machine for OpenAI Speech SSE streaming.
enum SseStreamState {
    Streaming {
        chunks: Vec<Bytes>,
    },
    Done {
        chunks: Vec<Bytes>,
        usage: Option<Box<Usage>>,
    },
}

fn parse_sse_frame(route_id: &str, metadata_key: &str, frame: &str) -> Result<OpenAiSpeechFrame> {
    let parsed: Value = serde_json::from_str(frame).map_err(|err| {
        AiError::invalid_output(
            route_id,
            format!("OpenAI Speech sent an invalid stream event: {err}"),
            Some(frame.to_owned()),
        )
    })?;
    let event_type = parsed.get("type").and_then(Value::as_str).ok_or_else(|| {
        AiError::invalid_output(
            route_id,
            "OpenAI Speech sent a stream event missing `type`",
            Some(frame.to_owned()),
        )
    })?;
    match event_type {
        "speech.audio.delta" => {
            let b64 = parsed.get("audio").and_then(Value::as_str).ok_or_else(|| {
                AiError::invalid_output(
                    route_id,
                    "OpenAI Speech delta missing `audio` string",
                    Some(frame.to_owned()),
                )
            })?;
            let bytes = STANDARD.decode(b64).map(Bytes::from).map_err(|err| {
                AiError::invalid_output(
                    route_id,
                    format!("OpenAI Speech sent an invalid stream event: {err}"),
                    Some(frame.to_owned()),
                )
            })?;
            Ok(OpenAiSpeechFrame::AudioDelta(bytes))
        }
        "speech.audio.done" => {
            let usage = match parsed.get("usage").filter(|v| !v.is_null()) {
                None => None,
                Some(raw_usage) => {
                    let u: WireDoneUsage =
                        WireDoneUsage::deserialize(raw_usage).map_err(|err| {
                            AiError::invalid_output(
                                route_id,
                                format!("OpenAI Speech sent invalid usage: {err}"),
                                Some(frame.to_owned()),
                            )
                        })?;
                    let native = raw_usage
                        .as_object()
                        .cloned()
                        .map(|obj| BTreeMap::from([(metadata_key.to_owned(), obj)]));
                    let audio = u.output_tokens.filter(|t| *t > 0).map(|t| UsageFlow {
                        input: None,
                        output: Some(AudioMeter {
                            tokens: Some(t),
                            seconds: None,
                        }),
                    });
                    Some(Box::new(Usage {
                        input_tokens: u.input_tokens,
                        output_tokens: u.output_tokens,
                        total_tokens: u.total_tokens,
                        audio,
                        native,
                        ..Usage::default()
                    }))
                }
            };
            Ok(OpenAiSpeechFrame::AudioDone(usage))
        }
        _ => Ok(OpenAiSpeechFrame::Unknown),
    }
}

impl SpeechProtocol for OpenAiSpeechProtocol {
    fn id(&self) -> &'static str {
        "openai-speech"
    }

    fn name(&self) -> &'static str {
        "OpenAI Speech"
    }

    fn path(&self, _request: &SpeechRequest, _mode: MediaMode) -> String {
        PATH.to_owned()
    }

    fn encode_request(&self, request: &SpeechRequest, mode: MediaMode) -> Result<MediaBody> {
        let provider = request.model.provider();
        let route = request.model.api().name();

        if request.language.is_some() && !self.language {
            return Err(AiError::unsupported_for(
                "media.language",
                provider,
                route,
                format!("{provider}/{route} does not support language"),
            ));
        }
        if request.timestamps == Some(true) {
            return Err(AiError::unsupported_for(
                "media.timestamps",
                provider,
                route,
                format!("{} does not return timestamps", self.name()),
            ));
        }
        if let Some(format) = request.format.as_ref().map(|f| f.as_str())
            && !FORMATS.contains(&format)
        {
            return Err(AiError::unsupported_for(
                "media.format",
                provider,
                route,
                format!(
                    "{} supports the mp3, opus, aac, flac, wav, and pcm formats, not \"{format}\"",
                    self.name()
                ),
            ));
        }

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("input".into(), Value::String(request.text.clone()));
        if let Some(voice) = &request.voice {
            body.insert(
                "voice".into(),
                serde_json::to_value(voice)
                    .unwrap_or_else(|_| Value::String(voice.as_str().to_owned())),
            );
        }
        if let Some(instructions) = &request.instructions {
            body.insert("instructions".into(), Value::String(instructions.clone()));
        }
        if let Some(format) = &request.format {
            body.insert(
                "response_format".into(),
                Value::String(format.as_str().to_owned()),
            );
        }
        if let Some(speed) = request.speed
            && let Some(num) = json_number_f64(speed.get())
        {
            body.insert("speed".into(), num);
        }
        if let Some(language) = &request.language {
            body.insert("language".into(), Value::String(language.clone()));
        }
        if mode == MediaMode::Stream && supports_sse(request.model.id()) {
            body.insert("stream_format".into(), Value::String("sse".into()));
        }

        if !request.native_raw.is_empty() {
            deep_merge_json(&mut body, request.native_raw.clone());
        }
        request.http.merge_body_into(&mut body)?;

        Ok(MediaBody::json(body))
    }

    fn decode_stream(
        &self,
        request: &SpeechRequest,
        _mode: MediaMode,
        meta: &SentBodyMeta,
        response: ExecutedResponse,
    ) -> SpeechEventStream {
        let sse_mode = meta.stream_format.as_deref() == Some("sse");
        let format = meta
            .response_format
            .clone()
            .unwrap_or_else(|| "mp3".to_owned());
        let route_id = request.model.api().name().to_owned();
        let metadata_key = request.model.metadata_key().to_owned();

        let desc = if format == "pcm" {
            pcm(PcmEncoding::PcmS16le, Some(PCM_SAMPLE_RATE), None)
        } else {
            container(&format, None)
        };

        if !sse_mode {
            return pull_raw_audio_stream(response.body, route_id, desc, None, None);
        }

        struct SseReading {
            sse: SseStream<crate::transport::TimedBodyStream>,
            state: SseStreamState,
            desc: AudioOutputDesc,
        }

        enum SsePhase {
            Reading(Box<SseReading>),
            Done,
        }

        let driver = (
            route_id,
            metadata_key,
            SsePhase::Reading(Box::new(SseReading {
                sse: SseStream::new(response.body, SseOptions::default()),
                state: SseStreamState::Streaming { chunks: Vec::new() },
                desc,
            })),
        );

        SpeechEventStream::new(futures_util::stream::unfold(
            driver,
            |(route_id, metadata_key, mut phase)| async move {
                loop {
                    match phase {
                        SsePhase::Done => return None,
                        SsePhase::Reading(mut st) => match st.sse.next().await {
                            Some(Ok(ev)) => {
                                match parse_sse_frame(&route_id, &metadata_key, &ev.data) {
                                    Ok(OpenAiSpeechFrame::AudioDelta(chunk))
                                        if !chunk.is_empty() =>
                                    {
                                        match &mut st.state {
                                            SseStreamState::Streaming { chunks }
                                            | SseStreamState::Done { chunks, .. } => {
                                                chunks.push(chunk.clone())
                                            }
                                        }
                                        return Some((
                                            Ok(SpeechEvent::AudioDelta { chunk }),
                                            (route_id, metadata_key, SsePhase::Reading(st)),
                                        ));
                                    }
                                    Ok(
                                        OpenAiSpeechFrame::AudioDelta(_)
                                        | OpenAiSpeechFrame::Unknown,
                                    ) => {
                                        phase = SsePhase::Reading(st);
                                    }
                                    Ok(OpenAiSpeechFrame::AudioDone(usage)) => {
                                        let chunks = match st.state {
                                            SseStreamState::Streaming { chunks }
                                            | SseStreamState::Done { chunks, .. } => chunks,
                                        };
                                        st.state = SseStreamState::Done { chunks, usage };
                                        phase = SsePhase::Reading(st);
                                    }
                                    Err(err) => {
                                        return Some((
                                            Err(err),
                                            (route_id, metadata_key, SsePhase::Done),
                                        ));
                                    }
                                }
                            }
                            Some(Err(err)) => {
                                return Some((Err(err), (route_id, metadata_key, SsePhase::Done)));
                            }
                            None => {
                                let final_event = match st.state {
                                    SseStreamState::Streaming { .. } => {
                                        Err(AiError::incomplete_stream(
                                            "The provider response ended unexpectedly.",
                                        ))
                                    }
                                    SseStreamState::Done { chunks, usage } => finish_audio(
                                        &route_id,
                                        chunks,
                                        st.desc,
                                        usage.map(|u| *u),
                                        None,
                                        None,
                                    ),
                                };
                                return Some((
                                    final_event,
                                    (route_id, metadata_key, SsePhase::Done),
                                ));
                            }
                        },
                    }
                }
            },
        ))
    }
}

/// Construct the reusable OpenAI Speech [`Api`].
pub fn api() -> Api {
    Api::speech("openai-speech", Arc::new(OpenAiSpeechProtocol::default()))
}

/// The OpenAI Speech [`Api`] for hosts whose `/audio/speech` also takes a `language`.
pub fn api_with_language() -> Api {
    Api::speech(
        "openai-speech",
        Arc::new(OpenAiSpeechProtocol { language: true }),
    )
}

#[cfg(all(test, feature = "opencode", feature = "openai"))]
mod tests {
    use serde_json::Value;

    use super::{MediaBody, MediaMode};
    use crate::api::ApiImpl;
    use crate::media::speech::SpeechRequest;
    use crate::providers::{OpenAi, OpenCode};
    use crate::{AiErrorReason, Model, Result};

    fn encode(model: Model) -> Result<MediaBody> {
        let ApiImpl::Speech(protocol) = &model.api().implementation else {
            panic!("{} is not a speech API", model.api().name());
        };
        protocol.encode_request(
            &SpeechRequest::new(model.clone(), "Hola").language("es"),
            MediaMode::Generate,
        )
    }

    #[test]
    fn sends_a_language_to_zen_which_openai_rejects() {
        let zen =
            encode(OpenCode::from_env().speech("gpt-4o-mini-tts")).expect("Zen takes a language");
        assert_eq!(
            zen.json_object().and_then(|body| body.get("language")),
            Some(&Value::from("es"))
        );

        let openai = encode(OpenAi::from_env().speech("gpt-4o-mini-tts"))
            .expect_err("OpenAI rejects a language");
        assert!(matches!(
            openai.reason(),
            AiErrorReason::Unsupported { operation, .. } if operation == "media.language"
        ));
    }
}
