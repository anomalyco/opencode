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
pub use crate::schema::native_options::OpenAiChatOptions;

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
#[non_exhaustive]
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
    use crate::schema::request::TextRequest;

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
        let req = TextRequest::prompt(model, "Latest news?");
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
        assert!(matches!(encode(&to_chatgpt), MediaBody::Json { .. }));

        let back_to_api = OpenAi::builder()
            .api_key("test")
            .base_url("https://chatgpt.com/backend-api/v1")
            .build()
            .base_url("https://api.openai.com/v1");
        assert!(matches!(encode(&back_to_api), MediaBody::Multipart { .. }));
    }
}
