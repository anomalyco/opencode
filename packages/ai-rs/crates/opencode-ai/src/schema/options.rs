use std::collections::BTreeMap;
use std::time::Duration;

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// Applied to `timeout.headers` when a request leaves it unset (5 minutes).
pub const DEFAULT_HEADERS_TIMEOUT: Duration = Duration::from_secs(300);

/// Applied to `timeout.chunk` when a request leaves it unset (15 minutes).
pub const DEFAULT_CHUNK_TIMEOUT: Duration = Duration::from_secs(900);

/// Internal map of lowered provider-native option fields (public requests use typed `ProviderOptions` and `HttpOptions::body`).
pub type NativeOptions = Map<String, Value>;

/// Provider-keyed native metadata attached to parts, events, and usage (e.g. `{"openai": {...}}`).
pub type NativeMetadata = BTreeMap<String, Map<String, Value>>;

/// Deep-merge two JSON objects, with `overlay` winning on conflicts (recursively for nested objects).
pub(crate) fn deep_merge_json(base: &mut Map<String, Value>, overlay: Map<String, Value>) {
    for (key, value) in overlay {
        match (base.get_mut(&key), value) {
            (Some(Value::Object(dst)), Value::Object(src)) => deep_merge_json(dst, src),
            (_, val) => {
                base.insert(key, val);
            }
        }
    }
}

fn array_at<'a>(record: &'a Map<String, Value>, path: &[&str]) -> Option<&'a Vec<Value>> {
    let (last, parents) = path.split_last()?;
    let mut current = record;
    for key in parents {
        current = current.get(*key)?.as_object()?;
    }
    current.get(*last)?.as_array()
}

/// Set each array at `paths` in `target` to the deduplicated union of that array across `sources`, in order. A path
/// fewer than two sources hold an array at keeps `target` as it is, so every other array keeps replacement semantics.
pub(crate) fn union_json_arrays(
    target: &mut Map<String, Value>,
    paths: &[&[&str]],
    sources: &[&Map<String, Value>],
) {
    for path in paths {
        let arrays: Vec<&Vec<Value>> = sources
            .iter()
            .filter_map(|source| array_at(source, path))
            .collect();
        if arrays.len() < 2 {
            continue;
        }
        let mut union: Vec<Value> = Vec::new();
        for value in arrays.into_iter().flatten() {
            if !union.contains(value) {
                union.push(value.clone());
            }
        }
        let Some((last, parents)) = path.split_last() else {
            continue;
        };
        let mut current = Some(&mut *target);
        for key in parents {
            current = current
                .and_then(|map| map.get_mut(*key))
                .and_then(Value::as_object_mut);
        }
        // At least one source holds the array, so its parents exist in the merged target.
        if let Some(parent) = current {
            parent.insert((*last).to_owned(), Value::Array(union));
        }
    }
}

/// Forward-compatible reasoning effort value (`Known | (string & {})` in TS).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ReasoningEffort {
    /// None variant.
    None,
    /// Minimal variant.
    Minimal,
    /// Low variant.
    Low,
    /// Medium variant.
    Medium,
    /// High variant.
    High,
    /// X high variant.
    XHigh,
    /// Max variant.
    Max,
    /// Other variant.
    Other(String),
}

impl ReasoningEffort {
    /// Return the canonical string representation.
    pub fn as_str(&self) -> &str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
            Self::Other(s) => s,
        }
    }
}

impl From<&str> for ReasoningEffort {
    fn from(s: &str) -> Self {
        match s {
            "none" => Self::None,
            "minimal" => Self::Minimal,
            "low" => Self::Low,
            "medium" => Self::Medium,
            "high" => Self::High,
            "xhigh" => Self::XHigh,
            "max" => Self::Max,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl From<String> for ReasoningEffort {
    fn from(s: String) -> Self {
        Self::from(s.as_str())
    }
}

impl Serialize for ReasoningEffort {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ReasoningEffort {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::from)
    }
}

macro_rules! define_open_enum {
    (
        $(#[$meta:meta])*
        pub enum $Name:ident {
            $($Variant:ident => $wire:literal),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        #[allow(missing_docs)]
        pub enum $Name {
            $($Variant,)+
            /// Forward-compatible provider-specific value.
            Other(String),
        }

        impl $Name {
            /// Wire string representation of this value.
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$Variant => $wire,)+
                    Self::Other(s) => s,
                }
            }
        }

        impl AsRef<str> for $Name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl std::fmt::Display for $Name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl From<&str> for $Name {
            fn from(s: &str) -> Self {
                match s {
                    $($wire => Self::$Variant,)+
                    other => Self::Other(other.to_owned()),
                }
            }
        }

        impl From<String> for $Name {
            fn from(s: String) -> Self {
                match s.as_str() {
                    $($wire => Self::$Variant,)+
                    _ => Self::Other(s),
                }
            }
        }

        impl PartialEq<&str> for $Name {
            fn eq(&self, other: &&str) -> bool {
                self.as_str() == *other
            }
        }

        impl PartialEq<str> for $Name {
            fn eq(&self, other: &str) -> bool {
                self.as_str() == other
            }
        }

        impl Serialize for $Name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $Name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                String::deserialize(deserializer).map(Self::from)
            }
        }
    };
}

define_open_enum! {
    /// Forward-compatible provider service tier (`auto`, `default`, `flex`, `priority`, etc.).
    pub enum ServiceTier {
        Auto => "auto",
        Default => "default",
        Flex => "flex",
        Priority => "priority",
        StandardOnly => "standard_only",
        Scale => "scale",
        OnDemand => "on_demand",
        Fast => "fast",
        Ultrafast => "ultrafast",
    }
}

define_open_enum! {
    /// Forward-compatible Anthropic inference speed mode (`standard`, `fast`).
    pub enum AnthropicSpeed {
        Standard => "standard",
        Fast => "fast",
    }
}

define_open_enum! {
    /// Forward-compatible image/video aspect ratio (`1:1`, `16:9`, `9:16`, `auto`, etc.).
    pub enum AspectRatio {
        Square => "1:1",
        Landscape16x9 => "16:9",
        Portrait9x16 => "9:16",
        Landscape4x3 => "4:3",
        Portrait3x4 => "3:4",
        Landscape3x2 => "3:2",
        Portrait2x3 => "2:3",
        Portrait4x5 => "4:5",
        Landscape5x4 => "5:4",
        UltraWide21x9 => "21:9",
        Auto => "auto",
    }
}

define_open_enum! {
    /// Forward-compatible image/video resolution tier (`0.5K`, `1K`, `2K`, `4K`, `480p`, `720p`, `768p`, `1080p`, etc.).
    pub enum Resolution {
        K0_5 => "0.5K",
        K1 => "1K",
        K2 => "2K",
        K4 => "4K",
        P480 => "480p",
        P720 => "720p",
        P768 => "768p",
        P1080 => "1080p",
    }
}

define_open_enum! {
    /// Forward-compatible speech output audio format (`mp3`, `opus`, `wav`, `pcm`, etc.).
    pub enum SpeechFormat {
        Mp3 => "mp3",
        Opus => "opus",
        Aac => "aac",
        Flac => "flac",
        Wav => "wav",
        Pcm => "pcm",
        Mulaw => "mulaw",
        Alaw => "alaw",
    }
}

define_open_enum! {
    /// Forward-compatible tool-choice capability advertised by a model (`auto`, `required`, `none`, `tool`, `allowed`).
    pub enum ToolChoiceCapability {
        Auto => "auto",
        Required => "required",
        None => "none",
        Tool => "tool",
        Allowed => "allowed",
    }
}

/// Format a [`Duration`] into the canonical wire cache TTL string (`5m`, `1h`, `24h`, `30s`, `500ms`).
pub(crate) fn format_cache_ttl(duration: Duration) -> String {
    if duration.subsec_nanos() != 0 {
        return format!("{}ms", duration.as_millis());
    }
    let secs = duration.as_secs();
    if secs > 0 && secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs > 0 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Parse a models.dev cache TTL string (`^\\d+(ms|s|m|h|d)$`) into a [`Duration`].
pub(crate) fn parse_cache_ttl(value: &str) -> Option<Duration> {
    if let Some(num) = value.strip_suffix("ms") {
        let n: u64 = num.parse().ok()?;
        return Some(Duration::from_millis(n));
    }
    if let Some(num) = value.strip_suffix('s') {
        let n: u64 = num.parse().ok()?;
        return Some(Duration::from_secs(n));
    }
    if let Some(num) = value.strip_suffix('m') {
        let n: u64 = num.parse().ok()?;
        return n.checked_mul(60).map(Duration::from_secs);
    }
    if let Some(num) = value.strip_suffix('h') {
        let n: u64 = num.parse().ok()?;
        return n.checked_mul(3600).map(Duration::from_secs);
    }
    if let Some(num) = value.strip_suffix('d') {
        let n: u64 = num.parse().ok()?;
        return n.checked_mul(86_400).map(Duration::from_secs);
    }
    None
}

mod serde_cache_ttl {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    use super::{format_cache_ttl, parse_cache_ttl};

    pub fn serialize<S: Serializer>(
        value: &Option<Duration>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(d) => serializer.serialize_str(&format_cache_ttl(*d)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Duration>, D::Error> {
        let opt = Option::<String>::deserialize(deserializer)?;
        match opt {
            None => Ok(None),
            Some(s) => parse_cache_ttl(&s)
                .map(Some)
                .ok_or_else(|| serde::de::Error::custom(format!("invalid cache ttl `{s}`"))),
        }
    }
}

/// Whether a [`CacheHint`] marks an ephemeral or persistent breakpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CacheHintKind {
    /// Ephemeral variant.
    #[default]
    Ephemeral,
    /// Persistent variant.
    Persistent,
}

/// Cache hint attached to a system part, content part, or tool definition.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheHint {
    /// Discriminator identifying the item kind.
    #[serde(rename = "type", default)]
    pub kind: CacheHintKind,
    #[serde(
        default,
        with = "serde_cache_ttl",
        skip_serializing_if = "Option::is_none"
    )]
    /// Optional cache lifetime duration.
    pub ttl: Option<Duration>,
}

impl CacheHint {
    /// Ephemeral.
    pub fn ephemeral() -> Self {
        Self {
            kind: CacheHintKind::Ephemeral,
            ttl: None,
        }
    }

    /// Persistent.
    pub fn persistent() -> Self {
        Self {
            kind: CacheHintKind::Persistent,
            ttl: None,
        }
    }

    /// Attach a cache lifetime [`Duration`] (serialized as wire TTL e.g. `5m`, `1h`).
    pub fn ttl(mut self, ttl: Duration) -> Self {
        self.ttl = Some(ttl);
        self
    }

    /// Format `self.ttl` as the canonical wire TTL string, when set.
    #[cfg(any(
        test,
        proto_anthropic_messages,
        proto_openai_chat,
        feature = "amazon-bedrock"
    ))]
    pub(crate) fn ttl_wire(&self) -> Option<String> {
        self.ttl.map(format_cache_ttl)
    }
}

/// Check whether `value` matches the models.dev cache TTL grammar (`^\d+(ms|s|m|h|d)$`).
#[cfg(any(test, proto_anthropic_messages))]
pub(crate) fn is_valid_cache_ttl(value: &str) -> bool {
    let suffix_len = if value.ends_with("ms") {
        2
    } else if value.ends_with(['s', 'm', 'h', 'd']) {
        1
    } else {
        return false;
    };
    let digits = &value[..value.len() - suffix_len];
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Message-level placement strategy for [`CachePolicyObject`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CacheMessagesPolicy {
    /// Disabled variant.
    Disabled,
    /// Latest user message variant.
    LatestUserMessage,
    /// Latest assistant variant.
    LatestAssistant,
    /// Tail variant.
    Tail(usize),
}

/// Fine-grained prompt cache policy object mirroring `CachePolicyObject` in `@opencode/ai`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachePolicyObject {
    /// Tool declarations available to the model, sent in the given order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<bool>,
    /// System instructions sent alongside the conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<bool>,
    /// Ordered conversation history.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub messages: Option<CacheMessagesPolicy>,
    #[serde(
        default,
        with = "serde_cache_ttl",
        skip_serializing_if = "Option::is_none"
    )]
    /// Optional cache lifetime duration.
    pub ttl: Option<Duration>,
}

/// Request-level prompt cache policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CachePolicy {
    /// Auto variant.
    Auto,
    /// None variant.
    None,
    /// Custom variant.
    Custom(CachePolicyObject),
}

impl CachePolicy {
    /// Requested cache lifetime (`ttl`) when explicitly specified on the policy.
    pub fn ttl(&self) -> Option<Duration> {
        match self {
            Self::Custom(obj) => obj.ttl,
            Self::Auto | Self::None => None,
        }
    }
}

/// Targets that accept inline cache breakpoints on an endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CacheTarget {
    /// Tools variant.
    Tools,
    /// System variant.
    System,
    /// Messages variant.
    Messages,
}

/// Whether a model/API accepts inline cache breakpoints, and with what limits/targets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExplicitCacheCapability {
    /// All variant.
    All,
    /// Configured variant.
    Configured {
        /// Max breakpoints.
        #[serde(rename = "maxBreakpoints", skip_serializing_if = "Option::is_none")]
        max_breakpoints: Option<usize>,
        /// Targets.
        #[serde(skip_serializing_if = "Option::is_none")]
        targets: Option<Vec<CacheTarget>>,
    },
}

/// Mid-conversation tool change kinds a model/protocol can emit in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolUpdateKind {
    /// Add variant.
    Add,
    /// Remove variant.
    Remove,
    /// Replace variant.
    Replace,
}

/// Supported freeform tool input formats on a model/host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FreeformFormat {
    /// Text variant.
    Text,
    /// Regex variant.
    Regex,
    /// Lark variant.
    Lark,
}

/// Request-body compression encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequestEncoding {
    /// Zstd variant.
    Zstd,
    /// Gzip variant.
    Gzip,
    /// None variant.
    None,
}

/// A single timeout phase setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeout {
    /// Duration variant.
    Duration(Duration),
    /// Disabled variant.
    Disabled,
}

impl From<Duration> for Timeout {
    fn from(value: Duration) -> Self {
        Self::Duration(value)
    }
}

/// Per-phase HTTP timeouts (`headers`, `chunk`, `total`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimeoutConfig {
    /// Whole request from send until the response stream completes. Unbounded when `None`.
    pub total: Option<Timeout>,
    /// Until response headers arrive. Defaults to [`DEFAULT_HEADERS_TIMEOUT`] (300s).
    pub headers: Option<Timeout>,
    /// Between streamed chunks once headers arrive. Defaults to [`DEFAULT_CHUNK_TIMEOUT`] (900s).
    pub chunk: Option<Timeout>,
}

impl TimeoutConfig {
    /// Set a single total timeout across the entire request.
    pub fn total(duration: Duration) -> Self {
        Self {
            total: Some(Timeout::Duration(duration)),
            headers: None,
            chunk: None,
        }
    }

    /// Disable all phase timeouts.
    pub fn disabled() -> Self {
        Self {
            total: Some(Timeout::Disabled),
            headers: Some(Timeout::Disabled),
            chunk: Some(Timeout::Disabled),
        }
    }

    /// Resolve the effective headers deadline (`None` means unbounded).
    pub fn effective_headers(&self) -> Option<Duration> {
        match self.headers {
            Some(Timeout::Duration(d)) => Some(d),
            Some(Timeout::Disabled) => None,
            None => Some(DEFAULT_HEADERS_TIMEOUT),
        }
    }

    /// Resolve the effective per-chunk deadline (`None` means unbounded).
    pub fn effective_chunk(&self) -> Option<Duration> {
        match self.chunk {
            Some(Timeout::Duration(d)) => Some(d),
            Some(Timeout::Disabled) => None,
            None => Some(DEFAULT_CHUNK_TIMEOUT),
        }
    }

    /// Resolve the effective total deadline (`None` means unbounded).
    pub fn effective_total(&self) -> Option<Duration> {
        match self.total {
            Some(Timeout::Duration(d)) => Some(d),
            Some(Timeout::Disabled) | None => None,
        }
    }

    /// Merge `overlay` onto `self`, with explicitly set phases in `overlay` taking precedence.
    pub fn merge(&self, overlay: &Self) -> Self {
        Self {
            total: overlay.total.or(self.total),
            headers: overlay.headers.or(self.headers),
            chunk: overlay.chunk.or(self.chunk),
        }
    }
}

/// Client TLS identity (PEM certificate and private key) for mutual TLS.
///
/// Private key and passphrase are stored as [`crate::Secret`] so `Debug` never prints credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ClientTls {
    /// PEM-encoded client certificate chain.
    pub cert_pem: String,
    /// PEM-encoded client private key (redacted in `Debug`).
    pub key_pem: crate::secret::Secret,
    /// Optional passphrase decrypting `key_pem` (redacted in `Debug`).
    pub passphrase: Option<crate::secret::Secret>,
}

impl ClientTls {
    /// Construct a client TLS identity from a PEM certificate and private key.
    pub fn new(cert_pem: impl Into<String>, key_pem: impl Into<crate::secret::Secret>) -> Self {
        Self {
            cert_pem: cert_pem.into(),
            key_pem: key_pem.into(),
            passphrase: None,
        }
    }

    /// Attach an optional private-key passphrase.
    pub fn passphrase(mut self, passphrase: impl Into<crate::secret::Secret>) -> Self {
        self.passphrase = Some(passphrase.into());
        self
    }
}

/// HTTP transport overrides shared across providers, models, and requests.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct HttpOptions {
    /// HTTP headers associated with the request or response.
    pub headers: BTreeMap<String, String>,
    /// Additional URL query parameters.
    pub query: BTreeMap<String, String>,
    /// Timeout.
    pub timeout: Option<TimeoutConfig>,
    /// Final raw JSON object overlay deep-merged over the encoded provider body.
    ///
    /// This is the single raw-JSON escape hatch for bleeding-edge provider parameters not yet
    /// typed in provider option structs. Must be a JSON object (`serde_json::json!({ ... })`).
    pub body: Option<Value>,
    /// Encoding.
    pub encoding: Option<RequestEncoding>,
    /// TLS.
    pub tls: Option<ClientTls>,
}

impl std::fmt::Debug for HttpOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpOptions")
            .field("headers", &crate::secret::RedactedHeaders(&self.headers))
            .field("query", &crate::secret::RedactedQuery(&self.query))
            .field("timeout", &self.timeout)
            .field("body", &self.body)
            .field("encoding", &self.encoding)
            .field("tls", &self.tls)
            .finish()
    }
}

impl HttpOptions {
    /// Set header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Set query param.
    pub fn query_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.insert(name.into(), value.into());
        self
    }

    /// Set timeout.
    pub fn timeout(mut self, timeout: TimeoutConfig) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Deep-merge a raw JSON object overlay (`serde_json::json!({ ... })`) onto the final
    /// outbound request body. Non-object JSON values fail request validation with `InvalidRequest`.
    pub fn body(mut self, body: impl Into<Value>) -> Self {
        let next = body.into();
        self.body = match (self.body.take(), next) {
            (Some(Value::Object(mut dst)), Value::Object(src)) => {
                deep_merge_json(&mut dst, src);
                Some(Value::Object(dst))
            }
            (_, other) => Some(other),
        };
        self
    }

    /// Set encoding.
    pub fn encoding(mut self, encoding: RequestEncoding) -> Self {
        self.encoding = Some(encoding);
        self
    }

    /// Borrow `self.body` as a JSON object map, returning `InvalidRequest` if a non-object value
    /// was supplied.
    pub(crate) fn body_object(&self) -> crate::error::Result<Option<&Map<String, Value>>> {
        match &self.body {
            None => Ok(None),
            Some(Value::Object(map)) => Ok(Some(map)),
            Some(_) => Err(crate::error::AiError::invalid_request(
                "http.body must be a JSON object",
            )),
        }
    }

    /// Deep-merge `self.body` into `body`, returning `InvalidRequest` if a non-object value was
    /// supplied.
    pub(crate) fn merge_body_into(
        &self,
        body: &mut Map<String, Value>,
    ) -> crate::error::Result<()> {
        if let Some(overlay) = self.body_object()? {
            deep_merge_json(body, overlay.clone());
        }
        Ok(())
    }

    /// Return merge.
    pub fn merge(&self, overlay: &Self) -> Self {
        let mut headers = self.headers.clone();
        headers.extend(overlay.headers.iter().map(|(k, v)| (k.clone(), v.clone())));
        let mut query = self.query.clone();
        query.extend(overlay.query.iter().map(|(k, v)| (k.clone(), v.clone())));
        let timeout = match (&self.timeout, &overlay.timeout) {
            (Some(a), Some(b)) => Some(a.merge(b)),
            (a, b) => (*b).or(*a),
        };
        let body = match (&self.body, &overlay.body) {
            (Some(Value::Object(a)), Some(Value::Object(b))) => {
                let mut merged = a.clone();
                deep_merge_json(&mut merged, b.clone());
                Some(Value::Object(merged))
            }
            (Some(a), None) => Some(a.clone()),
            (_, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        Self {
            headers,
            query,
            timeout,
            body,
            encoding: overlay.encoding.or(self.encoding),
            tls: overlay.tls.clone().or_else(|| self.tls.clone()),
        }
    }
}

/// Portable sampling defaults applied under each language request; per-request values win per field.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GenerationOptions {
    /// Maximum number of output tokens to generate.
    #[serde(rename = "maxTokens", default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Sampling temperature controlling randomness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Nucleus sampling probability mass.
    #[serde(rename = "topP", default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    /// Top-k sampling cutoff.
    #[serde(rename = "topK", default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u64>,
    /// Penalty applied to repeated tokens based on frequency.
    #[serde(
        rename = "frequencyPenalty",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub frequency_penalty: Option<f64>,
    /// Penalty applied to tokens that have already appeared.
    #[serde(
        rename = "presencePenalty",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub presence_penalty: Option<f64>,
    /// Best-effort deterministic sampling seed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Stop sequences that terminate generation when emitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<Vec<String>>,
}

impl GenerationOptions {
    /// Create empty generation options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set max tokens.
    pub fn max_tokens(mut self, max_tokens: u64) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Set temperature.
    pub fn temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Set top p.
    pub fn top_p(mut self, top_p: f64) -> Self {
        self.top_p = Some(top_p);
        self
    }

    /// Set top k.
    pub fn top_k(mut self, top_k: u64) -> Self {
        self.top_k = Some(top_k);
        self
    }

    /// Set frequency penalty.
    pub fn frequency_penalty(mut self, penalty: f64) -> Self {
        self.frequency_penalty = Some(penalty);
        self
    }

    /// Set presence penalty.
    pub fn presence_penalty(mut self, penalty: f64) -> Self {
        self.presence_penalty = Some(penalty);
        self
    }

    /// Set seed.
    pub fn seed(mut self, seed: i64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Set stop sequences.
    pub fn stop(mut self, sequences: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.stop = Some(sequences.into_iter().map(Into::into).collect());
        self
    }

    /// Merge `overlay` on top of `self`; set fields in `overlay` win per knob.
    pub fn merge(&self, overlay: &Self) -> Self {
        Self {
            max_tokens: overlay.max_tokens.or(self.max_tokens),
            temperature: overlay.temperature.or(self.temperature),
            top_p: overlay.top_p.or(self.top_p),
            top_k: overlay.top_k.or(self.top_k),
            frequency_penalty: overlay.frequency_penalty.or(self.frequency_penalty),
            presence_penalty: overlay.presence_penalty.or(self.presence_penalty),
            seed: overlay.seed.or(self.seed),
            stop: overlay.stop.clone().or_else(|| self.stop.clone()),
        }
    }
}

/// Which max-tokens wire key OpenAI Chat Completions uses for a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MaxTokensField {
    /// Max tokens variant.
    #[serde(rename = "max_tokens")]
    MaxTokens,
    /// Max completion tokens variant.
    #[serde(rename = "max_completion_tokens")]
    MaxCompletionTokens,
}

/// Tool JSON Schema sanitizer applied before protocol lowering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolSchemaSanitizer {
    /// None variant.
    None,
    /// Moonshot variant.
    Moonshot,
    /// Gemini variant.
    Gemini,
}

/// Tool capabilities advertised by a model or catalog entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCapabilities {
    /// Supported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported: Option<bool>,
    /// Strict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// Selected choice value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<Vec<ToolChoiceCapability>>,
    /// Search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<bool>,
    /// Freeform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeform: Option<Vec<FreeformFormat>>,
    /// Updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<Vec<ToolUpdateKind>>,
    /// Async tools.
    #[serde(rename = "async", default, skip_serializing_if = "Option::is_none")]
    pub async_tools: Option<bool>,
}

/// Reasoning token budget bounds advertised by a model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningBudget {
    /// Min.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<u64>,
    /// Max.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u64>,
}

/// Default reasoning configuration advertised by a model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningDefault {
    /// Discriminator identifying the item kind.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Extracted or configured value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

/// Reasoning capabilities advertised by a model or catalog entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningCapabilities {
    /// Supported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported: Option<bool>,
    /// Toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle: Option<bool>,
    /// Requested reasoning effort level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Vec<ReasoningEffort>>,
    /// Updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<bool>,
    /// Accepts Anthropic's thinking-prefix mismatch controls (`block_binding`).
    #[serde(
        rename = "blockBinding",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub block_binding: Option<bool>,
    /// Budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<ReasoningBudget>,
    /// Default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ReasoningDefault>,
}

/// Implicit or explicit prompt-caching tier descriptor from the models.dev catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CacheTierConfig {
    /// Enabled variant.
    Enabled(bool),
    /// Detailed variant.
    Detailed {
        /// Requested cache lifetime (for example `5m` or `1h`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl: Option<Vec<String>>,
        #[serde(
            rename = "maxBreakpoints",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        /// Max breakpoints.
        max_breakpoints: Option<u64>,
        /// Targets.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        targets: Option<Vec<CacheTarget>>,
        /// Min tokens.
        #[serde(rename = "minTokens", default, skip_serializing_if = "Option::is_none")]
        min_tokens: Option<u64>,
    },
}

/// Prompt-cache capabilities advertised by a model (`false` or detailed object).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CacheCapabilities {
    /// Enabled variant.
    Enabled(bool),
    /// Detailed variant.
    Detailed {
        /// Implicit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        implicit: Option<CacheTierConfig>,
        /// Explicit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        explicit: Option<CacheTierConfig>,
        /// Routing/cache affinity key sent when supported by the provider.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        affinity: Option<bool>,
    },
}

/// Per-token cache pricing (`read`, optional TTL-keyed `write`, `storage`, and `explicit` rates,
/// USD per million tokens).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CachePrice {
    /// Cache-read USD rate per million tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<f64>,
    /// Cache-write USD rate per million tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write: Option<CacheWritePrice>,
    /// Cache-storage USD rate, when advertised by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<f64>,
    /// Explicit prompt-cache rates used when top-level `read` or `write` is unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit: Option<Box<CachePrice>>,
}

/// Cache-write rate: either a flat USD-per-million rate or an insertion-ordered map from TTL label
/// (e.g. `"5m"`, `"1h"`) to rate.
///
/// Insertion order is preserved so cost estimation can fall back to the first listed
/// lifetime when a request does not specify a matching `cacheTTL` fact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum CacheWritePrice {
    /// Flat USD-per-million cache-write rate.
    Flat(f64),
    /// Per-TTL USD-per-million cache-write rates keyed by TTL string in listed order.
    ByTtl(IndexMap<String, f64>),
}

/// Conditional price override merged over a [`TokenPrice`] when `when` holds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TokenPriceOverride {
    /// Condition that must hold for this override to apply.
    pub when: CostWhen,
    /// Replacement standard USD rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<f64>,
    /// Replacement or merged prompt-cache rates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CachePrice>,
    /// Replacement reasoning-token USD rate (output side).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
}

/// Price for one modality direction (input or output).
///
/// Rates are USD per million tokens or characters (when `unit` is unset, `"token"`, or
/// `"character"`), and USD per unit otherwise.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TokenPrice {
    /// Standard USD rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<f64>,
    /// Optional prompt-cache read/write rates (input side).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CachePrice>,
    /// Optional reasoning-token USD rate (output side).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
    /// Billing unit (e.g. `"token"`, `"character"`, `"image"`, `"megapixel"`, `"second"`,
    /// `"minute"`). Defaults to `"token"` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Conditional overrides merged in order over this side's prices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<Vec<TokenPriceOverride>>,
}

/// Input/output pricing for one modality (text, image, audio, or video).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TextCost {
    /// Input pricing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<TokenPrice>,
    /// Output pricing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<TokenPrice>,
}

/// Conditional price override merged over a [`UnitCost`] when `when` holds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct UnitCostOverride {
    /// Condition that must hold for this override to apply.
    pub when: CostWhen,
    /// Replacement unit price in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<f64>,
}

/// Single-rate unit pricing (e.g. web search per 1K calls).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct UnitCost {
    /// Unit price in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<f64>,
    /// Conditional overrides merged in order over `price`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<Vec<UnitCostOverride>>,
}

/// Scalar value used in [`CostCondition`] predicates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum CostValue {
    /// Boolean value.
    Bool(bool),
    /// Numeric value.
    Number(f64),
    /// String value.
    String(String),
}

impl From<bool> for CostValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<f64> for CostValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<u64> for CostValue {
    fn from(value: u64) -> Self {
        Self::Number(value as f64)
    }
}

impl From<i64> for CostValue {
    fn from(value: i64) -> Self {
        Self::Number(value as f64)
    }
}

impl From<String> for CostValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for CostValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

/// Ordered bound used in [`CostCondition`] range comparisons (`gt`, `gte`, `lt`, `lte`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum CostBound {
    /// Numeric bound.
    Number(f64),
    /// String bound (compared lexicographically by UTF-16 code unit, so ISO dates and `HH:MM`
    /// times order naturally).
    String(String),
}

impl From<f64> for CostBound {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<u64> for CostBound {
    fn from(value: u64) -> Self {
        Self::Number(value as f64)
    }
}

impl From<i64> for CostBound {
    fn from(value: i64) -> Self {
        Self::Number(value as f64)
    }
}

impl From<String> for CostBound {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for CostBound {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

/// Predicate over a single models.dev condition fact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum CostCondition {
    /// Strict equality (type and value).
    Equals(CostValue),
    /// Membership in a list of allowed values (type-strict, matching `NaN` with `NaN`).
    In(Vec<CostValue>),
    /// Strictly greater than a bound of the same type.
    Gt(CostBound),
    /// Greater than or equal to a bound of the same type.
    Gte(CostBound),
    /// Strictly less than a bound of the same type.
    Lt(CostBound),
    /// Less than or equal to a bound of the same type.
    Lte(CostBound),
    /// Minimum item count (currently never matches scalar facts).
    MinItems(f64),
}

/// When a price override or multiplier applies: every listed condition holds, and `all`, `any`,
/// and `not` combine nested predicates.
///
/// Any condition naming a key without a known request fact makes the rule indeterminate and
/// skips it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CostWhen {
    /// Every nested predicate must hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<Vec<CostWhen>>,
    /// At least one nested predicate must hold (with all referenced facts present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub any: Option<Vec<CostWhen>>,
    /// The nested predicate must evaluate to `false` (not indeterminate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not: Option<Box<CostWhen>>,
    /// Per-key predicates keyed by models.dev condition name (e.g. `context`, `serviceTier`,
    /// `region`, `date`, `utcDays`, `utcHours`, `batch`).
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub conditions: BTreeMap<String, CostCondition>,
}

/// A multiplier factor applied to every price, or a nested map keyed by modality, side, and price
/// path (preserving insertion order for first-listed cache-write TTL fallback).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum CostFactor {
    /// Scalar factor scaling every price beneath this path.
    Scalar(f64),
    /// Nested per-key factors (e.g. `{"text": 2}` or `{"text": {"input": {"price": 0.5}}}`).
    Map(IndexMap<String, CostFactor>),
}

/// Conditional multiplier scaling matching prices in a [`ModelCost`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CostMultiplier {
    /// Condition that must hold for this multiplier to apply.
    pub when: CostWhen,
    /// Factor applied to every price or to named sub-paths.
    pub factor: CostFactor,
}

impl CostMultiplier {
    /// Create a conditional multiplier.
    pub fn new(when: CostWhen, factor: CostFactor) -> Self {
        Self { when, factor }
    }
}

/// Typed models.dev v2 pricing metadata advertised for a model.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ModelCost {
    /// Text pricing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<TextCost>,
    /// Image pricing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<TextCost>,
    /// Audio pricing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<TextCost>,
    /// Video pricing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<TextCost>,
    /// Web search unit pricing (USD per 1,000 searches).
    #[serde(rename = "webSearch", default, skip_serializing_if = "Option::is_none")]
    pub web_search: Option<UnitCost>,
    /// Conditional multipliers applied after matching overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multipliers: Option<Vec<CostMultiplier>>,
}
/// Context and token limits advertised for a model in the bundled catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLimits {
    /// Context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    /// Input payload or arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    /// Output payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

/// Input and output MIME modalities advertised for a model in the bundled catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelModalities {
    /// Input payload or arguments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input: Vec<String>,
    /// Output payload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output: Vec<String>,
}

/// Model/host capability flags read by protocols when lowering requests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// Store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    #[serde(
        rename = "streamUsage",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Stream usage.
    pub stream_usage: Option<bool>,
    #[serde(
        rename = "structuredOutput",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Structured output.
    pub structured_output: Option<bool>,
    #[serde(
        rename = "strictTools",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Strict tools.
    pub strict_tools: Option<bool>,
    /// Routing/cache affinity key sent when supported by the provider.
    #[serde(rename = "affinity", default, skip_serializing_if = "Option::is_none")]
    pub affinity: Option<bool>,
    #[serde(
        rename = "explicitCache",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Explicit cache.
    pub explicit_cache: Option<ExplicitCacheCapability>,
    #[serde(
        rename = "systemUpdates",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// System updates.
    pub system_updates: Option<bool>,
    #[serde(
        rename = "reasoningUpdates",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Reasoning updates.
    pub reasoning_updates: Option<bool>,
    #[serde(
        rename = "reasoningBlockBinding",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Reasoning block binding.
    pub reasoning_block_binding: Option<bool>,
    #[serde(
        rename = "toolUpdates",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Tool updates.
    pub tool_updates: Option<Vec<ToolUpdateKind>>,
    #[serde(
        rename = "messageThreads",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Message threads.
    pub message_threads: Option<bool>,
    /// Sampling temperature controlling randomness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<bool>,
    /// Nucleus sampling probability mass.
    #[serde(rename = "topP", default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<bool>,
    /// Top-k sampling cutoff.
    #[serde(rename = "topK", default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<bool>,
    /// Freeform tools.
    #[serde(rename = "freeformTools", skip_serializing_if = "Option::is_none")]
    pub freeform_tools: Option<Vec<FreeformFormat>>,
    /// Tool declarations available to the model, sent in the given order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolCapabilities>,
    /// Reasoning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningCapabilities>,
    /// Prompt caching policy for this request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheCapabilities>,
    #[serde(
        rename = "serviceTier",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Service tier.
    pub service_tier: Option<Vec<String>>,
}

impl Capabilities {
    /// Whether the model accepts `prompt_cache_key` / request affinity in the wire body.
    pub fn accepts_affinity(&self) -> Option<bool> {
        if let Some(flag) = self.affinity {
            return Some(flag);
        }
        match &self.cache {
            Some(CacheCapabilities::Enabled(false)) => None,
            Some(CacheCapabilities::Detailed { affinity, .. }) => *affinity,
            _ => None,
        }
    }

    /// Whether the model declares support for async tool execution (`tools.async == true`).
    pub fn async_tools(&self) -> bool {
        self.tools
            .as_ref()
            .and_then(|t| t.async_tools)
            .unwrap_or(false)
    }

    /// Mid-conversation tool update kinds advertised by the model.
    pub fn tool_updates(&self) -> &[ToolUpdateKind] {
        self.tool_updates
            .as_deref()
            .or_else(|| self.tools.as_ref().and_then(|t| t.updates.as_deref()))
            .unwrap_or(&[])
    }

    /// Unified typed freeform formats from either `freeform_tools` or catalog `tools.freeform`.
    pub fn effective_freeform_tools(&self) -> &[FreeformFormat] {
        self.freeform_tools
            .as_deref()
            .or_else(|| self.tools.as_ref().and_then(|t| t.freeform.as_deref()))
            .unwrap_or(&[])
    }

    /// Effective inline cache-breakpoint capability, combining `cache` (`cache: false` or
    /// `cache.explicit`) with `explicit_cache`.
    pub fn explicit_cache(&self) -> Option<ExplicitCacheCapability> {
        match &self.cache {
            Some(CacheCapabilities::Enabled(false)) => return None,
            Some(CacheCapabilities::Detailed {
                explicit: Some(CacheTierConfig::Enabled(false)),
                ..
            }) => return None,
            _ => {}
        }
        if let Some(explicit @ ExplicitCacheCapability::Configured { .. }) = &self.explicit_cache {
            return Some(explicit.clone());
        }
        if let Some(CacheCapabilities::Detailed {
            explicit: Some(explicit),
            ..
        }) = &self.cache
        {
            return match explicit {
                CacheTierConfig::Enabled(false) => None,
                CacheTierConfig::Enabled(true) => Some(ExplicitCacheCapability::All),
                CacheTierConfig::Detailed {
                    max_breakpoints,
                    targets,
                    ..
                } => Some(ExplicitCacheCapability::Configured {
                    max_breakpoints: max_breakpoints
                        .map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
                    targets: targets.clone(),
                }),
            };
        }
        self.explicit_cache.clone()
    }

    /// Explicit override for mid-conversation reasoning effort updates (`configuration_update`).
    pub fn reasoning_updates(&self) -> Option<bool> {
        self.reasoning_updates
            .or_else(|| self.reasoning.as_ref().and_then(|r| r.updates))
    }

    /// Explicit override for Anthropic thinking-prefix mismatch controls (`block_binding`).
    pub fn reasoning_block_binding(&self) -> Option<bool> {
        self.reasoning_block_binding
            .or_else(|| self.reasoning.as_ref().and_then(|r| r.block_binding))
    }

    /// Whether `strict` tools are supported (`strict_tools` or `tools.strict`).
    pub fn supports_strict_tools(&self) -> Option<bool> {
        self.strict_tools
            .or_else(|| self.tools.as_ref().and_then(|t| t.strict))
    }
}

/// Where a System One decision host reads media inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaInput {
    /// Assets variant.
    Assets,
    /// State variant.
    State,
    /// Root variant.
    Root,
}

/// Host/model compatibility overrides read by protocols.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compatibility {
    #[serde(
        rename = "maxTokensField",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Max tokens field.
    pub max_tokens_field: Option<MaxTokensField>,
    #[serde(
        rename = "reasoningField",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Reasoning field.
    pub reasoning_field: Option<String>,
    #[serde(
        rename = "requireReasoning",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Require reasoning.
    pub require_reasoning: Option<bool>,
    #[serde(
        rename = "requireSignature",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Require signature.
    pub require_signature: Option<bool>,
    #[serde(
        rename = "requireFinishReason",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Require finish reason.
    pub require_finish_reason: Option<bool>,
    #[serde(
        rename = "requireAssistantContent",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Require assistant content.
    pub require_assistant_content: Option<bool>,
    #[serde(
        rename = "requireAssistantAfterTool",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Require assistant after tool.
    pub require_assistant_after_tool: Option<bool>,
    #[serde(
        rename = "zaiToolStream",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Z.AI tool stream.
    pub zai_tool_stream: Option<bool>,
    /// Media input.
    #[serde(rename = "mediaInput", skip_serializing_if = "Option::is_none")]
    pub media_input: Option<MediaInput>,
    /// Sanitizer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sanitizer: Option<ToolSchemaSanitizer>,
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    #[test]
    fn capabilities_reasoning_block_binding_and_explicit_cache() {
        let caps: Capabilities = serde_json::from_value(serde_json::json!({
            "reasoning": { "updates": true, "blockBinding": true },
            "cache": { "explicit": { "maxBreakpoints": 2, "targets": ["system", "messages"] } }
        }))
        .unwrap();
        assert_eq!(caps.reasoning_updates(), Some(true));
        assert_eq!(caps.reasoning_block_binding(), Some(true));
        assert_eq!(
            caps.explicit_cache(),
            Some(ExplicitCacheCapability::Configured {
                max_breakpoints: Some(2),
                targets: Some(vec![CacheTarget::System, CacheTarget::Messages]),
            })
        );

        // cache: { explicit: { ... } } narrows an API-default explicit_cache: Some(All).
        let narrowed = Capabilities {
            explicit_cache: Some(ExplicitCacheCapability::All),
            ..caps.clone()
        };
        assert_eq!(narrowed.explicit_cache(), caps.explicit_cache());

        // cache: false overrides explicit_cache: Some(All).
        let disabled = Capabilities {
            explicit_cache: Some(ExplicitCacheCapability::All),
            cache: Some(CacheCapabilities::Enabled(false)),
            ..Capabilities::default()
        };
        assert_eq!(disabled.explicit_cache(), None);

        // cache: { explicit: false } overrides explicit_cache: Some(All).
        let explicit_false = Capabilities {
            explicit_cache: Some(ExplicitCacheCapability::All),
            cache: Some(CacheCapabilities::Detailed {
                implicit: None,
                explicit: Some(CacheTierConfig::Enabled(false)),
                affinity: None,
            }),
            ..Capabilities::default()
        };
        assert_eq!(explicit_false.explicit_cache(), None);
    }
}
