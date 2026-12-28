//! ElevenLabs provider ([`ElevenLabs`]).

use crate::protocols::elevenlabs_speech;
use crate::protocols::elevenlabs_transcription;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::elevenlabs_speech::ElevenLabsSpeechOptions;
pub use crate::protocols::elevenlabs_transcription::ElevenLabsTranscriptionOptions;

pub(crate) const DEFAULT_BASE_URL: &str = elevenlabs_speech::DEFAULT_BASE_URL;

define_provider_handle! {
    /// Typed ElevenLabs provider handle serving speech and transcription.
    pub struct ElevenLabs;
}
impl_provider_default_from_env!(ElevenLabs);
impl_provider_speech!(ElevenLabs);
impl_provider_transcription!(ElevenLabs);

impl ElevenLabs {
    /// Build the ElevenLabs provider reading `ELEVENLABS_API_KEY` lazily via `xi-api-key`.
    pub fn from_env() -> Self {
        let pb = Provider::builder("elevenlabs")
            .base_url(DEFAULT_BASE_URL)
            .auth(AuthSource::header_env("xi-api-key", ["ELEVENLABS_API_KEY"]))
            .api(elevenlabs_speech::api())
            .api(elevenlabs_transcription::api());
        #[cfg(feature = "catalog")]
        let pb = pb.catalog(crate::catalog::elevenlabs().clone());
        Self::from_provider(pb.build_builtin())
    }
}
