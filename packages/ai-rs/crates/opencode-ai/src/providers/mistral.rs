//! Mistral inference provider ([`Mistral`]).

use std::sync::LazyLock;

use crate::protocols::mistral_chat;
use crate::provider::{AuthSource, Provider};
pub use crate::schema::provider_options::MistralOptions;

pub(crate) const DEFAULT_BASE_URL: &str = mistral_chat::DEFAULT_BASE_URL;

/// Build the Mistral provider reading `MISTRAL_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let pb = Provider::builder("mistral")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["MISTRAL_API_KEY"]))
        .api(mistral_chat::api());
    #[cfg(feature = "catalog")]
    let pb = pb.catalog(crate::catalog::mistral().clone());
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed Mistral provider handle serving Mistral Chat.
    pub struct Mistral;
}
impl_provider_default_from_env!(Mistral);
impl_provider_language!(Mistral);

impl Mistral {
    /// Build the Mistral provider reading `MISTRAL_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}
