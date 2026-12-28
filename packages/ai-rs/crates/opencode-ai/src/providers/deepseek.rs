//! DeepSeek inference provider ([`DeepSeek`]).

use std::sync::LazyLock;

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{Compatibility, MaxTokensField};

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.deepseek.com/v1";

static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let pb = Provider::builder("deepseek")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["DEEPSEEK_API_KEY"]))
        .api(openai_chat::api().with(|o| {
            o.compatibility = Compatibility {
                max_tokens_field: Some(MaxTokensField::MaxTokens),
                ..Compatibility::default()
            };
        }));
    #[cfg(feature = "catalog")]
    let pb = pb.catalog(crate::catalog::deepseek().clone());
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed DeepSeek provider handle serving Chat Completions.
    pub struct DeepSeek;
}
impl_provider_default_from_env!(DeepSeek);
impl_provider_language!(DeepSeek);

impl DeepSeek {
    /// Build the DeepSeek provider reading `DEEPSEEK_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}
