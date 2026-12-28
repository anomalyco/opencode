//! OpenAI provider ([`OpenAi`], [`OpenAiBuilder`]), serving OpenAI Responses
//! (default), Chat Completions, Speech, and Transcription with the bundled models.dev catalog.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::protocols::openai_chat;
use crate::protocols::openai_responses;
#[cfg(feature = "speech")]
use crate::protocols::openai_speech;
#[cfg(feature = "transcription")]
use crate::protocols::openai_transcription;
use crate::provider::{AuthSource, Provider};
use crate::schema::tools::ToolDefinition;
use crate::secret::Secret;

#[cfg(feature = "decision")]
pub use crate::protocols::openai_decisions::{OpenAiDecisionOptions, PromptCacheOptions};
#[cfg(feature = "embedding")]
pub use crate::protocols::openai_embeddings::OpenAiEmbeddingOptions;
#[cfg(feature = "image")]
pub use crate::protocols::openai_images::OpenAiImageOptions;
pub use crate::protocols::openai_responses::{
    AllowedTools, ContextManagementEntry, OpenAiResponsesExperimental, OpenAiResponsesOptions,
    PersistentReasoning, ReasoningContext, ReasoningMode, ServiceTier, StreamOptions,
    TextVerbosity, Truncation,
};
#[cfg(feature = "speech")]
pub use crate::protocols::openai_speech::OpenAiSpeechOptions;
#[cfg(feature = "transcription")]
pub use crate::protocols::openai_transcription::OpenAiTranscriptionOptions;
pub use crate::schema::provider_options::OpenAiChatOptions;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

define_provider_handle! {
    @without_base_url
    /// Typed OpenAI provider handle serving Responses (default), Chat Completions, images,
    /// embeddings, decisions, speech, and transcription with the bundled models.dev catalog.
    pub struct OpenAi;
}
impl_provider_default_from_env!(OpenAi);
impl_provider_language!(OpenAi);
impl_provider_named_api!(
    OpenAi,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build an OpenAI Responses model."
);
impl_provider_named_api!(
    OpenAi,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build an OpenAI Chat Completions model."
);
impl_provider_image!(OpenAi);
impl_provider_embedding!(OpenAi);
impl_provider_decision!(OpenAi);
impl_provider_speech!(OpenAi);
impl_provider_transcription!(OpenAi);

impl OpenAi {
    /// Build the default OpenAI provider reading `OPENAI_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::builder().build()
    }

    /// Start configuring an OpenAI provider (`organization`, `project`, `query_param`, `base_url`, ...).
    pub fn builder() -> OpenAiBuilder {
        OpenAiBuilder::default()
    }

    /// Return a modified copy overriding `base_url` across every API served by this provider.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        let base_url = base_url.into();
        #[cfg(feature = "image")]
        self.inner.replace_api(image_api_for(&base_url));
        self.inner = self.inner.base_url(base_url);
        self
    }

    /// Attach an `OpenAI-Organization` header to this OpenAI provider.
    pub fn organization(self, organization: impl Into<String>) -> Self {
        self.header("OpenAI-Organization", organization)
    }

    /// Attach an `OpenAI-Project` header to this OpenAI provider.
    pub fn project(self, project: impl Into<String>) -> Self {
        self.header("OpenAI-Project", project)
    }
}

/// Builder for configuring OpenAI.
#[derive(Clone, Default)]
pub struct OpenAiBuilder {
    base_url: Option<String>,
    api_key: Option<Secret>,
    organization: Option<String>,
    project: Option<String>,
    headers: Vec<(String, String)>,
    query: Vec<(String, String)>,
}

impl std::fmt::Debug for OpenAiBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiBuilder")
            .field(
                "base_url",
                &crate::secret::RedactedOptUrl(self.base_url.as_deref()),
            )
            .field("api_key", &self.api_key)
            .field("organization", &self.organization)
            .field("project", &self.project)
            .field(
                "headers",
                &crate::secret::RedactedHeaderPairs(&self.headers),
            )
            .field("query", &crate::secret::RedactedQueryPairs(&self.query))
            .finish()
    }
}

impl OpenAiBuilder {
    /// Set base URL.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Set API key.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        let secret = key.into();
        if !secret.expose().is_empty() {
            self.api_key = Some(secret);
        }
        self
    }

    /// Set organization.
    pub fn organization(mut self, organization: impl Into<String>) -> Self {
        self.organization = Some(organization.into());
        self
    }

    /// Set project.
    pub fn project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    /// Set header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Set query param.
    pub fn query_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.push((name.into(), value.into()));
        self
    }

    /// Build.
    pub fn build(self) -> OpenAi {
        let auth = match self.api_key {
            Some(key) => AuthSource::bearer(key),
            None => AuthSource::bearer_env(["OPENAI_API_KEY"]),
        };
        let base_url = self.base_url.unwrap_or_else(|| DEFAULT_BASE_URL.to_owned());
        #[cfg(feature = "image")]
        let image_api = image_api_for(&base_url);
        let mut pb = Provider::builder("openai")
            .base_url(base_url)
            .auth(auth)
            .api(openai_responses::api().with(|o| {
                o.native_defaults_fn = Some(Arc::new(|model_id| {
                    crate::protocols::shared::openai_responses_default_options_for(
                        model_id,
                        catalog_reasoning_supported(model_id),
                    )
                }));
            }))
            .api(openai_chat::api().with(|o| {
                o.native_defaults_fn = Some(Arc::new(|model_id| {
                    crate::protocols::shared::openai_default_options_for(
                        model_id,
                        catalog_reasoning_supported(model_id),
                    )
                }));
                o.capabilities.affinity = Some(true);
            }));

        #[cfg(feature = "image")]
        {
            pb = pb.api(image_api);
        }
        #[cfg(feature = "embedding")]
        {
            pb = pb.api(crate::protocols::openai_embeddings::api());
        }
        #[cfg(feature = "decision")]
        {
            pb = pb.api(crate::protocols::openai_decisions::api());
        }
        #[cfg(feature = "speech")]
        {
            pb = pb.api(openai_speech::api());
        }
        #[cfg(feature = "transcription")]
        {
            pb = pb.api(openai_transcription::api());
        }
        #[cfg(feature = "catalog")]
        {
            pb = pb.catalog(crate::catalog::openai());
        }

        if let Some(org) = self.organization {
            pb = pb.header("openai-organization", org);
        }
        if let Some(proj) = self.project {
            pb = pb.header("openai-project", proj);
        }
        for (k, v) in self.headers {
            pb = pb.header(k, v);
        }
        for (k, v) in self.query {
            pb = pb.query_param(k, v);
        }

        OpenAi::from_provider(pb.build_builtin())
    }
}

#[cfg(feature = "image")]
fn image_api_for(base_url: &str) -> crate::api::Api {
    if base_url.starts_with("https://chatgpt.com/") {
        crate::protocols::openai_images::variant(
            None,
            crate::protocols::openai_images::OpenAiImageInput::JsonEdits,
            crate::protocols::openai_images::OpenAiImageField::ImageArray,
        )
    } else {
        crate::protocols::openai_images::api()
    }
}

/// Options for OpenAI's hosted `image_generation` tool in Responses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageGenerationOptions {
    /// Action.
    pub action: Option<String>,
    /// Background.
    pub background: Option<String>,
    /// Input fidelity.
    pub input_fidelity: Option<String>,
    /// Output compression.
    pub output_compression: Option<u64>,
    /// Output format.
    pub output_format: Option<String>,
    /// Partial images.
    pub partial_images: Option<u64>,
    /// Quality.
    pub quality: Option<String>,
    /// Size.
    pub size: Option<String>,
}

impl ImageGenerationOptions {
    /// Create a new `ImageGenerationOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set action.
    pub fn action(mut self, action: impl Into<String>) -> Self {
        self.action = Some(action.into());
        self
    }

    /// Set background.
    pub fn background(mut self, background: impl Into<String>) -> Self {
        self.background = Some(background.into());
        self
    }

    /// Set input fidelity.
    pub fn input_fidelity(mut self, fidelity: impl Into<String>) -> Self {
        self.input_fidelity = Some(fidelity.into());
        self
    }

    /// Set output compression.
    pub fn output_compression(mut self, compression: u64) -> Self {
        self.output_compression = Some(compression);
        self
    }

    /// Set output format.
    pub fn output_format(mut self, format: impl Into<String>) -> Self {
        self.output_format = Some(format.into());
        self
    }

    /// Set partial images.
    pub fn partial_images(mut self, count: u64) -> Self {
        self.partial_images = Some(count);
        self
    }

    /// Set quality.
    pub fn quality(mut self, quality: impl Into<String>) -> Self {
        self.quality = Some(quality.into());
        self
    }

    /// Set size.
    pub fn size(mut self, size: impl Into<String>) -> Self {
        self.size = Some(size.into());
        self
    }
}

/// Build OpenAI's hosted `image_generation` [`ToolDefinition`] for OpenAI Responses.
pub fn image_generation(options: ImageGenerationOptions) -> ToolDefinition {
    let mut cfg = Map::new();
    cfg.insert("type".into(), Value::String("image_generation".into()));
    if let Some(v) = options.action {
        cfg.insert("action".into(), Value::String(v));
    }
    if let Some(v) = options.background {
        cfg.insert("background".into(), Value::String(v));
    }
    if let Some(v) = options.input_fidelity {
        cfg.insert("input_fidelity".into(), Value::String(v));
    }
    if let Some(v) = options.output_compression {
        cfg.insert("output_compression".into(), Value::Number(v.into()));
    }
    if let Some(v) = options.output_format {
        cfg.insert("output_format".into(), Value::String(v));
    }
    if let Some(v) = options.partial_images {
        cfg.insert("partial_images".into(), Value::Number(v.into()));
    }
    if let Some(v) = options.quality {
        cfg.insert("quality".into(), Value::String(v));
    }
    if let Some(v) = options.size {
        cfg.insert("size".into(), Value::String(v));
    }
    let mut native = Map::new();
    native.insert("openai".into(), Value::Object(cfg));

    ToolDefinition::new(
        "image_generation",
        "Generate or edit an image using OpenAI's hosted image generation tool.",
        serde_json::json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    )
    .with_hosted_native(native)
}

/// Approximate user location for OpenAI's hosted `web_search` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct UserLocation {
    /// City.
    pub city: Option<String>,
    /// Two-letter ISO country code.
    pub country: Option<String>,
    /// Region.
    pub region: Option<String>,
    /// IANA timezone.
    pub timezone: Option<String>,
}

impl UserLocation {
    /// Create a new `UserLocation`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set city.
    pub fn city(mut self, city: impl Into<String>) -> Self {
        self.city = Some(city.into());
        self
    }

    /// Set two-letter ISO country code.
    pub fn country(mut self, country: impl Into<String>) -> Self {
        self.country = Some(country.into());
        self
    }

    /// Set region.
    pub fn region(mut self, region: impl Into<String>) -> Self {
        self.region = Some(region.into());
        self
    }

    /// Set IANA timezone.
    pub fn timezone(mut self, timezone: impl Into<String>) -> Self {
        self.timezone = Some(timezone.into());
        self
    }
}

/// Filters for OpenAI's hosted `web_search` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebSearchFilters {
    /// Allowed domains (including subdomains).
    pub allowed_domains: Option<Vec<String>>,
}

impl WebSearchFilters {
    /// Create a new `WebSearchFilters`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set allowed domains.
    pub fn allowed_domains(mut self, domains: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.allowed_domains = Some(domains.into_iter().map(Into::into).collect());
        self
    }
}

/// Options for OpenAI's hosted `web_search` tool in Responses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebSearchOptions {
    /// Whether live internet access is enabled (defaults to `true` on the server).
    pub external_web_access: Option<bool>,
    /// Search filters.
    pub filters: Option<WebSearchFilters>,
    /// Content types to include in search results (e.g. `"text"`, `"image"`).
    pub search_content_types: Option<Vec<String>>,
    /// Search context size (e.g. `"low"`, `"medium"`, `"high"`).
    pub search_context_size: Option<String>,
    /// Approximate user location.
    pub user_location: Option<UserLocation>,
}

impl WebSearchOptions {
    /// Create a new `WebSearchOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set whether live internet access is enabled.
    pub fn external_web_access(mut self, enabled: bool) -> Self {
        self.external_web_access = Some(enabled);
        self
    }

    /// Set search filters.
    pub fn filters(mut self, filters: WebSearchFilters) -> Self {
        self.filters = Some(filters);
        self
    }

    /// Set content types to include in search results.
    pub fn search_content_types(
        mut self,
        types: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.search_content_types = Some(types.into_iter().map(Into::into).collect());
        self
    }

    /// Set search context size.
    pub fn search_context_size(mut self, size: impl Into<String>) -> Self {
        self.search_context_size = Some(size.into());
        self
    }

    /// Set approximate user location.
    pub fn user_location(mut self, location: UserLocation) -> Self {
        self.user_location = Some(location);
        self
    }
}

/// Build OpenAI's hosted `web_search` [`ToolDefinition`] for OpenAI Responses.
pub fn web_search(options: WebSearchOptions) -> ToolDefinition {
    let mut cfg = Map::new();
    cfg.insert("type".into(), Value::String("web_search".into()));
    if let Some(v) = options.external_web_access {
        cfg.insert("external_web_access".into(), Value::Bool(v));
    }
    if let Some(filters) = options.filters {
        let mut f = Map::new();
        if let Some(domains) = filters.allowed_domains {
            f.insert(
                "allowed_domains".into(),
                Value::Array(domains.into_iter().map(Value::String).collect()),
            );
        }
        cfg.insert("filters".into(), Value::Object(f));
    }
    if let Some(types) = options.search_content_types {
        cfg.insert(
            "search_content_types".into(),
            Value::Array(types.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(size) = options.search_context_size {
        cfg.insert("search_context_size".into(), Value::String(size));
    }
    if let Some(loc) = options.user_location {
        let mut l = Map::new();
        l.insert("type".into(), Value::String("approximate".into()));
        if let Some(v) = loc.city {
            l.insert("city".into(), Value::String(v));
        }
        if let Some(v) = loc.country {
            l.insert("country".into(), Value::String(v));
        }
        if let Some(v) = loc.region {
            l.insert("region".into(), Value::String(v));
        }
        if let Some(v) = loc.timezone {
            l.insert("timezone".into(), Value::String(v));
        }
        cfg.insert("user_location".into(), Value::Object(l));
    }
    ToolDefinition::hosted(
        "web_search",
        "Search the web using OpenAI's hosted web search tool.",
        "openai",
        Value::Object(cfg),
    )
}

/// Hybrid search weights for OpenAI's hosted `file_search` tool.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct FileSearchHybridSearch {
    /// Weight of the embedding match in reciprocal rank fusion.
    pub embedding_weight: f64,
    /// Weight of the keyword match in reciprocal rank fusion.
    pub text_weight: f64,
}

impl FileSearchHybridSearch {
    /// Create a new `FileSearchHybridSearch`.
    pub fn new(embedding_weight: f64, text_weight: f64) -> Self {
        Self {
            embedding_weight,
            text_weight,
        }
    }
}

/// Ranking options for OpenAI's hosted `file_search` tool.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct FileSearchRankingOptions {
    /// Ranker (e.g. `"auto"`, `"default-2024-11-15"`).
    pub ranker: Option<String>,
    /// Score threshold between `0.0` and `1.0`.
    pub score_threshold: Option<f64>,
    /// Hybrid search weights.
    pub hybrid_search: Option<FileSearchHybridSearch>,
}

impl FileSearchRankingOptions {
    /// Create a new `FileSearchRankingOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set ranker.
    pub fn ranker(mut self, ranker: impl Into<String>) -> Self {
        self.ranker = Some(ranker.into());
        self
    }

    /// Set score threshold.
    pub fn score_threshold(mut self, threshold: f64) -> Self {
        self.score_threshold = Some(threshold);
        self
    }

    /// Set hybrid search weights.
    pub fn hybrid_search(mut self, hybrid: FileSearchHybridSearch) -> Self {
        self.hybrid_search = Some(hybrid);
        self
    }
}

/// Options for OpenAI's hosted `file_search` tool in Responses.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FileSearchOptions {
    /// IDs of the vector stores to search.
    pub vector_store_ids: Vec<String>,
    /// Maximum number of results to return (`1..=50`).
    pub max_num_results: Option<u64>,
    /// Comparison or compound attribute filter JSON object.
    pub filters: Option<Value>,
    /// Ranking options.
    pub ranking_options: Option<FileSearchRankingOptions>,
}

impl FileSearchOptions {
    /// Create a new `FileSearchOptions` for the given vector store IDs.
    pub fn new(vector_store_ids: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            vector_store_ids: vector_store_ids.into_iter().map(Into::into).collect(),
            max_num_results: None,
            filters: None,
            ranking_options: None,
        }
    }

    /// Set maximum number of results to return.
    pub fn max_num_results(mut self, max: u64) -> Self {
        self.max_num_results = Some(max);
        self
    }

    /// Set comparison or compound attribute filter JSON object.
    pub fn filters(mut self, filters: Value) -> Self {
        self.filters = Some(filters);
        self
    }

    /// Set ranking options.
    pub fn ranking_options(mut self, ranking: FileSearchRankingOptions) -> Self {
        self.ranking_options = Some(ranking);
        self
    }
}

/// Build OpenAI's hosted `file_search` [`ToolDefinition`] for OpenAI Responses.
pub fn file_search(options: FileSearchOptions) -> ToolDefinition {
    let mut cfg = Map::new();
    cfg.insert("type".into(), Value::String("file_search".into()));
    cfg.insert(
        "vector_store_ids".into(),
        Value::Array(
            options
                .vector_store_ids
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
    );
    if let Some(v) = options.max_num_results {
        cfg.insert("max_num_results".into(), Value::Number(v.into()));
    }
    if let Some(v) = options.filters {
        cfg.insert("filters".into(), v);
    }
    if let Some(ranking) = options.ranking_options {
        let mut r = Map::new();
        if let Some(v) = ranking.ranker {
            r.insert("ranker".into(), Value::String(v));
        }
        if let Some(v) = ranking.score_threshold {
            r.insert("score_threshold".into(), serde_json::json!(v));
        }
        if let Some(h) = ranking.hybrid_search {
            r.insert(
                "hybrid_search".into(),
                serde_json::json!({
                    "embedding_weight": h.embedding_weight,
                    "text_weight": h.text_weight,
                }),
            );
        }
        cfg.insert("ranking_options".into(), Value::Object(r));
    }
    ToolDefinition::hosted(
        "file_search",
        "Search files in OpenAI vector stores using OpenAI's hosted file search tool.",
        "openai",
        Value::Object(cfg),
    )
}

/// Automatic container configuration for OpenAI's hosted `code_interpreter` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CodeInterpreterAutoContainer {
    /// Uploaded file IDs to make available to the container.
    pub file_ids: Option<Vec<String>>,
    /// Memory limit (e.g. `"1g"`, `"4g"`, `"16g"`, `"64g"`).
    pub memory_limit: Option<String>,
}

impl CodeInterpreterAutoContainer {
    /// Create a new `CodeInterpreterAutoContainer`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set uploaded file IDs.
    pub fn file_ids(mut self, ids: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.file_ids = Some(ids.into_iter().map(Into::into).collect());
        self
    }

    /// Set memory limit.
    pub fn memory_limit(mut self, limit: impl Into<String>) -> Self {
        self.memory_limit = Some(limit.into());
        self
    }
}

/// Container selection for OpenAI's hosted `code_interpreter` tool.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CodeInterpreterContainer {
    /// Existing container ID.
    Id(String),
    /// Automatically provisioned container.
    Auto(CodeInterpreterAutoContainer),
}

impl Default for CodeInterpreterContainer {
    fn default() -> Self {
        Self::Auto(CodeInterpreterAutoContainer::default())
    }
}

impl From<String> for CodeInterpreterContainer {
    fn from(id: String) -> Self {
        Self::Id(id)
    }
}

impl From<&str> for CodeInterpreterContainer {
    fn from(id: &str) -> Self {
        Self::Id(id.to_owned())
    }
}

impl From<CodeInterpreterAutoContainer> for CodeInterpreterContainer {
    fn from(auto: CodeInterpreterAutoContainer) -> Self {
        Self::Auto(auto)
    }
}

/// Options for OpenAI's hosted `code_interpreter` tool in Responses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CodeInterpreterOptions {
    /// Container ID or automatic container configuration (defaults to `{ "type": "auto" }`).
    pub container: Option<CodeInterpreterContainer>,
}

impl CodeInterpreterOptions {
    /// Create a new `CodeInterpreterOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the container ID or automatic container configuration.
    pub fn container(mut self, container: impl Into<CodeInterpreterContainer>) -> Self {
        self.container = Some(container.into());
        self
    }
}

/// Build OpenAI's hosted `code_interpreter` [`ToolDefinition`] for OpenAI Responses.
pub fn code_interpreter(options: CodeInterpreterOptions) -> ToolDefinition {
    let container = match options.container.unwrap_or_default() {
        CodeInterpreterContainer::Id(id) => Value::String(id),
        CodeInterpreterContainer::Auto(auto) => {
            let mut c = Map::new();
            c.insert("type".into(), Value::String("auto".into()));
            if let Some(ids) = auto.file_ids {
                c.insert(
                    "file_ids".into(),
                    Value::Array(ids.into_iter().map(Value::String).collect()),
                );
            }
            if let Some(limit) = auto.memory_limit {
                c.insert("memory_limit".into(), Value::String(limit));
            }
            Value::Object(c)
        }
    };
    ToolDefinition::hosted(
        "code_interpreter",
        "Run Python code in a container using OpenAI's hosted code interpreter tool.",
        "openai",
        serde_json::json!({ "type": "code_interpreter", "container": container }),
    )
}

/// Build OpenAI's hosted `video_read` [`ToolDefinition`] for OpenAI Responses.
///
/// OpenAI reads the metadata, frames and audio of videos referenced in user messages: a
/// `MediaAsset::from_provider_ref("openai", file_id).media_type("video/mp4")` whose `file_id` is a
/// Files API upload with `purpose: "user_data"`.
pub fn video_read() -> ToolDefinition {
    ToolDefinition::hosted(
        "video_read",
        "Read metadata, frames and audio from referenced videos using OpenAI's hosted video_read tool.",
        "openai",
        serde_json::json!({ "type": "video_read", "execution": "server" }),
    )
}

fn catalog_reasoning_supported(model_id: &str) -> Option<bool> {
    #[cfg(feature = "catalog")]
    {
        crate::catalog::openai()
            .lookup_for_apis(["responses", "chat-completions"], model_id)
            .and_then(|(_, entry)| entry.capabilities.reasoning.as_ref())
            .and_then(|r| r.supported)
    }
    #[cfg(not(feature = "catalog"))]
    {
        let _ = model_id;
        None
    }
}

#[cfg(all(test, feature = "catalog"))]
mod tests {
    use super::*;
    use crate::schema::request::Request;

    #[test]
    fn skips_default_reasoning_effort_when_catalog_marks_reasoning_unsupported() {
        let model = OpenAi::builder()
            .api_key("test")
            .build()
            .model("gpt-5-search-api");
        assert_eq!(
            model
                .capabilities()
                .reasoning
                .as_ref()
                .and_then(|r| r.supported),
            Some(false)
        );
        let req = Request::prompt(model, "Latest news?");
        let body = crate::client::compile_request_standalone(&req)
            .expect("compiled")
            .body;
        assert!(body.get("reasoning_effort").is_none());
    }

    #[cfg(feature = "image")]
    #[test]
    fn post_build_base_url_updates_image_edit_mode() {
        use crate::api::ApiImpl;
        use crate::media::image::ImageRequest;
        use crate::media::protocol::{MediaBody, MediaMode};
        use crate::schema::media::MediaAsset;

        let encode = |provider: &OpenAi| {
            let model = provider.image("gpt-image-1");
            let ApiImpl::Image(proto) = &model.api().implementation else {
                panic!("expected image protocol");
            };
            let req = ImageRequest::new(model.clone(), "edit")
                .images([MediaAsset::from_bytes(vec![1_u8, 2, 3], "image/png")]);
            proto.encode_request(&req, MediaMode::Generate).unwrap()
        };

        let to_chatgpt = OpenAi::from_env()
            .api_key("test")
            .base_url("https://chatgpt.com/backend-api/v1");
        assert!(matches!(encode(&to_chatgpt), MediaBody::Json(_)));

        let back_to_api = OpenAi::builder()
            .api_key("test")
            .base_url("https://chatgpt.com/backend-api/v1")
            .build()
            .base_url("https://api.openai.com/v1");
        assert!(matches!(encode(&back_to_api), MediaBody::Multipart(_)));
    }
}
