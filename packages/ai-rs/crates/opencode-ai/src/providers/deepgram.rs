//! Deepgram provider (`deepgram::provider()`).

use crate::protocols::deepgram_speech;
use crate::protocols::deepgram_transcription;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::deepgram_speech::DeepgramSpeechOptions;
pub use crate::protocols::deepgram_transcription::DeepgramTranscriptionOptions;

pub const DEFAULT_BASE_URL: &str = deepgram_speech::DEFAULT_BASE_URL;

/// Build the Deepgram provider reading `DEEPGRAM_API_KEY` lazily via `Authorization: Token <key>`.
pub fn provider() -> Provider {
    Provider::builder("deepgram")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::header_prefix_env(
            "authorization",
            "Token ",
            ["DEEPGRAM_API_KEY"],
        ))
        .api(deepgram_speech::api())
        .api(deepgram_transcription::api())
        .build()
        .expect("deepgram provider definition is valid")
}
