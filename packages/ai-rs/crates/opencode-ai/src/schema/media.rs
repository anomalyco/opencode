use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::error::{AiError, Result};
use crate::schema::options::NativeMetadata;

/// Container-independent facts about a media payload; headerless PCM audio relies on these.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(rename = "durationSeconds", skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    #[serde(rename = "sampleRate", skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
}

/// Broad media category derived from a MIME type (mirrors `Media.kindOf` in TS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaKind {
    Image,
    Video,
    Audio,
    Document,
    Other,
}

impl MediaKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Document => "document",
            Self::Other => "other",
        }
    }

    pub fn from_media_type(media_type: &str) -> Self {
        let lower = media_type.to_ascii_lowercase();
        if lower.starts_with("image/") {
            return Self::Image;
        }
        if lower.starts_with("video/") {
            return Self::Video;
        }
        if lower.starts_with("audio/") {
            return Self::Audio;
        }
        if lower == "application/pdf" || lower.starts_with("text/") {
            return Self::Document;
        }
        Self::Other
    }
}

/// Serializable source of a [`MediaAsset`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum MediaSource {
    Bytes {
        #[serde(with = "bytes_as_base64")]
        data: Bytes,
    },
    Base64 {
        data: String,
    },
    Url {
        url: String,
    },
    Ref {
        provider: String,
        id: String,
    },
}

/// Shared asset representation across messages, tool results, and media modalities.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaAsset {
    #[serde(rename = "mediaType")]
    pub media_type: String,
    pub source: MediaSource,
    #[serde(rename = "expiresAt", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<Box<MediaInfo>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<Box<NativeMetadata>>,
}

impl MediaAsset {
    pub fn bytes(data: impl Into<Bytes>, media_type: impl Into<String>) -> Self {
        Self {
            media_type: media_type.into(),
            source: MediaSource::Bytes { data: data.into() },
            expires_at: None,
            info: None,
            native: None,
        }
    }

    #[cfg(feature = "speech")]
    pub(crate) fn bytes_sniffed(data: impl Into<Bytes>, media_type: Option<&str>) -> Self {
        let data = data.into();
        let resolved = media_type
            .map(str::to_owned)
            .or_else(|| detect_media_type(&data).map(str::to_owned))
            .unwrap_or_else(|| "application/octet-stream".to_owned());
        Self::bytes(data, resolved)
    }

    pub fn base64(data: impl Into<String>, media_type: impl Into<String>) -> Self {
        Self {
            media_type: media_type.into(),
            source: MediaSource::Base64 { data: data.into() },
            expires_at: None,
            info: None,
            native: None,
        }
    }

    pub fn url(url: impl Into<String>, media_type: impl Into<String>) -> Self {
        Self {
            media_type: media_type.into(),
            source: MediaSource::Url { url: url.into() },
            expires_at: None,
            info: None,
            native: None,
        }
    }

    pub fn provider_ref(
        provider: impl Into<String>,
        id: impl Into<String>,
        media_type: impl Into<String>,
    ) -> Self {
        Self {
            media_type: media_type.into(),
            source: MediaSource::Ref {
                provider: provider.into(),
                id: id.into(),
            },
            expires_at: None,
            info: None,
            native: None,
        }
    }

    pub fn with_info(mut self, info: MediaInfo) -> Self {
        self.info = Some(Box::new(info));
        self
    }

    pub fn with_native(mut self, native: NativeMetadata) -> Self {
        self.native = Some(Box::new(native));
        self
    }

    pub fn info(&self) -> Option<&MediaInfo> {
        self.info.as_deref()
    }

    pub fn native(&self) -> Option<&NativeMetadata> {
        self.native.as_deref()
    }

    /// Parse a `data:<media_type>;base64,<payload>` URL into a `MediaAsset`.
    pub fn from_data_url(data_url: &str) -> Option<Self> {
        if data_url.len() < 5 || !data_url[..5].eq_ignore_ascii_case("data:") {
            return None;
        }
        let (meta, payload) = data_url[5..].split_once(',')?;
        let lower_meta = meta.to_ascii_lowercase();
        let before_b64 = lower_meta.strip_suffix(";base64")?;
        let mime_len = before_b64.split(';').next()?.len();
        let media_type = &meta[..mime_len];
        if media_type.is_empty() {
            return None;
        }
        Some(Self::base64(payload, media_type))
    }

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

    /// Return a `data:<mediaType>;base64,...` URL for inline sources, or the raw URL for `Url` sources.
    pub fn wire_url(&self) -> Option<String> {
        match &self.source {
            MediaSource::Bytes { data } => Some(format!(
                "data:{};base64,{}",
                self.media_type,
                STANDARD.encode(data)
            )),
            MediaSource::Base64 { data } => Some(format!("data:{};base64,{data}", self.media_type)),
            MediaSource::Url { url } => Some(url.clone()),
            MediaSource::Ref { .. } => None,
        }
    }

    /// Broad media category derived from `media_type`.
    pub fn kind(&self) -> MediaKind {
        MediaKind::from_media_type(&self.media_type)
    }

    /// Return inline base64 payload for `Bytes` or `Base64` sources.
    pub fn inline_base64(&self) -> Option<String> {
        match &self.source {
            MediaSource::Bytes { data } => Some(STANDARD.encode(data)),
            MediaSource::Base64 { data } => Some(data.clone()),
            MediaSource::Url { .. } | MediaSource::Ref { .. } => None,
        }
    }

    /// Return a `data:<mediaType>;base64,...` URL for inline sources only (`Bytes` or `Base64`).
    pub fn inline_data_url(&self) -> Option<String> {
        self.inline_base64()
            .map(|b64| format!("data:{};base64,{b64}", self.media_type))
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
        let media_type = file_media_type(&data, &path.to_string_lossy());
        Ok(Self::bytes(data, media_type))
    }

    /// Return the remote URL if this asset's source is `MediaSource::Url`.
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
        if let Some(mut asset) = Self::from_data_url(uri) {
            asset.media_type = mime.to_owned();
            return Some(asset);
        }
        if uri.starts_with("http://") || uri.starts_with("https://") {
            return Some(Self::url(uri, mime));
        }
        Some(Self::base64(uri, mime))
    }
}

/// Sniff a media type from leading magic bytes (port of `packages/ai/src/utils/media-type.ts`).
pub fn detect_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF8") {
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
    if bytes.starts_with(b"%PDF") {
        return Some("application/pdf");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        let box_end = (u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
            .min(bytes.len());
        let generic = matches!(brand, b"mif1" | b"msf1");
        let has_avif_compat = box_end >= 20
            && bytes[16..box_end]
                .chunks_exact(4)
                .any(|c| c == b"avif" || c == b"avis");
        if matches!(brand, b"avif" | b"avis") || (generic && has_avif_compat) {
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
        let slice = &bytes[4..bytes.len().min(64)];
        if slice.windows(11).any(|w| w == b"\x42\x82\x88matroska") {
            return Some("video/x-matroska");
        }
        return Some("video/webm");
    }
    if bytes.len() >= 4 && &bytes[0..3] == b"ID3" && (2..=4).contains(&bytes[3]) {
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
        if bytes.get(28..35) == Some(b"\x80theora") {
            return Some("video/ogg");
        }
        return Some("audio/ogg");
    }
    if bytes.starts_with(b"fLaC") {
        return Some("audio/flac");
    }
    None
}

/// Sniff a file's media type from leading magic bytes, falling back to its path extension.
pub(crate) fn file_media_type(bytes: &[u8], path: &str) -> &'static str {
    if let Some(detected) = detect_media_type(bytes) {
        return detected;
    }
    let ext = path
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "aif" | "aiff" => "audio/aiff",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        _ => "application/octet-stream",
    }
}

#[cfg(feature = "transcription")]
pub(crate) fn media_type_extension(media_type: &str) -> Option<&'static str> {
    let base = media_type
        .split(';')
        .next()
        .unwrap_or(media_type)
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "audio/mpeg" | "audio/mp3" => Some("mp3"),
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => Some("m4a"),
        "audio/wav" | "audio/wave" | "audio/x-wav" => Some("wav"),
        "audio/ogg" => Some("ogg"),
        "audio/flac" | "audio/x-flac" => Some("flac"),
        "audio/aac" => Some("aac"),
        "audio/aiff" => Some("aiff"),
        "audio/webm" | "video/webm" => Some("webm"),
        "video/mp4" => Some("mp4"),
        "video/quicktime" => Some("mov"),
        _ => None,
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
