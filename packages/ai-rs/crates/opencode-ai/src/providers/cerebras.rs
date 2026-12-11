//! Cerebras inference provider (`cerebras::provider()`).

use std::sync::LazyLock;

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField};

pub const DEFAULT_BASE_URL: &str = "https://api.cerebras.ai/v1";

/// Build the Cerebras provider reading `CEREBRAS_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    Provider::builder("cerebras")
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
        }))
        .build()
        .expect("cerebras provider definition is valid")
});

pub fn provider() -> Provider {
    PROVIDER.clone()
}
