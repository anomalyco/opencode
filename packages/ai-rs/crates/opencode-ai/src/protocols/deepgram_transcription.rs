//! Deepgram Transcription (`/v1/listen`) protocol mirroring
//! `packages/ai/src/protocols/deepgram-transcription.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::media::transcription::{
    TranscriptionKind, TranscriptionProtocol, TranscriptionRequest, TranscriptionResponse,
    TranscriptionSegment, TranscriptionTimestamps, TranscriptionWord,
};
use crate::media::{MediaBody, MediaMode, query_from_map};
use crate::protocols::speaker_turns::group_by_speaker;
use crate::schema::events::{AudioMeter, Usage, UsageFlow};
use crate::schema::options::{NativeMap, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub const PATH: &str = "/v1/listen";

/// Typed provider-native options for Deepgram Transcription. Raw query overrides go through `HttpOptions::query`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DeepgramTranscriptionOptions {
    /// Smart format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smart_format: Option<bool>,
    /// Punctuate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub punctuate: Option<bool>,
    /// Paragraphs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paragraphs: Option<bool>,
    /// Utterances.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utterances: Option<bool>,
    /// Detect language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detect_language: Option<Value>,
    /// Keyterm.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyterm: Option<Vec<String>>,
    /// Diarize model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diarize_model: Option<String>,
    /// Filler words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filler_words: Option<bool>,
    /// Numerals.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub numerals: Option<bool>,
    /// Mip opt out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mip_opt_out: Option<bool>,
    /// Tag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<Value>,
}

impl DeepgramTranscriptionOptions {
    /// Create a new `DeepgramTranscriptionOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set keyterm.
    pub fn keyterm(mut self, terms: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.keyterm = Some(terms.into_iter().map(Into::into).collect());
        self
    }

    /// Set smart format.
    pub fn smart_format(mut self, smart_format: bool) -> Self {
        self.smart_format = Some(smart_format);
        self
    }

    /// Set punctuate.
    pub fn punctuate(mut self, punctuate: bool) -> Self {
        self.punctuate = Some(punctuate);
        self
    }

    /// Set paragraphs.
    pub fn paragraphs(mut self, paragraphs: bool) -> Self {
        self.paragraphs = Some(paragraphs);
        self
    }

    /// Set utterances.
    pub fn utterances(mut self, utterances: bool) -> Self {
        self.utterances = Some(utterances);
        self
    }

    /// Set detect language.
    pub fn detect_language(mut self, detect_language: Value) -> Self {
        self.detect_language = Some(detect_language);
        self
    }

    /// Set diarize model.
    pub fn diarize_model(mut self, diarize_model: impl Into<String>) -> Self {
        self.diarize_model = Some(diarize_model.into());
        self
    }

    /// Set filler words.
    pub fn filler_words(mut self, filler_words: bool) -> Self {
        self.filler_words = Some(filler_words);
        self
    }

    /// Set numerals.
    pub fn numerals(mut self, numerals: bool) -> Self {
        self.numerals = Some(numerals);
        self
    }

    /// Set mip opt out.
    pub fn mip_opt_out(mut self, mip_opt_out: bool) -> Self {
        self.mip_opt_out = Some(mip_opt_out);
        self
    }

    /// Set tag.
    pub fn tag(mut self, tag: Value) -> Self {
        self.tag = Some(tag);
        self
    }
}

impl From<DeepgramTranscriptionOptions> for NativeMap {
    fn from(options: DeepgramTranscriptionOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct DeepgramTranscriptionProtocol;

#[derive(Debug, Deserialize)]
struct WireWord {
    word: String,
    start: f64,
    end: f64,
    confidence: Option<f64>,
    speaker: Option<u64>,
    punctuated_word: Option<String>,
}

impl WireWord {
    fn display_text(&self) -> &str {
        self.punctuated_word.as_deref().unwrap_or(&self.word)
    }
}

#[derive(Debug, Deserialize)]
struct WireAlternative {
    transcript: String,
    words: Option<Vec<WireWord>>,
}

#[derive(Debug, Deserialize)]
struct WireChannel {
    alternatives: Option<Vec<WireAlternative>>,
    detected_language: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireUtterance {
    start: f64,
    end: f64,
    transcript: String,
    speaker: Option<u64>,
    words: Option<Vec<WireWord>>,
}

#[derive(Debug, Deserialize)]
struct WireResults {
    channels: Vec<WireChannel>,
    utterances: Option<Vec<WireUtterance>>,
}

#[derive(Debug, Deserialize)]
struct WireMetadata {
    request_id: Option<String>,
    duration: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct ListenResponse {
    metadata: Option<WireMetadata>,
    results: WireResults,
}

impl TranscriptionProtocol for DeepgramTranscriptionProtocol {
    fn id(&self) -> &'static str {
        "deepgram-transcription"
    }

    fn name(&self) -> &'static str {
        "Deepgram"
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
        let mut unsupported = Vec::new();
        if request.prompt.is_some() {
            unsupported.push("prompt");
        }
        if request.speakers.is_some() {
            unsupported.push("speakers");
        }
        if let Some(first) = unsupported.first() {
            return Err(AiError::unsupported_for(
                format!("media.{first}"),
                provider,
                route,
                format!(
                    "{provider}/{route} does not support {}",
                    unsupported.join(", ")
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
        let mut query_map = Map::new();
        query_map.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        query_map.insert("smart_format".into(), Value::Bool(true));
        if let Some(lang) = &request.language {
            query_map.insert("language".into(), Value::String(lang.clone()));
        } else {
            query_map.insert("detect_language".into(), Value::Bool(true));
        }
        if request.diarize == Some(true) {
            query_map.insert("diarize_model".into(), Value::String("latest".into()));
        }
        if request.diarize == Some(true)
            || request.timestamps == Some(TranscriptionTimestamps::Segment)
        {
            query_map.insert("utterances".into(), Value::Bool(true));
        }
        if !request.native_raw.is_empty() {
            deep_merge_json(&mut query_map, request.native_raw.clone());
        }
        let query = query_from_map(self.id(), &query_map)?;

        if let Some(url) = request.audio.remote_url() {
            let mut body = Map::new();
            body.insert("url".into(), Value::String(url.to_owned()));
            request.http.merge_body_into(&mut body)?;
            return Ok(MediaBody::json_with_query(body, query));
        }

        if request.http.body.is_some() {
            return Err(AiError::invalid_request(format!(
                "{} sends inline audio as the raw body, so http.body cannot apply",
                self.name()
            )));
        }
        let audio = request.audio.inline_bytes(self.id())?;
        Ok(MediaBody::binary(
            audio,
            request.audio.media_type.clone(),
            query,
        ))
    }

    fn decode_inline(
        &self,
        request: &TranscriptionRequest,
        response: ExecutedResponse,
    ) -> BoxFuture<'_, Result<TranscriptionResponse>> {
        let route_id = request.model.api().name().to_owned();
        let metadata_key = request.model.metadata_key().to_owned();
        Box::pin(async move {
            let http = response.http_context();
            let raw = response.text().await?;
            let parsed: ListenResponse = serde_json::from_str(&raw).map_err(|err| {
                AiError::invalid_output(
                    &route_id,
                    format!("Deepgram returned an invalid response: {err}"),
                    Some(raw.clone()),
                )
                .with_http_context(http.clone())
            })?;

            let channel = parsed.results.channels.first();
            let Some(alternative) = channel
                .and_then(|c| c.alternatives.as_ref())
                .and_then(|a| a.first())
            else {
                return Err(AiError::invalid_output(
                    &route_id,
                    "Deepgram returned no transcript",
                    Some(raw),
                )
                .with_http_context(http));
            };

            let segments = parsed.results.utterances.map(|utterances| {
                utterances
                    .into_iter()
                    .flat_map(|utt| match utt.words {
                        Some(words) if !words.is_empty() => group_by_speaker(&words, |w| w.speaker)
                            .into_iter()
                            .map(|turn| {
                                let text = turn
                                    .iter()
                                    .map(|w| w.display_text())
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                TranscriptionSegment {
                                    text,
                                    start_seconds: turn[0].start,
                                    end_seconds: turn[turn.len() - 1].end,
                                    speaker: turn[0].speaker.map(|s| s.to_string()),
                                }
                            })
                            .collect::<Vec<_>>(),
                        _ => vec![TranscriptionSegment {
                            text: utt.transcript,
                            start_seconds: utt.start,
                            end_seconds: utt.end,
                            speaker: utt.speaker.map(|s| s.to_string()),
                        }],
                    })
                    .collect()
            });

            let words = alternative.words.as_ref().map(|ws| {
                ws.iter()
                    .map(|w| TranscriptionWord {
                        text: w.display_text().to_owned(),
                        start_seconds: w.start,
                        end_seconds: w.end,
                        speaker: w.speaker.map(|s| s.to_string()),
                        confidence: w.confidence,
                    })
                    .collect()
            });

            let duration = parsed.metadata.as_ref().and_then(|m| m.duration);
            let request_id = parsed.metadata.as_ref().and_then(|m| m.request_id.clone());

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

            let native = request_id.map(|rid| {
                let mut inner = Map::new();
                inner.insert("requestId".into(), Value::String(rid));
                let mut map = BTreeMap::new();
                map.insert(metadata_key, inner);
                map
            });

            Ok(TranscriptionResponse {
                text: alternative.transcript.clone(),
                segments,
                words,
                language: channel
                    .and_then(|c| c.detected_language.as_ref())
                    .map(|l| l.to_ascii_lowercase()),
                duration_seconds: duration,
                usage,
                native,
            })
        })
    }
}

/// Construct the reusable Deepgram Transcription [`Api`].
pub fn api() -> Api {
    Api::transcription(
        "deepgram-transcription",
        Arc::new(DeepgramTranscriptionProtocol),
    )
}
