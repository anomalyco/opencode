//! Google AI Studio provider ([`Google`]).
//!
//! Default language API is Gemini GenerateContent (`"generate-content"`); call
//! [`Google::interactions`] to select the Google Interactions API (`"interactions"`).

use serde_json::{Map, Value, json};

use crate::api::ApiKind;
use crate::protocols::{gemini, google_interactions};
use crate::provider::{AuthSource, Provider};
use crate::schema::tools::ToolDefinition;

pub(crate) const DEFAULT_BASE_URL: &str = gemini::DEFAULT_BASE_URL;
pub(crate) const API_KEY_ENV_VARS: &[&str] = &[
    "GOOGLE_GENERATIVE_AI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
];

pub use crate::protocols::gemini::{GeminiOptions, GeminiThinkingConfig, SafetySetting};
#[cfg(feature = "decision")]
pub use crate::protocols::google_decisions::GoogleDecisionOptions;
#[cfg(feature = "embedding")]
pub use crate::protocols::google_embed_content::GoogleEmbeddingOptions;
#[cfg(feature = "image")]
pub use crate::protocols::google_images::GoogleImageOptions;
pub use crate::protocols::google_interactions::GoogleInteractionsOptions;
#[cfg(feature = "image")]
pub use crate::protocols::google_interactions_images::{
    GoogleInteractionsImageAnnotation, GoogleInteractionsImageOptions,
    GoogleInteractionsImageResponseFormat,
};
#[cfg(feature = "video")]
pub use crate::protocols::google_interactions_video::GoogleVideoOptions;
#[cfg(feature = "speech")]
pub use crate::protocols::google_speech::GoogleSpeechOptions;
#[cfg(feature = "transcription")]
pub use crate::protocols::google_transcription::GoogleTranscriptionOptions;

define_provider_handle! {
    /// Typed Google AI Studio provider handle serving Gemini GenerateContent, Interactions,
    /// images, video, embeddings, decisions, speech, and transcription.
    pub struct Google;
}
impl_provider_default_from_env!(Google);
impl_provider_language!(Google);
impl_provider_named_api!(
    Google,
    gemini,
    ApiKind::Language,
    "generate-content",
    "Build a Gemini GenerateContent language model."
);
impl_provider_named_api!(
    Google,
    interactions,
    ApiKind::Language,
    "interactions",
    "Build a Google Interactions language model."
);
impl_provider_image!(Google);
impl_provider_named_api!(
    Google,
    interactions_image,
    ApiKind::Image,
    "interactions-images",
    "Build a Google Interactions image generation/editing model.",
    cfg = "image"
);
impl_provider_video!(Google);
impl_provider_embedding!(Google);
impl_provider_decision!(Google);
impl_provider_speech!(Google);
impl_provider_transcription!(Google);

impl Google {
    /// Build the Google provider reading `GOOGLE_GENERATIVE_AI_API_KEY`, `GEMINI_API_KEY`,
    /// or `GOOGLE_API_KEY` lazily on each request (`x-goog-api-key` header).
    pub fn from_env() -> Self {
        let builder = Provider::builder("google")
            .base_url(DEFAULT_BASE_URL)
            .auth(AuthSource::header_env(
                "x-goog-api-key",
                API_KEY_ENV_VARS.iter().copied(),
            ))
            .api(gemini::api())
            .api(google_interactions::api());
        #[cfg(feature = "image")]
        let builder = builder
            .api(crate::protocols::google_images::api())
            .api(crate::protocols::google_interactions_images::api());
        #[cfg(feature = "video")]
        let builder = builder.api(crate::protocols::google_interactions_video::api());
        #[cfg(feature = "embedding")]
        let builder = builder.api(crate::protocols::google_embed_content::api());
        #[cfg(feature = "decision")]
        let builder = builder.api(crate::protocols::google_decisions::api());
        #[cfg(feature = "speech")]
        let builder = builder.api(crate::protocols::google_speech::api());
        #[cfg(feature = "transcription")]
        let builder = builder.api(crate::protocols::google_transcription::api());
        #[cfg(feature = "catalog")]
        let builder = builder.catalog(crate::catalog::google());
        Self::from_provider(builder.build_builtin())
    }
}

/// Options for Google's hosted `google_search` tool.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct GoogleSearchOptions {
    /// Search grounding types to enable (e.g. `"web_search"`, `"image_search"`).
    pub search_types: Option<Vec<String>>,
}

impl GoogleSearchOptions {
    /// Set the search grounding types to enable.
    pub fn search_types(mut self, types: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.search_types = Some(types.into_iter().map(Into::into).collect());
        self
    }
}

/// Google's hosted `google_search` tool for Gemini GenerateContent and Interactions.
pub fn google_search(options: GoogleSearchOptions) -> ToolDefinition {
    let mut config = Map::new();
    config.insert("type".into(), Value::String("google_search".into()));
    if let Some(types) = options.search_types {
        config.insert(
            "search_types".into(),
            Value::Array(types.into_iter().map(Value::String).collect()),
        );
    }
    ToolDefinition::hosted(
        "google_search",
        "Search the web with Google Search.",
        "google",
        Value::Object(config),
    )
}

/// Google's hosted `url_context` tool for Gemini GenerateContent and Interactions.
pub fn url_context() -> ToolDefinition {
    ToolDefinition::hosted(
        "url_context",
        "Fetch and read URL context with Google's hosted tool.",
        "google",
        json!({ "type": "url_context" }),
    )
}

/// Google's hosted `code_execution` tool for Gemini GenerateContent and Interactions.
pub fn code_execution() -> ToolDefinition {
    ToolDefinition::hosted(
        "code_execution",
        "Execute code with Google's hosted code execution tool.",
        "google",
        json!({ "type": "code_execution" }),
    )
}
