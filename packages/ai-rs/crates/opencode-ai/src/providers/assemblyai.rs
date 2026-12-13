//! AssemblyAI provider ([`AssemblyAi`]).

use crate::protocols::assemblyai_transcription;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::assemblyai_transcription::AssemblyAiTranscriptionOptions;

pub(crate) const DEFAULT_BASE_URL: &str = assemblyai_transcription::DEFAULT_BASE_URL;

define_provider_handle! {
    /// Typed AssemblyAI provider handle serving speech-to-text transcription.
    pub struct AssemblyAi;
}
impl_provider_default_from_env!(AssemblyAi);
impl_provider_transcription!(AssemblyAi);

impl AssemblyAi {
    /// Build the AssemblyAI provider reading `ASSEMBLYAI_API_KEY` lazily as the bare
    /// `authorization` header.
    ///
    /// Use `.base_url("https://api.eu.assemblyai.com")` for the EU region.
    pub fn from_env() -> Self {
        Self::from_provider(
            Provider::builder("assemblyai")
                .base_url(DEFAULT_BASE_URL)
                .auth(AuthSource::header_env(
                    "authorization",
                    ["ASSEMBLYAI_API_KEY"],
                ))
                .api(assemblyai_transcription::api())
                .build_builtin(),
        )
    }
}
