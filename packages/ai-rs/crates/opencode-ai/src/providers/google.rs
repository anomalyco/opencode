//! Google AI Studio provider (`google::provider()`).
//!
//! Default language API is Gemini GenerateContent (`"generate-content"`); pass
//! `ModelDefinition::api("interactions")` to select the
//! Google Interactions API (`"interactions"`).

use crate::protocols::{gemini, google_interactions};
use crate::provider::{AuthSource, Provider};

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

/// Build the Google provider reading `GOOGLE_GENERATIVE_AI_API_KEY`, `GEMINI_API_KEY`,
/// or `GOOGLE_API_KEY` lazily on each request (`x-goog-api-key` header).
pub fn provider() -> Provider {
    let mut builder = Provider::builder("google")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::header_env(
            "x-goog-api-key",
            API_KEY_ENV_VARS.iter().copied(),
        ))
        .api(gemini::api())
        .api(google_interactions::api());
    #[cfg(feature = "image")]
    {
        builder = builder
            .api(crate::protocols::google_images::api())
            .api(crate::protocols::google_interactions_images::api());
    }
    #[cfg(feature = "video")]
    {
        builder = builder.api(crate::protocols::google_interactions_video::api());
    }
    #[cfg(feature = "embedding")]
    {
        builder = builder.api(crate::protocols::google_embed_content::api());
    }
    #[cfg(feature = "decision")]
    {
        builder = builder.api(crate::protocols::google_decisions::api());
    }
    #[cfg(feature = "speech")]
    {
        builder = builder.api(crate::protocols::google_speech::api());
    }
    #[cfg(feature = "transcription")]
    {
        builder = builder.api(crate::protocols::google_transcription::api());
    }
    builder.build_builtin()
}
