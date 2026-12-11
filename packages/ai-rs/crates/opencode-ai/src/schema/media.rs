use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use serde::{Deserialize, Serialize};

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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaAsset {
    #[serde(rename = "mediaType")]
    pub media_type: String,
    pub source: MediaSource,
    #[serde(rename = "expiresAt", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

impl MediaAsset {
    pub fn bytes(data: impl Into<Bytes>, media_type: impl Into<String>) -> Self {
        Self {
            media_type: media_type.into(),
            source: MediaSource::Bytes { data: data.into() },
            expires_at: None,
        }
    }

    pub fn base64(data: impl Into<String>, media_type: impl Into<String>) -> Self {
        Self {
            media_type: media_type.into(),
            source: MediaSource::Base64 { data: data.into() },
            expires_at: None,
        }
    }

    pub fn url(url: impl Into<String>, media_type: impl Into<String>) -> Self {
        Self {
            media_type: media_type.into(),
            source: MediaSource::Url { url: url.into() },
            expires_at: None,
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
        }
    }

    /// Parse a `data:<media_type>;base64,<payload>` URL into a `MediaAsset`.
    pub fn from_data_url(data_url: &str) -> Option<Self> {
        let rest = data_url.strip_prefix("data:")?;
        let (meta, payload) = rest.split_once(',')?;
        let media_type = meta.strip_suffix(";base64")?;
        let media_type = if media_type.is_empty() {
            "application/octet-stream"
        } else {
            media_type
        };
        Some(Self::base64(payload, media_type))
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

    /// Return inline base64 payload for `Bytes` or `Base64` sources.
    pub fn inline_base64(&self) -> Option<String> {
        match &self.source {
            MediaSource::Bytes { data } => Some(STANDARD.encode(data)),
            MediaSource::Base64 { data } => Some(data.clone()),
            MediaSource::Url { .. } | MediaSource::Ref { .. } => None,
        }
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
