//! Deepgram Speech (`/v1/speak`) protocol mirroring `packages/ai/src/protocols/deepgram-speech.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::Api;
use crate::error::{AiError, Result};
use crate::media::speech::{SpeechEventStream, SpeechProtocol, SpeechRequest};
use crate::media::{MediaBody, MediaMode, SentBodyMeta, query_from_map};
use crate::protocols::shared::json_number_f64;
use crate::protocols::speech_common::{
    AudioOutputDesc, PcmEncoding, header_input_characters, parse_sample_rate, pcm,
    pull_raw_audio_stream,
};
use crate::schema::media::MediaInfo;
use crate::schema::options::NativeMap;
use crate::transport::ExecutedResponse;

pub const DEFAULT_BASE_URL: &str = "https://api.deepgram.com";
pub const PATH: &str = "/v1/speak";

/// Typed provider-native options for Deepgram Speech. Raw query overrides go through `HttpOptions::query`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DeepgramSpeechOptions {
    /// Encoding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    /// Container.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// Sample rate.
    #[serde(rename = "sampleRate", skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// Bit rate.
    #[serde(rename = "bitRate", skip_serializing_if = "Option::is_none")]
    pub bit_rate: Option<u32>,
    /// Mip opt out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mip_opt_out: Option<bool>,
    /// Tag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

impl DeepgramSpeechOptions {
    /// Create a new `DeepgramSpeechOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set encoding.
    pub fn encoding(mut self, encoding: impl Into<String>) -> Self {
        self.encoding = Some(encoding.into());
        self
    }

    /// Set container.
    pub fn container(mut self, container: impl Into<String>) -> Self {
        self.container = Some(container.into());
        self
    }

    /// Set sample rate.
    pub fn sample_rate(mut self, rate: u32) -> Self {
        self.sample_rate = Some(rate);
        self
    }

    /// Set bit rate.
    pub fn bit_rate(mut self, rate: u32) -> Self {
        self.bit_rate = Some(rate);
        self
    }

    /// Set mip opt out.
    pub fn mip_opt_out(mut self, mip_opt_out: bool) -> Self {
        self.mip_opt_out = Some(mip_opt_out);
        self
    }

    /// Set tag.
    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.tag = Some(tag.into());
        self
    }
}

impl From<DeepgramSpeechOptions> for NativeMap {
    fn from(options: DeepgramSpeechOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct DeepgramSpeechProtocol;

fn format_defaults(format: &str) -> Option<(&'static str, Option<&'static str>)> {
    match format {
        "mp3" => Some(("mp3", None)),
        "wav" => Some(("linear16", Some("wav"))),
        "pcm" => Some(("linear16", Some("none"))),
        "opus" => Some(("opus", None)),
        "flac" => Some(("flac", None)),
        "aac" => Some(("aac", None)),
        _ => None,
    }
}

fn resolved_audio_format(request: &SpeechRequest) -> (Option<String>, Option<String>) {
    let from_fmt = request
        .format
        .as_ref()
        .map(|f| f.as_str())
        .and_then(format_defaults);
    let encoding = request
        .native_raw
        .get("encoding")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| from_fmt.map(|(e, _)| e.to_owned()));
    let container = request
        .native_raw
        .get("container")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| from_fmt.and_then(|(_, c)| c.map(str::to_owned)));
    (encoding, container)
}

fn headerless_encoding(encoding: &str) -> Option<(PcmEncoding, u32)> {
    match encoding {
        "linear16" => Some((PcmEncoding::PcmS16le, 24000)),
        "mulaw" => Some((PcmEncoding::PcmMulaw, 8000)),
        "alaw" => Some((PcmEncoding::PcmAlaw, 8000)),
        _ => None,
    }
}

impl SpeechProtocol for DeepgramSpeechProtocol {
    fn id(&self) -> &'static str {
        "deepgram-speech"
    }

    fn name(&self) -> &'static str {
        "Deepgram"
    }

    fn path(&self, _request: &SpeechRequest, _mode: MediaMode) -> String {
        PATH.to_owned()
    }

    fn encode_request(&self, request: &SpeechRequest, _mode: MediaMode) -> Result<MediaBody> {
        let provider = request.model.provider();
        let route = request.model.api().name();

        let mut unsupported = Vec::new();
        if request.voice.is_some() {
            unsupported.push("voice");
        }
        if request.language.is_some() {
            unsupported.push("language");
        }
        if request.instructions.is_some() {
            unsupported.push("instructions");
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

        if request.timestamps == Some(true) {
            return Err(AiError::unsupported_for(
                "media.timestamps",
                provider,
                route,
                format!("{} does not return timestamps", self.name()),
            ));
        }
        if let Some(format) = request.format.as_ref().map(|f| f.as_str())
            && format_defaults(format).is_none()
            && request.native_raw.get("encoding").is_none()
        {
            return Err(AiError::unsupported_for(
                "media.format",
                provider,
                route,
                format!(
                    "{} has no encoding for format \"{format}\"; pass native.encoding",
                    self.name()
                ),
            ));
        }

        let mut query_map = Map::new();
        for (k, v) in &request.native_raw {
            if !matches!(
                k.as_str(),
                "encoding" | "container" | "sampleRate" | "bitRate"
            ) {
                query_map.insert(k.clone(), v.clone());
            }
        }
        query_map.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        let (encoding, container_opt) = resolved_audio_format(request);
        if let Some(enc) = encoding {
            query_map.insert("encoding".into(), Value::String(enc));
        }
        if let Some(cont) = container_opt {
            query_map.insert("container".into(), Value::String(cont));
        }
        if let Some(sr) = request.native_raw.get("sampleRate")
            && !sr.is_null()
        {
            query_map.insert("sample_rate".into(), sr.clone());
        }
        if let Some(br) = request.native_raw.get("bitRate")
            && !br.is_null()
        {
            query_map.insert("bit_rate".into(), br.clone());
        }
        if let Some(speed) = request.speed
            && let Some(num) = json_number_f64(speed.get())
        {
            query_map.insert("speed".into(), num);
        }

        let query = query_from_map(self.id(), &query_map)?;

        let mut body = Map::new();
        body.insert("text".into(), Value::String(request.text.clone()));
        request.http.merge_body_into(&mut body)?;

        Ok(MediaBody::json_with_query(body, query))
    }

    fn decode_stream(
        &self,
        request: &SpeechRequest,
        _mode: MediaMode,
        _meta: &SentBodyMeta,
        response: ExecutedResponse,
    ) -> SpeechEventStream {
        let route_id = request.model.api().name().to_owned();
        let metadata_key = request.model.metadata_key().to_owned();
        let content_type = response.header("content-type").map(str::to_owned);
        let request_id = response.header("dg-request-id").map(str::to_owned);
        let model_name = response.header("dg-model-name").map(str::to_owned);
        let usage = header_input_characters(response.header("dg-char-count"));
        let (encoding, container_opt) = resolved_audio_format(request);
        let native_sample_rate = request
            .native_raw
            .get("sampleRate")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());

        let headerless = encoding.as_deref().and_then(headerless_encoding);
        let effective_container = container_opt
            .as_deref()
            .or_else(|| headerless.map(|_| "wav"));

        let desc = if effective_container == Some("none")
            && let Some((pcm_enc, default_sr)) = headerless
        {
            let sr = parse_sample_rate(content_type.as_deref())
                .or(native_sample_rate)
                .unwrap_or(default_sr);
            pcm(pcm_enc, Some(sr), content_type)
        } else {
            let format_label = if effective_container == Some("wav") {
                "wav".to_owned()
            } else {
                encoding.unwrap_or_else(|| "mp3".to_owned())
            };
            AudioOutputDesc {
                media_type: content_type,
                info: MediaInfo {
                    format: Some(format_label),
                    ..MediaInfo::default()
                },
            }
        };

        let native = if request_id.is_none() && model_name.is_none() {
            None
        } else {
            let mut inner = Map::new();
            if let Some(rid) = request_id {
                inner.insert("requestId".into(), Value::String(rid));
            }
            if let Some(mn) = model_name {
                inner.insert("modelName".into(), Value::String(mn));
            }
            let mut map = BTreeMap::new();
            map.insert(metadata_key, inner);
            Some(map)
        };

        pull_raw_audio_stream(response.body, route_id, desc, usage, native)
    }
}

/// Construct the reusable Deepgram Speech [`Api`].
pub fn api() -> Api {
    Api::speech("deepgram-speech", Arc::new(DeepgramSpeechProtocol))
}
