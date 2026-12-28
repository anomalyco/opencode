//! Cerebras inference provider ([`Cerebras`]).

use std::sync::LazyLock;

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField};

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.cerebras.ai/v1";

static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let pb = Provider::builder("cerebras")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["CEREBRAS_API_KEY"]))
        .api(openai_chat::api().with(|o| {
            o.compatibility = Compatibility {
                max_tokens_field: Some(MaxTokensField::MaxTokens),
                reasoning_field: Some("reasoning".into()),
                ..Compatibility::default()
            };
            o.capabilities = Capabilities {
                affinity: Some(true),
                ..Capabilities::default()
            };
        }));
    #[cfg(feature = "catalog")]
    let pb = pb.catalog(crate::catalog::cerebras().clone());
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed Cerebras provider handle serving Chat Completions.
    pub struct Cerebras;
}
impl_provider_default_from_env!(Cerebras);
impl_provider_language!(Cerebras);

impl Cerebras {
    /// Build the Cerebras provider reading `CEREBRAS_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}
