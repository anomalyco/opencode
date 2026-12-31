use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::error::{AiError, Result};
use crate::schema::ids::ProviderId;
use crate::schema::options::NativeMetadata;
use crate::transport::HttpMiddleware;

pub(crate) const OCTET_STREAM: &str = "application/octet-stream";

/// Coarse media category derived from a MIME type (mirrors `Media.kindOf` in TS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaKind {
    /// Image variant.
    Image,
    /// Video variant.
    Video,
    /// Audio variant.
    Audio,
    /// Document variant.
    Document,
    /// Other variant.
    Other,
}

impl MediaKind {
    /// Return the canonical string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Document => "document",
            Self::Other => "other",
        }
    }

    /// From media type.
    pub fn from_media_type(media_type: &str) -> Self {
        kind_of(media_type)
    }
}

/// Derive a [`MediaKind`] from a MIME type string.
pub fn kind_of(media_type: &str) -> MediaKind {
    let lower = media_type.to_ascii_lowercase();
    if lower.starts_with("image/") {
        return MediaKind::Image;
    }
    if lower.starts_with("video/") {
        return MediaKind::Video;
    }
    if lower.starts_with("audio/") {
        return MediaKind::Audio;
    }
    if lower == "application/pdf" || lower.starts_with("text/") {
        return MediaKind::Document;
    }
    MediaKind::Other
}

/// Support rule for one media kind on a language [`Api`](crate::Api).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MediaSupportRule {
    /// The API does not encode this media kind.
    #[default]
    None,
    /// The API encodes any MIME subtype of this kind.
    Any,
    /// The API encodes only these exact lowercase MIME types.
    Types(&'static [&'static str]),
}

impl MediaSupportRule {
    fn allows(self, essence: &str) -> bool {
        match self {
            Self::None => false,
            Self::Any => true,
            Self::Types(types) => types.contains(&essence),
        }
    }
}

/// Per-kind media input support declared by a language [`Api`](crate::Api).
///
/// Mirrors `Media.Support` in `@opencode/ai`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MediaSupport {
    /// Image (`image/*`) input support.
    pub image: MediaSupportRule,
    /// Document (`application/pdf`, `text/*`, and other non-image/audio/video files) input support.
    pub document: MediaSupportRule,
    /// Audio (`audio/*`) input support.
    pub audio: MediaSupportRule,
    /// Video (`video/*`) input support.
    pub video: MediaSupportRule,
}

impl MediaSupport {
    /// Support for all four media kinds (any subtype).
    pub const ALL: Self = Self {
        image: MediaSupportRule::Any,
        document: MediaSupportRule::Any,
        audio: MediaSupportRule::Any,
        video: MediaSupportRule::Any,
    };

    /// Support for image, PDF-only document, audio, and video (Chat Completions).
    #[cfg(proto_openai_chat)]
    pub(crate) const CHAT: Self = Self {
        image: MediaSupportRule::Any,
        document: MediaSupportRule::Types(&["application/pdf"]),
        audio: MediaSupportRule::Any,
        video: MediaSupportRule::Any,
    };

    /// Support for image, any document, and video (no audio; generic Open Responses).
    #[cfg(proto_open_responses)]
    pub(crate) const IMAGE_DOC_VIDEO: Self = Self {
        image: MediaSupportRule::Any,
        document: MediaSupportRule::Any,
        audio: MediaSupportRule::None,
        video: MediaSupportRule::Any,
    };

    /// Support for image, PDF/plain-text documents, and video (no audio; Anthropic Messages).
    #[cfg(proto_anthropic_messages)]
    pub(crate) const MESSAGES: Self = Self {
        image: MediaSupportRule::Any,
        document: MediaSupportRule::Types(&["application/pdf", "text/plain"]),
        audio: MediaSupportRule::None,
        video: MediaSupportRule::Any,
    };
}

/// Metadata passed to the formatter in [`replace_unsupported_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnsupportedMedia<'a> {
    /// Declared MIME type of the omitted media part or tool-result file.
    pub media_type: &'a str,
    /// Optional filename associated with the omitted item.
    pub filename: Option<&'a str>,
}

pub(crate) fn mime_essence(value: &str) -> String {
    value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn canonical_mime(essence: &str) -> &str {
    match essence {
        "image/jpg" => "image/jpeg",
        "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "audio/wav",
        "audio/mp3" | "audio/mpga" => "audio/mpeg",
        "audio/x-aac" => "audio/aac",
        "audio/x-flac" => "audio/flac",
        "audio/m4a" | "audio/x-m4a" => "audio/mp4",
        "audio/x-aiff" => "audio/aiff",
        "video/mov" => "video/quicktime",
        "video/avi" => "video/x-msvideo",
        "video/wmv" => "video/x-ms-wmv",
        "video/mpg" | "video/mpegs" => "video/mpeg",
        other => other,
    }
}

/// Whether `model` (its API's declared [`MediaSupport`] and its input modalities, when present)
/// accepts `media_type`.
///
/// Undeclared `api.media()` or `model.modalities()` are treated as permissive so custom APIs and
/// unknown models are not rejected. Mirrors `Media.supports` in `@opencode/ai`.
pub fn supports(model: &crate::provider::Model, media_type: &str) -> bool {
    let essence = mime_essence(media_type);
    if !essence.contains('/') {
        return false;
    }
    let kind = match kind_of(&essence) {
        MediaKind::Image => "image",
        MediaKind::Audio => "audio",
        MediaKind::Video => "video",
        MediaKind::Document | MediaKind::Other => "document",
    };
    if let Some(declared) = model.api().media() {
        let rule = match kind {
            "image" => declared.image,
            "audio" => declared.audio,
            "video" => declared.video,
            _ => declared.document,
        };
        // Protocol allowlists match exact MIME keys as each encoder looks them up (e.g. Bedrock rejects `video/mov`).
        if !rule.allows(&essence) {
            return false;
        }
    }
    let Some(modalities) = model.modalities() else {
        return true;
    };
    if modalities.input.is_empty() {
        return false;
    }
    if kind == "document" {
        if essence == "application/pdf" {
            return modalities.input.iter().any(|entry| {
                matches!(
                    mime_essence(entry).as_str(),
                    "application/pdf" | "pdf" | "document"
                )
            });
        }
        if essence.starts_with("text/") {
            return modalities.input.iter().any(|entry| {
                let normalized = mime_essence(entry);
                normalized == essence || normalized == "text" || normalized == "document"
            });
        }
        // Catalogs only enumerate text, PDF, and image/audio/video modalities; other documents
        // (e.g. Office files) are governed by `api.media().document`.
        return true;
    }
    let canonical = canonical_mime(&essence);
    modalities.input.iter().any(|entry| {
        let normalized = mime_essence(entry);
        let entry_canonical = canonical_mime(&normalized);
        entry_canonical == kind || entry_canonical == canonical
    })
}

fn map_changed<T: Clone>(items: &[T], mut f: impl FnMut(&T) -> Option<T>) -> Option<Vec<T>> {
    let mut out: Option<Vec<T>> = None;
    for (i, item) in items.iter().enumerate() {
        match f(item) {
            Some(updated) => {
                let buf = out.get_or_insert_with(|| items[..i].to_vec());
                buf.push(updated);
            }
            None => {
                if let Some(buf) = &mut out {
                    buf.push(item.clone());
                }
            }
        }
    }
    out
}

/// Replace media parts and tool-result file items that `model` does not support with
/// `[Unsupported <mediaType> omitted]`.
///
/// Returns `Cow::Borrowed(messages)` with no cloning when nothing is replaced.
/// Mirrors `Media.replaceUnsupported` in `@opencode/ai`.
pub fn replace_unsupported<'a>(
    messages: &'a [crate::schema::messages::Message],
    model: &crate::provider::Model,
) -> Cow<'a, [crate::schema::messages::Message]> {
    replace_unsupported_with(messages, model, |info| {
        format!("[Unsupported {} omitted]", info.media_type)
    })
}

/// Like [`replace_unsupported`], using `format` to render each omitted item's replacement text.
pub fn replace_unsupported_with<'a>(
    messages: &'a [crate::schema::messages::Message],
    model: &crate::provider::Model,
    mut format: impl FnMut(UnsupportedMedia<'_>) -> String,
) -> Cow<'a, [crate::schema::messages::Message]> {
    use crate::schema::messages::{
        AssistantContentPart, AssistantMessage, Message, TextPart, ToolMessage, ToolResultPart,
        UserContentPart, UserMessage,
    };
    use crate::schema::tools::{ToolResultContentPart, ToolResultValue};

    let replace_tool_result = |part: &ToolResultPart,
                               fmt: &mut dyn FnMut(UnsupportedMedia<'_>) -> String|
     -> Option<ToolResultPart> {
        let ToolResultValue::Content { value } = &part.result else {
            return None;
        };
        let next = map_changed(value, |item| match item {
            ToolResultContentPart::File { mime, filename, .. } if !supports(model, mime) => {
                Some(ToolResultContentPart::Text {
                    text: fmt(UnsupportedMedia {
                        media_type: mime,
                        filename: filename.as_deref(),
                    }),
                })
            }
            _ => None,
        })?;
        let mut updated = part.clone();
        updated.result = ToolResultValue::Content { value: next };
        Some(updated)
    };

    let replaced = map_changed(messages, |message| match message {
        Message::System(_) => None,
        Message::User(msg) => {
            let content = map_changed(&msg.content, |part| match part {
                UserContentPart::Media(m) if !supports(model, &m.media.media_type) => Some(
                    UserContentPart::Text(TextPart::new(format(UnsupportedMedia {
                        media_type: &m.media.media_type,
                        filename: m.filename.as_deref(),
                    }))),
                ),
                _ => None,
            })?;
            Some(Message::User(UserMessage {
                content,
                native: msg.native.clone(),
            }))
        }
        Message::Assistant(msg) => {
            let content = map_changed(&msg.content, |part| match part {
                AssistantContentPart::Media(m) if !supports(model, &m.media.media_type) => Some(
                    AssistantContentPart::Text(TextPart::new(format(UnsupportedMedia {
                        media_type: &m.media.media_type,
                        filename: m.filename.as_deref(),
                    }))),
                ),
                AssistantContentPart::ToolResult(tr) => {
                    replace_tool_result(tr, &mut format).map(AssistantContentPart::ToolResult)
                }
                _ => None,
            })?;
            Some(Message::Assistant(AssistantMessage {
                content,
                native: msg.native.clone(),
            }))
        }
        Message::Tool(msg) => {
            let content = map_changed(&msg.content, |tr| replace_tool_result(tr, &mut format))?;
            Some(Message::Tool(ToolMessage { content }))
        }
    });

    match replaced {
        Some(owned) => Cow::Owned(owned),
        None => Cow::Borrowed(messages),
    }
}

/// Container-independent facts about a media payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    /// Width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Duration seconds.
    #[serde(rename = "durationSeconds", skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    /// Sample rate.
    #[serde(rename = "sampleRate", skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// Channels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<u32>,
    /// Encoding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    /// Requested output audio or data format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
}

/// Synchronous view of an inline payload (`Bytes` or `Base64`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineMedia {
    /// Lowercased MIME type.
    pub media_type: String,
    /// Base64.
    pub base64: String,
    /// Data URL.
    pub data_url: String,
}

/// Runtime-only state kept off the serialized asset representation.
///
/// Payload caches use lock-free `OnceLock` cells keyed by the URL they were computed from so
/// cloning or mutating `source` never serves stale bytes and reads never lock or panic.
#[derive(Default)]
pub(crate) struct AssetRuntime {
    pub has_declared_media_type: bool,
    /// The URL for which `download_headers` / `download_middlewares` were issued.
    pub credentials_url: Option<String>,
    pub download_headers: BTreeMap<String, String>,
    pub download_middlewares: Vec<Arc<dyn HttpMiddleware>>,
    pub cached_bytes: OnceLock<(Option<String>, Bytes)>,
    pub cached_base64: OnceLock<(Option<String>, String)>,
}

impl Clone for AssetRuntime {
    fn clone(&self) -> Self {
        Self {
            has_declared_media_type: self.has_declared_media_type,
            credentials_url: self.credentials_url.clone(),
            download_headers: self.download_headers.clone(),
            download_middlewares: self.download_middlewares.clone(),
            cached_bytes: OnceLock::new(),
            cached_base64: OnceLock::new(),
        }
    }
}

/// Serializable source of a [`MediaAsset`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum MediaSource {
    /// Bytes variant.
    Bytes {
        /// Data.
        #[serde(with = "bytes_as_base64")]
        data: Bytes,
    },
    /// Base64 variant.
    Base64 {
        /// Data.
        data: String,
    },
    /// URL variant.
    Url {
        /// Target URL of the request or resource.
        url: String,
    },
    /// Ref variant.
    Ref {
        /// Canonical provider identifier.
        provider: ProviderId,
        /// Unique identifier.
        id: String,
    },
}

impl fmt::Debug for MediaSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bytes { data } => f.debug_struct("Bytes").field("data", data).finish(),
            Self::Base64 { data } => f.debug_struct("Base64").field("data", data).finish(),
            Self::Url { url } => f
                .debug_struct("Url")
                .field("url", &crate::secret::RedactedUrl(url))
                .finish(),
            Self::Ref { provider, id } => f
                .debug_struct("Ref")
                .field("provider", provider)
                .field("id", id)
                .finish(),
        }
    }
}

/// Shared asset representation across messages, tool results, and media modalities.
///
/// Download headers and middleware for authenticated provider URLs are runtime-only
/// (never serialized into JSON) and bound to the origin of the URL they were issued for.
#[derive(Clone, Serialize, Deserialize)]
pub struct MediaAsset {
    /// IANA media (MIME) type.
    #[serde(rename = "mediaType")]
    pub media_type: String,
    /// Backing media source (bytes, base64, URL, or provider reference).
    pub source: MediaSource,
    /// Epoch milliseconds after which a `Url` source expires (matches TS `Media.Source.Url.expiresAt`).
    #[serde(rename = "expiresAt", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Optional media metadata such as dimensions or audio encoding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<Box<MediaInfo>>,
    /// Provider-native metadata returned by or replayed to the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeMetadata>,
    #[serde(skip)]
    pub(crate) runtime: Arc<AssetRuntime>,
}

impl PartialEq for MediaAsset {
    fn eq(&self, other: &Self) -> bool {
        self.media_type == other.media_type
            && self.source == other.source
            && self.expires_at == other.expires_at
            && self.info == other.info
            && self.native == other.native
    }
}

impl fmt::Debug for MediaAsset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaAsset")
            .field("media_type", &self.media_type)
            .field("source", &self.source)
            .field("expires_at", &self.expires_at)
            .field("info", &self.info)
            .field("native", &self.native)
            .finish()
    }
}

impl MediaAsset {
    fn new_inner(source: MediaSource, media_type: String, has_declared_media_type: bool) -> Self {
        let credentials_url = match &source {
            MediaSource::Url { url } => Some(url.clone()),
            _ => None,
        };
        Self {
            media_type,
            source,
            expires_at: None,
            info: None,
            native: None,
            runtime: Arc::new(AssetRuntime {
                has_declared_media_type,
                credentials_url,
                ..AssetRuntime::default()
            }),
        }
    }

    /// Build an asset from raw bytes and a declared MIME type.
    pub fn from_bytes(data: impl Into<Bytes>, media_type: impl Into<String>) -> Self {
        Self::new_inner(
            MediaSource::Bytes { data: data.into() },
            media_type.into(),
            true,
        )
    }

    /// Build a bytes asset, sniffing magic bytes when `media_type` is `None`, falling back to `application/octet-stream`.
    pub(crate) fn bytes_opt(data: impl Into<Bytes>, media_type: Option<&str>) -> Self {
        let data = data.into();
        let resolved = media_type
            .map(str::to_owned)
            .or_else(|| detect_media_type(&data).map(str::to_owned))
            .unwrap_or_else(|| OCTET_STREAM.to_owned());
        Self::new_inner(MediaSource::Bytes { data }, resolved, true)
    }

    /// Build an asset from a base64 payload and a declared MIME type.
    pub fn from_base64(data: impl Into<String>, media_type: impl Into<String>) -> Self {
        Self::new_inner(
            MediaSource::Base64 { data: data.into() },
            media_type.into(),
            true,
        )
    }

    /// Build a URL asset. Chain [`.media_type(...)`](Self::media_type) when the MIME type is known.
    pub fn from_url(url: impl Into<String>) -> Self {
        Self::new_inner(
            MediaSource::Url { url: url.into() },
            OCTET_STREAM.to_owned(),
            false,
        )
    }

    /// Build a URL asset with optional media type and optional epoch-millisecond expiry.
    #[cfg(any(feature = "image", feature = "video"))]
    pub(crate) fn url_opt(
        url: impl Into<String>,
        media_type: Option<&str>,
        expires_at: Option<u64>,
    ) -> Self {
        let mut asset = Self::from_url(url);
        if let Some(mt) = media_type {
            asset = asset.media_type(mt);
        }
        asset.expires_at = expires_at;
        asset
    }

    /// Build a provider file reference asset. Chain [`.media_type(...)`](Self::media_type) when the MIME type is known.
    pub fn from_provider_ref(provider: impl Into<ProviderId>, id: impl Into<String>) -> Self {
        Self::new_inner(
            MediaSource::Ref {
                provider: provider.into(),
                id: id.into(),
            },
            OCTET_STREAM.to_owned(),
            false,
        )
    }

    /// Declare an explicit MIME type on this asset.
    pub fn media_type(mut self, media_type: impl Into<String>) -> Self {
        self.media_type = media_type.into();
        self.runtime_mut().has_declared_media_type = true;
        self
    }

    /// Return info.
    pub fn info(&self) -> Option<&MediaInfo> {
        self.info.as_deref()
    }

    /// Return native.
    pub fn native(&self) -> Option<&NativeMetadata> {
        self.native.as_ref()
    }

    #[cfg(feature = "transcription")]
    pub(crate) fn inline_bytes(&self, route: &str) -> Result<Bytes> {
        match &self.source {
            MediaSource::Bytes { data } => Ok(data.clone()),
            MediaSource::Base64 { data } => STANDARD.decode(data).map(Bytes::from).map_err(|err| {
                AiError::invalid_request(format!(
                    "{route} media contains invalid base64 data: {err}"
                ))
            }),
            MediaSource::Url { .. } => Err(AiError::invalid_request(format!(
                "{route} requires inline media (bytes or base64); url sources must be materialized first"
            ))),
            MediaSource::Ref { .. } => Err(AiError::invalid_request(format!(
                "{route} requires inline media (bytes or base64); ref sources must be materialized first"
            ))),
        }
    }

    #[cfg(any(feature = "transcription", feature = "openai-responses"))]
    pub(crate) fn provider_ref_id(&self, provider: &str) -> Option<&str> {
        match &self.source {
            MediaSource::Ref {
                provider: ref_provider,
                id,
            } if ref_provider == provider => Some(id.as_str()),
            _ => None,
        }
    }

    /// Asynchronously read a local file into an owned `Bytes` [`MediaAsset`], sniffing its MIME
    /// type from magic bytes then extension.
    pub async fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        crate::media::io::file(path).await
    }

    /// Synchronously read a local file into an owned `Bytes` [`MediaAsset`] (for non-async callers).
    pub fn from_file_sync(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|err| {
            AiError::invalid_request(format!(
                "Failed to read media file {}: {err}",
                path.display()
            ))
        })?;
        let detected = file_media_type(&data, &path.to_string_lossy());
        Ok(Self::bytes_opt(data, detected))
    }

    /// Read this asset's decoded bytes (downloads `Url` sources once and caches them).
    pub async fn bytes(&self, client: &crate::client::Client) -> Result<Bytes> {
        client.ensure_not_disposed()?;
        crate::media::io::bytes(client, self).await
    }

    /// Read this asset's base64 payload.
    pub async fn base64(&self, client: &crate::client::Client) -> Result<String> {
        client.ensure_not_disposed()?;
        crate::media::io::base64(client, self).await
    }

    /// Read this asset as a `data:<mediaType>;base64,...` URL.
    pub async fn data_url(&self, client: &crate::client::Client) -> Result<String> {
        client.ensure_not_disposed()?;
        crate::media::io::data_url(client, self).await
    }

    /// Stream this asset's bytes without buffering uncached `Url` downloads.
    pub async fn chunks(
        &self,
        client: &crate::client::Client,
    ) -> Result<crate::transport::TimedBodyStream> {
        client.ensure_not_disposed()?;
        crate::media::io::chunks(client, self).await
    }

    /// Materialize a `Url` asset into owned bytes before it expires; inline assets return as-is.
    pub async fn materialize(&self, client: &crate::client::Client) -> Result<MediaAsset> {
        client.ensure_not_disposed()?;
        crate::media::io::materialize(client, self).await
    }

    /// Stream this asset's bytes into a file atomically via a temporary sibling file.
    pub async fn write(
        &self,
        client: &crate::client::Client,
        path: impl AsRef<Path>,
    ) -> Result<()> {
        client.ensure_not_disposed()?;
        crate::media::io::write(client, self, path).await
    }

    /// Return a copy with updated info.
    pub fn with_info(mut self, info: MediaInfo) -> Self {
        self.info = Some(Box::new(info));
        self
    }

    /// Return a copy with updated native.
    pub fn with_native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(native);
        self
    }

    /// Return a copy with updated expires at.
    pub fn with_expires_at(mut self, expires_at: u64) -> Self {
        self.expires_at = Some(expires_at);
        self
    }

    fn runtime_mut(&mut self) -> &mut AssetRuntime {
        Arc::make_mut(&mut self.runtime)
    }

    /// Attach runtime-only headers used when downloading this `Url` source (bound to its origin, never serialized).
    pub fn with_download_headers(mut self, headers: BTreeMap<String, String>) -> Self {
        let issued = match &self.source {
            MediaSource::Url { url } => Some(url.clone()),
            _ => None,
        };
        let rt = self.runtime_mut();
        rt.credentials_url = issued;
        rt.download_headers = headers
            .into_iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v))
            .collect();
        self
    }

    /// Attach one runtime-only header used when downloading this `Url` source (bound to its origin, never serialized).
    pub fn with_download_header(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        let issued = match &self.source {
            MediaSource::Url { url } => Some(url.clone()),
            _ => None,
        };
        let rt = self.runtime_mut();
        if rt.credentials_url.is_none() {
            rt.credentials_url = issued;
        }
        rt.download_headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    /// Attach runtime-only middleware used when downloading this `Url` source (bound to its origin, never serialized).
    pub fn with_download_middlewares(mut self, middlewares: Vec<Arc<dyn HttpMiddleware>>) -> Self {
        let issued = match &self.source {
            MediaSource::Url { url } => Some(url.clone()),
            _ => None,
        };
        let rt = self.runtime_mut();
        rt.credentials_url = issued;
        rt.download_middlewares = middlewares;
        self
    }

    /// Return kind.
    pub fn kind(&self) -> MediaKind {
        kind_of(&self.media_type)
    }

    /// Runtime-only download headers attached to this URL asset, if any.
    pub fn download_headers(&self) -> &BTreeMap<String, String> {
        &self.runtime.download_headers
    }

    /// Runtime-only download middleware attached to this URL asset, if any.
    pub fn download_middlewares(&self) -> &[Arc<dyn HttpMiddleware>] {
        &self.runtime.download_middlewares
    }

    /// Whether `url` matches the origin for which runtime download credentials were issued.
    pub(crate) fn credentials_match_url(&self, url: &str) -> bool {
        let Some(issued) = self.runtime.credentials_url.as_deref() else {
            return false;
        };
        if issued == url {
            return true;
        }
        match (url::Url::parse(issued), url::Url::parse(url)) {
            (Ok(a), Ok(b)) => a.origin() == b.origin(),
            _ => false,
        }
    }

    /// Whether this asset is valid as an image input: either `kind == Image`, or a `Url`/`Ref`
    /// whose media type was not explicitly stated (left for the provider to check).
    #[cfg(feature = "video")]
    pub(crate) fn is_valid_image(&self) -> bool {
        self.kind() == MediaKind::Image
            || (matches!(
                self.source,
                MediaSource::Url { .. } | MediaSource::Ref { .. }
            ) && !self.runtime.has_declared_media_type
                && self.media_type == OCTET_STREAM)
    }

    /// Parse a `data:<media_type>[;...];base64,<payload>` URL, returning `None` when the value is not a base64 data URL.
    ///
    /// Mirrors `Media.parseDataUrl` in `@opencode/ai`.
    pub fn parse_data_url(value: &str) -> Option<Self> {
        let rest = strip_ascii_prefix(value, b"data:")?;
        let (meta, payload) = rest.split_once(',')?;
        let lower_meta = meta.to_ascii_lowercase();
        let base64_pos = lower_meta.rfind(";base64")?;
        if base64_pos + 7 != lower_meta.len() {
            return None;
        }
        let mime_part = meta.get(..base64_pos)?;
        let media_type = mime_part.split(';').next().unwrap_or("").trim();
        if media_type.is_empty() {
            return None;
        }
        Some(Self::from_base64(payload, media_type))
    }

    /// Parse a `data:<mime>;base64,<data>` URL, failing with [`AiErrorReason::InvalidRequest`](crate::AiErrorReason::InvalidRequest) if malformed.
    ///
    /// Mirrors `Media.fromDataUrl` in `@opencode/ai`.
    pub fn from_data_url(data_url: &str) -> Result<Self> {
        Self::parse_data_url(data_url).ok_or_else(|| {
            AiError::invalid_request("Media data URLs must contain a MIME type and base64 data")
        })
    }

    fn inline_base64_cow(&self) -> Option<Cow<'_, str>> {
        match &self.source {
            MediaSource::Base64 { data } => Some(Cow::Borrowed(data.as_str())),
            MediaSource::Bytes { data } => {
                let (cached_url, cached) = self
                    .runtime
                    .cached_base64
                    .get_or_init(|| (None, STANDARD.encode(data)));
                // `source` is public and `runtime` is shared across clones, so the cell may
                // already hold bytes cached for a prior `Url` source.
                if cached_url.is_none() {
                    Some(Cow::Borrowed(cached.as_str()))
                } else {
                    Some(Cow::Owned(STANDARD.encode(data)))
                }
            }
            MediaSource::Url { .. } | MediaSource::Ref { .. } => None,
        }
    }

    /// Synchronous inline payload view; `None` for `Url` and `Ref` sources.
    pub fn inline(&self) -> Option<InlineMedia> {
        let base64 = self.inline_base64_cow()?.into_owned();
        let media_type = self.media_type.to_ascii_lowercase();
        let data_url = format!("data:{media_type};base64,{base64}");
        Some(InlineMedia {
            media_type,
            base64,
            data_url,
        })
    }

    /// Return a `data:<mediaType>;base64,...` URL for inline sources, or the raw URL for `Url` sources.
    #[cfg(any(test, fuzzing, any_language_protocol, feature = "transcription"))]
    pub(crate) fn wire_url(&self) -> Option<String> {
        if let Some(data_url) = self.inline_data_url() {
            return Some(data_url);
        }
        match &self.source {
            MediaSource::Url { url } => Some(url.clone()),
            MediaSource::Ref { .. } | MediaSource::Bytes { .. } | MediaSource::Base64 { .. } => {
                None
            }
        }
    }

    /// Return inline base64 payload for `Bytes` or `Base64` sources.
    pub fn inline_base64(&self) -> Option<String> {
        self.inline_base64_cow().map(Cow::into_owned)
    }

    /// Return a `data:<mediaType>;base64,...` URL for inline sources only (`Bytes` or `Base64`).
    pub fn inline_data_url(&self) -> Option<String> {
        let base64 = self.inline_base64_cow()?;
        let media_type = self.media_type.to_ascii_lowercase();
        Some(format!("data:{media_type};base64,{base64}"))
    }

    /// Decode base64 bytes synchronously for inline sources (`Bytes` or `Base64`).
    #[cfg(any(fuzzing, feature = "image", feature = "video"))]
    pub(crate) fn decode_inline_bytes(&self) -> Result<Option<Bytes>> {
        match &self.source {
            MediaSource::Bytes { data } => Ok(Some(data.clone())),
            MediaSource::Base64 { data } => {
                if let Some((cached_url, cached)) = self.runtime.cached_bytes.get()
                    && cached_url.is_none()
                {
                    return Ok(Some(cached.clone()));
                }
                let decoded = decode_base64_str(data).map_err(|err| {
                    AiError::invalid_request(format!(
                        "Media asset contains invalid base64 data: {err}"
                    ))
                })?;
                let bytes = Bytes::from(decoded);
                let _ = self.runtime.cached_bytes.set((None, bytes.clone()));
                Ok(Some(bytes))
            }
            MediaSource::Url { .. } | MediaSource::Ref { .. } => Ok(None),
        }
    }

    /// Return the remote URL if this asset's source is `MediaSource::Url`.
    #[cfg(any(proto_open_responses, feature = "transcription"))]
    pub(crate) fn remote_url(&self) -> Option<&str> {
        match &self.source {
            MediaSource::Url { url } => Some(url.as_str()),
            _ => None,
        }
    }

    /// Build a `MediaAsset` from a tool-result file entry, letting `mime` override any data-URL prefix.
    #[cfg(any(
        test,
        fuzzing,
        proto_anthropic_messages,
        proto_openai_chat,
        proto_open_responses,
        feature = "openai-responses",
        feature = "mistral"
    ))]
    pub(crate) fn from_tool_file(
        uri: Option<&str>,
        data: Option<&str>,
        mime: &str,
    ) -> Option<Self> {
        if let Some(b64) = data {
            return Some(Self::from_base64(b64, mime));
        }
        let uri = uri?;
        if let Some(mut asset) = Self::parse_data_url(uri) {
            asset.media_type = mime.to_owned();
            return Some(asset);
        }
        if uri.contains("://") {
            return Some(Self::from_url(uri).media_type(mime));
        }
        Some(Self::from_base64(uri, mime))
    }
}

fn strip_ascii_prefix<'a>(value: &'a str, prefix: &[u8]) -> Option<&'a str> {
    debug_assert!(prefix.is_ascii());
    value
        .as_bytes()
        .get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .and_then(|_| value.get(prefix.len()..))
}

pub(crate) fn decode_base64_str(raw: &str) -> std::result::Result<Vec<u8>, base64::DecodeError> {
    let cleaned: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    STANDARD
        .decode(&cleaned)
        .or_else(|_| URL_SAFE.decode(&cleaned))
        .or_else(|_| URL_SAFE_NO_PAD.decode(&cleaned))
}

// Callers sniff short prefixes (48–64 bytes), so cap `ftyp` size instead of requiring the full box
// to be present. 1024 bytes allows 252 compatible brands, forces two leading NUL bytes (rejecting
// plain text), and bounds scanning.
const MAX_FTYP_BOX_SIZE: usize = 1024;

fn is_mp4_brand(brand: &[u8]) -> bool {
    matches!(
        brand,
        [b'm', b'p', b'4', _]
            | b"isom"
            | [b'i', b's', b'o', b'2'..=b'9']
            | b"avc1"
            | b"M4V "
            | b"dash"
            | b"f4v "
    )
}

/// Sniff a MIME type from leading magic bytes (`packages/ai/src/utils/media-type.ts`).
pub fn detect_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" {
        match &bytes[8..12] {
            b"WEBP" => return Some("image/webp"),
            b"WAVE" => return Some("audio/wav"),
            b"AVI " => return Some("video/x-msvideo"),
            _ => {}
        }
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"FORM" && matches!(&bytes[8..12], b"AIFF" | b"AIFC") {
        return Some("audio/aiff");
    }
    if bytes.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let box_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        if (12..=MAX_FTYP_BOX_SIZE).contains(&box_size) && box_size.is_multiple_of(4) {
            let brand = &bytes[8..12];
            let box_end = box_size.min(bytes.len());
            let (compat, _) = bytes[16.min(box_end)..box_end].as_chunks::<4>();
            let generic = matches!(brand, b"mif1" | b"msf1");
            if matches!(brand, b"avif" | b"avis")
                || (generic && (compat.contains(b"avif") || compat.contains(b"avis")))
            {
                return Some("image/avif");
            }
            if generic || matches!(brand, b"heic" | b"heix" | b"hevc" | b"hevx") {
                return Some("image/heic");
            }
            if brand == b"qt  " {
                return Some("video/quicktime");
            }
            if brand == b"M4A " {
                return Some("audio/mp4");
            }
            if is_mp4_brand(brand) || compat.iter().any(|c| is_mp4_brand(c)) {
                return Some("video/mp4");
            }
        }
    }
    if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        let head = &bytes[4..bytes.len().min(64)];
        if head.windows(11).any(|w| w == b"\x42\x82\x88matroska") {
            return Some("video/x-matroska");
        }
        return Some("video/webm");
    }
    if bytes.len() >= 4 && bytes.starts_with(&[0x49, 0x44, 0x33]) && (2..=4).contains(&bytes[3]) {
        return Some("audio/mpeg");
    }
    if bytes.len() >= 3 && bytes[0] == 0xff {
        if (bytes[1] & 0xf6) == 0xf0 {
            return Some("audio/aac");
        }
        let layer = (bytes[1] >> 1) & 0x03;
        if (bytes[1] & 0xe0) == 0xe0
            && ((bytes[1] >> 3) & 0x03) != 1
            && (layer == 1 || layer == 2)
            && (bytes[2] >> 4) != 0x0f
            && ((bytes[2] >> 2) & 0x03) != 0x03
        {
            return Some("audio/mpeg");
        }
    }
    if bytes.starts_with(&[0x4f, 0x67, 0x67, 0x53, 0x00]) {
        if bytes.len() >= 35 && &bytes[28..35] == b"\x80theora" {
            return Some("video/ogg");
        }
        return Some("audio/ogg");
    }
    // FLAC stream marker followed by the mandatory 34-byte STREAMINFO metadata block header (RFC 9639 §8.1).
    if bytes.len() >= 8
        && &bytes[0..4] == b"fLaC"
        && (bytes[4] & 0x7f) == 0
        && &bytes[5..8] == b"\x00\x00\x22"
    {
        return Some("audio/flac");
    }
    None
}

const EXTENSIONS: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("heic", "image/heic"),
    ("heif", "image/heif"),
    ("pdf", "application/pdf"),
    ("mp4", "video/mp4"),
    ("mov", "video/quicktime"),
    ("webm", "video/webm"),
    ("mkv", "video/x-matroska"),
    ("avi", "video/x-msvideo"),
    ("mp3", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("wav", "audio/wav"),
    ("ogg", "audio/ogg"),
    ("flac", "audio/flac"),
    ("aac", "audio/aac"),
    ("aif", "audio/aiff"),
    ("aiff", "audio/aiff"),
    ("txt", "text/plain"),
    ("md", "text/markdown"),
    ("csv", "text/csv"),
];

#[cfg(any_queued_media)]
const EXTENSION_ALIASES: &[(&str, &str)] = &[
    ("audio/mp3", "mp3"),
    ("audio/m4a", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/webm", "webm"),
    ("audio/wave", "wav"),
    ("audio/x-wav", "wav"),
    ("audio/x-flac", "flac"),
    ("audio/aiff", "aiff"),
];

/// Media type of a file's contents: sniffed magic bytes first, then the path's extension.
pub(crate) fn file_media_type(bytes: &[u8], path: &str) -> Option<&'static str> {
    detect_media_type(bytes).or_else(|| {
        let name = path.rsplit(['/', '\\']).next()?;
        let (stem, ext) = name.rsplit_once('.')?;
        if stem.is_empty() || ext.is_empty() {
            return None;
        }
        let ext = ext.to_ascii_lowercase();
        EXTENSIONS
            .iter()
            .find(|(e, _)| *e == ext)
            .map(|(_, mime)| *mime)
    })
}

/// File extension for a MIME type.
#[cfg(any_queued_media)]
pub(crate) fn media_type_extension(media_type: &str) -> Option<&'static str> {
    let base = media_type.split(';').next()?.trim().to_ascii_lowercase();
    if let Some((_, ext)) = EXTENSION_ALIASES.iter().find(|(m, _)| *m == base) {
        return Some(*ext);
    }
    EXTENSIONS
        .iter()
        .find(|(_, mime)| *mime == base)
        .map(|(ext, _)| *ext)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AiErrorReason;

    #[test]
    fn parse_and_from_data_url_match_ts_semantics() {
        let parsed: Option<MediaAsset> =
            MediaAsset::parse_data_url("data:image/png;base64,iVBORw0KGgo=");
        let asset = parsed.expect("valid data url returns Some");
        assert_eq!(asset.media_type, "image/png");
        assert_eq!(
            asset.source,
            MediaSource::Base64 {
                data: "iVBORw0KGgo=".into()
            }
        );

        let with_params =
            MediaAsset::parse_data_url("DATA:text/plain;charset=utf-8;BASE64,aGk=").unwrap();
        assert_eq!(with_params.media_type, "text/plain");

        assert!(MediaAsset::parse_data_url("https://example.test/a.png").is_none());
        assert!(MediaAsset::parse_data_url("data:image/png,raw").is_none());
        assert!(MediaAsset::parse_data_url("data:;base64,aGk=").is_none());

        let strict: Result<MediaAsset> =
            MediaAsset::from_data_url("data:image/png;base64,iVBORw0KGgo=");
        assert_eq!(strict.unwrap(), asset);

        for invalid in [
            "https://example.test/a.png",
            "data:image/png,raw",
            "data:;base64,aGk=",
        ] {
            let err = MediaAsset::from_data_url(invalid).unwrap_err();
            assert!(
                matches!(err.reason(), AiErrorReason::InvalidRequest { .. }),
                "expected InvalidRequest for {invalid}, got {err:?}"
            );
        }
    }

    #[test]
    fn parse_data_url_and_make_handle_multibyte_utf8_prefix_boundaries() {
        // Multi-byte UTF-8 sequences crossing byte offsets 5 ("data:"), 7 ("http://"), and 8 ("https://").
        for input in [
            "ééé",
            "éééé",
            "🎉🎉",
            "http://é",
            "https:/é",
            "dataé,base64",
        ] {
            assert!(MediaAsset::parse_data_url(input).is_none());
            assert!(MediaAsset::from_data_url(input).is_err());
        }
    }
    #[test]
    fn supports_and_replace_unsupported_match_ts_semantics() {
        use crate::api::Api;
        use crate::provider::{ModelDefinition, Provider};
        use crate::schema::events::EventStream;
        use crate::schema::messages::{
            AssistantContentPart, AssistantMessage, MediaPart, Message, TextPart, ToolResultPart,
            UserContentPart, UserMessage,
        };
        use crate::schema::options::ModelModalities;
        use crate::schema::tools::{ToolResultContentPart, ToolResultValue};

        let custom = Provider::builder("custom")
            .api(Api::custom_language("custom", |_| {
                Ok(EventStream::new(futures_util::stream::empty()))
            }))
            .build()
            .unwrap();
        let permissive = custom.try_model("m").unwrap();
        assert_eq!(permissive.api().media(), None);
        assert!(permissive.supports_media("image/png"));
        assert!(permissive.supports_media("audio/wav"));
        assert!(permissive.supports_media("application/octet-stream"));
        assert!(!permissive.supports_media("not-a-mime"));

        let restricted = custom
            .try_model_with(
                "m",
                ModelDefinition {
                    modalities: Some(ModelModalities {
                        input: vec!["text".into(), "image/png".into(), "application/pdf".into()],
                        output: vec!["text".into()],
                    }),
                    ..ModelDefinition::default()
                },
            )
            .unwrap();
        assert!(supports(&restricted, " IMAGE/PNG ; charset=binary "));
        assert!(!supports(&restricted, "image/gif"));
        assert!(supports(&restricted, "application/pdf"));
        assert!(!supports(&restricted, "video/mp4"));

        let ok_messages = vec![Message::User(UserMessage::new(vec![
            UserContentPart::Media(MediaPart::new(MediaAsset::from_base64("AQID", "image/png"))),
        ]))];
        assert!(matches!(
            replace_unsupported(&ok_messages, &restricted),
            Cow::Borrowed(_)
        ));

        let mut gif = MediaPart::new(MediaAsset::from_base64("AQID", "image/gif"));
        gif.filename = Some("cat.gif".into());
        let messages = vec![
            Message::User(UserMessage::new(vec![UserContentPart::Media(gif)])),
            Message::Assistant(AssistantMessage::new(vec![
                AssistantContentPart::Media(MediaPart::new(MediaAsset::from_base64(
                    "AQID",
                    "audio/wav",
                ))),
                AssistantContentPart::ToolResult(ToolResultPart {
                    id: "c0".into(),
                    name: "fetch".into(),
                    namespace: None,
                    result: ToolResultValue::Content {
                        value: vec![ToolResultContentPart::File {
                            uri: Some("data:video/mp4;base64,AQID".into()),
                            data: None,
                            mime: "video/mp4".into(),
                            filename: Some("clip.mp4".into()),
                        }],
                    },
                    running: None,
                    provider_executed: None,
                    cache: None,
                    native: None,
                }),
            ])),
            Message::tool(ToolResultPart {
                id: "c1".into(),
                name: "read".into(),
                namespace: None,
                result: ToolResultValue::Content {
                    value: vec![
                        ToolResultContentPart::File {
                            uri: Some("data:image/png;base64,AQID".into()),
                            data: None,
                            mime: "image/png".into(),
                            filename: None,
                        },
                        ToolResultContentPart::File {
                            uri: Some("data:audio/ogg;base64,AQID".into()),
                            data: None,
                            mime: "audio/ogg".into(),
                            filename: None,
                        },
                    ],
                },
                running: None,
                provider_executed: None,
                cache: None,
                native: None,
            }),
        ];

        let replaced = replace_unsupported(&messages, &restricted);
        assert!(matches!(replaced, Cow::Owned(_)));
        assert_eq!(
            replaced[0],
            Message::User(UserMessage::new(vec![UserContentPart::Text(
                TextPart::new("[Unsupported image/gif omitted]")
            )]))
        );
        let Message::Assistant(asst) = &replaced[1] else {
            panic!("expected assistant");
        };
        assert_eq!(
            asst.content[0],
            AssistantContentPart::Text(TextPart::new("[Unsupported audio/wav omitted]"))
        );
        let AssistantContentPart::ToolResult(tr) = &asst.content[1] else {
            panic!("expected tool result");
        };
        assert_eq!(
            tr.result,
            ToolResultValue::Content {
                value: vec![ToolResultContentPart::Text {
                    text: "[Unsupported video/mp4 omitted]".into(),
                }],
            }
        );
        let Message::Tool(tool_msg) = &replaced[2] else {
            panic!("expected tool");
        };
        assert_eq!(
            tool_msg.content[0].result,
            ToolResultValue::Content {
                value: vec![
                    ToolResultContentPart::File {
                        uri: Some("data:image/png;base64,AQID".into()),
                        data: None,
                        mime: "image/png".into(),
                        filename: None,
                    },
                    ToolResultContentPart::Text {
                        text: "[Unsupported audio/ogg omitted]".into(),
                    },
                ],
            }
        );

        let custom_fmt = replace_unsupported_with(&messages[..1], &restricted, |info| {
            format!(
                "dropped:{}:{}",
                info.filename.unwrap_or(""),
                info.media_type
            )
        });
        assert_eq!(
            custom_fmt[0],
            Message::User(UserMessage::new(vec![UserContentPart::Text(
                TextPart::new("dropped:cat.gif:image/gif")
            )]))
        );
    }

    #[cfg(feature = "all-providers")]
    #[test]
    fn protocol_media_support_and_loop_fallback() {
        use crate::agent_loop::next_request;
        use crate::provider::Provider;
        use crate::schema::events::TextResponse;
        use crate::schema::finish::{FinishDetails, FinishReason};
        use crate::schema::messages::{
            AssistantMessage, MediaPart, Message, ToolCallPart, UserContentPart, UserMessage,
        };
        use crate::schema::request::TextRequest;
        use crate::schema::tools::{ToolResultContentPart, ToolResultValue};
        use crate::tool::{DispatchResult, PendingCall};

        assert_eq!(
            crate::apis::chat_completions().media(),
            Some(MediaSupport::CHAT)
        );
        assert_eq!(
            crate::apis::responses().media(),
            Some(MediaSupport::IMAGE_DOC_VIDEO)
        );
        assert_eq!(
            crate::protocols::openai_responses::api().media(),
            Some(MediaSupport::ALL)
        );
        assert_eq!(
            crate::protocols::meta_responses::api().media(),
            Some(MediaSupport::ALL)
        );
        assert_eq!(
            crate::protocols::xai_responses::api().media(),
            Some(MediaSupport::IMAGE_DOC_VIDEO)
        );
        assert_eq!(
            crate::apis::messages().media(),
            Some(MediaSupport::MESSAGES)
        );
        assert_eq!(crate::apis::gemini().media(), Some(MediaSupport::ALL));
        assert!(matches!(
            crate::apis::interactions().media().unwrap().document,
            MediaSupportRule::Types(types) if types.contains(&"text/csv") && !types.contains(&"text/plain")
        ));
        assert_eq!(
            crate::apis::mistral_chat().media().unwrap().video,
            MediaSupportRule::None
        );
        assert_eq!(
            crate::apis::cohere_chat().media().unwrap().document,
            MediaSupportRule::None
        );

        let bedrock = Provider::builder("bedrock")
            .api(crate::apis::converse())
            .build()
            .unwrap()
            .try_model("nova")
            .unwrap();
        assert!(bedrock.supports_media("image/png"));
        assert!(!bedrock.supports_media("image/svg+xml"));
        assert!(bedrock.supports_media("audio/wav; codecs=1"));
        assert!(!bedrock.supports_media("audio/aiff"));

        let cohere = Provider::builder("cohere")
            .api(crate::apis::cohere_chat())
            .build()
            .unwrap()
            .try_model("command")
            .unwrap();
        let user = Message::User(UserMessage::new(vec![UserContentPart::Media(
            MediaPart::new(MediaAsset::from_base64("UklGRg==", "audio/wav")),
        )]));
        let req = TextRequest::messages(cohere, vec![user.clone()]);
        let call = ToolCallPart {
            id: "c1".into(),
            name: "read".into(),
            namespace: None,
            input: serde_json::json!({}),
            provider_executed: None,
            cache: None,
            native: None,
        };
        let resp = TextResponse {
            message: AssistantMessage::new(vec![]),
            usage: None,
            finish: FinishDetails::new(FinishReason::ToolCalls),
        };
        let next = next_request(
            &req,
            &resp,
            &[PendingCall {
                call,
                error: None,
                result: None,
            }],
            &[DispatchResult {
                result: ToolResultValue::Content {
                    value: vec![ToolResultContentPart::File {
                        uri: Some("data:application/pdf;base64,JVBERg==".into()),
                        data: None,
                        mime: "application/pdf".into(),
                        filename: None,
                    }],
                },
                events: Vec::new(),
            }],
        );
        assert_eq!(next.messages[0], user);
        let Message::Tool(tool_msg) = &next.messages[2] else {
            panic!("expected tool message");
        };
        assert_eq!(
            tool_msg.content[0].result,
            ToolResultValue::Content {
                value: vec![ToolResultContentPart::Text {
                    text: "[Unsupported application/pdf omitted]".into(),
                }],
            }
        );
    }
    #[cfg(feature = "all-providers")]
    #[test]
    fn supports_non_pdf_documents_and_mime_aliases() {
        use crate::provider::{ModelDefinition, Provider};
        use crate::schema::options::ModelModalities;

        let docx = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
        let with_input = |api: crate::api::Api, input: &[&str]| {
            Provider::builder("p")
                .api(api)
                .build()
                .unwrap()
                .try_model_with(
                    "m",
                    ModelDefinition {
                        modalities: Some(ModelModalities {
                            input: input.iter().map(|s| (*s).to_owned()).collect(),
                            output: vec!["text".into()],
                        }),
                        ..ModelDefinition::default()
                    },
                )
                .unwrap()
        };

        let bedrock = with_input(
            crate::apis::converse(),
            &[
                "text",
                "image/jpeg",
                "audio/wav",
                "video/quicktime",
                "application/pdf",
                "text/csv",
                "text/plain",
            ],
        );
        assert!(bedrock.supports_media("text/plain"));
        assert!(bedrock.supports_media("text/csv"));
        assert!(bedrock.supports_media(docx));
        assert!(!bedrock.supports_media("application/octet-stream"));
        assert!(bedrock.supports_media("image/jpg"));
        assert!(bedrock.supports_media("audio/x-wav"));
        assert!(!bedrock.supports_media("video/mov"));

        let anthropic = with_input(crate::apis::messages(), &["text", "application/pdf"]);
        assert!(anthropic.supports_media("text/plain"));
        assert!(!anthropic.supports_media("text/csv"));
        assert!(!anthropic.supports_media(docx));

        let interactions = with_input(crate::apis::interactions(), &["text", "application/pdf"]);
        assert!(interactions.supports_media("text/csv"));
        assert!(interactions.supports_media(docx));
        assert!(!interactions.supports_media("text/plain"));
        assert!(!interactions.supports_media("application/octet-stream"));

        let responses = with_input(crate::apis::responses(), &["text", "application/pdf"]);
        assert!(responses.supports_media("text/plain"));
        assert!(responses.supports_media("text/csv"));
        assert!(responses.supports_media(docx));

        let chat = with_input(
            crate::apis::chat_completions(),
            &["text", "application/pdf"],
        );
        assert!(chat.supports_media("application/pdf"));
        assert!(!chat.supports_media("text/plain"));
        assert!(!chat.supports_media("application/octet-stream"));

        let gemini = with_input(
            crate::apis::gemini(),
            &[
                "text",
                "image/jpeg",
                "audio/wav",
                "audio/mp3",
                "audio/m4a",
                "video/mov",
                "video/avi",
                "video/wmv",
            ],
        );
        assert!(gemini.supports_media("video/quicktime"));
        assert!(gemini.supports_media("video/x-msvideo"));
        assert!(gemini.supports_media("video/x-ms-wmv"));
        assert!(gemini.supports_media("audio/x-wav"));
        assert!(gemini.supports_media("audio/mpeg"));
        assert!(gemini.supports_media("audio/mp4"));
        assert!(gemini.supports_media("image/jpg"));
        assert!(!gemini.supports_media("image/gif"));
    }
    #[cfg(feature = "all-providers")]
    #[test]
    fn encoders_accept_parameterized_mime_types() {
        use crate::client::Client;
        use crate::provider::Provider;
        use crate::schema::messages::{MediaPart, Message, UserContentPart, UserMessage};
        use crate::schema::request::TextRequest;

        let client = Client::default();
        let encode = |api: crate::api::Api, mime: &str| {
            let model = Provider::builder("p")
                .base_url("https://example.test")
                .api(api)
                .build()
                .unwrap()
                .try_model("m")
                .unwrap();
            let req = TextRequest::messages(
                model,
                vec![Message::User(UserMessage::new(vec![
                    UserContentPart::Media(MediaPart::new(MediaAsset::from_base64("aGk=", mime))),
                ]))],
            );
            client.compile_request(&req)
        };

        assert!(encode(crate::apis::messages(), "text/plain; charset=utf-8").is_ok());
        assert!(encode(crate::apis::messages(), "application/pdf; version=1.7").is_ok());
        assert!(encode(crate::apis::converse(), "text/plain; charset=utf-8").is_ok());
        assert!(encode(crate::apis::converse(), "text/csv; charset=utf-8").is_ok());
        assert!(encode(crate::apis::converse(), "application/pdf; version=1.7").is_ok());
        assert!(encode(crate::apis::interactions(), "text/csv; charset=utf-8").is_ok());
        assert!(encode(crate::apis::interactions(), "application/pdf; version=1.7").is_ok());
        assert!(
            encode(
                crate::apis::chat_completions(),
                "application/pdf; version=1.7"
            )
            .is_ok()
        );
        assert!(encode(crate::apis::mistral_chat(), "application/pdf; version=1.7").is_ok());
    }
}
