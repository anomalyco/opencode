//! Google AI Studio provider (`google::provider()`).
//!
//! Default language API is Gemini GenerateContent (`"generate-content"`); pass
//! `ModelDefinition::api("interactions")` (or use [`interactions`]) to select the
//! Google Interactions API (`"interactions"`).

use crate::protocols::{gemini, google_interactions};
use crate::provider::{AuthSource, Provider};

pub const DEFAULT_BASE_URL: &str = gemini::DEFAULT_BASE_URL;
pub const API_KEY_ENV_VARS: &[&str] = &[
    "GOOGLE_GENERATIVE_AI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
];

/// Build the Google provider reading `GOOGLE_GENERATIVE_AI_API_KEY`, `GEMINI_API_KEY`,
/// or `GOOGLE_API_KEY` lazily on each request (`x-goog-api-key` header).
#[cfg(feature = "speech")]
pub use crate::protocols::google_speech::GoogleSpeechOptions;
#[cfg(feature = "transcription")]
pub use crate::protocols::google_transcription::GoogleTranscriptionOptions;

pub fn provider() -> Provider {
    let mut builder = Provider::builder("google")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::header_env(
            "x-goog-api-key",
            API_KEY_ENV_VARS.iter().copied(),
        ))
        .api(gemini::api())
        .api(google_interactions::api());
    #[cfg(feature = "speech")]
    {
        builder = builder.api(crate::protocols::google_speech::api());
    }
    #[cfg(feature = "transcription")]
    {
        builder = builder.api(crate::protocols::google_transcription::api());
    }
    builder
        .build()
        .expect("google provider definition is valid")
}
