//! ElevenLabs Transcription (`/v1/speech-to-text`) protocol mirroring
//! `packages/ai/src/protocols/elevenlabs-transcription.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::media::multipart::{MultipartForm, RepeatArrays};
use crate::media::transcription::{
    TranscriptionKind, TranscriptionProtocol, TranscriptionRequest, TranscriptionResponse,
    TranscriptionSegment, TranscriptionTimestamps, TranscriptionWord,
};
use crate::media::{MediaBody, MediaMode};
use crate::protocols::speaker_turns::group_by_speaker;
use crate::schema::events::{AudioMeter, Usage, UsageFlow};
use crate::schema::media::media_type_extension;
use crate::schema::options::NativeMap;
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/v1/speech-to-text";

const RESERVED_FORM_FIELDS: &[&str] = &[
    "file",
    "cloud_storage_url",
    "source_url",
    "model_id",
    "language_code",
    "diarize",
    "num_speakers",
];

/// Typed provider-native options for ElevenLabs Transcription. Raw JSON wire overrides go through `HttpOptions::body`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ElevenLabsTranscriptionOptions {
    /// Tag audio events.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_audio_events: Option<bool>,
    /// Timestamps granularity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamps_granularity: Option<String>,
    /// Diarization threshold.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diarization_threshold: Option<f64>,
    /// File format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_format: Option<String>,
    /// Sampling temperature controlling randomness.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Best-effort deterministic sampling seed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Keyterms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyterms: Option<Vec<String>>,
    /// No verbatim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_verbatim: Option<bool>,
    /// Detect speaker roles.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detect_speaker_roles: Option<bool>,
    /// Use speaker library.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_speaker_library: Option<bool>,
}

impl ElevenLabsTranscriptionOptions {
    /// Create a new `ElevenLabsTranscriptionOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set tag audio events.
    pub fn tag_audio_events(mut self, tag_audio_events: bool) -> Self {
        self.tag_audio_events = Some(tag_audio_events);
        self
    }

    /// Set timestamps granularity.
    pub fn timestamps_granularity(mut self, timestamps_granularity: impl Into<String>) -> Self {
        self.timestamps_granularity = Some(timestamps_granularity.into());
        self
    }

    /// Set diarization threshold.
    pub fn diarization_threshold(mut self, diarization_threshold: f64) -> Self {
        self.diarization_threshold = Some(diarization_threshold);
        self
    }

    /// Set file format.
    pub fn file_format(mut self, file_format: impl Into<String>) -> Self {
        self.file_format = Some(file_format.into());
        self
    }

    /// Set temperature.
    pub fn temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Set seed.
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Set keyterms.
    pub fn keyterms(mut self, keyterms: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.keyterms = Some(keyterms.into_iter().map(Into::into).collect());
        self
    }

    /// Set no verbatim.
    pub fn no_verbatim(mut self, no_verbatim: bool) -> Self {
        self.no_verbatim = Some(no_verbatim);
        self
    }

    /// Set detect speaker roles.
    pub fn detect_speaker_roles(mut self, detect_speaker_roles: bool) -> Self {
        self.detect_speaker_roles = Some(detect_speaker_roles);
        self
    }

    /// Set use speaker library.
    pub fn use_speaker_library(mut self, use_speaker_library: bool) -> Self {
        self.use_speaker_library = Some(use_speaker_library);
        self
    }
}

impl From<ElevenLabsTranscriptionOptions> for NativeMap {
    fn from(options: ElevenLabsTranscriptionOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct ElevenLabsTranscriptionProtocol;

fn diarizes(request: &TranscriptionRequest) -> bool {
    request.diarize == Some(true)
        || request.timestamps == Some(TranscriptionTimestamps::Segment)
        || request.speakers.is_some()
}

fn merged_overlay(request: &TranscriptionRequest) -> Result<Map<String, Value>> {
    let mut overlay = request.native_raw.clone();
    request.http.merge_body_into(&mut overlay)?;
    Ok(overlay)
}

#[derive(Debug, Deserialize)]
struct WireToken {
    text: String,
    #[serde(rename = "type")]
    token_type: String,
    start: Option<f64>,
    end: Option<f64>,
    speaker_id: Option<String>,
    logprob: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct WireTranscript {
    language_code: Option<String>,
    text: String,
    words: Option<Vec<WireToken>>,
    transcription_id: Option<String>,
    audio_duration_secs: Option<f64>,
}

fn is_timed_word(token: &WireToken) -> bool {
    token.token_type == "word" && token.start.is_some() && token.end.is_some()
}

fn speaker_turns(tokens: &[WireToken]) -> Vec<TranscriptionSegment> {
    let kept: Vec<&WireToken> = tokens
        .iter()
        .filter(|t| t.token_type == "word" || t.token_type == "spacing")
        .collect();
    group_by_speaker(&kept, |t| t.speaker_id.as_deref())
        .into_iter()
        .filter_map(|turn| {
            let words: Vec<&WireToken> = turn
                .iter()
                .copied()
                .copied()
                .filter(|t| is_timed_word(t))
                .collect();
            let first = words.first()?;
            let last = words.last()?;
            let text: String = turn
                .iter()
                .map(|t| t.text.as_str())
                .collect::<String>()
                .trim()
                .to_owned();
            Some(TranscriptionSegment {
                text,
                start_seconds: first.start?,
                end_seconds: last.end?,
                speaker: turn[0].speaker_id.clone(),
            })
        })
        .collect()
}

impl TranscriptionProtocol for ElevenLabsTranscriptionProtocol {
    fn id(&self) -> &'static str {
        "elevenlabs-transcription"
    }

    fn name(&self) -> &'static str {
        "ElevenLabs Transcription"
    }

    fn kind(&self) -> TranscriptionKind {
        TranscriptionKind::Inline
    }

    fn path(&self, _request: &TranscriptionRequest, _mode: MediaMode) -> String {
        PATH.to_owned()
    }

    fn validate(&self, request: &TranscriptionRequest, _mode: MediaMode) -> Result<()> {
        let provider = request.model.provider();
        let route = request.model.api().name();

        if request.prompt.is_some() {
            return Err(AiError::unsupported_for(
                "media.prompt",
                provider,
                route,
                format!("{provider}/{route} does not support prompt"),
            ));
        }

        let overlay = merged_overlay(request)?;
        if overlay.get("webhook").and_then(Value::as_bool) == Some(true) {
            return Err(AiError::unsupported_for(
                "transcription.webhook",
                provider,
                route,
                format!("{} does not deliver to webhooks", self.name()),
            ));
        }
        if overlay.get("use_multi_channel").and_then(Value::as_bool) == Some(true)
            && overlay
                .get("multichannel_output_style")
                .and_then(Value::as_str)
                != Some("combined")
        {
            return Err(AiError::unsupported_for(
                "transcription.multichannel",
                provider,
                route,
                format!(
                    "{} returns a single transcript; set multichannel_output_style: \"combined\" to merge channels",
                    self.name()
                ),
            ));
        }
        if overlay
            .get("timestamps_granularity")
            .and_then(Value::as_str)
            == Some("none")
            && (request.timestamps == Some(TranscriptionTimestamps::Word) || diarizes(request))
        {
            return Err(AiError::unsupported_for(
                "media.timestamps",
                provider,
                route,
                format!(
                    "{} cannot return word timestamps or speaker turns with timestamps_granularity: \"none\"",
                    self.name()
                ),
            ));
        }
        Ok(())
    }

    fn encode_request(
        &self,
        request: &TranscriptionRequest,
        _mode: MediaMode,
    ) -> Result<MediaBody> {
        let overlay = merged_overlay(request)?;
        let mut form = MultipartForm::new();
        let remote_url = request.audio.remote_url();
        if remote_url.is_none() {
            let audio = request.audio.inline_bytes(self.id())?;
            let filename = match media_type_extension(&request.audio.media_type) {
                Some(ext) => format!("audio.{ext}"),
                None => "audio".to_owned(),
            };
            form.add_file("file", filename, request.audio.media_type.clone(), audio);
        }

        let mut fields = Map::new();
        fields.insert(
            "model_id".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        if let Some(url) = remote_url {
            fields.insert("source_url".into(), Value::String(url.to_owned()));
        }
        if let Some(lang) = &request.language {
            fields.insert("language_code".into(), Value::String(lang.clone()));
        }
        if diarizes(request) {
            fields.insert("diarize".into(), Value::Bool(true));
        }
        if let Some(speakers) = request.speakers {
            fields.insert("num_speakers".into(), Value::from(speakers.get()));
        }

        form.append_fields(
            fields,
            if overlay.is_empty() {
                None
            } else {
                Some(&overlay)
            },
            RESERVED_FORM_FIELDS,
            Some(RepeatArrays::Key),
        );

        Ok(MediaBody::multipart(form))
    }

    fn decode_inline(
        &self,
        request: &TranscriptionRequest,
        response: ExecutedResponse,
    ) -> BoxFuture<'_, Result<TranscriptionResponse>> {
        let should_diarize = diarizes(request);
        let route_id = request.model.api().name().to_owned();
        let metadata_key = request.model.metadata_key().to_owned();
        Box::pin(async move {
            let http = response.http_context();
            let raw = response.text().await?;
            let transcript: WireTranscript = serde_json::from_str(&raw).map_err(|err| {
                AiError::invalid_output(
                    &route_id,
                    format!("ElevenLabs Transcription returned an invalid response: {err}"),
                    Some(raw.clone()),
                )
                .with_http_context(http.clone())
            })?;

            let tokens = transcript.words.unwrap_or_default();
            let segments = if should_diarize {
                Some(speaker_turns(&tokens))
            } else {
                None
            };
            let words: Vec<TranscriptionWord> = tokens
                .iter()
                .filter(|t| is_timed_word(t))
                .map(|w| TranscriptionWord {
                    text: w.text.clone(),
                    start_seconds: w.start.unwrap_or(0.0),
                    end_seconds: w.end.unwrap_or(0.0),
                    speaker: w.speaker_id.clone(),
                    confidence: w.logprob.map(f64::exp),
                })
                .collect();

            let duration = transcript.audio_duration_secs;
            let usage = duration.map(|secs| Usage {
                audio: Some(UsageFlow {
                    input: Some(AudioMeter {
                        tokens: None,
                        seconds: Some(secs),
                    }),
                    output: None,
                }),
                ..Usage::default()
            });
            let native = transcript.transcription_id.map(|tid| {
                let mut inner = Map::new();
                inner.insert("transcriptionId".into(), Value::String(tid));
                let mut map = BTreeMap::new();
                map.insert(metadata_key, inner);
                map
            });

            Ok(TranscriptionResponse {
                text: transcript.text,
                segments,
                words: Some(words),
                language: transcript.language_code.map(|l| l.to_ascii_lowercase()),
                duration_seconds: duration,
                usage,
                native,
            })
        })
    }
}

/// Construct the reusable ElevenLabs Transcription [`Api`].
pub fn api() -> Api {
    Api::transcription(
        "elevenlabs-transcription",
        Arc::new(ElevenLabsTranscriptionProtocol),
    )
}
