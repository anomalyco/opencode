//! Anthropic provider ([`Anthropic`]).
//!
//! Authenticates with `x-api-key` (`ANTHROPIC_API_KEY` by default) or an explicit
//! `Authorization: Bearer` token via `.auth(AuthSource::bearer(...))`.

use serde_json::{Map, Value};

use crate::api::ApiKind;
use crate::protocols::anthropic_messages;
use crate::provider::{AuthSource, Provider};
use crate::schema::tools::ToolDefinition;

pub use crate::protocols::anthropic_messages::{
    AnthropicCacheControl, AnthropicContainer, AnthropicMetadata, AnthropicOptions,
    AnthropicThinking, ContextManagement, ContextManagementEdit, ContextManagementTrigger,
    JsonOutputFormat, OutputConfig, ThinkingBlockBinding,
};

/// Approximate user location for Anthropic's hosted `web_search` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserLocation {
    /// City.
    pub city: Option<String>,
    /// Region.
    pub region: Option<String>,
    /// Two-letter ISO country code.
    pub country: Option<String>,
    /// IANA timezone.
    pub timezone: Option<String>,
}

/// Options for Anthropic's hosted `web_search` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebSearchOptions {
    /// Wire tool type version (defaults to `"web_search_20260318"`).
    pub tool_type: Option<String>,
    /// Maximum number of searches per request.
    pub max_uses: Option<u64>,
    /// Only include results from these domains.
    pub allowed_domains: Option<Vec<String>>,
    /// Exclude results from these domains.
    pub blocked_domains: Option<Vec<String>>,
    /// Approximate user location for localizing results.
    pub user_location: Option<UserLocation>,
    /// Callers permitted to invoke this tool (for example `"direct"`).
    pub allowed_callers: Option<Vec<String>>,
    /// How results consumed by `code_execution` appear in the response (`"full"` or `"excluded"`).
    pub response_inclusion: Option<String>,
}

/// Build Anthropic's hosted `web_search` [`ToolDefinition`] for Anthropic Messages.
pub fn web_search(options: WebSearchOptions) -> ToolDefinition {
    let mut cfg = Map::new();
    cfg.insert(
        "type".into(),
        Value::String(
            options
                .tool_type
                .unwrap_or_else(|| "web_search_20260318".into()),
        ),
    );
    cfg.insert("name".into(), Value::String("web_search".into()));
    if let Some(v) = options.max_uses {
        cfg.insert("max_uses".into(), Value::Number(v.into()));
    }
    if let Some(v) = options.allowed_domains {
        cfg.insert("allowed_domains".into(), string_array(v));
    }
    if let Some(v) = options.blocked_domains {
        cfg.insert("blocked_domains".into(), string_array(v));
    }
    if let Some(loc) = options.user_location {
        let mut loc_map = Map::new();
        loc_map.insert("type".into(), Value::String("approximate".into()));
        if let Some(c) = loc.city {
            loc_map.insert("city".into(), Value::String(c));
        }
        if let Some(r) = loc.region {
            loc_map.insert("region".into(), Value::String(r));
        }
        if let Some(c) = loc.country {
            loc_map.insert("country".into(), Value::String(c));
        }
        if let Some(tz) = loc.timezone {
            loc_map.insert("timezone".into(), Value::String(tz));
        }
        cfg.insert("user_location".into(), Value::Object(loc_map));
    }
    if let Some(v) = options.allowed_callers {
        cfg.insert("allowed_callers".into(), string_array(v));
    }
    if let Some(v) = options.response_inclusion {
        cfg.insert("response_inclusion".into(), Value::String(v));
    }
    ToolDefinition::hosted(
        "web_search",
        "Search the web with Anthropic's hosted search tool.",
        "anthropic",
        Value::Object(cfg),
    )
}

/// Citations configuration for Anthropic's hosted `web_fetch` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CitationsConfig {
    /// Whether citations are enabled for fetched documents.
    pub enabled: Option<bool>,
}

/// Options for Anthropic's hosted `web_fetch` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebFetchOptions {
    /// Wire tool type version (defaults to `"web_fetch_20260318"`).
    pub tool_type: Option<String>,
    /// Maximum number of fetches per request.
    pub max_uses: Option<u64>,
    /// Only allow fetching from these domains.
    pub allowed_domains: Option<Vec<String>>,
    /// Block fetching from these domains.
    pub blocked_domains: Option<Vec<String>>,
    /// Citations configuration for fetched documents.
    pub citations: Option<CitationsConfig>,
    /// Approximate maximum tokens of fetched page text to include.
    pub max_content_tokens: Option<u64>,
    /// Whether to use cached content (`web_fetch_20260309` and later).
    pub use_cache: Option<bool>,
    /// How results consumed by `code_execution` appear in the response (`"full"` or `"excluded"`).
    pub response_inclusion: Option<String>,
    /// Callers permitted to invoke this tool (for example `"direct"`).
    pub allowed_callers: Option<Vec<String>>,
}

/// Build Anthropic's hosted `web_fetch` [`ToolDefinition`] for Anthropic Messages.
pub fn web_fetch(options: WebFetchOptions) -> ToolDefinition {
    let mut cfg = Map::new();
    cfg.insert(
        "type".into(),
        Value::String(
            options
                .tool_type
                .unwrap_or_else(|| "web_fetch_20260318".into()),
        ),
    );
    cfg.insert("name".into(), Value::String("web_fetch".into()));
    if let Some(v) = options.max_uses {
        cfg.insert("max_uses".into(), Value::Number(v.into()));
    }
    if let Some(v) = options.allowed_domains {
        cfg.insert("allowed_domains".into(), string_array(v));
    }
    if let Some(v) = options.blocked_domains {
        cfg.insert("blocked_domains".into(), string_array(v));
    }
    if let Some(citations) = options.citations {
        let mut cit_map = Map::new();
        if let Some(enabled) = citations.enabled {
            cit_map.insert("enabled".into(), Value::Bool(enabled));
        }
        cfg.insert("citations".into(), Value::Object(cit_map));
    }
    if let Some(v) = options.max_content_tokens {
        cfg.insert("max_content_tokens".into(), Value::Number(v.into()));
    }
    if let Some(v) = options.use_cache {
        cfg.insert("use_cache".into(), Value::Bool(v));
    }
    if let Some(v) = options.response_inclusion {
        cfg.insert("response_inclusion".into(), Value::String(v));
    }
    if let Some(v) = options.allowed_callers {
        cfg.insert("allowed_callers".into(), string_array(v));
    }
    ToolDefinition::hosted(
        "web_fetch",
        "Fetch web page content with Anthropic's hosted fetch tool.",
        "anthropic",
        Value::Object(cfg),
    )
}

/// Options for Anthropic's hosted `code_execution` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeExecutionOptions {
    /// Wire tool type version (defaults to `"code_execution_20260521"`).
    pub tool_type: Option<String>,
    /// Callers permitted to invoke this tool (for example `"direct"`).
    pub allowed_callers: Option<Vec<String>>,
}

/// Build Anthropic's hosted `code_execution` [`ToolDefinition`] for Anthropic Messages.
pub fn code_execution(options: CodeExecutionOptions) -> ToolDefinition {
    let mut cfg = Map::new();
    cfg.insert(
        "type".into(),
        Value::String(
            options
                .tool_type
                .unwrap_or_else(|| "code_execution_20260521".into()),
        ),
    );
    cfg.insert("name".into(), Value::String("code_execution".into()));
    if let Some(v) = options.allowed_callers {
        cfg.insert("allowed_callers".into(), string_array(v));
    }
    ToolDefinition::hosted(
        "code_execution",
        "Run code with Anthropic's hosted code execution tool.",
        "anthropic",
        Value::Object(cfg),
    )
}

fn string_array(values: Vec<String>) -> Value {
    Value::Array(values.into_iter().map(Value::String).collect())
}

define_provider_handle! {
    /// Typed Anthropic provider handle serving Anthropic Messages.
    pub struct Anthropic;
}
impl_provider_default_from_env!(Anthropic);
impl_provider_language!(Anthropic);
impl_provider_named_api!(
    Anthropic,
    messages,
    ApiKind::Language,
    "messages",
    "Build an Anthropic Messages model."
);

impl Anthropic {
    /// Build the Anthropic provider reading `ANTHROPIC_API_KEY` lazily into `x-api-key`.
    pub fn from_env() -> Self {
        let mut pb = Provider::builder("anthropic")
            .base_url(anthropic_messages::DEFAULT_BASE_URL)
            .auth(AuthSource::header_env("x-api-key", ["ANTHROPIC_API_KEY"]))
            .api(anthropic_messages::api());
        #[cfg(feature = "catalog")]
        {
            pb = pb.catalog(crate::catalog::anthropic());
        }
        Self::from_provider(pb.build_builtin())
    }
}
