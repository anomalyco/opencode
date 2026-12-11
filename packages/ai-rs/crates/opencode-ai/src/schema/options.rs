use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// Applied to `timeout.headers` when a request leaves it unset (5 minutes).
pub const DEFAULT_HEADERS_TIMEOUT: Duration = Duration::from_secs(300);

/// Applied to `timeout.chunk` when a request leaves it unset (15 minutes).
pub const DEFAULT_CHUNK_TIMEOUT: Duration = Duration::from_secs(900);

/// Open map of provider-native request options. Unknown keys pass through unchanged.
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

/// Forward-compatible reasoning effort value (`Known | (string & {})` in TS).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
    Other(String),
}

impl ReasoningEffort {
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

/// Whether a [`CacheHint`] marks an ephemeral or persistent breakpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CacheHintKind {
    #[default]
    Ephemeral,
    Persistent,
}

/// Cache hint attached to a system part, content part, or tool definition.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheHint {
    #[serde(rename = "type", default)]
    pub kind: CacheHintKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

impl CacheHint {
    pub fn ephemeral() -> Self {
        Self {
            kind: CacheHintKind::Ephemeral,
            ttl: None,
        }
    }

    pub fn ephemeral_with_ttl(ttl: impl Into<String>) -> Self {
        Self {
            kind: CacheHintKind::Ephemeral,
            ttl: Some(ttl.into()),
        }
    }

    pub fn persistent() -> Self {
        Self {
            kind: CacheHintKind::Persistent,
            ttl: None,
        }
    }
}

/// Check whether `value` matches the models.dev cache TTL grammar (`^\d+(ms|s|m|h|d)$`).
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
    Disabled,
    LatestUserMessage,
    LatestAssistant,
    Tail(usize),
}

/// Fine-grained prompt cache policy object mirroring `CachePolicyObject` in `@opencode/ai`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachePolicyObject {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub messages: Option<CacheMessagesPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

/// Request-level prompt cache policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CachePolicy {
    Auto,
    None,
    Custom(CachePolicyObject),
}

impl CachePolicy {
    /// Requested cache lifetime (`ttl`) when explicitly specified on the policy.
    pub fn ttl(&self) -> Option<&str> {
        match self {
            Self::Custom(obj) => obj.ttl.as_deref(),
            Self::Auto | Self::None => None,
        }
    }
}

/// Targets that accept inline cache breakpoints on an endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CacheTarget {
    Tools,
    System,
    Messages,
}

/// Whether a model/API accepts inline cache breakpoints, and with what limits/targets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExplicitCacheCapability {
    All,
    Configured {
        #[serde(rename = "maxBreakpoints", skip_serializing_if = "Option::is_none")]
        max_breakpoints: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        targets: Option<Vec<CacheTarget>>,
    },
}

/// Mid-conversation tool change kinds a model/protocol can emit in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolUpdateKind {
    Add,
    Remove,
    Replace,
}

/// Supported freeform tool input formats on a model/host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FreeformFormat {
    Text,
    Regex,
    Lark,
}

/// Request-body compression encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequestEncoding {
    Zstd,
    Gzip,
    None,
}

/// A single timeout phase setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeout {
    Duration(Duration),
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientTls {
    pub cert_pem: String,
    pub key_pem: String,
    pub passphrase: Option<String>,
}

/// HTTP transport overrides shared across providers, models, and requests.
#[derive(Debug, Clone, Default)]
pub struct HttpOptions {
    pub headers: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
    pub timeout: Option<TimeoutConfig>,
    /// Final raw JSON overlay deep-merged over the encoded provider body.
    pub body: Option<Map<String, Value>>,
    pub encoding: Option<RequestEncoding>,
    pub tls: Option<ClientTls>,
}

impl HttpOptions {
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    pub fn query_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.insert(name.into(), value.into());
        self
    }

    pub fn timeout(mut self, timeout: TimeoutConfig) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn body(mut self, body: Map<String, Value>) -> Self {
        self.body = Some(body);
        self
    }

    pub fn encoding(mut self, encoding: RequestEncoding) -> Self {
        self.encoding = Some(encoding);
        self
    }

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
            (Some(a), Some(b)) => {
                let mut merged = a.clone();
                deep_merge_json(&mut merged, b.clone());
                Some(merged)
            }
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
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

/// Which max-tokens wire key OpenAI Chat Completions uses for a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MaxTokensField {
    #[serde(rename = "max_tokens")]
    MaxTokens,
    #[serde(rename = "max_completion_tokens")]
    MaxCompletionTokens,
}

/// Tool JSON Schema sanitizer applied before protocol lowering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolSchemaSanitizer {
    None,
    Moonshot,
    Gemini,
}

/// Tool capabilities advertised by a model or catalog entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeform: Option<Vec<FreeformFormat>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<Vec<ToolUpdateKind>>,
    #[serde(rename = "async", default, skip_serializing_if = "Option::is_none")]
    pub async_tools: Option<bool>,
}

/// Reasoning token budget bounds advertised by a model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningBudget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u64>,
}

/// Default reasoning configuration advertised by a model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningDefault {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

/// Reasoning capabilities advertised by a model or catalog entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<ReasoningBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ReasoningDefault>,
}

/// Implicit or explicit prompt-caching tier descriptor from the models.dev catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CacheTierConfig {
    Enabled(bool),
    Detailed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl: Option<Vec<String>>,
        #[serde(
            rename = "maxBreakpoints",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        max_breakpoints: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        targets: Option<Vec<String>>,
        #[serde(rename = "minTokens", default, skip_serializing_if = "Option::is_none")]
        min_tokens: Option<u64>,
    },
}

/// Prompt-cache capabilities advertised by a model (`false` or detailed object).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CacheCapabilities {
    Enabled(bool),
    Detailed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        implicit: Option<CacheTierConfig>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        explicit: Option<CacheTierConfig>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        affinity: Option<bool>,
    },
}

/// Context and token limits advertised for a model in the bundled catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

/// Input and output MIME modalities advertised for a model in the bundled catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelModalities {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output: Vec<String>,
}

/// Model/host capability flags read by protocols when lowering requests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    #[serde(
        rename = "streamUsage",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub stream_usage: Option<bool>,
    #[serde(
        rename = "structuredOutput",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub structured_output: Option<bool>,
    #[serde(
        rename = "strictTools",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub strict_tools: Option<bool>,
    #[serde(rename = "affinity", default, skip_serializing_if = "Option::is_none")]
    pub affinity: Option<bool>,
    #[serde(
        rename = "explicitCache",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub explicit_cache: Option<ExplicitCacheCapability>,
    #[serde(
        rename = "systemUpdates",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub system_updates: Option<bool>,
    #[serde(
        rename = "reasoningUpdates",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_updates: Option<bool>,
    #[serde(
        rename = "reasoningBlockBinding",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_block_binding: Option<bool>,
    #[serde(
        rename = "toolUpdates",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_updates: Option<Vec<ToolUpdateKind>>,
    #[serde(
        rename = "messageThreads",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub message_threads: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<bool>,
    #[serde(rename = "topP", default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<bool>,
    #[serde(rename = "topK", default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<bool>,
    #[serde(rename = "freeformTools", skip_serializing_if = "Option::is_none")]
    pub freeform_tools: Option<Vec<FreeformFormat>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheCapabilities>,
    #[serde(
        rename = "serviceTier",
        default,
        skip_serializing_if = "Option::is_none"
    )]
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

    /// Explicit override for mid-conversation reasoning effort updates (`configuration_update`).
    pub fn reasoning_updates(&self) -> Option<bool> {
        self.reasoning_updates
            .or_else(|| self.reasoning.as_ref().and_then(|r| r.updates))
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
    Assets,
    State,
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
    pub max_tokens_field: Option<MaxTokensField>,
    #[serde(
        rename = "reasoningField",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_field: Option<String>,
    #[serde(
        rename = "requireReasoning",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub require_reasoning: Option<bool>,
    #[serde(
        rename = "requireSignature",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub require_signature: Option<bool>,
    #[serde(
        rename = "requireFinishReason",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub require_finish_reason: Option<bool>,
    #[serde(
        rename = "requireAssistantContent",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub require_assistant_content: Option<bool>,
    #[serde(
        rename = "requireAssistantAfterTool",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub require_assistant_after_tool: Option<bool>,
    #[serde(
        rename = "zaiToolStream",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub zai_tool_stream: Option<bool>,
    #[serde(rename = "mediaInput", skip_serializing_if = "Option::is_none")]
    pub media_input: Option<MediaInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sanitizer: Option<ToolSchemaSanitizer>,
}
