//! Speech generation (text-to-speech) types, streaming events, protocol trait, and client.

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_core::Stream;
use futures_util::StreamExt;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::api::ApiImpl;
use crate::client::{Client, RunOptions};
use crate::error::{AiError, Result};
use crate::media::job::ProgressEvent;
use crate::media::{MediaBody, MediaMode, SentBodyMeta, execute_media_http, merge_native_defaults};
use crate::provider::Model;
use crate::sanitize;
use crate::schema::events::Usage;
use crate::schema::media::MediaAsset;
use crate::schema::native_options::SpeechNativeOptions;
use crate::schema::options::{
    HttpOptions, NativeMap, NativeMetadata, SpeechFormat, deep_merge_json,
};
use crate::secret::Secret;
use crate::transport::ExecutedResponse;

/// Provider-native voice identifier: a voice name or ID string, or `{ id }` for OpenAI custom voices.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SpeechVoice {
    /// Name variant.
    Name(String),
    /// ID variant.
    Id {
        /// Provider-specific custom voice identifier.
        id: String,
    },
}

impl SpeechVoice {
    /// Name.
    pub fn name(value: impl Into<String>) -> Self {
        Self::Name(value.into())
    }

    /// Return ID.
    pub fn id(value: impl Into<String>) -> Self {
        Self::Id { id: value.into() }
    }

    /// Return the canonical string representation.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Name(s) | Self::Id { id: s } => s,
        }
    }
}

impl From<&str> for SpeechVoice {
    fn from(value: &str) -> Self {
        Self::Name(value.to_owned())
    }
}

impl From<String> for SpeechVoice {
    fn from(value: String) -> Self {
        Self::Name(value)
    }
}

impl Serialize for SpeechVoice {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Name(s) => serializer.serialize_str(s),
            Self::Id { id } => {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("id", id)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for SpeechVoice {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Name(String),
            Id { id: String },
        }
        match Raw::deserialize(deserializer)? {
            Raw::Name(s) => Ok(Self::Name(s)),
            Raw::Id { id } => Ok(Self::Id { id }),
        }
    }
}

/// One alignment timestamp entry (characters on ElevenLabs, words on Cartesia).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SpeechTimestamp {
    /// Text content.
    pub text: String,
    /// Start offset in seconds.
    #[serde(rename = "startSeconds")]
    pub start_seconds: f64,
    /// End offset in seconds.
    #[serde(rename = "endSeconds")]
    pub end_seconds: f64,
}

impl SpeechTimestamp {
    /// Create a new `SpeechTimestamp`.
    pub fn new(text: impl Into<String>, start_seconds: f64, end_seconds: f64) -> Self {
        Self {
            text: text.into(),
            start_seconds,
            end_seconds,
        }
    }
}

/// Strictly positive, finite speech playback speed (`> 0.0` and finite), mirroring
/// `Schema.Finite.check(Schema.isGreaterThan(0))` in `packages/ai/src/speech.ts`.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct SpeechSpeed(f64);

impl SpeechSpeed {
    /// Parse a speech speed, rejecting `<= 0.0`, `NaN`, and infinities with `InvalidRequest`.
    pub fn new(value: f64) -> Result<Self> {
        if !value.is_finite() || value <= 0.0 {
            return Err(AiError::invalid_request(format!(
                "speech speed must be a finite number greater than 0, got {value}"
            )));
        }
        Ok(Self(value))
    }

    /// Get.
    pub fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for SpeechSpeed {
    type Error = AiError;

    fn try_from(value: f64) -> Result<Self> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for SpeechSpeed {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let value = f64::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// Normalized speech generation request constructed with [`SpeechRequest::new`].
#[derive(Debug, Clone)]
pub struct SpeechRequest {
    /// Target model selected from a configured provider.
    pub model: Model,
    /// Text content.
    pub text: String,
    /// Provider-specific voice identifier.
    pub voice: Option<SpeechVoice>,
    /// Target output audio format.
    pub format: Option<crate::schema::options::SpeechFormat>,
    /// Playback speed multiplier.
    pub speed: Option<SpeechSpeed>,
    /// BCP-47 or provider language identifier.
    pub language: Option<String>,
    /// Guidance or style instructions for the model.
    pub instructions: Option<String>,
    /// Timestamp granularity requested from the provider.
    pub timestamps: Option<bool>,
    /// Typed, protocol-validated per-provider speech options.
    pub native: Option<SpeechNativeOptions>,
    /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
    pub http: HttpOptions,
    /// Per-request credential override taking precedence over provider auth.
    pub api_key: Option<Secret>,
    pub(crate) native_raw: NativeMap,
}

impl SpeechRequest {
    /// Create a new `SpeechRequest`.
    pub fn new(model: Model, text: impl Into<String>) -> Self {
        Self {
            model,
            text: text.into(),
            voice: None,
            format: None,
            speed: None,
            language: None,
            instructions: None,
            timestamps: None,
            native: None,
            http: HttpOptions::default(),
            api_key: None,
            native_raw: NativeMap::new(),
        }
    }

    /// Set voice.
    pub fn voice(mut self, voice: impl Into<SpeechVoice>) -> Self {
        self.voice = Some(voice.into());
        self
    }

    /// Set the desired output audio format.
    pub fn format(mut self, format: impl Into<crate::schema::options::SpeechFormat>) -> Self {
        self.format = Some(format.into());
        self
    }

    /// Set speed.
    pub fn speed(mut self, speed: SpeechSpeed) -> Self {
        self.speed = Some(speed);
        self
    }

    /// Set language.
    pub fn language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    /// Set instructions.
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Set timestamps.
    pub fn timestamps(mut self, timestamps: bool) -> Self {
        self.timestamps = Some(timestamps);
        self
    }

    /// Attach typed, protocol-checked per-provider speech options.
    pub fn native(mut self, options: impl Into<SpeechNativeOptions>) -> Self {
        self.native = Some(options.into());
        self
    }

    /// Set HTTP.
    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    /// Set API key.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }
}

/// Completed speech generation response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SpeechResponse {
    /// Audio asset payload.
    pub audio: MediaAsset,
    /// Timestamp granularity requested from the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamps: Option<Vec<SpeechTimestamp>>,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl SpeechResponse {
    /// Create a new `SpeechResponse`.
    pub fn new(audio: MediaAsset) -> Self {
        Self {
            audio,
            timestamps: None,
            usage: None,
            native: None,
        }
    }

    /// Set alignment timestamps.
    pub fn timestamps(mut self, timestamps: impl IntoIterator<Item = SpeechTimestamp>) -> Self {
        self.timestamps = Some(timestamps.into_iter().collect());
        self
    }

    /// Attach usage reported for the response.
    pub fn usage(mut self, usage: Usage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Attach provider-native metadata.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }
}

/// Terminal speech stream event carrying the assembled audio clip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SpeechFinishEvent {
    /// Audio asset payload.
    pub audio: MediaAsset,
    /// Token, modality, or billing usage reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
}

impl SpeechFinishEvent {
    /// Create a new `SpeechFinishEvent`.
    pub fn new(audio: MediaAsset) -> Self {
        Self {
            audio,
            usage: None,
            native: None,
        }
    }

    /// Attach usage reported for the response.
    pub fn usage(mut self, usage: Usage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Attach provider-native metadata.
    pub fn native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }
}

/// Provider-neutral speech streaming event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum SpeechEvent {
    /// Generation progress variant.
    GenerationProgress(ProgressEvent),
    /// Audio delta variant.
    AudioDelta {
        /// Streamed data chunk.
        #[serde(with = "bytes_as_base64")]
        chunk: Bytes,
    },
    /// Timestamps variant.
    Timestamps {
        /// Collection of items.
        items: Vec<SpeechTimestamp>,
    },
    /// Finish variant.
    Finish(Box<SpeechFinishEvent>),
}

/// Fold a slice of speech events into a [`SpeechResponse`].
pub(crate) fn collect_speech_events(events: Vec<SpeechEvent>) -> Result<SpeechResponse> {
    let mut timestamps = Vec::new();
    let mut finish = None;
    for event in events {
        match event {
            SpeechEvent::Timestamps { items } => timestamps.extend(items),
            SpeechEvent::Finish(done) => {
                finish = Some((done.audio, done.usage, done.native));
            }
            SpeechEvent::GenerationProgress(_) | SpeechEvent::AudioDelta { .. } => {}
        }
    }
    let Some((audio, usage, native)) = finish else {
        return Err(AiError::incomplete_stream(
            "The speech stream completed without a finish event",
        ));
    };
    Ok(SpeechResponse {
        audio,
        timestamps: if timestamps.is_empty() {
            None
        } else {
            Some(timestamps)
        },
        usage,
        native,
    })
}

/// Stream of [`SpeechEvent`] items with convenience `.collect_response()` folding.
pub struct SpeechEventStream {
    inner: Pin<Box<dyn Stream<Item = Result<SpeechEvent>> + Send>>,
}

impl SpeechEventStream {
    /// Create a new `SpeechEventStream`.
    pub fn new(stream: impl Stream<Item = Result<SpeechEvent>> + Send + 'static) -> Self {
        Self {
            inner: Box::pin(stream),
        }
    }

    /// Pull the next [`SpeechEvent`] from this stream without requiring `futures_util::StreamExt`.
    pub async fn next(&mut self) -> Option<Result<SpeechEvent>> {
        self.inner.next().await
    }

    /// Set collect response.
    pub async fn collect_response(mut self) -> Result<SpeechResponse> {
        let mut events = Vec::new();
        while let Some(item) = self.inner.next().await {
            events.push(item?);
        }
        collect_speech_events(events)
    }
}

impl Stream for SpeechEventStream {
    type Item = Result<SpeechEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

/// Pure wire protocol implemented by every built-in speech API.
pub(crate) trait SpeechProtocol: Send + Sync {
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;

    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    fn path(&self, request: &SpeechRequest, mode: MediaMode) -> String;

    fn encode_request(&self, request: &SpeechRequest, mode: MediaMode) -> Result<MediaBody>;

    fn decode_stream(
        &self,
        request: &SpeechRequest,
        mode: MediaMode,
        meta: &SentBodyMeta,
        response: ExecutedResponse,
    ) -> SpeechEventStream;
}

/// Speech generation client handle obtained via [`Client::speech`].
#[derive(Clone, Copy)]
pub struct SpeechClient<'a> {
    client: &'a Client,
}

define_media_run_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`SpeechClient::generate`].
    pub struct SpeechGenerateCall<'a>(SpeechClient, SpeechRequest) -> SpeechResponse {
        run = run_generate;
    }
}

define_media_run_call! {
    /// Fluent [`IntoFuture`] call builder returned by [`SpeechClient::stream`].
    pub struct SpeechStreamCall<'a>(SpeechClient, SpeechRequest) -> SpeechEventStream {
        run = run_stream;
    }
}

impl<'a> SpeechClient<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Generate speech audio and collect the full [`SpeechResponse`].
    pub fn generate(&self, request: SpeechRequest) -> SpeechGenerateCall<'a> {
        SpeechGenerateCall {
            client: *self,
            request,
            options: RunOptions::default(),
        }
    }

    async fn run_generate(
        &self,
        request: SpeechRequest,
        options: RunOptions,
    ) -> Result<SpeechResponse> {
        self.client.ensure_not_disposed()?;
        crate::retry::retry_future(
            self.client.retry_for(&options),
            crate::retry::RetryKind::Unexecuted,
            self.client.clock().as_ref(),
            || async {
                self.run_mode(request.clone(), MediaMode::Generate, options.clone())
                    .await?
                    .collect_response()
                    .await
            },
        )
        .await
    }

    /// Stream incremental speech audio chunks and timestamps.
    pub fn stream(&self, request: SpeechRequest) -> SpeechStreamCall<'a> {
        SpeechStreamCall {
            client: *self,
            request,
            options: RunOptions::default(),
        }
    }

    async fn run_stream(
        &self,
        request: SpeechRequest,
        options: RunOptions,
    ) -> Result<SpeechEventStream> {
        self.client.ensure_not_disposed()?;
        let client = self.client.clone();
        let retry = self.client.retry_for(&options).clone();
        let stream = crate::retry::retry_stream(
            &retry,
            crate::retry::RetryKind::Unexecuted,
            self.client.clock().clone(),
            move || {
                let client = client.clone();
                let request = request.clone();
                let options = options.clone();
                async move {
                    SpeechClient::new(&client)
                        .run_mode(request, MediaMode::Stream, options)
                        .await
                }
            },
        )
        .await?;
        Ok(SpeechEventStream::new(stream))
    }

    async fn run_mode(
        &self,
        request: SpeechRequest,
        mode: MediaMode,
        options: RunOptions,
    ) -> Result<SpeechEventStream> {
        let protocol = match &request.model.api().implementation {
            ApiImpl::Speech(protocol) => protocol.clone(),
            _ => {
                return Err(AiError::invalid_request(format!(
                    "Model `{}` uses `{:?}` API `{}`, not a speech API",
                    request.model.id(),
                    request.model.kind(),
                    request.model.api().name()
                )));
            }
        };

        let mut resolved = request;
        if let Some(opts) = &resolved.native {
            opts.validate_for(protocol.id())?;
            deep_merge_json(&mut resolved.native_raw, opts.to_wire_map());
        }
        resolved.native_raw = merge_native_defaults(&resolved.model, &resolved.native_raw);
        let merged_http = resolved.model.http().merge(&resolved.http);
        resolved.http = merged_http.clone();
        sanitize::object(&mut resolved.native_raw);
        sanitize::http(&mut resolved.http);
        sanitize::text(&mut resolved.text);
        sanitize::wire(&mut resolved.format, SpeechFormat::as_str);
        sanitize::optional(&mut resolved.language);
        sanitize::optional(&mut resolved.instructions);
        if let Some(SpeechVoice::Name(voice) | SpeechVoice::Id { id: voice }) = &mut resolved.voice
        {
            sanitize::text(voice);
        }

        let body = protocol.encode_request(&resolved, mode)?;
        let meta = SentBodyMeta::from_body(&body);
        let path = resolved
            .model
            .api()
            .overrides
            .path
            .clone()
            .unwrap_or_else(|| protocol.path(&resolved, mode));

        let response = execute_media_http(
            self.client.executor()?,
            &resolved.model,
            "POST",
            &path,
            Some(body),
            protocol.fixed_headers(),
            &resolved.http,
            resolved.api_key.as_ref(),
            &options,
        )
        .await?;

        let http_ctx = response.http_context();
        let raw_stream = protocol.decode_stream(&resolved, mode, &meta, response);
        let mapped =
            raw_stream.map(move |item| item.map_err(|err| err.with_http_context(http_ctx.clone())));
        Ok(SpeechEventStream::new(mapped))
    }
}

mod bytes_as_base64 {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use bytes::Bytes;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &Bytes, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Bytes, D::Error> {
        let s = String::deserialize(deserializer)?;
        STANDARD
            .decode(&s)
            .map(Bytes::from)
            .map_err(serde::de::Error::custom)
    }
}
