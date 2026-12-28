//! Together AI inference provider ([`TogetherAi`]).

use std::sync::LazyLock;

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField};

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.together.xyz/v1";

/// Build the Together AI provider reading `TOGETHER_API_KEY` or `TOGETHER_AI_API_KEY` lazily.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let pb = Provider::builder("togetherai")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env([
            "TOGETHER_API_KEY",
            "TOGETHER_AI_API_KEY",
        ]))
        .api(openai_chat::api().with(|o| {
            o.compatibility = Compatibility {
                max_tokens_field: Some(MaxTokensField::MaxTokens),
                ..Compatibility::default()
            };
            o.capabilities = Capabilities {
                strict_tools: Some(false),
                ..Capabilities::default()
            };
        }));
    #[cfg(feature = "catalog")]
    let pb = pb.catalog(crate::catalog::togetherai().clone());
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed Together AI provider handle serving Chat Completions.
    pub struct TogetherAi;
}
impl_provider_default_from_env!(TogetherAi);
impl_provider_language!(TogetherAi);

impl TogetherAi {
    /// Build the Together AI provider reading `TOGETHER_API_KEY` or `TOGETHER_AI_API_KEY` lazily.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}
