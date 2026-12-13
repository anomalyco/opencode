//! Deepgram provider ([`Deepgram`]).

use crate::protocols::deepgram_speech;
use crate::protocols::deepgram_transcription;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::deepgram_speech::DeepgramSpeechOptions;
pub use crate::protocols::deepgram_transcription::DeepgramTranscriptionOptions;

pub(crate) const DEFAULT_BASE_URL: &str = deepgram_speech::DEFAULT_BASE_URL;

define_provider_handle! {
    /// Typed Deepgram provider handle serving speech and transcription.
    pub struct Deepgram;
}
impl_provider_default_from_env!(Deepgram);
impl_provider_speech!(Deepgram);
impl_provider_transcription!(Deepgram);

impl Deepgram {
    /// Build the Deepgram provider reading `DEEPGRAM_API_KEY` lazily via
    /// `Authorization: Token <key>`.
    pub fn from_env() -> Self {
        Self::from_provider(
            Provider::builder("deepgram")
                .base_url(DEFAULT_BASE_URL)
                .auth(AuthSource::header_prefix_env(
                    "authorization",
                    "Token ",
                    ["DEEPGRAM_API_KEY"],
                ))
                .api(deepgram_speech::api())
                .api(deepgram_transcription::api())
                .build_builtin(),
        )
    }
}
