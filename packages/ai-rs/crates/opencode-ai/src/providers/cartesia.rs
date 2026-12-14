//! Cartesia provider ([`Cartesia`]).

use crate::protocols::cartesia_speech;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::cartesia_speech::CartesiaSpeechOptions;

pub(crate) const DEFAULT_BASE_URL: &str = cartesia_speech::DEFAULT_BASE_URL;

define_provider_handle! {
    /// Typed Cartesia provider handle serving speech generation.
    pub struct Cartesia;
}
impl_provider_default_from_env!(Cartesia);
impl_provider_speech!(Cartesia);

impl Cartesia {
    /// Build the Cartesia provider reading `CARTESIA_API_KEY` lazily via `Authorization: Bearer`.
    pub fn from_env() -> Self {
        Self::from_provider(
            Provider::builder("cartesia")
                .base_url(DEFAULT_BASE_URL)
                .auth(AuthSource::bearer_env(["CARTESIA_API_KEY"]))
                .api(cartesia_speech::api())
                .build_builtin(),
        )
    }
}
