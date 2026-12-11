//! ElevenLabs provider (`elevenlabs::provider()`).

use crate::protocols::elevenlabs_speech;
use crate::protocols::elevenlabs_transcription;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::elevenlabs_speech::ElevenLabsSpeechOptions;
pub use crate::protocols::elevenlabs_transcription::ElevenLabsTranscriptionOptions;

pub const DEFAULT_BASE_URL: &str = elevenlabs_speech::DEFAULT_BASE_URL;

/// Build the ElevenLabs provider reading `ELEVENLABS_API_KEY` lazily via `xi-api-key`.
pub fn provider() -> Provider {
    Provider::builder("elevenlabs")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::header_env("xi-api-key", ["ELEVENLABS_API_KEY"]))
        .api(elevenlabs_speech::api())
        .api(elevenlabs_transcription::api())
        .build()
        .expect("elevenlabs provider definition is valid")
}
