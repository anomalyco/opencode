//! xAI inference provider ([`Xai`]).
//!
//! Serves xAI Responses (`"responses"`, stateless with encrypted reasoning) as default and
//! OpenAI-compatible Chat Completions (`"chat-completions"`, sending `x-grok-conv-id` for
//! request affinity) via `provider.model_with(id, ModelDefinition::api("chat-completions"))`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use crate::protocols::{open_responses, openai_chat, xai_responses};
use crate::provider::{AuthSource, Provider};
use crate::schema::request::Request;
use crate::schema::tools::ToolDefinition;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.x.ai/v1";

#[cfg(feature = "image")]
pub use crate::protocols::xai_images::XaiImageOptions;
#[cfg(feature = "speech")]
pub use crate::protocols::xai_speech::XaiSpeechOptions;
#[cfg(feature = "video")]
pub use crate::protocols::xai_video::XaiVideoOptions;
pub use crate::schema::provider_options::XaiResponsesOptions;

/// Options for xAI's hosted `web_search` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebSearchOptions {
    /// Website domains to allow in search results (cannot be set with `excluded_domains`).
    pub allowed_domains: Option<Vec<String>>,
    /// Website domains to exclude from search results (cannot be set with `allowed_domains`).
    pub excluded_domains: Option<Vec<String>>,
    /// Enable image search alongside standard web search.
    pub enable_image_search: Option<bool>,
    /// Enable image understanding during web search.
    pub enable_image_understanding: Option<bool>,
}

/// xAI's hosted `web_search` tool for Responses.
pub fn web_search(options: WebSearchOptions) -> ToolDefinition {
    let mut xai = Map::new();
    xai.insert("type".into(), Value::String("web_search".into()));
    if let Some(v) = options.allowed_domains {
        xai.insert("allowed_domains".into(), json!(v));
    }
    if let Some(v) = options.excluded_domains {
        xai.insert("excluded_domains".into(), json!(v));
    }
    if let Some(v) = options.enable_image_search {
        xai.insert("enable_image_search".into(), Value::Bool(v));
    }
    if let Some(v) = options.enable_image_understanding {
        xai.insert("enable_image_understanding".into(), Value::Bool(v));
    }
    ToolDefinition::hosted(
        "web_search",
        "Search the web with xAI's hosted search tool.",
        "xai",
        Value::Object(xai),
    )
}

/// Options for xAI's hosted `x_search` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XSearchOptions {
    /// X handles to include (cannot be set with `excluded_x_handles`).
    pub allowed_x_handles: Option<Vec<String>>,
    /// X handles to exclude (cannot be set with `allowed_x_handles`).
    pub excluded_x_handles: Option<Vec<String>>,
    /// Start date in ISO-8601 `YYYY-MM-DD` format.
    pub from_date: Option<String>,
    /// End date in ISO-8601 `YYYY-MM-DD` format.
    pub to_date: Option<String>,
    /// Enable image understanding during X search.
    pub enable_image_understanding: Option<bool>,
    /// Enable video understanding during X search.
    pub enable_video_understanding: Option<bool>,
}

/// xAI's hosted `x_search` tool for Responses.
pub fn x_search(options: XSearchOptions) -> ToolDefinition {
    let mut xai = Map::new();
    xai.insert("type".into(), Value::String("x_search".into()));
    if let Some(v) = options.allowed_x_handles {
        xai.insert("allowed_x_handles".into(), json!(v));
    }
    if let Some(v) = options.excluded_x_handles {
        xai.insert("excluded_x_handles".into(), json!(v));
    }
    if let Some(v) = options.from_date {
        xai.insert("from_date".into(), Value::String(v));
    }
    if let Some(v) = options.to_date {
        xai.insert("to_date".into(), Value::String(v));
    }
    if let Some(v) = options.enable_image_understanding {
        xai.insert("enable_image_understanding".into(), Value::Bool(v));
    }
    if let Some(v) = options.enable_video_understanding {
        xai.insert("enable_video_understanding".into(), Value::Bool(v));
    }
    ToolDefinition::hosted(
        "x_search",
        "Search X with xAI's hosted search tool.",
        "xai",
        Value::Object(xai),
    )
}

/// xAI's hosted code execution (`code_interpreter`) tool for Responses.
pub fn code_execution() -> ToolDefinition {
    ToolDefinition::hosted(
        "code_interpreter",
        "Execute code with xAI's hosted code execution tool.",
        "xai",
        json!({ "type": "code_interpreter" }),
    )
}

/// Options for xAI's hosted `file_search` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileSearchOptions {
    /// Vector store (collection) IDs to search within.
    pub vector_store_ids: Vec<String>,
    /// Maximum number of search results to return (must be at least 1).
    pub max_num_results: Option<u32>,
}

/// xAI's hosted `file_search` tool for Responses.
pub fn file_search(options: FileSearchOptions) -> ToolDefinition {
    let mut xai = Map::new();
    xai.insert("type".into(), Value::String("file_search".into()));
    xai.insert("vector_store_ids".into(), json!(options.vector_store_ids));
    if let Some(v) = options.max_num_results {
        xai.insert("max_num_results".into(), Value::Number(v.into()));
    }
    ToolDefinition::hosted(
        "file_search",
        "Search collections with xAI's hosted file search tool.",
        "xai",
        Value::Object(xai),
    )
}

/// Build the xAI provider reading `XAI_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let responses_api = xai_responses::api().with(|o| {
        o.native_defaults = open_responses::stateless_responses();
    });
    let chat_api = openai_chat::api().with(|o| {
        o.request_headers = Some(Arc::new(|request: &Request| {
            let mut map = BTreeMap::new();
            if let Some(affinity) = request.affinity.as_deref().filter(|s| !s.is_empty()) {
                map.insert("x-grok-conv-id".into(), affinity.to_owned());
            }
            map
        }));
    });
    let mut pb = Provider::builder("xai")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["XAI_API_KEY"]))
        .api(responses_api)
        .api(chat_api);
    #[cfg(feature = "image")]
    {
        pb = pb.api(crate::protocols::xai_images::api());
    }
    #[cfg(feature = "video")]
    {
        pb = pb.api(crate::protocols::xai_video::api());
    }
    #[cfg(feature = "speech")]
    {
        pb = pb.api(crate::protocols::xai_speech::api());
    }
    #[cfg(feature = "catalog")]
    {
        pb = pb.catalog(crate::catalog::xai());
    }
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed xAI provider handle serving xAI Responses, Chat Completions, images, videos, and speech.
    pub struct Xai;
}
impl_provider_default_from_env!(Xai);
impl_provider_language!(Xai);
impl_provider_named_api!(
    Xai,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build an xAI Responses model."
);
impl_provider_named_api!(
    Xai,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build an xAI Chat Completions model."
);
impl_provider_image!(Xai);
impl_provider_video!(Xai);
impl_provider_speech!(Xai);

impl Xai {
    /// Build the xAI provider reading `XAI_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_affinity_header_skips_empty_string() {
        let model = Xai::from_env().chat("grok-3");
        let header_fn = model
            .api()
            .overrides
            .request_headers
            .as_ref()
            .expect("xai chat sets request_headers");

        let mut req = Request::prompt(model.clone(), "hi");
        req.affinity = Some(String::new());
        assert!(header_fn(&req).is_empty());

        req.affinity = Some("conv-1".to_owned());
        assert_eq!(
            header_fn(&req).get("x-grok-conv-id").map(String::as_str),
            Some("conv-1")
        );
    }
}
