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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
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
    /// Provider-native options or metadata (unknown keys pass through unchanged).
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

/// Plain inputs accepted by [`MediaAsset::make`] and [`MediaAsset::image`].
#[derive(Debug, Clone)]
pub enum MediaAssetInput {
    /// Asset variant.
    Asset(Box<MediaAsset>),
    /// Bytes variant.
    Bytes(Bytes),
    /// Str variant.
    Str(String),
}

impl From<MediaAsset> for MediaAssetInput {
    fn from(asset: MediaAsset) -> Self {
        Self::Asset(Box::new(asset))
    }
}

impl From<Bytes> for MediaAssetInput {
    fn from(bytes: Bytes) -> Self {
        Self::Bytes(bytes)
    }
}

impl From<Vec<u8>> for MediaAssetInput {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(Bytes::from(bytes))
    }
}

impl From<&[u8]> for MediaAssetInput {
    fn from(bytes: &[u8]) -> Self {
        Self::Bytes(Bytes::copy_from_slice(bytes))
    }
}

impl From<String> for MediaAssetInput {
    fn from(value: String) -> Self {
        Self::Str(value)
    }
}

impl From<&str> for MediaAssetInput {
    fn from(value: &str) -> Self {
        Self::Str(value.to_owned())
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

    /// Bytes.
    pub fn bytes(data: impl Into<Bytes>, media_type: impl Into<String>) -> Self {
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

    /// Build a bytes asset sniffing its media type from magic bytes when `media_type` is `None`.
    #[allow(dead_code)]
    pub(crate) fn bytes_sniffed(data: impl Into<Bytes>, media_type: Option<&str>) -> Self {
        Self::bytes_opt(data, media_type)
    }

    /// Base64.
    pub fn base64(data: impl Into<String>, media_type: impl Into<String>) -> Self {
        Self::new_inner(
            MediaSource::Base64 { data: data.into() },
            media_type.into(),
            true,
        )
    }

    /// URL.
    pub fn url(url: impl Into<String>, media_type: impl Into<String>) -> Self {
        Self::new_inner(
            MediaSource::Url { url: url.into() },
            media_type.into(),
            true,
        )
    }

    /// Build a URL asset whose media type is not yet known (`application/octet-stream` until materialized).
    pub fn url_only(url: impl Into<String>) -> Self {
        Self::new_inner(
            MediaSource::Url { url: url.into() },
            OCTET_STREAM.to_owned(),
            false,
        )
    }

    /// Build a URL asset with optional media type and optional epoch-millisecond expiry.
    pub(crate) fn url_opt(
        url: impl Into<String>,
        media_type: Option<&str>,
        expires_at: Option<u64>,
    ) -> Self {
        let mut asset = match media_type {
            Some(mt) => Self::url(url, mt),
            None => Self::url_only(url),
        };
        asset.expires_at = expires_at;
        asset
    }

    /// Provider ref.
    pub fn provider_ref(
        provider: impl Into<ProviderId>,
        id: impl Into<String>,
        media_type: impl Into<String>,
    ) -> Self {
        Self::new_inner(
            MediaSource::Ref {
                provider: provider.into(),
                id: id.into(),
            },
            media_type.into(),
            true,
        )
    }

    /// Build a provider file reference without a declared media type.
    pub fn provider_ref_only(provider: impl Into<ProviderId>, id: impl Into<String>) -> Self {
        Self::new_inner(
            MediaSource::Ref {
                provider: provider.into(),
                id: id.into(),
            },
            OCTET_STREAM.to_owned(),
            false,
        )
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

    #[cfg(feature = "transcription")]
    pub(crate) fn provider_ref_id(&self, provider: &str) -> Option<&str> {
        match &self.source {
            MediaSource::Ref {
                provider: ref_provider,
                id,
            } if ref_provider == provider => Some(id.as_str()),
            _ => None,
        }
    }

    /// Read a local file into a `MediaAsset`, sniffing its media type from magic bytes then extension.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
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
        Some(Self::base64(payload, media_type))
    }

    /// Parse a `data:<mime>;base64,<data>` URL, failing with [`AiErrorReason::InvalidRequest`](crate::AiErrorReason::InvalidRequest) if malformed.
    ///
    /// Mirrors `Media.fromDataUrl` in `@opencode/ai`.
    pub fn from_data_url(data_url: &str) -> Result<Self> {
        Self::parse_data_url(data_url).ok_or_else(|| {
            AiError::invalid_request("Media data URLs must contain a MIME type and base64 data")
        })
    }

    /// Normalize plain input (asset, bytes, data URL, http(s) URL, or base64 string) into a [`MediaAsset`].
    pub fn make(input: impl Into<MediaAssetInput>, media_type: Option<&str>) -> Result<Self> {
        match input.into() {
            MediaAssetInput::Asset(asset) => Ok(*asset),
            MediaAssetInput::Bytes(data) => {
                let mt = match media_type {
                    Some(mt) => mt.to_owned(),
                    None => detect_media_type(&data)
                        .ok_or_else(|| {
                            AiError::invalid_request(
                                "Media data needs a mediaType because its type cannot be detected",
                            )
                        })?
                        .to_owned(),
                };
                Ok(Self::bytes(data, mt))
            }
            MediaAssetInput::Str(value) => {
                if strip_ascii_prefix(&value, b"data:").is_some() {
                    let mut asset = Self::from_data_url(&value)?;
                    if let Some(mt) = media_type {
                        asset.media_type = mt.to_owned();
                    }
                    return Ok(asset);
                }
                if strip_ascii_prefix(&value, b"http://").is_some()
                    || strip_ascii_prefix(&value, b"https://").is_some()
                {
                    return Ok(Self::url_opt(value, media_type, None));
                }
                if !is_base64_str(&value) {
                    return Err(AiError::invalid_request(
                        "Media strings must be base64, a data URL or an http(s) URL; read files with ai::file",
                    ));
                }
                let mt = match media_type {
                    Some(mt) => mt.to_owned(),
                    None => sniff_base64(&value)
                        .ok_or_else(|| {
                            AiError::invalid_request(
                                "Media data needs a mediaType because its type cannot be detected",
                            )
                        })?
                        .to_owned(),
                };
                Ok(Self::base64(value, mt))
            }
        }
    }

    /// Normalize input into an image asset, rejecting assets known not to be images.
    pub fn image(input: impl Into<MediaAssetInput>, media_type: Option<&str>) -> Result<Self> {
        let asset = Self::make(input, media_type)?;
        if !asset.is_valid_image() {
            return Err(AiError::invalid_request(format!(
                "expected an image, got {}",
                asset.media_type
            )));
        }
        Ok(asset)
    }

    /// Synchronous inline payload view; `None` for `Url` and `Ref` sources.
    pub fn inline(&self) -> Option<InlineMedia> {
        let base64 = match &self.source {
            MediaSource::Base64 { data } => data.clone(),
            MediaSource::Bytes { data } => {
                if let Some((cached_url, cached)) = self.runtime.cached_base64.get()
                    && cached_url.is_none()
                {
                    cached.clone()
                } else {
                    let encoded = STANDARD.encode(data);
                    let _ = self.runtime.cached_base64.set((None, encoded.clone()));
                    encoded
                }
            }
            MediaSource::Url { .. } | MediaSource::Ref { .. } => return None,
        };
        let media_type = self.media_type.to_ascii_lowercase();
        let data_url = format!("data:{media_type};base64,{base64}");
        Some(InlineMedia {
            media_type,
            base64,
            data_url,
        })
    }

    /// Return a `data:<mediaType>;base64,...` URL for inline sources, or the raw URL for `Url` sources.
    pub(crate) fn wire_url(&self) -> Option<String> {
        if let Some(inline) = self.inline() {
            return Some(inline.data_url);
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
        self.inline().map(|i| i.base64)
    }

    /// Return a `data:<mediaType>;base64,...` URL for inline sources only (`Bytes` or `Base64`).
    pub fn inline_data_url(&self) -> Option<String> {
        self.inline().map(|i| i.data_url)
    }

    /// Decode base64 bytes synchronously for inline sources (`Bytes` or `Base64`).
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
    #[cfg(any(
        feature = "alibaba",
        feature = "amazon-bedrock",
        feature = "cloudflare-ai-gateway",
        feature = "digitalocean",
        feature = "meta",
        feature = "minimax",
        feature = "moonshot",
        feature = "openai-compatible",
        feature = "openrouter",
        feature = "transcription",
        feature = "venice",
        feature = "vercel-ai-gateway",
        feature = "xai",
        feature = "zai-coding-plan"
    ))]
    pub(crate) fn remote_url(&self) -> Option<&str> {
        match &self.source {
            MediaSource::Url { url } => Some(url.as_str()),
            _ => None,
        }
    }

    /// Build a `MediaAsset` from a tool-result file entry, letting `mime` override any data-URL prefix.
    pub(crate) fn from_tool_file(
        uri: Option<&str>,
        data: Option<&str>,
        mime: &str,
    ) -> Option<Self> {
        if let Some(b64) = data {
            return Some(Self::base64(b64, mime));
        }
        let uri = uri?;
        if let Some(mut asset) = Self::parse_data_url(uri) {
            asset.media_type = mime.to_owned();
            return Some(asset);
        }
        if uri.starts_with("http://") || uri.starts_with("https://") {
            return Some(Self::url(uri, mime));
        }
        Some(Self::base64(uri, mime))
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

fn is_base64_str(value: &str) -> bool {
    let trimmed = value.trim_end();
    let without_pad = trimmed
        .strip_suffix("==")
        .or_else(|| trimmed.strip_suffix('='))
        .unwrap_or(trimmed);
    without_pad.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'+' | b'/' | b'-' | b'_' | b' ' | b'\t' | b'\r' | b'\n')
    })
}

fn sniff_base64(value: &str) -> Option<&'static str> {
    let head: String = value
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(64)
        .collect();
    let padded = match head.len() % 4 {
        0 => head,
        rem => format!("{head}{}", "=".repeat(4 - rem)),
    };
    let bytes = decode_base64_str(&padded).ok()?;
    detect_media_type(&bytes)
}

/// Sniff a MIME type from leading magic bytes (`packages/ai/src/utils/media-type.ts`).
pub fn detect_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(&[0x47, 0x49, 0x46, 0x38]) {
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
    if bytes.starts_with(&[0x25, 0x50, 0x44, 0x46]) {
        return Some("application/pdf");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        let box_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let box_end = box_size.min(bytes.len());
        let compat_count = box_end.saturating_sub(16) / 4;
        let has_compat =
            |needle: &[u8; 4]| (0..compat_count).any(|i| &bytes[16 + i * 4..20 + i * 4] == needle);
        let generic = matches!(brand, b"mif1" | b"msf1");
        if matches!(brand, b"avif" | b"avis")
            || (generic && (has_compat(b"avif") || has_compat(b"avis")))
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
        return Some("video/mp4");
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
    if bytes.starts_with(&[0x66, 0x4c, 0x61, 0x43]) {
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

const EXTENSION_ALIASES: &[(&str, &str)] = &[
    ("audio/mp3", "mp3"),
    ("audio/m4a", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/webm", "webm"),
    ("audio/wave", "wav"),
    ("audio/x-wav", "wav"),
    ("audio/wave", "wav"),
    ("audio/mp3", "mp3"),
    ("audio/m4a", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/x-flac", "flac"),
    ("audio/aiff", "aiff"),
    ("audio/x-flac", "flac"),
];

/// Media type of a file's contents: sniffed magic bytes first, then the path's extension.
pub(crate) fn file_media_type(bytes: &[u8], path: &str) -> Option<&'static str> {
    detect_media_type(bytes).or_else(|| {
        let ext = path.rsplit('.').next()?.to_ascii_lowercase();
        EXTENSIONS
            .iter()
            .find(|(e, _)| *e == ext)
            .map(|(_, mime)| *mime)
    })
}

/// File extension for a MIME type.
#[cfg_attr(
    not(any(feature = "image", feature = "video", feature = "transcription")),
    allow(dead_code)
)]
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
            let _ = MediaAsset::make(input, None);
        }
    }
}
