//! Fireworks AI inference provider ([`Fireworks`]).

use std::sync::LazyLock;

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::schema::options::Capabilities;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.fireworks.ai/inference/v1";

static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let mut pb = Provider::builder("fireworks")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["FIREWORKS_API_KEY"]))
        .api(openai_chat::api().with(|o| {
            o.capabilities = Capabilities {
                affinity: Some(true),
                ..Capabilities::default()
            };
        }));
    #[cfg(feature = "embedding")]
    {
        pb = pb.api(crate::protocols::openai_embeddings::api());
    }
    #[cfg(feature = "catalog")]
    {
        pb = pb.catalog(crate::catalog::fireworks().clone());
    }
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed Fireworks AI provider handle serving Chat Completions and embeddings.
    pub struct Fireworks;
}
impl_provider_default_from_env!(Fireworks);
impl_provider_language!(Fireworks);
impl_provider_embedding!(Fireworks);

impl Fireworks {
    /// Build the Fireworks AI provider reading `FIREWORKS_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}
