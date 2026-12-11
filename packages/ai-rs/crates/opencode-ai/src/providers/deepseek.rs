//! DeepSeek inference provider (`deepseek::provider()`).

use std::sync::LazyLock;

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{Compatibility, MaxTokensField};

pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com/v1";

/// Build the DeepSeek provider reading `DEEPSEEK_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    Provider::builder("deepseek")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["DEEPSEEK_API_KEY"]))
        .api(openai_chat::api().with(|o| {
            o.compatibility = Compatibility {
                max_tokens_field: Some(MaxTokensField::MaxTokens),
                ..Compatibility::default()
            };
        }))
        .build()
        .expect("deepseek provider definition is valid")
});

pub fn provider() -> Provider {
    PROVIDER.clone()
}
