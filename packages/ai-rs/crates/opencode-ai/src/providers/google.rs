//! Google AI Studio provider ([`Google`]).
//!
//! Default language API is Gemini GenerateContent (`"generate-content"`); call
//! [`Google::interactions`] to select the Google Interactions API (`"interactions"`).

use crate::api::ApiKind;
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
    "google-interactions-images",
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
        Self::from_provider(builder.build_builtin())
    }
}
