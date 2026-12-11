//! Together AI inference provider (`togetherai::provider()`).

use std::sync::LazyLock;

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField};

pub const DEFAULT_BASE_URL: &str = "https://api.together.xyz/v1";

/// Build the Together AI provider reading `TOGETHER_API_KEY` or `TOGETHER_AI_API_KEY` lazily.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    Provider::builder("togetherai")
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
        }))
        .build()
        .expect("togetherai provider definition is valid")
});

pub fn provider() -> Provider {
    PROVIDER.clone()
}
