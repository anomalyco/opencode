//! AssemblyAI provider (`assemblyai::provider()`).

use crate::protocols::assemblyai_transcription;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::assemblyai_transcription::AssemblyAiTranscriptionOptions;

pub const DEFAULT_BASE_URL: &str = assemblyai_transcription::DEFAULT_BASE_URL;

/// Build the AssemblyAI provider reading `ASSEMBLYAI_API_KEY` lazily as the bare `authorization` header.
///
/// Use `.base_url("https://api.eu.assemblyai.com")` for the EU region.
pub fn provider() -> Provider {
    Provider::builder("assemblyai")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::header_env(
            "authorization",
            ["ASSEMBLYAI_API_KEY"],
        ))
        .api(assemblyai_transcription::api())
        .build()
        .expect("assemblyai provider definition is valid")
}
