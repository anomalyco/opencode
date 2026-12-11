//! Cartesia provider (`cartesia::provider()`).

use crate::protocols::cartesia_speech;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::cartesia_speech::CartesiaSpeechOptions;

pub const DEFAULT_BASE_URL: &str = cartesia_speech::DEFAULT_BASE_URL;

/// Build the Cartesia provider reading `CARTESIA_API_KEY` lazily via `Authorization: Bearer`.
pub fn provider() -> Provider {
    Provider::builder("cartesia")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["CARTESIA_API_KEY"]))
        .api(cartesia_speech::api())
        .build()
        .expect("cartesia provider definition is valid")
}
